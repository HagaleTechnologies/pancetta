#![forbid(unsafe_code)]
//! # pancetta-dsp
//!
//! The receive path's 48 kHz to 12 kHz anti-alias decimator (PAN-320).
//!
//! [`decimation::DecimationFilter`] is a streaming, unity-gain 31-tap FIR
//! low-pass that keeps one output per four inputs. The coordinator's DSP
//! worker (`pancetta/src/coordinator/dsp.rs`) uses it only when
//! `[audio] decimation_antialias_filter = true` and the capture rate is
//! exactly 48 kHz; otherwise it keeps every fourth sample.
//! `pancetta-research` uses the same filter and [`decimation::design_fir31_taps`]
//! for its decimation A/B report.

pub mod decimation;

/// Crate version, printed in `pancetta info`'s component list.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version() {
        assert!(!VERSION.is_empty());
    }
}
