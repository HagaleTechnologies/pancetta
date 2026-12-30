# PAN-600: FT4 AP retry budget, synthetic same-host evidence

## Question

Does deferring FT4 a-priori (AP) retries to the existing budgeted stage bring Eco and Standard within their slot budgets, and what decodes does that deferment cost? The AP ladder itself and the unlimited budget are unchanged.

## Host and revisions

Parent is `d3caf7b69e4a4c91baa9cadbd0a195ff2fe875b0` plus the probe's `ap_decodes` and `MY_EVERY` instrumentation. Candidate is this branch's working tree. Both `ft4_budget_probe` binaries were built with `cargo build --profile release-fast -p pancetta-research --example ft4_budget_probe` on the same host, then run interleaved. Parent was copied to `/tmp/pan600/probe-parent` before the decoder edit; candidate to `/tmp/pan600/probe-cand` after. The host is an AMD Ryzen 9 5950X with 32 logical CPUs, x86_64. Load was high and varied, so these timings are same-host evidence, not a Pi result.

Uptime before each run (the first load average is shown):

| Run | Parent | Candidate |
| -- | -- | -- |
| ticket1 | 38.64 | 36.75 |
| ticket2 | 36.85 | 36.38 |
| control | 41.14 | 41.14 |
| one_thread | 43.85 | 44.26 |
| dense | 44.26 | 51.46 |
| mixed | 47.73 | 44.84 |
| stage | 38.97 | 38.97 |
| ticket3-load-rerun | 37.73 | 36.89 |

The load exceeded 32 CPUs, so the ticket configuration was rerun as `ticket3-load-rerun`; that block is reported as well. Load remained above 32. The two required runs are `ticket1` and `ticket2`; the rerun supports the same budget result.

## Tests that failed on the parent

With the new tests but unchanged decoder, `cargo test -p pancetta-ft8 --lib ap_retry_budget_tests` had 6 pass and 2 fail: `ft4_expired_budget_admits_no_ap_bp_run` observed (1, 52, 0, 0) instead of (1, 0, 0, 1), and `ft4_admission_stops_between_hypotheses` observed (1, 42, 0, 0) instead of (1, 5, 0, 1). `cargo test -p pancetta-ft8 --test ft4_budget_tests` had 3 pass and 3 fail: `ft4_expired_budget_runs_no_ap_retries` found no `ap-retry-work` row, `ft4_ap_retry_rows_count_the_retries` counted zero `ap-retry` rows, and `ft4_report_has_one_s1_sweep_row_between_floor_and_rest` saw `fft-fallback` immediately after `S2-rest`.

## Ticket configuration: 4 threads, AP=20, 5 slots x 8 signals

`AP=20 SLOTS=5 SIGNALS=8 BUDGETS=1,250,0 RAYON_NUM_THREADS=4`:

| Run | Arm | Budget ms | mean_ms | max_ms | decodes | ap_decodes | digest |
| -- | -- | -- | -- | -- | -- | -- | -- |
| ticket1 | parent | 1 | 208 | 228 | 28 | 0 | 446b33093eb9624d |
| ticket1 | parent | 250 | 273 | 317 | 29 | 0 | a3b25b20996042a1 |
| ticket1 | parent | 0 | 1399 | 1512 | 37 | 0 | 3b33dc29f778a11f |
| ticket1 | cand | 1 | 19 | 24 | 28 | 0 | 446b33093eb9624d |
| ticket1 | cand | 250 | 253 | 254 | 37 | 0 | f217d6eebf97cb49 |
| ticket1 | cand | 0 | 1398 | 1474 | 37 | 0 | 3b33dc29f778a11f |
| ticket2 | parent | 1 | 203 | 229 | 28 | 0 | 446b33093eb9624d |
| ticket2 | parent | 250 | 262 | 271 | 29 | 0 | f8c7563bf9fb4c37 |
| ticket2 | parent | 0 | 1414 | 1521 | 37 | 0 | 3b33dc29f778a11f |
| ticket2 | cand | 1 | 28 | 33 | 28 | 0 | 446b33093eb9624d |
| ticket2 | cand | 250 | 252 | 253 | 37 | 0 | 8d262eac392e80e7 |
| ticket2 | cand | 0 | 1440 | 1476 | 37 | 0 | 3b33dc29f778a11f |
| ticket3-load-rerun | parent | 1 | 199 | 215 | 28 | 0 | 446b33093eb9624d |
| ticket3-load-rerun | parent | 250 | 266 | 281 | 29 | 0 | f8c7563bf9fb4c37 |
| ticket3-load-rerun | parent | 0 | 1424 | 1483 | 37 | 0 | 3b33dc29f778a11f |
| ticket3-load-rerun | cand | 1 | 24 | 30 | 28 | 0 | 446b33093eb9624d |
| ticket3-load-rerun | cand | 250 | 252 | 255 | 37 | 0 | 4372a3d1d5a633d3 |
| ticket3-load-rerun | cand | 0 | 1312 | 1369 | 37 | 0 | 3b33dc29f778a11f |

The candidate meets both fixed mean gates in each run: Eco <=51 ms and Standard <=300 ms. Maxima are in the table. The unlimited digest is `3b33dc29f778a11f` for both binaries in every run. At Eco the native texts also have the same digest. The 250 ms budget's digest can vary with scheduling; identity is asserted only for unlimited budget.

## No-AP control and one thread

`SLOTS=5 SIGNALS=8 BUDGETS=1,250 RAYON_NUM_THREADS=4`:

| Run | Arm | Budget ms | mean_ms | max_ms | decodes | ap_decodes | digest |
| -- | -- | -- | -- | -- | -- | -- | -- |
| control | parent | 1 | 23 | 25 | 28 | 0 | 446b33093eb9624d |
| control | parent | 250 | 253 | 258 | 36 | 0 | 7c3d32da627e6777 |
| control | cand | 1 | 23 | 27 | 28 | 0 | 446b33093eb9624d |
| control | cand | 250 | 252 | 252 | 36 | 0 | 5ae1182c8612ad96 |

`AP=20 SLOTS=3 SIGNALS=8 BUDGETS=1,250 RAYON_NUM_THREADS=1 PRINT_STAGES=1`:

| Run | Arm | Budget ms | mean_ms | max_ms | decodes | ap_decodes | digest |
| -- | -- | -- | -- | -- | -- | -- | -- |
| one_thread | parent | 1 | 716 | 818 | 17 | 0 | 93a8b055d70de00b |
| one_thread | parent | 250 | 775 | 844 | 18 | 0 | 3752dd1f76041643 |
| one_thread | cand | 1 | 45 | 52 | 17 | 0 | 93a8b055d70de00b |
| one_thread | cand | 250 | 252 | 254 | 19 | 0 | 421a35abf29c6b10 |

The no-AP Standard pass still reached 258 ms, reflecting the `S2-rest` tail rather than AP work. The one-thread run shows the in-attempt parent AP cost clearly; the candidate's AP stage admitted no BP runs at these budgets.

## Stage-row sample

`AP=20 SLOTS=2 SIGNALS=8 BUDGETS=1,250 RAYON_NUM_THREADS=4 PRINT_STAGES=1`, slot `synth0`:

```
parent 1 synth0: [("S1-floor", 8, 12, 0), ("S1-sweep", 177, 0, 38), ("S2-rest", 0, 0, 150), ("fft-fallback", 0, 0, 38), ("S4-cross-cycle", 0, 0, 1), ("S5-multipass", 0, 0, 3), ("S6-joint-pair", 0, 0, 1)]
cand 1 synth0: [("S1-floor", 10, 12, 0), ("S1-sweep", 0, 0, 38), ("S2-rest", 0, 0, 150), ("ap-retry", 0, 0, 38), ("ap-retry-work", 0, 0, 0), ("fft-fallback", 0, 0, 38), ("S4-cross-cycle", 0, 0, 1), ("S5-multipass", 0, 0, 3), ("S6-joint-pair", 0, 0, 1)]
parent 250 synth0: [("S1-floor", 9, 12, 0), ("S1-sweep", 236, 4, 0), ("S2-rest", 0, 0, 150), ("fft-fallback", 323, 737, 0), ("S4-cross-cycle", 0, 0, 1), ("S5-multipass", 0, 0, 3), ("S6-joint-pair", 0, 0, 1)]
cand 250 synth0: [("S1-floor", 10, 12, 0), ("S1-sweep", 89, 4, 0), ("S2-rest", 141, 13, 16), ("ap-retry", 1, 0, 155), ("ap-retry-work", 0, 0, 0), ("fft-fallback", 788, 1685, 74), ("S4-cross-cycle", 0, 0, 1), ("S5-multipass", 0, 0, 3), ("S6-joint-pair", 0, 0, 1)]
```

## AP-dense cost

`TO_MY=1 SNR_LO=-24 SNR_HI=-14 SLOTS=8 SIGNALS=10 AP=20 MERGE_REF=1 BUDGETS=1,250,800,0 RAYON_NUM_THREADS=4`:

| Run | Arm | Budget ms | decodes | ap_decodes | delivered | digest |
| -- | -- | -- | -- | -- | -- | -- |
| dense | parent | 1 | 12 | 6 | 13 | cc40e298d4840cae |
| dense | parent | 250 | 12 | 6 | 13 | cc40e298d4840cae |
| dense | parent | 800 | 12 | 6 | 13 | cc40e298d4840cae |
| dense | parent | 0 | 13 | 6 | 14 | 7edd1aeb7663ae6b |
| dense | cand | 1 | 6 | 0 | 11 | f6acfe478e18f554 |
| dense | cand | 250 | 6 | 0 | 11 | f6acfe478e18f554 |
| dense | cand | 800 | 13 | 6 | 14 | 7edd1aeb7663ae6b |
| dense | cand | 0 | 13 | 6 | 14 | 7edd1aeb7663ae6b |

## Mixed cost

`MY_EVERY=4 SNR_LO=-22 SNR_HI=-8 SLOTS=8 SIGNALS=14 AP=20 MERGE_REF=1 BUDGETS=1,250,800,0 RAYON_NUM_THREADS=4`:

| Run | Arm | Budget ms | decodes | ap_decodes | delivered | digest |
| -- | -- | -- | -- | -- | -- | -- |
| mixed | parent | 1 | 40 | 2 | 47 | 4d8692a7cb79941a |
| mixed | parent | 250 | 42 | 1 | 48 | 64819b5cec58e15c |
| mixed | parent | 800 | 46 | 3 | 48 | cb8c1851cdaeff82 |
| mixed | parent | 0 | 46 | 3 | 48 | cb8c1851cdaeff82 |
| mixed | cand | 1 | 39 | 0 | 47 | e9578c87160e5c4f |
| mixed | cand | 250 | 44 | 0 | 48 | 6dfa9049ac79d526 |
| mixed | cand | 800 | 45 | 2 | 48 | 93f8f576d5a0351b |
| mixed | cand | 0 | 46 | 3 | 48 | cb8c1851cdaeff82 |

On the AP-dense set Eco and Standard deliver 2 fewer texts (11 versus 13) and 6 fewer AP decodes (0 versus 6) than the parent. At 800 ms and unlimited the candidate delivers one more text than the parent at 800 ms, and the same 14 at unlimited; each has 6 AP decodes. On the mixed set Eco delivers the same 47 texts but has 2 fewer AP decodes; Standard delivers the same 48 but has 1 fewer AP decode; 800 ms delivers the same 48 but has 1 fewer AP decode. Unlimited has the same 48 texts and 3 AP decodes. FT4 Deep and Max both resolve to 800 ms in the station; this probe's 0 is an explicitly unlimited comparison, not the station's Max preset.

## Unlimited identity

The ticket runs share digest `3b33dc29f778a11f`; AP-dense shares `7edd1aeb7663ae6b`; mixed shares `cb8c1851cdaeff82` between parent and candidate at unlimited. The frozen `ft4_budget_baseline.json` test passes at 1 and 4 rayon threads in default and `PANCETTA_FT4_BUDGET_EXACT=1` modes on this host. The fixture was not re-blessed.

## Known limits

Deferring AP retries trades weak AP-only decodes for timely Eco and Standard passes. On a busy Standard slot `S1-sweep` and `S2-rest` can use the budget before `ap-retry`; prioritizing a QSO partner within that stage cannot recover time already spent. The remaining 30–50 ms `S2-rest` tail can occur even with no AP context. The x86 run cannot establish the Pi bound or off-air identity.

## Pi qualification

Pi qualification: not run (needs a Raspberry Pi 5 and /Volumes/data/pancetta-corpus/ft4/20m_20261220_15)

On a quiet Raspberry Pi 5, build `ft4_budget_probe` at the parent revision listed above and at the candidate revision. Copy the candidate's probe source to the parent tree before building so both binaries print the same fields. Use the same Rust toolchain and `cargo build --profile release-fast -p pancetta-research --example ft4_budget_probe` for both. Save the binaries as `probe-parent` and `probe-candidate` in the same directory.

From that directory, take every eighth slot from the corpus and capture both AP runs and both controls.

```sh
export CORPUS=/Volumes/data/pancetta-corpus/ft4/20m_20261220_15
export PROTO=ft4 EVERY_NTH=8 MERGE_REF=1 PRINT_STAGES=1 BUDGETS=1,250,800,0 RAYON_NUM_THREADS=4
for arm in parent candidate; do
    AP=20 "./probe-$arm" > "$arm-ap.log" || exit 1
    env -u AP "./probe-$arm" > "$arm-no-ap.log" || exit 1
done
```

Check that each log has 60 slots at each budget. A `slot` line gives the WAV path in `name`, the exact native-pass wall time in `native_ns`, and the stage rows for that pass. In the candidate's AP run, require every `budget_ms=1` slot to be at or below 51,000,000 ns and every `budget_ms=250` slot to be at or below 300,000,000 ns. For each overrun, report the slot name, budget, elapsed time, and stage rows. Find its control time in the same binary's no-AP log by matching `name` and `budget_ms`.

Compare the `budget=0` digest between parent and candidate for each AP setting. Report `delivered` and `ap_decodes` from the summary line for each budget and run.

The probe output also has a synthetic regression check. From the repository root, build the example with `cargo build -p pancetta-research --example ft4_budget_probe` and check for one timed stage line per slot and budget.

```sh
env -u CORPUS PROTO=ft4 AP=20 SLOTS=2 SIGNALS=8 BUDGETS=1,250,0 \
    RAYON_NUM_THREADS=4 PRINT_STAGES=1 target/debug/examples/ft4_budget_probe > probe-stages.log &&
awk '/^  slot budget_ms=(0|1|250) native_ns=[1-9][0-9]* name="synth[01]" stages=\[/ {
    seen[$2, $4]++
}
END {
    for (key in seen) if (seen[key] == 1) count++
    exit(count != 6)
}' probe-stages.log
```
