//! PAN-631 and PAN-673: the wait after RR73 covers a deferred send and its answer.
//!
//! `WaitingForConfirmation` starts when the partner's R-report is decoded.
//! The 73 is on the air two slots later and decoded near the end of that
//! slot, so it arrives about two slots after the state started. The wait is
//! `confirmation_timeout_slots` (3) slots of the live mode, compared in
//! milliseconds, and the timeout check runs on a 5 s ticker.
//!
//! PAN-684: an operator re-send of the RR73 during the wait (the resend key
//! or Space) takes over the tracked attempt, so the wait is measured from the
//! replacement's scheduled slot and its start does not move.
use super::*;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::Ordering;

const OUR: &str = "W5AU";
const DX: &str = "K1ABC";
const FREQ: f64 = 1500.0;

const FT8_SLOT_NS: i64 = 15_000_000_000;
const FT4_SLOT_NS: i64 = 7_500_000_000;
const FT2_SLOT_NS: i64 = 3_200_000_000;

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

/// A manager on `clock` with the live slot length set to `slot_ns`.
fn manager(clock: &PinnedClock, slot_ns: i64) -> QsoManager {
    let manager = QsoManager::with_clock_for_test(
        QsoManagerConfig {
            our_callsign: OUR.into(),
            our_grid: Some("EM12".into()),
            ..Default::default()
        },
        clock.source(),
    );
    manager.active_slot_ns.store(slot_ns, Ordering::Relaxed);
    manager
}

fn drain(rx: &mut broadcast::Receiver<QsoEvent>) -> Vec<QsoEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

fn sends_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, QsoEvent::MessageToSend { qso_id: id, .. } if *id == qso_id))
        .count()
}

fn completions_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, QsoEvent::QsoCompleted { qso_id: id, .. } if *id == qso_id))
        .count()
}

fn failures_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, QsoEvent::QsoFailed { qso_id: id, .. } if *id == qso_id))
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

async fn decode(manager: &QsoManager, message: MessageType, snr: f32) {
    let text = format!("{message:?}");
    manager
        .process_message(message, text, FREQ, Some(snr))
        .await
        .unwrap();
}

/// Drive one Auto CQ contact to `WaitingForConfirmation`: CQ, K1ABC answers
/// with FN31 15 s later, and its R-12 is decoded 30 s after that. Returns
/// the contact's id and T0, the instant the R-report was decoded (the
/// state's `started_at`). The first RR73 is drained with the setup events.
async fn to_waiting_for_confirmation(
    manager: &QsoManager,
    clock: &PinnedClock,
    rx: &mut broadcast::Receiver<QsoEvent>,
) -> (QsoId, UtcTimestamp, TxAttemptId) {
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
    let setup = drain(rx);
    let started_at = match manager.get_qso(id).await.unwrap().state {
        QsoState::WaitingForConfirmation { started_at, .. } => started_at,
        other => panic!("setup: expected WaitingForConfirmation, got {other:?}"),
    };
    assert_eq!(started_at, clock.now(), "setup: T0 is the R-report decode");
    assert!(
        sends_for(&setup, id) > 0,
        "setup: the R-report sends the first RR73"
    );
    let attempt = setup
        .iter()
        .rev()
        .find_map(|event| match event {
            QsoEvent::MessageToSend {
                qso_id,
                message: MessageType::FinalConfirmation { .. },
                attempt_id: Some(attempt),
                ..
            } if *qso_id == id => Some(*attempt),
            _ => None,
        })
        .expect("RR73 attempt");
    (id, started_at, attempt)
}

/// Ticket scenario 1. The R-report was decoded at T0 and the RR73 went out
/// in the next slot. The 73 is decoded 31, 32 or 36 s after T0, that is
/// 1, 2 or 6 s later in its slot than the R-report was in its own. Whatever
/// the 5 s ticker's phase, the contact is still open when the 73 is decoded
/// and completes exactly once.
#[tokio::test]
async fn a_73_decoded_up_to_six_seconds_late_completes_once_in_every_ticker_phase() {
    for decode_after_ms in [31_000_i64, 32_000, 36_000] {
        for phase_ms in (0..5_000_i64).step_by(250) {
            let clock = PinnedClock::new();
            let manager = manager(&clock, FT8_SLOT_NS);
            let mut rx = manager.subscribe();
            let (id, t0, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
            let decode_at = t0 + SignedDuration::from_millis(decode_after_ms);

            // The ticker runs at T0 + phase + 5 s·k for every tick up to the
            // decode.
            let mut tick = t0 + SignedDuration::from_millis(phase_ms);
            while tick <= decode_at {
                manager.check_timeouts_at(tick).await;
                tick += SignedDuration::from_secs(5);
            }

            clock.set(decode_at);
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
            assert_eq!(
                (completions_for(&events, id), failures_for(&events, id)),
                (1, 0),
                "73 at T0+{decode_after_ms} ms, ticker phase {phase_ms} ms: \
                 (QsoCompleted, QsoFailed) for the contact"
            );
        }
    }
}

/// Ticket scenario 2, in every mode. An unanswered RR73 is open for exactly
/// three slots of the live mode after T0 and retires just past it, as a
/// timeout, without transmitting again.
#[tokio::test]
async fn an_unanswered_rr73_retires_after_three_slots_of_the_live_mode() {
    for (mode, slot_ns, wait_ms) in [
        ("FT8", FT8_SLOT_NS, 45_000_i64),
        ("FT4", FT4_SLOT_NS, 22_500),
        ("FT2", FT2_SLOT_NS, 9_600),
    ] {
        let clock = PinnedClock::new();
        let manager = manager(&clock, slot_ns);
        let mut rx = manager.subscribe();
        let (id, t0, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;

        manager
            .check_timeouts_at(t0 + SignedDuration::from_millis(wait_ms))
            .await;
        assert!(
            matches!(
                manager.get_qso(id).await.map(|p| p.state),
                Ok(QsoState::WaitingForConfirmation { .. })
            ),
            "{mode}: still waiting at exactly T0+{wait_ms} ms"
        );

        manager
            .check_timeouts_at(t0 + SignedDuration::from_millis(wait_ms + 100))
            .await;
        assert!(
            manager.get_qso(id).await.is_err(),
            "{mode}: retired at T0+{} ms",
            wait_ms + 100
        );

        let events = drain(&mut rx);
        assert_eq!(
            sends_for(&events, id),
            0,
            "{mode}: nothing is transmitted while waiting for the 73"
        );
        assert_eq!(
            timeouts_for(&events, id),
            1,
            "{mode}: exactly one QsoFailed(Timeout)"
        );
        assert_eq!(
            failures_for(&events, id),
            1,
            "{mode}: no other failure is reported"
        );
    }
}

/// The wait defaults to three slots, and a serialized config from before
/// PAN-631 (with the old seconds field and no slots field) still parses.
#[test]
fn confirmation_wait_defaults_to_three_slots_and_old_json_parses() {
    let defaults = TimeoutConfig::default();
    assert_eq!(defaults.confirmation_timeout_slots, 3);
    assert_eq!(defaults.cq_timeout, 30);
    assert_eq!(defaults.report_timeout, 30);

    let mut old = serde_json::to_value(&defaults).unwrap();
    let object = old.as_object_mut().unwrap();
    assert!(object.remove("confirmation_timeout_slots").is_some());
    object.insert("confirmation_timeout".into(), serde_json::json!(30));

    let parsed: TimeoutConfig = serde_json::from_value(old).unwrap();
    assert_eq!(parsed.confirmation_timeout_slots, 3);
}

fn modes() -> [(&'static str, i64, i64, i64); 3] {
    [
        ("FT8", FT8_SLOT_NS, 15_000, 2_000),
        ("FT4", FT4_SLOT_NS, 7_500, 1_000),
        ("FT2", FT2_SLOT_NS, 3_200, 1_000),
    ]
}

#[tokio::test]
async fn a_73_after_a_deferred_rr73_completes_once_in_every_ticker_phase() {
    for (mode, slot_ns, slot_ms, margin) in modes() {
        for phase_ms in (0..5_000).step_by(100) {
            let clock = PinnedClock::new();
            let manager = manager(&clock, slot_ns);
            let mut rx = manager.subscribe();
            let (id, t0, attempt) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
            manager
                .record_scheduled_tx_slot(
                    id,
                    attempt,
                    t0 + SignedDuration::from_millis(margin + 2 * slot_ms),
                )
                .await;
            let decode_at = t0 + SignedDuration::from_millis(4 * slot_ms);
            let mut tick = t0 + SignedDuration::from_millis(phase_ms);
            while tick <= decode_at {
                manager.check_timeouts_at(tick).await;
                tick += SignedDuration::from_secs(5);
            }
            clock.set(decode_at);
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
            assert_eq!(
                (completions_for(&events, id), failures_for(&events, id)),
                (1, 0),
                "{mode} phase {phase_ms}"
            );
        }
    }
}

#[tokio::test]
async fn the_rr73_schedule_sets_the_end_of_the_wait() {
    for (mode, slot_ns, slot_ms, margin) in modes() {
        for (case, lead, wait, not_sent) in [
            ("on time", margin, 3 * slot_ms, false),
            (
                "deferred",
                margin + 2 * slot_ms,
                5 * slot_ms + margin,
                false,
            ),
            ("cap", 10 * slot_ms, 6 * slot_ms, false),
            (
                "deferred, then not sent",
                margin + 2 * slot_ms,
                3 * slot_ms,
                true,
            ),
        ] {
            let clock = PinnedClock::new();
            let manager = manager(&clock, slot_ns);
            let mut rx = manager.subscribe();
            let (id, t0, attempt) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
            manager
                .record_scheduled_tx_slot(id, attempt, t0 + SignedDuration::from_millis(lead))
                .await;
            if not_sent {
                let text = manager
                    .get_qso(id)
                    .await
                    .unwrap()
                    .messages
                    .last()
                    .unwrap()
                    .raw_text
                    .clone();
                manager
                    .roll_back_unsent_attempt(id, &text, None, Some(attempt))
                    .await;
            }
            manager
                .check_timeouts_at(t0 + SignedDuration::from_millis(wait))
                .await;
            assert!(
                matches!(
                    manager.get_qso(id).await.map(|p| p.state),
                    Ok(QsoState::WaitingForConfirmation { .. })
                ),
                "{mode} {case} at boundary"
            );
            manager
                .check_timeouts_at(t0 + SignedDuration::from_millis(wait + 100))
                .await;
            assert!(
                manager.get_qso(id).await.is_err(),
                "{mode} {case} after boundary"
            );
            let events = drain(&mut rx);
            assert_eq!(
                (
                    timeouts_for(&events, id),
                    failures_for(&events, id),
                    sends_for(&events, id)
                ),
                (1, 1, 0),
                "{mode} {case}"
            );
        }
    }
}

#[tokio::test]
async fn a_schedule_for_a_replaced_rr73_does_not_extend_the_wait() {
    for (mode, slot_ns, slot_ms, margin) in modes() {
        for new_report in [false, true] {
            let clock = PinnedClock::new();
            let manager = manager(&clock, slot_ns);
            let mut rx = manager.subscribe();
            let (id, t0, first) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
            let t1 = t0 + SignedDuration::from_millis(2 * slot_ms);
            clock.set(t1);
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
            let events = drain(&mut rx);
            let second = events
                .iter()
                .rev()
                .find_map(|event| match event {
                    QsoEvent::MessageToSend {
                        qso_id,
                        message: MessageType::FinalConfirmation { .. },
                        attempt_id: Some(attempt),
                        ..
                    } if *qso_id == id => Some(*attempt),
                    _ => None,
                })
                .expect("resent RR73");
            assert_ne!(first, second);
            manager
                .record_scheduled_tx_slot(
                    id,
                    if new_report { second } else { first },
                    t1 + SignedDuration::from_millis(margin + 2 * slot_ms),
                )
                .await;
            manager
                .check_timeouts_at(t1 + SignedDuration::from_millis(3 * slot_ms + 100))
                .await;
            assert_eq!(
                manager.get_qso(id).await.is_ok(),
                new_report,
                "{mode} new report {new_report}"
            );
        }
    }
}

#[tokio::test]
async fn an_operator_rr73_open_or_advance_gets_the_same_extension() {
    use pancetta_core::{slot::SlotParity, ResponseStep};
    for advance in [false, true] {
        let clock = PinnedClock::new();
        let manager = manager(&clock, FT2_SLOT_NS);
        let mut rx = manager.subscribe();
        if advance {
            manager
                .respond_to_caller_with_outcome(
                    DX.into(),
                    FREQ,
                    Some(SlotParity::Even),
                    ResponseStep::ReportAck,
                    None,
                    None,
                    None,
                    false,
                    None,
                )
                .await
                .unwrap();
            drain(&mut rx);
        }
        let (id, outcome) = manager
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
        let attempt = match (advance, outcome) {
            (false, ManualCallOutcome::Opened(a)) | (true, ManualCallOutcome::Advanced(a)) => a,
            other => panic!("unexpected {other:?}"),
        };
        let t0 = match manager.get_qso(id).await.unwrap().state {
            QsoState::WaitingForConfirmation { started_at, .. } => started_at,
            other => panic!("{other:?}"),
        };
        drain(&mut rx);
        manager
            .record_scheduled_tx_slot(id, attempt, t0 + SignedDuration::from_millis(7_400))
            .await;
        manager
            .check_timeouts_at(t0 + SignedDuration::from_millis(17_000))
            .await;
        assert!(manager.get_qso(id).await.is_ok(), "advance {advance}");
        manager
            .check_timeouts_at(t0 + SignedDuration::from_millis(17_100))
            .await;
        assert!(manager.get_qso(id).await.is_err(), "advance {advance}");
    }
}

/// The newest RR73 the contact queued in `events`, by attempt id.
fn rr73_attempt(events: &[QsoEvent], id: QsoId) -> Option<TxAttemptId> {
    events.iter().rev().find_map(|event| match event {
        QsoEvent::MessageToSend {
            qso_id,
            message: MessageType::FinalConfirmation { .. },
            attempt_id: Some(attempt),
            ..
        } if *qso_id == id => Some(*attempt),
        _ => None,
    })
}

/// The TX worker reports `attempt` not sent.
async fn report_not_sent(manager: &QsoManager, id: QsoId, attempt: TxAttemptId) {
    let text = manager
        .get_qso(id)
        .await
        .unwrap()
        .messages
        .last()
        .unwrap()
        .raw_text
        .clone();
    manager
        .roll_back_unsent_attempt(id, &text, None, Some(attempt))
        .await;
}

/// The operator presses the resend key at `at`; returns the replacement
/// RR73's attempt id.
async fn resend_rr73(
    manager: &QsoManager,
    clock: &PinnedClock,
    rx: &mut broadcast::Receiver<QsoEvent>,
    id: QsoId,
    at: UtcTimestamp,
) -> TxAttemptId {
    clock.set(at);
    manager.resend_last_tx(id).await.unwrap();
    let events = drain(rx);
    assert_eq!(sends_for(&events, id), 1, "the re-send queues one frame");
    rr73_attempt(&events, id).expect("re-sent RR73")
}

fn waiting_since(progress: Result<QsoProgress, QsoManagerError>) -> Option<UtcTimestamp> {
    match progress.map(|p| p.state) {
        Ok(QsoState::WaitingForConfirmation { started_at, .. }) => Some(started_at),
        _ => None,
    }
}

/// Open at exactly `t0 + wait_ms`, retired as one timeout 100 ms later.
async fn assert_wait_ends_at(
    manager: &QsoManager,
    rx: &mut broadcast::Receiver<QsoEvent>,
    id: QsoId,
    t0: UtcTimestamp,
    wait_ms: i64,
    label: &str,
) {
    drain(rx);
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(wait_ms))
        .await;
    assert!(
        waiting_since(manager.get_qso(id).await).is_some(),
        "{label}: still waiting at T0+{wait_ms} ms"
    );
    manager
        .check_timeouts_at(t0 + SignedDuration::from_millis(wait_ms + 100))
        .await;
    assert!(
        manager.get_qso(id).await.is_err(),
        "{label}: retired at T0+{} ms",
        wait_ms + 100
    );
    let events = drain(rx);
    assert_eq!(
        (timeouts_for(&events, id), failures_for(&events, id)),
        (1, 1),
        "{label}: exactly one QsoFailed(Timeout) and no other failure"
    );
}

/// PAN-684 ticket scenario 1, resend key. The first RR73 is scheduled two
/// slots late; the operator re-sends it one slot after T0, before it airs.
/// The TX worker reports the replacement's (equally late) slot and the
/// original as not sent, in either order. The wait still ends at
/// T0 + 5 slots + margin, and its start stays at T0.
#[tokio::test]
async fn a_resent_late_rr73_keeps_the_longer_wait_in_either_report_order() {
    for (mode, slot_ns, slot_ms, margin) in modes() {
        for not_sent_first in [true, false] {
            let label = format!("{mode} not-sent first {not_sent_first}");
            let clock = PinnedClock::new();
            let manager = manager(&clock, slot_ns);
            let mut rx = manager.subscribe();
            let (id, t0, first) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
            let deferred = t0 + SignedDuration::from_millis(margin + 2 * slot_ms);
            manager.record_scheduled_tx_slot(id, first, deferred).await;

            let at = t0 + SignedDuration::from_millis(slot_ms);
            let second = resend_rr73(&manager, &clock, &mut rx, id, at).await;
            assert_ne!(first, second, "{label}: the re-send is a new attempt");

            if not_sent_first {
                report_not_sent(&manager, id, first).await;
                manager.record_scheduled_tx_slot(id, second, deferred).await;
            } else {
                manager.record_scheduled_tx_slot(id, second, deferred).await;
                report_not_sent(&manager, id, first).await;
            }
            assert_eq!(
                waiting_since(manager.get_qso(id).await),
                Some(t0),
                "{label}: the wait's start does not move"
            );
            assert_wait_ends_at(&manager, &mut rx, id, t0, 5 * slot_ms + margin, &label).await;
        }
    }
}

/// PAN-684 ticket scenario 1, Space. An FT2 operator RR73 opens the contact
/// and is scheduled 7.4 s after its start; Space again re-sends it on the
/// same contact. The original is reported not sent and the replacement
/// scheduled 7.4 s after the start: the wait still ends at 17 s.
#[tokio::test]
async fn space_on_a_late_rr73_keeps_the_longer_wait() {
    use pancetta_core::{slot::SlotParity, ResponseStep};
    let clock = PinnedClock::new();
    let manager = manager(&clock, FT2_SLOT_NS);
    let mut rx = manager.subscribe();
    let respond = || {
        manager.respond_to_caller_with_outcome(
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
    };
    let (id, outcome) = respond().await.unwrap();
    let first = match outcome {
        ManualCallOutcome::Opened(a) => a,
        other => panic!("first Space: expected Opened, got {other:?}"),
    };
    let t0 = waiting_since(manager.get_qso(id).await).expect("waiting for the 73");
    drain(&mut rx);
    let deferred = t0 + SignedDuration::from_millis(7_400);
    manager.record_scheduled_tx_slot(id, first, deferred).await;

    let (again, outcome) = respond().await.unwrap();
    assert_eq!(again, id, "Space re-sends on the same contact");
    let second = match outcome {
        ManualCallOutcome::Resent(a) => a,
        other => panic!("second Space: expected Resent, got {other:?}"),
    };
    assert_ne!(first, second);
    report_not_sent(&manager, id, first).await;
    manager.record_scheduled_tx_slot(id, second, deferred).await;
    assert_eq!(waiting_since(manager.get_qso(id).await), Some(t0));
    assert_wait_ends_at(&manager, &mut rx, id, t0, 17_000, "FT2 Space").await;
}

/// PAN-684: only the newest RR73 attempt moves the wait. A replacement
/// reported not sent drops the extension; a late report for the replaced
/// original, or for a replacement that was itself replaced, changes nothing.
#[tokio::test]
async fn only_the_newest_rr73_attempt_moves_the_wait() {
    for (mode, slot_ns, slot_ms, margin) in modes() {
        for case in [
            "replacement not sent",
            "stale original schedule",
            "two re-sends",
        ] {
            let label = format!("{mode} {case}");
            let clock = PinnedClock::new();
            let manager = manager(&clock, slot_ns);
            let mut rx = manager.subscribe();
            let (id, t0, first) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
            let deferred = t0 + SignedDuration::from_millis(margin + 2 * slot_ms);
            let stale = t0 + SignedDuration::from_millis(10 * slot_ms);
            let at = t0 + SignedDuration::from_millis(slot_ms);
            let second = resend_rr73(&manager, &clock, &mut rx, id, at).await;
            let wait_ms = match case {
                "replacement not sent" => {
                    manager.record_scheduled_tx_slot(id, second, deferred).await;
                    report_not_sent(&manager, id, second).await;
                    3 * slot_ms
                }
                "stale original schedule" => {
                    manager.record_scheduled_tx_slot(id, first, stale).await;
                    manager.record_scheduled_tx_slot(id, second, deferred).await;
                    5 * slot_ms + margin
                }
                _ => {
                    let third = resend_rr73(&manager, &clock, &mut rx, id, at).await;
                    assert_ne!(second, third, "{label}: each re-send is a new attempt");
                    manager.record_scheduled_tx_slot(id, second, stale).await;
                    report_not_sent(&manager, id, second).await;
                    report_not_sent(&manager, id, first).await;
                    manager.record_scheduled_tx_slot(id, third, deferred).await;
                    5 * slot_ms + margin
                }
            };
            assert_eq!(
                waiting_since(manager.get_qso(id).await),
                Some(t0),
                "{label}"
            );
            assert_wait_ends_at(&manager, &mut rx, id, t0, wait_ms, &label).await;
        }
    }
}

/// PAN-684 ticket scenario 2. A re-send before the R-report creates no
/// confirmation wait, and a re-send of the RR73 after the contact completed
/// on the 73 does not restore the cleared wait.
#[tokio::test]
async fn a_resend_outside_the_73_wait_creates_no_confirmation_wait() {
    let tracked = |manager: &QsoManager, id: QsoId| {
        manager
            .confirmation_rr73
            .lock()
            .unwrap()
            .get(&id)
            .map(|entry| entry.attempt_id)
    };

    // (a) Waiting for the partner's report.
    {
        let clock = PinnedClock::new();
        let manager = manager(&clock, FT8_SLOT_NS);
        let mut rx = manager.subscribe();
        let id = manager.start_cq(FREQ, None, false, None).await.unwrap();
        clock.advance_secs(15);
        decode(
            &manager,
            MessageType::CqResponse {
                calling_station: OUR.into(),
                responding_station: DX.into(),
                grid: Some("FN31".into()),
            },
            -9.0,
        )
        .await;
        assert!(
            matches!(
                manager.get_qso(id).await.map(|p| p.state),
                Ok(QsoState::WaitingForReport { .. })
            ),
            "(a) setup: waiting for the report"
        );
        drain(&mut rx);
        clock.advance_secs(15);
        manager.resend_last_tx(id).await.unwrap();
        assert_eq!(sends_for(&drain(&mut rx), id), 1, "(a) the re-send airs");
        assert!(
            manager.confirmation_rr73.lock().unwrap().is_empty(),
            "(a) no confirmation wait is created"
        );
    }

    // (b) Completed on the partner's 73, with the RR73 the last frame sent.
    let clock = PinnedClock::new();
    let manager = manager(&clock, FT8_SLOT_NS);
    let mut rx = manager.subscribe();
    let (id, t0, _first) = to_waiting_for_confirmation(&manager, &clock, &mut rx).await;
    clock.set(t0 + SignedDuration::from_millis(2 * 15_000));
    decode(
        &manager,
        MessageType::SeventyThree {
            to_station: OUR.into(),
            from_station: DX.into(),
        },
        -8.0,
    )
    .await;
    let progress = manager.get_qso(id).await.unwrap();
    assert!(
        matches!(progress.state, QsoState::Completed { .. }),
        "(b) setup: completed on the 73, got {:?}",
        progress.state
    );
    assert!(
        matches!(
            QsoManager::last_sent_frame(&progress),
            Some(MessageType::FinalConfirmation { .. })
        ),
        "(b) setup: the RR73 is the last frame sent"
    );
    assert_eq!(
        tracked(&manager, id),
        None,
        "(b) completion clears the confirmation wait"
    );
    drain(&mut rx);
    manager.resend_last_tx(id).await.unwrap();
    assert_eq!(sends_for(&drain(&mut rx), id), 1, "(b) the re-send airs");
    assert_eq!(
        tracked(&manager, id),
        None,
        "(b) the finished wait is not restored by the re-send"
    );
}
