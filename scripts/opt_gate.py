#!/usr/bin/env python3
"""opt_gate.py — the PAN-582 local decoder cost gate (internal tool;
standard library only, Python 3.9+).

One command that proves a decoder change is cheaper and decodes the same
signals:

  python3 scripts/opt_gate.py run [--base REV] [--head REV] ...

builds two decoder revisions (or runs two config variants of one build
with --same-build), decodes a directory of 12 kHz mono recordings through
the shipped window path at every budget, and prints a base-versus-head
report. `compare` takes two (sets of) collector result files instead:

  python3 scripts/opt_gate.py compare --base base.json --head head.json

The report covers delivered, reference and native decode counts, lost and
gained decodes, SNR and frequency differences on shared decodes, CPU
time, wall time and instructions per window on one rayon worker, the
summed per-stage budget report and, behind the run flag --counters, the
BP iteration histogram and the fallback-sweep success positions.

The gate itself is the unlimited-budget sets: it exits 1 when the
reference, native or delivered set loses a decode, or a shared decode's
SNR moves by more than 0.1 dB or its frequency by more than 0.1 Hz,
unless --accept names that difference. Gained decodes and every budgeted
pass are reported and never fail.

Exit status: 0 = pass, 1 = gate failure, 2 = usage, identity or
environment error.

Local-only, like the research harness: never wired into required CI.
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path

SNR_TOLERANCE_DB = 0.1
FREQ_TOLERANCE_HZ = 0.1
KIND = "pancetta-opt-gate-run"
SCHEMA = 1
DEFAULT_REPEAT = 3
DEFAULT_THREADS = 1
FT8_DEFAULT_BUDGETS = [0, 1000, 250]
FT4_DEFAULT_BUDGETS = [0, 800, 250]
PRODUCTION_FT8_WINDOW = 162_000
PRODUCTION_FT4_WINDOW = 84_000
SETS = ("reference", "native", "delivered")

EXIT_OK = 0
EXIT_GATE_FAILURE = 1
EXIT_USAGE = 2


class UsageError(Exception):
    """Exit 2: bad invocation, identity mismatch or environment error."""


# ---------------------------------------------------------------------------
# loading and identity


def load_run(path: str) -> dict:
    p = Path(path)
    if not p.exists():
        raise UsageError(f"input missing: {path}")
    raw = p.read_bytes()
    if not raw.strip():
        raise UsageError(f"input empty: {path}")
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as e:
        raise UsageError(f"input {path} is not valid JSON: {e}") from e
    if not isinstance(data, dict) or data.get("kind") != KIND:
        raise UsageError(f"input {path} is not an opt-gate run file (kind {KIND})")
    if data.get("schema") != SCHEMA:
        raise UsageError(f"input {path} has schema {data.get('schema')!r}, expected {SCHEMA}")
    if not data.get("passes"):
        raise UsageError(f"input {path} holds no passes")
    if not data.get("host") or not data.get("config"):
        raise UsageError(f"input {path} lacks host or config identity")
    return data


def check_side_runs_agree(side: str, runs: list) -> None:
    revisions = {str(r.get("revision")) for r in runs}
    if len(revisions) != 1:
        raise UsageError(f"the runs on the {side} side disagree on revision: {sorted(revisions)}")


# Values that may differ between the two sides (config variants, different
# builds) but never between the runs of one side: one side is one binary
# run with one configuration. bp_early_stop is the PAN-585 LDPC early-stop
# switch (`opt_profile --bp-early-stop on|off`).
WITHIN_SIDE_CONFIG_KEYS = ("ldpc_iterations", "bp_early_stop")
WITHIN_SIDE_HOST_KEYS = ("rustc",)


def check_identity(base_runs: list, head_runs: list) -> None:
    """Every run on both sides against base run 1 (platform, host,
    collector, config and corpus), and every run against its own side's
    run 1 on the values that may differ only between sides."""
    reference = base_runs[0]
    for side, runs in (("base", base_runs), ("head", head_runs)):
        first = runs[0]
        for n, run in enumerate(runs, start=1):
            try:
                _check_pair_identity(reference, run)
            except UsageError as e:
                if run is first:
                    raise
                raise UsageError(f"{side} run {n}: {e}") from e
            for key in WITHIN_SIDE_CONFIG_KEYS:
                a, b = first["config"].get(key), run["config"].get(key)
                if a != b:
                    raise UsageError(
                        f"the runs on the {side} side disagree on config {key}: "
                        f"run 1 {a!r} != run {n} {b!r}"
                    )
            for key in WITHIN_SIDE_HOST_KEYS:
                a, b = first["host"].get(key), run["host"].get(key)
                if a != b:
                    raise UsageError(
                        f"the runs on the {side} side disagree on host {key}: "
                        f"run 1 {a!r} != run {n} {b!r}"
                    )


def _check_pair_identity(one: dict, two: dict) -> None:
    if one.get("collector_id") != two.get("collector_id"):
        raise UsageError(
            "collector id mismatch: "
            f"{one.get('collector_id')!r} != {two.get('collector_id')!r} "
            "(both sides must run the same opt_profile collector)"
        )
    for key in ("os", "arch", "cpu_model"):
        a, b = one["host"].get(key), two["host"].get(key)
        if a != b:
            raise UsageError(
                f"platform mismatch on {key}: {a!r} != {b!r}; "
                "the gate must compare builds on one platform"
            )
    for key in ("rayon_threads", "ft8lib_available", "debug_assertions"):
        a, b = one["host"].get(key), two["host"].get(key)
        if a != b:
            raise UsageError(f"host mismatch on {key}: {a!r} != {b!r}")
    # ldpc_iterations, bp_early_stop, revision and rustc may differ between
    # sides (config variants, different builds); ldpc_iterations, revision
    # and rustc print in the header instead.
    for key in ("protocol", "mode", "window", "budgets_ms", "budget_anchor", "ap_context"):
        a, b = one["config"].get(key), two["config"].get(key)
        if a != b:
            raise UsageError(f"config mismatch on {key}: {a!r} != {b!r}")
    a_recs = one.get("recordings") or []
    b_recs = two.get("recordings") or []
    a_paths = [r["path"] for r in a_recs]
    b_paths = [r["path"] for r in b_recs]
    if a_paths != b_paths:
        first = next((x for x, y in zip(a_paths, b_paths) if x != y), "count")
        raise UsageError(
            f"corpus mismatch: base has {len(a_paths)} recordings, head has "
            f"{len(b_paths)} (first difference: {first})"
        )
    for a, b in zip(a_recs, b_recs):
        for key in ("sha256", "samples", "decoded_samples"):
            if a.get(key) != b.get(key):
                raise UsageError(f"corpus mismatch on {a['path']}: {key} differs")


def check_unlimited_present(run: dict) -> None:
    budgets = run["config"].get("budgets_ms") or []
    if 0 not in budgets:
        raise UsageError("the gate needs the unlimited budget (budgets_ms lacks 0)")


# ---------------------------------------------------------------------------
# decode-set comparison


def keyed_set(windows: list, which: str) -> dict:
    """Every decode of one set, keyed by '<recording>::<text>'. A text
    that repeats within one recording is matched in frequency order and
    suffixed '#n'."""
    out: dict = {}
    counts: dict = {}
    for window in windows:
        path = window["path"]
        entries = window.get(which) or []
        ordered = sorted(entries, key=lambda e: (e.get("freq_hz", 0.0), e.get("dt_s", 0.0)))
        for entry in ordered:
            text = entry["text"]
            counts[(path, text)] = counts.get((path, text), 0) + 1
            n = counts[(path, text)]
            key = f"{path}::{text}" if n == 1 else f"{path}::{text}#{n}"
            out.setdefault(key, entry)
    return out


def accepted_name(key: str) -> str:
    """The acceptance name of a keyed difference: recording::text, with
    any '#n' disambiguation suffix stripped."""
    if "::" not in key:
        return key
    recording, text = key.split("::", 1)
    if "#" in text:
        head, _, tail = text.partition("#")
        if tail.isdigit():
            text = head
    return f"{recording}::{text}"


def _over_tolerance(value: float, tolerance: float) -> bool:
    """Strictly over tolerance, with a full-precision epsilon so a
    difference that computes to exactly the tolerance passes."""
    return value > tolerance + 1e-9


def gate_failures(base_pass: dict, head_pass: dict) -> list:
    """Every gate-relevant difference at the unlimited budget:
    (kind, set, key, base_entry, head_entry_or_None)."""
    failures = []
    for which in SETS:
        base_set = keyed_set(base_pass["windows"], which)
        head_set = keyed_set(head_pass["windows"], which)
        for key in sorted(set(base_set) - set(head_set)):
            failures.append(("lost", which, key, base_set[key], None))
        for key in sorted(set(base_set) & set(head_set)):
            a, b = base_set[key], head_set[key]
            if _over_tolerance(abs(b["snr_db"] - a["snr_db"]), SNR_TOLERANCE_DB) or _over_tolerance(
                abs(b["freq_hz"] - a["freq_hz"]), FREQ_TOLERANCE_HZ
            ):
                failures.append(("shift", which, key, a, b))
    failures.sort(key=lambda f: (f[1], f[2]))
    return failures


def gained_lines(base_pass: dict, head_pass: dict) -> list:
    lines = []
    for which in SETS:
        base_set = keyed_set(base_pass["windows"], which)
        head_set = keyed_set(head_pass["windows"], which)
        for key in sorted(set(head_set) - set(base_set)):
            e = head_set[key]
            lines.append(
                f"    GAINED  {which}  {key}  \"{e['text']}\"  "
                f"(head {e['snr_db']:.1f} dB, {e['freq_hz']:.1f} Hz)"
            )
    return lines


def failure_line(kind: str, which: str, key: str, a: dict, b) -> str:
    if kind == "lost":
        return (
            f"    LOST   {which}  {key}  \"{a['text']}\"  "
            f"(base {a['snr_db']:.1f} dB, {a['freq_hz']:.1f} Hz)"
        )
    dsnr = b["snr_db"] - a["snr_db"]
    dfreq = b["freq_hz"] - a["freq_hz"]
    if abs(dsnr) > SNR_TOLERANCE_DB:
        return (
            f"    SHIFT  {which}  {key}  \"{a['text']}\"  "
            f"SNR {dsnr:+.2f} dB (limit {SNR_TOLERANCE_DB:.2f})"
        )
    return (
        f"    SHIFT  {which}  {key}  \"{a['text']}\"  "
        f"freq {dfreq:+.2f} Hz (limit {FREQ_TOLERANCE_HZ:.2f})"
    )


def set_shifts(base_pass: dict, head_pass: dict, which: str) -> tuple:
    """(max |dSNR|, max |dfreq|, shared count) over one set."""
    base_set = keyed_set(base_pass["windows"], which)
    head_set = keyed_set(head_pass["windows"], which)
    shared = set(base_set) & set(head_set)
    max_snr = 0.0
    max_freq = 0.0
    for key in shared:
        a, b = base_set[key], head_set[key]
        max_snr = max(max_snr, abs(b["snr_db"] - a["snr_db"]))
        max_freq = max(max_freq, abs(b["freq_hz"] - a["freq_hz"]))
    return max_snr, max_freq, len(shared)


def budgeted_diff_names(base_passes: list, head_passes: list) -> tuple:
    """(lost, gained): keys in every base run and no head run, and the
    reverse (over all three sets). Budgeted, so reported, never failed."""
    lost, gained = [], []
    for which in SETS:
        base_sets = [frozenset(keyed_set(p["windows"], which)) for p in base_passes]
        head_sets = [frozenset(keyed_set(p["windows"], which)) for p in head_passes]
        if not base_sets or not head_sets:
            continue
        every_base = base_sets[0].intersection(*base_sets[1:])
        every_head = head_sets[0].intersection(*head_sets[1:])
        any_head = head_sets[0].union(*head_sets[1:])
        any_base = base_sets[0].union(*base_sets[1:])
        for key in sorted(every_base - any_head):
            lost.append(f"{which} {key}")
        for key in sorted(every_head - any_base):
            gained.append(f"{which} {key}")
    return lost, gained


# ---------------------------------------------------------------------------
# cost and stage aggregation


def runs_for_budget(runs: list, budget_ms: int) -> list:
    out = []
    for run in runs:
        for p in run["passes"]:
            if p.get("budget_ms") == budget_ms:
                out.append(p)
    return out


def median(values: list) -> float:
    if not values:
        return float("nan")
    vs = sorted(values)
    n = len(vs)
    return vs[n // 2] if n % 2 else (vs[n // 2 - 1] + vs[n // 2]) / 2.0


def percentile(values: list, q: float) -> float:
    if not values:
        return float("nan")
    vs = sorted(values)
    idx = max(min(int(math.ceil(q * len(vs))) - 1, len(vs) - 1), 0)
    return vs[idx]


def _windows_cpu(passes: list) -> list:
    out = []
    for p in passes:
        for w in p["windows"]:
            cpu = w.get("cpu_ms")
            if cpu is not None and not math.isnan(cpu):
                out.append(cpu)
    return out


def _run_mean_cpus(passes: list) -> list:
    """Mean CPU per window, one value per run."""
    out = []
    for p in passes:
        cpus = [
            w.get("cpu_ms")
            for w in p["windows"]
            if w.get("cpu_ms") is not None and not math.isnan(w.get("cpu_ms"))
        ]
        if cpus:
            out.append(sum(cpus) / len(cpus))
    return out


def _walls(passes: list) -> list:
    return [w.get("wall_ms", 0.0) for p in passes for w in p["windows"]]


def _instructions(passes: list) -> list:
    return [
        w["instructions"]
        for p in passes
        for w in p["windows"]
        if w.get("instructions") is not None
    ]


def _multiplexed_reason(label: str, passes: list) -> str:
    """'<label> N of M windows' when any window's counter was multiplexed
    (PMU overcommitted, time_running < time_enabled), else ''."""
    windows = [w for p in passes for w in p["windows"]]
    muxed = sum(1 for w in windows if w.get("instructions_multiplexed"))
    return f"{label} {muxed} of {len(windows)} windows" if muxed else ""


def instructions_reason(run: dict) -> str:
    instr = (run.get("host") or {}).get("instructions") or {}
    if instr.get("available"):
        return ""
    return instr.get("reason") or "counter unavailable"


def cost_lines(base_runs: list, head_runs: list, base_passes: list, head_passes: list) -> list:
    lines = ["  cost per window                    base            head            change"]
    b_cpu = _run_mean_cpus(base_passes)
    h_cpu = _run_mean_cpus(head_passes)
    if b_cpu and h_cpu:
        b_med, h_med = median(b_cpu), median(h_cpu)
        change = ((h_med - b_med) / b_med * 100.0) if b_med else float("nan")
        lines.append(
            f"    CPU (median run)       {b_med:9.0f} ms {h_med:9.0f} ms "
            f"{change:+7.1f}%   (min {min(b_cpu):.0f}/{min(h_cpu):.0f}, "
            f"max {max(b_cpu):.0f}/{max(h_cpu):.0f})"
        )
    else:
        lines.append("    CPU (median run)       unavailable (missing or NaN cpu_ms)")
    b_wall, h_wall = _walls(base_passes), _walls(head_passes)
    if b_wall and h_wall:
        lines.append(
            f"    wall mean / p95        {sum(b_wall) / len(b_wall):4.0f} / "
            f"{percentile(b_wall, 0.95):4.0f} ms  "
            f"{sum(h_wall) / len(h_wall):4.0f} / {percentile(h_wall, 0.95):4.0f} ms"
        )
    b_instr, h_instr = _instructions(base_passes), _instructions(head_passes)
    muxed = [
        r for r in (_multiplexed_reason("base", base_passes),
                    _multiplexed_reason("head", head_passes)) if r
    ]
    if muxed:
        # A multiplexed window has no complete count; comparing the rest
        # would compare different window sets (or scheduling luck) as if
        # they were whole measurements.
        lines.append(
            "    instructions           unavailable: multiplexed counter "
            f"(time_running < time_enabled) in {', '.join(muxed)}"
        )
    elif b_instr and h_instr:
        b_med, h_med = median(b_instr), median(h_instr)
        change = ((h_med - b_med) / b_med * 100.0) if b_med else float("nan")
        lines.append(
            f"    instructions           {b_med:11.0f}     {h_med:11.0f}     {change:+7.1f}%"
        )
    else:
        reason = instructions_reason(base_runs[0]) or instructions_reason(head_runs[0])
        lines.append(f"    instructions           unavailable: {reason}")
    return lines


def stage_rows(passes: list) -> list:
    """(label, elapsed_ms, done, skipped) summed over windows and passes."""
    rows: dict = {}
    order: list = []
    for p in passes:
        for w in p["windows"]:
            for label, ms, done, skipped in w.get("stages") or []:
                if label not in rows:
                    rows[label] = [0, 0, 0]
                    order.append(label)
                rows[label][0] += ms
                rows[label][1] += done
                rows[label][2] += skipped
    return [(label, *rows[label]) for label in order]


def median_run_stage_rows(passes: list) -> list:
    """(label, elapsed_ms, done, skipped) summed over windows within each
    run, then the per-label median over runs (a run without the label
    counts as 0), rounded to whole numbers."""
    per_run = [{label: rest for label, *rest in stage_rows([p])} for p in passes]
    order: list = []
    for rows in per_run:
        for label in rows:
            if label not in order:
                order.append(label)
    out = []
    for label in order:
        cols = []
        for i in range(3):
            values = [rows[label][i] if label in rows else 0 for rows in per_run]
            cols.append(int(round(median(values))))
        out.append((label, *cols))
    return out


def stage_table(base_passes: list, head_passes: list) -> list:
    b = median_run_stage_rows(base_passes)
    h = {label: rest for label, *rest in median_run_stage_rows(head_passes)}
    b_labels = {label for label, *_ in b}
    lines = [
        "  stages (sum over windows, per-label median over runs)   base ms  head ms  base done/skipped  head done/skipped"
    ]
    for label, ms, done, skipped in b:
        shown = label
        if label == "fft-fallback":
            shown = "fft-fallback (inside S1/S2; sweep trials done)"
        hrow = h.get(label)
        if hrow is None:
            lines.append(
                f"    {shown:<44} {ms:7}        -   {done}/{skipped:6}               -"
            )
        else:
            lines.append(
                f"    {shown:<44} {ms:7} {hrow[0]:8}   {done}/{skipped:6}     {hrow[1]}/{hrow[2]}"
            )
    for label, rest in h.items():
        if label not in b_labels:
            lines.append(
                f"    {label:<44} {'-':>7} {rest[0]:8}                  -   {rest[1]}/{rest[2]}"
            )
    return lines


# ---------------------------------------------------------------------------
# report


def render_report(base_runs: list, head_runs: list, accepted: dict, counters_requested: bool):
    """(report_text, exit_code)."""
    base, head = base_runs[0], head_runs[0]
    lines = ["pancetta decoder cost gate (PAN-582)"]
    lines.append(
        f"  base   {_short(base)} ({_build_origin(base_runs, 'base')})        "
        f"head  {_short(head)} ({_build_origin(head_runs, 'head')})"
    )
    cfg = base["config"]
    recs = base.get("recordings") or []
    budgets = cfg.get("budgets_ms") or []
    window = str(cfg.get("window", "recorded"))
    samples = sorted({r.get("decoded_samples") for r in recs})
    lines.append(
        f"  corpus {len(recs)} recordings, {cfg.get('protocol')}, window {window} "
        f"({', '.join(str(s) for s in samples)} samples)"
    )
    prod = PRODUCTION_FT4_WINDOW if cfg.get("protocol") == "ft4" else PRODUCTION_FT8_WINDOW
    if window == "recorded" and samples and max(samples) > prod:
        lines.append(
            f"         note: the station decodes {prod}-sample "
            f"{cfg.get('protocol', '').upper()} windows; --window production matches it"
        )
    host = base["host"]
    lines.append(
        f"  host   {host.get('arch')} {host.get('os')}, {host.get('cpu_model')}, "
        f"{host.get('rayon_threads')} rayon worker"
        f"{'s' if host.get('rayon_threads') != 1 else ''}, "
        f"{len(base_runs)} run{'s' if len(base_runs) != 1 else ''} per side (alternating)"
    )
    lines.append(
        "  path   ft8_lib reference pass overlapped with the budgeted native pass, "
        "merge, hash-twin drop;"
    )
    lines.append(
        f"         neutral AP context; deadline = window dispatch + budget; "
        f"ldpc base {base['config'].get('ldpc_iterations')} / "
        f"head {head['config'].get('ldpc_iterations')}"
    )
    lines.append("")

    diff_lines = []
    gained_lines_all = []
    accepted_lines_all = []
    failures: list = []
    unaccepted: list = []
    n_accepted = 0
    for budget_ms in budgets:
        base_passes = runs_for_budget(base_runs, budget_ms)
        head_passes = runs_for_budget(head_runs, budget_ms)
        if not base_passes or not head_passes:
            continue
        if budget_ms == 0:
            lines.append("== unlimited (gate) ==")
            lines.append("  decodes        base   head")
            for which in SETS:
                b = sum(len(w.get(which) or []) for w in base_passes[0]["windows"])
                h = sum(len(w.get(which) or []) for w in head_passes[0]["windows"])
                lines.append(f"    {which:<12} {b:5}  {h:5}")
            _check_unlimited_agreement(base_runs, "base")
            _check_unlimited_agreement(head_runs, "head")
            failures = gate_failures(base_passes[0], head_passes[0])
            unaccepted = [f for f in failures if accepted_name(f[2]) not in accepted]
            n_accepted = len(failures) - len(unaccepted)
            gained = gained_lines(base_passes[0], head_passes[0])
            lost_count = len([f for f in unaccepted if f[0] == "lost"])
            shared_total = sum(set_shifts(base_passes[0], head_passes[0], w)[2] for w in SETS)
            max_snr = max(set_shifts(base_passes[0], head_passes[0], w)[0] for w in SETS)
            max_freq = max(set_shifts(base_passes[0], head_passes[0], w)[1] for w in SETS)
            lines.append(
                f"  lost {lost_count}  gained {len(gained)}  shared {shared_total}: "
                f"max |dSNR| {max_snr:.2f} dB, max |dfreq| {max_freq:.2f} Hz"
            )
            lines.extend(cost_lines(base_runs, head_runs, base_passes, head_passes))
            lines.extend(stage_table(base_passes, head_passes))
            b_exh = sum(1 for w in base_passes[0]["windows"] if w.get("budget_exhausted"))
            h_exh = sum(1 for w in head_passes[0]["windows"] if w.get("budget_exhausted"))
            lines.append(f"  budget exhausted windows  {b_exh} / {h_exh}")
            lines.extend(budget_counters(base_passes, head_passes, budget_ms))
            lines.append("")
            diff_lines = [
                failure_line(kind, which, key, a, b)
                for (kind, which, key, a, b) in failures
                if accepted_name(key) not in accepted
            ]
            accepted_lines_all = [
                _accepted_line(f)
                for f in failures
                if accepted_name(f[2]) in accepted
            ]
            gained_lines_all = gained
        else:
            lines.append(f"== {budget_ms} ms ==")
            for which in SETS:
                b_counts = [sum(len(w.get(which) or []) for w in p["windows"]) for p in base_passes]
                h_counts = [sum(len(w.get(which) or []) for w in p["windows"]) for p in head_passes]
                lines.append(
                    f"  decodes (min/median/max over runs) {which:<12} base "
                    f"{min(b_counts)}/{median(b_counts):.0f}/{max(b_counts)}  head "
                    f"{min(h_counts)}/{median(h_counts):.0f}/{max(h_counts)}"
                )
            lost, gained = budgeted_diff_names(base_passes, head_passes)
            lines.append(
                "  lost (in every base run, in no head run): " + ("; ".join(lost) or "none")
            )
            lines.append(
                "  gained (in every head run, in no base run): " + ("; ".join(gained) or "none")
            )
            # Shared decodes of run i on each side, paired in run order.
            # Budgeted, so the shift is reported, never failed.
            pairs = list(zip(base_passes, head_passes))
            shifts = [[set_shifts(bp, hp, w) for w in SETS] for bp, hp in pairs]
            shared_counts = [sum(s[2] for s in run) for run in shifts]
            max_snr = max(s[0] for run in shifts for s in run)
            max_freq = max(s[1] for run in shifts for s in run)
            lines.append(
                f"  shared (min/median/max over run pairs) {min(shared_counts)}/"
                f"{median(shared_counts):.0f}/{max(shared_counts)}: "
                f"max |dSNR| {max_snr:.2f} dB, max |dfreq| {max_freq:.2f} Hz"
            )
            lines.extend(cost_lines(base_runs, head_runs, base_passes, head_passes))
            lines.extend(stage_table(base_passes, head_passes))
            b_exh = [sum(1 for w in p["windows"] if w.get("budget_exhausted")) for p in base_passes]
            h_exh = [sum(1 for w in p["windows"] if w.get("budget_exhausted")) for p in head_passes]
            lines.append(
                f"  budget exhausted windows  base {min(b_exh)}-{max(b_exh)}  "
                f"head {min(h_exh)}-{max(h_exh)}"
            )
            lines.extend(budget_counters(base_passes, head_passes, budget_ms))
            lines.append("")

    # Counters.
    lines.extend(counters_lines(base_runs, head_runs, counters_requested))

    lines.append("")
    # Gained decodes are always listed; accepted differences always say so.
    lines.extend(gained_lines_all)
    lines.extend(accepted_lines_all)
    resolved = {accepted_name(f[2]) for f in failures}
    unresolved = [name for name in accepted if name not in resolved]
    if unresolved:
        for name in unresolved:
            lines.append(f"  accepted difference not found: {name}")
        return "\n".join(lines) + "\n", EXIT_USAGE
    if not unaccepted:
        if n_accepted:
            lines.append(
                f"  RESULT: PASS ({n_accepted} accepted)  "
                "unlimited reference, native and delivered sets match"
            )
        else:
            lines.append(
                "  RESULT: PASS  unlimited reference, native and delivered sets match"
            )
        return "\n".join(lines) + "\n", EXIT_OK
    lines.append(f"  RESULT: FAIL  {len(unaccepted)} differences in the unlimited sets")
    lines.extend(diff_lines)
    lines.append('  Accept a named difference with --accept "<recording>::<text>"')
    return "\n".join(lines) + "\n", EXIT_GATE_FAILURE


def _accepted_line(failure) -> str:
    kind, which, key, a, b = failure
    line = failure_line(kind, which, key, a, b)
    if kind == "lost":
        return line.replace("    LOST", "    ACCEPTED lost", 1)
    return line.replace("    SHIFT", "    ACCEPTED shift", 1)


def _build_origin(runs: list, side: str) -> str:
    rev = str(runs[0].get("revision", "unknown"))
    if rev == "working-tree":
        return "working-tree build"
    return "worktree build"


def _short(run: dict) -> str:
    return str(run.get("revision", "unknown"))[:8]


def _check_unlimited_agreement(runs: list, side: str) -> None:
    """The unlimited sets of every run on one side must hold the same
    decodes with the same SNR and frequency (within the gate's
    tolerances) as run 1: the gate compares run 1 of each side, so a
    later run that drifts would otherwise go unseen."""
    passes = runs_for_budget(runs, 0)
    for which in SETS:
        sets = [keyed_set(p["windows"], which) for p in passes]
        for n, other in enumerate(sets[1:], start=2):
            if set(other) != set(sets[0]):
                raise UsageError(f"unlimited set drifted between runs on the {side} side")
            for key in sorted(sets[0]):
                a, b = sets[0][key], other[key]
                if _over_tolerance(abs(b["snr_db"] - a["snr_db"]), SNR_TOLERANCE_DB) or _over_tolerance(
                    abs(b["freq_hz"] - a["freq_hz"]), FREQ_TOLERANCE_HZ
                ):
                    raise UsageError(
                        f"unlimited {which} decode {key} drifted between runs on the "
                        f"{side} side: run 1 {a['snr_db']:.2f} dB {a['freq_hz']:.2f} Hz, "
                        f"run {n} {b['snr_db']:.2f} dB {b['freq_hz']:.2f} Hz"
                    )


def budget_counters(base_passes: list, head_passes: list, budget_ms: int) -> list:
    """Per-side counter histograms for one budget section, when the runs
    carry snapshots."""
    lines = []
    base_snap = _snapshot_passes(base_passes)
    head_snap = _snapshot_passes(head_passes)
    if base_snap is None and head_snap is None:
        return lines
    label = "unlimited" if budget_ms == 0 else f"{budget_ms} ms"
    for side, snap in (("base", base_snap), ("head", head_snap)):
        if snap is None:
            lines.append(
                f"  counters ({side}, {label}): unavailable (build lacks decode-counters)"
            )
            continue
        lines.append(f"  counters ({side}, {label}) BP runs histogram:")
        lines.extend(_bp_histogram_lines(snap))
        lines.append(f"    sweeps started {snap.get('sweeps_started', 0)}")
        lines.append(f"    sweep success trial ordinals: {_trial_line(snap)}")
        lines.append(f"    sweep success grid (dt x df): {_grid_line(snap)}")
    return lines


def counters_lines(base_runs: list, head_runs: list, counters_requested: bool) -> list:
    base_snap = _snapshot(base_runs)
    head_snap = _snapshot(head_runs)
    have = base_snap is not None or head_snap is not None
    if not counters_requested and not have:
        return ["  counters: off (pass --counters)"]
    lines = []
    for label, snap in (("base", base_snap), ("head", head_snap)):
        if snap is None:
            lines.append(f"  counters ({label}): unavailable (build lacks decode-counters)")
    return lines


def _snapshot_passes(passes: list):
    for p in passes:
        snap = p.get("counters")
        if isinstance(snap, dict):
            return snap
    return None


def _snapshot(runs: list):
    for run in runs:
        snap = _snapshot_passes(run["passes"])
        if snap is not None:
            return snap
    return None


def _bp_histogram_lines(snap: dict) -> list:
    # Cells are indexed by iteration minus one (record_bp's convention),
    # so bucket [a, b] covers cells a-1 .. b-1.
    buckets = [
        ("1", (1, 1)),
        ("2", (2, 2)),
        ("3-4", (3, 4)),
        ("5-8", (5, 8)),
        ("9-16", (9, 16)),
        ("17-32", (17, 32)),
        ("33-64", (33, 64)),
        ("65-128", (65, 128)),
        ("129+", (129, 256)),
    ]
    converged = snap.get("bp_converged_at") or []
    lines = []
    total = sum(converged) + (snap.get("bp_not_converged") or 0)
    for label, (lo, hi) in buckets:
        count = sum(
            converged[i] for i in range(lo - 1, min(hi, len(converged))) if i >= 0
        )
        lines.append(f"    iterations {label:>6}: {count}")
    lines.append(f"    not converged: {snap.get('bp_not_converged', 0)}")
    # PAN-585: BP iterations spent on runs that never converged; JSON from a
    # collector that predates the counter has no such key.
    failed = snap.get("bp_failed_iterations")
    lines.append(f"    failed iterations: {'n/a' if failed is None else failed}")
    lines.append(f"    continuation runs: {snap.get('bp_continuations', 0)}")
    lines.append(f"    total BP runs: {total}")
    return lines


def _trial_line(snap: dict) -> str:
    trials = snap.get("sweep_success_trial") or []
    parts = [f"{i + 1}:{c}" for i, c in enumerate(trials) if c]
    return ", ".join(parts) if parts else "none"


def _grid_line(snap: dict) -> str:
    grid = snap.get("sweep_success") or []
    parts = [
        f"[{dt},{df}]={count}"
        for dt, row in enumerate(grid)
        for df, count in enumerate(row)
        if count
    ]
    return ", ".join(parts) if parts else "none"


# ---------------------------------------------------------------------------
# accept handling


def load_accepts(accepts: list, accept_file) -> dict:
    """Accepted names, one per --accept and one per non-comment line of
    --accept-file ('#' starts a comment)."""
    accepted = {}
    for name in accepts:
        accepted[name.strip()] = None
    if accept_file:
        text = Path(accept_file).read_text(encoding="utf-8")
        for line in text.splitlines():
            stripped = line.split("#", 1)[0].strip()
            if stripped:
                accepted[stripped] = None
    return accepted


# ---------------------------------------------------------------------------
# compare subcommand


def cmd_compare(argv: list) -> int:
    base_paths: list = []
    head_paths: list = []
    accepts: list = []
    accept_file = None
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--base":
            i += 1
            while i < len(argv) and not argv[i].startswith("--"):
                base_paths.append(argv[i])
                i += 1
        elif a == "--head":
            i += 1
            while i < len(argv) and not argv[i].startswith("--"):
                head_paths.append(argv[i])
                i += 1
        elif a == "--accept":
            i += 1
            accepts.append(_need(argv, i, a))
            i += 1
        elif a == "--accept-file":
            i += 1
            accept_file = _need(argv, i, a)
            i += 1
        else:
            raise UsageError(f"compare: unknown argument {a!r}")
    if not base_paths or not head_paths:
        raise UsageError("compare needs --base RUN.json [...] and --head RUN.json [...]")
    accepted = load_accepts(accepts, accept_file)
    base_runs = [load_run(p) for p in base_paths]
    head_runs = [load_run(p) for p in head_paths]
    check_side_runs_agree("base", base_runs)
    check_side_runs_agree("head", head_runs)
    check_identity(base_runs, head_runs)
    check_unlimited_present(base_runs[0])
    report, code = render_report(base_runs, head_runs, accepted, counters_requested=False)
    sys.stdout.write(report)
    return code


def _need(argv: list, i: int, flag: str) -> str:
    if i >= len(argv):
        raise UsageError(f"{flag} needs a value")
    return argv[i]


# ---------------------------------------------------------------------------
# run subcommand


def cmd_run(argv: list) -> int:
    opts = {
        "base": None,
        "head": None,
        "same_build": False,
        "corpus": None,
        "protocol": "ft8",
        "window": "recorded",
        "budgets": None,
        "repeat": DEFAULT_REPEAT,
        "threads": DEFAULT_THREADS,
        "counters": False,
        "base_args": None,
        "head_args": None,
        "accept": [],
        "accept_file": None,
        "work_dir": "target/opt-gate",
        "dry_run": False,
    }
    i = 0
    while i < len(argv):
        a = argv[i]
        if a == "--base":
            i += 1
            opts["base"] = _need(argv, i, a)
        elif a == "--head":
            i += 1
            opts["head"] = _need(argv, i, a)
        elif a == "--same-build":
            opts["same_build"] = True
        elif a == "--corpus":
            i += 1
            opts["corpus"] = _need(argv, i, a)
        elif a == "--protocol":
            i += 1
            opts["protocol"] = _need(argv, i, a)
        elif a == "--window":
            i += 1
            opts["window"] = _need(argv, i, a)
        elif a == "--budgets":
            i += 1
            opts["budgets"] = _need(argv, i, a)
        elif a == "--repeat":
            i += 1
            opts["repeat"] = int(_need(argv, i, a))
        elif a == "--threads":
            i += 1
            opts["threads"] = int(_need(argv, i, a))
        elif a == "--counters":
            opts["counters"] = True
        elif a == "--base-args":
            i += 1
            opts["base_args"] = _need(argv, i, a)
        elif a == "--head-args":
            i += 1
            opts["head_args"] = _need(argv, i, a)
        elif a == "--accept":
            i += 1
            opts["accept"].append(_need(argv, i, a))
        elif a == "--accept-file":
            i += 1
            opts["accept_file"] = _need(argv, i, a)
        elif a == "--work-dir":
            i += 1
            opts["work_dir"] = _need(argv, i, a)
        elif a == "--dry-run":
            opts["dry_run"] = True
        else:
            raise UsageError(f"run: unknown argument {a!r}")
        i += 1

    repo = repo_root()
    if opts["base"] is None:
        opts["base"] = merge_base(repo)
    # --head absent means the working tree (uncommitted changes included);
    # --head REV (including HEAD) means that revision, built in a worktree.
    if opts["budgets"] is not None:
        parsed = []
        for token in str(opts["budgets"]).split(","):
            token = token.strip()
            if not token:
                continue
            parsed.append(0 if token.lower() == "unlimited" else int(token))
        if not parsed:
            raise UsageError("--budgets needs at least one budget")
        if 0 not in parsed:
            raise UsageError("the gate needs the unlimited budget")
        opts["budgets"] = parsed

    plan = plan_run(repo, opts)
    if opts["dry_run"]:
        for step in plan["steps"]:
            print(json.dumps(step))
        return EXIT_OK
    base_paths, head_paths, work_dir = execute_plan(repo, plan, opts)
    accepted = load_accepts(opts["accept"], opts["accept_file"])
    base_runs = [load_run(p) for p in base_paths]
    head_runs = [load_run(p) for p in head_paths]
    check_side_runs_agree("base", base_runs)
    check_side_runs_agree("head", head_runs)
    check_identity(base_runs, head_runs)
    check_unlimited_present(base_runs[0])
    report, code = render_report(base_runs, head_runs, accepted, counters_requested=opts["counters"])
    sys.stdout.write(report)
    (work_dir / "report.txt").write_text(report, encoding="utf-8")
    print(f"report written to {work_dir / 'report.txt'}")
    return code


def repo_root() -> Path:
    out = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True
    )
    if out.returncode != 0:
        raise UsageError("not a git repository (opt_gate.py run must run inside one)")
    return Path(out.stdout.strip())


def merge_base(repo: Path) -> str:
    out = subprocess.run(
        ["git", "merge-base", "HEAD", "origin/main"], cwd=repo, capture_output=True, text=True
    )
    if out.returncode != 0:
        raise UsageError("no origin/main to derive a base from; pass --base REV")
    return out.stdout.strip()


def _git(repo: Path, args: list) -> str:
    out = subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True)
    if out.returncode != 0:
        raise UsageError(f"git {' '.join(args)} failed: {(out.stderr or out.stdout).strip()}")
    return out.stdout


def manifest_text(repo: Path, rev: str, working_tree: bool) -> str:
    if working_tree:
        path = repo / "pancetta-ft8" / "Cargo.toml"
        if not path.exists():
            raise UsageError(f"missing {path}")
        return path.read_text(encoding="utf-8")
    return _git(repo, ["show", f"{rev}:pancetta-ft8/Cargo.toml"])


def manifest_declares_libc(text: str) -> bool:
    in_dev = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            table = stripped.strip("[]").strip().strip("'\"")
            in_dev = "dev-dependencies" in table
        elif in_dev and stripped.startswith("libc"):
            return True
    return False


def manifest_declares_feature(text: str, feature: str) -> bool:
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith(f"{feature} ="):
            return True
    return False


# PAN-585: the collector names library items PAN-585 added (the early-stop
# switch, the BP probe and its end line, bp_failed_iterations). A base whose
# library lacks them builds the copied collector with this cfg, which leaves
# those items out; the sources, and so the collector id, are unchanged.
PRE_PAN585_CFG = "opt_profile_pre_pan585"
PAN585_API_FILE = "pancetta-ft8/src/decode_counters.rs"
# The first PAN-585 item, and the last one the collector names (the probe's
# end line, which changed `disable_probe`'s return type).
PAN585_FIRST_MARKER = "bp_failed_iterations"
PAN585_API_MARKER = "pub const PROBE_END"


def pan585_api(repo: Path, rev: str) -> str:
    """How much of the PAN-585 library API `rev` carries: "full" (every item
    the collector names), "none" (predates PAN-585: build with the cfg), or
    "partial" (an unmerged PAN-585 commit the collector cannot build
    against either way)."""
    out = subprocess.run(
        ["git", "show", f"{rev}:{PAN585_API_FILE}"], cwd=repo, capture_output=True, text=True
    )
    text = out.stdout if out.returncode == 0 else ""
    if PAN585_API_MARKER in text:
        return "full"
    if PAN585_FIRST_MARKER in text:
        return "partial"
    return "none"


def build_command(features: list, cfgs: list) -> list:
    """The collector build: `cargo build`, or `cargo rustc` passing `--cfg`
    to the collector alone when `cfgs` is non-empty."""
    cmd = [
        "cargo",
        "rustc" if cfgs else "build",
        "--release",
        "--locked",
        "-p",
        "pancetta-ft8",
        "--example",
        "opt_profile",
    ]
    if features:
        cmd += ["--features"] + features
    if cfgs:
        cmd.append("--")
        for cfg in cfgs:
            cmd += ["--cfg", cfg]
    return cmd


def collector_sources(repo: Path, rev: str, working_tree: bool) -> list:
    """(relative path, contents) of the head's collector example."""
    prefix = "pancetta-ft8/examples/opt_profile/"
    if working_tree:
        root = repo / prefix
        out = []
        for path in sorted(root.rglob("*")):
            if path.is_file():
                out.append((str(path.relative_to(repo)), path.read_bytes()))
        return out
    listing = _git(
        repo, ["ls-tree", "-r", "--name-only", rev, "--", f"{prefix}"]
    ).splitlines()
    out = []
    for rel in sorted(listing):
        blob = subprocess.run(
            ["git", "show", f"{rev}:{rel}"], cwd=repo, capture_output=True
        )
        if blob.returncode == 0:
            out.append((rel, blob.stdout))
    return out


def write_collector(sources: list, wt: Path, dst: Path) -> None:
    """Replace the collector directory `dst` in worktree `wt` with exactly
    `sources` ((path relative to the repository root, contents))."""
    if not sources:
        raise UsageError("the head revision has no pancetta-ft8/examples/opt_profile collector")
    if dst.exists():
        shutil.rmtree(dst)
    for rel, contents in sources:
        path = wt / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)


def collector_id(sources: list) -> str:
    """sha256 over the sorted (path, contents) of the collector."""
    h = hashlib.sha256()
    for rel, contents in sorted(sources):
        h.update(rel.encode("utf-8"))
        h.update(contents)
    return h.hexdigest()


def budgets_flag(opts: dict) -> str:
    if opts["budgets"] is not None:
        return ",".join(str(b) for b in opts["budgets"])
    default = FT4_DEFAULT_BUDGETS if opts["protocol"] == "ft4" else FT8_DEFAULT_BUDGETS
    return ",".join(str(b) for b in default)


def plan_run(repo: Path, opts: dict) -> dict:
    steps = []
    # Absolute from here on: each build runs with its worktree as cwd, so a
    # relative CARGO_TARGET_DIR would land inside the worktree while the run
    # step looks for the binary relative to this process's cwd.
    work_dir = Path(opts["work_dir"]).resolve()
    head_working_tree = opts["head"] is None
    head_rev = opts["head"] or "working-tree"
    builds = ["head"] if opts["same_build"] else ["base", "head"]
    wts = {}
    head_text = manifest_text(repo, head_rev, head_working_tree)
    base_text = manifest_text(repo, opts["base"], False)
    for side in builds:
        rev = opts[side] if side == "base" else head_rev
        working_tree = side == "head" and head_working_tree
        if not working_tree:
            wt = work_dir / f"wt-{side}"
            wts[side] = str(wt)
            steps.append(
                {
                    "kind": "worktree",
                    "side": side,
                    "worktree": str(wt),
                    "revision": rev,
                    "command": f"git worktree add --detach --force {wt} {rev}",
                }
            )
            steps.append(
                {
                    "kind": "submodule",
                    "side": side,
                    "worktree": str(wt),
                    "command": f"fill pancetta-ft8/vendor/ft8_lib in {wt}",
                }
            )
            text = base_text if side == "base" else head_text
            if not manifest_declares_libc(text):
                raise UsageError(
                    f"base {rev} predates PAN-582: pancetta-ft8 has no libc dev-dependency"
                    if side == "base"
                    else f"{rev} predates PAN-582: pancetta-ft8 has no libc dev-dependency"
                )
            if side == "base":
                # Both sides must run the same collector: copy the head's
                # into the base worktree, from the head revision itself (or
                # the working tree when --head is absent), the same sources
                # collector_id hashes.
                steps.append(
                    {
                        "kind": "collector-copy",
                        "side": side,
                        "from": "head",
                        "revision": head_rev,
                        "working_tree": head_working_tree,
                        "to": f"{wt}/pancetta-ft8/examples/opt_profile",
                        "command": "copy the head's opt_profile collector into the base worktree",
                    }
                )
        else:
            if not manifest_declares_libc(head_text):
                raise UsageError(
                    f"the working tree predates PAN-582: pancetta-ft8 has no libc dev-dependency"
                )
        features = []
        if opts["counters"] and manifest_declares_feature(
            base_text if side == "base" else head_text, "decode-counters"
        ):
            features = ["decode-counters"]
        # The base builds the head's collector; against a pre-PAN-585
        # library it leaves out the PAN-585 items (PRE_PAN585_CFG).
        cfgs = []
        if side == "base":
            api = pan585_api(repo, opts["base"])
            if api == "partial":
                raise UsageError(
                    f"base {opts['base']} carries part of the PAN-585 collector API "
                    "(bp_failed_iterations without the probe end line); the collector "
                    "builds only against a base with all of it or none of it"
                )
            if api == "none":
                cfgs = [PRE_PAN585_CFG]
        build_cmd = " ".join(build_command(features, cfgs))
        env = f"CARGO_TARGET_DIR={work_dir}/target-{side}"
        if side == "head" and head_working_tree:
            cwd = str(repo)
            env = "CARGO_TARGET_DIR=default"
        else:
            cwd = wts[side]
        steps.append(
            {
                "kind": "build",
                "side": side,
                "cwd": cwd,
                "env": env,
                "features": features,
                "cfgs": cfgs,
                "command": build_cmd,
            }
        )
    cid = collector_id(collector_sources(repo, head_rev, head_working_tree))
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    runs_dir = work_dir / "runs" / stamp
    run_paths = {"base": [], "head": []}
    for i in range(opts["repeat"]):
        for side in ("base", "head"):
            side_working_tree = side == "head" and head_working_tree
            binary = _binary_path(work_dir, "head" if opts["same_build"] else side)
            if opts["same_build"] and head_working_tree:
                # The same-build case runs the head binary for both sides.
                binary = repo / "target" / "release" / "examples" / "opt_profile"
            elif side_working_tree:
                binary = repo / "target" / "release" / "examples" / "opt_profile"
            out = runs_dir / f"{side}.{i + 1}.json"
            run_paths[side].append(str(out))
            args = [
                str(binary),
                "--label",
                side,
                "--revision",
                str((opts["head"] or "working-tree") if opts["same_build"] else (opts[side] or "working-tree")),
                "--collector-id",
                cid,
                "--protocol",
                opts["protocol"],
                "--window",
                opts["window"],
                "--budgets",
                budgets_flag(opts),
                "--threads",
                str(opts["threads"]),
            ]
            if opts["corpus"]:
                args += ["--corpus", opts["corpus"]]
            side_args = opts["base_args"] if side == "base" else opts["head_args"]
            if side_args:
                args += side_args.split()
            args += ["--json", str(out)]
            steps.append(
                {"kind": "run", "side": side, "args": args, "command": " ".join(args)}
            )
    steps.append(
        {
            "kind": "compare",
            "base": run_paths["base"],
            "head": run_paths["head"],
            "command": "compare the two sides' result files",
        }
    )
    return {
        "steps": steps,
        "run_paths": run_paths,
        "work_dir": str(work_dir),
        "stamp": stamp,
        "collector_id": cid,
    }


def _binary_path(work_dir: Path, side: str) -> Path:
    return work_dir / f"target-{side}" / "release" / "examples" / "opt_profile"


def execute_plan(repo: Path, plan: dict, opts: dict) -> tuple:
    work_dir = Path(plan["work_dir"])
    runs_dir = work_dir / "runs" / plan["stamp"]
    runs_dir.mkdir(parents=True, exist_ok=True)
    worktree_of = {}
    for step in plan["steps"]:
        if step["kind"] == "worktree":
            worktree_of[step["side"]] = step["worktree"]
    for step in plan["steps"]:
        kind = step["kind"]
        if kind == "worktree":
            wt = Path(step["worktree"])
            wt.parent.mkdir(parents=True, exist_ok=True)
            out = subprocess.run(
                ["git", "worktree", "add", "--detach", "--force", str(wt), step["revision"]],
                cwd=repo,
                capture_output=True,
                text=True,
            )
            if out.returncode != 0:
                out = subprocess.run(
                    [
                        "git",
                        "-C",
                        str(wt),
                        "checkout",
                        "--detach",
                        "--force",
                        step["revision"],
                    ],
                    cwd=repo,
                    capture_output=True,
                    text=True,
                )
                if out.returncode != 0:
                    raise UsageError(
                        f"cannot prepare worktree {wt} at {step['revision']}: "
                        f"{(out.stderr or out.stdout).strip()}"
                    )
        elif kind == "submodule":
            fill_submodule(repo, Path(step["worktree"]))
        elif kind == "collector-copy":
            sources = collector_sources(repo, step["revision"], step["working_tree"])
            write_collector(sources, Path(worktree_of[step["side"]]), Path(step["to"]))
        elif kind == "build":
            env = dict(os.environ)
            env["CARGO_TARGET_DIR"] = str(work_dir / f"target-{step['side']}")
            cmd = build_command(step.get("features") or [], step.get("cfgs") or [])
            if step.get("cfgs"):
                print(
                    f"opt_gate: the {step['side']} library predates the PAN-585 collector "
                    f"API; building the same collector sources with "
                    f"{' '.join('--cfg ' + c for c in step['cfgs'])}",
                    file=sys.stderr,
                )
            cwd = step["cwd"]
            if cwd == str(repo):
                # The working-tree build uses the default target directory.
                env.pop("CARGO_TARGET_DIR", None)
            out = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
            if out.returncode != 0:
                tail = "\n".join((out.stderr or out.stdout).splitlines()[-25:])
                raise UsageError(f"cargo build failed for the {step['side']} side:\n{tail}")
        elif kind == "run":
            out = subprocess.run(step["args"], capture_output=True, text=True)
            if out.returncode != 0:
                tail = "\n".join((out.stderr or out.stdout).splitlines()[-25:])
                raise UsageError(f"collector run failed ({step['command']}):\n{tail}")
        elif kind == "compare":
            continue
    return plan["run_paths"]["base"], plan["run_paths"]["head"], work_dir


VENDOR_PATH = "pancetta-ft8/vendor/ft8_lib"
# Next to the vendor directory, never inside it: the ft8_lib commit the
# directory's contents were filled from.
VENDOR_STAMP = ".ft8_lib.opt-gate-commit"


def vendor_gitlink(wt: Path) -> str:
    """The ft8_lib commit the worktree's checked-out revision records."""
    fields = _git(wt, ["ls-tree", "HEAD", VENDOR_PATH]).split()
    if len(fields) < 3 or fields[1] != "commit":
        raise UsageError(f"{wt} records no {VENDOR_PATH} gitlink at HEAD")
    return fields[2]


def fill_submodule(repo: Path, wt: Path) -> None:
    """Fill pancetta-ft8/vendor/ft8_lib in a worktree with the commit its
    own revision's gitlink records: stream that commit out of the main
    checkout's submodule repository when it has it (fast, works without a
    remote), else `git submodule update --init`. Existing contents are
    reused only when the stamp says they came from that commit."""
    dst = wt / VENDOR_PATH
    stamp = dst.parent / VENDOR_STAMP
    sha = vendor_gitlink(wt)
    if dst.exists() and any(dst.iterdir()):
        if stamp.exists() and stamp.read_text(encoding="utf-8").strip() == sha:
            return
        # Another commit's contents, or contents of an unknown commit.
        shutil.rmtree(dst)
    if stamp.exists():
        stamp.unlink()
    source = repo / VENDOR_PATH
    have = None
    if (source / ".git").exists():
        have = subprocess.run(
            ["git", "-C", str(source), "cat-file", "-e", f"{sha}^{{commit}}"],
            capture_output=True,
            text=True,
        )
    if have is not None and have.returncode == 0:
        dst.mkdir(parents=True, exist_ok=True)
        archive = subprocess.Popen(
            ["git", "-C", str(source), "archive", sha], stdout=subprocess.PIPE
        )
        with tempfile.NamedTemporaryFile(suffix=".tar", delete=False) as tmp:
            assert archive.stdout is not None
            shutil.copyfileobj(archive.stdout, tmp)
            name = tmp.name
        archive.stdout.close()
        if archive.wait() != 0:
            os.unlink(name)
            raise UsageError(f"git archive {sha} failed in {source}")
        try:
            with tarfile.open(name) as tar:
                # filter="data" rejects path traversal and device
                # nodes; older Pythons (3.9 before .17) lack it.
                tar.extractall(dst, filter="data")
        except TypeError:
            with tarfile.open(name) as tar:
                tar.extractall(dst)
        os.unlink(name)
    else:
        out = subprocess.run(
            ["git", "-C", str(wt), "submodule", "update", "--init", VENDOR_PATH],
            capture_output=True,
            text=True,
        )
        if out.returncode != 0 or not (dst / "ft8").exists():
            raise UsageError(
                f"cannot fill {VENDOR_PATH} in {wt}: "
                "run git submodule update --init --recursive"
            )
    stamp.write_text(sha + "\n", encoding="utf-8")


def main(argv: list) -> int:
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(__doc__.strip())
        return EXIT_USAGE if not argv else EXIT_OK
    cmd = argv[0]
    try:
        if cmd == "compare":
            return cmd_compare(argv[1:])
        if cmd == "run":
            return cmd_run(argv[1:])
        raise UsageError(f"unknown subcommand {cmd!r} (expected run or compare)")
    except UsageError as e:
        print(f"opt_gate.py: {e}", file=sys.stderr)
        return EXIT_USAGE


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
