use super::*;
use pancetta_ft8::Ft8Message;
fn decode(dt: f64) -> DecodedMessage {
    DecodedMessage::new(Ft8Message::default(), -10.0, 1.0, 1500.0, dt)
}
#[test]
fn ft8_native_decode_subtracts_the_ft8_start() {
    let mut d = decode(0.5);
    d.stamp_decode_origin(0);
    assert!(!is_ft8lib_origin(&d));
    assert!((wsjtx_scale_dt_s(&d, Protocol::Ft8) - 0.0).abs() < 1e-9);
    d.time_offset = -0.3;
    assert!((wsjtx_scale_dt_s(&d, Protocol::Ft8) + 0.8).abs() < 1e-9);
}
#[test]
fn ft8_ft8lib_decode_subtracts_start_and_one_symbol() {
    let d = decode(0.66);
    assert!(is_ft8lib_origin(&d));
    assert!(wsjtx_scale_dt_s(&d, Protocol::Ft8).abs() < 1e-9);
}
#[test]
fn ft8_cross_sequence_a7_decode_converts_as_native() {
    let mut d = decode(0.5);
    d.via_cross_sequence_a7 = true;
    assert!(!is_ft8lib_origin(&d));
    assert!(wsjtx_scale_dt_s(&d, Protocol::Ft8).abs() < 1e-9);
}
#[test]
fn ft4_dt_is_unchanged() {
    for origin in 0..3 {
        let mut d = decode(0.2);
        if origin == 1 {
            d.stamp_decode_origin(0);
        }
        if origin == 2 {
            d.via_cross_sequence_a7 = true;
        }
        assert_eq!(wsjtx_scale_dt_s(&d, Protocol::Ft4), 0.2);
    }
}
