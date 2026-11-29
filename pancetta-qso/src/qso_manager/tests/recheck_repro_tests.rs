//! PAN-392: finding 2 is fixed and remains as a parity regression test.
//! Finding 1 remains a live repro for its sibling ticket. Both findings are
//! quoted verbatim from the merge commit
//! 14fabd4 (#589):
//!
//! 1. "A halt can skip a QSO with a pending close; its subsequent unsent
//!    report can reopen the QSO and allow it to transmit again."
//! 2. "Reverting a pending close does not recheck parity or capacity, so it
//!    can reactivate alongside an opposite-parity QSO and violate the shared
//!    TX parity invariant."
//!
use super::*;
use jiff::SignedDuration;
use pancetta_core::slot::SlotParity;
use pancetta_core::time::UtcTimestamp;
use pancetta_core::ResponseStep;

const OUR: &str = "K5ARH";
const FREQ: f64 = 1500.0;

fn plain_manager() -> QsoManager {
    QsoManager::new(QsoManagerConfig {
        our_callsign: OUR.into(),
        our_grid: Some("EM12".into()),
        ..QsoManagerConfig::default()
    })
}

async fn answer(
    manager: &QsoManager,
    call: &str,
    step: ResponseStep,
    parity: SlotParity,
) -> (QsoId, ManualCallOutcome) {
    manager
        .respond_to_caller_with_outcome(
            call.into(),
            FREQ,
            Some(parity),
            step,
            Some(-8.0),
            Some(-4),
            None,
            false,
            None,
        )
        .await
        .unwrap()
}

fn drain(rx: &mut broadcast::Receiver<QsoEvent>) -> Vec<QsoEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

/// Advance a fresh QSO to its closing 73 and hold the completion pending.
/// Returns (qso id, closing attempt id).
async fn pending_completion(
    manager: &QsoManager,
    call: &str,
    parity: SlotParity,
) -> (QsoId, TxAttemptId) {
    let (id, _) = answer(manager, call, ResponseStep::ReportAck, parity).await;
    let (_, advanced) = answer(manager, call, ResponseStep::SeventyThree, parity).await;
    let attempt = advanced
        .attempt_id()
        .expect("the 73 advance emitted a closing frame");
    assert!(matches!(
        manager.get_qso(id).await.unwrap().state,
        QsoState::Completed { .. }
    ));
    (id, attempt)
}

/// Recheck finding 2: while a completion is pending its QSO is terminal, so
/// it pins no TX side and takes no capacity slot. Another QSO opens on the
/// opposite side; the pending close must retire rather than reopen on the
/// opposite parity.
///
/// The `respond_to_caller_with_outcome` parity argument is the DX's slot
/// parity; our latched TX parity is its opposite. A gets an Even DX hint →
/// our Odd side; B gets an Odd DX hint → our Even side.
#[tokio::test]
async fn revert_refuses_to_reopen_alongside_an_opposite_parity_qso() {
    let manager = plain_manager();
    let (a, attempt) = pending_completion(&manager, "K9ZZ", SlotParity::Even).await;
    assert_eq!(
        manager.get_qso(a).await.unwrap().metadata.tx_parity,
        Some(SlotParity::Odd),
        "A latches the opposite of its DX's Even slot"
    );

    // A pending close is terminal: no active QSOs, no committed side, no
    // capacity consumed — exactly the snapshot the coordinator takes when it
    // admits a new open.
    assert_eq!(manager.active_qso_count().await, 0);
    assert_eq!(manager.current_tx_side().await, None);

    // The coordinator admits B on the OPPOSITE side (idle side → Admit).
    let (b, b_outcome) = answer(&manager, "W1AW", ResponseStep::ReportAck, SlotParity::Odd).await;
    assert!(b_outcome.emitted_frame(), "B opened and emitted");
    assert_eq!(
        manager.get_qso(b).await.unwrap().metadata.tx_parity,
        Some(SlotParity::Even)
    );
    assert_eq!(manager.current_tx_side().await, Some(SlotParity::Even));

    // A's closing 73 never airs; its unsent report retires the completion.
    let mut rx = manager.subscribe();
    drain(&mut rx);
    assert_eq!(
        manager
            .resolve_unsent_completion_at(a, Some(attempt), UtcTimestamp::now())
            .await,
        UnsentCompletion::Reverted(RevertedTo::Retired)
    );

    let pa = manager.get_qso(a).await.unwrap();
    let pb = manager.get_qso(b).await.unwrap();
    assert!(matches!(
        pa.state,
        QsoState::Failed {
            reason: QsoFailureReason::CloseNotAired,
            ..
        }
    ));
    assert!(pb.state.is_active());
    assert_eq!(manager.active_qso_count().await, 1);
    assert_eq!(manager.current_tx_side().await, Some(SlotParity::Even));
    let events = drain(&mut rx);
    assert!(!events
        .iter()
        .any(|event| matches!(event, QsoEvent::QsoCompleted { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(event, QsoEvent::StateChanged {
        qso_id, new_state: QsoState::Failed { reason: QsoFailureReason::CloseNotAired, .. }, ..
    } if *qso_id == a)));
    assert!(events
        .iter()
        .any(|event| matches!(event, QsoEvent::QsoFailed {
        qso_id, reason: QsoFailureReason::CloseNotAired, ..
    } if *qso_id == a)));
    assert!(!manager.qsos_by_callsign.read().await.contains_key("K9ZZ"));
}

/// Recheck finding 1: a halt's CancelAllQsos walks `get_active_qsos()` only
/// (pancetta/src/coordinator/qso.rs:6153), so a QSO holding a pending close
/// is skipped. The halt's abort of the closing frame then reports
/// `TxFrameNotSent`, whose revert reopens the QSO — and the next keep-call
/// rearm pass re-emits a transmission for it.
#[tokio::test]
async fn halt_skips_a_pending_close_whose_unsent_report_reopens_it_to_more_tx() {
    let manager = plain_manager();
    let mut rx = manager.subscribe();
    let (a, attempt) = pending_completion(&manager, "K9ZZ", SlotParity::Even).await;
    // An ordinary active QSO the halt CAN cancel.
    let (b, _) = answer(&manager, "W1AW", ResponseStep::ReportAck, SlotParity::Even).await;
    drain(&mut rx);

    // The tx_halt stop (PAN-251) runs CancelAllQsos, which cancels every
    // ACTIVE QSO — coordinator/qso.rs:6153-6166. `cancel_qso` REMOVES the
    // QSO from the map (qso_manager.rs:3429), so a cancelled QSO is gone.
    for (id, _) in manager.get_active_qsos().await {
        manager.cancel_qso(id).await.unwrap();
    }
    // B is cancelled (removed); A holds a pending close in Completed
    // (terminal) and is skipped: the halt cannot cancel it and nothing
    // drops its completion.
    assert!(
        manager.get_qso(b).await.is_err(),
        "the halt cancelled B outright"
    );
    assert!(matches!(
        manager.get_qso(a).await.unwrap().state,
        QsoState::Completed { .. }
    ));

    // The halt's abort reports the closing 73 as not sent; the QSO engine
    // reverts the completion (coordinator/qso.rs handle_tx_frame_not_sent).
    assert_eq!(
        manager
            .resolve_unsent_completion_at(a, Some(attempt), UtcTimestamp::now())
            .await,
        UnsentCompletion::Reverted(RevertedTo::Reopened)
    );
    assert!(
        manager.get_qso(a).await.unwrap().state.is_active(),
        "the halt's skipped QSO is active again"
    );

    // Once the halt lifts, the very next keep-call pass re-emits a
    // transmission for the reopened QSO.
    manager
        .rearm_manual_calls_at(UtcTimestamp::now() + SignedDuration::from_secs(16))
        .await;
    let events = drain(&mut rx);
    assert!(
        events.iter().any(|e| matches!(
            e,
            QsoEvent::MessageToSend { qso_id, message: MessageType::ReportAck { .. }, .. }
                if *qso_id == a
        )),
        "the reopened QSO transmits again after the halt lifted"
    );
}
