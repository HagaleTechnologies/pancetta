# What will bite you about retrying a failed decode candidate?

PAN-155's `Ft8Config::bessel_fallback_enabled` gives an FT8 candidate that
failed its DualMax AP0 attempt one more AP0 attempt with the Bessel metric
(`decode_candidate_with_bessel_fallback` in `pancetta-ft8/src/decoder.rs`).
Four constraints shape any per-candidate retry:

- **The soft combiner must be bypassed.** When the optional soft combiner is
  on, AP0 accumulates each reception's LLRs into it and evicts the bucket on
  a CRC success. A retry that kept the combiner would add the same audio a
  second time and, on success, evict the bucket earlier receptions built, so
  the retry runs with `soft_combiner: None`.
- **Check the budget before the retry, and keep the floor.** Floor candidates
  always get their standard attempt; the optional retry checks
  `ctx.budget.has_time()` first and is skipped once the deadline passes. The
  check runs only before the retry starts, so a retry already running can
  still overrun, and under a finite budget it can take time from later
  candidates.
- **Optional FFT refinement is also budget-gated, including inside the floor
  (PAN-313).** The legacy per-symbol fallback (the 21-trial time/frequency
  sweep after a coarse decode fails; since PAN-584 each trial is a
  kernel-table dot product over only the 8 tone bins it reads, with the
  +0.5 trial reusing the -0.5 trial's bins, so LDPC BP is now most of a
  trial's cost) is admitted only while the budget covers a sweep
  estimate and re-checked per trial; refusal skips just the sweep and the
  candidate worker moves on. The floor's unconditional promise covers the
  coarse spectrogram attempt. Watch the sample length, too. At exactly
  `WINDOW_SAMPLES` (151,680), only a zero sample offset fits; every positive
  offset returns `InsufficientData`. Production's 162,000-sample windows
  admit offsets up to ~0.86 s, while full recordings admit more offsets. Fixture tests that truncate to one window exercise a different
  sweep than the coordinator or research harness.
- **A-priori retries are budgeted retries too (PAN-592).** On FT8 the AP
  retries (AP1, one AP2 per recent call, AP3, the AP4 tokens, AP4) used to
  run inside each candidate's attempt, so the 50 floor candidates ran them
  with no budget check. With my call and a 20-call pool that is
  2 x (1 + 20) = 42 BP runs per failed candidate, and on a Pi 5 the floor
  took 790-1330 ms of a 250 ms Standard budget once callsigns were heard.
  They now run in the FT8 `ap-retry` stage after `S2-rest`, gated per
  candidate, per frequency trial and per BP run, with candidates near the
  QSO partner first. Results go back into each candidate's slot, so an
  unlimited budget gives the same decodes. Keep each candidate's whole AP
  ladder together: splitting levels across the two frequency trials
  reorders attempts and can move a reported frequency by 3.125 Hz.
  PAN-600 extends this to FT4. With 20 recent calls on synthetic busy slots,
  Eco fell from 203–208 ms to 19–28 ms, and Standard from 262–273 ms to
  252–253 ms on the same loaded x86 host at four threads. Eco runs no AP
  retries; a busy Standard slot can spend its budget before the retry stage.
  On an AP-dense set this cost two delivered texts at both budgets.
- **On FT4 the floor runs coarse first, then sweeps best-first (PAN-591).**
  Until PAN-591 the sweep's budget checks applied to FT8 only, so on FT4 every
  failed floor candidate ran its whole sweep at every budget, and Eco cost what
  Standard cost. The FT4 sweep now uses FT8's checks and estimates. The FT4
  floor is split: `S1-floor` runs every floor candidate's coarse attempt, then
  `S1-sweep` runs each failed candidate's budgeted sweep from one shared
  cursor, candidates clear of every coarse decode (1 tone, 2 time steps)
  first, then by sync score. Under an unlimited budget
  the results are identical. PAN-600 budgets the FT4 AP retry in the later
  `ap-retry` stage. Do not apply the split to FT8: its Bessel retry re-invokes the attempt closure, and
  a follow-up-only closure would skip the coarse trials.
- **A stage admitted by bare `has_time()` can overrun a short tail.**
  `S4-cross-cycle` checks only `has_time()`, and costs 27-39 ms per FT4 slot
  on one x86 thread. If the sweeps are refused at entry (20 ms estimate) and
  nothing fills the remaining tail, S4 is admitted with a few ms left and ends
  late. On FT4 `S2-rest`, which checks `has_time()` per candidate, runs up to
  the deadline and so keeps S4 out; a layout that moves work out of `S2-rest`
  reopens the trap (PAN-591 measured 15-40 ms overruns that way).
- **A retry on failure is not cheap.** Most candidates in a slot are noise
  and fail, so "retry every failure" retries most of them; the smoke A/B
  doubled unlimited eval time. A cheaper eligibility rule is a new
  experiment.

Match the protocol explicitly (`Protocol::Ft8`, or an exhaustive `match` such
as `fft_fallback_budgeted`): FT2 also has three-bit
symbols, so `bits_per_symbol == 3` would wrongly include it. The FT2 case in
`bessel_fallback_tests` compiles only with `--features ft2`, which default and
CI builds do not enable.

Sources: `research/experiments/2026-10-26-pan155-bessel-fallback.md`,
`research/experiments/2026-11-13-pan313-fft-fallback-budget.md`,
`research/experiments/2026-12-24-pan592-ap-retry-budget.md`,
`research/experiments/2026-12-24-pan591-ft4-budget.md`,
`research/experiments/2026-12-29-pan600-ft4-ap-retry-budget.md`,
`research/hypothesis_bank.md` hb-253. Code and docs win any conflict.
