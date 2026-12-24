# PAN-592: FT8 a-priori retries keep to the decode budget

On FT8 the native decoder used to run its a-priori (AP) retries inside each
candidate's attempt. The 50 `S1-floor` candidates are decoded with no budget
check, so once the station had heard callsigns each failed floor candidate
with sync score 3.0 or more ran 2 x (1 + 20) = 42 belief-propagation (BP)
runs (AP1 and one AP2 per recent call, on two frequency trials), unbudgeted.
On a Raspberry Pi 5 that floor took 790-1330 ms of the Standard preset's
250 ms budget, and `S2-rest` was skipped.

The change moves the whole AP retry into a new FT8 stage, `ap-retry`, after
`S2-rest`. The stage checks the budget before each candidate, and
`par_try_ap_decode` checks it before each frequency trial and before each
hypothesis that runs BP. Candidates within 31.25 Hz of the QSO partner go
first. Each result goes back into its candidate's slot, so with an unlimited
budget the decoder returns the same decodes. Two stage rows count the work:

- `("ap-retry", wall ms, decodes, skipped)`
- `("ap-retry-work", worker ms, candidates retried, BP runs)`

FT4 and FT2 are unchanged. Eco (1 ms budget) now runs no AP retries.

## Host and revisions

- Host: AMD Ryzen 9 5950X, 32 threads, x86_64 container shared with other
  tenants. Load average 34-47 during every run below (`uptime` before the
  parent runs: 37.49; before the candidate runs: 44.68).
- Parent: `91d9951e4136e17197fc3842e62cc822d96b7425` (the pinned base of
  this branch). `origin/main` at the time (`f62be5c`) changes no file under
  `pancetta-ft8/`, `pancetta/src/coordinator/ft8.rs` or `effort.rs`
  (`git diff --stat 91d9951 origin/main -- pancetta-ft8 pancetta/src/coordinator/ft8.rs pancetta/src/coordinator/effort.rs`
  prints nothing), so the baseline was blessed on the pinned base.
- Candidate: this branch's working tree.

This record does not prove the Raspberry Pi bound. The container is x86 and
loaded by other tenants; its times are a same-host comparison only.

## Frozen unlimited-budget baseline (scenario 2, second half)

`pancetta-ft8/tests/fixtures/ap_retry_baseline.json` was blessed on the
parent before any decoder change:

```sh
PANCETTA_BLESS_AP_RETRY_BASELINE=1 PANCETTA_AP_RETRY_BASELINE_REV=91d9951e4136e17197fc3842e62cc822d96b7425 \
  cargo test -p pancetta-ft8 --test ap_retry_budget_tests unlimited_ap_context_matches_frozen_baseline
```

It holds six windows: the Standard config on jtdx, live_now, jtdx, live_now
(162,000 samples, one decoder, my call K1ABC, the pool built from the previous
window's from-calls; 25, 27, 25 and 27 decodes), and the default config on the
weak `K1ABC W1AW RR73` burst signal, once with W1AW in the pool (decoded at
AP2) and once with an active QSO W1AW awaiting confirmation (decoded at AP3).

On the parent it passed in the default and the `PANCETTA_AP_RETRY_EXACT=1`
modes. On the candidate it passes in both modes without re-blessing: the
native decodes, AP levels, SNRs and frequencies are bit-identical with an
unlimited budget.

## Tests that failed on the parent

Run against the parent with the new test file before the decoder change
(`cargo test -p pancetta-ft8 --test ap_retry_budget_tests`):

- `ap_retry_rows_appear_once_per_pass_and_reset`,
  `busy_window_reports_the_bp_run_formula` and
  `expired_budget_runs_no_ap_retries` failed: the parent's report has no
  `ap-retry` row (`expected exactly one ap-retry row, got []`). Its expired
  budget report was `[("S1-floor", 122, 28, 0), ("S2-rest", 0, 0, 150), ...]`:
  the floor ran 122 ms of AP work against an expired budget.
- `ft4_report_has_no_ap_retry_rows` and `unlimited_ap_context_matches_frozen_baseline`
  passed, as they must on both sides.

The unit tests (`cargo test -p pancetta-ft8 --lib ap_retry_budget_tests`) use
the new `ApRetryStats` and the admission seam, so they do not compile on the
parent. On the candidate:

- `bp_runs_follow_the_hypothesis_count`: 2, 4 and 42 BP runs for P = 0, 1
  and 20 with my call; 12, 14 and 52 with an active QSO awaiting
  confirmation; 4 and 80 with recent calls and no my call.
- `a_rescued_candidate_counts_one_decode`, `expired_budget_admits_no_ap_bp_run`,
  `admission_stops_between_hypotheses` (exactly 5 BP runs, one skip),
  `ap_retry_order_puts_partner_neighbourhood_first` and
  `ft4_ap_retry_ignores_the_budget` (42 BP runs at an expired budget) pass.

## Same-host A/B (in-process)

Eight windows alternating `jtdx/190227_155815.wav` and
`basicft8/live_now.wav` at 162,000 samples, one long-lived decoder, the
Standard config (`impulse_robust_llr = 6.0`), a 250 ms `DecodeBudget` per
window, my call K1ABC, and the recent pool rebuilt from the previous window's
from-calls (strongest first, at most 20). `RAYON_NUM_THREADS=4`, test profile
(`pancetta-ft8` at opt-level 3). Run through a scratch integration test that
was not committed; the parent build ran in a worktree of `91d9951`.
Native time is the wall time of `decode_window_with_ap_scoped_partner_budgeted`.

| Arm | Run | Mean native | Mean `S1-floor` | Windows past 250 ms | Decodes (8 windows) |
| -- | -- | -- | -- | -- | -- |
| parent | 1 | 267 ms | 119 ms | 8 of 8 | 174 |
| parent | 2 | 265 ms | 110 ms | 8 of 8 | 173 |
| candidate | 1 | 255 ms | 81 ms | 8 of 8 | 196 |
| candidate | 2 | 252 ms | 80 ms | 8 of 8 | 195 |

Per-window native ms and decodes:

- parent 1: 271/24, 264/24, 267/17, 266/25, 270/17, 266/25, 264/17, 268/25
- parent 2: 258/24, 268/24, 267/17, 264/25, 268/17, 260/25, 271/17, 266/24
- candidate 1: 254/22, 278/26, 255/23, 251/26, 254/23, 251/26, 252/24, 251/26
- candidate 2: 253/22, 257/26, 252/23, 251/26, 253/22, 251/26, 252/24, 251/26

One window per arm (window 1, live_now, pool of 20):

```
parent    stages=[("S1-floor", 107, 34, 0), ("S2-rest", 136, 38, 84), ("fft-fallback", 48, 819, 5), ...]
candidate stages=[("S1-floor", 61, 34, 0), ("S2-rest", 115, 73, 0), ("ap-retry", 71, 0, 87), ("ap-retry-work", 177, 10, 313), ("fft-fallback", 204, 1944, 0), ...]
```

Reading:

- The cause is confirmed in shape. The parent's `S2-rest` skipped 60-123
  candidates per pool window because the floor's AP work spent the budget.
  The candidate's `S2-rest` finished every live_now window (0 skipped) and
  skipped 4-29 on jtdx.
- The candidate decodes more: 195-196 against 173-174 over 8 windows (+22),
  because `S2-rest` got its budget back.
- On the live_now windows the `ap-retry` stage ran for 56-76 ms, retried
  6-11 candidates with 178-362 BP runs, and refused the remaining 86-91. On
  the jtdx windows no budget was left and it refused every eligible
  candidate (91-109). No AP retry produced a decode in these windows, and
  neither arm delivered an `ap > 0` decode.
- Both arms still end each window slightly past 250 ms on this loaded host
  (candidate 251-278 ms). That remainder is in-flight `S2-rest` and
  `fft-fallback` work, which this ticket leaves alone (plan decision D12).
- The first window (no pool yet) decoded 22 on the candidate against 24 on
  the parent; it is the cold first window of the process and its
  `fft-fallback` row refused 38 sweeps on the candidate against 2 on the
  parent. Totals favour the candidate on every later window.

## Station replay (`--replay`)

The ticket's reproduce command, run on the same host with the parent and the
candidate station binaries, interleaved (parent, candidate, parent,
candidate), `RAYON_NUM_THREADS=4`:

```sh
RAYON_NUM_THREADS=4 RUST_LOG=pancetta=debug,decode.budget=debug /tmp/pan592/pancetta-<arm> \
  --config /tmp/pan592/cfg/standard.toml --data-dir "$(mktemp -d)" \
  --headless --replay /tmp/pan592/replay > /tmp/pan592/logs/<arm>-station-<n>.log 2>&1
python3 scripts/pan592_replay_summary.py /tmp/pan592/logs/parent-station-<n>.log /tmp/pan592/logs/candidate-station-<n>.log
```

- `/tmp/pan592/replay` holds `01.wav` to `08.wav`: odd numbers link
  `pancetta-ft8/tests/fixtures/wav/jtdx/190227_155815.wav`, even numbers
  `pancetta-ft8/tests/fixtures/wav/basicft8/live_now.wav`.
- `standard.toml` is `[station] callsign = "K1ABC"` and
  `[decoder] effort = "standard"`. Keep it in its own directory: with the
  log in the config's directory, the config watcher logs a reload-debounce
  line for every log write (256 MB in the first minute).
- The binaries are `cargo build -p pancetta` dev-profile builds, not
  `release-fast`. The workspace builds `pancetta-ft8` at opt-level 3 in the
  dev profile, so the decoder runs optimised; the coordinator does not.
  The headless station logs to stdout.
- `uptime` load average before each run: parent 1 28.39, candidate 1 28.29,
  parent 2 38.95, candidate 2 38.24. A niced `cargo build` and clippy ran
  during parts of runs 1 and 2.

| Run | Arm | Windows | Mean native | Max native | Past deadline | Mean overrun | Over 300 ms | Delivered | Native-added |
| -- | -- | -- | -- | -- | -- | -- | -- | -- | -- |
| 1 | parent | 9 | 266.3 ms | 275 ms | 9 | 20.3 ms | 0 | 213 | 5 |
| 1 | candidate | 9 | 254.9 ms | 268 ms | 9 | 10.1 ms | 0 | 215 | 7 |
| 2 | parent | 9 | 271.7 ms | 285 ms | 9 | 25.2 ms | 0 | 213 | 5 |
| 2 | candidate | 9 | 262.0 ms | 352 ms | 9 | 15.9 ms | 1 | 216 | 8 |

Nine windows: the eight files plus the trailing partial window.

- Delivered decodes are not lower: 215 and 216 against 213 and 213.
- Mean native is lower by 9.7-11.4 ms and the mean overrun halves
  (10.1-15.9 ms against 20.3-25.2 ms).
- The one candidate window over 300 ms is window 0 of run 2, the first
  window of the process before any callsign is known (352 ms; its rows sum to
  about 100 ms: `S1-floor` 11, `S2-rest` 43, `ap-retry` 43). The ticket's pass
  rule excludes the first window.
- `S1-floor` on the parent's pool windows took 68-203 ms; on the candidate
  7-128 ms. The parent's `S2-rest` skipped 90-145 candidates per window; the
  candidate's skipped 0 on most windows.
- `ap-retry` rows appear on every candidate window, for example (run 2,
  window 2):

  ```
  candidate primary decode: elapsed=250ms exhausted=true stages=[("S1-floor", 12, 37, 0), ("S2-rest", 63, 61, 0), ("ap-retry", 148, 0, 73), ("ap-retry-work", 589, 33, 1285), ("fft-fallback", 74, 2142, 0), ...]
  parent    primary decode: elapsed=267ms exhausted=true stages=[("S1-floor", 85, 37, 0), ("S2-rest", 149, 19, 107), ("fft-fallback", 0, 693, 4), ...]
  ```

- Delivered decodes with `ap > 0`: none in any of the four runs, parent or
  candidate. No delivered decode depended on an a-priori retry here.
- This replay is busier on the jtdx windows than the in-process A/B because
  the station delivers the ft8_lib reference decodes too; the native pass
  adds 5 (parent) and 7-8 (candidate) decodes per run.

## Pi qualification protocol

Pi qualification: not run (needs a Raspberry Pi 5 or 4 and /Volumes/data/pancetta-corpus/ft8/20m_20261220_15)

On each Pi (Raspberry Pi 5 and Raspberry Pi 4), on a quiet host, using a
build without the PAN-583 idle spin:

1. Build both binaries, after `mkdir -p /tmp/pan592` and `git fetch origin`.
   The branch has merged main since the runs above, so the parent is the
   main commit it last merged, not 91d9951; the two binaries then differ only
   by PAN-592:
   - parent: `git checkout "$(git merge-base origin/main origin/PAN-592)" && cargo build --profile release-fast -p pancetta && cp target/release-fast/pancetta /tmp/pan592/pancetta-parent`
   - candidate: `git checkout origin/PAN-592 && cargo build --profile release-fast -p pancetta && cp target/release-fast/pancetta /tmp/pan592/pancetta-candidate`
2. Make the replay directory from the 41 contiguous files:
   `mkdir -p /tmp/pan592/replay41 && ln -s /Volumes/data/pancetta-corpus/ft8/20m_20261220_15/*.wav /tmp/pan592/replay41/`
3. Make a directory for the config and one for the logs, and write
   `/tmp/pan592/cfg/standard.toml`. Keep the logs out of the config's
   directory: the config watcher logs a reload-debounce line for every log
   write there.

   ```sh
   mkdir -p /tmp/pan592/cfg /tmp/pan592/logs
   ```

   ```toml
   [station]
   callsign = "K1ABC"

   [decoder]
   effort = "standard"
   ```

4. Run each binary twice, interleaved (parent, candidate, parent, candidate),
   without `RAYON_NUM_THREADS`, recording `uptime` before each run. The
   headless station writes its log to stdout, so capture stdout and stderr
   together (`> ... 2>&1`):

   ```sh
   RUST_LOG=pancetta=debug,decode.budget=debug /tmp/pan592/pancetta-<arm> \
     --config /tmp/pan592/cfg/standard.toml --data-dir "$(mktemp -d)" \
     --headless --replay /tmp/pan592/replay41 > /tmp/pan592/logs/<arm>-<n>.log 2>&1
   ```

5. Summarise and compare each parent/candidate pair:
   `python3 scripts/pan592_replay_summary.py /tmp/pan592/logs/parent-<n>.log /tmp/pan592/logs/candidate-<n>.log`

Numbers to compare: mean and max native ms, windows past the deadline,
windows over 300 ms, mean overrun, delivered total, native-added total, the
`ap-retry` and `ap-retry-work` rows per window, and the delivered decodes with
`ap > 0` for both binaries.

Pass rule:

- On a Pi 5, every window after the first ends its native pass within 300 ms.
  List any window that does not, with its stage rows.
- Delivered decodes are not lower than the parent's on the same host (the
  ticket's baseline is 757-763 on the 41 windows).
- The delivered decodes with `ap > 0` are listed for both binaries, so any
  decode only an a-priori retry found is visible before and after.

If a Pi 5 window still ends past 300 ms with the `ap-retry` row near 0 ms, the
remainder is in-flight `S2-rest` or `fft-fallback` work and belongs in a new
ticket (plan decision D12).
