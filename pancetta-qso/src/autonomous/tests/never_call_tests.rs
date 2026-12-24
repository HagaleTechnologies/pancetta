//! PAN-565: the autonomous pounce skips never-call stations (AC1, AC2, AC3,
//! AC13).
use super::*;
use pancetta_core::never_call::{shared, NeverCallList};

fn cq(callsign: &str, grid: &str) -> DecodedMessageInfo {
    DecodedMessageInfo {
        callsign: Some(callsign.to_string()),
        frequency_hz: 1500.0,
        snr: -10,
        message_text: format!("CQ {callsign} {grid}"),
        slot_parity: None,
        confidence: None,
        time_offset_s: None,
        decode_origin: None,
        captured_dial_hz: None,
    }
}

/// Every call is `Atno`; `VP8PJ` scores lower than the rest, so with two
/// CQs the other call is the best candidate.
struct AtnoEvaluator;
impl DxEvaluator for AtnoEvaluator {
    fn evaluate_cq(&self, call: &str, _: Option<&str>, _: i8, _: f64) -> f64 {
        if call == "VP8PJ" {
            0.571
        } else {
            0.721
        }
    }
    fn evaluate_cq_tiered(&self, _: &str, _: Option<&str>, _: i8, _: f64) -> Option<TieredScore> {
        Some(TieredScore {
            tier: PriorityTier::Atno,
            secondary: 0.5,
        })
    }
}

/// A tier-pounce operator (`Atno`) with `never_call` injected before the
/// decodes are fed.
fn operator(never_call: &[&str], pinned: &[&str], cqs: &[(&str, &str)]) -> AutonomousOperator {
    let mut config = AutonomousConfig::default();
    config.enabled = true;
    config.slot_parity = SlotParityConfig::Even;
    config.max_concurrent_qsos = 3;
    config.listen_cycle.initial_interval = 100;
    config.pounce_min_tier = Some(PriorityTier::Atno);
    let mut op = AutonomousOperator::new(config, "W1ABC".into(), Some("FN42".into()));
    op.set_never_call_source(shared(NeverCallList::from_entries(
        never_call.iter().copied(),
    )));
    for call in pinned {
        op.pin_watchlist(call);
    }
    let messages: Vec<_> = cqs.iter().map(|(c, g)| cq(c, g)).collect();
    op.feed_decoded_messages_at(
        &messages,
        &AtnoEvaluator,
        UtcTimestamp::from_parts(0, 0).unwrap(),
    );
    op
}

fn pounced_on(actions: &[OperatorAction], call: &str) -> bool {
    actions.iter().any(|a| {
        matches!(a, OperatorAction::Transmit { message_text, .. } if message_text.starts_with(call))
    })
}

fn never_call_skip(op: &mut AutonomousOperator, call: &str) -> Option<String> {
    op.take_skip_log().into_iter().find_map(|r| match r.reason {
        SkipReason::NeverCall { entry } if r.callsign.as_deref() == Some(call) => Some(entry),
        _ => None,
    })
}

#[test]
fn never_call_skips_the_best_candidate_and_records_why() {
    // Before: an empty list pounces on DL1ABC.
    let mut baseline = operator(&[], &[], &[("DL1ABC", "JO31")]);
    assert!(pounced_on(&baseline.decide_at(0), "DL1ABC"));

    let mut op = operator(&["DL1ABC"], &[], &[("DL1ABC", "JO31")]);
    let actions = op.decide_at(0);
    assert!(!pounced_on(&actions, "DL1ABC"), "{actions:?}");
    assert_eq!(
        op.skip_log,
        vec![CqSkipRecord {
            callsign: Some("DL1ABC".into()),
            reason: SkipReason::NeverCall {
                entry: "DL1ABC".into()
            },
        }]
    );
}

#[test]
fn next_best_candidate_is_called_instead() {
    let mut op = operator(&["DL1ABC"], &[], &[("DL1ABC", "JO31"), ("VP8PJ", "GD18")]);
    let actions = op.decide_at(0);
    assert!(!pounced_on(&actions, "DL1ABC"));
    assert!(pounced_on(&actions, "VP8PJ"), "{actions:?}");
    assert_eq!(
        never_call_skip(&mut op, "DL1ABC").as_deref(),
        Some("DL1ABC")
    );
}

#[test]
fn base_call_entry_covers_portable_suffix() {
    let mut op = operator(&["DL1ABC"], &[], &[("DL1ABC/P", "JO31")]);
    assert!(!pounced_on(&op.decide_at(0), "DL1ABC/P"));
    assert_eq!(
        never_call_skip(&mut op, "DL1ABC/P").as_deref(),
        Some("DL1ABC")
    );
}

#[test]
fn prefix_entry_skips_x91aa() {
    let mut op = operator(&["X9*"], &[], &[("X91AA", "AA00")]);
    assert!(!pounced_on(&op.decide_at(0), "X91AA"));
    assert_eq!(never_call_skip(&mut op, "X91AA").as_deref(), Some("X9*"));
}

#[test]
fn pinned_listed_station_alerts_but_is_not_called() {
    let mut op = operator(&["DL1ABC"], &["DL1ABC"], &[("DL1ABC", "JO31")]);
    // The watchlist keeps the pinned station (alerts never transmit) ...
    assert!(op.watchlist_callsigns().contains(&"DL1ABC".to_string()));
    // ... but never-call wins.
    assert!(!pounced_on(&op.decide_at(0), "DL1ABC"));
    assert!(never_call_skip(&mut op, "DL1ABC").is_some());
}
