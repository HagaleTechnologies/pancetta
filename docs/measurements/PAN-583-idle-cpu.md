# PAN-583 idle CPU — measurement record

Status: **implement host measured; Raspberry Pi 5 measured, 6 s bar missed.**
The scenario's own 70 s replay and the paired decode gate ran on the
implement host below. The Raspberry Pi 5 protocol ran on 2026-12-24 and was
reported on the PAN-583 ticket; decision PAN-603 accepted that check as the
ticket's recording. On the Pi the candidate used 8.97 s of CPU in 70 s
(Standard preset, warm tier cache), above the scenario's 6 s bar, against
119.46 s for the parent. The decode gate and "native pass ends sooner"
passed. See "Raspberry Pi 5 result" below.

Pi qualification: run 2026-12-24 on a Raspberry Pi 5 (candidate `3e73db08`, parent `b9bc127`); scenario 1's 6 s bar missed at 8.97 s, decode gate passed

## What is measured and why

Before PAN-583 the autonomous task polled its bus inbox with `try_recv` and
yielded on an empty inbox, so it was always runnable and the station kept
one to two cores busy, idle or not. The fix wakes the task only when a
message arrives (`DurableInbox::recv`). Two things are measured:

- **Idle CPU (AC3).** Whole-process CPU (user plus system, from
  `/proc/<pid>/stat` fields 14 and 15) after 70 s of
  `pancetta --headless --replay assets/demo-wav`, the ticket's scenario 1
  shape. Pass: the candidate uses at most 6 s.
- **Decode quality gate (AC9).** The decoder is untouched, so the gate asks
  for the same decodes within the noise of the same binary run twice. Four
  runs start at the same instant, each pinned to its own 4 cores: two of the
  parent, two of the candidate. Pass: (a) in each parent and candidate pair
  the candidate's `FT8 decoded:` count is at least the parent's minus 2 %;
  (b) the mean signed SNR difference over shared decodes is within ±1 dB and
  the median absolute difference at most 1 dB; (c) the decodes found by only
  one build are listed next to the same-binary pairs'.

Harness and analysis: `docs/measurements/PAN-583-idle-cpu.py` (subcommands
`idle`, `replay` and `pairs`). Every run keeps its config in its own
directory, apart from the captured log.

## Host and builds

- Host: shared build container, AMD Ryzen 9 5950X 16-Core Processor, 32
  logical CPUs (`nproc`), Linux 6.8. Other tenants and this session's own
  compiles shared the host: load average 31 to 49 during the runs.
- Parent: `b9bc127` (the merge base with `origin/main`), `release-fast`.
- Candidate: the PAN-583 working tree that became commit `31df1ca`,
  `release-fast`. Both binaries print `b9bc127` in their start line, because
  the candidate was built before that commit; its Rust sources are the
  committed ones.
- Built with
  `cargo build --profile release-fast -p pancetta --bin pancetta`.

## AC3: 70 s idle replay

Command, per binary:

```sh
python3 -I docs/measurements/PAN-583-idle-cpu.py idle --effort auto <bin> "$PWD/assets/demo-wav" <scratch>
```

which runs `<bin> --config <scratch>/cfg/pancetta.toml --data-dir
<scratch>/data --headless --replay assets/demo-wav` with `RUST_LOG=info`,
reads `/proc/<pid>/stat` at 70 s, then sends SIGINT. These runs used Auto
effort: the harness wrote no `[decoder]` section then. It now writes
`[decoder] effort = "standard"` unless `--effort` says otherwise, so
`--effort auto` reproduces the table below.

| Build | User | System | Total CPU in 70 s | Cores | Load average at start | Exit |
| -- | -- | -- | -- | -- | -- | -- |
| parent `b9bc127` | 38.67 s | 18.66 s | 57.33 s | 0.819 | 48.70 | 0 |
| candidate | 2.97 s | 0.42 s | **3.39 s** | 0.048 | 31.39 | 0 |

Result: **pass** (3.39 s, bar 6 s); 17 times less CPU than the parent.

## AC9: paired decode gate

Corpus: `test_01.wav` to `test_08.wav` from
`pancetta-ft8/vendor/ft8_lib/test/wav/20m_busy`, copied to a scratch
directory. Config: the station lines plus `[decoder] effort = "standard"`;
`RUST_LOG=pancetta=debug,decode.budget=debug`. Command:

```sh
python3 -I docs/measurements/PAN-583-idle-cpu.py replay \
  parent1=<parent>:0-3 parent2=<parent>:4-7 \
  candidate1=<candidate>:8-11 candidate2=<candidate>:12-15 \
  --corpus <corpus> --out <out>
python3 -I docs/measurements/PAN-583-idle-cpu.py pairs \
  parent1=<out>/parent1.log parent2=<out>/parent2.log \
  candidate1=<out>/candidate1.log candidate2=<out>/candidate2.log
```

Each run exits on its own when the replay ends (20 s after the last file).
CPU is the child's rusage over the whole run, about 153 s.

| Run | `FT8 decoded:` | Windows | Mean native pass | CPU (user + system) |
| -- | -- | -- | -- | -- |
| parent1 | 139 | 9 | 491 ms | 235.01 s (138.79 + 96.22) |
| parent2 | 138 | 9 | 505 ms | 230.57 s (138.83 + 91.74) |
| candidate1 | 139 | 9 | 461 ms | 8.30 s (7.48 + 0.82) |
| candidate2 | 138 | 9 | 487 ms | 8.23 s (7.44 + 0.79) |

| Pair | Only in first / only in second | Shared | Mean SNR shift (second minus first) | Median absolute SNR change |
| -- | -- | -- | -- | -- |
| parent1 vs parent2 | 1 / 0 | 138 | -0.01 dB | 0 dB |
| parent1 vs candidate1 | 3 / 3 | 136 | +0.12 dB | 0 dB |
| parent1 vs candidate2 | 4 / 3 | 135 | +0.18 dB | 0 dB |
| parent2 vs candidate1 | 2 / 3 | 136 | +0.12 dB | 0 dB |
| parent2 vs candidate2 | 3 / 3 | 135 | +0.19 dB | 0 dB |
| candidate1 vs candidate2 | 2 / 1 | 137 | +0.06 dB | 0 dB |

Decodes found by only one run of each pair (window, text, SNR):

- parent1 vs parent2: only parent1: w2 `K5ARH E68HWW CQ49` (-8)
- parent1 vs candidate1: only parent1: w2 `K5ARH E68HWW CQ49` (-8); only parent1: w4 `<OR18OSB> DL8RCH JN68` (-15); only parent1: w4 `K5ARH E68HWW CQ49` (-8); only candidate1: w0 `CQ M6ENS IO83` (-15); only candidate1: w0 `JO1COV PA0CAH JO21` (-15); only candidate1: w4 `<OR18OSB> OM7OM JN98` (-16)
- parent1 vs candidate2: only parent1: w2 `K5ARH E68HWW CQ49` (-8); only parent1: w4 `<OR18OSB> DL8RCH JN68` (-15); only parent1: w4 `K5ARH E68HWW CQ49` (-8); only parent1: w7 `HB9BIN UR7HN R+00` (-13); only candidate2: w0 `CQ M6ENS IO83` (-15); only candidate2: w0 `JO1COV PA0CAH JO21` (-15); only candidate2: w7 `CQ OE8GMQ JN66` (-8)
- parent2 vs candidate1: only parent2: w4 `<OR18OSB> DL8RCH JN68` (-16); only parent2: w4 `K5ARH E68HWW CQ49` (-7); only candidate1: w0 `CQ M6ENS IO83` (-15); only candidate1: w0 `JO1COV PA0CAH JO21` (-15); only candidate1: w4 `<OR18OSB> OM7OM JN98` (-16)
- parent2 vs candidate2: only parent2: w4 `<OR18OSB> DL8RCH JN68` (-16); only parent2: w4 `K5ARH E68HWW CQ49` (-7); only parent2: w7 `HB9BIN UR7HN R+00` (-13); only candidate2: w0 `CQ M6ENS IO83` (-15); only candidate2: w0 `JO1COV PA0CAH JO21` (-15); only candidate2: w7 `CQ OE8GMQ JN66` (-8)
- candidate1 vs candidate2: only candidate1: w4 `<OR18OSB> OM7OM JN98` (-16); only candidate1: w7 `HB9BIN UR7HN R+00` (-13); only candidate2: w7 `CQ OE8GMQ JN66` (-8)

Result: **pass.**

- (a) Counts: parent 139 and 138, candidate 139 and 138. Every candidate
  count is at least its parent's minus 2 % (136).
- (b) Mean SNR shift over shared decodes +0.12 to +0.19 dB, median absolute
  change 0 dB in every parent and candidate pair.
- (c) The listing above. The parent and candidate pairs differ by 5 to 7
  decodes, all near the decode floor (-7 to -16 dB) or false decodes of the
  configured call (`K5ARH E68HWW CQ49`); the same-binary pairs differ by 1
  and 3.

The mean native pass was 461 and 487 ms for the candidate against 491 and
505 ms for the parent. On a host shared with other tenants that is not a
reliable "native pass ends sooner" result; the Pi protocol below carries
that rule.

## Raspberry Pi 5 protocol

On a Raspberry Pi 5 (4 cores), quiet host, both builds `release-fast`,
config with `[decoder] effort = "standard"` in its own directory:

1. Scenario 1: for each build, run the `idle` subcommand above with the
   20 m corpus, `/Volumes/data/pancetta-corpus` (copied to the Pi), as
   CORPUS, and without `--effort`, so it writes the Standard preset. Copy
   that build's `tier_cache.json` from an earlier run into
   `<scratch>/data/` first; otherwise the hardware tier probe runs inside
   the 70 s window. Record user, system and total CPU at 70 s.
2. Decodes: a 4-core Pi cannot pin four runs to separate cores, so run the
   `replay` subcommand four times over the same 20 m corpus, one run each
   (`parent1=<parent>:0-3`, then `candidate1`, `parent2`, `candidate2`),
   into the same output directory. The `window timing` lines land in each
   run's log.
3. Analyse with the `pairs` subcommand.

Pass rules:

- at most 6 s of whole-process CPU in the first 70 s of the candidate;
- delivered decodes per AC9's rules (a) to (c) above;
- a mean native-pass time (` native=` in the `window timing` lines) below
  the parent's on the same host ("native pass ends sooner").

## Raspberry Pi 5 result (2026-12-24)

Run 2026-12-24 19:52-20:13Z and reported on the PAN-583 ticket (comment of
2026-12-24T20:14Z). Decision PAN-603 accepted it as the ticket's recording.

- Host: `barnard`, Raspberry Pi 5 Model B Rev 1.1, 4 cores, 8 GB, kernel
  6.18.65+rpt-rpi-2712. Quiet before every timed run (1-minute load at most
  0.98, no other process above 5 % CPU). 54-57 °C, not throttled during
  any run (`vcgencmd get_throttled` showed only the sticky since-boot bits,
  `0xe0000`).
- Builds: `release-fast` from `git archive` of the parent `b9bc127` and the
  candidate `3e73db08` (the PR head then), each with `ft8_lib` at its pinned
  submodule commit `9fec6ca3`, rustc 1.98.0. sha256: candidate
  `cd57a803…cdf493b`, parent `2e7e846e…61d9496`.
- Corpus: `/Volumes/data/pancetta-corpus/ft8/20m_20261220_15`, 239 off-air
  20 m FT8 slots. `idle` used the whole directory; `replay` used its first
  12 files (`150100` to `150345`, 3 minutes of audio).
- The harness then wrote no `[decoder]` section for `idle`. The two Standard
  rows below came from a copy with only that line changed to write
  `effort = "standard"`, which is what `idle` now does by default.

### Scenario 1: `idle`, 70 s

| Run | Effort | Tier probe | User | System | Total | Cores | At most 6 s |
| -- | -- | -- | -- | -- | -- | -- | -- |
| candidate, fresh data dir | Auto | ran inside the window | 19.30 s | 0.30 s | 19.60 s | 0.280 | no |
| parent, fresh data dir | Auto | ran inside the window | 90.07 s | 38.83 s | 128.90 s | 1.841 | no |
| candidate, warm tier cache | Standard | cache hit, no probe | 8.73 s | 0.24 s | **8.97 s** | 0.128 | **no** |
| parent, warm tier cache | Standard | cache hit, no probe | 79.88 s | 39.58 s | 119.46 s | 1.707 | no |

All four runs exited 0. One run per row.

### Decode gate: `replay` four times, then `pairs`

Each run had its build's `tier_cache.json` pre-seeded, and every log shows
a tier cache hit. The runs went one at a time, each on cores `0-3`.

| Run | `FT8 decoded:` | Windows | Mean native pass | CPU (user + system) |
| -- | -- | -- | -- | -- |
| parent1 | 245 | 13 | 454 ms | 355.83 s (238.77 + 117.06) |
| parent2 | 245 | 13 | 447 ms | 357.22 s (236.25 + 120.97) |
| candidate1 | 248 | 13 | 377 ms | 19.18 s (18.93 + 0.25) |
| candidate2 | 247 | 13 | 379 ms | 19.50 s (19.26 + 0.24) |

| Pair | Only in first / only in second | Shared | Mean SNR shift (second minus first) | Median absolute SNR change |
| -- | -- | -- | -- | -- |
| parent1 vs parent2 | 1 / 1 | 244 | +0.04 dB | 0 dB |
| parent1 vs candidate1 | 0 / 3 | 245 | -0.01 dB | 0 dB |
| parent1 vs candidate2 | 0 / 2 | 245 | +0.00 dB | 0 dB |
| parent2 vs candidate1 | 0 / 3 | 245 | -0.05 dB | 0 dB |
| parent2 vs candidate2 | 0 / 2 | 245 | -0.04 dB | 0 dB |
| candidate1 vs candidate2 | 1 / 0 | 247 | +0.01 dB | 0 dB |

Decodes found by only one run of each pair (window, text, SNR):

- parent1 vs parent2: only parent1: w8 `R1VAM I1RJP JN45` (-16); only parent2: w10 `TI5RR N7MPD DN40` (-17)
- parent1 vs candidate1: only candidate1: w4 `TI5RR KC9NKI R+22` (-12); only candidate1: w5 `K5ARH VA3DP R MR80` (-15); only candidate1: w10 `TI5RR N7MPD DN40` (-17)
- parent1 vs candidate2: only candidate2: w4 `TI5RR KC9NKI R+22` (-12); only candidate2: w10 `TI5RR N7MPD DN40` (-17)
- parent2 vs candidate1: only candidate1: w4 `TI5RR KC9NKI R+22` (-12); only candidate1: w5 `K5ARH VA3DP R MR80` (-15); only candidate1: w8 `R1VAM I1RJP JN45` (-16)
- parent2 vs candidate2: only candidate2: w4 `TI5RR KC9NKI R+22` (-12); only candidate2: w8 `R1VAM I1RJP JN45` (-16)
- candidate1 vs candidate2: only candidate1: w5 `K5ARH VA3DP R MR80` (-15)

### Pass rules

| Rule | Result |
| -- | -- |
| Candidate at most 6 s of CPU in the first 70 s (scenario 1) | **missed**: 8.97 s (Standard, warm tier cache); 19.60 s (Auto, probe in the window) |
| (a) candidate count at least parent minus 2 % (240) | pass: 248 and 247 against 245 and 245 |
| (b) mean SNR shift within ±1 dB | pass: -0.05 to +0.00 dB |
| (b) median absolute shift at most 1 dB | pass: 0 dB |
| (c) one-sided decodes listed | listed above; the candidate never lost a decode the parent found |
| Mean native pass below the parent's | pass: 377 and 379 ms against 454 and 447 ms |

### Why the 6 s bar was missed, and how it was judged

The candidate's 8.97 s is decoder work, not the spin this ticket removes:

- System time fell from 39.58 s to 0.24 s per 70 s, so the scheduler and
  futex churn of the poll loop is gone. Total CPU fell 13.3 times, more
  than the 10.7 times the ticket owner's comment of 2026-12-23 expects for
  a Pi 5 FT8 station.
- The 6 s bar came from a 4.66 s experiment on a different set of 32
  recordings. On this corpus the owner's own no-spin variant used 103 s
  per 630 s on the same Pi model (owner's comment of 2026-12-23), about
  11.4 s per 70 s, more than the candidate. The rest is the FT8 decoder
  working through busy 20 m windows, which this ticket does not change
  (AC9).

The validate phase judged scenario 1 met in intent on that evidence, under
the judgement the owner delegated in decision PAN-603, and kept the literal
miss on record here. A Pi figure under 6 s on this corpus would need decoder
work outside this ticket.

### Not covered by this run

- It predates main's PAN-591 (FT4 budget) and PAN-592 (budgeted FT8
  a-priori retries), which the branch has since merged. Whole-process CPU at
  the current head may differ from 8.97 s.
- `replay` covered a 12-file subset, not the full hour.
- No `idle` run with Standard effort and a fresh data dir, and one run per
  `idle` row.

## Note: the debug-log flood beside the config

While planning, a run with its debug log captured in the same directory as
`pancetta.toml` logged hundreds of config reloads and millions of
"Skipping reload due to debounce" lines, because the config watcher reloads
on any write in that directory. That is PAN-601, not this change. Every run
in this record keeps the config in its own directory; each log shows only
the watcher's start and stop lines.
