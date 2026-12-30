# research/

This directory is the journal + artifacts surface for the decoder research
harness. It is plain markdown + JSON + manifests — no databases, no daemons.

Layout (per
`docs/superpowers/specs/2026-05-18-decoder-research-harness-design.md`):

- `hypothesis_bank.md` — ranked list of ideas. Claude reads/writes each
  iteration.
- `experiments/` — one `.md` per experiment branch. Journal entries survive
  forever, even after the branch is deleted.
- `scorecards/main.json` — current main-branch scorecard (the bar to beat).
- `scorecards/history/` — all past scorecards (merged + shelved).
- `scorecards/<branch>.json` — in-progress, on the experiment branch.
- `baselines/<mode>/` — cached jt9/JTDX decodes per WAV (committed; tiny).
- `corpus/fixtures/<mode>/` — references into `pancetta-ft8/tests/fixtures/wav/`
  + ground-truth JSON.
- `corpus/curated/<mode>/` — manifest of hard real-world WAVs (absolute
  paths + SHA-256 into a stable recording store such as
  `~/.pancetta/corpus` or the maersk NAS archive; never the live capture
  buffer).
- `corpus/synth/manifests/` — synth-corpus generator configs (committed).
- `corpus/synth/wavs/` — generated synth WAVs (gitignored).
- `corpus/live-air/` — path-free live-air sets with jt9 truth inline
  (PAN-533; see § Live-air sets below).

WAV files live outside the repo. The manifests reference them by absolute
path + SHA-256, except the live-air sets, which name files only.

## PAN-213: recording paths in the survey and kill-switch manifests

The 2026-05-30 survey (`corpus/surveys/2026-05-30/`) and the hb-104 kill
switch (`corpus/curated/ft8/hb104_kill_switch.json`) must list recordings
that still exist. `~/.pancetta/recordings/` is the live capture buffer —
the NAS offload empties it and the 10 GB cap evicts it — so it is not a
stable home for a referenced recording. The guard rejects any WAV path
inside it (tilde or absolute, any home, POSIX or Windows separators, dot
segments) as well as non-absolute WAV paths, and requires all six input
files by name so removing one cannot make the check pass:

```sh
python3 scripts/pan213_manifests.py check --root .
```

The plain check does no WAV I/O and runs anywhere. `--verify-files`
additionally opens every referenced WAV, resolves symlinks (rejecting
targets inside the live buffer), and compares the streamed SHA-256 with
the stored `wav_sha256`:

```sh
python3 scripts/pan213_manifests.py check --root . --verify-files
```

Regenerating the survey or the kill switch (`scripts/batch86_select_slots.py`,
`pancetta-research/examples/score_all_today.rs`) can reintroduce
capture-buffer paths — rerun the check after every regeneration, even when
only corpus data changed.

Repairing broken references is digest-verified and staged. Each live-buffer
reference is rewritten to the same-basename copy in the local corpus, or,
for names the corpus cannot resolve, to the first matching file across all
`YYYY-MM` month shards under the NAS archive root (nested paths included;
the stored `wav_sha256` must match the bytes; a wrong digest lets the
search continue). Rows already at a stable absolute path are verified and
retained. Unresolved recordings are dropped and recorded. The staged tree
carries the four rewritten manifests plus `per_wav.json` and
`summary.json` byte for byte, is audited with the check above, and only a
passing audit emits `research/corpus/PAN-213-recovery.json` — the drop
record with the old path, expected digest, manifest and zero-based row
index of every occurrence, and whether no candidate existed or the
candidates had different digests:

```sh
pan213_stage="$(mktemp -d)/repair"
python3 scripts/pan213_manifests.py repair --root . \
  --corpus-dir "$HOME/.pancetta/corpus" \
  --nas-dir /Users/Shared/maersk/offload/pancetta-wav-corpus \
  --output-dir "$pan213_stage"
python3 scripts/pan213_manifests.py check --root "$pan213_stage" --verify-files
```

Run the repair only on the station (or an authorized snapshot of both
stores), confirm the NAS root is the mounted archive and that offload kept
basenames, compare the staged rows against the originals, then import the
staged files and the drop report into the repository. CI's
`research-scan-tests` job runs the fixture tests and the strict offline
check on every checkout.

The 2026-11-22 station repair on sophon rewrote 2,073 recordings (2,193
references) to digest-verified copies in `~/.pancetta/corpus`. The other 93
(all `ft8_20260420_*`, referenced only by `existing_top100.entries.json`)
had no copy in the local corpus or in any NAS month shard (the archive
starts at 2026-07) and were dropped; `corpus/PAN-213-recovery.json` lists
each one with its expected digest and original row index.

## Live-air sets (PAN-533)

`corpus/live-air/*.manifest.json` lists recorded off-air windows with
their `jt9 -8 -d 3` truth inline, for `scripts/live_recall.py`. It scores
the shipped decode pipeline against that truth and splits the misses by
stage (`docs/decoder-comparison.md` § Shipped pipeline against jt9 on
off-air audio). Two sets are committed:

- `ft8_20m_20261205_2353` — sophon, 20m FT8, 2026-12-05 23:53Z-23:57Z:
  20 slots, every one `pending` until the truth is imported on a host
  that has the recordings.
- `offair_fixtures_ft8` — the five decodable in-repo off-air recordings
  under `pancetta-ft8/tests/fixtures/wav/` (126 jt9 truths).

Manifest schema 1:

```json
{
  "schema": 1,
  "kind": "pancetta-live-air-set",
  "name": "ft8_20m_20261205_2353",
  "description": "sophon, 20m FT8, 2026-12-05 23:53Z-23:57Z (PAN-533)",
  "station": "sophon", "band": "20m", "protocol": "ft8",
  "wav_root": null,
  "where_to_find": "where an operator finds the recordings",
  "jt9": null,
  "windows": [
    {"slot_utc": "2026-12-05T23:53:00Z", "file": "ft8_20261205_235313_20m.wav",
     "expected_jt9_count": 42, "status": "pending",
     "sha256": null, "samples": null, "jt9_count": null, "truth": null}
  ]
}
```

- `status` is `pending` (not imported yet), `imported`, or
  `no_recording` (the import found no WAV for the slot; its truth stays
  null).
- An imported truth entry is
  `{"snr_db": -21, "dt_s": 0.2, "freq_hz": 500.0, "text": "CQ KB8CR EM79", "annotations": ["?", "a1"], "i3n3": "1.", "type_name": "Standard msg"}`.
  jt9's trailing `aN` token goes into `annotations`, and so does a `?`
  directly before it. A free-text message ending in `?` with no `aN`
  keeps it in `text` (PAN-675). `i3n3` comes from `ft8code`, which ships
  with jt9.
- The set-level `jt9` records how the truth was made: `args`, the
  binary's `binary_sha256`, an operator `label` (jt9 has no version
  flag), `imported_at` in UTC (the latest import), `ft8code_sha256` and
  `source`. A rerun that imports nothing leaves it as it was. A rerun
  that keeps an imported window's truth (no recording found) while
  importing others refuses, and writes nothing, unless its jt9, ft8code,
  `--jt9-label` and source match the recorded ones.
- `expected_jt9_count` is a regression anchor (for the 2026-12-05 set,
  the ticket's per-window counts). The import prints
  `MISMATCH <slot> expected <m> got <n>` when it differs and never fails
  on it.

Manifests are path-free. A window names only its file. Unlike the
curated manifests above, a live-air manifest carries no absolute path and
never points into `~/.pancetta/recordings` (PAN-213): a test fails if any
committed live-air manifest holds a leading `/`, `~`, a drive letter or
`.pancetta/recordings`. A set whose WAVs are in the repository says so
with `wav_root: "repo:<path>"` (for example
`"repo:pancetta-ft8/tests/fixtures/wav"`), and its files resolve against
the repository root. Every window is verified by `sha256` before scoring.

Import the truth on a host that has the recordings:

```sh
python3 scripts/live_recall.py truth \
  --manifest research/corpus/live-air/<set>.manifest.json \
  --wav-dir <dir> --jt9 <path to jt9> --jt9-label "wsjtx <version>"
```

For each window, `truth` looks in each `--wav-dir` (repeatable) for
`<dir>/<file>`, then `<dir>/<YYYY-MM>/<file>` (the NAS month shards),
then any `ft8_YYYYMMDD_HHMMSS*.wav` whose emit time floors to the
window's 15 s slot. It refuses a WAV that is not 12 kHz mono 16-bit. It
runs `jt9 -8 -d 3 <absolute path>` in a fresh empty working directory
(`--jt9-output-dir DIR` reads `DIR/<file stem>.txt` instead) and
classifies each decode with `ft8code` (`--ft8code`, by default the one
next to the jt9 binary). Copy the WAVs out of the live capture buffer
first, since eviction can remove them mid-run. `list` prints every
window and the truth decodes of each imported one.
