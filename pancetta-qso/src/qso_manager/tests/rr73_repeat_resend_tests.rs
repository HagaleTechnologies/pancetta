//! PAN-630: a missed RR73 is re-sent when the partner repeats its R-report.
//!
//! We sent RR73 and sit in `WaitingForConfirmation`. When the partner sends
//! its R-report again it never copied our RR73, so the engine sends RR73
//! again, keeps the contact's grid and reports, and restarts the
//! confirmation wait. Copies of one decode count once, a contact re-sends at
//! most `RR73_REPEAT_MAX_RESENDS` times, and a stranger's R-report is not
//! answered.
use super::*;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;

const OUR: &str = "W5AU";
const DX: &str = "K1ABC";
const FREQ: f64 = 1500.0;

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
    fn source(&self) -> pancetta_core::time::UtcClock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

fn config() -> QsoManagerConfig {
    QsoManagerConfig {
        our_callsign: OUR.into(),
        our_grid: Some("EM12".into()),
        ..Default::default()
    }
}

fn manager(clock: &PinnedClock) -> QsoManager {
    QsoManager::with_clock_for_test(config(), clock.source())
}

fn drain(rx: &mut broadcast::Receiver<QsoEvent>) -> Vec<QsoEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

/// Every `MessageToSend` payload the events carry for `qso_id`.
fn sends_for(events: &[QsoEvent], qso_id: QsoId) -> Vec<MessageType> {
    events
        .iter()
        .filter_map(|e| match e {
            QsoEvent::MessageToSend {
                qso_id: id,
                message,
                ..
            } if *id == qso_id => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn rr73_sends_for(events: &[QsoEvent], qso_id: QsoId) -> usize {
    sends_for(events, qso_id)
        .iter()
        .filter(|m| matches!(m, MessageType::FinalConfirmation { .. }))
        .count()
}

fn rejections(events: &[QsoEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, QsoEvent::MessageRejected { .. }))
        .count()
}

fn r_report(from: &str, to: &str, report: i8) -> MessageType {
    MessageType::ReportAck {
        to_station: to.into(),
        from_station: from.into(),
        report,
    }
}

async fn decode(manager: &QsoManager, message: MessageType, freq: f64, snr: f32) {
    let text = format!("{message:?}");
    manager
        .process_message(message, text, freq, Some(snr))
        .await
        .unwrap();
}

/// Drive one contact to `WaitingForConfirmation`: CQ, K1ABC answers with
/// FN31 15 s later, and its R-12 arrives 30 s after that. Returns the
/// contact's id and every event emitted on the way.
async fn to_waiting_for_confirmation(
    manager: &QsoManager,
    clock: &PinnedClock,
    rx: &mut broadcast::Receiver<QsoEvent>,
    manual: bool,
) -> (QsoId, Vec<QsoEvent>) {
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
        FREQ,
        -9.0,
    )
    .await;
    clock.advance_secs(30);
    decode(manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
    let events = drain(rx);
    assert!(
        matches!(
            manager.get_qso(id).await.unwrap().state,
            QsoState::WaitingForConfirmation { .. }
        ),
        "setup: the contact must reach WaitingForConfirmation"
    );
    assert_eq!(
        rr73_sends_for(&events, id),
        1,
        "setup: the first R-report sends the first RR73"
    );
    (id, events)
}

fn waiting_fields(state: &QsoState) -> (i8, i8, Option<String>, UtcTimestamp) {
    match state {
        QsoState::WaitingForConfirmation {
            their_report,
            our_report,
            grid_square,
            started_at,
            ..
        } => (*their_report, *our_report, grid_square.clone(), *started_at),
        other => panic!("expected WaitingForConfirmation, got {other:?}"),
    }
}

async fn check_repeat_resends_rr73_and_keeps_grid_and_reports(manual: bool) {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, manual).await;

    clock.advance_secs(30);
    // A different SNR on the repeat must not change the report we sent.
    decode(&manager, r_report(DX, OUR, -12), FREQ, -3.0).await;
    let events = drain(&mut rx);

    assert_eq!(
        sends_for(&events, id),
        vec![MessageType::FinalConfirmation {
            to_station: DX.into(),
            from_station: OUR.into(),
        }],
        "the repeat must send exactly one RR73 to the partner"
    );
    let qso = manager.get_qso(id).await.unwrap();
    let (their_report, our_report, grid, started_at) = waiting_fields(&qso.state);
    assert_eq!(their_report, -12);
    assert_eq!(our_report, -7);
    assert_eq!(grid.as_deref(), Some("FN31"));
    assert_eq!(started_at, clock.now(), "the wait restarts at the repeat");
    assert_eq!(qso.metadata.grids.theirs.as_deref(), Some("FN31"));
}

#[tokio::test]
async fn auto_cq_repeat_resends_rr73_and_keeps_grid_and_reports() {
    check_repeat_resends_rr73_and_keeps_grid_and_reports(false).await;
}

#[tokio::test]
async fn manual_cq_repeat_resends_rr73_and_keeps_grid_and_reports() {
    check_repeat_resends_rr73_and_keeps_grid_and_reports(true).await;
}

#[tokio::test]
async fn resent_rr73_keeps_the_first_rr73_parity_frequency_and_binding() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, setup_events) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;

    type Route = (
        f64,
        Option<pancetta_core::slot::SlotParity>,
        bool,
        Option<String>,
    );
    fn rr73_routes(events: &[QsoEvent], qso_id: QsoId) -> Vec<Route> {
        events
            .iter()
            .filter_map(|e| match e {
                QsoEvent::MessageToSend {
                    qso_id: id,
                    message: MessageType::FinalConfirmation { .. },
                    frequency,
                    tx_parity,
                    remote_origin,
                    remote_client_key_id,
                    ..
                } if *id == qso_id => Some((
                    *frequency,
                    *tx_parity,
                    *remote_origin,
                    remote_client_key_id.clone(),
                )),
                _ => None,
            })
            .collect()
    }
    let first = rr73_routes(&setup_events, id);
    assert_eq!(first.len(), 1, "setup: one first RR73");
    assert!(
        first[0].1.is_some(),
        "the first RR73 carries a latched parity"
    );

    clock.advance_secs(30);
    decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
    let resent = rr73_routes(&drain(&mut rx), id);
    assert_eq!(
        resent, first,
        "the re-sent RR73 keeps the first RR73's parity, frequency and binding"
    );
}

#[tokio::test]
async fn repeat_restarts_the_confirmation_wait() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;
    let t0 = waiting_fields(&manager.get_qso(id).await.unwrap().state).3;

    clock.advance_secs(30);
    decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
    assert_eq!(rr73_sends_for(&drain(&mut rx), id), 1);

    // PAN-631: the wait is three FT8 slots (45 s). T0+46 s would retire
    // the contact without the restart at T0+30 s.
    for alive_at in [46, 75] {
        manager
            .check_timeouts_at(t0 + SignedDuration::from_secs(alive_at))
            .await;
        assert!(
            manager.get_qso(id).await.is_ok(),
            "the contact must still be open at T0+{alive_at}s"
        );
    }
    assert!(
        !drain(&mut rx)
            .iter()
            .any(|e| matches!(e, QsoEvent::QsoFailed { .. })),
        "no failure before the restarted wait runs out"
    );

    manager
        .check_timeouts_at(t0 + SignedDuration::from_secs(76))
        .await;
    assert!(
        manager.get_qso(id).await.is_err(),
        "the contact is retired once the restarted wait runs out"
    );
    assert!(drain(&mut rx).iter().any(|e| matches!(
        e,
        QsoEvent::QsoFailed {
            qso_id,
            reason: QsoFailureReason::Timeout,
            ..
        } if *qso_id == id
    )));
}

#[tokio::test]
async fn seventy_three_after_a_resend_completes_with_grid_and_reports() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;

    clock.advance_secs(30);
    decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
    assert_eq!(rr73_sends_for(&drain(&mut rx), id), 1);

    clock.advance_secs(30);
    decode(
        &manager,
        MessageType::SeventyThree {
            to_station: OUR.into(),
            from_station: DX.into(),
        },
        FREQ,
        -7.0,
    )
    .await;
    let events = drain(&mut rx);
    let metadata = events
        .iter()
        .find_map(|e| match e {
            QsoEvent::QsoCompleted {
                qso_id, metadata, ..
            } if *qso_id == id => Some(metadata.clone()),
            _ => None,
        })
        .expect("the 73 after a re-sent RR73 completes the contact");
    assert_eq!(metadata.grids.theirs.as_deref(), Some("FN31"));
    // PAN-633: the logged sent report is the -9 we sent K1ABC's opening
    // answer, not the -7 SNR of its R-report, past the RR73 re-send.
    assert_eq!(metadata.reports.sent, Some(-9));
    assert_eq!(metadata.reports.received, Some(-12));
}

#[tokio::test]
async fn copies_of_one_decode_resend_at_most_once() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;

    // Copies of the R-report that entered WaitingForConfirmation, inside the
    // same slot, re-send nothing.
    for _ in 0..3 {
        clock.advance_secs(1);
        decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
    }
    assert_eq!(
        rr73_sends_for(&drain(&mut rx), id),
        0,
        "copies of the first R-report must not re-send RR73"
    );

    // One real repeat, decoded four times one second apart, re-sends once.
    clock.advance_secs(27);
    for _ in 0..4 {
        decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
        clock.advance_secs(1);
    }
    assert_eq!(
        rr73_sends_for(&drain(&mut rx), id),
        1,
        "four copies of one repeat send exactly one RR73"
    );
}

#[tokio::test]
async fn fourth_repeat_sends_nothing_and_the_contact_times_out() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;

    let mut pattern = Vec::new();
    let mut third_resend_at = None;
    for repeat in 1..=4 {
        clock.advance_secs(30);
        decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
        pattern.push(rr73_sends_for(&drain(&mut rx), id));
        if repeat == 3 {
            third_resend_at = Some(waiting_fields(&manager.get_qso(id).await.unwrap().state).3);
        }
    }
    assert_eq!(pattern, vec![1, 1, 1, 0], "three re-sends, then nothing");
    let progress = manager.get_qso(id).await.unwrap();
    assert_eq!(QsoManager::rr73_repeat_resends(&progress.state_history), 3);
    let third_resend_at = third_resend_at.unwrap();
    assert_eq!(
        waiting_fields(&progress.state).3,
        third_resend_at,
        "a capped repeat does not restart the wait"
    );

    manager
        .check_timeouts_at(third_resend_at + SignedDuration::from_secs(45))
        .await;
    assert!(
        manager.get_qso(id).await.is_ok(),
        "still open at the third re-send + 45 s"
    );
    manager
        .check_timeouts_at(third_resend_at + SignedDuration::from_secs(46))
        .await;
    assert!(manager.get_qso(id).await.is_err());
    let events = drain(&mut rx);
    assert_eq!(rr73_sends_for(&events, id), 0);
    assert!(events.iter().any(|e| matches!(
        e,
        QsoEvent::QsoFailed {
            qso_id,
            reason: QsoFailureReason::Timeout,
            ..
        } if *qso_id == id
    )));
}

#[test]
fn rr73_repeat_resends_counts_only_report_ack_refreshes() {
    let now = UtcTimestamp::now();
    let waiting = QsoState::WaitingForConfirmation {
        their_callsign: DX.into(),
        their_report: -12,
        our_report: -7,
        frequency: FREQ,
        grid_square: Some("FN31".into()),
        started_at: now,
    };
    let waiting_for_report = QsoState::WaitingForReport {
        their_callsign: DX.into(),
        frequency: FREQ,
        started_at: now,
        their_grid: Some("FN31".into()),
        our_report: -7,
    };
    let entry = |from: &QsoState, reason: TransitionReason| StateTransition {
        from_state: from.clone(),
        to_state: waiting.clone(),
        timestamp: now,
        reason,
    };
    let history = vec![
        // Entering the state from WaitingForReport does not count.
        entry(
            &waiting_for_report,
            TransitionReason::MessageReceived(r_report(DX, OUR, -12)),
        ),
        // An operator refresh does not count.
        entry(&waiting, TransitionReason::UserAction),
        // A refresh driven by a frame other than an R-report does not count.
        entry(
            &waiting,
            TransitionReason::MessageReceived(MessageType::SignalReport {
                to_station: OUR.into(),
                from_station: DX.into(),
                report: -12,
            }),
        ),
        // The re-send arm's own entry counts.
        entry(
            &waiting,
            TransitionReason::MessageReceived(r_report(DX, OUR, -12)),
        ),
    ];
    assert_eq!(QsoManager::rr73_repeat_resends(&history), 1);
}

#[tokio::test]
async fn stranger_r_report_leaves_the_contact_untouched() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (id, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;
    let before = manager.get_qso(id).await.unwrap();

    clock.advance_secs(30);
    // A different station sends us an R-report 20 Hz away.
    decode(&manager, r_report("N0XYZ", OUR, -5), 1520.0, -7.0).await;
    // The partner sends an R-report to someone else.
    decode(&manager, r_report(DX, "N0XYZ", -12), FREQ, -7.0).await;
    let events = drain(&mut rx);

    let after = manager.get_qso(id).await.unwrap();
    assert_eq!(
        after.state, before.state,
        "the contact's state is unchanged"
    );
    assert_eq!(
        after.messages.len(),
        before.messages.len(),
        "neither frame is written into the contact"
    );
    assert!(
        sends_for(&events, id).is_empty(),
        "nothing is sent for the contact"
    );
    assert_eq!(rejections(&events), 0, "no MessageRejected is raised");
}

#[tokio::test]
async fn partner_repeat_beside_a_second_contact_raises_no_rejection() {
    let clock = PinnedClock::new();
    let manager = manager(&clock);
    let mut rx = manager.subscribe();
    let (a, _) = to_waiting_for_confirmation(&manager, &clock, &mut rx, false).await;

    let b = manager.start_cq(1550.0, None, false, None).await.unwrap();
    decode(
        &manager,
        MessageType::CqResponse {
            calling_station: OUR.into(),
            responding_station: "N0XYZ".into(),
            grid: Some("EN34".into()),
        },
        1550.0,
        -9.0,
    )
    .await;
    clock.advance_secs(1);
    decode(&manager, r_report("N0XYZ", OUR, -5), 1550.0, -7.0).await;
    let _ = drain(&mut rx);
    assert!(matches!(
        manager.get_qso(b).await.unwrap().state,
        QsoState::WaitingForConfirmation { .. }
    ));

    clock.advance_secs(30);
    decode(&manager, r_report(DX, OUR, -12), FREQ, -7.0).await;
    let events = drain(&mut rx);
    assert_eq!(rr73_sends_for(&events, a), 1, "K1ABC gets its RR73 again");
    assert!(sends_for(&events, b).is_empty(), "N0XYZ gets nothing");
    assert_eq!(
        rejections(&events),
        0,
        "no false sender-not-partner rejection"
    );
}
