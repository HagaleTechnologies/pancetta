#!/usr/bin/env python3
"""PAN-533: score the shipped FT8 decode pipeline against jt9 on off-air windows.

Local-only developer tool, never run in CI. Standard library only and
Python 3.9 compatible, because sophon's system Python may be older than
the development container's.

Subcommands:

  truth  import jt9 truth for a live-air set (runs `jt9 -8 -d 3` per WAV,
         classifies each decode with `ft8code`) and writes it into the
         manifest
  list   print a set's windows and, for imported windows, their truth
  score  score one `opt_profile` run file against a set's truth
  run    stage the set's WAVs, run `opt_profile` in the shipped station
         configuration, then score

Recall is measured on the merged set after the hash-twin drop, before the
FP filter. Every missed jt9 decode is assigned to exactly one stage, in
this order: merge (a leg had it at the headline budget), time budget (a
leg had it at unlimited), decode (a native candidate or ft8_lib seed sits
inside the gate), candidate search (nothing inside the gate).

Exit codes: 0 when the command did its job, 2 for usage or environment
errors. The tool is not a gate, so it never exits 1.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import wave
from pathlib import Path
from typing import Dict, List, Optional, Tuple

REPO = Path(__file__).resolve().parent.parent

EXIT_OK = 0
EXIT_USAGE = 2

MANIFEST_KIND = "pancetta-live-air-set"
REPORT_KIND = "pancetta-live-recall-report"
JT9_ARGS = ["-8", "-d", "3"]
JT9_TIMEOUT_S = 120
FT8CODE_TIMEOUT_S = 30
SAMPLE_RATE = 12000

PRESET_BUDGETS_MS = {"eco": 1, "standard": 250, "deep": 1000}
PRESET_AUTO_TIER = {"eco": "Slow", "standard": "Moderate", "deep": "Fast"}

GATE_HZ = 6.25
GATE_S = 0.16
DEFAULT_DT_OFFSET_S = {"native": 0.50, "ft8lib": 0.66}
MIN_OFFSET_MATCHES = 5
CALIBRATION_WARN = 0.95
ACCEPTED_I3 = (1, 2, 4)

STAGES = ("merge", "time_budget", "decode", "candidate_search")
STAGE_LABEL = {
    "merge": "merge",
    "time_budget": "time budget",
    "decode": "decode",
    "candidate_search": "candidate search",
}
UNLIMITED_STAGES = ("merge", "decode", "candidate_search")

NOT_MODELLED = "FP filter, station AP context, native band collapse during a QSO, dropped windows"
PIPELINE = "ft8_lib + native overlapped -> merge_ft8lib_first -> drop_unresolved_hash_twins"


class UsageError(Exception):
    """A usage or environment error: printed and exits 2."""


# ---------------------------------------------------------------------------
# jt9 output parsing and text normalisation
# ---------------------------------------------------------------------------

# `HHMMSS SNR DT FREQ ~  MESSAGE [? aN]`; `~` marks FT8. jt9's annotations are
# a trailing `aN` (a-priori decode) and, before it, an optional low-confidence
# `?`; a `?` with no `aN` after it is message text (PAN-675).
DECODE_LINE = re.compile(r"^\s*(\d{4,6})\s+(-?\d+)\s+(-?\d+(?:\.\d+)?)\s+(\d+)\s+~\s+(.*?)\s*$")
AP_TOKEN = re.compile(r"^a\d$")
HASH_RENDERING = re.compile(r"<[^<>]*>")


def split_annotations(message: str) -> Tuple[str, List[str]]:
    """Move jt9's trailing `aN` token, and a `?` directly before it, out of a jt9 message.

    jt9 writes `?` only on an a-priori decode, with `aN` (WSJT-X `ft8_decoded`,
    `if(nap.ne.0)`), so a free-text `?` with no `aN` stays. Same rule as
    `pancetta-research`'s `split_jt9_annotations` (PAN-607).
    """
    tokens = message.split()
    annotations: List[str] = []
    if len(tokens) > 1 and AP_TOKEN.match(tokens[-1]):
        ap = tokens.pop()
        if tokens[-1] == "?":
            tokens.pop()
            annotations.append("?")
        elif len(tokens[-1]) > 1 and tokens[-1].endswith("?"):
            tokens[-1] = tokens[-1][:-1]
            annotations.append("?")
        annotations.append(ap)
    return " ".join(tokens), annotations


def parse_jt9_output(text: str) -> List[dict]:
    """Parse FT8 decode lines; every other line (`<DecodeFinished>`, blank) is ignored."""
    truths = []
    for line in text.splitlines():
        m = DECODE_LINE.match(line)
        if not m:
            continue
        message, annotations = split_annotations(m.group(5))
        if not message:
            continue
        truths.append(
            {
                "snr_db": int(m.group(2)),
                "dt_s": float(m.group(3)),
                "freq_hz": float(m.group(4)),
                "text": message,
                "annotations": annotations,
            }
        )
    return truths


def normalise(text: str) -> str:
    """Collapse whitespace, drop jt9's `aN` and its `?`, map every `<...>` hash rendering to `<...>`."""
    message, _ = split_annotations(text)
    return HASH_RENDERING.sub("<...>", message)


# ---------------------------------------------------------------------------
# Message types
# ---------------------------------------------------------------------------

I3N3 = re.compile(r"^\d\.\d?$")


def parse_ft8code_output(output: str) -> Tuple[Optional[str], Optional[str]]:
    """Read `i3.n3` and the type name from ft8code's ` 1.` result line."""
    for line in output.splitlines():
        stripped = line.strip()
        if not stripped.startswith("1. "):
            continue
        fields = re.split(r"\s{2,}", stripped)
        for idx in range(2, len(fields)):
            token = fields[idx].split()[0] if fields[idx].split() else ""
            if I3N3.match(token):
                rest = fields[idx][len(token):].strip()
                if not rest and idx + 1 < len(fields):
                    rest = " ".join(fields[idx + 1:]).strip()
                return token, (rest or None)
    return None, None


def classify_with_ft8code(ft8code: Optional[str], text: str) -> Tuple[Optional[str], Optional[str]]:
    """Return (`i3n3`, type name) for a message, or (None, None) without ft8code."""
    if not ft8code:
        return None, None
    try:
        proc = subprocess.run(
            [ft8code, text], capture_output=True, text=True, timeout=FT8CODE_TIMEOUT_S
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise UsageError(f"ft8code failed on {text!r}: {exc}")
    return parse_ft8code_output(proc.stdout)


def i3_of(i3n3: Optional[str]) -> Optional[int]:
    if not i3n3:
        return None
    head = i3n3.split(".")[0]
    return int(head) if head.isdigit() else None


def is_rejected_type(i3n3: Optional[str]) -> bool:
    """True when pancetta rejects the type by design (i3 not 1, 2 or 4; hb-058)."""
    i3 = i3_of(i3n3)
    return i3 is not None and i3 not in ACCEPTED_I3


def is_accepted_type(i3n3: Optional[str]) -> bool:
    i3 = i3_of(i3n3)
    return i3 is not None and i3 in ACCEPTED_I3


# ---------------------------------------------------------------------------
# Files
# ---------------------------------------------------------------------------


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def wav_samples(path: Path) -> int:
    """Frames in a 12 kHz mono 16-bit WAV; anything else is refused."""
    try:
        with wave.open(str(path), "rb") as w:
            rate, channels, width, frames = (
                w.getframerate(),
                w.getnchannels(),
                w.getsampwidth(),
                w.getnframes(),
            )
    except (wave.Error, EOFError, OSError) as exc:
        raise UsageError(f"{path}: not a readable PCM WAV ({exc})")
    if rate != SAMPLE_RATE or channels != 1 or width != 2:
        raise UsageError(
            f"{path}: not 12 kHz mono 16-bit "
            f"({rate} Hz, {channels} channel(s), {8 * width}-bit)"
        )
    return frames


def load_json(path: str, what: str) -> dict:
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        raise UsageError(f"{what} not found: {path}")
    except json.JSONDecodeError as exc:
        raise UsageError(f"{what} {path} is not valid JSON: {exc}")


def load_manifest(path: str) -> dict:
    manifest = load_json(path, "manifest")
    if manifest.get("schema") != 1 or manifest.get("kind") != MANIFEST_KIND:
        raise UsageError(f"{path}: not a schema-1 {MANIFEST_KIND} manifest")
    if not isinstance(manifest.get("windows"), list):
        raise UsageError(f"{path}: manifest has no windows list")
    for window in manifest["windows"]:
        check_relative(window.get("file"), path, "window file")
    root = manifest.get("wav_root")
    if isinstance(root, str) and root.startswith("repo:"):
        check_relative(root[len("repo:"):], path, "wav_root")
    return manifest


def check_relative(value, manifest_path: str, what: str) -> None:
    """A manifest path is relative and stays inside its directory."""
    if not isinstance(value, str) or not value:
        raise UsageError(f"{manifest_path}: {what} must be a non-empty string")
    parts = value.replace("\\", "/").split("/")
    if value.startswith(("/", "~", "\\")) or re.match(r"^[A-Za-z]:", value) or ".." in parts:
        raise UsageError(f"{manifest_path}: {what} {value!r} must be a relative path without '..'")


def imported_windows(manifest: dict) -> List[dict]:
    """The set's imported windows; a set with none is a usage error."""
    imported = [w for w in manifest["windows"] if w.get("status") == "imported"]
    if not imported:
        raise UsageError(
            f"no imported windows in {manifest.get('name')}; "
            "run 'live_recall.py truth' on a host that has the recordings"
        )
    return imported


def write_manifest(path: str, manifest: dict) -> None:
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")
    os.replace(tmp, path)


def window_label(window: dict) -> str:
    return window.get("slot_utc") or window["file"]


def slot_datetime(slot_utc: Optional[str]) -> Optional[datetime.datetime]:
    if not slot_utc:
        return None
    return datetime.datetime.strptime(slot_utc, "%Y-%m-%dT%H:%M:%SZ")


EMIT_NAME = re.compile(r"^ft8_(\d{8})_(\d{6}).*\.wav$")


def emit_slot(name: str) -> Optional[datetime.datetime]:
    """The 15 s slot an `ft8_YYYYMMDD_HHMMSS*.wav` emit time floors to."""
    m = EMIT_NAME.match(name)
    if not m:
        return None
    try:
        t = datetime.datetime.strptime(m.group(1) + m.group(2), "%Y%m%d%H%M%S")
    except ValueError:
        return None
    return t.replace(second=t.second - t.second % 15)


def month_shard(window: dict) -> Optional[str]:
    slot = slot_datetime(window.get("slot_utc"))
    if slot is not None:
        return slot.strftime("%Y-%m")
    m = EMIT_NAME.match(Path(window["file"]).name)
    if m:
        return f"{m.group(1)[:4]}-{m.group(1)[4:6]}"
    return None


def locate_wav(manifest: dict, window: dict, wav_dirs: List[str]) -> Optional[Path]:
    """Find a window's WAV: repo root for `repo:` sets, otherwise each `--wav-dir`."""
    root = manifest.get("wav_root")
    if isinstance(root, str) and root.startswith("repo:"):
        candidate = REPO / root[len("repo:"):] / window["file"]
        return candidate if candidate.is_file() else None
    dirs = [Path(d).expanduser() for d in wav_dirs]
    shard = month_shard(window)
    for d in dirs:
        direct = d / window["file"]
        if direct.is_file():
            return direct
        if shard:
            sharded = d / shard / window["file"]
            if sharded.is_file():
                return sharded
    slot = slot_datetime(window.get("slot_utc"))
    if slot is None:
        return None
    # The suffix after HHMMSS (for example `_20m.wav`) names the band, so a
    # recording from another band in the same slot never stands in.
    suffix = emit_suffix(Path(window["file"]).name)
    for d in dirs:
        for sub in ([d / shard] if shard else []) + [d]:
            if not sub.is_dir():
                continue
            for f in sorted(sub.glob("ft8_*.wav")):
                if (
                    f.is_file()
                    and emit_slot(f.name) == slot
                    and (suffix is None or emit_suffix(f.name) == suffix)
                ):
                    return f
    return None


def emit_suffix(name: str) -> Optional[str]:
    """What follows HHMMSS in an `ft8_YYYYMMDD_HHMMSS*.wav` name."""
    m = re.match(r"^ft8_\d{8}_\d{6}(.*\.wav)$", name)
    return m.group(1) if m else None


# ---------------------------------------------------------------------------
# truth
# ---------------------------------------------------------------------------


def run_jt9(jt9: str, wav: Path) -> str:
    """Run `jt9 -8 -d 3 <absolute wav>` in a fresh empty working directory."""
    with tempfile.TemporaryDirectory(prefix="live_recall_jt9_") as cwd:
        try:
            proc = subprocess.run(
                [jt9, *JT9_ARGS, str(wav.resolve())],
                cwd=cwd,
                capture_output=True,
                text=True,
                timeout=JT9_TIMEOUT_S,
            )
        except subprocess.TimeoutExpired:
            raise UsageError(f"jt9 timed out after {JT9_TIMEOUT_S} s on {wav}")
        except OSError as exc:
            raise UsageError(f"cannot run jt9 {jt9}: {exc}")
    if proc.returncode != 0:
        raise UsageError(
            f"jt9 exited {proc.returncode} on {wav}:\n{(proc.stderr or proc.stdout)[-2000:]}"
        )
    return proc.stdout


def resolve_executable(path: str, what: str) -> str:
    p = Path(path).expanduser()
    if p.is_file():
        return str(p.resolve())
    found = shutil.which(path)
    if found:
        return str(Path(found).resolve())
    raise UsageError(f"{what} not found: {path}")


# The set-level `jt9` fields that say which jt9 made a window's truth. A
# rerun that keeps some windows' truth must not attribute it to another build.
PROVENANCE_FIELDS = ("args", "binary_sha256", "label", "ft8code_sha256", "source")


def provenance_differences(prior: Optional[dict], new: dict) -> List[str]:
    """The PROVENANCE_FIELDS whose value differs between two set-level `jt9` blocks."""
    prior = prior if isinstance(prior, dict) else {}
    return [k for k in PROVENANCE_FIELDS if prior.get(k) != new.get(k)]


def cmd_truth(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    if not args.jt9 and not args.jt9_output_dir:
        raise UsageError("truth needs --jt9 <path> or --jt9-output-dir <dir>")
    jt9 = resolve_executable(args.jt9, "jt9") if args.jt9 else None
    ft8code: Optional[str] = None
    if args.ft8code:
        ft8code = resolve_executable(args.ft8code, "ft8code")
    elif jt9 is not None and (Path(jt9).parent / "ft8code").is_file():
        ft8code = str(Path(jt9).parent / "ft8code")
    if ft8code is None:
        print("live_recall: no ft8code: message types are recorded as unknown")
    root = manifest.get("wav_root")
    if not (isinstance(root, str) and root.startswith("repo:")) and not args.wav_dir:
        raise UsageError("truth needs --wav-dir for a set without a repo: wav_root")

    provenance = {
        "args": list(JT9_ARGS),
        "binary_sha256": sha256_file(Path(jt9)) if jt9 else None,
        "label": args.jt9_label,
        "ft8code_sha256": sha256_file(Path(ft8code)) if ft8code else None,
        "source": "jt9-output-dir" if args.jt9_output_dir else "jt9",
    }
    located = [(w, locate_wav(manifest, w, args.wav_dir or [])) for w in manifest["windows"]]
    kept = [w for w, wav in located if wav is None and w.get("status") == "imported"]
    if kept and any(wav is not None for _, wav in located):
        prior = manifest.get("jt9")
        differs = provenance_differences(prior, provenance)
        if differs:
            raise UsageError(
                f"truth would mix jt9 imports: {len(kept)} imported window(s) have no recording here and keep "
                f"truth from the earlier import (label {json.dumps((prior or {}).get('label'))}), which differs "
                f"from this one in {', '.join(differs)}; supply every imported window's recording, or import "
                f"with the same jt9, ft8code and --jt9-label"
            )

    total = 0
    imported = 0
    for window, wav in located:
        label = window_label(window)
        if wav is None and window.get("status") == "imported":
            print(f"KEPT {label}: no recording here; the imported truth stays")
            continue
        if wav is None:
            window.update(
                {"status": "no_recording", "sha256": None, "samples": None,
                 "jt9_count": None, "truth": None}
            )
            where = f"{label} {window['file']}" if window.get("slot_utc") else window["file"]
            print(f"NO RECORDING {where}")
            continue
        samples = wav_samples(wav)
        digest = sha256_file(wav)
        if args.jt9_output_dir:
            out_path = Path(args.jt9_output_dir) / (Path(window["file"]).stem + ".txt")
            try:
                output = out_path.read_text()
            except OSError as exc:
                raise UsageError(f"cannot read jt9 output {out_path}: {exc}")
        else:
            output = run_jt9(jt9, wav)
        truths = parse_jt9_output(output)
        for t in truths:
            i3n3, type_name = classify_with_ft8code(ft8code, t["text"])
            t["i3n3"] = i3n3
            t["type_name"] = type_name
        window.update(
            {"status": "imported", "sha256": digest, "samples": samples,
             "jt9_count": len(truths), "truth": truths}
        )
        total += len(truths)
        imported += 1
        where = f"{label} {window['file']}" if window.get("slot_utc") else window["file"]
        print(f"imported {where}: {len(truths)} decodes")
        expected = window.get("expected_jt9_count")
        if expected is not None and expected != len(truths):
            print(f"MISMATCH {label} expected {expected} got {len(truths)}")

    if imported:
        # Every imported window's truth now comes from this jt9: either it was
        # imported here, or it was kept and the check above proved the same
        # provenance. `imported_at` is the latest import's time.
        manifest["jt9"] = {
            "args": provenance["args"],
            "binary_sha256": provenance["binary_sha256"],
            "label": provenance["label"],
            "imported_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "ft8code_sha256": provenance["ft8code_sha256"],
            "source": provenance["source"],
        }
    write_manifest(args.manifest, manifest)
    print(f"live_recall: imported {imported} of {len(manifest['windows'])} windows, {total} jt9 decodes")
    return EXIT_OK


# ---------------------------------------------------------------------------
# list
# ---------------------------------------------------------------------------


def format_slot(slot_utc: Optional[str]) -> str:
    slot = slot_datetime(slot_utc)
    return slot.strftime("%Y-%m-%d %H:%M:%S") if slot else "-"


def dash(value) -> str:
    return "-" if value is None else str(value)


def cmd_list(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    windows = manifest["windows"]
    counts = {"imported": 0, "pending": 0, "no_recording": 0}
    for w in windows:
        counts[w.get("status", "pending")] = counts.get(w.get("status", "pending"), 0) + 1
    print(f"set {manifest.get('name')}: {manifest.get('description', '')}")
    print(
        f"windows {len(windows)}: {counts['imported']} imported, {counts['pending']} pending, "
        f"{counts['no_recording']} no recording"
    )
    expected = [w["expected_jt9_count"] for w in windows if w.get("expected_jt9_count") is not None]
    if expected:
        print(f"expected jt9 decodes from the ticket: {sum(expected)} over {len(expected)} windows")
    jt9 = manifest.get("jt9")
    if jt9:
        sha = (jt9.get("binary_sha256") or "-")[:16]
        print(
            f"truth     jt9 {' '.join(jt9.get('args') or [])} (label {jt9.get('label')!r}, "
            f"sha256 {sha}), imported {jt9.get('imported_at')}"
        )
    if counts["imported"] == 0:
        print("truth not imported yet: run on a host with the recordings")
        print(
            f"  python3 scripts/live_recall.py truth --manifest {args.manifest} "
            "--wav-dir <dir> --jt9 <path to jt9>"
        )
    file_w = max([len("file")] + [len(w["file"]) for w in windows])
    print(f"{'slot (UTC)':<20}  {'file':<{file_w}}  {'status':<12} {'samples':>7}  {'jt9':>3}  {'expected':>8}")
    for w in windows:
        print(
            f"{format_slot(w.get('slot_utc')):<20}  {w['file']:<{file_w}}  "
            f"{w.get('status', 'pending'):<12} {dash(w.get('samples')):>7}  "
            f"{dash(w.get('jt9_count')):>3}  {dash(w.get('expected_jt9_count')):>8}"
        )
        if w.get("status") == "imported":
            for t in w.get("truth") or []:
                ann = " ".join(t.get("annotations") or [])
                print(
                    f"    {t['snr_db']:>4}  {t['dt_s']:>4.1f}  {t['freq_hz']:>5.0f}  "
                    f"{t['text']:<30} {ann:<5} {t.get('i3n3') or '?'}"
                )
    return EXIT_OK


# ---------------------------------------------------------------------------
# score
# ---------------------------------------------------------------------------


def match_indices(truths: List[dict], decodes: List[dict]) -> List[Optional[int]]:
    """Per-occurrence match: truth i -> index of the decode it matched, or None."""
    pool: Dict[str, List[int]] = {}
    for idx, d in enumerate(decodes):
        pool.setdefault(normalise(d.get("text", "")), []).append(idx)
    out: List[Optional[int]] = []
    for t in truths:
        bucket = pool.get(normalise(t["text"]))
        out.append(bucket.pop(0) if bucket else None)
    return out


def median(values: List[float]) -> float:
    s = sorted(values)
    n = len(s)
    mid = n // 2
    return s[mid] if n % 2 else (s[mid - 1] + s[mid]) / 2.0


def in_gate(truth: dict, point: dict, offset: float) -> bool:
    return (
        abs(float(point["freq_hz"]) - truth["freq_hz"]) <= GATE_HZ + 1e-9
        and abs(float(point["dt_s"]) - (truth["dt_s"] + offset)) <= GATE_S + 1e-9
    )


class Window:
    """One imported manifest window joined to its run data."""

    def __init__(self, manifest_window: dict, path: str, candidates: dict):
        self.mw = manifest_window
        self.path = path
        self.truths: List[dict] = manifest_window.get("truth") or []
        self.candidates = candidates
        self.native_candidates = candidates.get("native_candidates") or []
        self.seeds = candidates.get("ft8lib_seeds") or []


def pass_windows(p: dict) -> Dict[str, dict]:
    return {w["path"]: w for w in p.get("windows") or []}


def classify_pass(
    windows: List[Window], run_pass: dict, unlimited: dict, offsets: Dict[str, float]
) -> dict:
    """Assign every truth an outcome for one pass. Returns per-window outcome lists."""
    pw = pass_windows(run_pass)
    uw = pass_windows(unlimited)
    result = {"outcomes": {}, "unmatched_delivered": 0}
    for win in windows:
        w = pw.get(win.path, {})
        u = uw.get(win.path, {})
        delivered = w.get("delivered") or []
        rec = match_indices(win.truths, delivered)
        in_ref = match_indices(win.truths, w.get("reference") or [])
        in_nat = match_indices(win.truths, w.get("native") or [])
        u_ref = match_indices(win.truths, u.get("reference") or [])
        u_nat = match_indices(win.truths, u.get("native") or [])
        outcomes = []
        for i, t in enumerate(win.truths):
            if rec[i] is not None:
                outcomes.append("recovered")
            elif in_ref[i] is not None or in_nat[i] is not None:
                outcomes.append("merge")
            elif u_ref[i] is not None or u_nat[i] is not None:
                outcomes.append("time_budget")
            elif any(in_gate(t, c, offsets["native"]) for c in win.native_candidates) or any(
                in_gate(t, s, offsets["ft8lib"]) for s in win.seeds
            ):
                outcomes.append("decode")
            else:
                outcomes.append("candidate_search")
        result["outcomes"][win.path] = outcomes
        result["unmatched_delivered"] += len(delivered) - sum(1 for r in rec if r is not None)
    return result


def summarise(windows: List[Window], classified: dict) -> dict:
    stages = {s: {"missed": 0, "rejected_type": 0} for s in STAGES}
    recovered = 0
    total = 0
    accepted_total = 0
    accepted_recovered = 0
    unknown_missed = 0
    for win in windows:
        for t, outcome in zip(win.truths, classified["outcomes"][win.path]):
            total += 1
            accepted = is_accepted_type(t.get("i3n3"))
            if accepted:
                accepted_total += 1
            if outcome == "recovered":
                recovered += 1
                if accepted:
                    accepted_recovered += 1
                continue
            stages[outcome]["missed"] += 1
            if is_rejected_type(t.get("i3n3")):
                stages[outcome]["rejected_type"] += 1
            if i3_of(t.get("i3n3")) is None:
                unknown_missed += 1
    return {
        "recovered": recovered,
        "total": total,
        "accepted_recovered": accepted_recovered,
        "accepted_total": accepted_total,
        "stages": stages,
        "unknown_type": unknown_missed,
        "unmatched_delivered": classified["unmatched_delivered"],
    }


def pct(n: int, d: int) -> float:
    return 100.0 * n / d if d else 0.0


def leg_offsets(windows: List[Window], unlimited: dict) -> dict:
    """Per-leg DT offset (median of leg DT - jt9 DT) and gate calibration at unlimited."""
    uw = pass_windows(unlimited)
    diffs = {"native": [], "ft8lib": []}
    for win in windows:
        u = uw.get(win.path, {})
        for leg, key in (("native", "native"), ("ft8lib", "reference")):
            decodes = u.get(key) or []
            for t, idx in zip(win.truths, match_indices(win.truths, decodes)):
                if idx is not None and decodes[idx].get("dt_s") is not None:
                    diffs[leg].append(float(decodes[idx]["dt_s"]) - t["dt_s"])
    out = {}
    for leg in ("native", "ft8lib"):
        n = len(diffs[leg])
        if n >= MIN_OFFSET_MATCHES:
            out[leg] = {"offset_s": median(diffs[leg]), "source": "median", "matches": n}
        else:
            out[leg] = {"offset_s": DEFAULT_DT_OFFSET_S[leg], "source": "default", "matches": n}
    return out


def calibration(windows: List[Window], unlimited: dict, offsets: Dict[str, float]) -> dict:
    uw = pass_windows(unlimited)
    cal = {"native": [0, 0], "ft8lib": [0, 0]}
    for win in windows:
        u = uw.get(win.path, {})
        for leg, key, points in (
            ("native", "native", win.native_candidates),
            ("ft8lib", "reference", win.seeds),
        ):
            for t, idx in zip(win.truths, match_indices(win.truths, u.get(key) or [])):
                if idx is None:
                    continue
                cal[leg][1] += 1
                if any(in_gate(t, p, offsets[leg]) for p in points):
                    cal[leg][0] += 1
    return {leg: {"inside": v[0], "decoded": v[1]} for leg, v in cal.items()}


def legs_at_unlimited(windows: List[Window], unlimited: dict) -> dict:
    uw = pass_windows(unlimited)
    counts = {"ft8lib": 0, "native": 0, "either": 0, "delivered": 0}
    for win in windows:
        u = uw.get(win.path, {})
        ref = match_indices(win.truths, u.get("reference") or [])
        nat = match_indices(win.truths, u.get("native") or [])
        dlv = match_indices(win.truths, u.get("delivered") or [])
        for r, n, d in zip(ref, nat, dlv):
            counts["ft8lib"] += r is not None
            counts["native"] += n is not None
            counts["either"] += r is not None or n is not None
            counts["delivered"] += d is not None
    return counts


def median_index(values: List[int]) -> int:
    """Index of the median entry by value (the lower median for an even count)."""
    order = sorted(range(len(values)), key=lambda i: (values[i], i))
    return order[(len(order) - 1) // 2]


def config_line(run: dict, budget_ms: int) -> str:
    cfg = run.get("config") or {}
    preset = cfg.get("station_preset")
    overrides = cfg.get("decoder_overrides") or {}
    fields = ", ".join(
        f"{k}={json.dumps(v)}" for k, v in sorted(overrides.items())
    )
    if preset:
        tier = PRESET_AUTO_TIER.get(preset)
        auto = f" (Auto on a {tier} host)" if tier else ""
        return f"preset {preset}{auto}: budget {budget_ms} ms, {fields}"
    return f"decoder defaults (no --station-preset): budget {budget_ms} ms"


def host_line(run: dict) -> str:
    host = run.get("host") or {}
    return (
        f"{host.get('os', '?')} {host.get('arch', '?')} {json.dumps(host.get('cpu_model', '?'))}, "
        f"rayon threads {host.get('rayon_threads', '?')}"
    )


def geometry_line(run: dict) -> str:
    sizes: Dict[int, int] = {}
    for r in run.get("recordings") or []:
        n = r.get("decoded_samples", r.get("samples"))
        sizes[n] = sizes.get(n, 0) + 1
    if len(sizes) == 1:
        (n, c), = sizes.items()
        return f"{n} samples per window (all {c})"
    return ", ".join(f"{n} samples x{c}" for n, c in sorted(sizes.items(), key=lambda kv: str(kv[0])))


def score(manifest: dict, run: dict, budget: Optional[int] = None) -> dict:
    """Score one run file against a manifest; returns the report object."""
    name = manifest.get("name")
    imported = imported_windows(manifest)
    passes = run.get("passes") or []
    unlimited = next((p for p in passes if p.get("budget_ms") == 0), None)
    if unlimited is None:
        raise UsageError("run file has no unlimited pass (budget 0); rerun opt_profile with 'unlimited' in --budgets")
    candidates = run.get("candidates")
    if not isinstance(candidates, list):
        raise UsageError("run file has no candidates section; rerun opt_profile with --candidates")
    mode = (run.get("config") or {}).get("mode")
    if mode != "prod":
        # A native- or ref-only run is one leg, not the shipped pipeline the
        # report names; its recall and ceiling would be misread as the merge's.
        raise UsageError(
            f"run file was collected with mode {json.dumps(mode)}, not the shipped pipeline; "
            f"rerun opt_profile with --mode prod (the default)"
        )

    by_sha = {w["sha256"]: w for w in imported}
    rec_sha = {}
    for r in run.get("recordings") or []:
        if r.get("sha256") not in by_sha:
            raise UsageError(
                f"run window {r.get('path')} (sha256 {r.get('sha256')}) is not an imported window of {name}"
            )
        # jt9 truth changes with window geometry, so a run that decoded a
        # different sample count than the truth was imported from (e.g.
        # opt_profile --window production on a longer recording) is refused.
        decoded = r.get("decoded_samples", r.get("samples"))
        expected = by_sha[r["sha256"]].get("samples")
        if decoded != expected:
            raise UsageError(
                f"run window {r.get('path')} decoded {decoded} samples, but {name}'s jt9 truth for it was "
                f"imported from {expected} samples; rerun opt_profile with --window recorded"
            )
        rec_sha[r["path"]] = r["sha256"]
    present = set(rec_sha.values())
    for w in imported:
        if w["sha256"] not in present:
            raise UsageError(
                f"imported window {window_label(w)} {w['file']} (sha256 {w['sha256']}) is missing from the run file"
            )
    cand_by_path = {c.get("path"): c for c in candidates}
    cand_by_sha = {c.get("sha256"): c for c in candidates}

    windows = [
        Window(by_sha[sha], path, cand_by_path.get(path) or cand_by_sha.get(sha) or {})
        for path, sha in rec_sha.items()
    ]

    cfg = run.get("config") or {}
    if budget is None:
        budget = cfg.get("station_preset_budget_ms")
    if budget is None:
        nonzero = [p["budget_ms"] for p in passes if p.get("budget_ms")]
        if not nonzero:
            raise UsageError("run file has no budgeted pass; give --budget or rerun with a non-zero budget")
        budget = max(nonzero)
    headline_passes = [p for p in passes if p.get("budget_ms") == budget]
    if not headline_passes:
        raise UsageError(f"run file has no pass at the headline budget {budget} ms")

    warnings = []
    uw = pass_windows(unlimited)
    for win in windows:
        if "native_texts" not in win.candidates:
            warnings.append(f"WARNING no candidate entry for {win.path}: its misses fall to candidate search")
            continue
        unl_texts = sorted(d.get("text", "") for d in (uw.get(win.path, {}).get("native") or []))
        if sorted(win.candidates.get("native_texts") or []) != unl_texts:
            warnings.append(
                f"WARNING candidate pass native texts differ from the unlimited pass on {win.path}: "
                "the decoder was not deterministic, so the decode and candidate-search split may be off"
            )

    off = leg_offsets(windows, unlimited)
    offsets = {leg: off[leg]["offset_s"] for leg in off}
    cal = calibration(windows, unlimited, offsets)
    for leg, label in (("native", "native"), ("ft8lib", "ft8_lib")):
        c = cal[leg]
        if c["decoded"] and c["inside"] / c["decoded"] < CALIBRATION_WARN:
            warnings.append(
                f"WARNING gate calibration {label} {c['inside']}/{c['decoded']} "
                f"({pct(c['inside'], c['decoded']):.0f}%) is below 95%: "
                "the decode and candidate-search split is unreliable"
            )

    unl_class = classify_pass(windows, unlimited, unlimited, offsets)
    unl_sum = summarise(windows, unl_class)

    runs = []
    for p in headline_passes:
        cls = classify_pass(windows, p, unlimited, offsets)
        runs.append((cls, summarise(windows, cls)))
    mi = median_index([s["recovered"] for _, s in runs])
    med_cls, med_sum = runs[mi]
    tb = [s["stages"]["time_budget"]["missed"] for _, s in runs]

    others = []
    for b in sorted({p["budget_ms"] for p in passes if p.get("budget_ms") and p["budget_ms"] != budget}):
        bruns = []
        for p in passes:
            if p.get("budget_ms") == b:
                bruns.append(summarise(windows, classify_pass(windows, p, unlimited, offsets)))
        bmi = median_index([s["recovered"] for s in bruns])
        others.append({"budget_ms": b, "runs": [s["recovered"] for s in bruns], "median": bruns[bmi]})

    truths_out = []
    per_window = []
    for win in windows:
        outs = med_cls["outcomes"][win.path]
        uouts = unl_class["outcomes"][win.path]
        row = {"window": win.path, "slot_utc": win.mw.get("slot_utc"), "jt9": len(win.truths),
               "recovered": outs.count("recovered"),
               "raw_candidates": win.candidates.get("native_raw_candidates")}
        for s in STAGES:
            row[s] = outs.count(s)
        per_window.append(row)
        for t, o, uo in zip(win.truths, outs, uouts):
            truths_out.append(
                {
                    "window": win.path,
                    "slot_utc": win.mw.get("slot_utc"),
                    "text": t["text"],
                    "snr_db": t["snr_db"],
                    "dt_s": t["dt_s"],
                    "freq_hz": t["freq_hz"],
                    "i3n3": t.get("i3n3"),
                    "outcome": o,
                    "unlimited_outcome": uo,
                    "rejected_type": is_rejected_type(t.get("i3n3")),
                }
            )

    total_truths = sum(len(w.truths) for w in windows)
    return {
        "schema": 1,
        "kind": REPORT_KIND,
        "set": name,
        "description": manifest.get("description"),
        "windows_imported": len(imported),
        "windows_total": len(manifest["windows"]),
        "run_label": run.get("label"),
        "revision": run.get("revision"),
        "pipeline": PIPELINE,
        "config": config_line(run, budget),
        "station_preset": cfg.get("station_preset"),
        "decoder_overrides": cfg.get("decoder_overrides"),
        "not_modelled": NOT_MODELLED,
        "host": host_line(run),
        "geometry": geometry_line(run),
        "truth_source": manifest.get("jt9"),
        "truth_total": total_truths,
        "headline_budget_ms": budget,
        "recall": {
            "recovered": med_sum["recovered"],
            "total": med_sum["total"],
            "pct": pct(med_sum["recovered"], med_sum["total"]),
            "runs": [s["recovered"] for _, s in runs],
            "median_run": mi,
        },
        "ceiling": {
            "recovered": unl_sum["recovered"],
            "total": unl_sum["total"],
            "pct": pct(unl_sum["recovered"], unl_sum["total"]),
        },
        "accepted_types": {
            "recovered": med_sum["accepted_recovered"],
            "total": med_sum["accepted_total"],
            "pct": pct(med_sum["accepted_recovered"], med_sum["accepted_total"]),
        },
        "stages": med_sum["stages"],
        "unknown_type": med_sum["unknown_type"],
        "time_budget_range": [min(tb), max(tb)],
        "unlimited": {
            "recovered": unl_sum["recovered"],
            "total": unl_sum["total"],
            "stages": {s: unl_sum["stages"][s] for s in UNLIMITED_STAGES},
        },
        "other_budgets": others,
        "legs": legs_at_unlimited(windows, unlimited),
        "gate": {"freq_hz": GATE_HZ, "dt_s": GATE_S, "offsets": off},
        "calibration": cal,
        "delivered_not_in_truth": med_sum["unmatched_delivered"],
        "warnings": warnings,
        "windows": per_window,
        "truths": truths_out,
    }


def render_report(report: dict, misses: bool) -> str:
    lines = []
    w = lines.append
    w(
        f"PAN-533 live-air recall: {report['set']} "
        f"({report['windows_imported']} of {report['windows_total']} windows imported)"
    )
    w(f"pipeline  {report['pipeline']}")
    w(f"config    {report['config']}")
    w(f"not modelled  {report['not_modelled']}")
    w(f"host      {report['host']}")
    w(f"geometry  {report['geometry']}")
    src = report.get("truth_source") or {}
    sha = (src.get("binary_sha256") or "-")[:16]
    types = "types from ft8code" if src.get("ft8code_sha256") else "types from the manifest"
    w(
        f"truth     jt9 {' '.join(src.get('args') or JT9_ARGS)} "
        f"(label {json.dumps(src.get('label'))}, sha256 {sha}), {report['truth_total']} decodes; {types}"
    )
    w("")
    r, c, a = report["recall"], report["ceiling"], report["accepted_types"]
    runs = " ".join(str(n) for n in r["runs"])
    nruns = len(r["runs"])
    run_note = f"   ({nruns} runs: {runs}; median run shown)" if nruns > 1 else ""
    w(f"RECALL at {report['headline_budget_ms']} ms  {r['recovered']}/{r['total']}  {r['pct']:.1f}%{run_note}")
    w(f"ceiling (unlimited)   {c['recovered']}/{c['total']}  {c['pct']:.1f}%")
    w(f"types pancetta accepts (i3 1, 2, 4)   {a['recovered']}/{a['total']}  {a['pct']:.1f}%")
    w("")
    w(_stage_table("MISSED BY STAGE (median run)", report["stages"], STAGES))
    if report["unknown_type"]:
        w(f"unknown type: {report['unknown_type']}")
    lo, hi = report["time_budget_range"]
    w(f"time budget across runs: {lo}-{hi}")
    w("")
    u = report["unlimited"]
    w(f"UNLIMITED PASS   {u['recovered']}/{u['total']}  {pct(u['recovered'], u['total']):.1f}%")
    w(_stage_table("  missed at unlimited", u["stages"], UNLIMITED_STAGES))
    for o in report["other_budgets"]:
        m = o["median"]
        s = m["stages"]
        w("")
        w(
            f"AT {o['budget_ms']} ms   {m['recovered']}/{m['total']}  {pct(m['recovered'], m['total']):.1f}%   "
            f"(runs: {' '.join(str(n) for n in o['runs'])})"
        )
        w(
            "  " + "  ".join(
                f"{STAGE_LABEL[k]} {s[k]['missed']} (rejected {s[k]['rejected_type']})" for k in STAGES
            )
        )
    w("")
    legs = report["legs"]
    w(
        f"LEGS at unlimited (jt9 truths found)   ft8_lib {legs['ft8lib']}   native {legs['native']}   "
        f"either {legs['either']}   delivered {legs['delivered']}"
    )
    off = report["gate"]["offsets"]

    def off_desc(leg):
        o = off[leg]
        how = f"median of {o['matches']}" if o["source"] == "median" else f"default, {o['matches']} matches"
        return f"{o['offset_s']:+.2f} s ({how})"

    w(
        f"GATE  +/-{GATE_HZ} Hz, +/-{GATE_S} s; dt offset native {off_desc('native')}, "
        f"ft8_lib {off_desc('ft8lib')}"
    )
    cal = report["calibration"]
    w(
        "      calibration "
        + ", ".join(
            f"{label} {cal[leg]['inside']}/{cal[leg]['decoded']} ({pct(cal[leg]['inside'], cal[leg]['decoded']):.0f}%)"
            for leg, label in (("native", "native"), ("ft8lib", "ft8_lib"))
        )
    )
    w(f"delivered decodes jt9 lacks (median run): {report['delivered_not_in_truth']}")
    for warning in report["warnings"]:
        w(warning)
    w("")
    w("PER WINDOW (median run)")
    pw = max([len("window")] + [len(r["window"]) for r in report["windows"]])
    w(f"  {'window':<{pw}}  {'jt9':>4}  {'recovered':>9}  {'merge':>5}  {'budget':>6}  {'decode':>6}  {'cand':>4}  {'raw cands':>9}")
    for row in report["windows"]:
        w(
            f"  {row['window']:<{pw}}  {row['jt9']:>4}  {row['recovered']:>9}  {row['merge']:>5}  "
            f"{row['time_budget']:>6}  {row['decode']:>6}  {row['candidate_search']:>4}  "
            f"{dash(row['raw_candidates']):>9}"
        )
    if misses:
        w("")
        for t in report["truths"]:
            if t["outcome"] == "recovered":
                continue
            w(
                f"MISS {t['outcome']} {t['window']} {t['snr_db']} dB {t['dt_s']:.1f} s "
                f"{t['freq_hz']:.0f} Hz \"{t['text']}\" {t.get('i3n3') or '?'}"
            )
    return "\n".join(lines)


def _stage_table(title: str, stages: dict, keys) -> str:
    total = sum(stages[k]["missed"] for k in keys)
    rej = sum(stages[k]["rejected_type"] for k in keys)
    rows = [f"{title:<30} {'missed':>6}  {'share':>6}  {'rejected type':>13}"]
    for k in keys:
        rows.append(
            f"  {STAGE_LABEL[k]:<28} {stages[k]['missed']:>6}  {pct(stages[k]['missed'], total):>5.1f}%  "
            f"{stages[k]['rejected_type']:>13}"
        )
    rows.append(f"  {'total':<28} {total:>6}  {100.0 if total else 0.0:>5.1f}%  {rej:>13}")
    return "\n".join(rows)


def score_and_print(manifest: dict, run: dict, budget: Optional[int], json_path: Optional[str], misses: bool) -> int:
    report = score(manifest, run, budget)
    print(render_report(report, misses))
    if json_path:
        with open(json_path, "w") as f:
            json.dump(report, f, indent=2)
            f.write("\n")
    return EXIT_OK


def cmd_score(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    imported_windows(manifest)
    run = load_json(args.run, "run file")
    return score_and_print(manifest, run, args.budget, args.json, args.misses)


# ---------------------------------------------------------------------------
# run
# ---------------------------------------------------------------------------

BUILD_CMD = ["cargo", "build", "--release", "-p", "pancetta-ft8", "--example", "opt_profile"]


def default_opt_profile() -> Path:
    target = Path(os.environ.get("CARGO_TARGET_DIR") or (REPO / "target"))
    if not target.is_absolute():
        target = REPO / target
    exe = "opt_profile.exe" if os.name == "nt" else "opt_profile"
    return target / "release" / "examples" / exe


def collector_args(binary: str, stage: str, preset: str, repeat: int, threads: int, run_path: str) -> List[str]:
    budget = PRESET_BUDGETS_MS[preset]
    budgets = ",".join(["unlimited"] + [str(budget)] * repeat)
    return [
        binary, "--corpus", stage, "--protocol", "ft8", "--window", "recorded",
        "--station-preset", preset, "--budgets", budgets, "--candidates",
        "--threads", str(threads), "--json", run_path,
    ]


def resolve_set_wavs(manifest: dict, wav_dirs: List[str]) -> List[Tuple[dict, Path]]:
    imported = imported_windows(manifest)
    root = manifest.get("wav_root")
    if not (isinstance(root, str) and root.startswith("repo:")) and not wav_dirs:
        raise UsageError("run needs --wav-dir for a set without a repo: wav_root")
    out = []
    for w in imported:
        wav = locate_wav(manifest, w, wav_dirs)
        if wav is None:
            raise UsageError(f"WAV not found for {window_label(w)}: {w['file']} (expected sha256 {w['sha256']})")
        digest = sha256_file(wav)
        if digest != w["sha256"]:
            raise UsageError(
                f"{wav}: sha256 {digest} differs from the manifest's {w['sha256']} for {w['file']}"
            )
        out.append((w, wav))
    return out


def cmd_run(args: argparse.Namespace) -> int:
    if args.preset not in PRESET_BUDGETS_MS:
        raise UsageError(f"unknown preset {args.preset!r}; one of {', '.join(PRESET_BUDGETS_MS)}")
    if args.repeat < 1:
        raise UsageError("--repeat must be at least 1")
    threads = args.threads or os.cpu_count() or 1
    manifest = load_manifest(args.manifest)
    wavs = resolve_set_wavs(manifest, args.wav_dir or [])
    binary = args.opt_profile or str(default_opt_profile())
    budget = PRESET_BUDGETS_MS[args.preset]

    if args.dry_run:
        print("live_recall: dry run")
        print(f"windows   {len(wavs)} imported, WAVs found and sha256 verified")
        print("build     " + ("(skipped: --opt-profile given)" if args.opt_profile else shlex.join(BUILD_CMD)))
        print("collector " + shlex.join(collector_args(binary, "<stage>", args.preset, args.repeat, threads, "<run.json>")))
        return EXIT_OK

    if not args.opt_profile:
        print(f"live_recall: building opt_profile ({shlex.join(BUILD_CMD)})", flush=True)
        proc = subprocess.run(BUILD_CMD, cwd=str(REPO))
        if proc.returncode != 0:
            raise UsageError(f"cargo build failed (exit {proc.returncode})")
    if not Path(binary).is_file():
        raise UsageError(f"opt_profile binary not found: {binary}")

    with tempfile.TemporaryDirectory(prefix="live_recall_") as tmp:
        stage = Path(tmp) / "stage"
        for w, wav in wavs:
            link = stage / w["file"]
            link.parent.mkdir(parents=True, exist_ok=True)
            os.symlink(str(wav.resolve()), str(link))
        run_path = str(Path(tmp) / "run.json")
        print(
            f"live_recall: decoding {len(wavs)} windows: unlimited + candidates, then {budget} ms x{args.repeat}",
            flush=True,
        )
        cmd = collector_args(binary, str(stage), args.preset, args.repeat, threads, run_path)
        proc = subprocess.run(cmd, cwd=str(REPO), stdout=subprocess.DEVNULL)
        if proc.returncode != 0:
            raise UsageError(f"opt_profile exited {proc.returncode}: {shlex.join(cmd)}")
        run = load_json(run_path, "run file")
        if not (run.get("host") or {}).get("ft8lib_available", True):
            raise UsageError("opt_profile was built without ft8_lib (stub build): the reference leg is empty")
        if args.keep_run:
            shutil.copyfile(run_path, args.keep_run)
        return score_and_print(manifest, run, budget, args.json, args.misses)


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="live_recall.py",
        description="PAN-533: shipped-pipeline recall against jt9 on off-air windows, misses by stage (local only).",
    )
    sub = p.add_subparsers(dest="command")

    t = sub.add_parser("truth", help="import jt9 truth into a live-air manifest")
    t.add_argument("--manifest", required=True)
    t.add_argument("--wav-dir", action="append", help="directory holding the WAVs (repeatable)")
    t.add_argument("--jt9", help="path to the jt9 binary")
    t.add_argument("--jt9-output-dir", help="read <dir>/<file stem>.txt instead of running jt9")
    t.add_argument("--ft8code", help="path to ft8code (default: next to jt9 when present)")
    t.add_argument("--jt9-label", help="operator label for the jt9 build, e.g. 'wsjtx 2.7.0'")

    l = sub.add_parser("list", help="print a live-air set and its truth")
    l.add_argument("--manifest", required=True)

    s = sub.add_parser("score", help="score an opt_profile run file against a set")
    s.add_argument("--manifest", required=True)
    s.add_argument("--run", required=True)
    s.add_argument("--budget", type=int, help="headline budget in ms (default: the run's station preset budget)")
    s.add_argument("--json", help="write the report as JSON here")
    s.add_argument("--misses", action="store_true", help="print one MISS line per missed truth")

    r = sub.add_parser("run", help="stage the WAVs, run opt_profile in the shipped config, then score")
    r.add_argument("--manifest", required=True)
    r.add_argument("--wav-dir", action="append")
    r.add_argument("--preset", default="deep", help="station preset (eco, standard, deep; default deep)")
    r.add_argument("--repeat", type=int, default=3, help="passes at the preset budget (default 3)")
    r.add_argument("--threads", type=int, default=None, help="rayon threads (default: os.cpu_count())")
    r.add_argument("--opt-profile", help="use this opt_profile binary instead of building one")
    r.add_argument("--keep-run", help="copy the run file here")
    r.add_argument("--json", help="write the report as JSON here")
    r.add_argument("--misses", action="store_true")
    r.add_argument("--dry-run", action="store_true", help="print the plan and exit")
    return p


def main(argv: Optional[List[str]] = None) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        return EXIT_USAGE if exc.code else EXIT_OK
    if not args.command:
        parser.print_help()
        return EXIT_USAGE
    handlers = {"truth": cmd_truth, "list": cmd_list, "score": cmd_score, "run": cmd_run}
    try:
        return handlers[args.command](args)
    except UsageError as exc:
        print(f"live_recall: {exc}", file=sys.stderr)
        return EXIT_USAGE


if __name__ == "__main__":
    sys.exit(main())
