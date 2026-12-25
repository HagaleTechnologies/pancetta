//! PAN-582: the per-window production pass composition.

use std::path::Path;

use pancetta_ft8::{Ft8Config, Ft8Decoder, Protocol, SAMPLE_RATE};

use super::super::cost::InstructionsState;
use super::*;

fn read_fixture(name: &str) -> Vec<f32> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/wav")
        .join(name);
    super::super::corpus::load_wav(&path).expect("fixture wav")
}

fn unavailable_instructions() -> InstructionsState {
    InstructionsState::Unavailable {
        reason: "test".to_string(),
    }
}

/// The reference config the collector used before PAN-533 (and still
/// uses without `--station-preset`).
fn reference_config() -> Ft8Config {
    Ft8Config {
        protocol: Protocol::Ft8,
        ..Ft8Config::default()
    }
}

#[test]
fn fixture_window_matches_hand_composition() {
    let samples = read_fixture("basicft8/live_now.wav");
    let mut native = Ft8Decoder::new(Ft8Config {
        protocol: Protocol::Ft8,
        ..Ft8Config::default()
    })
    .expect("decoder");
    // The collector's per-window function...
    let record = decode_one_window(
        &mut native,
        &reference_config(),
        Mode::Prod,
        "basicft8/live_now.wav",
        &samples,
        0,
        &unavailable_instructions(),
    );
    // ...equals a hand-written run_overlapped_passes + merge +
    // drop_unresolved_hash_twins sequence at the unlimited budget.
    let hand = hand_composition(&mut native, Protocol::Ft8, &samples);
    assert_eq!(record.delivered.len(), hand.len());
    for (got, want) in record.delivered.iter().zip(hand.iter()) {
        assert_eq!(got.text, want.text);
        assert_eq!(got.snr_db, want.snr_db);
        assert_eq!(got.freq_hz, want.freq_hz);
        assert_eq!(got.dt_s, want.dt_s);
    }
    // Production-path sanity: live_now delivers a dense set.
    assert!(
        record.delivered.len() > 20,
        "{} delivered",
        record.delivered.len()
    );
    // Costs were recorded.
    assert!(record.wall_ms > 0.0);
    assert!(!record.cpu_ms.is_nan());
    assert_eq!(record.budget_exhausted, false);
    assert!(record.passes_run >= 1);
}

/// The hand-written composition the collector must match: the raw
/// production pass, then merge, then the twin drop.
fn hand_composition(
    native: &mut Ft8Decoder,
    protocol: Protocol,
    samples: &[f32],
) -> Vec<DecodeEntry> {
    let reference_decoder = Ft8Decoder::new(Ft8Config {
        protocol,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let pass = production_pass(
        Some(reference_decoder),
        native,
        protocol,
        Mode::Prod,
        samples,
        pancetta_ft8::DecodeBudget::unlimited(),
    );
    let merged = pancetta_ft8::merge::merge_ft8lib_first(pass.reference, pass.native);
    let (delivered, _dropped) =
        pancetta_ft8::merge::drop_unresolved_hash_twins(merged.messages, protocol);
    delivered.iter().map(DecodeEntry::of).collect()
}

#[test]
fn native_mode_skips_the_reference_pass() {
    let samples = read_fixture("basicft8/live_now.wav");
    let mut native = Ft8Decoder::new(Ft8Config {
        protocol: Protocol::Ft8,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let record = decode_one_window(
        &mut native,
        &reference_config(),
        Mode::Native,
        "basicft8/live_now.wav",
        &samples,
        0,
        &unavailable_instructions(),
    );
    assert!(record.reference.is_empty());
    assert!(!record.native.is_empty());
    assert_eq!(record.delivered.len(), record.native.len());
}

#[test]
fn budgeted_window_records_exhaustion() {
    let samples = read_fixture("jtdx/190227_155815.wav");
    let mut native = Ft8Decoder::new(Ft8Config {
        protocol: Protocol::Ft8,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let record = decode_one_window(
        &mut native,
        &reference_config(),
        Mode::Prod,
        "jtdx/190227_155815.wav",
        &samples,
        250,
        &unavailable_instructions(),
    );
    // A 250 ms budget on this busy fixture exhausts the budget, and the
    // report says so.
    assert!(
        record.budget_exhausted,
        "250 ms must exhaust on this window"
    );
    assert!(record.delivered.len() < 25);
}

#[test]
fn ft4_synthetic_slot_is_delivered() {
    use pancetta_ft8::{Ft8Encoder, Ft8Modulator, ProtocolParams, PulseShape, BASE_FREQUENCY};
    fn encode_ft4(text: &str) -> Vec<u8> {
        let mut encoder = Ft8Encoder::with_protocol(ProtocolParams::ft4());
        encoder
            .encode_message_protocol(text, None)
            .unwrap_or_else(|e| panic!("FT4-encode {text}: {e}"))
    }
    fn modulate_ft4(symbols: &[u8], frequency_offset: f64) -> Vec<f32> {
        let params = ProtocolParams::ft4();
        let mut modulator = Ft8Modulator::with_pulse_shape(
            SAMPLE_RATE,
            BASE_FREQUENCY,
            0.5,
            PulseShape::Rectangular,
        )
        .unwrap();
        let mut audio = modulator
            .modulate_symbols_protocol(symbols, frequency_offset, &params)
            .unwrap();
        // One FT4 cycle: 7.5 s * 12 kHz.
        audio.resize(90_000, 0.0);
        audio
    }
    let audio = modulate_ft4(&encode_ft4("CQ W1ABC FN42"), 0.0);
    let mut native = Ft8Decoder::new(Ft8Config {
        protocol: Protocol::Ft4,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let record = decode_one_window(
        &mut native,
        &Ft8Config {
            protocol: Protocol::Ft4,
            ..Ft8Config::default()
        },
        Mode::Prod,
        "synthetic-ft4.wav",
        &audio,
        0,
        &unavailable_instructions(),
    );
    assert!(
        record.delivered.iter().any(|e| e.text == "CQ W1ABC FN42"),
        "delivered: {:?}",
        record
            .delivered
            .iter()
            .map(|e| e.text.clone())
            .collect::<Vec<_>>()
    );
    // The production FT4 window is 84,000 samples; the slot (90,000) is
    // truncated when decoded through the production geometry, and the
    // decode still lands.
    let mut native2 = Ft8Decoder::new(Ft8Config {
        protocol: Protocol::Ft4,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let record2 = decode_one_window(
        &mut native2,
        &Ft8Config {
            protocol: Protocol::Ft4,
            ..Ft8Config::default()
        },
        Mode::Prod,
        "synthetic-ft4.wav",
        &audio[..84_000],
        0,
        &unavailable_instructions(),
    );
    assert!(record2.delivered.iter().any(|e| e.text == "CQ W1ABC FN42"));
}

#[test]
fn measured_window_takes_a_prebuilt_reference_decoder() {
    // The reference decoder is built before measure_window starts the
    // timers and anchors the deadline (the station reuses a long-lived
    // one), and building it there changes no decode.
    let samples = read_fixture("generated/ft8_cq.wav");
    let build = || {
        Ft8Decoder::new(Ft8Config {
            protocol: Protocol::Ft8,
            ..Ft8Config::default()
        })
        .expect("decoder")
    };
    let reference_decoder = build();
    let mut native = build();
    let measured = measure_window(
        Some(reference_decoder),
        &mut native,
        Protocol::Ft8,
        Mode::Prod,
        "generated/ft8_cq.wav",
        &samples,
        0,
        &unavailable_instructions(),
    );
    let mut native2 = build();
    let whole = decode_one_window(
        &mut native2,
        &reference_config(),
        Mode::Prod,
        "generated/ft8_cq.wav",
        &samples,
        0,
        &unavailable_instructions(),
    );
    assert!(!measured.delivered.is_empty());
    assert!(!measured.reference.is_empty());
    assert_eq!(measured.delivered.len(), whole.delivered.len());
    for (got, want) in measured.delivered.iter().zip(whole.delivered.iter()) {
        assert_eq!(got.text, want.text);
        assert_eq!(got.snr_db, want.snr_db);
        assert_eq!(got.freq_hz, want.freq_hz);
    }
    assert!(!measured.cpu_ms.is_nan());
}
