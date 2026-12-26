# PAN-587: does a cheap score rank the timing search's winning position first? DECLINED

**Date**: 2026-12-26
**Ticket**: PAN-587
**Status**: DECLINED. The fallback sweep is unchanged: no decoder, config or CHANGELOG change. Follow-up: PAN-653.

## Question

The ticket's Outcome, verbatim:

> the sweep first measures, for each successful sweep on the gate corpus, where the winning position ranks under a cheap score; if the winner is in the top 3 for at least 99 % of successes, the sweep runs full extraction and belief propagation only on the top-ranked positions and skips the centre offset. If the measurement fails that bar, the ticket closes with the measurement recorded in `research/experiments/` and no code change. Expected win if it passes: 40-60 % of native decode CPU on top of the per-trial tickets.

The quality gate: on the gate harness the unlimited-budget delivered set loses no decode, delivered decodes at the 250 ms and 1000 ms budgets do not fall, and the hard-200 scorecard shows no recall loss and no new unverified decodes.

## Answer

No cheap score reaches the bar. The best top-3 winner share is 65.2 % (`exp_sum`, fixtures at the station window, n = 46), and 62.3 % on 2,273 synthetic successes (`hard`, 95 % lower bound 60.2 %), against 99 %. The fixed sweep order the code uses today already scores 54-62 %, so a cheap score adds little to the ordering. Under the looser "any decoding position" reading the best cheap scores reach 99-100 %, but the change the ticket specifies (top 3 only, skip the centre offset) still fails the gate harness under either reading, because it delivers a different position, with a different SNR and frequency, in 60-72 % of successes (see `## Which winner decides`). Scenario 2 (the invariant) has nothing to compare, because no screened sweep was built: no file under `pancetta-ft8/` or `pancetta/` changes, so every baseline decode is delivered as before. The ticket closes by its own rule: the measurement is recorded here and the sweep is unchanged.

## Method

The measurement was taken in the planning container: an AMD Ryzen 9 5950X (32 threads, other tenants on the host), release builds, one rayon worker, checkout at `ac8d589`. This note records that run's output in Appendix C. It was written in the implement container at `1972eab`, where `pancetta-ft8/src/decoder.rs` is byte-identical to `ac8d589`, from the plan's recorded run; this container did not re-run the probes. Rank, share and count values are deterministic at an unlimited budget, so Appendix C's numbers are the measurement. The baseline trial time and the `Trial time vs baseline` column come from wall-clock timings and vary by a few points between runs.

**Builds.** Two collectors produced the numbers:

```bash
cargo build --release -p pancetta-ft8 --features decode-counters --example opt_profile
cargo build --release -p pancetta-research --features pancetta-ft8/decode-counters --example ft4_budget_probe
```

**The probe.** Appendix A is a scratch probe under the existing local-only `decode-counters` feature. It runs all 21 sweep trials, returns the same first success the sweep would have returned, and records for every position whether it fits the buffer, seven cheap scores, whether the trial decodes (with text, frequency, time offset and SNR), and the time spent in extraction, LLRs and BP. It is inert unless `PAN587_PROBE` names a file, and a sweep with it off is byte-identical to today's. It is output-neutral: on synthetic set S1 the decode digest is `77227305ddb26372` with and without the probe (345 decodes both ways), and on the fixtures `python3 scripts/opt_gate.py compare` between a clean run and the probe run prints `RESULT: PASS unlimited reference, native and delivered sets match`.

**Datasets.** Four datasets, each recorded by the probe:

| Dataset | Settings | Successes (n) |
|---|---|---|
| Fixtures, recorded window | the 13 in-repo recordings under `pancetta-ft8/tests/fixtures/wav/`, one WAV per run: `PAN587_PROBE=<file> opt_profile --corpus <dir> --mode native --budgets unlimited --window recorded --threads 1 --json <file>`; the collector decodes the first window once untimed, so the ranking script halves each file (`--halve`) | 102 |
| Fixtures, production window | the same with `--window production` | 46 |
| Synthetic S1-S4, 180,000 samples | `ft4_budget_probe` with `PROTO=ft8 SLOTS=40 BUDGETS=0 RAYON_NUM_THREADS=1`; S1 `SEED=20261224 SIGNALS=14 SNR_LO=-24 SNR_HI=-10`, S2 `SEED=20261225 SIGNALS=20 SNR_LO=-26 SNR_HI=-12`, S3 `SEED=20261226 SIGNALS=10 SNR_LO=-22 SNR_HI=-8`, S4 `SEED=20261227 SIGNALS=14 SNR_LO=-26 SNR_HI=-14`, all `SLOT_LEN=180000`; expected decode digests `77227305ddb26372`, `e50e7a9618b119a0`, `e64ce7fc5ea6c8bd`, `949f5c822331806d` | 2,273 |
| Synthetic S1P, 162,000 samples | S1's settings with `SLOT_LEN=162000`; digest `49077864cb95a862` | 680 |

**The seven scores.** Each is computed from the 79 by 8 linear tone magnitudes the trial already extracted, and uses only the 21 Costas symbols except where noted. Higher ranks better.

| Name | Definition | Symbols and bins a production version would need |
|---|---|---|
| `exp_sum` | sum of the magnitude at each Costas symbol's expected tone | 21 symbols, 1 bin |
| `frac` | `exp_sum` divided by the sum of all 8 tones over the same symbols | 21 symbols, 8 bins |
| `pow_frac` | the same in power | 21 symbols, 8 bins |
| `exp_db` | mean over the 21 symbols of dB(expected) minus dB(mean of the other 7) | 21 symbols, 8 bins |
| `hard` | count of Costas symbols where the expected tone is the largest, with `frac` as tie-break | 21 symbols, 8 bins |
| `sync_db` | the decoder's own coarse sync metric (`decoder.rs:31797`) recomputed on trial magnitudes: dB difference to the two frequency neighbours and the two time neighbours | 21 symbols, 8 bins |
| `all79_log` | mean over all 79 symbols of ln(largest tone over mean of the others); no belief propagation, but not cheap | 79 symbols, 8 bins |

**Definitions.** A position is valid when its extraction fits the buffer. Rank is 1 plus the number of valid positions with a strictly higher score. The winner is the first decoding position in sweep order, which is what the baseline delivers and what the ticket's counters recorded. "Any decoding position" is the best rank among all positions that decode. The fixed sweep order is the baseline ranking (trial ordinal as rank). With the centre time offset skipped, ranks are computed among the 18 remaining positions, and a winner inside the centre row counts as a miss.

Shares come with a Wilson 95 % lower bound on the top-3 share.

## Results

### Where the winner lies

Share of successes whose winner (the first decoding position in sweep order) lies in each part of the grid, and the size of the decoding set:

| Measure | Ticket, 40-window (222) | Fixtures, recorded (102) | Fixtures, production (46) | Synthetic S1-S4 (2,273) | Synthetic S1P (680) |
|---|---|---|---|---|---|
| First valid trial | 43 % | 43.1 % | 41.3 % | 48.3 % | 49.3 % |
| Earliest time offset | 52 % | 56.9 % | 54.3 % | 60.0 % | 62.1 % |
| Latest time offset | 19 % | 14.7 % | 15.2 % | 14.9 % | 17.4 % |
| Centre time offset row (3 positions) | 2 % | 3.9 % | 4.3 % | 4.0 % | 3.5 % |
| Centre position (dt 0, df 0) | not given | 0.0 % | 0.0 % | 0.6 % | 0.4 % |
| Decoding positions per success, mean | not given | 5.36 | 5.00 | 5.26 | 5.47 |
| Exactly one decoding position | not given | 13.7 % | 15.2 % | 12.9 % | 13.7 % |

The ticket's counter shape reproduces on every dataset.

### Winner-rank tables

Each dataset appears twice: all 21 positions, and the centre time offset skipped. `Winner top 1`, `Top 3` and `Top 5` are the shares of successes whose winner ranks in the top 1, 3 or 5 under each score. Every `Top 3` value is below the ticket's 99 % bar, in both variants of every dataset.

**Fixtures, 13 in-repo recordings, recorded window (180,000 samples, the gate default), n = 102 successes.**

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 43.1 % | 56.9 % | 60.8 % | 47.2 % | n/a | n/a | n/a |
| `exp_sum` | 30.4 % | 59.8 % | 74.5 % | 50.1 % | 94.1 % | 100.0 % | 100.0 % |
| `frac` | 21.6 % | 52.0 % | 70.6 % | 42.4 % | 96.1 % | 100.0 % | 100.0 % |
| `sync_db` | 15.7 % | 46.1 % | 62.7 % | 36.7 % | 72.5 % | 98.0 % | 100.0 % |
| `pow_frac` | 21.6 % | 52.9 % | 74.5 % | 43.3 % | 94.1 % | 100.0 % | 100.0 % |
| `hard` | 19.6 % | 56.9 % | 77.5 % | 47.2 % | 92.2 % | 100.0 % | 100.0 % |
| `all79_log` | 7.8 % | 20.6 % | 31.4 % | 13.9 % | 36.3 % | 54.9 % | 73.5 % |
| `exp_db` | 21.6 % | 50.0 % | 67.6 % | 40.5 % | 96.1 % | 100.0 % | 100.0 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 43.1 % | 56.9 % | 60.8 % | 47.2 % | n/a | n/a | n/a |
| `exp_sum` | 30.4 % | 59.8 % | 74.5 % | 50.1 % | 94.1 % | 100.0 % | 100.0 % |
| `frac` | 21.6 % | 52.0 % | 71.6 % | 42.4 % | 96.1 % | 100.0 % | 100.0 % |
| `sync_db` | 15.7 % | 46.1 % | 64.7 % | 36.7 % | 72.5 % | 99.0 % | 100.0 % |
| `pow_frac` | 21.6 % | 54.9 % | 78.4 % | 45.2 % | 94.1 % | 100.0 % | 100.0 % |
| `hard` | 21.6 % | 56.9 % | 78.4 % | 47.2 % | 94.1 % | 100.0 % | 100.0 % |
| `exp_db` | 21.6 % | 52.9 % | 69.6 % | 43.3 % | 96.1 % | 100.0 % | 100.0 % |

**Fixtures, 13 in-repo recordings, production window (162,000 samples, the station window), n = 46 successes.**

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 41.3 % | 54.3 % | 58.7 % | 40.2 % | n/a | n/a | n/a |
| `exp_sum` | 34.8 % | 65.2 % | 82.6 % | 50.8 % | 93.5 % | 100.0 % | 100.0 % |
| `frac` | 21.7 % | 52.2 % | 78.3 % | 38.1 % | 93.5 % | 100.0 % | 100.0 % |
| `sync_db` | 19.6 % | 52.2 % | 69.6 % | 38.1 % | 67.4 % | 95.7 % | 100.0 % |
| `pow_frac` | 26.1 % | 54.3 % | 82.6 % | 40.2 % | 93.5 % | 100.0 % | 100.0 % |
| `hard` | 28.3 % | 60.9 % | 87.0 % | 46.5 % | 91.3 % | 100.0 % | 100.0 % |
| `all79_log` | 13.0 % | 30.4 % | 52.2 % | 19.1 % | 47.8 % | 65.2 % | 80.4 % |
| `exp_db` | 26.1 % | 47.8 % | 78.3 % | 34.1 % | 97.8 % | 100.0 % | 100.0 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 41.3 % | 54.3 % | 58.7 % | 40.2 % | n/a | n/a | n/a |
| `exp_sum` | 34.8 % | 65.2 % | 80.4 % | 50.8 % | 93.5 % | 100.0 % | 100.0 % |
| `frac` | 21.7 % | 52.2 % | 80.4 % | 38.1 % | 93.5 % | 100.0 % | 100.0 % |
| `sync_db` | 19.6 % | 52.2 % | 71.7 % | 38.1 % | 67.4 % | 97.8 % | 100.0 % |
| `pow_frac` | 26.1 % | 58.7 % | 82.6 % | 44.3 % | 93.5 % | 100.0 % | 100.0 % |
| `hard` | 32.6 % | 60.9 % | 87.0 % | 46.5 % | 95.7 % | 100.0 % | 100.0 % |
| `exp_db` | 26.1 % | 54.3 % | 80.4 % | 40.2 % | 97.8 % | 100.0 % | 100.0 % |

**Synthetic S1-S4 pooled, 180,000 samples, n = 2,273 successes.**

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 48.3 % | 60.0 % | 64.0 % | 58.0 % | n/a | n/a | n/a |
| `exp_sum` | 31.3 % | 60.8 % | 80.0 % | 58.8 % | 94.0 % | 98.7 % | 99.3 % |
| `frac` | 30.9 % | 61.4 % | 80.4 % | 59.4 % | 94.3 % | 98.9 % | 99.4 % |
| `sync_db` | 24.4 % | 58.5 % | 77.5 % | 56.4 % | 89.9 % | 98.4 % | 99.4 % |
| `pow_frac` | 31.3 % | 61.4 % | 81.5 % | 59.4 % | 94.5 % | 99.2 % | 99.5 % |
| `hard` | 33.7 % | 62.3 % | 82.1 % | 60.2 % | 94.1 % | 98.7 % | 99.3 % |
| `all79_log` | 19.3 % | 38.5 % | 48.8 % | 36.6 % | 73.8 % | 84.2 % | 86.0 % |
| `exp_db` | 31.0 % | 60.9 % | 80.0 % | 58.9 % | 93.8 % | 98.6 % | 99.4 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 48.3 % | 60.0 % | 64.0 % | 58.0 % | n/a | n/a | n/a |
| `exp_sum` | 31.2 % | 64.0 % | 81.3 % | 62.0 % | 93.9 % | 98.5 % | 99.3 % |
| `frac` | 31.1 % | 64.1 % | 81.6 % | 62.1 % | 94.1 % | 98.9 % | 99.3 % |
| `sync_db` | 24.3 % | 60.9 % | 79.8 % | 58.9 % | 89.8 % | 98.3 % | 99.3 % |
| `pow_frac` | 31.4 % | 64.3 % | 83.1 % | 62.3 % | 94.2 % | 98.9 % | 99.4 % |
| `hard` | 33.8 % | 64.8 % | 85.4 % | 62.8 % | 93.8 % | 98.5 % | 99.2 % |
| `exp_db` | 31.3 % | 64.0 % | 81.4 % | 62.0 % | 93.8 % | 98.6 % | 99.3 % |

**Synthetic S1P, 162,000 samples, n = 680 successes.**

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 49.3 % | 62.1 % | 65.0 % | 58.4 % | n/a | n/a | n/a |
| `exp_sum` | 32.2 % | 60.0 % | 81.0 % | 56.3 % | 96.5 % | 99.9 % | 100.0 % |
| `frac` | 31.0 % | 61.0 % | 80.1 % | 57.3 % | 96.8 % | 100.0 % | 100.0 % |
| `sync_db` | 27.9 % | 59.4 % | 78.1 % | 55.7 % | 92.8 % | 99.4 % | 100.0 % |
| `pow_frac` | 30.7 % | 61.0 % | 81.0 % | 57.3 % | 96.9 % | 100.0 % | 100.0 % |
| `hard` | 36.0 % | 61.9 % | 81.8 % | 58.2 % | 96.8 % | 99.9 % | 100.0 % |
| `all79_log` | 17.1 % | 34.0 % | 44.7 % | 30.5 % | 74.1 % | 80.7 % | 82.8 % |
| `exp_db` | 31.0 % | 61.6 % | 79.9 % | 57.9 % | 96.8 % | 99.9 % | 100.0 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position

| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 49.3 % | 62.1 % | 65.0 % | 58.4 % | n/a | n/a | n/a |
| `exp_sum` | 31.8 % | 64.4 % | 83.2 % | 60.7 % | 96.8 % | 99.7 % | 99.7 % |
| `frac` | 30.6 % | 64.1 % | 81.6 % | 60.4 % | 96.3 % | 99.7 % | 99.7 % |
| `sync_db` | 27.9 % | 60.9 % | 78.7 % | 57.2 % | 92.9 % | 99.6 % | 99.7 % |
| `pow_frac` | 30.3 % | 64.9 % | 84.3 % | 61.2 % | 96.8 % | 99.7 % | 99.7 % |
| `hard` | 35.7 % | 65.0 % | 85.7 % | 61.3 % | 96.5 % | 99.6 % | 99.7 % |
| `exp_db` | 30.6 % | 64.1 % | 81.5 % | 60.4 % | 96.3 % | 99.7 % | 99.7 % |

### Counter caveats

- Successes are not distinct texts. The 102 fixture successes at the recorded window carry 40 distinct texts, because neighbouring candidates decode the same message. Synthetic S1-S4: 2,273 successes carry 922 distinct winning texts; S1P: 680 carry 265.
- "Sweeps started" includes sweeps with no position that fits the buffer: 910 of 1,936 at the station window, 215 of 1,985 at the recorded window. Every trial of those returns `InsufficientData` at no cost.
- The fixtures are a small, clustered sample (successes come from 7 of 13 recordings at the recorded window and 3 at the station window), which is why the synthetic sets pad them.

## Why the winner ranks poorly

A success decodes at about 5 of the 21 positions, and only 13-15 % of successes decode at exactly one. Time is the outer loop of the grid, so the delivered position is the earliest of that block: its early edge. A cheap Costas score is highest near the block's centre. Its top-ranked position decodes in 91-98 % of successes, but it is the delivered winner in only 20-36 % of them (every Costas score except `sync_db`, all four datasets). A ranking that finds the centre finds a position that decodes, and loses the position the baseline delivers. Whether the signal's true timing sits systematically near the grid's early edge, so that re-centring the grid would help, is something this data does not separate, and this note does not claim it.

## Which winner decides

"Winner" has two readings:

1. **The first decoding position in sweep order.** This is what the code delivers (`decoder.rs:12207` returns at the first trial that passes the gates) and what the ticket's counters recorded. The ticket's "winning trials" are these, so this is the ticket's own measure.
2. **Any decoding position.** The best rank among all positions that decode, under the score.

Any-position top-3 shares: every Costas score except `sync_db` reaches 100 % on both fixture sets (`sync_db` 95.7-98.0 %). Synthetic S1-S4 is 98.4-99.2 %; the best is `pow_frac` at 99.2 %, with a 95 % lower bound of 98.8 % (Wilson, 2,255 of 2,273). S1P is 99.4-100 %. Under this reading the bar is near or at 99 %.

The ticket's pass design replayed (run only the top 3 by score, deliver the first that decodes), per dataset:

**Fixtures, recorded window (n = 102).**

Ticket's pass design replayed: top 3 only, first decode in score order

| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 100.0 % | 34.3 % | 34.3 % |
| `frac` | 100.0 % | 25.5 % | 27.5 % |
| `hard` | 100.0 % | 27.5 % | 29.4 % |

**Fixtures, production window (n = 46).**

Ticket's pass design replayed: top 3 only, first decode in score order

| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 100.0 % | 37.0 % | 37.0 % |
| `frac` | 100.0 % | 28.3 % | 28.3 % |
| `hard` | 100.0 % | 37.0 % | 37.0 % |

**Synthetic S1-S4 (n = 2,273).**

Ticket's pass design replayed: top 3 only, first decode in score order

| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 98.7 % | 34.2 % | 37.7 % |
| `frac` | 98.9 % | 34.1 % | 37.7 % |
| `hard` | 98.6 % | 37.0 % | 39.9 % |

**Synthetic S1P (n = 680).**

Ticket's pass design replayed: top 3 only, first decode in score order

| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 99.9 % | 34.3 % | 35.7 % |
| `frac` | 100.0 % | 33.7 % | 36.6 % |
| `hard` | 99.9 % | 38.4 % | 40.4 % |

Running only the top 3 keeps 98.6-100 % of successes. The synthetic successes it drops (24-32 of 2,273) are all true messages from the synthetic template, not false decodes. But only 28-40 % of successes stay within the gate's 0.1 dB and 0.1 Hz of today's decode, because the delivered position moves.

The decision uses reading 1, the ticket's own. Under it the bar fails by 34 points or more on every dataset. Under reading 2, the change the ticket specifies fails the ticket's quality gate on the harness: `scripts/opt_gate.py` keys every shared decode by recording and text, and fails one whose SNR or frequency moves by more than 0.1 dB or 0.1 Hz (`scripts/opt_gate.py:49-50,238-239`). The replay moves 60-72 % of successes. So the sweep does not change under either reading. The design that keeps the gate's identity is the backfill lead in `## Leads outside this ticket's bar`, which went to PAN-653.

## The centre offset

"The centre offset" is read as the centre time offset, the row of three positions at time offset 0. That reading matches the ticket's count (5 of 222 winners). The row holds 3.5-4.3 % of winners in these datasets, against the ticket's 2 %. The centre position alone (dt 0, df 0) holds 0-0.6 %. Skipping the row would change the delivered decode for those successes; skipping the centre position alone would change 0-0.6 % of them. The verdict does not depend on which reading is used.

## Leads outside this ticket's bar

### (a) Top K with fixed-order backfill

The design: screen every valid position with a cheap Costas score (estimated at 27 % of one trial's extraction: 21 of 79 symbols), run the top K in full, and if one decodes at position p, run the positions before p in sweep order until one decodes. Trial outcomes do not depend on the order trials run in: each trial builds a fresh frequency tracker (`decoder.rs:12041-12060`), `LdpcDecoder::decode_soft` takes `&self` (`decoder.rs:17212`), and the ±0.5 bin sharing changes only cost, not outcome (`wiki/pages/decoder-cost-gate.md`, PAN-584 bullet). So this design delivers exactly today's decode whenever any decoding position is in the top K. It is outside this ticket's bar (which ranks the first-in-order winner) and outside its quality gate's wording, so it is recorded here as a lead.

Backfill tables, per dataset (K = 3 and K = 5):

**Fixtures, recorded window (n = 102).**

Top K with fixed-order backfill (baseline trial time 22449 ms)

| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 102 of 102 (100.0 %) | 0 | 24 % |
| `exp_sum` | 5 | 102 of 102 (100.0 %) | 0 | 33 % |
| `frac` | 3 | 102 of 102 (100.0 %) | 0 | 24 % |
| `frac` | 5 | 102 of 102 (100.0 %) | 0 | 33 % |
| `hard` | 3 | 102 of 102 (100.0 %) | 0 | 23 % |
| `hard` | 5 | 102 of 102 (100.0 %) | 0 | 33 % |

**Fixtures, production window (n = 46).**

Top K with fixed-order backfill (baseline trial time 12486 ms)

| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 46 of 46 (100.0 %) | 0 | 24 % |
| `exp_sum` | 5 | 46 of 46 (100.0 %) | 0 | 34 % |
| `frac` | 3 | 46 of 46 (100.0 %) | 0 | 24 % |
| `frac` | 5 | 46 of 46 (100.0 %) | 0 | 34 % |
| `hard` | 3 | 46 of 46 (100.0 %) | 0 | 24 % |
| `hard` | 5 | 46 of 46 (100.0 %) | 0 | 34 % |

**Synthetic S1-S4 (n = 2,273).**

Top K with fixed-order backfill (baseline trial time 468749 ms)

| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 2244 of 2273 (98.7 %) | 29 | 25 % |
| `exp_sum` | 5 | 2258 of 2273 (99.3 %) | 15 | 35 % |
| `frac` | 3 | 2249 of 2273 (98.9 %) | 24 | 25 % |
| `frac` | 5 | 2260 of 2273 (99.4 %) | 13 | 35 % |
| `hard` | 3 | 2241 of 2273 (98.6 %) | 32 | 25 % |
| `hard` | 5 | 2258 of 2273 (99.3 %) | 15 | 35 % |

**Synthetic S1P (n = 680).**

Top K with fixed-order backfill (baseline trial time 103508 ms)

| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 679 of 680 (99.9 %) | 1 | 29 % |
| `exp_sum` | 5 | 680 of 680 (100.0 %) | 0 | 39 % |
| `frac` | 3 | 680 of 680 (100.0 %) | 0 | 28 % |
| `frac` | 5 | 680 of 680 (100.0 %) | 0 | 38 % |
| `hard` | 3 | 679 of 680 (99.9 %) | 1 | 30 % |
| `hard` | 5 | 680 of 680 (100.0 %) | 0 | 39 % |

On the real recordings the design loses no success, at 23-24 % of baseline trial time for K = 3. On synthetic S1-S4 it loses 24-32 of 2,273 successes at K = 3 (14-17 distinct texts, because neighbouring candidates decode the same message), all of them true messages from the synthetic template. Only the 40-window off-air gate corpus can show whether a real delivered decode would be lost. That decision went to follow-up **PAN-653** ("The timing search should try its best-scoring positions first and still deliver the same decodes, so failed searches cost less").

### (b) A rejection threshold

A threshold on a scale-free score rejects positions instead of ranking them. In-sample, `frac` at its minimum winning score skips 85-90 % of valid trials. Thresholds do not transfer between corpora. The table and the counts in this subsection come from the research's runs, on the research's own synthetic cohort (2,231 winners; its set definitions predate this note's S1-S4, which pool to 2,273):

| Threshold learned on | Applied to | Trials skipped | Winners lost |
|---|---|---|---|
| synthetic, production (`frac` min winner 0.190) | fixtures, production | 82.1 % | 0 of 46 |
| synthetic, recorded (`frac` min winner 0.109) | fixtures, recorded | 11.9 % | 0 of 102 |
| fixtures (`frac` min winner 0.210) | synthetic, recorded | 94.3 % | 67 (3.0 %) |
| fixtures (`frac` min winner 0.210) | synthetic, production | 92.1 % | 59 (2.0 %) |
| leave one recording out, fixtures recorded (`frac`) | the held-out recording | 85.3 % | 3 of 102 |
| leave one recording out, fixtures recorded (`exp_db`) | the held-out recording | 90.2 % | 3 of 102 |

The synthetic minimum of 0.109 is a false decode, not a weak signal: of the research cohort's 2,231 winners, 5 have text outside the synthetic message template, and they are the five lowest `frac` winners; the lowest true winner is 0.179. A screen that removes them removes decodes the baseline delivers, which the gate counts as lost. A screen that keeps them cannot skip much. This lead gets no ticket, because its thresholds do not transfer; PAN-653's design does not need one.

## Where the time goes

Per-trial, probe-timed: extraction 26.5-27.0 %, LLR 0.9-1.0 %, BP with OSD 72.0-72.6 % of trial time in this run's datasets (means about 152, 5 and 400 µs per trial on the fixtures). The sweep stage is 72 % (station window) to 82 % (recorded window) of native wall time at one worker; that share comes from the research's clean baseline counters, not from the probe. The screen's own cost is estimated at 27 % of one trial's extraction, not built. With it, a failed sweep of 21 valid positions would drop from about 11.7 ms to about 2.5 ms at K = 3, but no such screen is reachable under this ticket's bar.

## Not run here

- **The 40-window off-air gate corpus.** Not in this container (`/Volumes/data/pancetta-corpus` does not exist). To run Scenario 1 on it: apply Appendix A on the machine that holds the corpus, build the collector as in `## Method`, then run

  ```bash
  PAN587_PROBE=/tmp/pan587.jsonl ./target/release/examples/opt_profile \
    --corpus <40-window dir> --mode native --budgets unlimited --window recorded --threads 1 --json run.json
  ```

  Either run one window per process and rank with Appendix B's `--halve`, or drop the first window's warm-up lines (the collector decodes the first window once, untimed, before the measured run; `sweeps_started` in `run.json` gives the expected line count of the rest). Then run Appendix B, and check neutrality with `python3 scripts/opt_gate.py compare` between a clean run and the probe run.
- **The Raspberry Pi 5**, whose counters the ticket cites.
- **The hard-200 scorecard.**
- **The 250 ms and 1000 ms gate runs.** With no sweep change they have nothing to compare.
- **FT4.** The ticket's comment of 2026-12-23T17:14:31Z ("Gap-fill, 2026-12-23: what could and could not be measured for FT4") records: "Not measured: where the winning position ranks in the sweep order on FT4." The FT4 corpus is at `/Volumes/data/pancetta-corpus/ft4`. An FT4 score needs its own scoring over four 4-symbol Costas arrays (`pancetta-ft8/src/protocol.rs:140-155`), and the FT4 budget check on this sweep went to PAN-591, which has merged. The FT4 lead is carried into PAN-653's technical notes.

Why the verdict would not move on the missing corpus: the gap is about 35 points on every dataset, with a tight 95 % lower bound on the synthetic sets (56.3-62.0 % against a 99 % bar); the cause is structural (the winner is the early edge of a block of about 5 decoding positions, which is not what a quality score predicts); and the fixed sweep order alone is already at 54-62 %. For the bar to pass, a cheap score would have to predict "the earliest decoding position in sweep order", which depends on where the decoding region's edge falls, not on signal quality.

## Appendix A: the probe (local-only, never committed as code)

The probe is scratch instrumentation under the existing local-only `decode-counters` feature. Revert it (`git apply -R`) before building anything that ships. It ships only inside this note so the 40-window corpus can be measured without the thoughts repository.

<!-- pan587-appendix-a:begin -->
```diff
diff --git a/pancetta-ft8/src/decoder.rs b/pancetta-ft8/src/decoder.rs
index bd0395b..507e4d0 100644
--- a/pancetta-ft8/src/decoder.rs
+++ b/pancetta-ft8/src/decoder.rs
@@ -50,6 +50,8 @@ use crate::parallel::BudgetTracker;
 
 mod sweep_tones;
 use sweep_tones::{SweepScratch, SweepSlot};
+#[cfg(feature = "decode-counters")]
+mod probe587;
 
 // ============================================================================
 // Constants
@@ -11998,6 +12000,13 @@ fn par_decode_candidate_part(
     let freq_offsets: [f64; 3] = [0.0, -0.5, 0.5];
     let sub_bin_offset = candidate.freq_sub as f64 * (tone_spacing / FREQ_OSR as f64);
 
+    #[cfg(feature = "decode-counters")]
+    let probe_on = probe587::enabled() && ctx.protocol_params.protocol == crate::Protocol::Ft8;
+    #[cfg(feature = "decode-counters")]
+    let mut probe_recs: Vec<probe587::TrialRec> = vec![probe587::TrialRec::default(); 21];
+    #[cfg(feature = "decode-counters")]
+    let mut probe_first: Option<DecodedMessage> = None;
+
     for (_dt_index, &dt) in time_deltas.iter().enumerate() {
         let time_offset = coarse_offset + dt;
         if time_offset < 0 {
@@ -12064,6 +12073,8 @@ fn par_decode_candidate_part(
             // other trial reads the kernel-table tone bank, which computes
             // only the bins read here and shares the -0.5 trial's extra
             // bin row with the +0.5 trial at the same offset.
+            #[cfg(feature = "decode-counters")]
+            let probe_t0 = Instant::now();
             let legacy_mags;
             let tone_magnitudes: &[[f64; NUM_TONES]] = match tracker_opt.as_mut() {
                 Some(tracker) => match par_extract_symbols_complex(
@@ -12095,6 +12106,16 @@ fn par_decode_candidate_part(
                 },
             };
 
+            #[cfg(feature = "decode-counters")]
+            let probe_idx = _dt_index * 3 + df_index;
+            #[cfg(feature = "decode-counters")]
+            if probe_on {
+                probe_recs[probe_idx].valid = true;
+                probe_recs[probe_idx].t_ext_us = probe_t0.elapsed().as_micros() as u64;
+                probe_recs[probe_idx].scores = probe587::score_all(tone_magnitudes);
+            }
+            #[cfg(feature = "decode-counters")]
+            let probe_t1 = Instant::now();
             // hb-253 (Batch 99): fine-FFT path stores linear tone
             // magnitudes; Bessel squares them into powers. DualMax is
             // byte-identical to the historical extraction.
@@ -12127,10 +12148,26 @@ fn par_decode_candidate_part(
             );
             normalize_llrs(&mut llrs, ctx.llr_target_variance);
 
+            #[cfg(feature = "decode-counters")]
+            let probe_t2 = Instant::now();
+            #[cfg(feature = "decode-counters")]
+            if probe_on {
+                probe_recs[probe_idx].t_llr_us = probe_t1.elapsed().as_micros() as u64;
+            }
             let corrected_bits = match ldpc.decode_soft(&llrs) {
                 Ok(bits) => bits,
-                Err(_) => continue,
+                Err(_) => {
+                    #[cfg(feature = "decode-counters")]
+                    if probe_on {
+                        probe_recs[probe_idx].t_bp_us = probe_t2.elapsed().as_micros() as u64;
+                    }
+                    continue;
+                }
             };
+            #[cfg(feature = "decode-counters")]
+            if probe_on {
+                probe_recs[probe_idx].t_bp_us = probe_t2.elapsed().as_micros() as u64;
+            }
 
             if !par_verify_crc(&corrected_bits) {
                 continue;
@@ -12203,11 +12240,41 @@ fn par_decode_candidate_part(
             // trial ordinal of this success, for the local opt_profile
             // collector. Behaviour-neutral in default builds.
             #[cfg(feature = "decode-counters")]
+            if probe_on {
+                probe_recs[probe_idx].dec = Some((
+                    decoded_message.text.clone(),
+                    decoded_message.frequency_offset,
+                    decoded_message.time_offset,
+                    decoded_message.snr_db,
+                ));
+                if probe_first.is_none() {
+                    crate::decode_counters::record_sweep_success(_dt_index, df_index, trials_attempted);
+                    probe_first = Some(decoded_message);
+                }
+                continue;
+            }
+            #[cfg(feature = "decode-counters")]
             crate::decode_counters::record_sweep_success(_dt_index, df_index, trials_attempted);
             return Some(decoded_message);
         }
     }
 
+    #[cfg(feature = "decode-counters")]
+    if probe_on {
+        probe587::emit(
+            candidate.sync_score,
+            candidate.freq_bin,
+            candidate.freq_sub,
+            candidate.time_step,
+            coarse_offset,
+            &probe_recs,
+        );
+        if let Some(stats) = ctx.fft_fallback_stats {
+            stats.record_sweep_elapsed(sweep_started);
+        }
+        return probe_first;
+    }
+
     // PAN-313: grid exhausted without a decode — the admitted sweep's
     // elapsed time still counts.
     if let Some(stats) = ctx.fft_fallback_stats {
diff --git a/pancetta-ft8/src/decoder/probe587.rs b/pancetta-ft8/src/decoder/probe587.rs
new file mode 100644
index 0000000..b4cf267
--- /dev/null
+++ b/pancetta-ft8/src/decoder/probe587.rs
@@ -0,0 +1,178 @@
+//! PAN-587 scratch probe (never committed): ranks the 21 fallback-sweep
+//! positions under several cheap pre-BP scores and records which positions
+//! decode. Inert unless `PAN587_PROBE=<path>` is set.
+
+use crate::NUM_TONES;
+use std::io::Write;
+use std::sync::{Mutex, OnceLock};
+
+pub(super) const NS: usize = 7;
+pub(super) const SCORE_NAMES: [&str; NS] = [
+    "exp_sum",   // sum of linear mag at the expected Costas tone (21 symbols, 1 bin each)
+    "frac",      // expected-tone mag / all-tone mag over the 21 Costas symbols
+    "sync_db",   // production-like dB-difference Costas score (freq + time neighbours)
+    "pow_frac",  // expected-tone power / all-tone power over the 21 Costas symbols
+    "hard",      // Costas symbols whose expected tone is the argmax (+ frac tie-break)
+    "all79_log", // mean over all 79 symbols of ln(max / mean(others))  (not cheap: ceiling)
+    "exp_db",    // mean over the 21 symbols of dB(expected) - dB(mean of the 7 others)
+];
+
+static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
+
+fn file() -> &'static Option<Mutex<std::fs::File>> {
+    FILE.get_or_init(|| {
+        std::env::var("PAN587_PROBE").ok().map(|p| {
+            Mutex::new(
+                std::fs::OpenOptions::new()
+                    .create(true)
+                    .append(true)
+                    .open(p)
+                    .expect("open PAN587_PROBE"),
+            )
+        })
+    })
+}
+
+pub(super) fn enabled() -> bool {
+    file().is_some()
+}
+
+#[derive(Clone, Default)]
+pub(super) struct TrialRec {
+    pub valid: bool,
+    pub scores: [f64; NS],
+    /// (text, freq_hz, dt_s, snr_db)
+    pub dec: Option<(String, f64, f64, f32)>,
+    pub t_ext_us: u64,
+    pub t_llr_us: u64,
+    pub t_bp_us: u64,
+}
+
+fn db(m: f64) -> f64 {
+    20.0 * (m + 1e-12).log10()
+}
+
+pub(super) fn score_all(mags: &[[f64; NUM_TONES]]) -> [f64; NS] {
+    let costas = crate::protocol::FT8_COSTAS;
+    let starts = [0usize, 36, 72];
+    let mut exp_sum = 0.0;
+    let mut all_sum = 0.0;
+    let mut exp_pow = 0.0;
+    let mut all_pow = 0.0;
+    let mut hard = 0usize;
+    let mut sync_db_acc = 0.0;
+    let mut sync_db_n = 0usize;
+    let mut exp_db_acc = 0.0;
+    let mut exp_db_n = 0usize;
+    for &g in &starts {
+        for k in 0..7 {
+            let sym = g + k;
+            if sym >= mags.len() {
+                continue;
+            }
+            let row = &mags[sym];
+            let sm = costas[k] as usize;
+            let e = row[sm];
+            let tot: f64 = row.iter().sum();
+            exp_sum += e;
+            all_sum += tot;
+            exp_pow += e * e;
+            all_pow += row.iter().map(|x| x * x).sum::<f64>();
+            let argmax = row
+                .iter()
+                .enumerate()
+                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
+                .map(|(i, _)| i)
+                .unwrap();
+            if argmax == sm {
+                hard += 1;
+            }
+            let others = (tot - e) / 7.0;
+            exp_db_acc += db(e) - db(others);
+            exp_db_n += 1;
+            // production-like sync_db
+            let s = db(e);
+            if sm > 0 {
+                sync_db_acc += s - db(row[sm - 1]);
+                sync_db_n += 1;
+            }
+            if sm + 1 < NUM_TONES {
+                sync_db_acc += s - db(row[sm + 1]);
+                sync_db_n += 1;
+            }
+            if k > 0 {
+                sync_db_acc += s - db(mags[sym - 1][sm]);
+                sync_db_n += 1;
+            }
+            if k + 1 < 7 && sym + 1 < mags.len() {
+                sync_db_acc += s - db(mags[sym + 1][sm]);
+                sync_db_n += 1;
+            }
+        }
+    }
+    let frac = if all_sum > 0.0 { exp_sum / all_sum } else { 0.0 };
+    let mut all79 = 0.0;
+    for row in mags {
+        let mx = row.iter().cloned().fold(f64::MIN, f64::max);
+        let tot: f64 = row.iter().sum();
+        let others = ((tot - mx) / 7.0).max(1e-12);
+        all79 += (mx.max(1e-12) / others).ln();
+    }
+    [
+        exp_sum,
+        frac,
+        if sync_db_n > 0 { sync_db_acc / sync_db_n as f64 } else { 0.0 },
+        if all_pow > 0.0 { exp_pow / all_pow } else { 0.0 },
+        hard as f64 + frac * 1e-3,
+        all79 / mags.len().max(1) as f64,
+        if exp_db_n > 0 { exp_db_acc / exp_db_n as f64 } else { 0.0 },
+    ]
+}
+
+pub(super) fn emit(
+    sync_score: f64,
+    freq_bin: usize,
+    freq_sub: usize,
+    time_step: usize,
+    coarse_offset: isize,
+    recs: &[TrialRec],
+) {
+    let Some(f) = file() else { return };
+    let mut s = String::new();
+    s.push_str(&format!(
+        "{{\"sync\":{sync_score:.3},\"fbin\":{freq_bin},\"fsub\":{freq_sub},\"tstep\":{time_step},\"coff\":{coarse_offset},\"trials\":["
+    ));
+    for (i, r) in recs.iter().enumerate() {
+        if i > 0 {
+            s.push(',');
+        }
+        s.push_str(&format!("{{\"v\":{},\"sc\":[", r.valid as u8));
+        for (j, x) in r.scores.iter().enumerate() {
+            if j > 0 {
+                s.push(',');
+            }
+            s.push_str(&format!("{x:.6e}"));
+        }
+        s.push_str(&format!(
+            "],\"te\":{},\"tl\":{},\"tb\":{},\"d\":",
+            r.t_ext_us, r.t_llr_us, r.t_bp_us
+        ));
+        match &r.dec {
+            None => s.push_str("null"),
+            Some((t, fr, dt, snr)) => s.push_str(&format!(
+                "[\"{}\",{fr:.4},{dt:.5},{snr:.2}]",
+                t.replace('"', "'")
+            )),
+        }
+        s.push('}');
+    }
+    s.push_str("]}\n");
+    let mut g = f.lock().unwrap();
+    let _ = g.write_all(s.as_bytes());
+}
+
+pub(super) fn marker(label: &str) {
+    let Some(f) = file() else { return };
+    let mut g = f.lock().unwrap();
+    let _ = writeln!(g, "{{\"marker\":\"{}\"}}", label.replace('"', "'"));
+}
```
<!-- pan587-appendix-a:end -->

## Appendix B: the ranking script

Run with `python3 -I rank587.py [--halve] FILE...`. It prints the winner shape, the winner-rank tables (all 21 positions, and with the centre time offset skipped), the replay of the ticket's pass design, and the top-K backfill model.

<!-- pan587-appendix-b:begin -->
```python
"""PAN-587 ranking report. Reads the scratch probe's JSON lines (one per sweep).

Usage: python3 -I rank587.py [--halve] FILE...
  --halve  keep only the second half of each file (opt_profile decodes the
           first window once, untimed, before the measured run; with one WAV
           per run that warm-up writes exactly the first half of the lines).
"""
import json
import math
import sys

SC = ["exp_sum", "frac", "sync_db", "pow_frac", "hard", "all79_log", "exp_db"]
CENTRE_ROW = {9, 10, 11}  # dt index 3 (offset 0) x df 0, -0.5, +0.5


def load(paths, halve):
    rows = []
    for p in paths:
        r = [json.loads(line) for line in open(p) if line.startswith('{"sync"')]
        rows += r[len(r) // 2:] if halve else r
    return rows


def wilson_lo(k, n, z=1.96):
    if n == 0:
        return 0.0
    p = k / n
    den = 1 + z * z / n
    c = p + z * z / (2 * n)
    m = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return (c - m) / den


def rank(vals, valid, i, ex):
    if not valid[i] or i in ex:
        return None
    return 1 + sum(1 for j in range(21) if j != i and valid[j] and j not in ex and vals[j] > vals[i])


def full_cost(t):
    return t["te"] + t["tl"] + t["tb"]


def main():
    args = sys.argv[1:]
    halve = "--halve" in args
    paths = [a for a in args if a != "--halve"]
    rows = load(paths, halve)
    succ = [d for d in rows if any(t["d"] for t in d["trials"])]
    n = len(succ)
    pct = lambda k: f"{100 * k / n:.1f} %" if n else "n/a"
    print(f"sweeps {len(rows)}, sweeps with a valid position "
          f"{sum(1 for d in rows if any(t['v'] == 1 for t in d['trials']))}, successes {n}, "
          f"distinct winning texts {len({next(t['d'][0] for t in d['trials'] if t['d']) for d in succ})}")

    # Where the baseline winner (first decoding position in sweep order) lies.
    w = [next(i for i, t in enumerate(d["trials"]) if t["d"]) for d in succ]
    first_valid = [min(j for j, t in enumerate(d["trials"]) if t["v"] == 1) for d in succ]
    ndec = sorted(sum(1 for t in d["trials"] if t["d"]) for d in succ)
    print(f"winner on first valid trial {pct(sum(a == b for a, b in zip(w, first_valid)))}, "
          f"earliest time offset {pct(sum(x // 3 == 0 for x in w))}, latest {pct(sum(x // 3 == 6 for x in w))}, "
          f"centre row {pct(sum(x in CENTRE_ROW for x in w))}, centre position {pct(sum(x == 9 for x in w))}; "
          f"decoding positions per success mean {sum(ndec) / max(n, 1):.2f}, median {ndec[n // 2] if n else 'n/a'}, "
          f"exactly one {pct(sum(x == 1 for x in ndec))}")

    for ex, label in [(set(), "all 21 positions"), (CENTRE_ROW, "centre time offset skipped (18 positions)")]:
        print(f"\n{label}: winner = first decoding position in sweep order (the ticket's measure); "
              f"any = best-ranked decoding position")
        print("| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |")
        print("|---|---|---|---|---|---|---|---|")
        fixed = {1: 0, 3: 0, 5: 0}
        for d in succ:
            order = [j for j in range(21) if d["trials"][j]["v"] == 1 and j not in ex]
            fw = next(i for i, t in enumerate(d["trials"]) if t["d"])
            for k in fixed:
                fixed[k] += fw in order[:k]
        print(f"| fixed sweep order | {pct(fixed[1])} | {pct(fixed[3])} | {pct(fixed[5])} | "
              f"{100 * wilson_lo(fixed[3], n):.1f} % | n/a | n/a | n/a |")
        for si, s in enumerate(SC):
            if s == "all79_log" and ex:
                continue
            lit = {1: 0, 3: 0, 5: 0}
            an = {1: 0, 3: 0, 5: 0}
            for d in succ:
                tr = d["trials"]
                v = [t["v"] == 1 for t in tr]
                vals = [t["sc"][si] for t in tr]
                r = rank(vals, v, next(i for i, t in enumerate(tr) if t["d"]), ex)
                b = min((x for x in (rank(vals, v, j, ex) for j, t in enumerate(tr) if t["d"]) if x is not None),
                        default=None)
                for k in lit:
                    lit[k] += r is not None and r <= k
                    an[k] += b is not None and b <= k
            print(f"| `{s}` | {pct(lit[1])} | {pct(lit[3])} | {pct(lit[5])} | {100 * wilson_lo(lit[3], n):.1f} % | "
                  f"{pct(an[1])} | {pct(an[3])} | {pct(an[5])} |")

    # The ticket's pass design: run only the top 3 by score, in score order, and deliver the
    # first that decodes. Compared with the baseline winner under the cost gate's tolerances
    # (scripts/opt_gate.py: 0.1 dB SNR, 0.1 Hz frequency).
    print("\nTicket's pass design replayed: top 3 only, first decode in score order")
    print("| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |")
    print("|---|---|---|---|")
    for s in ("exp_sum", "frac", "hard"):
        si = SC.index(s)
        kept = same = within = 0
        for d in succ:
            tr = d["trials"]
            valid = [j for j in range(21) if tr[j]["v"] == 1]
            top = sorted(valid, key=lambda j: -tr[j]["sc"][si])[:3]
            got = next((j for j in top if tr[j]["d"]), None)
            if got is None:
                continue
            kept += 1
            base = next(i for i, t in enumerate(tr) if t["d"])
            same += got == base
            a, b = tr[base]["d"], tr[got]["d"]
            within += abs(a[3] - b[3]) <= 0.1 and abs(a[1] - b[1]) <= 0.1
        print(f"| `{s}` | {pct(kept)} | {pct(same)} | {pct(within)} |")

    # Identity-preserving top-K with fixed-order backfill (a design outside the ticket's bar).
    # Screen every valid position (estimated at 27 % of its extraction time: 21 of 79 symbols),
    # run the top K in full; if one decodes at position p, run the positions before p in
    # sweep order until one decodes. Output equals the baseline whenever any decoding position
    # is in the top K, because trial outcomes do not depend on order.
    base_t = 0.0
    for d in rows:
        for t in d["trials"]:
            if t["v"] != 1:
                continue
            base_t += full_cost(t)
            if t["d"]:
                break
    print(f"\nTop K with fixed-order backfill (baseline trial time {base_t / 1e3:.0f} ms)")
    print("| Score | K | Successes delivered identically | Lost | Trial time vs baseline |")
    print("|---|---|---|---|---|")
    for s in ("exp_sum", "frac", "hard"):
        si = SC.index(s)
        for K in (3, 5):
            kept = lost = 0
            t_new = 0.0
            for d in rows:
                tr = d["trials"]
                valid = [j for j in range(21) if tr[j]["v"] == 1]
                if not valid:
                    continue
                t_new += sum(0.27 * tr[j]["te"] for j in valid)
                top = sorted(valid, key=lambda j: -tr[j]["sc"][si])[:K]
                t_new += sum(full_cost(tr[j]) for j in top)
                dec_top = sorted(j for j in top if tr[j]["d"])
                if dec_top:
                    for j in valid:
                        if j >= dec_top[0]:
                            break
                        if j in top:
                            continue
                        t_new += full_cost(tr[j])
                        if tr[j]["d"]:
                            break
                    kept += 1
                elif any(tr[j]["d"] for j in valid):
                    lost += 1
            print(f"| `{s}` | {K} | {kept} of {n} ({pct(kept)}) | {lost} | {100 * t_new / max(base_t, 1):.0f} % |")


main()
```
<!-- pan587-appendix-b:end -->

## Appendix C: raw ranking output

The four ranking outputs from the runs in `## Method`, verbatim. Rank, share and count values are deterministic at an unlimited budget; the baseline trial time and the `Trial time vs baseline` column come from wall-clock timings and vary by a few points between runs.

Fixtures, 13 in-repo recordings, `--window recorded` (180,000 samples, the gate default), `--halve`:

```text
sweeps 1985, sweeps with a valid position 1770, successes 102, distinct winning texts 40
winner on first valid trial 43.1 %, earliest time offset 56.9 %, latest 14.7 %, centre row 3.9 %, centre position 0.0 %; decoding positions per success mean 5.36, median 5, exactly one 13.7 %

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 43.1 % | 56.9 % | 60.8 % | 47.2 % | n/a | n/a | n/a |
| `exp_sum` | 30.4 % | 59.8 % | 74.5 % | 50.1 % | 94.1 % | 100.0 % | 100.0 % |
| `frac` | 21.6 % | 52.0 % | 70.6 % | 42.4 % | 96.1 % | 100.0 % | 100.0 % |
| `sync_db` | 15.7 % | 46.1 % | 62.7 % | 36.7 % | 72.5 % | 98.0 % | 100.0 % |
| `pow_frac` | 21.6 % | 52.9 % | 74.5 % | 43.3 % | 94.1 % | 100.0 % | 100.0 % |
| `hard` | 19.6 % | 56.9 % | 77.5 % | 47.2 % | 92.2 % | 100.0 % | 100.0 % |
| `all79_log` | 7.8 % | 20.6 % | 31.4 % | 13.9 % | 36.3 % | 54.9 % | 73.5 % |
| `exp_db` | 21.6 % | 50.0 % | 67.6 % | 40.5 % | 96.1 % | 100.0 % | 100.0 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 43.1 % | 56.9 % | 60.8 % | 47.2 % | n/a | n/a | n/a |
| `exp_sum` | 30.4 % | 59.8 % | 74.5 % | 50.1 % | 94.1 % | 100.0 % | 100.0 % |
| `frac` | 21.6 % | 52.0 % | 71.6 % | 42.4 % | 96.1 % | 100.0 % | 100.0 % |
| `sync_db` | 15.7 % | 46.1 % | 64.7 % | 36.7 % | 72.5 % | 99.0 % | 100.0 % |
| `pow_frac` | 21.6 % | 54.9 % | 78.4 % | 45.2 % | 94.1 % | 100.0 % | 100.0 % |
| `hard` | 21.6 % | 56.9 % | 78.4 % | 47.2 % | 94.1 % | 100.0 % | 100.0 % |
| `exp_db` | 21.6 % | 52.9 % | 69.6 % | 43.3 % | 96.1 % | 100.0 % | 100.0 % |

Ticket's pass design replayed: top 3 only, first decode in score order
| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 100.0 % | 34.3 % | 34.3 % |
| `frac` | 100.0 % | 25.5 % | 27.5 % |
| `hard` | 100.0 % | 27.5 % | 29.4 % |

Top K with fixed-order backfill (baseline trial time 22449 ms)
| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 102 of 102 (100.0 %) | 0 | 24 % |
| `exp_sum` | 5 | 102 of 102 (100.0 %) | 0 | 33 % |
| `frac` | 3 | 102 of 102 (100.0 %) | 0 | 24 % |
| `frac` | 5 | 102 of 102 (100.0 %) | 0 | 33 % |
| `hard` | 3 | 102 of 102 (100.0 %) | 0 | 23 % |
| `hard` | 5 | 102 of 102 (100.0 %) | 0 | 33 % |
```

Fixtures, 13 in-repo recordings, `--window production` (162,000 samples, the station window), `--halve`:

```text
sweeps 1936, sweeps with a valid position 1026, successes 46, distinct winning texts 14
winner on first valid trial 41.3 %, earliest time offset 54.3 %, latest 15.2 %, centre row 4.3 %, centre position 0.0 %; decoding positions per success mean 5.00, median 4, exactly one 15.2 %

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 41.3 % | 54.3 % | 58.7 % | 40.2 % | n/a | n/a | n/a |
| `exp_sum` | 34.8 % | 65.2 % | 82.6 % | 50.8 % | 93.5 % | 100.0 % | 100.0 % |
| `frac` | 21.7 % | 52.2 % | 78.3 % | 38.1 % | 93.5 % | 100.0 % | 100.0 % |
| `sync_db` | 19.6 % | 52.2 % | 69.6 % | 38.1 % | 67.4 % | 95.7 % | 100.0 % |
| `pow_frac` | 26.1 % | 54.3 % | 82.6 % | 40.2 % | 93.5 % | 100.0 % | 100.0 % |
| `hard` | 28.3 % | 60.9 % | 87.0 % | 46.5 % | 91.3 % | 100.0 % | 100.0 % |
| `all79_log` | 13.0 % | 30.4 % | 52.2 % | 19.1 % | 47.8 % | 65.2 % | 80.4 % |
| `exp_db` | 26.1 % | 47.8 % | 78.3 % | 34.1 % | 97.8 % | 100.0 % | 100.0 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 41.3 % | 54.3 % | 58.7 % | 40.2 % | n/a | n/a | n/a |
| `exp_sum` | 34.8 % | 65.2 % | 80.4 % | 50.8 % | 93.5 % | 100.0 % | 100.0 % |
| `frac` | 21.7 % | 52.2 % | 80.4 % | 38.1 % | 93.5 % | 100.0 % | 100.0 % |
| `sync_db` | 19.6 % | 52.2 % | 71.7 % | 38.1 % | 67.4 % | 97.8 % | 100.0 % |
| `pow_frac` | 26.1 % | 58.7 % | 82.6 % | 44.3 % | 93.5 % | 100.0 % | 100.0 % |
| `hard` | 32.6 % | 60.9 % | 87.0 % | 46.5 % | 95.7 % | 100.0 % | 100.0 % |
| `exp_db` | 26.1 % | 54.3 % | 80.4 % | 40.2 % | 97.8 % | 100.0 % | 100.0 % |

Ticket's pass design replayed: top 3 only, first decode in score order
| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 100.0 % | 37.0 % | 37.0 % |
| `frac` | 100.0 % | 28.3 % | 28.3 % |
| `hard` | 100.0 % | 37.0 % | 37.0 % |

Top K with fixed-order backfill (baseline trial time 12486 ms)
| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 46 of 46 (100.0 %) | 0 | 24 % |
| `exp_sum` | 5 | 46 of 46 (100.0 %) | 0 | 34 % |
| `frac` | 3 | 46 of 46 (100.0 %) | 0 | 24 % |
| `frac` | 5 | 46 of 46 (100.0 %) | 0 | 34 % |
| `hard` | 3 | 46 of 46 (100.0 %) | 0 | 24 % |
| `hard` | 5 | 46 of 46 (100.0 %) | 0 | 34 % |
```

Synthetic S1, S2, S3 and S4 pooled, 180,000 samples:

```text
sweeps 27889, sweeps with a valid position 24443, successes 2273, distinct winning texts 922
winner on first valid trial 48.3 %, earliest time offset 60.0 %, latest 14.9 %, centre row 4.0 %, centre position 0.6 %; decoding positions per success mean 5.26, median 5, exactly one 12.9 %

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 48.3 % | 60.0 % | 64.0 % | 58.0 % | n/a | n/a | n/a |
| `exp_sum` | 31.3 % | 60.8 % | 80.0 % | 58.8 % | 94.0 % | 98.7 % | 99.3 % |
| `frac` | 30.9 % | 61.4 % | 80.4 % | 59.4 % | 94.3 % | 98.9 % | 99.4 % |
| `sync_db` | 24.4 % | 58.5 % | 77.5 % | 56.4 % | 89.9 % | 98.4 % | 99.4 % |
| `pow_frac` | 31.3 % | 61.4 % | 81.5 % | 59.4 % | 94.5 % | 99.2 % | 99.5 % |
| `hard` | 33.7 % | 62.3 % | 82.1 % | 60.2 % | 94.1 % | 98.7 % | 99.3 % |
| `all79_log` | 19.3 % | 38.5 % | 48.8 % | 36.6 % | 73.8 % | 84.2 % | 86.0 % |
| `exp_db` | 31.0 % | 60.9 % | 80.0 % | 58.9 % | 93.8 % | 98.6 % | 99.4 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 48.3 % | 60.0 % | 64.0 % | 58.0 % | n/a | n/a | n/a |
| `exp_sum` | 31.2 % | 64.0 % | 81.3 % | 62.0 % | 93.9 % | 98.5 % | 99.3 % |
| `frac` | 31.1 % | 64.1 % | 81.6 % | 62.1 % | 94.1 % | 98.9 % | 99.3 % |
| `sync_db` | 24.3 % | 60.9 % | 79.8 % | 58.9 % | 89.8 % | 98.3 % | 99.3 % |
| `pow_frac` | 31.4 % | 64.3 % | 83.1 % | 62.3 % | 94.2 % | 98.9 % | 99.4 % |
| `hard` | 33.8 % | 64.8 % | 85.4 % | 62.8 % | 93.8 % | 98.5 % | 99.2 % |
| `exp_db` | 31.3 % | 64.0 % | 81.4 % | 62.0 % | 93.8 % | 98.6 % | 99.3 % |

Ticket's pass design replayed: top 3 only, first decode in score order
| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 98.7 % | 34.2 % | 37.7 % |
| `frac` | 98.9 % | 34.1 % | 37.7 % |
| `hard` | 98.6 % | 37.0 % | 39.9 % |

Top K with fixed-order backfill (baseline trial time 468749 ms)
| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 2244 of 2273 (98.7 %) | 29 | 25 % |
| `exp_sum` | 5 | 2258 of 2273 (99.3 %) | 15 | 35 % |
| `frac` | 3 | 2249 of 2273 (98.9 %) | 24 | 25 % |
| `frac` | 5 | 2260 of 2273 (99.4 %) | 13 | 35 % |
| `hard` | 3 | 2241 of 2273 (98.6 %) | 32 | 25 % |
| `hard` | 5 | 2258 of 2273 (99.3 %) | 15 | 35 % |
```

Synthetic S1P, 162,000 samples:

```text
sweeps 6706, sweeps with a valid position 4770, successes 680, distinct winning texts 265
winner on first valid trial 49.3 %, earliest time offset 62.1 %, latest 17.4 %, centre row 3.5 %, centre position 0.4 %; decoding positions per success mean 5.47, median 6, exactly one 13.7 %

all 21 positions: winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 49.3 % | 62.1 % | 65.0 % | 58.4 % | n/a | n/a | n/a |
| `exp_sum` | 32.2 % | 60.0 % | 81.0 % | 56.3 % | 96.5 % | 99.9 % | 100.0 % |
| `frac` | 31.0 % | 61.0 % | 80.1 % | 57.3 % | 96.8 % | 100.0 % | 100.0 % |
| `sync_db` | 27.9 % | 59.4 % | 78.1 % | 55.7 % | 92.8 % | 99.4 % | 100.0 % |
| `pow_frac` | 30.7 % | 61.0 % | 81.0 % | 57.3 % | 96.9 % | 100.0 % | 100.0 % |
| `hard` | 36.0 % | 61.9 % | 81.8 % | 58.2 % | 96.8 % | 99.9 % | 100.0 % |
| `all79_log` | 17.1 % | 34.0 % | 44.7 % | 30.5 % | 74.1 % | 80.7 % | 82.8 % |
| `exp_db` | 31.0 % | 61.6 % | 79.9 % | 57.9 % | 96.8 % | 99.9 % | 100.0 % |

centre time offset skipped (18 positions): winner = first decoding position in sweep order (the ticket's measure); any = best-ranked decoding position
| Score | Winner top 1 | Top 3 | Top 5 | Top 3, 95 % lower bound | Any top 1 | Any top 3 | Any top 5 |
|---|---|---|---|---|---|---|---|
| fixed sweep order | 49.3 % | 62.1 % | 65.0 % | 58.4 % | n/a | n/a | n/a |
| `exp_sum` | 31.8 % | 64.4 % | 83.2 % | 60.7 % | 96.8 % | 99.7 % | 99.7 % |
| `frac` | 30.6 % | 64.1 % | 81.6 % | 60.4 % | 96.3 % | 99.7 % | 99.7 % |
| `sync_db` | 27.9 % | 60.9 % | 78.7 % | 57.2 % | 92.9 % | 99.6 % | 99.7 % |
| `pow_frac` | 30.3 % | 64.9 % | 84.3 % | 61.2 % | 96.8 % | 99.7 % | 99.7 % |
| `hard` | 35.7 % | 65.0 % | 85.7 % | 61.3 % | 96.5 % | 99.6 % | 99.7 % |
| `exp_db` | 30.6 % | 64.1 % | 81.5 % | 60.4 % | 96.3 % | 99.7 % | 99.7 % |

Ticket's pass design replayed: top 3 only, first decode in score order
| Score | Successes kept | Same position as baseline | Within 0.1 dB and 0.1 Hz of baseline |
|---|---|---|---|
| `exp_sum` | 99.9 % | 34.3 % | 35.7 % |
| `frac` | 100.0 % | 33.7 % | 36.6 % |
| `hard` | 99.9 % | 38.4 % | 40.4 % |

Top K with fixed-order backfill (baseline trial time 103508 ms)
| Score | K | Successes delivered identically | Lost | Trial time vs baseline |
|---|---|---|---|---|
| `exp_sum` | 3 | 679 of 680 (99.9 %) | 1 | 29 % |
| `exp_sum` | 5 | 680 of 680 (100.0 %) | 0 | 39 % |
| `frac` | 3 | 680 of 680 (100.0 %) | 0 | 28 % |
| `frac` | 5 | 680 of 680 (100.0 %) | 0 | 38 % |
| `hard` | 3 | 679 of 680 (99.9 %) | 1 | 30 % |
| `hard` | 5 | 680 of 680 (100.0 %) | 0 | 39 % |
```
