# PAN-583 idle CPU — measurement record

Status: **implement host measured; Raspberry Pi 5 pending.** The scenario's
own 70 s replay and the paired decode gate ran on the implement host below.
The ticket's Raspberry Pi 5 figure has not been reproduced: there is no Pi
and no 20 m corpus on that host.

Pi qualification: not run (needs a Raspberry Pi 5 and the 20 m corpus at /Volumes/data/pancetta-corpus)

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
python3 -I docs/measurements/PAN-583-idle-cpu.py idle <bin> "$PWD/assets/demo-wav" <scratch>
```

which runs `<bin> --config <scratch>/cfg/pancetta.toml --data-dir
<scratch>/data --headless --replay assets/demo-wav` with `RUST_LOG=info`,
reads `/proc/<pid>/stat` at 70 s, then sends SIGINT.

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

## Raspberry Pi 5 protocol (pending)

On a Raspberry Pi 5 (4 cores), quiet host, both builds `release-fast`,
config with `[decoder] effort = "standard"` in its own directory:

1. Scenario 1: for each build, run the `idle` subcommand above with the
   20 m corpus, `/Volumes/data/pancetta-corpus` (copied to the Pi), as
   CORPUS. Record user, system and total CPU at 70 s.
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

Until a person runs it, the status line at the top of this record stays.

## Note: the debug-log flood beside the config

While planning, a run with its debug log captured in the same directory as
`pancetta.toml` logged hundreds of config reloads and millions of
"Skipping reload due to debounce" lines, because the config watcher reloads
on any write in that directory. That is PAN-601, not this change. Every run
in this record keeps the config in its own directory; each log shows only
the watcher's start and stop lines.
