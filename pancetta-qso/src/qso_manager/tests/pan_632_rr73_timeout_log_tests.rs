//! PAN-632 research probes: what the current engine does when the wait for
//! the DX's courtesy 73 expires after our RR73 went out.
//!
//! Scenario 1 of the ticket: our RR73 aired (here: it was queued, the harness
//! has no TX layer), the DX sends nothing further. Today the contact is
//! REMOVED as Failed { Timeout } and no QsoCompleted is ever emitted, so the
//! logbook never records a contact the DX certainly logged on receiving our
//! RR73.
//!
//! Scenario 3: the DX repeats its R-report after our RR73 (PAN-630 re-sends
//! RR73, refreshes the wait); once the refreshed wait expires the contact
//! still retires unlogged.
//!
//! Exactly-once probe: a late 73 decoded after a timeout retirement must
//! route to nothing (the QSO was removed; SeventyThree never opens a QSO).
use super::*;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const OUR: &str = "W5AU";
const DX: &str = "K1ABC";
const FREQ: f64 = 1500.0;
const FT8_SLOT_NS: i64 = 15_000_000_000;

#[derive(Clone)]
struct PinnedClock(Arc<std::sync::Mutex<UtcTimestamp>>);
impl PinnedClock {
    fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(
            pancetta_core::time::slot_grid_origin(),
        )))
    }
    fn now(&self) -> UtcTimestamp {
        *self.0.lock().unwrap()
    }
    fn advance_secs(&self, secs: i64) {
        *self.0.lock().unwrap() += SignedDuration::from_secs(secs);
    }
    fn set(&self, at: UtcTimestamp) {
        *self.0.lock().unwrap() = at;
    }
    fn source(&self) -> pancetta_core::time::UtcClock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

fn manager(clock: &PinnedClock) -> QsoManager {
    let manager = QsoManager::with_clock_for_test(
        QsoManagerConfig {
            our_callsign: OUR.into(),
            our_grid: Some("EM12".into()),
            ..Default::default()
        },
        clock.source(),
    );
    manager.active_slot_ns.store(FT8_SLOT_NS, Ordering::Relaxed);
    manager
}

fn drain(rx: &mut broadcast::Receiver<QsoEvent>) -> Vec<QsoEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

fn completions_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, QsoEvent::QsoCompleted { qso_id: id, .. } if *id == qso_id))
        .count()
}

fn timeouts_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                QsoEvent::QsoFailed {
                    qso_id: id,
                    reason: QsoFailureReason::Timeout,
                    ..
                } if *id == qso_id
            )
        })
        .count()
}

fn final_confirmations_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                QsoEvent::MessageToSend {
                    qso_id: id,
                    message: MessageType::FinalConfirmation { .. },
                    ..
                } if *id == qso_id
            )
        })
        .count()
}

async fn decode(manager: &QsoManager, message: MessageType, snr: f32) {
    let text = format!("{message:?}");
    manager
        .process_message(message, text, FREQ, Some(snr))
        .await
        .unwrap();
}

/// Drive one Auto CQ contact to `WaitingForConfirmation` (CQ → K1ABC answers
/// with FN31 → K1ABC's R-12 decoded 30 s later, RR73 queued). Returns (id, T0).
async fn to_waiting(manager: &QsoManager, clock: &PinnedClock) -> (QsoId, UtcTimestamp) {
    let id = manager.start_cq(FREQ, None, false, None).await.unwrap();
    clock.advance_secs(15);
    decode(
        manager,
        MessageType::CqResponse {
            calling_station: OUR.into(),
            responding_station: DX.into(),
            grid: Some("FN31".into()),
        },
        -9.0,
    )
    .await;
    clock.advance_secs(30);
    decode(
        manager,
        MessageType::ReportAck {
            to_station: OUR.into(),
            from_station: DX.into(),
            report: -12,
        },
        -7.0,
    )
    .await;
    let started_at = match manager.get_qso(id).await.unwrap().state {
        QsoState::WaitingForConfirmation {
            started_at,
            their_report,
            our_report,
            grid_square,
            ..
        } => {
            assert_eq!(their_report, -12, "their R-report latched");
            assert_eq!(our_report, -7, "our report computed from SNR");
            assert_eq!(
                grid_square.as_ref().map(|g| g.to_string()),
                Some("FN31".to_string()),
                "their grid latched for the eventual log record"
            );
            started_at
        }
        other => panic!("setup: expected WaitingForConfirmation, got {other:?}"),
    };
    (id, started_at)
}

/// Ticket scenario 1 as the engine behaves TODAY: the RR73 went out, no 73
/// ever arrives. The contact is removed as a timeout and NOTHING is logged —
/// the defect PAN-632 asks to fix.
#[tokio::test]
async fn scenario1_rr73_queued_wait_expires_retires_unlogged() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;

    // The setup itself queued the RR73.
    let setup = drain(&mut rx);
    assert!(
        final_confirmations_for(&setup, id) >= 1,
        "setup: the R-report queued an RR73"
    );

    // Three live FT8 slots after T0 the wait is over.
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;

    assert!(
        manager.get_qso(id).await.is_err(),
        "the contact was removed from the map"
    );
    let events = drain(&mut rx);
    assert_eq!(
        completions_for(&events, id),
        0,
        "PAN-632 premise holds: nothing was logged for a contact whose RR73 went out"
    );
    assert_eq!(timeouts_for(&events, id), 1, "exactly one QsoFailed(Timeout)");
}

/// Ticket scenario 3 as the engine behaves TODAY: the DX repeats its R-report
/// after our RR73. PAN-630 re-sends RR73 and refreshes the wait; after the
/// refreshed wait expires the contact still retires unlogged.
#[tokio::test]
async fn scenario3_repeat_resend_then_wait_expires_retires_unlogged() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    drain(&mut rx);

    // A repeat 20 s after T0 — past the one-slot same-decode guard, so
    // PAN-630 re-sends RR73 and refreshes started_at.
    manager
        .check_timeouts_at(t0 + SignedDuration::from_secs(5))
        .await;
    let repeat_at = t0 + SignedDuration::from_secs(20);
    clock.set(repeat_at);
    decode(
        &manager,
        MessageType::ReportAck {
            to_station: OUR.into(),
            from_station: DX.into(),
            report: -12,
        },
        -7.0,
    )
    .await;
    let after_repeat = drain(&mut rx);
    assert_eq!(
        final_confirmations_for(&after_repeat, id),
        1,
        "PAN-630: the repeat re-sent RR73"
    );
    let refreshed = match manager.get_qso(id).await.unwrap().state {
        QsoState::WaitingForConfirmation { started_at, .. } => started_at,
        other => panic!("expected WaitingForConfirmation after repeat, got {other:?}"),
    };
    assert_eq!(refreshed, repeat_at, "the wait restarted at the repeat");

    // The refreshed wait then expires with no 73.
    manager
        .check_timeouts_at(refreshed + SignedDuration::from_millis(45_100))
        .await;
    assert!(manager.get_qso(id).await.is_err());
    let events = drain(&mut rx);
    assert_eq!(
        completions_for(&events, id),
        0,
        "scenario 3 today: repeat after RR73 still ends unlogged"
    );
    assert_eq!(timeouts_for(&events, id), 1);
}

/// Exactly-once foundation for the new rule: a late 73 decoded AFTER a
/// timeout retirement finds no QSO, opens nothing and logs nothing.
#[tokio::test]
async fn late_73_after_timeout_retirement_creates_nothing() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    drain(&mut rx);

    // The DX's courtesy 73 decodes two slots late.
    clock.advance_secs(30);
    decode(
        &manager,
        MessageType::SeventyThree {
            to_station: OUR.into(),
            from_station: DX.into(),
        },
        -8.0,
    )
    .await;
    let events = drain(&mut rx);
    assert!(
        manager.get_qso(id).await.is_err(),
        "the retired contact stays gone"
    );
    assert_eq!(
        completions_for(&events, id),
        0,
        "the late 73 must not log a contact the timeout already handled"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, QsoEvent::MessageToSend { .. } | QsoEvent::StateChanged { .. })),
        "the late 73 opened no new QSO and moved nothing: {events:?}"
    );
}
