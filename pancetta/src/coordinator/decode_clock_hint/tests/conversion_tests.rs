use super::*;

fn decode(call: Option<&str>, dt: f64) -> DecodedMessage {
    let mut message = pancetta_ft8::Ft8Message::default();
    message.from_callsign = call.map(str::to_owned);
    DecodedMessage::new(message, -10.0, 1.0, 1500.0, dt)
}

#[test]
fn native_decode_converts_by_the_ft8_start() {
    let mut d = decode(Some("K1ABC"), 1.6);
    d.stamp_decode_origin(0);
    assert!((wsjtx_scale_dt_s(&d) - 1.1).abs() < 1e-9);
}

#[test]
fn ft8lib_decode_converts_by_start_and_one_symbol() {
    let d = decode(Some("K1ABC"), 1.76);
    assert!((wsjtx_scale_dt_s(&d) - 1.1).abs() < 1e-9);
}

#[test]
fn cross_sequence_a7_decodes_are_not_recorded() {
    let mut d = decode(Some("K1ABC"), 1.76);
    d.via_cross_sequence_a7 = true;
    assert_eq!(station_key(&d), None);
}

#[test]
fn unattributable_decodes_are_not_recorded() {
    assert_eq!(station_key(&decode(None, 1.76)), None);
    assert_eq!(station_key(&decode(Some("<...>"), 1.76)), None);
    let mut hint = DecodeClockHint::default();
    hint.observe_window(
        WindowContext {
            dial_hz: 14_074_000,
            protocol: Protocol::Ft8,
            audio_input_generation: 0,
            clock_epoch: 0,
        },
        &[decode(Some("K1ABC"), f64::NAN)],
        Instant::now(),
    );
    assert!(hint.stations.is_empty());
}

#[test]
fn resolved_hash_callsign_counts_as_its_station() {
    assert_eq!(
        station_key(&decode(Some("<K5ARH>"), 1.76)),
        Some("K5ARH".to_owned())
    );
}
