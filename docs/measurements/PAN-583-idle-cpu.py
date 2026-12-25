#!/usr/bin/env python3
"""PAN-583 measurement harness: idle CPU and the paired decode gate.

Three subcommands, all Linux-only (they read /proc and use taskset):

  idle   BIN CORPUS OUT_DIR [--seconds 70] [--effort standard]
         Start `BIN --headless --replay CORPUS` with `[decoder] effort =
         EFFORT` (default "standard", the ticket's preset), read whole-process
         CPU from /proc/<pid>/stat after --seconds, then send SIGINT. Prints
         one JSON line: user, system, total, cores. A fresh OUT_DIR/data has
         no tier_cache.json, so the hardware tier probe runs inside the
         window; copy one in first to measure without it.

  replay LABEL=BIN:CPUS ... --corpus DIR --out DIR
         Start every run at the same instant, each under `taskset -c CPUS`,
         with `[decoder] effort = "standard"` and
         RUST_LOG=pancetta=debug,decode.budget=debug. Each run exits on its
         own when the replay ends. Writes OUT/LABEL.log and OUT/LABEL.cpu
         (user and system seconds from the child's rusage).

  pairs  LABEL=LOG ...
         Split each log into windows at the `messages decoded` totals, pair
         windows by index and decodes by text, and print Markdown tables:
         per run the `FT8 decoded:` count, mean native pass and CPU; per pair
         the decodes found by only one run and the SNR shift over shared
         decodes.

Every run keeps its config in its own directory (OUT/LABEL/cfg), apart from
the captured log: the config watcher reloads on any write beside
pancetta.toml (PAN-601).
"""

import argparse
import itertools
import json
import os
import re
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

STATION = '[station]\ncallsign = "K5ARH"\ngrid_square = "EM12"\n'
ANSI = re.compile(r"\x1b\[[0-9;]*m")
DECODED = re.compile(r"FT8 decoded: (.*) \(SNR: (-?\d+), freq: ")
NATIVE = re.compile(r"window timing: .* native=(\d+)ms")
WINDOW_START = "messages decoded"


def scratch_env(root: Path) -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith("PANCETTA_")}
    env.update(
        HOME=str(root),
        XDG_CONFIG_HOME=str(root / ".config"),
        XDG_DATA_HOME=str(root / ".local/share"),
        XDG_CACHE_HOME=str(root / ".cache"),
    )
    return env


def write_config(root: Path, extra: str = "") -> Path:
    cfg = root / "cfg"
    cfg.mkdir(parents=True, exist_ok=True)
    path = cfg / "pancetta.toml"
    path.write_text(STATION + extra)
    return path


def proc_cpu(pid: int) -> tuple:
    stat = Path(f"/proc/{pid}/stat").read_text()
    fields = stat[stat.rfind(")") + 1 :].split()
    ticks = os.sysconf("SC_CLK_TCK")
    return int(fields[11]) / ticks, int(fields[12]) / ticks


def cmd_idle(args) -> None:
    out = Path(args.out_dir)
    out.mkdir(parents=True, exist_ok=True)
    config = write_config(out, f'[decoder]\neffort = "{args.effort}"\n')
    env = scratch_env(out)
    env["RUST_LOG"] = "info"
    with open(out / "output.log", "wb") as log:
        child = subprocess.Popen(
            [args.bin, "--config", str(config), "--data-dir", str(out / "data"),
             "--headless", "--replay", args.corpus],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log, env=env, cwd=out,
        )
        time.sleep(args.seconds)
        user, system = proc_cpu(child.pid)
        child.send_signal(signal.SIGINT)
        try:
            code = child.wait(timeout=30)
        except subprocess.TimeoutExpired:
            child.kill()
            code = child.wait()
    total = user + system
    print(json.dumps({
        "bin": args.bin, "seconds": args.seconds, "user": round(user, 2),
        "system": round(system, 2), "total": round(total, 2),
        "cores": round(total / args.seconds, 3), "exit": code,
    }))


def cmd_replay(args) -> None:
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    runs = []
    for spec in args.runs:
        label, rest = spec.split("=", 1)
        binary, cpus = rest.rsplit(":", 1)
        root = out / label
        config = write_config(root, '[decoder]\neffort = "standard"\n')
        env = scratch_env(root)
        env["RUST_LOG"] = "pancetta=debug,decode.budget=debug"
        runs.append((label, binary, cpus, root, config, env))
    procs = []
    for label, binary, cpus, root, config, env in runs:
        log = open(out / f"{label}.log", "wb")
        argv = ["taskset", "-c", cpus, binary, "--config", str(config),
                "--data-dir", str(root / "data"), "--headless", "--replay", args.corpus]
        procs.append((label, subprocess.Popen(
            argv, stdin=subprocess.DEVNULL, stdout=log, stderr=log, env=env, cwd=root), log))
    for label, proc, log in procs:
        _, status, usage = os.wait4(proc.pid, 0)
        proc.returncode = os.waitstatus_to_exitcode(status)
        log.close()
        cpu = {"user": round(usage.ru_utime, 2), "system": round(usage.ru_stime, 2),
               "exit": proc.returncode}
        (out / f"{label}.cpu").write_text(json.dumps(cpu) + "\n")
        print(label, json.dumps(cpu))


def parse_log(path: Path):
    # The `FT8 decoder: N messages decoded` total is logged before that
    # window's `FT8 decoded:` lines, so each total line opens a window.
    windows, current, count, natives = [], None, 0, []
    for raw in path.read_text(errors="replace").splitlines():
        line = ANSI.sub("", raw)
        m = DECODED.search(line)
        if m:
            if current is None:
                current = []
            current.append((m.group(1).strip(), int(m.group(2))))
            count += 1
            continue
        m = NATIVE.search(line)
        if m:
            natives.append(int(m.group(1)))
        if WINDOW_START in line and "FT8 decoder:" in line:
            if current is not None:
                windows.append(current)
            current = []
    if current is not None:
        windows.append(current)
    return windows, count, natives


def compare(a, b):
    """Pair windows by index and decodes by text. Returns the decodes only
    in `a` and only in `b` as (window, text, snr), and the SNR differences
    (b minus a) over shared decodes."""
    only_a, only_b, diffs = [], [], []
    for index, (wa, wb) in enumerate(itertools.zip_longest(a, b, fillvalue=[])):
        snr_a, snr_b = {}, {}
        for text, snr in wa:
            snr_a.setdefault(text, snr)
        for text, snr in wb:
            snr_b.setdefault(text, snr)
        only_a += [(index, t, snr_a[t]) for t in sorted(snr_a.keys() - snr_b.keys())]
        only_b += [(index, t, snr_b[t]) for t in sorted(snr_b.keys() - snr_a.keys())]
        diffs += [snr_b[t] - snr_a[t] for t in snr_a.keys() & snr_b.keys()]
    return only_a, only_b, diffs


def cmd_pairs(args) -> None:
    runs = []
    for spec in args.runs:
        label, path = spec.split("=", 1)
        windows, count, natives = parse_log(Path(path))
        cpu_path = Path(path).with_suffix(".cpu")
        cpu = json.loads(cpu_path.read_text()) if cpu_path.exists() else None
        runs.append((label, windows, count, natives, cpu))
    print("| Run | `FT8 decoded:` | Windows | Mean native pass | CPU (user + system) |")
    print("| -- | -- | -- | -- | -- |")
    for label, windows, count, natives, cpu in runs:
        native = f"{statistics.fmean(natives):.0f} ms" if natives else "n/a"
        cpu_text = (f"{cpu['user'] + cpu['system']:.2f} s ({cpu['user']:.2f} + {cpu['system']:.2f})"
                    if cpu else "n/a")
        print(f"| {label} | {count} | {len(windows)} | {native} | {cpu_text} |")
    print()
    print("| Pair | Only in first / only in second | Shared | Mean SNR shift (second minus first) | Median absolute SNR change |")
    print("| -- | -- | -- | -- | -- |")
    pairs = []
    for (la, wa, *_), (lb, wb, *_) in itertools.combinations(runs, 2):
        only_a, only_b, diffs = compare(wa, wb)
        mean = statistics.fmean(diffs) if diffs else 0.0
        median_abs = statistics.median(abs(d) for d in diffs) if diffs else 0.0
        print(f"| {la} vs {lb} | {len(only_a)} / {len(only_b)} | {len(diffs)} "
              f"| {mean:+.2f} dB | {median_abs:g} dB |")
        pairs.append((la, lb, only_a, only_b))
    print()
    print("Decodes found by only one run of each pair (window, text, SNR):")
    print()
    for la, lb, only_a, only_b in pairs:
        listed = [f"only {la}: w{w} `{t}` ({snr:+d})" for w, t, snr in only_a]
        listed += [f"only {lb}: w{w} `{t}` ({snr:+d})" for w, t, snr in only_b]
        print(f"- {la} vs {lb}: " + ("; ".join(listed) if listed else "none"))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    idle = sub.add_parser("idle")
    idle.add_argument("bin")
    idle.add_argument("corpus")
    idle.add_argument("out_dir")
    idle.add_argument("--seconds", type=float, default=70.0)
    idle.add_argument("--effort", default="standard",
                      choices=["auto", "eco", "standard", "deep", "max"])
    idle.set_defaults(func=cmd_idle)
    replay = sub.add_parser("replay")
    replay.add_argument("runs", nargs="+", metavar="LABEL=BIN:CPUS")
    replay.add_argument("--corpus", required=True)
    replay.add_argument("--out", required=True)
    replay.set_defaults(func=cmd_replay)
    pairs = sub.add_parser("pairs")
    pairs.add_argument("runs", nargs="+", metavar="LABEL=LOG")
    pairs.set_defaults(func=cmd_pairs)
    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    sys.exit(main())
