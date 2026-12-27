//! # pancetta-audio
//!
//! Real-time audio I/O via cpal for the Pancetta station.
//!
//! This crate captures audio from the system sound card and pushes raw
//! samples to the DSP pipeline via a lock-free ring buffer.
//!
//! ## Data Flow
//! hardware audio device -> **pancetta-audio** -> coordinator DSP worker (raw f32 samples)
//!
//! ## Key Types
//! - [`AudioManager`] -- top-level audio I/O lifecycle manager
//! - [`AudioManagerConfig`] -- configuration for sample rate, buffer size, device selection
//! - [`AudioCommand`] -- messages sent to the audio manager (start, stop, device change)
//! - [`AudioMessage`] -- messages emitted by the audio manager (samples, stats, errors)
//!
//! ## Crate Relationships
//! - Receives from: system audio hardware (via `cpal`)
//! - Sends to: `pancetta` coordinator (DSP worker)

#![allow(missing_docs)] // TODO: documentation pass pending — see CONTRIBUTING.md
#![deny(unsafe_op_in_unsafe_fn)]

pub mod converter;
pub mod device;
pub mod error;
pub mod latency;
pub mod manager;
pub mod ringbuffer_comm;
pub mod stream;

pub use converter::*;
pub use device::*;
pub use error::*;
pub use latency::*;
pub use manager::{
    AudioCommand, AudioManager, AudioManagerConfig, AudioManagerStats, AudioMessage, OutputMark,
    QueuedOutput,
};
pub use ringbuffer_comm::*;
pub use stream::*;
