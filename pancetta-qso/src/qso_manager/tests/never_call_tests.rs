//! PAN-565: the QSO manager's never-call backstop (AC5, AC7, AC11, AC12).
use super::*;
use pancetta_core::never_call::{shared, NeverCallList, SharedNeverCallList};
use pancetta_core::slot::SlotParity;
use pancetta_core::ResponseStep;

const US: &str = "K5ARH";
const FREQ: f64 = 1500.0;

fn manager_with(entries: &[&str]) -> (QsoManager, SharedNeverCallList) {
    let mut manager = QsoManager::new(QsoManagerConfig {
        our_callsign: US.into(),
        our_grid: Some("EM12".into()),
        ..QsoManagerConfig::default()
    });
    let list = shared(NeverCallList::from_entries(entries.iter().copied()));
    manager.set_never_call_source(list.clone());
    (manager, list)
}

fn sends_to(rx: &mut broadcast::Receiver<QsoEvent>, call: &str) -> usize {
    let mut n = 0;
    while let Ok(ev) = rx.try_recv() {
        if let QsoEvent::MessageToSend { message, .. } = &ev {
            if format!("{message:?}").contains(call) {
                n += 1;
            }
        }
    }
    n
}

async fn reply_to_caller(manager: &QsoManager, call: &str) -> Result<QsoId, QsoManagerError> {
    manager
        .respond_to_caller_with_outcome(
            call.into(),
            FREQ,
            Some(SlotParity::Even),
            ResponseStep::Report,
            Some(-10.0),
            None,
            None,
            false,
            None,
        )
        .await
        .map(|(id, _)| id)
}

async fn report_from(manager: &QsoManager, from: &str) {
    manager
        .process_message(
            MessageType::SignalReport {
                to_station: US.into(),
                from_station: from.into(),
                report: -12,
            },
            format!("{US} {from} -12"),
            FREQ,
            Some(-12.0),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn respond_to_cq_refuses_listed_call_for_every_initiation() {
    let (manager, _list) = manager_with(&["DL1ABC", "X9*"]);
    let mut rx = manager.subscribe();
    for call in ["DL1ABC", "DL1ABC/P", "X91AA"] {
        for initiated_by in [CallInitiation::Auto, CallInitiation::Manual] {
            let result = manager
                .respond_to_cq_with(
                    call.into(),
                    FREQ,
                    Some(SlotParity::Even),
                    initiated_by,
                    None,
                    false,
                    None,
                )
                .await;
            assert!(
                matches!(result, Err(QsoManagerError::NeverCall { .. })),
                "{call} {initiated_by:?} must be refused, got {result:?}"
            );
        }
    }
    // Hound engage opens through the same function.
    assert!(matches!(
        manager
            .engage_hound("DL1ABC", 2400.0, None, Some(SlotParity::Even))
            .await,
        Err(QsoManagerError::NeverCall { .. })
    ));
    let err = manager
        .respond_to_cq("X91AA".into(), FREQ, Some(SlotParity::Even))
        .await
        .unwrap_err();
    match err {
        QsoManagerError::NeverCall { callsign, entry } => {
            assert_eq!(callsign, "X91AA");
            assert_eq!(entry, "X9*");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(manager.get_active_qsos().await.is_empty());
    assert_eq!(sends_to(&mut rx, "DL1ABC") + sends_to(&mut rx, "X91AA"), 0);
    // An unlisted station still opens.
    assert!(manager
        .respond_to_cq("K1ABC".into(), FREQ, Some(SlotParity::Even))
        .await
        .is_ok());
}

#[tokio::test]
async fn respond_to_caller_refuses_listed_call() {
    let (manager, _list) = manager_with(&["DL1ABC"]);
    let mut rx = manager.subscribe();
    for call in ["DL1ABC", "<DL1ABC>", "dl1abc/p"] {
        let result = reply_to_caller(&manager, call).await;
        assert!(
            matches!(result, Err(QsoManagerError::NeverCall { .. })),
            "{call}: {result:?}"
        );
    }
    assert!(manager.get_active_qsos().await.is_empty());
    assert_eq!(sends_to(&mut rx, "DL1ABC"), 0);
}

#[tokio::test]
async fn listed_station_answering_our_cq_is_not_latched() {
    let (manager, _list) = manager_with(&["DL1ABC"]);
    let cq = manager
        .start_cq(FREQ, Some(SlotParity::Even), false, None)
        .await
        .unwrap();
    let mut rx = manager.subscribe();
    manager
        .process_message(
            MessageType::CqResponse {
                calling_station: US.into(),
                responding_station: "DL1ABC".into(),
                grid: Some("JO31".into()),
            },
            format!("{US} DL1ABC JO31"),
            FREQ,
            Some(-10.0),
        )
        .await
        .unwrap();
    report_from(&manager, "DL1ABC").await;
    let qso = manager.get_qso(cq).await.unwrap();
    assert!(
        matches!(qso.state, QsoState::CallingCq { .. }),
        "{:?}",
        qso.state
    );
    assert_eq!(qso.metadata.their_callsign, None);
    assert_eq!(sends_to(&mut rx, "DL1ABC"), 0);
}

#[tokio::test]
async fn unlisted_answer_after_a_listed_one_latches() {
    let (manager, _list) = manager_with(&["DL1ABC"]);
    let cq = manager
        .start_cq(FREQ, Some(SlotParity::Even), false, None)
        .await
        .unwrap();
    report_from(&manager, "DL1ABC").await;
    manager
        .process_message(
            MessageType::CqResponse {
                calling_station: US.into(),
                responding_station: "K1ABC".into(),
                grid: Some("FN42".into()),
            },
            format!("{US} K1ABC FN42"),
            FREQ,
            Some(-10.0),
        )
        .await
        .unwrap();
    let qso = manager.get_qso(cq).await.unwrap();
    assert!(
        !matches!(qso.state, QsoState::CallingCq { .. }),
        "{:?}",
        qso.state
    );
    assert_eq!(qso.metadata.their_callsign.as_deref(), Some("K1ABC"));
}

#[tokio::test]
async fn answered_contact_finishes_after_listing() {
    let (manager, list) = manager_with(&[]);
    let id = manager
        .respond_to_cq("DL1ABC".into(), FREQ, Some(SlotParity::Even))
        .await
        .unwrap();
    report_from(&manager, "DL1ABC").await;
    let qso = manager.get_qso(id).await.unwrap();
    assert!(qso.partner_has_answered(), "{:?}", qso.state_history);
    let before = qso.state.clone();

    list.write().unwrap().insert("DL1ABC").unwrap();
    manager.rearm_manual_calls_at(UtcTimestamp::now()).await;
    let qso = manager.get_qso(id).await.unwrap();
    assert!(!qso.state.is_terminal(), "answered contact was retired");
    assert_eq!(manager.never_call_refusal("DL1ABC").await, None);

    // The partner's next message still advances it.
    manager
        .process_message(
            MessageType::FinalConfirmation {
                to_station: US.into(),
                from_station: "DL1ABC".into(),
            },
            format!("{US} DL1ABC RR73"),
            FREQ,
            Some(-12.0),
        )
        .await
        .unwrap();
    let qso = manager.get_qso(id).await.unwrap();
    assert_ne!(qso.state, before, "the contact must keep advancing");
    assert!(!matches!(qso.state, QsoState::Failed { .. }));
}

#[tokio::test]
async fn manual_reply_to_answered_partner_is_allowed() {
    let (manager, list) = manager_with(&[]);
    manager
        .respond_to_cq("DL1ABC".into(), FREQ, Some(SlotParity::Even))
        .await
        .unwrap();
    report_from(&manager, "DL1ABC").await;
    list.write().unwrap().insert("DL1ABC").unwrap();
    assert!(reply_to_caller(&manager, "DL1ABC").await.is_ok());
    // A different listed station with no contact is still refused.
    list.write().unwrap().insert("X9*").unwrap();
    assert!(matches!(
        reply_to_caller(&manager, "X91AA").await,
        Err(QsoManagerError::NeverCall { .. })
    ));
}

#[tokio::test]
async fn rearm_retires_unanswered_listed_qso() {
    let (manager, list) = manager_with(&[]);
    let id = manager
        .respond_to_cq_manual("DL1ABC".into(), FREQ, Some(SlotParity::Even))
        .await
        .unwrap();
    let mut rx = manager.subscribe();
    list.write().unwrap().insert("DL1ABC").unwrap();
    manager.rearm_manual_calls_at(UtcTimestamp::now()).await;
    let mut failed = false;
    let mut resent = 0;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            QsoEvent::QsoFailed { qso_id, reason, .. } if qso_id == id => {
                assert_eq!(reason, QsoFailureReason::NeverCall);
                failed = true;
            }
            QsoEvent::MessageToSend { qso_id, .. } if qso_id == id => resent += 1,
            _ => {}
        }
    }
    assert!(failed, "the unanswered listed QSO must be retired");
    assert_eq!(resent, 0, "no further call goes out");
    assert!(manager.get_active_qsos().await.is_empty());
}

#[tokio::test]
async fn rearm_leaves_unlisted_qso_alone() {
    let (manager, _list) = manager_with(&["DL1ABC"]);
    let id = manager
        .respond_to_cq_manual("K1ABC".into(), FREQ, Some(SlotParity::Even))
        .await
        .unwrap();
    assert!(manager.retire_unanswered_never_call_qsos().await.is_empty());
    manager.rearm_manual_calls_at(UtcTimestamp::now()).await;
    let qso = manager.get_qso(id).await.unwrap();
    assert!(!qso.state.is_terminal());
}
