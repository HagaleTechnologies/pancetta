#![warn(clippy::undocumented_unsafe_blocks)]
// Crate-level warn overrides command-line -D, so Clippy must also deny here.
#![deny(clippy::undocumented_unsafe_blocks)]
// rust-version is a promise to registry users (PAN-384)
#![deny(clippy::incompatible_msrv)]
//! # pancetta-ft8
//!
//! FT8 protocol encoder, decoder, modulator, and OSD — bit-exact with WSJT-X / ft8_lib.
//!
//! High-performance FT8 digital mode decoder and encoder optimized for real-time processing.
//!
//! This crate provides a complete FT8 implementation with:
//! - Measured decode performance (shipped pipeline and native-only curves):
//!   <https://github.com/HagaleTechnologies/pancetta/blob/pancetta-ft8-v0.9.8/docs/decoder-comparison.md>
//! - 12.64 second processing windows
//! - Support for 50+ simultaneous decodes
//! - Zero-allocation hot path
//! - Comprehensive time synchronization
//! - FT8 message encoding and transmission
//! - PTT control and safety features (with the `transmit` feature)
//! - FCC Part 97 compliance (with the `transmit` feature)
//!
//! ## Data Flow
//! coordinator DSP worker (12kHz FT8 windows) -> **pancetta-ft8** -> coordinator (decoded messages)
//!
//! TX path: coordinator (message text) -> **pancetta-ft8** encoder/modulator -> `pancetta-audio` (baseband samples)
//!
//! ## Key Types
//! - [`Ft8Decoder`] -- decodes one 12.64-second audio window into [`DecodedMessage`] list
//! - [`Ft8Config`] -- decoder configuration (SNR threshold, parallelism, AP decoding)
//! - [`DecodedMessage`] -- single decoded FT8 message with SNR, frequency, and confidence
//! - [`Ft8Message`] -- structured FT8 message content (callsigns, grid, report, etc.)
//! - [`Ft8Encoder`] -- encodes message text into 174-bit LDPC codeword
//! - [`Ft8Modulator`] -- converts codeword to 8-GFSK audio samples
//!
//! ## Crate Relationships
//! - Receives from: `pancetta` coordinator DSP worker (12 kHz audio windows)
//! - Sends to: `pancetta` coordinator (decoded messages, TX audio)
//!
//! ## Decoding a full cycle
//!
//! Other programs depend on this crate alone and call [`decode_cycle`] with
//! one full protocol cycle of 12 kHz mono audio (FT8: 180 000 samples / 15 s,
//! FT4: 90 000 samples / 7.5 s, sample 0 at the slot boundary); the returned
//! [`DecodedMessage`] set is what pancetta's own station decodes for that
//! audio. The default dependency tree carries no audio-device, rig-control
//! or network crate (CI-enforced — see the README's "Using the decoder from
//! another program" section for the pin line and the guarantee command).
//!
//! ```toml
//! [dependencies]
//! pancetta-ft8 = "0.9"
//! # pancetta-ft8 = { git = "https://github.com/HagaleTechnologies/pancetta", tag = "pancetta-ft8-v0.9.8" }
//! ```
//!
//! ```rust
//! use pancetta_ft8::{decode_cycle, Protocol};
//!
//! // one 15-second FT8 cycle: 180_000 mono f32 samples at 12 kHz,
//! // sample 0 at the slot boundary
//! let samples: Vec<f32> = vec![0.0; 180_000];
//! for m in decode_cycle(&samples, Protocol::Ft8)? {
//!     println!("[{:>5.1} dB] {} ({} Hz, dt {:.2}s)",
//!              m.snr_db, m.text, m.frequency_offset, m.time_offset);
//! }
//! # Ok::<(), pancetta_ft8::Ft8Error>(())
//! ```
//!
//! ## Decoding Example
//!
//! ```rust
//! use pancetta_ft8::{Ft8Decoder, Ft8Config, DecodedMessage};
//!
//! let config = Ft8Config::default();
//! let mut decoder = Ft8Decoder::new(config)?;
//!
//! // Process 12.64 seconds of audio at 12kHz sample rate
//! let samples: Vec<f32> = vec![0.0; 151680]; // 12.64s * 12000 Hz
//! let decoded_messages = decoder.decode_window(&samples)?;
//!
//! for message in decoded_messages {
//!     println!("Decoded: {} (SNR: {:.1}dB, Confidence: {:.2})",
//!              message.text, message.snr_db, message.confidence);
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Transmission Example
//!
//! ```rust,ignore
//! use pancetta_ft8::{Ft8Transmitter, TransmissionConfig};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let config = TransmissionConfig::default();
//! let mut transmitter = Ft8Transmitter::new(config)?;
//!
//! // Transmit a CQ call
//! let report = transmitter.transmit_cq("W1ABC", "FN42", 0.0).await?;
//! println!("Transmitted: {} in {:?}", report.message, report.duration);
//!
//! // Transmit a signal report
//! let report = transmitter.transmit_signal_report("K1DEF", "W1ABC", -12, 0.0).await?;
//! println!("Sent signal report: {}", report.message);
//! # Ok(())
//! # }
//! ```

#![deny(missing_docs)]

// Protocol abstraction layer (FT8/FT4/FT2)
pub mod protocol;

// A Priori (AP) decoding support
pub mod ap;
pub use ap::{ApContext, ApLevel, MyCallAp, QsoAp, QsoApProgress, RecentCallAp};

// Signal-domain acceptance metric for CRC-valid decodes (Workstream 2,
// decoder-true-positive-sensitivity plan, task W2.1). Computed and attached
// to `DecodedMessage::acceptance`; does not gate anything yet.
pub mod acceptance;
pub use acceptance::AcceptanceScore;

/// hb-243 Phase 1: baseband complex-mixer + decimator (isolated DSP block; not
/// yet wired into the decode path — correctness/cost validation only).
pub mod baseband;

/// Task W3.2 (decoder-true-positive-sensitivity plan, Workstream 3): fine
/// dt/df search on a per-candidate baseband slice (builds on [`baseband`]'s
/// `extract_candidate_baseband`). Standalone and unwired — Task W3.3 is the
/// planned first caller.
pub mod fine_sync;

// AP type 7 (a7) — template cross-correlation against decoded callsigns.
// Session 2 of hb-048; no production hook in this session.
pub mod a7;

// hb-057 V1: median-DT-per-callsign prior + lookup trait (Session 2).
pub mod dt_history;
pub use dt_history::{DtPrior, DtPriorLookup, InMemoryDtHistory};

// Parallel decode configuration
pub mod parallel;
pub use parallel::{BudgetTracker, DecodeConfig, Parallelism};

// Phase 2 "anytime decoder" plumbing: wall-clock decode budget (Task 8 of
// the decoder-speed-overhaul plan). Inert today — nothing consults it yet.
pub mod budget;
pub use budget::{DecodeBudget, DecodeBudgetReport};

// Cycle-level standalone decode API (PAN-176): one full FT8/FT4 cycle in,
// the station-equivalent decode set out, with no station dependency.
pub mod cycle;
pub use cycle::{decode_cycle, CycleDecoder};

// Core FT8 decoding modules
pub mod bp_trajectory_capture;
pub mod decoder;
// PAN-582: process-global BP and fallback-sweep counters read by the local
// `opt_profile` example. Not part of the stable API; never on in a station
// build.
#[cfg(feature = "decode-counters")]
#[doc(hidden)]
pub mod decode_counters;
pub mod ldpc;
// PAN-110: production's ft8_lib + native decode-set merge, shared by the
// coordinator and the research harness.
pub mod merge;
pub mod message;
#[cfg(feature = "neural_osd")]
pub mod neural_osd;
#[cfg(feature = "neural_osd")]
pub mod neural_osd_weights;
pub mod osd;
pub mod signal_processing;
pub mod sync;
pub mod syndrome;

// ft8_lib reference implementation (FFI)
pub mod ft8_lib_ffi;
pub use ft8_lib_ffi::{ft8lib_is_available, Ft8LibSeed, Ft8LibSeedSet};

// PAN-318: two-pass overlap execution plumbing shared by the live
// coordinator and the qualification tests. Internal application/research
// helper, doc-hidden, NOT part of the stable API (see the module's docs
// and tests/stable_api_guard.rs, which pins none of it).
#[doc(hidden)]
pub mod window_execution;

// Benchmark harness for decoder comparison
#[cfg(feature = "benchmark")]
pub mod benchmark;

// FT8 encoder and modulator: in every build (PAN-331), because the
// decoder's self-encode passes (A7 templates, cross-sequence A7, the GFSK
// subtraction reference) call them. Only the audio/PTT transmitter is
// feature-gated.
pub mod encoder;
pub mod modulator;
#[cfg(feature = "transmit")]
pub mod transmit;

// hb-216: runtime hardware-tier classifier.
pub mod tier_probe;

// hb-244: JS8Call-Improved soft combiner across repeated receptions.
// Module shipped in be8d67e; decoder wiring is opt-in via
// `Ft8Config::soft_combiner_enabled` (default OFF) pending hard-200
// measurement validation.
pub mod soft_combiner;
pub use soft_combiner::{
    CombineResult, CombinerKey, Mode as SoftCombinerMode, SoftCombiner, SoftCombinerConfig,
};

// JS8Call-Improved-style per-candidate adaptive frequency tracker. Module
// is wired into the decoder's fine-FFT path; gated OFF by default via
// `Ft8Config::per_candidate_freq_tracker_enabled`. Inspired by spec ref
// `research/specs/spec-js8call-per-candidate-frequency-tracker.md`
// (peer source GPL-3.0 not consulted).
pub mod freq_tracker;
pub use freq_tracker::{FreqTrackerConfig, FrequencyTracker};

// Protocol exports
pub use protocol::{ModulationType, Protocol, ProtocolParams};

// Core decoding exports
pub use decoder::{
    CrossSequenceSeed, Ft8Config, Ft8Decoder, LlrMetric, OsdInput, SyncCandidateRecord,
    WaterfallData,
};
pub use message::{ConfidenceFeatures, DecodedMessage, Ft8Message, MessageType};
pub use signal_processing::{FftProcessor, WindowFunction};
pub use sync::{SyncResult, TimeSync};

// Encoder and modulator exports (every build)
pub use encoder::{Ft8Encoder, Ft8EncodingConfig};
pub use modulator::{
    convert_samples, modulate_multi_tx, modulate_multi_tx_with_guard, AudioFormat, Ft8Modulator,
    ModulatorConfig, MultiTxItem, PulseShape, SampleType,
};
// Audio/PTT transmitter exports (`transmit` feature)
#[cfg(feature = "transmit")]
pub use transmit::{
    AudioConfig, BandLimits, FrequencyConfig, Ft8Transmitter, PowerConfig, PttConfig, PttMethod,
    SafetyConfig, TestReport, TransmissionConfig, TransmissionReport, TransmissionState,
    TransmissionStatistics,
};

use std::time::{Duration, SystemTime};
use thiserror::Error;

/// Sample rate for FT8 processing (12 kHz)
pub const SAMPLE_RATE: u32 = 12_000;

/// FT8 symbol duration in seconds
pub const SYMBOL_DURATION: f64 = 0.16;

/// FT8 message duration in seconds (79 symbols * 0.16s)
pub const MESSAGE_DURATION: f64 = 12.64;

/// Number of samples in an FT8 window
pub const WINDOW_SAMPLES: usize = (MESSAGE_DURATION * SAMPLE_RATE as f64) as usize;

/// FT8 bandwidth in Hz
pub const FT8_BANDWIDTH: f64 = 50.0;

/// Base frequency offset for FT8 (typically 1500 Hz)
pub const BASE_FREQUENCY: f64 = 1500.0;

/// Number of FT8 tones (8-FSK)
pub const NUM_TONES: usize = 8;

/// Number of symbols in FT8 transmission
pub const NUM_SYMBOLS: usize = 79;

/// Tone spacing in Hz
pub const TONE_SPACING: f64 = 6.25;

/// Result type for FT8 operations
pub type Ft8Result<T> = Result<T, Ft8Error>;

/// Errors that can occur during FT8 processing
#[derive(Error, Debug)]
pub enum Ft8Error {
    /// The configured sample rate is not the one the decoder runs at.
    #[error("Invalid sample rate: expected {expected}, got {actual}")]
    InvalidSampleRate {
        /// Sample rate the decoder requires, in Hz.
        expected: u32,
        /// Sample rate that was supplied, in Hz.
        actual: u32,
    },

    /// An audio window holds fewer samples than one full transmission needs
    /// (`ProtocolParams::total_samples`).
    #[error("Invalid window size: expected {expected}, got {actual}")]
    InvalidWindowSize {
        /// Minimum number of samples required.
        expected: usize,
        /// Number of samples supplied.
        actual: usize,
    },

    /// An FFT step failed; the string describes the failure.
    #[error("FFT processing error: {0}")]
    FftError(String),

    /// A signal-processing step failed; the string describes the failure.
    #[error("Signal processing error: {0}")]
    SignalProcessingError(String),

    /// A message could not be encoded, packed, decoded or unpacked; the
    /// string says why. Despite the name, this is also the encoder's error.
    /// Causes include message text, a callsign or an exchange field (signal
    /// report, transmitter count, class, section, state, RST, CQ modifier)
    /// that the protocol cannot represent; free text that is too long or has
    /// an unsupported character; a DXpedition frame whose Hounds are not
    /// standard callsigns or whose Fox cannot be hashed, and every call to
    /// the deprecated `Ft8Encoder::encode_dxpedition`; a payload or LDPC
    /// input of the wrong length; and a tier probe decoder pass that panicked.
    #[error("Message decoding error: {0}")]
    MessageDecodingError(String),

    /// Time synchronization failed; the string describes why.
    #[error("Time synchronization error: {0}")]
    SyncError(String),

    /// An encode, modulate, transmit or tier-probe operation was refused or
    /// failed; the string says why. In every build the causes include a
    /// modulator setting or multi-signal layout out of range (sample rate,
    /// base frequency, power level, Gaussian BT, signal separation), a
    /// caller-built protocol whose bits per symbol the encoder does not
    /// support, and a tier probe that cannot read its sample window or was
    /// built without the reference decoder. With the `transmit` feature they
    /// also include a refused transmission (emergency stop, safety monitor,
    /// power limit, band edge, invalid transmitter settings), a system clock
    /// that reads before the Unix epoch, a PTT serial port or GPIO pin that
    /// could not be opened or is not compiled in, a failed PTT key or unkey
    /// write, and an audio output device that could not be found or whose
    /// stream could not be built or started.
    #[error("Configuration error: {0}")]
    ConfigError(String),

    /// Fewer samples were available than the operation needs.
    #[error("Insufficient data: need {needed} samples, got {available}")]
    InsufficientData {
        /// Number of samples the operation needs.
        needed: usize,
        /// Number of samples that were available.
        available: usize,
    },

    /// An input buffer had the wrong length (for example symbols or LLRs).
    #[error("Invalid data size: expected {expected}, got {actual}")]
    InvalidDataSize {
        /// Length the operation requires.
        expected: usize,
        /// Length that was supplied.
        actual: usize,
    },
}

/// Performance metrics for FT8 decoding
#[derive(Debug, Clone)]
pub struct DecodingMetrics {
    /// Number of messages decoded in this window
    pub messages_decoded: usize,

    /// Processing time for this window
    pub processing_time: Duration,

    /// Average SNR of decoded messages
    pub average_snr: f32,

    /// Peak memory usage during decoding
    pub peak_memory_bytes: usize,

    /// Time synchronization quality (0.0 - 1.0)
    pub sync_quality: f32,

    /// Timestamp when decoding completed
    pub timestamp: SystemTime,
}

impl Default for DecodingMetrics {
    fn default() -> Self {
        Self {
            messages_decoded: 0,
            processing_time: Duration::ZERO,
            average_snr: 0.0,
            peak_memory_bytes: 0,
            sync_quality: 0.0,
            timestamp: SystemTime::now(),
        }
    }
}

/// Trait for custom message handlers
pub trait MessageHandler {
    /// Called when a new message is decoded
    fn on_message_decoded(&mut self, message: &DecodedMessage, metrics: &DecodingMetrics);

    /// Called when decoding window starts
    fn on_window_start(&mut self, timestamp: SystemTime);

    /// Called when decoding window completes
    fn on_window_complete(&mut self, metrics: &DecodingMetrics);
}

/// No-op message handler for testing
pub struct NullMessageHandler;

impl MessageHandler for NullMessageHandler {
    fn on_message_decoded(&mut self, _message: &DecodedMessage, _metrics: &DecodingMetrics) {}
    fn on_window_start(&mut self, _timestamp: SystemTime) {}
    fn on_window_complete(&mut self, _metrics: &DecodingMetrics) {}
}

#[cfg(test)]
#[path = "lib/tests/build_profile_checks_tests.rs"]
mod build_profile_checks_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_constants() {
        assert_eq!(SAMPLE_RATE, 12_000);
        assert_eq!(WINDOW_SAMPLES, 151_680); // 12.64s * 12kHz
        assert_eq!(NUM_TONES, 8);
        assert_eq!(TONE_SPACING, 6.25);
    }

    #[test]
    fn test_error_creation() {
        let error = Ft8Error::InvalidSampleRate {
            expected: 12000,
            actual: 48000,
        };
        assert!(error.to_string().contains("Invalid sample rate"));
    }

    #[test]
    fn test_metrics_default() {
        let metrics = DecodingMetrics::default();
        assert_eq!(metrics.messages_decoded, 0);
        assert_eq!(metrics.processing_time, Duration::ZERO);
    }
}
