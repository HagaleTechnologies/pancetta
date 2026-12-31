# What will bite you about the decoder cost gate?

- PAN-582: `python3 scripts/opt_gate.py run` compares two builds (or
  `--same-build` with `--base-args`/`--head-args` config variants) through
  the production window path. It is local-only; a guard test
  (`pancetta-ft8/tests/opt_gate_ci_guard.rs`) fails if any workflow names
  `opt_gate`, `opt_profile` or `decode-counters`.

- Window geometry is the largest hidden parameter. The fixtures are
  180,000-sample recordings, so the gate's default (`--window recorded`,
  matching the ticket's original command) costs about 1.8x the station's
  162,000-sample FT8 window and moves decodes: one lost, one gained, up
  to 4.9 dB and 3.2 Hz on shared ones. Pick one geometry and compare like
  with like; the comparator refuses files whose geometry differs.

- The 250 ms yield wobbles between identical runs (70 vs 69 delivered on
  the fixtures): only the unlimited sets gate, budgeted sections are
  reported. At the unlimited budget the delivered set is exactly
  repeatable, so any difference there is real.

- A stub build (no `pancetta-ft8/vendor/ft8_lib`) delivers 0 reference
  decodes and the collector exits 2 telling you to run
  `git submodule update --init --recursive`. The runner fills the
  submodule in each worktree itself, by streaming the gitlinked commit
  out of the main checkout.

- Linux and macOS FT8 decode sets differ on weak decodes (different
  ft8_lib builds), so the comparator refuses to compare across platforms
  or CPU models: "the gate must compare builds on one platform".

- Instruction counts need `kernel.perf_event_paranoid = 2` or lower
  (`sudo sysctl kernel.perf_event_paranoid=2`); at 4 the counter open
  fails with EPERM (a seccomp filter, as in the cloud containers) or
  EACCES (the paranoid check on some kernels), and the report reads
  `instructions unavailable: ...` with that errno. Any other errno
  (a missing hardware counter, for example) is named as itself.

- One rayon worker exercises the serial sync traversal
  (`decoder.rs`'s `costas_sync_search...` picks the chunked parallel one
  above one thread). Production uses the serial traversal on its
  one-worker pool, so that is the path the gate covers.

- Bases older than PAN-582 cannot build the collector (no `libc`
  dev-dependency in `pancetta-ft8`); the runner exits 2 naming that
  instead of failing the build. To compare against an older decoder, run
  the collector by hand on each side and `opt_gate.py compare` the files.

- PAN-584: the fallback sweep's ±0.5 bin sharing is exact only where the
  tone spacing equals the FFT bin `SAMPLE_RATE / sps` (FT8 6.25 Hz, FT2
  25 Hz; never FT4, whose 20.8333 Hz spacing is not 12000/576). The
  `+0.5` trial reuses the `-0.5` trial's extra bin row only when it comes
  right after it at the same time offset, so a grid change must keep `df`
  inner and `-0.5` before `+0.5`, or sharing silently stops: the decode
  set stays the same, and only the gate's CPU and `fft-fallback` "done"
  figures show it. `sweep_tones_tests::real_sweep_shares_bins_and_counts_every_trial`
  pins 7 shared reuses per FT8 sweep.

- PAN-585: a global LDPC iteration cap fails the gate on SNR before it
  fails on decodes. A cut late convergence lets another candidate or
  sweep position win the same text, and its SNR estimate moves by whole
  dB (0.72 dB at cap 50, 2.33 dB at cap 25 on the fixtures), so the
  0.1 dB rule is the binding one for any early-stop rule.
- PAN-585: early-stop thresholds are protocol-specific and counting-scheme
  specific. FT4 late convergers sit higher than FT8's, and a table fitted
  by counting unsatisfied checks every iteration cuts dozens of converged
  attempts when the decoder only counts at checkpoints. Refit with
  `PANCETTA_BP_PROBE_OUT=<file> opt_profile --bp-early-stop off ...` and
  `scripts/bp_early_stop_refit.py`, never by hand. Fit on off-air
  attempts too: the FT4 table fitted on synthetic signals passed every
  synthetic gate, then lost a native decode off air, so FT4 has no rule
  (PAN-658 refits it).
- PAN-585: `bp_not_converged x 100` was never a measured iteration count
  (the PAN-585 ticket's 5,431,100 is exactly that product). Use the
  counters' `failed iterations:` line (`bp_failed_iterations`), which sums
  what each failed attempt actually ran.
- PAN-585: `opt_gate.py run --base <rev>` copies the head's collector into
  the base worktree, so a collector that names a new library item cannot
  build against an older base. PAN-585's items (`Ft8Config::bp_early_stop`,
  the BP probe, `bp_failed_iterations`) sit behind
  `cfg(opt_profile_pre_pan585)`, which the gate passes through
  `cargo rustc` when the base has none of them; a base with only part
  (an unmerged PAN-585 commit) is refused. A later
  collector that names a new library item needs the same: a marker the
  gate checks and a cfg that leaves the item out.
- PAN-585: a BP probe file is complete only when it ends with
  `end,<runs>`. A failed write leaves a prefix whose last row can still
  parse; the collector exits 1 and the refit refuses the file.

- PAN-587: a successful fallback sweep decodes at about five of its 21
  positions (13-15 % at exactly one), and the decode it delivers comes
  from the earliest in sweep order, the early edge of that block. A
  cheap Costas score finds a decoding position in its top 3 for 96-100 %
  of successes, but the delivered one for only 46-65 %. A change that
  delivers another decoding position keeps the text and fails the gate
  as a shift on SNR and frequency. Trial outcomes do not depend on
  order (fresh tracker per trial, `decode_soft(&self)`, exact bin
  sharing), so a reorder that backfills earlier positions in sweep
  order keeps every delivered decode (PAN-653).

- PAN-587: the sweep counters overcount. "Sweep successes" are not
  distinct decodes (102 successes carry 40 texts on the fixtures at the
  recorded window), because neighbouring candidates decode the same
  message. "Sweeps started" includes sweeps with no position that fits
  the buffer (910 of 1,936 at the station's 162,000-sample window, 215
  of 1,985 at the recorded window), and every trial of those returns
  `InsufficientData` at no cost.

- PAN-586: The existing BP tests (`ldpc`, `bp_*`, `pade_atanh`, `belief`) pass even when the layered sweep changes the order of check-node products. `bp_sweep_identity_tests` guards the bits: it compares `total` and `c2v` after each sweep against a frozen copy of the old sweep.

- PAN-586: Check the calls made by `layered_bp_sweep` when proving that atanh inlines. The flooding paths still use the `fast_atanh*` symbols, so their presence proves nothing about the layered sweep. Its disassembly must contain no calls naming `fast_atanh` and no indirect calls other than the inlined exact branch's `logf` call.

- PAN-648: a collector built with the default `dev` profile reports `"debug_assertions": false`, as a collector built with `--release` does. Both pass the comparator's check for matching assertion settings. `run` always builds with `--release`. Use `--release` for manual comparisons too. In planning, the default `dev` collector used about 2 % more CPU than release on the fixtures, and about 6 % more with `--bp-early-stop off`. The likely difference is release code generation, including fat LTO and one codegen unit.
