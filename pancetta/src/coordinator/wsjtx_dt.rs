//! PAN-656: translate internal boundary-relative DT to WSJT-X FT8 DT.
//! Native decodes carry confidence telemetry; ft8_lib decodes do not. A7 is
//! native even without telemetry. A future native path that skips stamping
//! would read one 0.16 s symbol low in these outputs.
use pancetta_ft8::{DecodedMessage, Protocol};

pub(crate) const FT8_TX_START_S: f64 = 0.5;
pub(crate) const FT8_SYMBOL_PERIOD_S: f64 = 0.16;

pub(crate) fn is_ft8lib_origin(decode: &DecodedMessage) -> bool {
    decode.confidence_features.is_none() && !decode.via_cross_sequence_a7
}

pub(crate) fn wsjtx_scale_dt_s(decode: &DecodedMessage, protocol: Protocol) -> f64 {
    match protocol {
        Protocol::Ft8 => {
            decode.time_offset
                - FT8_TX_START_S
                - if is_ft8lib_origin(decode) {
                    FT8_SYMBOL_PERIOD_S
                } else {
                    0.0
                }
        }
        _ => decode.time_offset,
    }
}

#[cfg(test)]
#[path = "wsjtx_dt/tests/conversion_tests.rs"]
mod conversion_tests;
#[cfg(test)]
#[path = "wsjtx_dt/tests/known_timing_tests.rs"]
mod known_timing_tests;
#[cfg(test)]
#[path = "wsjtx_dt/tests/output_sites_guard_tests.rs"]
mod output_sites_guard_tests;

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use pancetta_ft8::{Ft8Config, Ft8Decoder, Ft8Encoder, Ft8Modulator, BASE_FREQUENCY};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Backend {
        Native,
        Ft8Lib,
    }

    pub(crate) fn synthesized_ft8_window(text: &str, hz: f64, boundary_dt_s: f64) -> Vec<f32> {
        let symbols = Ft8Encoder::new().encode_message(text, None).unwrap();
        let audio = Ft8Modulator::new_default()
            .unwrap()
            .modulate_symbols(&symbols, hz - BASE_FREQUENCY)
            .unwrap();
        let mut window = vec![0.0; 162_000];
        let start = ((super::super::WINDOW_LEAD_SECS + boundary_dt_s) * 12_000.0).round() as usize;
        for (dst, sample) in window[start..].iter_mut().zip(audio) {
            *dst = sample;
        }
        window
    }

    pub(crate) fn backend_decodes(window: &[f32]) -> Vec<(Backend, DecodedMessage)> {
        let mut decoder = Ft8Decoder::new(Ft8Config::default()).unwrap();
        let mut result: Vec<_> = decoder
            .decode_window(window)
            .unwrap()
            .into_iter()
            .map(|d| (Backend::Native, d))
            .collect();
        if pancetta_ft8::ft8lib_is_available() {
            result.extend(
                decoder
                    .decode_window_ft8lib_with_context(window, Protocol::Ft8)
                    .into_iter()
                    .map(|d| (Backend::Ft8Lib, d)),
            );
        }
        for (_, decode) in &mut result {
            decode.time_offset -= super::super::WINDOW_LEAD_SECS;
        }
        result
    }
}
