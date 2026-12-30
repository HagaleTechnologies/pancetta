# Pancetta FT8 Decoder — Recall, Sensitivity & False-Positive Cost

How good is Pancetta's **native Rust decoder**, really? This note leads with the
most rigorous, most honest numbers we have: recall measured against **jt9**
(WSJT-X's own decoder — the closest thing to ground truth in this domain), a
properly WSJT-X-calibrated SNR-sensitivity curve, an explicit false-positive
cost measured on pure noise, and a verified/unverified split for decodes jt9
doesn't independently confirm. All of it comes from the
**decoder-tp-sensitivity** effort (spec:
[`docs/superpowers/specs/2026-07-06-decoder-tp-sensitivity-design.md`](superpowers/specs/2026-07-06-decoder-tp-sensitivity-design.md),
plan:
[`docs/superpowers/plans/2026-07-06-decoder-tp-sensitivity.md`](superpowers/plans/2026-07-06-decoder-tp-sensitivity.md)),
which was commissioned specifically because an earlier, more casual
ft8_lib-referenced comparison (below, now demoted to a historical/secondary
table) overstated how much it proved.

## TL;DR

- **What ships (ft8_lib + native decoder, merged, under the real per-window
  budget)**: on the synthetic FT8 corpus the shipped pipeline decodes
  **11/50** CQs at −20 dB and reaches 50% recall at **−19.5 dB**
  (−19.3 dB for the native decoder alone, same run), at
  `Deep` on an x86-64 container host; Raspberry Pi and MiniPC are unmeasured.
  FT4 reaches 50% at −14.8 dB. Apart from the next one, the bullets below
  describe the native decoder alone. See [Production pipeline (what ships)](#production-pipeline-what-ships).
- **Shipped pipeline on off-air audio**: 54-56% of jt9 at Deep on the
  in-repo off-air set; most misses are decode-stage. The shipped pipeline
  delivers **70/126** of `jt9 -8 -d 3`'s decodes (55.6%, equal to the
  unlimited ceiling; 68/126, 54.0%, under heavier host load) on five
  off-air recordings in a Linux container. Of the 56 misses, 45 had a
  candidate in the gate but did not decode, 11 had no candidate, 0 were
  the time budget and 0 the merge. The sophon 2026-12-05 set awaits its truth
  import. See [Shipped pipeline against jt9 on off-air audio](#shipped-pipeline-against-jt9-on-off-air-audio-pan-533).
- **Recall against jt9 on real off-air recordings (native decoder alone)**: Pancetta recovers **59.8%**
  of what `jt9 -d 3` decodes on the curated hard-200 corpus (5,437 of 9,094
  jt9 truth messages, production defaults, re-measured 2026-12-30). This note
  used to give 62.5% (1,251 of 2,001). That run had jt9 truth for only 45 of
  the 200 recordings. On those same 45, recall is now 62.7% (1,255 of 2,001),
  so 59.8% is a wider set of recordings, not a drop. It is also about level
  with the decoder before Task W1.4, the start of this effort: +7 truths on
  all 200, 95% CI [−3, +18]. The +56 this note used to credit to that task
  compared two settings of the corrected code, not old against new. jt9 recall
  — not "beats ft8_lib" — is the headline metric from here forward. See the
  [recall table](#recall-against-jt9--native-decoder-only-real-off-air-recordings-curated-hard-200).
- **False-positive cost is real and nonzero**: at current production defaults,
  Pancetta hallucinates **1 decode per 1,000 pure-noise recordings (0.1%)**
  — down from a 3/1000 baseline measured at the start of this effort (Task
  W0.1), improved by Task W1.4's whitening change. This number is
  reported explicitly alongside recall so a higher recall claim can never be
  read without its FP price.
- **Novel decodes are split, not lumped**: of the 789 decodes on hard-200
  that jt9's own truth set doesn't confirm, 714 (90.5%) pass an independent
  plausibility check and 75 (9.5%) don't (Task W0.3's report-only
  classification) — see [Methodology](#methodology) for exactly what
  "verified" means here (a proxy signal, not a correctness proof).
- **Calibrated SNR-sensitivity gap (native decoder alone)**: on a synthetic AWGN corpus using the
  exact WSJT-X 2500 Hz noise convention, Pancetta needs **~2.1 dB more SNR**
  than jt9 to reach 50% recall on FT8 (Task W0.2). FT4 is substantially worse
  — **~3.95 dB more**, and Pancetta never reaches 90% recall on FT4 at all,
  capping at 78% (Task W0.4) — a real, previously-unmeasured, mode-specific
  deficiency flagged for future work.
- The old **"+11.6% more decodes than ft8_lib"** headline is still true as far
  as it goes, but it's now a [secondary, historical comparison](#historical-comparison-vs-ft8_lib-native-decoder-only-no-ap-superseded-methodology)
  — see why it was demoted.

## Production pipeline (what ships)

Every other measurement in this note is Pancetta's **native decoder alone**.
The station delivers something else. For each window the coordinator runs
ft8_lib, then the native decoder under the per-window effort budget, then
merges the two sets: ft8_lib's decodes first, then each native decode whose
text ft8_lib did not produce, then unresolved-hash-twin dedup. PAN-110 moved
that merge into `pancetta_ft8::merge` and measured it with
`eval --budget-anchor receipt --merge-ft8lib`, which calls the same merge code
and charges the waterfall and ft8_lib time against one deadline anchored at
window receipt, as production does.

**Headline (FT8, `Deep`, which is what `Auto` resolves to on the measurement
host):** the shipped pipeline decoded **11/50** synthetic CQs at −20 dB
(22%), reaches 50% recall at **−19.46 dB** and 90% at
−18.20 dB. The native decoder alone, in the same run, reaches 50% at
−19.27 dB. The ">95% at −20 dB" figure earlier docs carried was never
measured and is not what ships.

### FT8 (`synth-clean`, 50 WAVs per SNR step, one CQ per WAV)

| SNR (dB) | merged, `Deep` | native alone, `Deep` | ft8_lib alone | merged, `Max` | native alone, `Max` | false decodes `Deep` / `Max` |
|---:|---:|---:|---:|---:|---:|---:|
| −24 | **0** | 0 | 0 | **0** | 0 | 0 / 0 |
| −23 | **0** | 0 | 0 | **0** | 0 | 1 / 1 |
| −22 | **0** | 0 | 0 | **0** | 0 | 1 / 1 |
| −21 | **1** | 1 | 0 | **1** | 1 | 0 / 0 |
| −20 | **11** | 6 | 7 | **11** | 6 | 1 / 1 |
| −19 | **37** | 32 | 30 | **37** | 32 | 0 / 0 |
| −18 | **47** | 46 | 46 | **47** | 46 | 1 / 1 |
| −17 | **50** | 50 | 50 | **50** | 50 | 2 / 2 |
| −16 | **50** | 50 | 50 | **50** | 50 | 0 / 0 |
| −15 | **50** | 50 | 50 | **50** | 50 | 0 / 0 |
| −14 | **50** | 50 | 50 | **50** | 50 | 1 / 1 |

"False decodes" counts delivered decodes that are not the WAV's own message
(every synth WAV holds exactly one signal).

### FT4 (`synth-ft4`, `Max` = 800 ms)

| SNR (dB) | merged, `Max` | native alone | ft8_lib alone | false decodes |
|---:|---:|---:|---:|---:|
| −24 | **0** | 0 | 0 | 1 |
| −23 | **0** | 0 | 0 | 0 |
| −22 | **0** | 0 | 0 | 2 |
| −21 | **0** | 0 | 0 | 1 |
| −20 | **0** | 0 | 0 | 1 |
| −19 | **0** | 0 | 0 | 3 |
| −18 | **0** | 0 | 0 | 1 |
| −17 | **0** | 0 | 0 | 1 |
| −16 | **6** | 3 | 5 | 2 |
| −15 | **21** | 11 | 16 | 2 |
| −14 | **43** | 38 | 38 | 2 |

### Thresholds

| | FT8 `Deep` | FT8 `Max` | FT4 `Max` |
|---|---:|---:|---:|
| SNR@50%, merged (shipped) | **−19.46** | **−19.46** | **−14.82** |
| SNR@50%, native alone | −19.27 | −19.27 | −14.48 |
| SNR@50%, ft8_lib alone | −19.22 | −19.22 | −14.59 |
| SNR@90%, merged (shipped) | −18.20 | −18.20 | not reached |
| SNR@90%, native alone | −18.07 | −18.07 | not reached |
| False decodes, all 550 WAVs | 7 | 7 | 16 |

### Window timing

| Run | budget | windows over deadline | max overrun | window total p50 / p95 / max | pre-native p50 | ft8_lib p50 | multipass ran |
|---|---:|---:|---:|---:|---:|---:|---:|
| FT8 `Deep` | 1000 ms | 269/550 | 106 ms | 997 / 1067 / 1106 ms | 20 ms | 14 ms | 0/550 |
| FT8 `Max` | 2000 ms | 22/550 | 80 ms | 1267 / 1989 / 2080 ms | 18 ms | 13 ms | 176/550 |
| FT4 `Max` | 800 ms | 519/550 | 77 ms | 818 / 870 / 877 ms | 15 ms | 13 ms | 0/550 |

The native call's floor stage runs whether or not the deadline has passed, so
deadline overruns are expected; production behaves the same way.

### Provenance

- Commit: `3d1c7bed3612fd0491e226b3fcd84fc0a38aab59` (`git.dirty: false` in all three scorecards).
- Host: AMD Ryzen 9 5950X 16-Core Processor, 6 CPUs visible to the process (cgroup `cpu.max` `600000 100000`), rayon 6 threads; production's hardware-tier probe (`probe_hardware_tier(10)`) classified it **fast** (p95 249 ms). This is one x86-64 container host, not target
  hardware. The `Deep` run had it to itself; the FT4 and `Max` runs shared it
  with a `nice -n 19` compile, so treat their timings as upper bounds.
- Corpus (WAVs regenerated with `gen-synth` from the committed configs):
  - FT8: `research/corpus/synth/manifests/clean.manifest.json` sha256 `8ef9967ddff13946ce8dc4e125cde47ed479d1053744a54c17205cb0abc1f773`, config sha256 `4dd762347e8fd741461dcf9de6b23f07bbdc732a4624ed6c520c7a921e82ea75`, WAV-set sha256 `5040ca6fa3adcc58f6ed4172f5e73f0d84c6cf8a2e06e74c6de27db5cc6e0f19` (550 WAVs)
  - FT4: `research/corpus/synth/manifests/ft4_clean.manifest.json` sha256 `b7eeaeee6e7cc186324ea6b10539b2a6b7025b17212ea5b2683605162c6131a9`, config sha256 `4f1b84c915aa6f10926a1131fe352ff691a2113d86c009fa7fd34aa950731783`, WAV-set sha256 `b2f472ce37860c243e8cd59f642abf17d8b8b7bc04b0fbef46b2b729df78e686` (550 WAVs)
- AP: `--ap-my-call W1PAN`, a callsign in no manifest, which is production's
  cold-start AP context. `cq_ap_enabled` defaults off, so AP cannot help on
  this CQ-only corpus.
- Not modelled (station state or non-default config):
  - fp_filter (station ADIF/cqdx/seed; cold start passes all)
  - cross_sequence_a7 (default off)
  - ap_eval_mode (default off)
  - scoped fast-path (no QSO partner)
  - recent-call AP pool (empty at start-up)
- **Raspberry Pi and MiniPC: unmeasured.** Slower hosts reach the deadline
  earlier, and `Auto` resolves to a smaller budget on them.

Scorecards and write-up:

- [`research/scorecards/pan110-synth-clean-deep-merged.json`](../research/scorecards/pan110-synth-clean-deep-merged.json) (headline)
- [`research/scorecards/pan110-synth-clean-max-merged.json`](../research/scorecards/pan110-synth-clean-max-merged.json)
- [`research/scorecards/pan110-synth-ft4-max-merged.json`](../research/scorecards/pan110-synth-ft4-max-merged.json)
- Experiment note: [`research/experiments/2026-10-22-pan110-production-pipeline-snr.md`](../research/experiments/2026-10-22-pan110-production-pipeline-snr.md)

## Shipped pipeline against jt9 on off-air audio (PAN-533)

The section above measures the shipped pipeline on synthetic audio, and
the jt9 recall further down is the native decoder alone. This section
scores what ships, on real off-air windows, against `jt9 -8 -d 3`, and
says which stage lost each jt9 decode the pipeline did not deliver.

`python3 scripts/live_recall.py run` decodes each window of a live-air
set with the `opt_profile` collector in the shipped configuration:
ft8_lib and the native decoder overlapped under the per-window budget,
then `merge_ft8lib_first`, then `drop_unresolved_hash_twins`. Both
decoders are built as production builds them for preset `deep`, which is
what `Auto` resolves to on a Fast host: `max_decode_passes=1`,
`osd_depth=Some(0)`, `fine_sync_enabled=false`, `impulse_robust_llr=6.0`.
It runs the unlimited budget, the 1000 ms budget three times, and one
untimed unlimited pass that dumps the native sync candidates and the
ft8_lib seeds. Then it scores the run file against the truth stored in
the set's manifest (`research/README.md` § Live-air sets).

### Metric definitions

Matching is per window and per occurrence. A jt9 truth is matched by a
decode with the same normalised text: whitespace collapsed, jt9's
trailing `?` and `aN` tokens removed, and every `<...>` hash rendering
mapped to `<...>` on both sides. Each decode matches at most one truth.
Each missed truth gets exactly one stage, tested in the order merge,
time budget, decode, candidate search.

| Metric | Definition |
|---|---|
| Recall | jt9 truths matched in the delivered set (after merge and twin drop) of the headline-budget run, over all jt9 truths of the imported windows. Measured before the FP filter. |
| Ceiling | The same count on the unlimited pass. |
| Recall over accepted types | Recall restricted to truths whose `ft8code` type has i3 1, 2 or 4, the only types `is_plausible` accepts. |
| Missed: merge | A miss present in the run's ft8_lib leg or native leg but absent from its delivered set. |
| Missed: time budget | Otherwise, a miss present in either leg of the unlimited pass. |
| Missed: decode | Otherwise, a miss with a native candidate or an ft8_lib seed inside the gate. |
| Missed: candidate search | Otherwise. No candidate from either leg inside the gate. |
| Rejected type | Of each stage's misses, those whose type pancetta rejects by design (i3 not 1, 2 or 4; hb-058). |
| Gate | ±6.25 Hz around jt9's frequency and ±0.16 s around jt9's DT plus the leg's DT offset. Each leg's offset is the median of (leg DT − jt9 DT) over the truths that leg decoded at unlimited, or a default when fewer than 5 exist (native +0.50 s, ft8_lib +0.66 s). |
| Calibration | Per leg, the share of truths that leg decoded at unlimited that have one of that leg's candidates inside the gate. Below 95% the report warns that the decode and candidate-search split is unreliable. |
| Delivered decodes jt9 lacks | Delivered decodes in the headline run that match no truth. |

With several runs at the headline budget, the report shows the median
run by recovered count and prints every run's count, because budgeted
yield wobbles between identical runs.

<!-- PAN-533 numbers: begin -->
### Result: Linux x86_64 container, in-repo off-air recordings (5 windows, 126 jt9 truths, jt9 2.7.0~rc3)

Set `research/corpus/live-air/offair_fixtures_ft8.manifest.json`: the
five decodable off-air WAVs under `pancetta-ft8/tests/fixtures/wav/`,
decoded as recorded (180,000 samples each), truth from
`jt9 -8 -d 3` (wsjtx 2.7.0~rc3+repack-1build2, Ubuntu noble), types from
`ft8code`. Host: AMD Ryzen 9 5950X container, rayon 4 threads
(`--threads 4`). Preset `deep`, budget 1000 ms. Measured 2026-12-25 with
`python3 scripts/live_recall.py run --manifest research/corpus/live-air/offair_fixtures_ft8.manifest.json --threads 4`.

| Measure | Value |
|---|---:|
| **Recall at 1000 ms** (median of 3 runs: 70, 70, 70) | **70/126 (55.6%)** |
| Ceiling (unlimited) | 70/126 (55.6%) |
| Recall over types pancetta accepts (i3 1, 2, 4) | 70/113 (61.9%) |
| Delivered decodes jt9 lacks (median run) | 3 |

| Missed by stage (median 1000 ms run) | Missed | Share | Rejected type |
|---|---:|---:|---:|
| Merge | 0 | 0.0% | 0 |
| Time budget | 0 | 0.0% | 0 |
| Decode | 45 | 80.4% | 11 |
| Candidate search | 11 | 19.6% | 2 |
| **Total** | **56** | 100% | 13 |

Time budget across the three runs: 0-0. Budgeted yield wobbles with host
load: the plan-phase probe of the same composition, on the same
container under a load average near 40, got 68, 68 and 69 at 1000 ms,
with the time budget costing 1-2. On the unlimited pass alone the split
is merge 0, decode 45, candidate search 11 (rejected type 11 in decode,
2 in candidate search).

At unlimited, ft8_lib found 63 of the jt9 truths, the native decoder 68,
and either of them 70; all 70 were delivered. DT offsets: native +0.50 s
(median of 68), ft8_lib +0.66 s (median of 63). Gate calibration: native
68/68 (100%), ft8_lib 63/63 (100%).

| Window | jt9 | Recovered | Merge | Budget | Decode | Cand | Raw cands |
|---|---:|---:|---:|---:|---:|---:|---:|
| `basicft8/live_now.wav` | 43 | 26 | 0 | 0 | 12 | 5 | 4113 |
| `jtdx/000000_000001.wav` | 5 | 0 | 0 | 0 | 5 | 0 | 1360 |
| `jtdx/190227_155815.wav` | 34 | 25 | 0 | 0 | 8 | 1 | 4761 |
| `wsjt/181201_180245.wav` | 22 | 8 | 0 | 0 | 12 | 2 | 2330 |
| `wsjt/210703_133430.wav` | 22 | 11 | 0 | 0 | 8 | 3 | 2835 |
<!-- PAN-533 numbers: end -->

What this says:

- Most misses are decode-stage: a candidate sat inside the gate and
  neither leg decoded it. Candidate search is next. Merge loses nothing,
  and the 1000 ms budget cost 0 decodes in this run (1-2 under heavier
  load) against the unlimited ceiling.
- 13 of the 56 misses are RTTY Roundup exchanges (i3 3), which pancetta
  rejects by design, and neither leg produced any of the 14 truths that
  are not type `1.`. Recall over the types pancetta accepts is 61.9%.
- Every window filled the native decoder's 200-candidate cap (1,360 to
  4,761 pre-cap candidates). The report does not split candidate-search
  misses into "cut by the cap" and "below the sync threshold".
- This is a Linux container, not the station. Linux and macOS ft8_lib
  builds differ on weak decodes, so it does not stand in for sophon.

Not modelled: the FP filter (its ADIF, cqdx and observed-call state
cannot be rebuilt offline), the station's AP context, the native
decoder's ±60 Hz band collapse during a QSO, and windows the station
dropped before decoding. Recall is measured on the merged set before the
FP filter, as the ticket's live 66% was.

### The 2026-12-05 sophon set: truth pending import

`research/corpus/live-air/ft8_20m_20261205_2353.manifest.json` holds the
20 slots from 2026-12-05 23:53:00Z to 23:57:45Z on 20m, with the
ticket's 16 per-window jt9 counts (589 decodes) as `expected_jt9_count`.
The WAVs exist only on sophon or the NAS, so every window is `pending`
and no sophon number exists yet. On sophon (macOS), copy the recordings
out of the live buffer and import the truth, then score:

```bash
mkdir -p ~/.pancetta/corpus/live-air/2026-12-05
cp ~/.pancetta/recordings/ft8_20261205_235[3-7]*_20m.wav ~/.pancetta/corpus/live-air/2026-12-05/   # or from the NAS shard 2026-12
python3 scripts/live_recall.py truth --manifest research/corpus/live-air/ft8_20m_20261205_2353.manifest.json \
  --wav-dir ~/.pancetta/corpus/live-air/2026-12-05 \
  --jt9 /Applications/wsjtx.app/Contents/MacOS/jt9 --jt9-label "wsjtx <version from the app's About box>"
python3 scripts/live_recall.py list --manifest research/corpus/live-air/ft8_20m_20261205_2353.manifest.json
python3 scripts/live_recall.py run  --manifest research/corpus/live-air/ft8_20m_20261205_2353.manifest.json \
  --wav-dir ~/.pancetta/corpus/live-air/2026-12-05 --json /tmp/pan533-sophon.json --misses
```

Commit the updated manifest and add the sophon numbers here. Check the
window sample counts against the expected 162,000, and look at any
`MISMATCH` line against the ticket's counts.

## Methodology

The measurements above use `pancetta-research`'s `eval`/`compare`/`gen-noise`
harness (not the older `benchmark-decode` command used for the ft8_lib
comparison below), built out during Workstream 0 of the decoder-tp-sensitivity
plan specifically to close three pre-existing measurement-trust gaps: no
false-positive measurement existed at all, the synthetic SNR axis wasn't
comparable to the field-standard WSJT-X convention, and "novel" decodes (ones
without a jt9-confirmed match) were being reported as an undifferentiated
count with no signal about how many were plausible vs. not.

- **jt9 as the reference oracle.** `jt9 -d 3` (WSJT-X's own decoder,
  vendor-neutral relative to Pancetta) is run once per WAV and cached
  (`research/baselines/ft8/<wav_sha256>.json`); every tier that has a jt9
  truth set reports recall against it directly.
- **jt9 annotation tokens are not truth text (PAN-607).** jt9 prints an
  a-priori (AP) decode with an `aN` token after the message, and a
  low-confidence AP decode also with `?` in the last column of the message
  field: `000001 -21  0.2  500 ~  CQ KB8CR EM79                       ? a1`.
  `baseline` caches the message, `CQ KB8CR EM79`, and keeps `?` and `a1` in
  the decode's `annotations` field (baseline cache schema 2). A `?` with no
  `aN` after it is message text, because free text can end in `?`. `eval`
  matches decodes against the message and reports, per curated and
  chrono-replay tier, `truths_with_annotations` (truths that carried
  tokens) and `annotated_truths_recovered` (how many of those it decoded).
  Before PAN-607 the tokens stayed in the cached text, so no decode could
  match an annotated truth and it always counted as a miss. The fix moves
  recall and the novel count separately. Recall counts jt9 truths that some
  decode matches, so each annotated truth a decode now matches adds one
  recovered truth. A novel is a decode that matches no truth, so a decode
  stops being novel only if no truth matched it before the fix; a decode
  whose message jt9 also printed without tokens in the same window was
  already matched and was never novel.
- **Corpora:**
  - **curated hard-200**: 200 real off-air recordings, hand-curated for
    difficulty, with 9,094 total jt9-decoded truth messages. jt9 decodes
    nothing in three of them, which are 90 seconds long; another 62 are
    13.5 to 13.9 seconds long. This is where the headline recall number and
    the novel-decode split come from.
  - **noise_1000**: 1,000 pure-noise WAVs (`gen-noise --count 1000 --seed
    20260706 --birdie-fraction 0.3`), deterministic/seeded, no signal present
    by construction — **any** decode on this tier is a false positive, full
    stop (Task W0.1).
  - **synth-clean**: 550 synthetic AWGN WAVs (11 SNR steps from −24 to −14 dB,
    50 distinct messages per step, randomized audio frequency and timing
    offset), generated with a noise scaling formula that matches WSJT-X's
    published SNR convention **exactly**:
    `noise_rms = signal_rms / 10^(snr/20) * sqrt(6000.0/2500.0)` (Task W0.2).
    `jt9` is run over the identical corpus to produce a directly-comparable
    reference curve.
- **Novel-decode verified/unverified split (Task W0.3):** any decode that
  doesn't match a jt9 truth message for its WAV is a "novel." Each novel is
  additionally run (report-only — this never filters or changes any count
  that gates a decision) through Pancetta's existing false-positive
  plausibility filter (the callsign-continuity heuristic, `hb-052`). A novel
  that passes is counted as **verified**; one that doesn't is **unverified**.
  This is a *plausibility proxy*, not proof either way — a verified novel
  could still be a well-formed false decode, and an unverified one could
  still be a genuine catch on a station jt9 simply missed. Treat the split as
  a confidence signal, not a ground-truth label.
- **Build:** release (`opt-level=3`, LTO), Apple Silicon, `Ft8Config::default()`
  (current production config) unless noted.

## Results — the honest headline

### Recall against jt9 — native decoder only (real off-air recordings, curated hard-200)

Re-measured 2026-12-30 (PAN-674) at commit `02328034`: release build,
production defaults, WSJT-X 3.0.1 `jt9 -8 -d 3`, macOS on Apple Silicon.

| Metric | All 200 recordings | The 45 the July run scored |
|---|---:|---:|
| Recordings with jt9 truth | 197 | 45 |
| jt9 truth messages | 9,094 | 2,001 |
| Pancetta recovered — **production defaults, 2026-12-30** | **5,437 (59.8%)** | 1,255 (62.7%) |
| Pancetta recovered — July 2026, production defaults | not measured | 1,251 (62.5%) |
| Truths carrying jt9 annotations | 109 | not recorded |
| — of those, recovered | 1 | not recorded |

**Why the published figure changed.** This note used to give 62.5% as the
recall on 200 recordings. The July run had jt9 truth for only 45 of them.
`eval` then read a missing truth file as "jt9 found nothing", so the other 155
added no truths. It now refuses to run without the files. Compare 62.5% only
with 62.7%, which covers the same 45 recordings; 59.8% covers a wider set and
is not a drop. The WSJT-X version behind the July run was not recorded.

**PAN-607 effect.** The July run also predates the fix that removed jt9's `?`
and `aN` tokens from the truth text (see [Methodology](#methodology)). On all
200 recordings, 109 truths carry those tokens and Pancetta recovers one of
them, so the fix adds at most one recovered truth.

**What Task W1.4 gained.** This note used to say Task W1.4 raised recall from
1,195 to 1,251 truths (+56) over the start of this effort. That was wrong. Task
W1.4 made two changes to LLR whitening: it fixed `whiten_llrs`, which mixed
dB-scale and linear-magnitude values in one median/floor computation, and it
turned whitening off by default. The 1,195 was scored with the fix in place and
whitening on, so it was never the old decoder's score. A July scorecard
from before the fix (`fine-fft-rect-window-control.json`) reads 1,248 of 2,001. All three settings were
re-measured on 2026-12-30 (PAN-685) at commit `02328034`:

| Whitening | All 200 recordings (of 9,094) | The July 45 (of 2,001) |
|---|---:|---:|
| Off — **production default** | **5,437 (59.8%)** | 1,255 (62.7%) |
| On, original code (before Task W1.4) | 5,430 (59.7%) | 1,252 (62.6%) |
| On, corrected code | 5,252 (57.8%) | 1,198 (59.9%) |

| Gain of the production default over | All 200 recordings | The July 45 |
|---|---:|---:|
| Original code (what Task W1.4 changed for users) | +7, 95% CI [−3, +18] | +3, 95% CI [−4, +11] |
| Corrected code with whitening on (what the +56 measured) | +185, 95% CI [+149, +221] | +57, 95% CI [+40, +80] |

So Task W1.4 made no measurable difference to recall against the decoder it
replaced; what it improved is the
[false-positive count](#false-positive-cost--native-decoder-only-pure-noise-tier). Whitening with the corrected code costs recall, so off stays the
right default. The original-code row runs the old whitening inside today's
decoder: a patch at that commit turned the old default back on and removed the
dB-to-linear conversion. Each setting ran twice with identical counts for every
recording. The intervals are `compare`'s paired bootstrap by recording, with
1,000 resamples.

An earlier, larger hard-200 run (`research/scorecards/main.json`, dated
2026-06-06, 5,253/8,853 truths) put Pancetta at ~59.3% of jt9, in line with
these figures.

### Novel decodes: verified vs. unverified split (same hard-200 run)

| | Count | Share of novels |
|---|---:|---:|
| Novel decodes (no jt9-truth match) | 789 | 100% |
| — verified (passes plausibility check) | 714 | 90.5% |
| — unverified (does not) | 75 | 9.5% |

The three 90-second recordings, where jt9 decodes nothing, add 245 of the 789.

This note used to give 4,956 novels (3,161 verified, 1,795 unverified). Of
those, 4,825 came from recordings that had no jt9 truth file, so every decode
in them counted as novel. On the 45 recordings that had truth, the count is
131 both then and now. The July split between verified and unverified is not
comparable with the one above.

### SNR-sensitivity curve — native decoder only (2500 Hz-calibrated, matches the WSJT-X convention)

| SNR (dB) | Pancetta native-only decoded / 50 | jt9 decoded / 50 |
|---:|---:|---:|
| −24 | 0 | 1 |
| −23 | 0 | 3 |
| −22 | 0 | 14 |
| −21 | 1 | 30 |
| −20 | 3 | 48 |
| −19 | 31 | 50 |
| −18 | 46 | 48 |
| −17 | 50 | 49 |
| −16 | 50 | 49 |
| −15 | 50 | 50 |
| −14 | 50 | 49 |

- **Pancetta SNR@50%** = −19.214 dB (interpolated between −20 dB and −19 dB).
- **jt9 SNR@50%** = −21.313 dB (interpolated between −22 dB and −21 dB).
- **Gap: Pancetta needs ~+2.10 dB more SNR than jt9 for 50% recall on FT8.**

This curve is the **native decoder alone** (`decode_window`, no ft8_lib merge,
no budget), not the shipped pipeline; the shipped pipeline's curve is in
[Production pipeline (what ships)](#production-pipeline-what-ships). It is
Task W0.2's baseline measurement of `Ft8Config::default()` **at that
point in the plan** (before Task W1.4's whitening-default flip). Smaller-scale
spot-checks on the same corpus later in the plan (Tasks W1.3, W1.4) showed a
further small SNR@50% improvement in the same direction (roughly −0.1 to
−0.3 dB), but the full 550-file calibrated curve was not independently
re-run end-to-end against final production defaults — treat −19.2 dB /
+2.1 dB as the plan's reference baseline gap, not necessarily today's exact
number to the decimal.

**FT4 is worse, and previously unmeasured.** Task W0.4 ran the identical
2500 Hz-calibrated methodology on FT4 (again the native decoder alone): Pancetta needs **~+3.95 dB more SNR**
than jt9 for 50% recall (−14.538 dB vs. −18.484 dB), and across the entire
−24…−14 dB sweep Pancetta **never reaches 90% recall on FT4 at all**,
capping at 78% — nearly double FT8's already-measured gap, and a real,
substantial, mode-specific deficiency that had never been measured before
this plan. It was flagged as probably warranting its own future workstream,
not investigated further here.

### False-positive cost — native decoder only (pure-noise tier)

| | False positives | Rate |
|---|---:|---:|
| Measurement-start baseline (Task W0.1) | 3 / 1,000 | 0.3% |
| Current production defaults | 1 / 1,000 | 0.1% |

Task W1.4's whitening change accounts for the drop. The July noise scorecards
in `research/scorecards/` read 3 with the original whitening code
(`fine-fft-rect-window-noise-control.json`), 2 with the corrected code still on
and 1 with whitening off (`w14-whitening-noise-{control,variant}.json`). Its
effect on recall is not distinguishable from zero. But **1/1000 is not zero**:
every future recall-improving change in this decoder is gated on this number
not going up (see the plan's standing `[A/B]` gate, "FP-on-noise tier = 0 new
decodes" — read as a *delta* requirement against whatever the current
baseline is, not an absolute-zero requirement).

## Historical comparison vs. ft8_lib (native decoder only, no AP; superseded methodology)

This is the original comparison that used to lead this document. It's still
a real, reproducible measurement — but ft8_lib is a *weaker* reference than
jt9 (it's not WSJT-X, and Pancetta already cross-validates bit-exactness
against it on the shared decode path, which makes it a less independent
yardstick), and it doesn't separate genuine extra catches from false
positives the way the jt9-referenced measurements above do. Kept here for
continuity, not as the headline.

On **1,201 real off-air recordings** sampled across a 28,822-file corpus,
Pancetta's native decoder produced **+11.6% more decodes than ft8_lib on the
same audio** (5,581 vs. 5,003) while recovering **90.7%** of everything
ft8_lib found.

| Metric | Pancetta | ft8_lib |
|---|---:|---:|
| Total decodes | **5,581** | 5,003 |
| Per file (avg) | 4.6 | 4.2 |

| Comparison | Count |
|---|---:|
| Δ total | **+578 (+11.6%)** |
| Agreed (decoded by both) | 4,540 |
| Pancetta-only (we got, ft8_lib didn't) | 1,041 |
| ft8_lib-only (it got, we didn't) | 463 |
| Recall of ft8_lib's set | **90.7%** |
| Parity (`both / max(total)`) | 81.3% |

- **Tool:** `pancetta benchmark-decode <dir>` decodes every WAV with **both**
  decoders on **identical audio** — Pancetta's native Rust decoder
  (`decode_window`) and ft8_lib (via FFI) — then dedups and compares the
  message sets. The native side runs *without* a-priori (AP) context (in
  production Pancetta runs ft8_lib as the primary decoder plus its native
  decoder as a secondary, AP-enhanced pass, so live yield is higher than
  these no-AP numbers).
- **ft8_lib is a reference, not neutral truth**, and not every "extra" is a
  win: the 1,041 Pancetta-only decodes are a mix of real catches and false
  positives; the jt9-referenced novel-decode split above is the more honest
  way to look at that same question now.

## Our approach: parallel multi-candidate decoding

FT8 has a hard **15-second slot budget**: all decoding for a window must
finish before the next window arrives. That budget is the real constraint —
the more candidate signals you can fully evaluate within it, the more you
decode.

ft8_lib's reference decoder is **single-threaded**. Pancetta's native decoder
**fans the per-candidate decode out across CPU cores with [Rayon]** — Costas
2-D sync produces a list of candidate (time, frequency) positions, and each
one is run through symbol extraction → max-log LLRs → sum-product LDPC → OSD
fallback **in parallel** (`par_decode_candidate`, with the AP0 candidate loop
running across Rayon workers). That parallelism is what makes it affordable
to keep more sync candidates and run deeper recovery per candidate inside the
real-time budget — see the coordinator's `[decoder]` effort-preset system
(`pancetta/src/coordinator/effort.rs`) for how this is tuned per hardware
tier today.

## What this plan changed, and what it didn't

This document's numbers come from the decoder-tp-sensitivity plan's five
workstreams (W0 measurement trust, W1 correctness bugs, W2 acceptance
metric/OSD, W3 per-candidate fine sync, W4 subtraction fidelity/multipass, W5
candidate pipeline). The overwhelming majority of the plan's A/B experiments
— across every workstream — **correctly declined to change production
defaults** once measured rigorously (several real regressions were caught,
and a few of the plan's own inherited assumptions turned out to be stale,
e.g. a design-spec statistic that had already been superseded, and corpus
files that turned out unable to exercise the mechanism they were meant to
test). A small number of real production changes did ship:

- **Task W1.4** — the LLR-whitening dB/linear unit fix above, with
  `llr_whitening_enabled` flipped off by default. Its recall gain over the
  decoder it replaced is not distinguishable from zero (+7 of 9,094 truths,
  95% CI [−3, +18]; PAN-685).
- **Task W1.7** — fixed a real, pre-existing bug where AP1–AP4's
  callsign-field injection had the addressee/sender bit-field placement
  backwards.
- **Task W2.6** — shipped AP4's full-message-content mask (default on),
  after review caught and fixed a self-consistency bug in its own
  supporting measurement.
- **Task W5.3** — shipped a new opt-in coordinator capability
  (`[decoder].extended_capture_window_enabled`, default off), widening the
  audio capture window's negative-dt lead-in.

Two separate mechanisms were measured as real, positive, and still unshipped
— they are easy to conflate (an earlier draft of this section did) but come
from different tasks with different, non-interchangeable numbers. All of them
were scored in July on the 45 hard-200 recordings that had jt9 truth, and none
has been re-measured on all 200:

- **Task W3.3 / W3.3b — per-candidate matched-demodulation fine sync.**
  Task W3.3 measured a genuine **+54-truth win** on hard-200 under an
  *unbounded* decode budget, but declined to ship because of a ~2.1–2.9x
  elapsed-cost regression at that budget. Task W3.3b built a real bounded-budget
  eval mode and re-measured the same mechanism realistically: under the
  **Standard preset (250ms — the realistic production default)** it
  **regresses**, Δ=**-23** (flagged by `compare`'s own regression scanner) —
  not a win. Under the more conservative **Eco preset (1ms)** it *is* a clean,
  gate-passing win, Δ=**+27** (95% CI [+15, +40]), and faster besides. The
  cause is architectural, not a tuning miss: the anytime decoder's budget is
  only checked *between* candidates, so one expensive matched-demod candidate
  can starve the rest of its window's budget — harmless at Eco (there's no
  "rest" to starve, only the unconditional floor set runs) but costly at
  Standard. This remains a genuine, unresolved gap, not a clean win waiting
  to be flipped on.
- **Task W4.3 — real multipass (consuming W4.1/W4.2's improved subtraction).**
  A *separate* mechanism, measured under the same realistic Standard bounded
  preset, shows a clean **+32-truth win** on hard-200 (95% CI [+12, +57],
  excludes zero, ~4.0x elapsed cost, zero FP-on-noise cost) — and unlike
  W3.3/W3.3b, it does **not** regress at Standard. This is the plan's single
  biggest **unresolved** opportunity: a genuine, gate-passing win under the
  realistic production regime that still isn't the global default, because
  that default also has to stay safe for `DecodeBudget::unlimited()`
  consumers (the test suite, direct `pancetta-ft8` API callers, and the
  operator-selectable `Max` effort preset), for whom the unbounded
  measurement shows no benefit at meaningfully higher cost. Shipping it
  safely needs the same regime-conditional wiring through the coordinator's
  effort-preset system that W3.3/W3.3b's mechanism would also need — a
  well-supported next step, not something this plan built.

## Reproduce

```bash
# jt9-referenced recall + novel split (curated hard-200):
cargo build --release -p pancetta-research
# Build or refresh the jt9 truth caches. Caches older than schema 2 (PAN-607)
# are rebuilt; current ones are kept.
./target/release/baseline --tier curated-hard-200 --mode ft8
./target/release/eval --tier curated-hard-200 --mode ft8 \
  --output research/scorecards/my-run.json

# False-positive rate on pure noise:
./target/release/gen-noise --count 1000 --seed 20260706 --birdie-fraction 0.3
./target/release/eval --tier noise_1000 --mode ft8 \
  --output research/scorecards/my-noise-run.json

# Calibrated SNR-sensitivity curve (synth-clean, 2500 Hz WSJT-X convention):
./target/release/eval --tier synth-clean --mode ft8 \
  --output research/scorecards/my-snr-run.json

# Compare two scorecards (A/B, with bootstrap CIs + standing gates); prints BASELINE CACHE SCHEMA MISMATCH when a shared tier was scored on a different baseline cache schema (PAN-679):
./target/release/compare research/scorecards/control.json research/scorecards/variant.json

# Shipped pipeline (ft8_lib + native merge, receipt-anchored budget) — PAN-110:
./target/release/gen-synth --config research/corpus/synth/manifests/clean.config.json --output /tmp/clean.manifest.json
./target/release/gen-synth --config research/corpus/synth/manifests/ft4_clean.config.json --output /tmp/ft4_clean.manifest.json
# One at a time: the budget is wall-clock, so concurrent runs distort it.
B="--budget-anchor receipt --merge-ft8lib --ap-my-call W1PAN"
./target/release/eval --tier synth-clean --mode ft8 $B --effort deep --output research/scorecards/pan110-synth-clean-deep-merged.json
./target/release/eval --tier synth-ft4 --mode ft4 $B --effort max --output research/scorecards/pan110-synth-ft4-max-merged.json
./target/release/eval --tier synth-clean --mode ft8 $B --effort max --max-passes 2 --time-varying-subtraction-enabled --output research/scorecards/pan110-synth-clean-max-merged.json

# Shipped pipeline against jt9 on off-air audio, misses by stage — PAN-533:
python3 scripts/live_recall.py list --manifest research/corpus/live-air/offair_fixtures_ft8.manifest.json
python3 scripts/live_recall.py run --manifest research/corpus/live-air/offair_fixtures_ft8.manifest.json \
  --threads 4 --json /tmp/pan533-report.json --misses

# Historical ft8_lib-vs-Pancetta comparison (secondary table above):
cargo run --release -- benchmark-decode /path/to/wavs --format text
```

[Rayon]: https://github.com/rayon-rs/rayon
