use super::test_support::{backend_decodes, synthesized_ft8_window, Backend};
use super::*;
fn assert_timing(boundary: f64, expected: f64) {
    let window = synthesized_ft8_window("CQ DL1ABC JO31", 1450.0, boundary);
    let decodes = backend_decodes(&window);
    for backend in [Backend::Native, Backend::Ft8Lib] {
        if backend == Backend::Ft8Lib && !pancetta_ft8::ft8lib_is_available() {
            continue;
        }
        let d = &decodes
            .iter()
            .find(|(b, d)| *b == backend && d.text == "CQ DL1ABC JO31")
            .unwrap_or_else(|| panic!("missing {backend:?}"))
            .1;
        assert_eq!(is_ft8lib_origin(d), backend == Backend::Ft8Lib);
        assert!(
            (wsjtx_scale_dt_s(d, Protocol::Ft8) - expected).abs() <= 0.1,
            "{backend:?}: {}",
            d.time_offset
        );
    }
}
#[test]
fn punctual_station_reads_zero_on_both_backends() {
    assert_timing(0.5, 0.0);
}
#[test]
fn late_station_keeps_its_lateness_on_both_backends() {
    assert_timing(0.8, 0.3);
}
#[test]
fn boundary_station_reads_minus_half_a_second_on_both_backends() {
    assert_timing(0.0, -0.5);
}
