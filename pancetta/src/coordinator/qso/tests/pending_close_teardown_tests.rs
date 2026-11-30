//! PAN-391: teardown must prevent a pending close from reopening.
use super::respond_to_caller_admission_tests::pan76_station;
use crate::coordinator::{active_tx_qso_key, ApplicationCoordinator};
use crate::message_bus::{ComponentId, ComponentMessage, MessageType, QsoMessage};
use pancetta_core::slot::SlotParity;
use pancetta_core::time::UtcTimestamp;
use pancetta_core::ResponseStep;
use pancetta_qso::{
    QsoEvent, QsoFailureReason, QsoId, QsoManager, QsoState, TxAttemptId, UnsentAttemptPayload,
};
use std::time::{Duration, Instant};

async fn send(coordinator: &ApplicationCoordinator, from: ComponentId, message: QsoMessage) {
    coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            from,
            ComponentId::Qso,
            MessageType::QsoMessage(message),
            Instant::now(),
        ))
        .await
        .unwrap();
}

async fn answer(
    manager: &QsoManager,
    call: &str,
    step: ResponseStep,
) -> (QsoId, Option<TxAttemptId>) {
    let (id, outcome) = manager
        .respond_to_caller_with_outcome(
            call.into(),
            1500.0,
            Some(SlotParity::Even),
            step,
            Some(-8.0),
            Some(-4),
            None,
            false,
            None,
        )
        .await
        .unwrap();
    (id, outcome.attempt_id())
}

async fn pending_close(manager: &QsoManager) -> (QsoId, TxAttemptId) {
    let (id, _) = answer(manager, "K9ZZ", ResponseStep::ReportAck).await;
    let (_, attempt) = answer(manager, "K9ZZ", ResponseStep::SeventyThree).await;
    (id, attempt.unwrap())
}

async fn wait_state(manager: &QsoManager, id: QsoId, pred: impl Fn(&QsoState) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if manager
            .get_qso(id)
            .await
            .ok()
            .is_some_and(|q| pred(&q.state))
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_gone(manager: &QsoManager, id: QsoId) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if manager.get_qso(id).await.is_err() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn unsent(id: QsoId, attempt: TxAttemptId) -> QsoMessage {
    QsoMessage::TxFrameNotSent {
        qso_id: id.to_string(),
        message_text: String::new(),
        replaced: None,
        attempt_id: Some(attempt),
    }
}

#[tokio::test]
async fn halt_then_unsent_report_retires_the_pending_close() {
    let (coordinator, manager, _) = pan76_station().await;
    let (a, attempt) = pending_close(&manager).await;
    let (b, _) = answer(&manager, "W1AW", ResponseStep::ReportAck).await;
    send(&coordinator, ComponentId::Tui, QsoMessage::CancelAllQsos).await;
    assert!(wait_gone(&manager, b).await);
    let mut events = manager.subscribe();
    send(
        &coordinator,
        ComponentId::Ft8Transmitter,
        unsent(a, attempt),
    )
    .await;
    assert!(
        wait_state(&manager, a, |s| matches!(
            s,
            QsoState::Failed {
                reason: QsoFailureReason::CloseNotAired,
                ..
            }
        ))
        .await
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while coordinator
        .active_tx_qsos
        .read()
        .unwrap()
        .contains(&active_tx_qso_key(&a.to_string()))
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!coordinator
        .active_tx_qsos
        .read()
        .unwrap()
        .contains(&active_tx_qso_key(&a.to_string())));
    assert!(!std::iter::from_fn(|| events.try_recv().ok())
        .any(|e| matches!(e, QsoEvent::QsoCompleted { qso_id, .. } if qso_id == a)));
}

#[tokio::test]
async fn halt_then_aired_report_still_logs_the_pending_close() {
    let (coordinator, manager, _) = pan76_station().await;
    let (a, attempt) = pending_close(&manager).await;
    let mut events = manager.subscribe();
    send(&coordinator, ComponentId::Tui, QsoMessage::CancelAllQsos).await;
    send(
        &coordinator,
        ComponentId::Ft8Transmitter,
        QsoMessage::TxFrameSent {
            qso_id: a.to_string(),
            message_text: String::new(),
            aired: UnsentAttemptPayload {
                frequency_hz: 1500.0,
                remote_binding: None,
            },
            aired_at: UtcTimestamp::now(),
            attempt_id: Some(attempt),
        },
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut count = 0;
    while Instant::now() < deadline && count == 0 {
        while let Ok(e) = events.try_recv() {
            if matches!(e, QsoEvent::QsoCompleted { qso_id, .. } if qso_id == a) {
                count += 1;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(count, 1);
}

#[tokio::test]
async fn band_change_then_unsent_report_retires_the_pending_close() {
    let (coordinator, manager, _) = pan76_station().await;
    let (a, attempt) = pending_close(&manager).await;
    send(
        &coordinator,
        ComponentId::Autonomous,
        QsoMessage::BandChanged {
            previous_hz: 14_074_000,
            new_hz: 18_100_000,
        },
    )
    .await;
    // The handler must finish before the not-sent report is queued behind it.
    send(
        &coordinator,
        ComponentId::Ft8Transmitter,
        unsent(a, attempt),
    )
    .await;
    assert!(
        wait_state(&manager, a, |s| matches!(
            s,
            QsoState::Failed {
                reason: QsoFailureReason::CloseNotAired,
                ..
            }
        ))
        .await
    );
}

#[tokio::test]
async fn unsent_report_then_halt_still_cancels_the_reopened_qso() {
    let (coordinator, manager, _) = pan76_station().await;
    let (a, attempt) = pending_close(&manager).await;
    send(
        &coordinator,
        ComponentId::Ft8Transmitter,
        unsent(a, attempt),
    )
    .await;
    assert!(wait_state(&manager, a, |s| matches!(s, QsoState::SendingReport { .. })).await);
    send(&coordinator, ComponentId::Tui, QsoMessage::CancelAllQsos).await;
    assert!(wait_gone(&manager, a).await);
}
