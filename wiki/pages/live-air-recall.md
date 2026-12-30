# What will bite you about scoring the shipped pipeline against jt9 on live air?

- PAN-533: `python3 scripts/live_recall.py run --manifest
  research/corpus/live-air/<set>.manifest.json` decodes a live-air set
  with `opt_profile --station-preset deep --candidates` and scores the
  delivered set against the manifest's `jt9 -8 -d 3` truth. It is
  local-only; the cost gate's guard test
  (`pancetta-ft8/tests/opt_gate_ci_guard.rs`) also forbids `live_recall`
  in any workflow.

- jt9 has no version flag: `jt9 --version` and `jt9 -v` both fail with
  `unrecognised option`. The manifest records the binary's sha256 and an
  operator `--jt9-label` instead; read the version from WSJT-X's About
  box or the package name.

- jt9 writes `decoded.txt`, `jt9_wisdom.dat` and `timer.out` into its
  working directory and resolves a relative WAV path against it. A
  wrapper that changes directory fails with `Cannot open file`. The tool
  runs jt9 in a fresh empty directory and passes an absolute path.

- jt9's annotation tokens trail the message, after the message column:
  `000001 -21  0.2  500 ~  CQ KB8CR EM79   ? a1`. A parser that keeps them
  in the text never matches pancetta's decode. jt9 writes `?` only on an
  a-priori decode, together with `aN`, and free text can end in `?`.
<<<<<<< HEAD
  `pancetta-research`'s `baseline` (PAN-607, cache schema 2) moves `?`
  into `annotations` only when an `aN` follows it. `live_recall` moves
  any trailing `?` and `aN`, so it still strips a free-text `?` from
  imported truth text (PAN-675); matching is unaffected because
  `normalise` strips both sides.
=======
  `live_recall` moves `aN` into `annotations`, and a `?` only when an
  `aN` follows it, so `WHO IS THAT ?` keeps its `?` (PAN-675).
  `pancetta-research`'s `baseline` still keeps them in its cached text
  (PAN-607).
>>>>>>> f83f244f72cf902c63836726a9eb38fe45f0b050

- jt9 truth changes with window geometry. The in-repo fixtures are
  180,000-sample recordings and the station's FT8 window is 162,000
  samples, so truth imported on one geometry does not score the other.
  `run` decodes each WAV as recorded (`--window recorded`) and prints the
  samples per window. `score` refuses a run file whose `decoded_samples`
  for a window differs from the `samples` its truth was imported from.

- The ft8_lib leg's DT convention sits a median 0.16 s later than the
  native decoder's (native minus jt9 +0.50 s, ft8_lib minus jt9 +0.66 s on
  the in-repo set). One shared offset calibrated the ft8_lib gate at only
  39/63, so the candidate gate uses a per-leg offset, measured from the
  truths each leg decoded and defaulting to those values below 5 matches.
  The report prints both calibration ratios and warns below 95%.

- Every real window fills the native decoder's 200-candidate cap (1,360
  to 4,761 pre-cap candidates on the in-repo set). A candidate-search
  miss can be a signal cut by the cap or one below the sync threshold;
  the report prints the pre-cap count per window but does not split them.

- Budgeted yield wobbles between identical runs and with host load: 68,
  68, 69 recovered at 1000 ms under a load average near 40, then 70, 70,
  70 on the same container later. `run` repeats the headline budget three times and reports the
  median run with the range. The unlimited ceiling is repeatable.

- Linux and macOS FT8 decode sets differ on weak decodes (different
  ft8_lib builds), so a number measured in a Linux container does not
  stand in for sophon. Record which platform each number comes from.
