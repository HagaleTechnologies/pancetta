# The `pancetta-ft8` decoder crate contract (PAN-176)

This document is the contract for programs (manta is the named first
consumer) that depend on `pancetta-ft8` to decode FT8 and FT4 without
pulling in Pancetta's station, audio-device, rig-control or network code.
It is the artifact to diff against the FT8/FT4 decoder interface agreed in
dispensa; reconciliation gaps found there are filed as follow-ups.

The two scenarios the ticket states:

1. **A program decodes a cycle using only the decoder crate.** Given a
   program depending only on `pancetta-ft8`, when it passes one 15-second
   12 kHz FT8 cycle of audio, then it receives the same decodes Pancetta's
   station gets for that audio.
2. **The crate builds without audio, rig or network dependencies.** Given a
   clean build of the decoder crate alone, when its dependency tree is
   listed, then no audio-device, rig-control or network crates appear.

## Dependency line

A Cargo dependency declaration (not pancetta config):

<!-- docs-snippets: skip -->
```toml
[dependencies]
pancetta-ft8 = { git = "https://github.com/HagaleTechnologies/pancetta", tag = "pancetta-ft8-v0.9.8" }
```

Default features only. The default build includes the encoder and modulator
(`Ft8Encoder`, `Ft8Modulator`) and every decoder pass the station runs
(PAN-331). Opt-in features stay off: `transmit` (adds the audio/PTT
transmitter, `Ft8Transmitter`, turns on the `serde` feature, and pulls `cpal`, `serialport`,
`parking_lot`, `tokio`, `serde`, `serde_json`, `sha2`), `gpio` (`rppal`), `benchmark` (`hound`, `serde`, `serde_json`,
`sha2`), `ft2`, `ffi`, `debug-decode`, `serde`. Default is `std` +
`neural_osd`.

The FT8 conformance baseline follows dispensa `contracts/decoder/ftx-cycle.vectors.v1.json` (DSP-10, Q-0092). `pancetta-ft8/tests/dispensa_vectors_test.rs` checks the vendored expectations against four repository WAV recordings in CI.

## Inputs

| Property | FT8 | FT4 |
|---|---|---|
| Sample rate | 12 000 Hz mono (`f32`) | 12 000 Hz mono (`f32`) |
| Full cycle | 15.0 s / 180 000 samples | 7.5 s / 90 000 samples |
| C reference pass reads | the full cycle (180 000 samples) | the full cycle (90 000 samples) |
| Native AP pass reads | first 151 680 samples (12.64 s) | first 151 680 samples (zero-padded past the 5.04 s message span) |
| Anchoring | sample 0 = slot boundary | sample 0 = slot boundary |

```rust
use pancetta_ft8::{decode_cycle, Protocol};

let messages = decode_cycle(&samples, Protocol::Ft8)?; // or Protocol::Ft4
```

Input handling (never a panic): input shorter than one cycle is zero-padded
to the cycle length; longer input is truncated to the first full cycle
(FT8 180 000 / FT4 90 000 samples); empty input returns
`Ft8Error::InsufficientData`. The two passes read differently sized views
of that cycle: the C reference pass — a sliding-frame monitor with no
fixed-window contract — reads the full cycle so transmissions extending
past 12.64 s are not truncated before it (on the committed
`basicft8/live_now.wav` fixture a WINDOW_SAMPLES truncation loses
`VO1AE KA3KQO FM29`), while the native pass reads the first `WINDOW_SAMPLES`
(151 680) samples because `decode_window` documents a 4–5x over-cost on
longer buffers.

`CycleDecoder::new(Protocol)` + `decode_cycle(&mut self, samples)` is the
reuse form for continuous decoding; the free function constructs a fresh
decoder per call.

## Outputs

Each `DecodedMessage` carries (units and reference points):

- `text: String` — the decoded message text (WSJT-X rendering).
- `frequency_offset: f64` — audio frequency in Hz.
- `time_offset: f64` — DT in seconds, **slot-boundary-relative**: 0.0 means
  the signal started at the cycle's first sample. Decodes from the C pass are
  normalized onto this convention, so `decode_cycle` DT can read one symbol
  period earlier than the station's raw ft8_lib DT for the same audio.
- `snr_db: f32` — SNR in dB, WSJT-X 2500 Hz reference.
- `error_corrections: u8` is the reported number of error corrections.
  The C decoder constructor clamps its LDPC error count to 0–255; the native
  constructor initializes this field to 0.
- `confidence: f32`, `slot_parity`, `acceptance` follow the crate's existing
  metadata conventions.

## Parity definition

`decode_cycle` returns exactly the composition the station coordinator runs
with neutral state:

1. C reference pass: `Ft8Decoder::decode_window_ft8lib_protocol(&cycle, protocol)`
   on the full cycle (protocol-aware; FT4 cycles pass `Protocol::Ft4`),
   from `pancetta-ft8/src/decoder.rs` (the coordinator call site is
   `pancetta/src/coordinator/ft8.rs`, primary decode path, C pass first).
2. Native AP pass: `decode_window_with_ap_scoped(&window, &ApContext::default(), None)`
   on the first `WINDOW_SAMPLES` samples — the plain entry point delegates
   with `DecodeBudget::unlimited()`. For FT4 the decoder is built from a
   config whose `protocol` is `Protocol::Ft4`, mirroring the coordinator's
   protocol-keyed decoder rebuild.
3. Merge: `merge_ft8lib_first` (`pancetta-ft8/src/merge.rs`, PAN-110) —
   the C decodes first, then any native-only decode (e.g. from AP
   injection), deduplicated by exact message text.
4. Unresolved-hash twin suppression: `drop_unresolved_hash_twins`
   (`pancetta-ft8/src/merge.rs`, PAN-40) — the same pass the coordinator
   runs on its delivered set. The C pass resolves no hashed callsigns
   (its FFI hash callbacks are no-ops) while the native pass resolves
   callsigns its learned table carries (on a reused `CycleDecoder`,
   including from earlier cycles), so without this pass one physical
   signal can arrive twice — once as `<...>`, once resolved.

Station-specific context (live `ApContext` from QSO state, hb-229/230
narrow filter, wall-clock decode budget, cross-sequence A7) is QSO- and
load-derived; a consumer with no QSO state gets the station's quiet-band
behaviour.

Tolerances against the live station for the same audio: message texts and
frequency offsets match exactly; SNR within 1.0 dB; DT within 0.15 s (the
live station window is anchored 0.5 s before the slot boundary and its DT
is corrected by that lead; `decode_cycle` is already boundary-relative).
The returned message set can differ from a station running with active QSO
AP context, narrow filters or exhausted budgets — those are station-state
effects, not decoder differences.

Pinned by `tests/cycle_api_tests.rs`: parity-by-construction against the
hand-run composition on committed fixtures, golden decode sets, full-cycle
recall (the C pass must see the whole cycle), input length contract, DT
semantics, `CycleDecoder` reuse, unresolved-hash twin suppression, and an
FT4 round-trip.

## Dependency guarantee

```console
$ cargo tree -p pancetta-ft8 --edges normal | grep -iE "cpal|alsa|serialport|rppal|hamlib|tokio|mio|reqwest|hyper|network-interface|libudev"
(no output)
```

CI-enforced by `tests/standalone_deps_test.rs`: the default normal
dependency tree must contain no audio-device, rig-control or network
crate; `--features transmit` must pull them (proving the gate can bite);
and a default build must compile the real C decoder (`libft8_lib.a`) when
the submodule is initialized. The only in-repo dependency is `pancetta-core`
(`serde`, `serde_json`, `jiff`, `dirs` — none of them audio, rig or
network).

## Submodule / C decoder

The reference C decoder is the `vendor/ft8_lib` git submodule (kgoba/ft8_lib,
MIT, pinned at `9fec6ca`). Cargo 1.98 fetches git-dependency submodules
automatically (verified 2026-10-30 by building a scratch crate against a
git snapshot); older cargo versions need `git submodule update --init` in
the source checkout. Without the submodule the crate still builds with
reduced decode recall and a loud build-script warning.

## Versioning and tag policy

- The crate sets its own explicit `version` in `pancetta-ft8/Cargo.toml`
  (starting at 0.9.6, the workspace number it previously inherited), bumped
  independently of the workspace.
- External consumers pin the `pancetta-ft8-v<version>` git tag when one
  exists, otherwise a full 40-character `rev`; the release process cuts
  the tag on the merge commit, not this branch.
- `pancetta-ft8` and `pancetta-core` are publishable to crates.io (PAN-384).
  They are the only publishable crates: each sets its own `publish = true`,
  and `[workspace.package] publish` stays `false` for every other crate.
  They publish together, because `pancetta-ft8` depends on `pancetta-core`.
  Both carry their own versions, independent of the workspace, and
  `pancetta-ft8`'s `pancetta-core` requirement always equals core's version.
- `tests/versioning_contract_test.rs` pins the tag-scheme/version link and
  the README's contract section.
- The stable item list and the compatibility policy live in
  `pancetta-ft8/README.md` § Stable API and compatibility policy, and
  `tests/stable_api_guard.rs` pins every listed item at compile time
  (PAN-380).

## Publishing to crates.io

Nothing is published yet. These steps publish `pancetta-core` and
`pancetta-ft8` together. Versions can be yanked from crates.io, never deleted,
so run the dry-run first and stop at any surprise.

1. Preconditions: E9 and G4 have landed (ticket PAN-384). The AD1C `cty.dat`
   redistribution terms for `pancetta-core`'s DXCC tables are confirmed (PAN-425,
   an open owner decision that blocks the `pancetta-core` publish). `cargo login` is done with the publisher's token.
2. On the commit to publish (a `main` merge commit), run
   `git submodule update --init` and confirm `git status` is clean.
3. Run `cargo publish --dry-run -p pancetta-core -p pancetta-ft8`. Expect
   "Packaged 39 files" for `pancetta-core`, "Packaged 76 files" for
   `pancetta-ft8`, two "aborting upload due to dry run" lines and one
   `warning: ignoring ...` line for each test, bench and example target the
   `include` whitelists leave out of the packages. Each of those warnings ends
   "is not included in the published package". Any warning beyond these is a
   surprise. A build-script panic naming `vendor/ft8_lib` means the submodule
   is missing.
4. Tag the commit `pancetta-core-v<core version>` and
   `pancetta-ft8-v<ft8 version>`, and push both tags. The README's links pin
   the `pancetta-ft8-v<version>` tag, so they resolve only after it exists.
5. Run `cargo publish -p pancetta-core -p pancetta-ft8`. Cargo uploads
   `pancetta-core` first and waits for it in the index before uploading
   `pancetta-ft8`. This order comes from cargo's dependency handling. Only the
   dry-run was tested.
6. Check `https://crates.io/crates/pancetta-ft8` and its docs.rs build, then
   note the registry dependency line in dispensa for manta.
7. Later releases: bump `pancetta-ft8`'s version per the stable API policy.
   If `pancetta-core` changed since its last published version, bump it and
   `pancetta-ft8`'s `pancetta-core` requirement together. The
   `registry_metadata_is_complete` test in
   `pancetta-ft8/tests/publish_package_test.rs` enforces the match. Publish
   both, or `-p pancetta-ft8` alone when core is unchanged.

`cargo publish --dry-run -p pancetta-ft8` alone passes only once
`pancetta-core` at the required version is on crates.io. Before that, the
dry-run fails with "no matching package named `pancetta-core` found". This
follows from that error and was not tested.

CI runs `scripts/ci/check-publish-package.sh` on every code change. It runs
the two-package dry-run and checks each `.crate` against a 10,000,000-byte
limit. A dry-run never uploads.
