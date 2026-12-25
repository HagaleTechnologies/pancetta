# pancetta-ft8

An FT8 and FT4 decoder, encoder and modulator in Rust, with the MIT-licensed
[ft8_lib](https://github.com/kgoba/ft8_lib) C reference decoder built in.
It is the decoder the Pancetta autonomous station runs. The crate is licensed
`MIT OR Apache-2.0`.

## Install

```toml
[dependencies]
pancetta-ft8 = "0.9"
```

The package contains the ft8_lib C sources it compiles, so the build host needs
a C compiler (gcc or clang). On Windows, build the `x86_64-pc-windows-gnu`
target with MinGW. MSVC cannot compile ft8_lib's variable-length arrays, so
`*-windows-msvc` targets are not supported. Minimum Rust 1.88.

`pancetta-ft8` depends on `pancetta-core`, the Pancetta workspace's shared
types crate, which is published with it.

To pin the git tag instead of the registry version:

```toml
[dependencies]
pancetta-ft8 = { git = "https://github.com/HagaleTechnologies/pancetta", tag = "pancetta-ft8-v0.9.8" }
```

## Using the decoder from another program

Other programs can depend on this crate alone to decode FT8 and FT4 — no
station, audio-device, rig-control or network code comes with it. Pass one
full cycle of 12 kHz mono audio to `decode_cycle` and you get the same
decodes Pancetta's own station gets for that audio.

Default features only. The default build already includes the encoder and
modulator and every decoder pass the station runs. `transmit` adds the
audio/PTT transmitter (`Ft8Transmitter`), which alone pulls `cpal`,
`serialport`, `tokio`, and turns on the `serde` feature; it, `gpio`, `benchmark` and `ft2` stay opt-in and off.

```rust
use pancetta_ft8::{decode_cycle, Protocol};

// One 15-second FT8 cycle: 180_000 mono f32 samples at 12 kHz,
// sample 0 at the slot boundary.
let samples: Vec<f32> = read_cycle_wav("190227_155815.wav"); // 12 kHz mono
for m in decode_cycle(&samples, Protocol::Ft8)? {
    println!("[{:>5.1} dB] {} ({} Hz, dt {:.2}s)",
             m.snr_db, m.text, m.frequency_offset, m.time_offset);
}
```

FT4 is the same call with `Protocol::Ft4` and a 7.5 s / 90_000-sample cycle.
Errors return the crate's existing `Ft8Result` (`Ft8Error`) type; short
input is zero-padded (documented, never a panic), longer input is truncated
to the first full cycle, and empty input is an error. The C reference pass
reads the whole cycle; the native pass reads the first `WINDOW_SAMPLES`
(12.64 s) samples, its documented window. Decoding continuously?
Hold a `CycleDecoder::new(Protocol)` and call its `decode_cycle` method to
reuse buffers across slots.

The `decode_cycle` example in the package is a runnable version of the
above; see [Working in the repository](#working-in-the-repository) for the
command.

### The no-station-dependencies guarantee

The default dependency tree contains no audio-device, rig-control or
network crate:

```console
$ cargo tree -p pancetta-ft8 --edges normal | grep -iE "cpal|alsa|serialport|rppal|hamlib|tokio|mio|reqwest|hyper"
(no output)
```

This check is CI-enforced (`tests/standalone_deps_test.rs`), not a
convention.

### Submodule note

The crates.io package already contains the ft8_lib C sources; nothing more
is needed. The rest of this note is for git consumers.

The reference C decoder lives in the `vendor/ft8_lib` git submodule. Cargo
1.98 (verified 2026-10-30) fetches git-dependency submodules automatically;
on older cargo versions run `git submodule update --init` in the source
checkout. Without the submodule a git checkout still builds, with reduced
decode recall (the build script warns loudly). A packaged crate without the
C sources now fails to build instead of building the stub.

### Versioning and pinning

The crate carries its own `version` in its `Cargo.toml`, bumped
independently of the Pancetta workspace. Each published version has a
`pancetta-ft8-v<version>` git tag on the commit it was packaged from.
Depend on the registry version, or pin the tag. For an unreleased commit
with no tag, pin a full 40-character `rev`.

### Stable API and compatibility policy

These items are the crate's stable API: the cycle API manta calls (dispensa
ADR-0017) and the window API the dispensa Q-0085 answer names.
`tests/stable_api_guard.rs` pins each one at compile time, so CI fails and
names the item when a change breaks one.

- `CycleDecoder::new(Protocol) -> Ft8Result<CycleDecoder>`. `CycleDecoder`
  is `Send`.
- `CycleDecoder::decode_cycle(&mut self, &[f32]) -> Ft8Result<Vec<DecodedMessage>>`
- `decode_cycle(&[f32], Protocol) -> Ft8Result<Vec<DecodedMessage>>`
- `ft8lib_is_available() -> bool`
- `Ft8Decoder::new(Ft8Config) -> Ft8Result<Ft8Decoder>`
- `Ft8Decoder::decode_window(&mut self, &[f32]) -> Ft8Result<Vec<DecodedMessage>>`,
  which takes `WINDOW_SAMPLES` (151,680) samples. For FT4, zero-pad the
  90,000-sample cycle to that length, as `CycleDecoder` does, so the window
  never reads audio from the next slot.
- `Ft8Config::sample_rate: u32`, `Ft8Config::protocol: Protocol` and
  `Ft8Config::default()`, used as
  `Ft8Config { sample_rate, protocol, ..Ft8Config::default() }`.
  `Ft8Config` is `Clone` and `Debug`.
- `DecodedMessage::text: String`, `DecodedMessage::snr_db: f32`,
  `DecodedMessage::frequency_offset: f64` and
  `DecodedMessage::time_offset: f64`. `DecodedMessage` is `Clone` and
  `Debug`.
- `Protocol::Ft8` and `Protocol::Ft4`. `Protocol` is `Copy`, `Eq`, `Hash`
  and `Debug`.
- `Ft8Result` and `Ft8Error`, by name. `Ft8Error`'s variants are not
  stable, so match it with a wildcard arm.

Everything else is outside the promise: the other fields of `Ft8Config` and
`DecodedMessage`, every other function and type, and the `transmit` encoder
API.

Compatibility policy:

- A change that breaks a stable item bumps the crate's minor version while
  it is below 1.0 (`0.9.x` to `0.10.0`). The same PR updates this list,
  `tests/stable_api_guard.rs` and `CHANGELOG.md`, and the change is proposed
  in dispensa first.
- Any other change, including a new field on `Ft8Config` or
  `DecodedMessage`, needs at most a patch bump. To stay compatible, build
  `Ft8Config` only with `..Ft8Config::default()`, and only read
  `DecodedMessage` fields: never build one, and never destructure one
  without `..`.
- `Ft8Config` is deliberately not `#[non_exhaustive]`. That attribute would
  forbid the `..Ft8Config::default()` construction from outside the crate.
- The promise covers the default-feature build. `transmit`, `gpio` and
  `benchmark` leave these items unchanged, and so does `decode-counters`
  (process-global profiling counters behind `#[cfg]`, never on in a
  station build). `ft2` adds `Protocol::Ft2`, and
  Cargo unifies features, so any crate in the build that turns `ft2` on adds
  the variant for every consumer. Match `Protocol` with a wildcard arm.
- Decode results are not part of this list. The parity tolerances above and
  `docs/decoder-crate.md` cover them.
- Depend on `pancetta-ft8 = "0.9"` from crates.io, or pin a
  `pancetta-ft8-v<version>` tag when one exists, otherwise a full
  40-character `rev`. `git ls-remote --tags
  https://github.com/HagaleTechnologies/pancetta 'pancetta-ft8-v*'` lists
  the tags.

### Parity guarantee and tolerances

`decode_cycle` runs exactly what the station runs with neutral state: the
ft8_lib C reference pass on the full cycle, merged (`merge_ft8lib_first`)
with the native AP pass (first `WINDOW_SAMPLES` samples) under a neutral
`ApContext`, no narrow filter and an unlimited decode budget, then the
station's post-merge unresolved-hash twin suppression
(`drop_unresolved_hash_twins`) so one signal never arrives twice — once as
`<...>`, once resolved. For the same audio, message texts and frequency
offsets match the
station exactly; SNR may differ by at most 1.0 dB and DT by at most 0.15 s
(the live station window carries a 0.5 s lead-in slice the cycle API does
not). DT is slot-boundary-relative: sample 0 of the cycle is the slot
boundary, so no lead subtraction is needed. The full contract, including
window geometry and the feature table, is
[`docs/decoder-crate.md`](https://github.com/HagaleTechnologies/pancetta/blob/pancetta-ft8-v0.9.8/docs/decoder-crate.md).

## Implementation Provenance

This crate is part `ft8_lib` (via FFI), part Rust re-implementation of the
**MIT-licensed** `ft8_lib`, and part original work. Because `ft8_lib` is MIT
(© Kārlis Goba), re-implementing or porting its algorithms into this
MIT/Apache-2.0 crate is fully permitted — the only obligation is to retain its
copyright notice, which we do here and in `THIRD-PARTY-NOTICES.md`. No GPL
source (WSJT-X, JTDX, MSHV, JS8Call) is read, ported, or copied anywhere in this
crate; GPL-peer *techniques* are adopted only via the clean-room spec firewall
described in [`docs/PROVENANCE.md`](https://github.com/HagaleTechnologies/pancetta/blob/pancetta-ft8-v0.9.8/docs/PROVENANCE.md). The split:

- **Vendored, used via FFI** — `vendor/ft8_lib/` holds the unmodified
  C sources the build compiles, from [kgoba/ft8_lib](https://github.com/kgoba/ft8_lib) (MIT,
  © 2018 Kārlis Goba). It is compiled by `build.rs` and invoked
  through `src/ft8_lib_ffi.rs`. **`ft8_lib` is the primary runtime
  decoder** — the Rust decoder runs alongside it as a secondary path
  for AP-injected decodes that the reference doesn't catch.

- **Native Rust, re-implemented from the MIT `ft8_lib`** — `src/decoder.rs`,
  `src/encoder.rs`, `src/ldpc.rs`, `src/message.rs`, and `src/osd.rs`
  are original Rust, but several algorithms — and all protocol
  constants — derive from `ft8_lib` (MIT, so this is permitted) or are
  fixed by the FT8 protocol itself. Specifically: the LDPC(174,91)
  generator/parity tables, the CRC-14 byte-at-a-time routine, the FT8
  Gray-code lookup, the Costas-array neighbor-scoring pattern, the
  sliding-frame spectrogram (`monitor_process` analogue), the LLR
  variance-normalization, and the Padé `tanh` approximation. **The
  LDPC matrices, Costas array, CRC-14 polynomial, and Gray code are
  defined by the FT8 specification — every conformant decoder
  (WSJT-X, ft8_lib, JTDX, …) carries byte-identical values by
  necessity, not by copying.** Each `ft8_lib`-derived item is
  attributed at its call site (search for `ft8_lib` in those files).

- **Original to Pancetta** — the neural-OSD bit-flip ordering CNN
  (`src/neural_osd.rs`, ~80 KB of weights), active-QSO-aware AP
  decoding (`src/ap.rs`), the multi-stream TX modulator
  (`modulate_multi_tx` in `src/modulator.rs`), and the integration
  surface (`Ft8Encoder` / `Ft8Decoder` Rust API, configuration types,
  error model, and tests including cross-validation against
  `ft8_lib` audio).

The protocol itself — Costas sync arrays, LDPC code, CRC polynomial,
Gray code, message payload layout — is the work of Joe Taylor (K1JT)
and Steve Franke (K9AN), published in
[*The FT4 and FT8 Communication Protocols*](https://wsjt.sourceforge.io/FT4_FT8_QEX.pdf).
Pancetta does not link or copy any WSJT-X source code.

See [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md), which ships with
this crate, for the full license texts.

## Features

### Core Capabilities
- **Decode performance**: Measured decode performance (shipped pipeline and native-only curves): [docs/decoder-comparison.md](https://github.com/HagaleTechnologies/pancetta/blob/pancetta-ft8-v0.9.8/docs/decoder-comparison.md)
- **Real-Time Processing**: 12.64-second window processing with sub-second latency
- **Parallel Processing**: Support for 50+ simultaneous decode candidates
- **Zero-Allocation Hot Path**: Memory-efficient processing for real-time constraints
- **Comprehensive Time Synchronization**: UTC-aligned timing with ±1 second tolerance

### Technical Specifications
- **Sample Rate**: 12 kHz (FT8 standard)
- **Processing Window**: 151,680 samples (12.64 seconds)
- **Frequency Range**: 200-4000 Hz with ±200 Hz search capability
- **Symbol Duration**: 0.16 seconds (79 symbols per transmission)
- **Modulation**: 8-FSK with 6.25 Hz tone spacing
- **Error Correction**: LDPC(174,91) with CRC-14 validation

## Architecture

### Key Components

#### 1. **Ft8Decoder** - Main decoder engine
- Configurable processing parameters
- Multi-threaded candidate processing
- Integrated bandpass filtering and noise reduction
- Performance metrics collection

#### 2. **Signal Processing Pipeline**
- **FftProcessor**: Optimized FFT operations with windowing
- **BandpassFilter**: FT8-specific frequency filtering
- **SymbolCorrelator**: Symbol timing and frequency detection
- **Spectral Analysis**: Power spectral density estimation

#### 3. **Message Processing**
- **Message Parser**: FT8 protocol-compliant message decoding
- **CRC Validation**: 14-bit checksum verification
- **LDPC Decoder**: Forward error correction
- **Multiple Message Types**: CQ, Response, Report, ACK, 73, Free Text

#### 4. **Time Synchronization**
- **UTC Alignment**: 15-second boundary synchronization
- **Symbol Timing**: Sub-symbol timing recovery
- **Quality Metrics**: Confidence scoring and stability tracking
- **Automatic Correction**: Adaptive timing adjustment

## Usage

### Basic Example

```rust
use pancetta_ft8::{Ft8Decoder, Ft8Config};

// Create decoder with default configuration
let config = Ft8Config::default();
let mut decoder = Ft8Decoder::new(config)?;

// Process 12.64 seconds of audio at 12kHz sample rate
let samples: Vec<f32> = vec![0.0; 151_680]; // Your audio data here
let decoded_messages = decoder.decode_window(&samples)?;

// Process results
for message in decoded_messages {
    println!("Decoded: {} (SNR: {:.1}dB, {:.0} Hz)",
             message.text, message.snr_db, message.frequency_offset);
}
```

### Advanced Configuration

```rust
use pancetta_ft8::{Ft8Decoder, Ft8Config, Protocol};

// Decode FT4 instead of FT8; every other setting keeps its default
let config = Ft8Config {
    sample_rate: 12_000,
    protocol: Protocol::Ft4,
    ..Ft8Config::default()
};

let mut decoder = Ft8Decoder::new(config)?;
```

### Custom Message Handler

```rust
use pancetta_ft8::{Ft8Decoder, Ft8Config, MessageHandler, DecodedMessage, DecodingMetrics};
use std::time::SystemTime;

struct MyHandler;

impl MessageHandler for MyHandler {
    fn on_message_decoded(&mut self, message: &DecodedMessage, metrics: &DecodingMetrics) {
        println!("New decode: {}", message.text);
    }
    
    fn on_window_start(&mut self, timestamp: SystemTime) {
        println!("Starting decode window at {:?}", timestamp);
    }
    
    fn on_window_complete(&mut self, metrics: &DecodingMetrics) {
        println!("Completed: {} messages in {:?}", 
                 metrics.messages_decoded, metrics.processing_time);
    }
}

let decoder = Ft8Decoder::with_message_handler(
    Ft8Config::default(),
    Box::new(MyHandler),
)?;
```

## Performance

### Benchmarks

- **Real-time Factor**: ~0.1x (processes 12.64s audio in ~1.3s on modern hardware)
- **Memory Usage**: <10MB peak memory for complex scenarios
- **Decode Throughput**: 50+ simultaneous candidates
- **Weak Signal Performance**: Measured decode performance (shipped pipeline and native-only curves): [docs/decoder-comparison.md](https://github.com/HagaleTechnologies/pancetta/blob/pancetta-ft8-v0.9.8/docs/decoder-comparison.md)

### Optimization Features

- **SIMD Instructions**: Leverages hardware acceleration where available
- **Zero-Copy Processing**: Minimizes memory allocations in hot paths
- **Parallel Candidate Processing**: Multi-threaded decode pipeline
- **Adaptive Filtering**: Dynamic noise floor estimation
- **Cache-Friendly Algorithms**: Optimized memory access patterns

## Message Types

The decoder supports all standard FT8 message types:

- **CQ Messages**: `CQ W1ABC FN42`
- **Response Messages**: `W1ABC K1DEF FN41`
- **Signal Reports**: `K1DEF W1ABC -12`
- **Acknowledgments**: `W1ABC K1DEF RRR`
- **73 Messages**: `K1DEF W1ABC 73`
- **Free Text**: Up to 13 characters
- **Grid-Only**: Grid square transmission
- **Telemetry**: Custom data payloads

## Configuration Options

### Ft8Config Parameters

| Parameter | Default | Description |
|-----------|---------|-------------|
| `sample_rate` | 12000 | Audio sample rate (Hz) |
| `protocol` | `Protocol::Ft8` | Protocol to decode (FT8 or FT4) |
| `max_candidates` | 100 | Maximum decode candidates |
| `ldpc_iterations` | 100 | LDPC decoder iterations |

## Error Handling

The crate provides comprehensive error handling through the `Ft8Error` enum:

- **InvalidSampleRate**: Sample rate validation
- **InvalidWindowSize**: Audio buffer size validation
- **FftError**: FFT processing errors
- **SignalProcessingError**: DSP operation failures
- **MessageDecodingError**: Protocol parsing errors
- **SyncError**: Time synchronization failures
- **InsufficientData**: Incomplete audio data

## Working in the repository

Tests, fixtures, benches and the other examples live in the git repository,
not in the crates.io package. The commands below run from a checkout of the
[repository](https://github.com/HagaleTechnologies/pancetta).

Run the `decode_cycle` example on a repository fixture:

```console
cargo run -p pancetta-ft8 --example decode_cycle -- pancetta-ft8/tests/fixtures/wav/jtdx/190227_155815.wav
```

### Testing

```bash
# Run all unit tests
cargo test --package pancetta-ft8

# Run integration tests
cargo test --package pancetta-ft8 --test integration_tests

# Run benchmarks
cargo bench --package pancetta-ft8
```

### Profiling

`cargo run --release -p pancetta-ft8 --example profile_decode -- [native|native-fresh|ft8lib] [iters]`

Decodes `tests/fixtures/wav/wsjt/210703_133430.wav` repeatedly and prints per-window
wall time. `RAYON_NUM_THREADS=1` gives clean single-thread numbers. For call-graph
profiles build with `CARGO_PROFILE_RELEASE_DEBUG=true CARGO_PROFILE_RELEASE_STRIP=false`
(the workspace release profile strips symbols) and use `sample`/Instruments (macOS).
Ablation env vars: `ABL_LDPC_ITERS`, `ABL_SYNC_CANDS`, `ABL_MULTIPASS`,
`ABL_CROSS_CYCLE` (0/1), `ABL_JOINT_PAIR` (0/1).

See `CONTRIBUTING.md` in the [repository](https://github.com/HagaleTechnologies/pancetta).

### Decoder cost gate (PAN-582)

```bash
python3 scripts/opt_gate.py run   # from the repository root
```

One local command that proves a decoder change is cheaper and decodes the
same signals: it builds two revisions (default base = `git merge-base HEAD
origin/main`, head = your working tree; `--base REV --head REV` to name
them, `--same-build --head-args "--ldpc-iterations 5"` to compare two
config variants of one build), decodes the corpus through the shipped
window path (the ft8_lib reference pass overlapped with the budgeted
native pass, then the PAN-110 merge) at every budget, and prints the
base-versus-head report: decode counts, lost/gained decodes, SNR and
frequency shifts, CPU/wall/instructions per window on one rayon worker
(`--threads`), and the per-stage budget report (summed over windows, the
per-label median over runs), all for each budget. It exits 1 when
the unlimited-budget reference, native or delivered set loses a decode or
a shared decode's SNR moves by more than 0.1 dB (or frequency by more
than 0.1 Hz), unless `--accept "<recording>::<text>"` (repeatable, or one
name per line in `--accept-file`) names that difference. Gained decodes
and budgeted passes are reported, never failed. Exit codes: 0 pass, 1
gate failure, 2 usage/identity/environment error.

The default corpus is the 13 fixture WAVs under `tests/fixtures/wav/`,
decoded as recorded; pass `--corpus <dir>` for an off-air directory of
12 kHz mono recordings. `--window production` truncates to the station's
162,000-sample FT8 (84,000 FT4) window instead — geometry changes cost by
about 1.8x and moves decodes, so pick one and keep it. `--protocol ft4`
needs `--corpus` (the repository has no FT4 recordings). `--repeat N`
(default 3) re-runs both sides alternately. `--counters` builds sides
whose manifest declares the `decode-counters` cargo feature with it and
adds the belief-propagation iteration histogram and the fallback-sweep
success positions to each budget section.

Instruction counts need a hardware counter: on Linux the gate uses an
inherited `perf_event_open` counter, which an unprivileged user gets
after `sudo sysctl kernel.perf_event_paranoid=2` (2 or lower); on macOS
it reads `proc_pid_rusage`. Without it the report says
`instructions unavailable: <reason>` and everything else still works.
CPU time is `getrusage` process CPU, so the ft8_lib overlap thread counts.

Two opt-in collector flags serve the live-air recall tool
(`python3 scripts/live_recall.py`, PAN-533). Without them the run file
and every decode set are unchanged.

- `--station-preset eco|standard|deep` builds both the native and the
  reference decoder from `Ft8Config::default()` plus that preset's fields
  from `examples/opt_profile/station_presets.json` (fine sync, the
  impulse-robust LLR knee, decode passes and time-varying subtraction, as
  the coordinator's `apply_effort_overrides` sets them for FT8). With no
  `--budgets`, the budget list becomes unlimited plus the preset's budget:
  eco 1 ms, standard 250 ms, deep 1000 ms (`Auto` resolves to deep on a
  Fast host). The run file records `config.station_preset` and
  `config.decoder_overrides`. FT8 only; an unknown name exits 2. A unit
  test in the `pancetta` crate
  (`pancetta/src/coordinator/tests/station_presets_tests.rs`) fails when
  the table drifts from production.
- `--candidates` adds a separate, untimed, unlimited pass after the
  budget passes, with one persistent native decoder built from the same
  config. It writes a run-level `candidates` array, one entry per
  recording: the native sync candidates (frequency, DT, sync score,
  whether each decoded, and in which pass), the raw pre-cap candidate
  count, the native decode texts, and the ft8_lib candidate seeds
  converted to Hz and seconds. FT8 only. The budget passes' decode sets,
  costs and stage rows do not change.

The original per-window profile command still works and writes a TSV:

```bash
RAYON_NUM_THREADS=1 cargo run --release -p pancetta-ft8 --example opt_profile -- \
  <wav-dir> prod 0 1 out.tsv
```

This gate is local-only, like the research harness: it is never run in
required CI (a guard test keeps it out of the workflows), and it is
unsupported as a published-package interface.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option (`MIT OR Apache-2.0`).

The package also contains third-party code under its own permissive licenses.
The ft8_lib C sources in `vendor/ft8_lib/` are MIT (© 2018 Kārlis Goba), and
the kissfft FFT inside them is BSD-3-Clause (© 2003-2010 Mark Borgerding).
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md) reproduces both license
texts. Keep it with any binary you distribute.

## References

- [FT8 Protocol Specification](https://physics.princeton.edu/pulsar/k1jt/FT8_Protocol.pdf)
- [WSJT-X Implementation](https://www.physics.princeton.edu/pulsar/k1jt/wsjtx.html)
- [Amateur Radio Digital Modes](https://www.arrl.org/digital-modes)
