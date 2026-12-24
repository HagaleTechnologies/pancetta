#!/usr/bin/env python3
"""Summarise a pancetta headless `--replay` debug log (PAN-592).

Usage: python3 scripts/pan592_replay_summary.py <log> [<log2>]

Reads the stderr debug log of a headless `--replay` run and reports, per
decode window and in total, the native decode time, deadline overrun, the
budget stage rows (S1-floor, S2-rest, ap-retry, ap-retry-work), delivered and
native-added counts, and the delivered decodes that needed AP (ap > 0).
Given two logs it prints both summaries and a delta (second minus first).

The lines come from pancetta/src/coordinator/ft8.rs, logged per window in
this order:

    primary decode: elapsed=<ms>ms exhausted=<bool> stages=[("S1-floor", ms, done, skipped), ...]
    window timing: ... native=<ms>ms ... over_deadline=<ms>ms ...
    FT8 decoder: <total> messages decoded (<a> ft8lib + <b> native + <c> cross-seq)
    FT8 decoded: <text> (SNR: <snr>, freq: <hz>, ap=<level>)

A `primary decode:` line opens a window; the other lines attach to the most
recent window (one is opened if they come first). ANSI colour codes and
tracing prefixes are ignored. Standard library only.
"""

import re
import sys

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
PRIMARY_RE = re.compile(
    r"primary decode: elapsed=(\d+)(?:ms)? exhausted=(true|false) stages=\[(.*)\]"
)
STAGE_RE = re.compile(r'\("([^"]*)",\s*(\d+),\s*(\d+),\s*(\d+)\)')
TIMING_RE = re.compile(r"window timing:")
NATIVE_RE = re.compile(r"(?<!\w)native=(\d+)(?:ms)?")
OVER_RE = re.compile(r"(?<!\w)over_deadline=(\d+)(?:ms)?")
TOTALS_RE = re.compile(
    r"FT8 decoder: (\d+) messages decoded \((\d+) ft8lib \+ (\d+) native \+ (\d+) cross-seq\)"
)
DECODED_RE = re.compile(
    r"FT8 decoded: (.*) \(SNR: ([^,]*), freq: ([^,]*), ap=(\d+)\)"
)

REPORTED_STAGES = ("S1-floor", "S2-rest", "ap-retry", "ap-retry-work")
SLOW_NATIVE_MS = 300


def _new_window(index):
    return {
        "index": index,
        "primary_elapsed_ms": None,
        "exhausted": None,
        "stages": [],
        "native_ms": None,
        "over_deadline_ms": None,
        "delivered": None,
        "ft8lib": None,
        "native_added": None,
        "cross_seq": None,
        "decodes": [],
    }


def parse_log(lines):
    """Parse log lines into a list of per-window dicts."""
    windows = []

    def current():
        if not windows:
            windows.append(_new_window(0))
        return windows[-1]

    for raw in lines:
        line = ANSI_RE.sub("", raw.rstrip("\r\n"))

        m = PRIMARY_RE.search(line)
        if m:
            w = _new_window(len(windows))
            w["primary_elapsed_ms"] = int(m.group(1))
            w["exhausted"] = m.group(2) == "true"
            w["stages"] = [
                (label, int(ms), int(done), int(skipped))
                for label, ms, done, skipped in STAGE_RE.findall(m.group(3))
            ]
            windows.append(w)
            continue

        if TIMING_RE.search(line):
            w = current()
            nm = NATIVE_RE.search(line)
            if nm:
                w["native_ms"] = int(nm.group(1))
            om = OVER_RE.search(line)
            if om:
                w["over_deadline_ms"] = int(om.group(1))
            continue

        m = TOTALS_RE.search(line)
        if m:
            w = current()
            w["delivered"] = int(m.group(1))
            w["ft8lib"] = int(m.group(2))
            w["native_added"] = int(m.group(3))
            w["cross_seq"] = int(m.group(4))
            continue

        m = DECODED_RE.search(line)
        if m:
            current()["decodes"].append(
                {
                    "text": m.group(1),
                    "snr": m.group(2).strip(),
                    "freq": m.group(3).strip(),
                    "ap": int(m.group(4)),
                }
            )

    return windows


def window_native_ms(w):
    """Native ms from `window timing`, else the `primary decode` elapsed."""
    if w["native_ms"] is not None:
        return w["native_ms"]
    return w["primary_elapsed_ms"]


def ap_decodes(w):
    return [d for d in w["decodes"] if d["ap"] > 0]


def _stage_rows(w, label):
    return [s for s in w["stages"] if s[0] == label]


def summarise(windows):
    """Aggregate a list of parsed windows into a summary dict."""
    natives = [n for n in (window_native_ms(w) for w in windows) if n is not None]
    overs = [w["over_deadline_ms"] for w in windows if w["over_deadline_ms"] is not None]
    past = [o for o in overs if o > 0]

    ap_retry = None
    ap_retry_work = None
    for w in windows:
        for _, _, done, skipped in _stage_rows(w, "ap-retry"):
            ap_retry = ap_retry or {"decodes": 0, "skipped": 0}
            ap_retry["decodes"] += done
            ap_retry["skipped"] += skipped
        for _, _, candidates, bp_runs in _stage_rows(w, "ap-retry-work"):
            ap_retry_work = ap_retry_work or {"candidates": 0, "bp_runs": 0}
            ap_retry_work["candidates"] += candidates
            ap_retry_work["bp_runs"] += bp_runs

    return {
        "windows": len(windows),
        "mean_native_ms": sum(natives) / len(natives) if natives else None,
        "max_native_ms": max(natives) if natives else None,
        "past_deadline": len(past),
        "native_over_300": sum(1 for n in natives if n > SLOW_NATIVE_MS),
        "mean_overrun_ms": sum(past) / len(past) if past else 0.0,
        "delivered_total": sum(w["delivered"] or 0 for w in windows),
        "native_total": sum(w["native_added"] or 0 for w in windows),
        "ap_retry": ap_retry,
        "ap_retry_work": ap_retry_work,
        "ap_decodes": [
            {**d, "window": w["index"]} for w in windows for d in ap_decodes(w)
        ],
    }


def _fmt(value, spec="{}"):
    return "-" if value is None else spec.format(value)


def _fmt_stage(row):
    label, ms, done, skipped = row
    if label == "ap-retry":
        return f"{label}: {ms}ms decodes={done} skipped={skipped}"
    if label == "ap-retry-work":
        return f"{label}: {ms}ms candidates={done} bp_runs={skipped}"
    return f"{label}: {ms}ms done={done} skipped={skipped}"


def _fmt_decode(d):
    return f"{d['text']} (SNR {d['snr']}, freq {d['freq']}, ap={d['ap']})"


def format_windows(windows):
    out = []
    for w in windows:
        out.append(
            f"window {w['index']}: native={_fmt(window_native_ms(w), '{}ms')}"
            f" over_deadline={_fmt(w['over_deadline_ms'], '{}ms')}"
            f" delivered={_fmt(w['delivered'])} native_added={_fmt(w['native_added'])}"
        )
        for label in REPORTED_STAGES:
            for row in _stage_rows(w, label):
                out.append("    " + _fmt_stage(row))
        for d in ap_decodes(w):
            out.append("    AP decode: " + _fmt_decode(d))
    return out


def format_summary(s):
    out = [
        f"windows: {s['windows']}",
        f"native ms: mean={_fmt(s['mean_native_ms'], '{:.1f}')} max={_fmt(s['max_native_ms'])}",
        f"windows past deadline: {s['past_deadline']}"
        f" (mean overrun {s['mean_overrun_ms']:.1f}ms)",
        f"windows with native > {SLOW_NATIVE_MS}ms: {s['native_over_300']}",
        f"delivered total: {s['delivered_total']}",
        f"native-added total: {s['native_total']}",
    ]
    if s["ap_retry"] is not None:
        out.append(
            f"ap-retry: decodes={s['ap_retry']['decodes']} skipped={s['ap_retry']['skipped']}"
        )
    if s["ap_retry_work"] is not None:
        out.append(
            f"ap-retry-work: candidates={s['ap_retry_work']['candidates']}"
            f" bp_runs={s['ap_retry_work']['bp_runs']}"
        )
    out.append(f"AP decodes (ap>0): {len(s['ap_decodes'])}")
    for d in s["ap_decodes"]:
        out.append(f"    [w{d['window']}] " + _fmt_decode(d))
    return out


def delta(first, second):
    """Second minus first for the headline numbers, plus AP-only text diffs."""

    def diff(key):
        a, b = first[key], second[key]
        return None if a is None or b is None else b - a

    first_texts = {d["text"] for d in first["ap_decodes"]}
    second_texts = {d["text"] for d in second["ap_decodes"]}
    return {
        "mean_native_ms": diff("mean_native_ms"),
        "past_deadline": diff("past_deadline"),
        "delivered_total": diff("delivered_total"),
        "native_total": diff("native_total"),
        "ap_only_first": sorted(first_texts - second_texts),
        "ap_only_second": sorted(second_texts - first_texts),
    }


def format_delta(d):
    out = [
        f"mean native ms: {_fmt(d['mean_native_ms'], '{:+.1f}')}",
        f"windows past deadline: {d['past_deadline']:+d}",
        f"delivered total: {d['delivered_total']:+d}",
        f"native-added total: {d['native_total']:+d}",
        f"AP decodes only in first ({len(d['ap_only_first'])}):",
    ]
    out += ["    " + t for t in d["ap_only_first"]]
    out.append(f"AP decodes only in second ({len(d['ap_only_second'])}):")
    out += ["    " + t for t in d["ap_only_second"]]
    return out


def main(argv):
    if len(argv) not in (1, 2):
        print("usage: pan592_replay_summary.py <log> [<log2>]", file=sys.stderr)
        return 2

    summaries = []
    for path in argv:
        try:
            with open(path, encoding="utf-8", errors="replace") as fh:
                windows = parse_log(fh)
        except OSError as e:
            print(f"error: cannot read {path}: {e}", file=sys.stderr)
            return 1
        if not windows:
            print(
                f"error: {path}: no decode windows found (need a debug-level"
                " `--replay` log with `primary decode:` lines)",
                file=sys.stderr,
            )
            return 1
        summary = summarise(windows)
        summaries.append(summary)
        print(f"=== {path} ===")
        print("\n".join(format_windows(windows)))
        print("--- summary ---")
        print("\n".join(format_summary(summary)))
        print()

    if len(summaries) == 2:
        print(f"=== delta ({argv[1]} minus {argv[0]}) ===")
        print("\n".join(format_delta(delta(*summaries))))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
