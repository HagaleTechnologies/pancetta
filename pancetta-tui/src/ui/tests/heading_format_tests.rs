// PAN-577. Whole-degree headings, 0 to 359.
use super::*;

#[test]
fn heading_rounds_to_whole_degrees() {
    assert_eq!(format_heading(Some(38.8186)), Some("39\u{b0}".to_string()));
    // Halves round away from zero, not to even.
    assert_eq!(format_heading(Some(38.5)), Some("39\u{b0}".to_string()));
    assert_eq!(format_heading(Some(180.0)), Some("180\u{b0}".to_string()));
    assert_eq!(format_heading(Some(359.4)), Some("359\u{b0}".to_string()));
}

#[test]
fn heading_near_360_wraps_to_zero() {
    for b in [359.5, 359.8163, 360.0, 0.0, 0.4, -0.4] {
        assert_eq!(format_heading(Some(b)), Some("0\u{b0}".to_string()), "{b}");
    }
}

#[test]
fn heading_is_none_without_a_finite_bearing() {
    assert_eq!(format_heading(None), None);
    for b in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(format_heading(Some(b)), None, "{b}");
    }
}

#[test]
fn format_bearing_shares_the_heading_rule() {
    assert_eq!(format_bearing(None), "---");
    assert_eq!(format_bearing(Some(359.8)), "0\u{b0}");
}
