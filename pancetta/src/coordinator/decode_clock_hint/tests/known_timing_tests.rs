use super::*;
use crate::coordinator::wsjtx_dt::FT8_TX_START_S;
use pancetta_ft8::{Ft8Config, Ft8Decoder, Ft8Encoder, Ft8Modulator};

fn receive_window(clock_error_s: f64) -> Vec<f32> {
    let calls = [
        "CQ K1ABC FN42",
        "CQ W2DEF FN31",
        "CQ N3GHI FM19",
        "CQ K4JKL EM73",
        "CQ W5MNO EM12",
        "CQ N6PQR DM13",
        "CQ K7STU DN31",
        "CQ W8VWX EN81",
    ];
    let mut window = vec![0.0_f32; 162_000];
    let mut encoder = Ft8Encoder::new();
    let mut modulator = Ft8Modulator::new_default().unwrap();
    let start = ((super::super::WINDOW_LEAD_SECS + FT8_TX_START_S + clock_error_s) * 12_000.0)
        .round() as usize;
    for (i, text) in calls.iter().enumerate() {
        let symbols = encoder.encode_message(text, None).unwrap();
        let audio = modulator
            .modulate_symbols(&symbols, -1000.0 + 300.0 * i as f64)
            .unwrap();
        for (dst, sample) in window[start..].iter_mut().zip(audio) {
            *dst += sample / 8.0;
        }
    }
    window
}

fn estimate(clock_error_s: f64, backend: u8) -> Option<ClockHintEstimate> {
    let window = receive_window(clock_error_s);
    let mut decoder = Ft8Decoder::new(Ft8Config::default()).unwrap();
    let native = if backend == 1 {
        Vec::new()
    } else {
        decoder.decode_window(&window).unwrap()
    };
    let reference = if pancetta_ft8::ft8lib_is_available() {
        decoder.decode_window_ft8lib_with_context(&window, Protocol::Ft8)
    } else {
        Vec::new()
    };
    let mut messages = match backend {
        1 => reference,
        2 => native,
        _ => pancetta_ft8::merge::merge_ft8lib_first(reference, native).messages,
    };
    for message in &mut messages {
        message.time_offset -= super::super::WINDOW_LEAD_SECS;
    }
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    hint.observe_window(
        WindowContext {
            dial_hz: 14_074_000,
            protocol: Protocol::Ft8,
            audio_input_generation: 0,
            clock_epoch: 0,
        },
        &messages,
        now,
    );
    hint.evaluate(now)
}

#[test]
fn fast_clock_reads_fast_through_both_decoders() {
    let merged = estimate(1.1, 0).expect("eight stations decoded");
    assert!((merged.offset_s - 1.1).abs() < 0.1);
    assert_eq!(
        pancetta_tui::readiness::decode_clock_hint_label(
            &super::super::readiness::tui_decode_clock_hint(merged)
        ),
        "⚠ CLOCK FAST OR AUDIO DELAY ~1.1s"
    );
    let native = estimate(1.1, 2).expect("eight native stations decoded");
    assert!((native.offset_s - 1.1).abs() < 0.1);
    if pancetta_ft8::ft8lib_is_available() {
        let reference = estimate(1.1, 1).expect("eight reference stations decoded");
        assert!((reference.offset_s - 1.1).abs() < 0.1);
    }
}
#[test]
fn slow_clock_reads_slow_through_both_decoders() {
    let merged = estimate(-0.9, 0).expect("eight stations decoded");
    assert!((merged.offset_s + 0.9).abs() < 0.1);
    assert_eq!(
        pancetta_tui::readiness::decode_clock_hint_label(
            &super::super::readiness::tui_decode_clock_hint(merged)
        ),
        "⚠ CLOCK SLOW ~0.9s"
    );
    let native = estimate(-0.9, 2).expect("eight native stations decoded");
    assert!((native.offset_s + 0.9).abs() < 0.1);
    if pancetta_ft8::ft8lib_is_available() {
        let reference = estimate(-0.9, 1).expect("eight reference stations decoded");
        assert!((reference.offset_s + 0.9).abs() < 0.1);
    }
}
#[test]
fn punctual_band_stays_quiet() {
    assert!(estimate(0.0, 0).is_none());
}
