// PAN-566: the Band Activity filter model, independent of App.
use super::*;

#[test]
fn preset_cycle_order_and_labels() {
    let mut p = BandFilterPreset::default();
    assert_eq!(p, BandFilterPreset::All);
    let mut seen = Vec::new();
    for _ in 0..4 {
        p = p.next();
        seen.push((p, p.label(), p.status()));
    }
    assert_eq!(
        seen,
        vec![
            (
                BandFilterPreset::Needed,
                Some("needed"),
                "Band Activity filter: needed"
            ),
            (
                BandFilterPreset::NotWorked,
                Some("not worked"),
                "Band Activity filter: not worked on this band"
            ),
            (
                BandFilterPreset::CqOnly,
                Some("CQ only"),
                "Band Activity filter: CQ only"
            ),
            (BandFilterPreset::All, None, "Band Activity filter: off"),
        ]
    );
}

#[test]
fn cq_predicate_is_hunts() {
    assert!(is_cq_message("CQ DL1ABC JO31"));
    assert!(is_cq_message("  CQ DX JA1XYZ PM95"));
    assert!(is_cq_message("CQ7T K1ABC FN42"));
    assert!(!is_cq_message("K5TEST DL1ABC JO31"));
    assert!(!is_cq_message("DL1ABC K1ABC -10"));
    assert!(!is_cq_message(""));
}

#[test]
fn label_formats_preset_text_and_counts() {
    let mut f = BandFilter::default();
    assert_eq!(f.label(30, 30), None, "no filter, no label");

    f.preset = BandFilterPreset::Needed;
    assert_eq!(f.label(4, 30).as_deref(), Some("needed 4/30"));

    f.text = "DL".into();
    assert_eq!(f.label(1, 31).as_deref(), Some("needed \"DL\" 1/31"));

    f.preset = BandFilterPreset::All;
    assert_eq!(f.label(3, 31).as_deref(), Some("\"DL\" 3/31"));

    f.text = "Fed. Rep. of Germany".into();
    assert_eq!(f.label(2, 31).as_deref(), Some("\"Fed. Rep…\" 2/31"));

    f.text = "ABCDEFGH".into();
    assert_eq!(
        f.label(1, 2).as_deref(),
        Some("\"ABCDEFGH\" 1/2"),
        "exactly 8 characters takes no ellipsis"
    );

    f.text = "   ".into();
    assert_eq!(f.label(1, 2), None, "blank text is no filter");
}

#[test]
fn contains_ignores_ascii_case() {
    assert!(contains_ignore_ascii_case("DL1ABC", "dl"));
    assert!(contains_ignore_ascii_case(
        "Fed. Rep. of Germany",
        "GERMANY"
    ));
    assert!(contains_ignore_ascii_case("JO31", "jo3"));
    assert!(!contains_ignore_ascii_case("K1ABC", "dl"));
    assert!(!contains_ignore_ascii_case("DL", "DL1"));
    assert!(contains_ignore_ascii_case("anything", ""));
}

#[test]
fn text_is_capped_at_twenty() {
    let mut f = BandFilter::default();
    for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ".chars() {
        f.push_char(c);
    }
    assert_eq!(f.text.chars().count(), BAND_FILTER_TEXT_MAX);
    assert_eq!(f.text, "ABCDEFGHIJKLMNOPQRST");
    let mut g = BandFilter::default();
    assert!(!g.push_char('\n'), "control characters are refused");
    assert!(g.text.is_empty());
}
