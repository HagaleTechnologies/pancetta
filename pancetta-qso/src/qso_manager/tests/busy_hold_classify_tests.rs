//! PAN-572: the directional busy rule and the busy-hold book.

use super::busy_hold::{classify_for_busy_hold, BusyHoldState, DxActivity};
use super::*;
use jiff::SignedDuration;

const OUR: &str = "W1ABC";

fn classify(message: MessageType, raw: &str) -> Vec<(String, DxActivity)> {
    let mut out = classify_for_busy_hold(&message, raw, OUR);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn text(raw: &str) -> MessageType {
    MessageType::NonStandard {
        text: raw.to_string(),
    }
}

fn busy(call: &str) -> (String, DxActivity) {
    (call.to_string(), DxActivity::Busy)
}

fn free(call: &str) -> (String, DxActivity) {
    (call.to_string(), DxActivity::Free)
}

#[test]
fn classifies_third_party_reports_closings_and_cqs() {
    // A report between two other stations marks both busy.
    assert_eq!(
        classify(text("K1AAA ZL1ABC -12"), "K1AAA ZL1ABC -12"),
        vec![busy("K1AAA"), busy("ZL1ABC")]
    );
    assert_eq!(
        classify(text("ZL1ABC K1AAA R-05"), "ZL1ABC K1AAA R-05"),
        vec![busy("K1AAA"), busy("ZL1ABC")]
    );
    // A closing frame frees only its sender.
    assert_eq!(
        classify(
            MessageType::FinalConfirmation {
                to_station: "K1AAA".into(),
                from_station: "ZL1ABC".into(),
            },
            "K1AAA ZL1ABC RR73"
        ),
        vec![free("ZL1ABC")]
    );
    assert_eq!(
        classify(text("ZL1ABC K1AAA 73"), "ZL1ABC K1AAA 73"),
        vec![free("K1AAA")]
    );
    assert_eq!(
        classify(text("K1AAA ZL1ABC RRR"), "K1AAA ZL1ABC RRR"),
        vec![free("ZL1ABC")]
    );
    assert_eq!(
        classify(text("K1AAA ZL1ABC RR"), "K1AAA ZL1ABC RR"),
        vec![free("ZL1ABC")]
    );
    // A CQ frees the CQer, plain or directed; our own CQ marks nothing.
    assert_eq!(
        classify(
            MessageType::Cq {
                callsign: "ZL1ABC".into(),
                grid: Some("RE78".into()),
                modifier: None
            },
            "CQ ZL1ABC RE78"
        ),
        vec![free("ZL1ABC")]
    );
    assert_eq!(
        classify(
            MessageType::Cq {
                callsign: "ZL1ABC".into(),
                grid: Some("RE78".into()),
                modifier: None
            },
            "CQ DX ZL1ABC RE78"
        ),
        vec![free("ZL1ABC")]
    );
    assert!(classify(
        MessageType::Cq {
            callsign: OUR.into(),
            grid: Some("FN42".into()),
            modifier: None
        },
        "CQ W1ABC FN42"
    )
    .is_empty());
    // Neutral: grids, lines to or from us, four-token lines.
    for raw in [
        "K1AAA ZL1ABC FN42",
        "ZL1ABC W1ABC -12",
        "W1ABC ZL1ABC -12",
        "W1ABC ZL1ABC RR73",
        "K1AAA RR73; K2BBB <KH7Z> -12",
        "TNX 73 GL",
        "",
    ] {
        assert!(
            classify(text(raw), raw).is_empty(),
            "expected neutral: {raw:?}"
        );
    }
}

fn t0() -> pancetta_core::time::UtcTimestamp {
    pancetta_core::time::slot_grid_origin()
}

fn secs(n: i64) -> SignedDuration {
    SignedDuration::from_secs(n)
}

#[test]
fn book_tie_holds_and_newer_free_releases() {
    let mut book = BusyHoldState::default();
    book.record("ZL1ABC", "20M", DxActivity::Busy, t0());
    assert!(book.is_busy("ZL1ABC", "20M", t0() + secs(1)));
    // Same-instant tie: holding is the remove-only choice.
    book.record("ZL1ABC", "20M", DxActivity::Free, t0());
    assert!(book.is_busy("ZL1ABC", "20M", t0() + secs(1)));
    // A strictly newer free releases.
    book.record("ZL1ABC", "20M", DxActivity::Free, t0() + secs(2));
    assert!(!book.is_busy("ZL1ABC", "20M", t0() + secs(3)));
    // A newer busy holds again.
    book.record("ZL1ABC", "20M", DxActivity::Busy, t0() + secs(4));
    assert!(book.is_busy("ZL1ABC", "20M", t0() + secs(5)));
    // An unknown station is never busy.
    assert!(!book.is_busy("JA1XYZ", "20M", t0() + secs(5)));
}

#[test]
fn book_matches_compound_calls() {
    let mut book = BusyHoldState::default();
    book.record("ZL1ABC/P", "20M", DxActivity::Busy, t0());
    assert!(book.is_busy("ZL1ABC", "20M", t0() + secs(1)));
    // A free under the base call releases the compound busy mark.
    book.record("ZL1ABC", "20M", DxActivity::Free, t0() + secs(2));
    assert!(!book.is_busy("ZL1ABC", "20M", t0() + secs(3)));
    assert!(!book.is_busy("ZL1ABC/P", "20M", t0() + secs(3)));
    book.forget("ZL1ABC");
    assert!(book.marks.is_empty());
}

#[test]
fn book_ignores_other_band_marks() {
    let mut book = BusyHoldState::default();
    book.record("ZL1ABC", "20M", DxActivity::Busy, t0());
    assert!(!book.is_busy("ZL1ABC", "40M", t0() + secs(1)));
    // Recording on another band replaces the old band's mark.
    book.record("ZL1ABC", "40M", DxActivity::Free, t0() + secs(2));
    assert!(!book.is_busy("ZL1ABC", "20M", t0() + secs(3)));
    assert_eq!(book.marks.len(), 1);
    assert_eq!(book.marks["ZL1ABC"].band, "40M");
    assert_eq!(book.marks["ZL1ABC"].last_busy_at, None);
}

#[test]
fn book_prunes_old_marks() {
    let mut book = BusyHoldState::default();
    book.record("ZL1ABC", "20M", DxActivity::Busy, t0());
    assert!(book.is_busy("ZL1ABC", "20M", t0() + secs(89)));
    assert!(!book.is_busy("ZL1ABC", "20M", t0() + secs(90)));
    book.prune(t0() + secs(89));
    assert_eq!(book.marks.len(), 1);
    book.prune(t0() + secs(90));
    assert!(book.marks.is_empty());
    // Recording prunes too.
    book.record("ZL1ABC", "20M", DxActivity::Busy, t0());
    book.record("K1AAA", "20M", DxActivity::Busy, t0() + secs(120));
    assert_eq!(book.marks.len(), 1);
    assert!(book.marks.contains_key("K1AAA"));
}
