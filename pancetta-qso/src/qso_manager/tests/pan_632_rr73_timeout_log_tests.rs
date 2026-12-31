//! PAN-632: a CQ contact completes at the existing courtesy-73 deadline only
//! when an exact RR73 attempt aired and no later valid R-report was heard.
//! These tests distinguish a queued frame from a confirmed TX outcome.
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
async fn to_waiting_as(
    manager: &QsoManager,
    clock: &PinnedClock,
    manual: bool,
) -> (QsoId, UtcTimestamp) {
    let id = if manual {
        manager
            .start_cq_manual(FREQ, None, false, None, None)
            .await
            .unwrap()
    } else {
        manager.start_cq(FREQ, None, false, None).await.unwrap()
    };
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

async fn to_waiting(manager: &QsoManager, clock: &PinnedClock) -> (QsoId, UtcTimestamp) {
    to_waiting_as(manager, clock, false).await
}

/// A queued RR73 alone is not proof of transmission.
#[tokio::test]
async fn queued_rr73_wait_expires_unlogged() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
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
        "the unconfirmed contact was removed from the map"
    );
    let events = drain(&mut rx);
    assert_eq!(
        completions_for(&events, id),
        0,
        "a queued RR73 cannot log the contact"
    );
    assert_eq!(
        timeouts_for(&events, id),
        1,
        "exactly one QsoFailed(Timeout)"
    );
}

/// A repeat with no confirmed resend expires unlogged.
#[tokio::test]
async fn repeated_report_with_unconfirmed_resend_expires_unlogged() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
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
        "no RR73 aired for this wait"
    );
    assert_eq!(timeouts_for(&events, id), 1);
}

/// A late 73 after an unlogged retirement opens no new contact.
#[tokio::test]
async fn late_73_after_timeout_retirement_creates_nothing() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    drain(&mut rx);

    // The DX's courtesy 73 decodes after the timeout retirement.
    clock.set(t0 + SignedDuration::from_secs(60));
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
        !events.iter().any(|e| matches!(
            e,
            QsoEvent::MessageToSend { .. } | QsoEvent::StateChanged { .. }
        )),
        "the late 73 opened no new QSO and moved nothing: {events:?}"
    );
}

fn rr73_attempt(events: &[QsoEvent], id: QsoId) -> TxAttemptId {
    events
        .iter()
        .find_map(|event| match event {
            QsoEvent::MessageToSend {
                qso_id,
                message: MessageType::FinalConfirmation { .. },
                attempt_id: Some(attempt),
                ..
            } if *qso_id == id => Some(*attempt),
            _ => None,
        })
        .expect("RR73 attempt")
}

async fn air_rr73(manager: &QsoManager, id: QsoId, attempt: TxAttemptId, at: UtcTimestamp) {
    assert_eq!(
        manager
            .confirm_completion_aired(
                id,
                Some(attempt),
                "",
                &UnsentAttemptPayload {
                    frequency_hz: FREQ,
                    remote_binding: None
                },
                at
            )
            .await,
        CompletionAired::NotPending
    );
}

#[tokio::test]
async fn aired_rr73_without_73_completes_at_the_existing_deadline() {
    for (slot_ns, deadline_ms) in [
        (15_000_000_000, 45_000),
        (7_500_000_000, 22_500),
        (3_200_000_000, 9_600),
    ] {
        for manual in [false, true] {
            let clock = PinnedClock::new();
            let manager = self::manager(&clock);
            manager.active_slot_ns.store(slot_ns, Ordering::Relaxed);
            let mut rx = manager.subscribe();
            let (id, t0) = to_waiting_as(&manager, &clock, manual).await;
            let attempt = rr73_attempt(&drain(&mut rx), id);
            air_rr73(
                &manager,
                id,
                attempt,
                t0 + SignedDuration::from_millis(1_000),
            )
            .await;
            manager
                .check_timeouts_at(t0 + SignedDuration::from_millis(deadline_ms))
                .await;
            assert!(matches!(
                manager.get_qso(id).await.unwrap().state,
                QsoState::WaitingForConfirmation { .. }
            ));
            manager
                .check_timeouts_at(t0 + SignedDuration::from_millis(deadline_ms + 100))
                .await;
            assert!(matches!(
                manager.get_qso(id).await.unwrap().state,
                QsoState::Completed { .. }
            ));
            let events = drain(&mut rx);
            assert_eq!(completions_for(&events, id), 1);
            assert_eq!(timeouts_for(&events, id), 0);
        }
    }
}

#[tokio::test]
async fn later_r_report_vetoes_completion_even_at_the_resend_cap() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let first = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
    let mut start = t0;
    for repeat in 0..4 {
        let previous_start = start;
        clock.set(start + SignedDuration::from_secs(20));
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
        start = match manager.get_qso(id).await.unwrap().state {
            QsoState::WaitingForConfirmation { started_at, .. } => started_at,
            other => panic!("{other:?}"),
        };
        let emitted = drain(&mut rx);
        if repeat == 0 {
            let dropped = rr73_attempt(&emitted, id);
            manager
                .roll_back_replaced_attempt_at(id, "", None, Some(dropped), start)
                .await;
        }
        if repeat == 2 {
            let last = rr73_attempt(&emitted, id);
            air_rr73(&manager, id, last, start + SignedDuration::from_secs(1)).await;
        }
        if repeat == 3 {
            assert_eq!(
                start, previous_start,
                "the capped repeat leaves the deadline unchanged"
            );
            assert_eq!(
                final_confirmations_for(&emitted, id),
                0,
                "the capped repeat queues no RR73"
            );
        }
    }
    manager
        .check_timeouts_at(start + SignedDuration::from_millis(45_100))
        .await;
    let events = drain(&mut rx);
    assert_eq!(completions_for(&events, id), 0);
    assert_eq!(timeouts_for(&events, id), 1);

    // An earlier airing cannot complete after a repeat whose replacement drops.
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let first = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
    clock.set(t0 + SignedDuration::from_secs(20));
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
    let second = rr73_attempt(&drain(&mut rx), id);
    manager
        .roll_back_replaced_attempt_at(
            id,
            "",
            None,
            Some(second),
            t0 + SignedDuration::from_secs(20),
        )
        .await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(65_100))
        .await;
    let events = drain(&mut rx);
    assert_eq!(completions_for(&events, id), 0);
    assert_eq!(timeouts_for(&events, id), 1);
}

#[tokio::test]
async fn courtesy_73_and_watchdog_cannot_double_complete() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let attempt = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, attempt, t0 + SignedDuration::from_secs(1)).await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    clock.set(t0 + SignedDuration::from_secs(60));
    decode(
        &manager,
        MessageType::SeventyThree {
            to_station: OUR.into(),
            from_station: DX.into(),
        },
        -8.0,
    )
    .await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_secs(70))
        .await;
    air_rr73(&manager, id, attempt, t0 + SignedDuration::from_secs(1)).await;
    let events = drain(&mut rx);
    assert_eq!(completions_for(&events, id), 1);
    assert_eq!(timeouts_for(&events, id), 0);
    assert!(!events
        .iter()
        .any(|event| matches!(event, QsoEvent::MessageToSend { .. })));

    // A courtesy 73 decoded before the deadline uses the existing completion path.
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let attempt = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, attempt, t0 + SignedDuration::from_secs(1)).await;
    clock.set(t0 + SignedDuration::from_secs(30));
    decode(
        &manager,
        MessageType::SeventyThree {
            to_station: OUR.into(),
            from_station: DX.into(),
        },
        -8.0,
    )
    .await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_secs(60))
        .await;
    let events = drain(&mut rx);
    assert_eq!(completions_for(&events, id), 1);
    assert_eq!(timeouts_for(&events, id), 0);
    assert!(!events
        .iter()
        .any(|event| matches!(event, QsoEvent::MessageToSend { .. })));
}

#[tokio::test]
async fn unconfirmed_rr73_expires_unlogged() {
    for outcome in ["missing", "scheduled", "wrong", "unbound", "dropped"] {
        let clock = PinnedClock::new();
        let manager = self::manager(&clock);
        let mut rx = manager.subscribe();
        let (id, t0) = to_waiting(&manager, &clock).await;
        let attempt = rr73_attempt(&drain(&mut rx), id);
        match outcome {
            "scheduled" => {
                manager
                    .record_scheduled_tx_slot(id, attempt, t0 + SignedDuration::from_secs(15))
                    .await;
            }
            "wrong" => air_rr73(&manager, id, TxAttemptId(attempt.0 + 1000), t0).await,
            "unbound" => {
                assert_eq!(
                    manager
                        .confirm_completion_aired(
                            id,
                            None,
                            "",
                            &UnsentAttemptPayload {
                                frequency_hz: FREQ,
                                remote_binding: None
                            },
                            t0
                        )
                        .await,
                    CompletionAired::NotPending
                );
            }
            "dropped" => {
                manager
                    .roll_back_replaced_attempt_at(id, "", None, Some(attempt), t0)
                    .await;
            }
            _ => {}
        }
        manager
            .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
            .await;
        let events = drain(&mut rx);
        assert_eq!(completions_for(&events, id), 0, "{outcome}");
        assert_eq!(timeouts_for(&events, id), 1, "{outcome}");
        air_rr73(&manager, id, attempt, t0 + SignedDuration::from_secs(1)).await;
    }
}

#[tokio::test]
async fn timeout_uses_latest_airing_across_resends() {
    for newer_first in [false, true] {
        let clock = PinnedClock::new();
        let manager = self::manager(&clock);
        let mut rx = manager.subscribe();
        let (id, t0) = to_waiting(&manager, &clock).await;
        let first = rr73_attempt(&drain(&mut rx), id);
        clock.set(t0 + SignedDuration::from_secs(20));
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
        let second = rr73_attempt(&drain(&mut rx), id);
        if newer_first {
            air_rr73(&manager, id, second, t0 + SignedDuration::from_secs(21)).await;
            air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
        } else {
            air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
            air_rr73(&manager, id, second, t0 + SignedDuration::from_secs(21)).await;
        }
        manager
            .check_timeouts_at(t0 + SignedDuration::from_millis(65_100))
            .await;
        let events = drain(&mut rx);
        assert_eq!(completions_for(&events, id), 1, "newer_first={newer_first}");
        assert_eq!(timeouts_for(&events, id), 0);
    }
    // A queued operator re-send cannot erase proof that an earlier RR73 aired.
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let first = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
    manager.resend_last_tx(id).await.unwrap();
    assert_ne!(rr73_attempt(&drain(&mut rx), id), first);
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    assert_eq!(completions_for(&drain(&mut rx), id), 1);

    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let first = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
    manager.resend_last_tx(id).await.unwrap();
    let replacement = rr73_attempt(&drain(&mut rx), id);
    manager
        .roll_back_replaced_attempt_at(
            id,
            "",
            None,
            Some(replacement),
            t0 + SignedDuration::from_secs(2),
        )
        .await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    assert_eq!(completions_for(&drain(&mut rx), id), 1);
}

#[tokio::test]
async fn copies_and_nonpartner_reports_do_not_veto_timeout_completion() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let first = rr73_attempt(&drain(&mut rx), id);
    clock.set(t0 + SignedDuration::from_secs(2));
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
    clock.set(t0 + SignedDuration::from_secs(20));
    decode(
        &manager,
        MessageType::ReportAck {
            to_station: OUR.into(),
            from_station: "K9XYZ".into(),
            report: -12,
        },
        -7.0,
    )
    .await;
    decode(
        &manager,
        MessageType::ReportAck {
            to_station: "W1AW".into(),
            from_station: DX.into(),
            report: -12,
        },
        -7.0,
    )
    .await;
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    assert_eq!(completions_for(&drain(&mut rx), id), 1);
}

#[tokio::test]
async fn abandoned_or_expired_wait_cannot_reuse_air_evidence() {
    use pancetta_core::{slot::SlotParity, ResponseStep};
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting_as(&manager, &clock, true).await;
    let first = rr73_attempt(&drain(&mut rx), id);
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;
    clock.set(t0 + SignedDuration::from_secs(20));
    decode(
        &manager,
        MessageType::SignalReport {
            to_station: OUR.into(),
            from_station: DX.into(),
            report: -12,
        },
        -7.0,
    )
    .await;
    assert!(!matches!(
        manager.get_qso(id).await.unwrap().state,
        QsoState::WaitingForConfirmation { .. }
    ));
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
    let second_wait = match manager.get_qso(id).await.unwrap().state {
        QsoState::WaitingForConfirmation { started_at, .. } => started_at,
        other => panic!("{other:?}"),
    };
    manager
        .check_timeouts_at(second_wait + SignedDuration::from_millis(45_100))
        .await;
    let events = drain(&mut rx);
    assert_eq!(completions_for(&events, id), 0);
    assert_eq!(timeouts_for(&events, id), 1);
    air_rr73(&manager, id, first, t0 + SignedDuration::from_secs(1)).await;

    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (direct, outcome) = manager
        .respond_to_caller_with_outcome(
            DX.into(),
            FREQ,
            Some(SlotParity::Even),
            ResponseStep::Rr73,
            None,
            None,
            None,
            false,
            None,
        )
        .await
        .unwrap();
    let attempt = outcome.attempt_id().unwrap();
    let started = match manager.get_qso(direct).await.unwrap().state {
        QsoState::WaitingForConfirmation { started_at, .. } => started_at,
        other => panic!("{other:?}"),
    };
    drain(&mut rx);
    air_rr73(
        &manager,
        direct,
        attempt,
        started + SignedDuration::from_secs(1),
    )
    .await;
    manager
        .check_timeouts_at(started + SignedDuration::from_millis(45_100))
        .await;
    assert_eq!(completions_for(&drain(&mut rx), direct), 0);
}

#[tokio::test]
async fn aired_deferred_rr73_keeps_the_extended_deadline() {
    let clock = PinnedClock::new();
    let manager = self::manager(&clock);
    let mut rx = manager.subscribe();
    let (id, t0) = to_waiting(&manager, &clock).await;
    let attempt = rr73_attempt(&drain(&mut rx), id);
    manager
        .record_scheduled_tx_slot(id, attempt, t0 + SignedDuration::from_secs(30))
        .await;
    air_rr73(&manager, id, attempt, t0 + SignedDuration::from_secs(31)).await;
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(45_100))
        .await;
    assert!(matches!(
        manager.get_qso(id).await.unwrap().state,
        QsoState::WaitingForConfirmation { .. }
    ));
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(75_100))
        .await;
    assert_eq!(completions_for(&drain(&mut rx), id), 1);
}
