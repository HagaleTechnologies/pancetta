#!/usr/bin/env python3
"""Refit the BP early-stop checkpoint ladder from BP probe logs (PAN-585).

The LDPC belief-propagation decoder stops a run early when, at a checkpoint
iteration k, the best (lowest) unsatisfied-parity-check count seen at the
checkpoints so far is still above a threshold T_k. This script fits T_k from
probe logs so that no run that would have converged is ever cut, and
estimates how many failed-run iterations the ladder saves.

Probe log format (written by the `decode-counters` feature of pancetta-ft8,
enabled with `PANCETTA_BP_PROBE_OUT=<file>` in the `opt_profile` example):

    converged_at,unsat_by_iteration
    <converged_at>,<c1>,<c2>,...
    end,<runs>

`converged_at` is the 1-based iteration at which the run converged (0 = never
converged); `c_i` is the unsatisfied-check count after sweep i, listed only
for non-converged iterations, so a run converged at N lists N-1 counts and a
failed run lists one count per iteration it ran. `end,<runs>` closes a
complete capture with its number of run lines; the collector writes it only
when every probe write succeeded. Logs may be concatenated; repeated header
lines and blank lines are skipped. `--corpus` files must be complete: a
capture with no end line (a failed write or an unfinished run leaves only a
prefix), with a count that does not match, or with run lines outside a
header/end pair is a usage error (exit 2).

Fit, per corpus and per pool, at checkpoints K = (10, 15, 20, 25, 30, 40, 50,
60, 75), counting only at checkpoint iterations as the decoder does:

    best_so_far(k) = min(c_k' for checkpoints k' <= k)
    M_k = max(best_so_far(k) over converged runs with converged_at > k)

Failed runs (converged_at == 0) never enter M_k. M_k is None when no run
converges after k. Each row prints `k:M_k(n)` with n the number of
later-converging runs (`k:-(0)` for None).

Thresholds, per pool: T_k = M_k + 1. When M_k is None, T_k carries forward
the previous checkpoint's T; a leading None (no earlier T) takes the minimum
of the later defined T values. If no checkpoint has a defined M_k the table is
empty and the ladder never stops a run. The table prints as a Rust-ready line
`[(10, 13), (15, 11), ...]`.

Simulation, per pool: a run stops at the first checkpoint k below its natural
end (converged_at, or the iteration count of a failed run) where
best_so_far(k) > T_k. Reported: converged runs cut (must be 0; with fitted
thresholds it is 0 by construction on the fitting data), failed runs, failed
iterations before and after the ladder, and the saving. A second estimate
also applies `--sweep-ceiling` (default 50) to every failed run; it is an
UPPER BOUND because the probe does not tag which runs are sweep trials, and
the ceiling only applies to those.

`--table` evaluates a given table (e.g. the one shipped in Rust) instead of
the fitted one: `--table '[(10, 13), (15, 11)]'` applies to every pool,
`--table FT4='[(10, 13)]'` to one pool. Repeating `--corpus` with the same
name concatenates the logs. Without `--pool`, all corpora form one pool `ALL`.

Exit status: 0, or 1 when any pool cuts a converged run; 2 on usage errors,
including an incomplete probe file.

Usage:
    python3 scripts/bp_early_stop_refit.py --corpus fixture=/tmp/p585/fixture.probe \\
        --corpus synthA=/tmp/p585/a.probe --pool FT8=fixture,synthA
    python3 scripts/bp_early_stop_refit.py --corpus ft8=/tmp/p585/ft8.probe \\
        --corpus ft4=/tmp/p585/ft4.probe --pool FT8=ft8 --pool FT4=ft4 \\
        --table FT8='[(10, 13), (15, 11)]' --sweep-ceiling 50
"""

import argparse
import re
import sys

CHECKPOINTS = (10, 15, 20, 25, 30, 40, 50, 60, 75)
HEADER = "converged_at,unsat_by_iteration"
END = "end"
DEFAULT_SWEEP_CEILING = 50
MAX_CUT_EXAMPLES = 5


def parse_probe(lines, require_complete=False):
    """Parse probe lines into a list of (converged_at, counts) tuples.

    Header lines (anywhere) and blank lines are skipped. Raises ValueError on
    a malformed line, a converged run whose count list is not N-1 long, or an
    `end,<runs>` line whose count differs from the run lines since its
    header. With `require_complete`, also raises when a capture has no end
    line (at end of input or before the next header) or a run line falls
    outside a header/end pair: such a file holds only a prefix of the runs.
    """
    runs = []
    in_capture = False
    capture_runs = 0
    for lineno, raw in enumerate(lines, 1):
        line = raw.strip()
        if not line:
            continue
        if line == HEADER:
            if require_complete and in_capture:
                raise ValueError(
                    f"line {lineno}: a capture starts before the previous one's "
                    "end line: the previous capture is incomplete"
                )
            in_capture = True
            capture_runs = 0
            continue
        fields = [f.strip() for f in line.split(",")]
        while fields and fields[-1] == "":
            fields.pop()
        if fields and fields[0] == END:
            if len(fields) != 2 or not fields[1].isdigit():
                raise ValueError(f"line {lineno}: not an end line: {line!r}")
            if not in_capture:
                raise ValueError(f"line {lineno}: end line without a header: {line!r}")
            if int(fields[1]) != capture_runs:
                raise ValueError(
                    f"line {lineno}: end line counts {fields[1]} runs, "
                    f"the capture has {capture_runs}"
                )
            in_capture = False
            continue
        if require_complete and not in_capture:
            raise ValueError(f"line {lineno}: run line outside a capture: {line!r}")
        capture_runs += 1
        try:
            values = [int(f) for f in fields]
        except ValueError:
            raise ValueError(f"line {lineno}: not a probe row: {line!r}") from None
        converged_at, counts = values[0], values[1:]
        if converged_at < 0 or any(c < 0 for c in counts):
            raise ValueError(f"line {lineno}: negative value: {line!r}")
        if converged_at > 0 and len(counts) != converged_at - 1:
            raise ValueError(
                f"line {lineno}: converged_at={converged_at} needs "
                f"{converged_at - 1} counts, found {len(counts)}"
            )
        runs.append((converged_at, counts))
    if require_complete and in_capture:
        raise ValueError(
            "the capture has no end line: it is incomplete "
            "(a probe write failed or the collector did not finish)"
        )
    return runs


def best_so_far(counts, k, checkpoints=CHECKPOINTS):
    """Lowest count at checkpoint iterations k' <= k (c_k' = counts[k'-1]).

    Returns None when the run has no count at any such checkpoint.
    """
    seen = [counts[c - 1] for c in checkpoints if c <= k and c <= len(counts)]
    return min(seen) if seen else None


def fit_mk(runs, checkpoints=CHECKPOINTS):
    """Map each checkpoint k to (M_k, n) over converged runs with converged_at > k."""
    mk = {}
    for k in checkpoints:
        later = [
            best_so_far(counts, k, checkpoints)
            for converged_at, counts in runs
            if converged_at > k
        ]
        mk[k] = (max(later) if later else None, len(later))
    return mk


def _m_value(entry):
    return entry[0] if isinstance(entry, tuple) else entry


def thresholds(mk, checkpoints=CHECKPOINTS):
    """T_k = M_k + 1 with None filled forward, leading None from the later minimum."""
    raw = []
    for k in checkpoints:
        m = _m_value(mk.get(k))
        raw.append(None if m is None else m + 1)
    defined = [t for t in raw if t is not None]
    if not defined:
        return []
    table = []
    previous = None
    for i, (k, t) in enumerate(zip(checkpoints, raw)):
        if t is None:
            if previous is not None:
                t = previous
            else:
                t = min(x for x in raw[i + 1:] if x is not None)
        table.append((k, t))
        previous = t
    return table


def simulate(runs, table, ceiling=None):
    """Run the ladder `table` [(k, T_k), ...] over `runs`; return the tallies."""
    table = sorted(table)
    ks = [k for k, _ in table]
    result = {
        "converged_runs": 0,
        "converged_cut": 0,
        "cut_examples": [],
        "failed_runs": 0,
        "failed_stopped": 0,
        "failed_iters_before": 0,
        "failed_iters_after": 0,
        "saving_pct": 0.0,
    }
    for converged_at, counts in runs:
        end = converged_at if converged_at > 0 else len(counts)
        stop = None
        for k, t in table:
            if k >= end or k > len(counts):
                break
            best = best_so_far(counts, k, ks)
            if best is not None and best > t:
                stop = (k, best, t)
                break
        if converged_at > 0:
            result["converged_runs"] += 1
            if stop is not None:
                result["converged_cut"] += 1
                if len(result["cut_examples"]) < MAX_CUT_EXAMPLES:
                    result["cut_examples"].append((converged_at,) + stop)
            continue
        result["failed_runs"] += 1
        before = len(counts)
        after = before
        if stop is not None:
            result["failed_stopped"] += 1
            after = stop[0]
        if ceiling is not None:
            after = min(after, ceiling)
        result["failed_iters_before"] += before
        result["failed_iters_after"] += after
    before = result["failed_iters_before"]
    if before:
        result["saving_pct"] = 100.0 * (before - result["failed_iters_after"]) / before
    return result


def format_mk(mk, checkpoints=CHECKPOINTS):
    cells = []
    for k in checkpoints:
        m, n = mk[k]
        cells.append(f"{k}:{'-' if m is None else m}({n})")
    return "M_k  " + " ".join(cells)


def format_table(table):
    return "[" + ", ".join(f"({k}, {t})" for k, t in table) + "]"


def parse_table(text):
    """Parse `[(10, 13), (15, 11)]` (or `10:13,15:11`) into a sorted table."""
    pairs = [(int(k), int(t)) for k, t in re.findall(r"(\d+)\s*[,:]\s*(\d+)", text)]
    if not pairs:
        raise ValueError(f"no (k, T) pairs in {text!r}")
    return sorted(pairs)


def _split_assignment(text, flag):
    name, sep, value = text.partition("=")
    if not sep or not name.strip() or not value.strip():
        raise argparse.ArgumentTypeError(f"{flag} expects NAME=VALUE, got {text!r}")
    return name.strip(), value.strip()


def _summary(runs):
    converged = sum(1 for c, _ in runs if c > 0)
    return f"runs={len(runs)} converged={converged} failed={len(runs) - converged}"


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Refit the BP early-stop checkpoint ladder from probe logs (PAN-585)."
    )
    parser.add_argument(
        "--corpus", action="append", default=[], metavar="NAME=PATH",
        help="probe log for a named corpus (repeatable; a repeated NAME concatenates)",
    )
    parser.add_argument(
        "--pool", action="append", default=[], metavar="LABEL=NAME[,NAME...]",
        help="protocol label and its member corpora (repeatable; default: one pool ALL)",
    )
    parser.add_argument(
        "--table", action="append", default=[], metavar="[LABEL=]TABLE",
        help="evaluate this table instead of the fitted one, for every pool or for LABEL",
    )
    parser.add_argument(
        "--sweep-ceiling", type=int, default=DEFAULT_SWEEP_CEILING, metavar="N",
        help="iteration ceiling for the upper-bound estimate (default %(default)s)",
    )
    args = parser.parse_args(argv)
    if not args.corpus:
        parser.error("at least one --corpus NAME=PATH is required")

    corpora = {}
    for item in args.corpus:
        try:
            name, path = _split_assignment(item, "--corpus")
            with open(path, encoding="utf-8") as fh:
                runs = parse_probe(fh, require_complete=True)
        except (argparse.ArgumentTypeError, OSError, ValueError) as exc:
            parser.error(f"--corpus {item}: {exc}")
        corpora.setdefault(name, []).extend(runs)

    pools = []
    for item in args.pool:
        try:
            label, members = _split_assignment(item, "--pool")
        except argparse.ArgumentTypeError as exc:
            parser.error(str(exc))
        names = [n.strip() for n in members.split(",") if n.strip()]
        unknown = [n for n in names if n not in corpora]
        if unknown:
            parser.error(f"--pool {label}: unknown corpus {', '.join(unknown)}")
        pools.append((label, names))
    if not pools:
        pools.append(("ALL", list(corpora)))

    tables = {}
    for item in args.table:
        label = None
        text = item
        head, sep, rest = item.partition("=")
        if sep and re.fullmatch(r"[A-Za-z_][\w-]*", head.strip()):
            label, text = head.strip(), rest
        try:
            tables[label] = parse_table(text)
        except ValueError as exc:
            parser.error(f"--table {item}: {exc}")

    for name, runs in corpora.items():
        print(f"corpus {name}: {_summary(runs)}")
        print(f"  {format_mk(fit_mk(runs))}")

    any_cut = False
    for label, names in pools:
        runs = [run for n in names for run in corpora[n]]
        mk = fit_mk(runs)
        fitted = thresholds(mk)
        print(f"pool {label} ({', '.join(names)}): {_summary(runs)}")
        print(f"  {format_mk(mk)}")
        print(f"  fitted thresholds T_k = M_k + 1: {format_table(fitted)}")
        table = tables.get(label, tables.get(None))
        if table is None:
            table = fitted
        else:
            print(f"  evaluating --table: {format_table(table)}")
        plain = simulate(runs, table)
        capped = simulate(runs, table, ceiling=args.sweep_ceiling)
        print(f"  converged runs cut: {plain['converged_cut']}")
        for conv, k, best, t in plain["cut_examples"]:
            print(f"    cut: converged_at={conv} stopped_at={k} best_so_far={best} T={t}")
        print(f"  failed runs: {plain['failed_runs']} (stopped by ladder: {plain['failed_stopped']})")
        print(
            f"  failed iterations: before {plain['failed_iters_before']}, "
            f"after {plain['failed_iters_after']}, saving {plain['saving_pct']:.1f}%"
        )
        print(
            f"  upper bound with --sweep-ceiling {args.sweep_ceiling} on every failed run "
            f"(the probe does not tag sweep trials): after {capped['failed_iters_after']}, "
            f"saving {capped['saving_pct']:.1f}%"
        )
        any_cut = any_cut or plain["converged_cut"] > 0
    return 1 if any_cut else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
