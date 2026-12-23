//! PAN-571: the quiet rule and the period flush.

use super::quiet::{select_period_lines, PeriodDecode};
use super::session_tests::{decode, front_end, lines};
use super::*;

fn plain(snr: i32) -> PeriodDecode {
    PeriodDecode {
        calling_us: false,
        needed: false,
        atno: false,
        priority_score: None,
        snr,
    }
}

#[test]
fn busy_period_prints_at_most_five_lines_caller_first() {
    let mut decodes: Vec<PeriodDecode> = (0..35).map(|i| plain(-20 + i % 10)).collect();
    decodes[3].needed = true;
    decodes[3].snr = -12;
    decodes[10].needed = true;
    decodes[10].snr = -7;
    decodes[20].calling_us = true;
    let sel = select_period_lines(&decodes, false);
    assert!(sel.lines.len() + usize::from(sel.summary.is_some()) <= 5);
    assert_eq!(sel.lines, vec![20, 10, 3]);
    assert_eq!(
        sel.summary.as_deref(),
        Some("35 decoded, 2 needed, 1 calling you. Type list to hear the rest.")
    );
}

#[test]
fn period_with_nothing_needed_prints_nothing() {
    let decodes: Vec<PeriodDecode> = (0..21).map(plain).collect();
    let sel = select_period_lines(&decodes, false);
    assert!(sel.lines.is_empty());
    assert!(sel.summary.is_none());
}

#[test]
fn more_than_four_callers_are_capped_with_a_summary() {
    let mut decodes: Vec<PeriodDecode> = (0..8).map(plain).collect();
    for d in decodes.iter_mut().take(6) {
        d.calling_us = true;
    }
    let sel = select_period_lines(&decodes, false);
    assert_eq!(sel.lines, vec![0, 1, 2, 3]);
    assert_eq!(
        sel.summary.as_deref(),
        Some("8 decoded, 0 needed, 6 calling you. Type list to hear the rest.")
    );
}

#[test]
fn all_mode_puts_callers_first_and_prints_no_summary() {
    let mut decodes: Vec<PeriodDecode> = (0..6).map(plain).collect();
    decodes[4].calling_us = true;
    let sel = select_period_lines(&decodes, true);
    assert_eq!(sel.lines, vec![4, 0, 1, 2, 3, 5]);
    assert!(sel.summary.is_none());
}

#[tokio::test]
async fn busy_period_through_the_front_end_prints_caller_first() {
    let (mut fe, _rx, _) = front_end().await;
    let t0 = Instant::now();
    for i in 0..35 {
        let call = format!("K{i}XYZ");
        let mut d = decode(&format!("CQ {call} EM12"), &call, -15);
        if i == 5 || i == 9 {
            d.needed = true;
        }
        if i == 20 {
            d.message = format!("K5ARH {call} FN31");
            d.is_directed_at_us = true;
        }
        fe.on_message(TuiMessage::DecodedMessage(d), t0).await;
    }
    fe.tick(t0 + FLUSH_GAP);
    let out = lines(fe);
    assert!(out.len() <= 5, "{out:?}");
    assert!(out[0].contains("calling you"), "{out:?}");
    assert!(out[0].starts_with("21. K5ARH K20XYZ"), "{out:?}");
    assert_eq!(
        out.last().unwrap(),
        "35 decoded, 2 needed, 1 calling you. Type list to hear the rest."
    );
}

#[tokio::test]
async fn flush_waits_for_a_quiet_gap_after_the_last_decode() {
    let (mut fe, _rx, _) = front_end().await;
    let t0 = Instant::now();
    let mut d = decode("CQ DL1ABC JO31", "DL1ABC", -7);
    d.needed = true;
    fe.on_message(TuiMessage::DecodedMessage(d.clone()), t0)
        .await;
    fe.tick(t0 + Duration::from_millis(999));
    assert!(fe.out.is_empty(), "no output before the gap");
    fe.tick(t0 + Duration::from_millis(1000));
    assert!(!fe.out.is_empty(), "flushed at the gap");

    // A trickle: a decode every 900 ms never leaves a 1000 ms gap, so the
    // period flushes 5000 ms after its first decode.
    let (mut fe, _rx, _) = front_end().await;
    for i in 0..7u64 {
        let at = t0 + Duration::from_millis(900 * i);
        let mut d = decode(&format!("CQ K{i}ABC EM12"), &format!("K{i}ABC"), -7);
        d.needed = true;
        fe.on_message(TuiMessage::DecodedMessage(d), at).await;
        fe.tick(at);
        if at < t0 + FLUSH_MAX {
            assert!(fe.out.is_empty(), "no flush at +{} ms", 900 * i);
        }
    }
    fe.tick(t0 + FLUSH_MAX);
    assert!(!fe.out.is_empty(), "the trickle flushed at +5000 ms");
}
