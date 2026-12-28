//! PAN-573 (D5): the live `autonomous.cq_direction` goes through the shared
//! CQ modifier validator once per cycle, rides the self-CQ opening into the
//! `StartAutonomousQso` bus message, and an invalid value degrades to a
//! plain CQ with one Warn diagnostic instead of failing.
use super::{plan_slot_transmissions, resolve_cq_direction, start_autonomous_qso_message};
use crate::message_bus::{QsoMessage, TransmitRequestItem, TxOrigin};
use pancetta_core::slot::SlotParity;
use pancetta_core::TxPolicy;

fn opening(text: &str) -> (TransmitRequestItem, Option<SlotParity>) {
    (
        TransmitRequestItem {
            attempt_id: None,
            message_text: text.to_string(),
            frequency_offset: 900.0,
            qso_id: None,
            origin: TxOrigin::Local,
            remote_client_key_id: None,
        },
        Some(SlotParity::Even),
    )
}

#[test]
fn cq_direction_reaches_the_start_autonomous_qso_message() {
    let (modifier, warning) = resolve_cq_direction("DX");
    assert_eq!(modifier.as_deref(), Some("DX"));
    assert_eq!(warning, None);

    let items = vec![opening("CQ DX K5ARH EM10"), opening("VB7F K5ARH EM10")];
    let plan = plan_slot_transmissions(
        items,
        true,
        TxPolicy::Full,
        false,
        &[],
        true,
        Some(7),
        modifier,
    );
    assert_eq!(plan.qso_starts.len(), 2);
    let mut messages = plan
        .qso_starts
        .into_iter()
        .map(start_autonomous_qso_message);
    match messages.next().unwrap() {
        QsoMessage::StartAutonomousQso {
            callsign: None,
            cq_modifier,
            cq_attempt_id,
            ..
        } => {
            assert_eq!(cq_modifier.as_deref(), Some("DX"));
            assert_eq!(cq_attempt_id, Some(7));
        }
        other => panic!("expected the self-CQ opening, got {other:?}"),
    }
    match messages.next().unwrap() {
        QsoMessage::StartAutonomousQso {
            callsign: Some(dx),
            cq_modifier,
            ..
        } => {
            assert_eq!(dx, "VB7F");
            assert_eq!(cq_modifier, None, "a pounce never carries a modifier");
        }
        other => panic!("expected the pounce, got {other:?}"),
    }
}

#[test]
fn invalid_cq_direction_dispatches_plain_cq_with_a_warning() {
    let (modifier, warning) = resolve_cq_direction("TOOLONG");
    assert_eq!(modifier, None);
    assert_eq!(
        warning.as_deref(),
        Some(
            "cq_direction \"TOOLONG\" is not a CQ modifier (1 to 4 letters or exactly 3 digits); \
             calling plain CQ"
        )
    );
    let plan = plan_slot_transmissions(
        vec![opening("CQ K5ARH EM10")],
        true,
        TxPolicy::Full,
        false,
        &[],
        true,
        None,
        modifier,
    );
    match start_autonomous_qso_message(plan.qso_starts.into_iter().next().unwrap()) {
        QsoMessage::StartAutonomousQso { cq_modifier, .. } => assert_eq!(cq_modifier, None),
        other => panic!("expected StartAutonomousQso, got {other:?}"),
    }
    // An empty direction is a plain CQ with no warning.
    assert_eq!(resolve_cq_direction(""), (None, None));
}
