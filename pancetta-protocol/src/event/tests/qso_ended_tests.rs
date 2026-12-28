use super::*;
use crate::ServerFrame;
use std::collections::BTreeSet;

fn sample(outcome: QsoEndedOutcome, reason: Option<&str>) -> ServerEvent {
    ServerEvent::QsoEnded {
        qso_id: "q1".into(),
        their_callsign: "K1DEF".into(),
        outcome,
        reason: reason.map(str::to_owned),
        at: UtcTimestamp::from_ymd_hms(2026, 12, 28, 15, 2, 1).unwrap(),
    }
}

#[test]
fn qso_ended_has_exactly_the_v1_5_member_keys() {
    let expected: BTreeSet<_> =
        ["event", "qsoId", "theirCallsign", "outcome", "reason", "at"].into();
    for outcome in [
        QsoEndedOutcome::Completed,
        QsoEndedOutcome::Aborted,
        QsoEndedOutcome::Failed,
        QsoEndedOutcome::TimedOut,
    ] {
        let value = serde_json::to_value(sample(outcome, None)).unwrap();
        assert_eq!(
            value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            expected
        );
        assert_eq!(value["event"], "qsoEnded");
        assert_eq!(value["qsoId"], "q1");
        assert_eq!(value["theirCallsign"], "K1DEF");
        let at = value["at"].as_str().unwrap();
        assert!(at.ends_with('Z'));
        assert!(at.parse::<UtcTimestamp>().is_ok());
    }
}

#[test]
fn qso_ended_outcome_wire_values() {
    for (outcome, wire) in [
        (QsoEndedOutcome::Completed, "completed"),
        (QsoEndedOutcome::Aborted, "aborted"),
        (QsoEndedOutcome::Failed, "failed"),
        (QsoEndedOutcome::TimedOut, "timedOut"),
    ] {
        assert_eq!(serde_json::to_value(outcome).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<QsoEndedOutcome>(serde_json::json!(wire)).unwrap(),
            outcome
        );
    }
}

#[test]
fn qso_ended_reason_is_null_or_string_and_absent_reads_none() {
    let mut null = serde_json::to_value(sample(QsoEndedOutcome::Completed, None)).unwrap();
    assert!(null["reason"].is_null());
    let some =
        serde_json::to_value(sample(QsoEndedOutcome::Failed, Some("ProtocolError"))).unwrap();
    assert_eq!(some["reason"], "ProtocolError");
    null.as_object_mut().unwrap().remove("reason");
    assert!(matches!(
        serde_json::from_value::<ServerEvent>(null).unwrap(),
        ServerEvent::QsoEnded { reason: None, .. }
    ));
}

#[test]
fn qso_ended_frame_round_trips() {
    let frame = ServerFrame::event(sample(QsoEndedOutcome::TimedOut, Some("Timeout")));
    let value = serde_json::to_value(&frame).unwrap();
    assert_eq!(value["frame"], "event");
    assert_eq!(value["event"]["event"], "qsoEnded");
    assert_eq!(serde_json::from_value::<ServerFrame>(value).unwrap(), frame);
}
