use super::*;
use std::sync::atomic::AtomicBool;

fn reasons() -> Vec<(QsoFailureReason, QsoEndedOutcome, &'static str)> {
    use QsoEndedOutcome as O;
    use QsoFailureReason as R;
    vec![
        (R::Timeout, O::TimedOut, "Timeout"),
        (R::SignalLost, O::Failed, "SignalLost"),
        (R::Duplicate, O::Failed, "Duplicate"),
        (R::InvalidCallsign, O::Failed, "InvalidCallsign"),
        (R::FrequencyConflict, O::Failed, "FrequencyConflict"),
        (R::UserCancelled, O::Aborted, "UserCancelled"),
        (R::Superseded, O::Aborted, "Superseded"),
        (R::StationQrt, O::Failed, "StationQrt"),
        (
            R::ProtocolError("detail".into()),
            O::Failed,
            "ProtocolError",
        ),
        (R::SupervisorRestart, O::Failed, "SupervisorRestart"),
        (
            R::ComponentCrash("detail".into()),
            O::Failed,
            "ComponentCrash",
        ),
        (
            R::MessageUnencodable("detail".into()),
            O::Failed,
            "MessageUnencodable",
        ),
        (R::ControlTransferred, O::Aborted, "ControlTransferred"),
        (R::CloseNotAired, O::Failed, "CloseNotAired"),
        (R::NeverCall, O::Failed, "NeverCall"),
    ]
}

#[test]
fn wire_outcome_maps_every_failure_reason() {
    for (reason, outcome, _) in reasons() {
        assert_eq!(wire_outcome(&reason), outcome);
    }
}

#[test]
fn failure_reason_name_is_the_variant_name() {
    for (reason, _, name) in reasons() {
        assert_eq!(failure_reason_name(&reason), name);
    }
}

#[test]
fn completed_change_carries_completed_and_null_reason() {
    let change = QsoEndedChange::completed("q1".into(), "K1DEF".into());
    assert_eq!(change.qso_id, "q1");
    assert_eq!(change.their_callsign, "K1DEF");
    assert_eq!(change.outcome, QsoEndedOutcome::Completed);
    assert_eq!(change.reason, None);
}

#[test]
fn failed_change_carries_mapped_outcome_and_reason_name() {
    for (reason, outcome, name) in reasons() {
        let change = QsoEndedChange::failed("q1".into(), "K1DEF".into(), &reason);
        assert_eq!(change.outcome, outcome);
        assert_eq!(change.reason.as_deref(), Some(name));
    }
}

#[tokio::test]
async fn send_emits_qso_ended_bus_message_when_feed_enabled() {
    let bus = MessageBus::new(8).unwrap();
    let (_, rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    send(
        &bus,
        &AtomicBool::new(true),
        QsoEndedChange::completed("q1".into(), "K1DEF".into()),
    )
    .await;
    let message = rx.try_recv().unwrap();
    assert_eq!(message.source, ComponentId::Qso);
    assert_eq!(message.destination, ComponentId::RemoteGateway);
    match message.message_type {
        MessageType::QsoEnded {
            qso_id,
            their_callsign,
            outcome,
            reason,
            at,
        } => {
            assert_eq!(qso_id, "q1");
            assert_eq!(their_callsign, "K1DEF");
            assert_eq!(outcome, QsoEndedOutcome::Completed);
            assert_eq!(reason, None);
            assert!(serde_json::to_value(at)
                .unwrap()
                .as_str()
                .unwrap()
                .ends_with('Z'));
        }
        other => panic!("unexpected message: {other:?}"),
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn no_message_when_display_feed_disabled() {
    let bus = MessageBus::new(8).unwrap();
    let (_, rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    send(
        &bus,
        &AtomicBool::new(false),
        QsoEndedChange::completed("q1".into(), "K1DEF".into()),
    )
    .await;
    assert!(rx.try_recv().is_err());
}
