//! PAN-633: a contact opened by our CQ logs, as RST_SENT, the signal report
//! the station selected for its reply to the caller, not the SNR of a later
//! R-report or closing decode. Each test drives a real CQ exchange through
//! `process_message`, follows a held close to its aired confirmation, and
//! renders the completed metadata through both the local ADIF writer and the
//! shared ADIF renderer.
use super::*;
use crate::adif::AdifProcessor;
use crate::adif_log_writer::AdifLogWriter;
use pancetta_core::time::UtcTimestamp;

const OUR: &str = "W5AU";
const CALLER: &str = "K1ABC";
const CALLER_GRID: &str = "FN42";
const FREQ: f64 = 1500.0;

fn cq_station() -> QsoManager {
    let mut manager = QsoManager::new(QsoManagerConfig {
        our_callsign: OUR.into(),
        our_grid: Some("EM12".into()),
        ..QsoManagerConfig::default()
    });
    manager.set_dial_frequency_source(Arc::new(AtomicU64::new(14_074_000)));
    manager
}

fn drain(rx: &mut broadcast::Receiver<QsoEvent>) -> Vec<QsoEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

fn sends(events: &[QsoEvent]) -> Vec<MessageType> {
    events
        .iter()
        .filter_map(|event| match event {
            QsoEvent::MessageToSend { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn completions(events: &[QsoEvent]) -> Vec<QsoMetadata> {
    events
        .iter()
        .filter_map(|event| match event {
            QsoEvent::QsoCompleted { metadata, .. } => Some(metadata.clone()),
            _ => None,
        })
        .collect()
}

fn closing_attempt(events: &[QsoEvent]) -> TxAttemptId {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            QsoEvent::MessageToSend {
                message: MessageType::SeventyThree { .. },
                attempt_id,
                ..
            } => *attempt_id,
            _ => None,
        })
        .expect("the early close queues our 73 with an attempt id")
}

fn our_report_to_caller(report: i8) -> MessageType {
    MessageType::SignalReport {
        to_station: CALLER.into(),
        from_station: OUR.into(),
        report,
    }
}

fn our_rr73() -> MessageType {
    MessageType::FinalConfirmation {
        to_station: CALLER.into(),
        from_station: OUR.into(),
    }
}

fn our_73() -> MessageType {
    MessageType::SeventyThree {
        to_station: CALLER.into(),
        from_station: OUR.into(),
    }
}

/// The caller's opening answer to our CQ: a grid reply or a bare report.
#[derive(Clone, Copy, Debug)]
enum Opening {
    Grid,
    BareReport,
}

/// How the caller finishes after our report.
#[derive(Clone, Copy, Debug)]
enum Close {
    /// The caller's early RR73 straight from `WaitingForReport`.
    EarlyRr73,
    /// The caller's early bare 73 straight from `WaitingForReport`.
    Early73,
}

async fn start(manager: &QsoManager, manual: bool) -> QsoId {
    if manual {
        manager.start_cq_manual(FREQ, None, false, None, None).await
    } else {
        manager.start_cq(FREQ, None, false, None).await
    }
    .unwrap()
}

async fn decode(manager: &QsoManager, message: MessageType, raw: &str, snr: Option<f32>) {
    manager
        .process_message(message, raw.into(), FREQ, snr)
        .await
        .unwrap();
}

async fn caller_opens(manager: &QsoManager, opening: Opening, snr: Option<f32>) {
    match opening {
        Opening::Grid => {
            decode(
                manager,
                MessageType::CqResponse {
                    calling_station: OUR.into(),
                    responding_station: CALLER.into(),
                    grid: Some(CALLER_GRID.into()),
                },
                &format!("{OUR} {CALLER} {CALLER_GRID}"),
                snr,
            )
            .await
        }
        Opening::BareReport => {
            decode(
                manager,
                MessageType::SignalReport {
                    to_station: OUR.into(),
                    from_station: CALLER.into(),
                    report: -12,
                },
                &format!("{OUR} {CALLER} -12"),
                snr,
            )
            .await
        }
    }
}

async fn caller_r_report(manager: &QsoManager, report: i8, snr: Option<f32>) {
    decode(
        manager,
        MessageType::ReportAck {
            to_station: OUR.into(),
            from_station: CALLER.into(),
            report,
        },
        &format!("{OUR} {CALLER} R{report:+03}"),
        snr,
    )
    .await
}

async fn caller_73(manager: &QsoManager, snr: Option<f32>) {
    decode(
        manager,
        MessageType::SeventyThree {
            to_station: OUR.into(),
            from_station: CALLER.into(),
        },
        &format!("{OUR} {CALLER} 73"),
        snr,
    )
    .await
}

async fn caller_closes_early(manager: &QsoManager, close: Close, snr: Option<f32>) {
    match close {
        Close::EarlyRr73 => {
            decode(
                manager,
                MessageType::FinalConfirmation {
                    to_station: OUR.into(),
                    from_station: CALLER.into(),
                },
                &format!("{OUR} {CALLER} RR73"),
                snr,
            )
            .await
        }
        Close::Early73 => caller_73(manager, snr).await,
    }
}

/// The R-report path ends with the caller's 73, which logs at once: return
/// the one `QsoCompleted` it emitted.
async fn finish_after_r_report(
    manager: &QsoManager,
    rx: &mut broadcast::Receiver<QsoEvent>,
) -> QsoMetadata {
    caller_73(manager, Some(-20.0)).await;
    let mut logged = completions(&drain(rx));
    assert_eq!(logged.len(), 1, "the caller's 73 logs the contact once");
    logged.pop().unwrap()
}

/// The early-close path queues our 73. The contact must not log until that
/// frame's attempt is confirmed aired; then exactly one `QsoCompleted`.
async fn confirm_held_close(
    manager: &QsoManager,
    rx: &mut broadcast::Receiver<QsoEvent>,
    qso_id: QsoId,
    close_events: &[QsoEvent],
) -> QsoMetadata {
    assert!(
        completions(close_events).is_empty(),
        "an early close waits for its closing 73 to air before logging"
    );
    assert!(matches!(
        manager.get_qso(qso_id).await.unwrap().state,
        QsoState::Completed { .. }
    ));
    let attempt = closing_attempt(close_events);
    let aired = manager
        .confirm_completion_aired(
            qso_id,
            Some(attempt),
            "",
            &UnsentAttemptPayload {
                frequency_hz: FREQ,
                remote_binding: None,
            },
            UtcTimestamp::now(),
        )
        .await;
    assert_eq!(aired, CompletionAired::Committed);
    let mut logged = completions(&drain(rx));
    assert_eq!(logged.len(), 1, "the aired 73 logs the contact once");
    logged.pop().unwrap()
}

async fn local_record(metadata: &QsoMetadata) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qsos.adi");
    let writer = AdifLogWriter::open(&path).await.unwrap();
    writer.append(metadata).await.unwrap();
    std::fs::read_to_string(path).unwrap().to_ascii_uppercase()
}

fn shared_record(metadata: &QsoMetadata) -> String {
    let processor = AdifProcessor::new();
    processor
        .generate_record(&processor.qso_to_shared_adif(metadata, None))
        .unwrap()
        .to_ascii_uppercase()
}

fn field(name: &str, value: &str) -> String {
    format!("<{name}:{}>{value}", value.len())
}

/// RST_SENT is `expected` in the completed metadata, the local `qsos.adi`
/// record and the shared upload record.
async fn assert_rst_sent(metadata: &QsoMetadata, expected: &str) {
    assert_eq!(
        metadata.reports.sent.map(|r| format!("{r:+03}")),
        Some(expected.to_string()),
        "completed metadata carries the sent report"
    );
    let want = field("RST_SENT", expected);
    let local = local_record(metadata).await;
    assert!(local.contains(&want), "local ADIF lacks {want}: {local}");
    let shared = shared_record(metadata);
    assert!(shared.contains(&want), "shared ADIF lacks {want}: {shared}");
}

/// The completed state agrees with the logged metadata.
async fn assert_state_report(manager: &QsoManager, qso_id: QsoId, expected: i8) {
    match manager.get_qso(qso_id).await.unwrap().state {
        QsoState::Completed { our_report, .. } => assert_eq!(our_report, expected),
        other => panic!("expected Completed, got {other:?}"),
    }
}

/// Drop the outbound plain reports from the QSO's timeline while leaving the
/// accepted state progression alone: the fixture for "no report recorded".
async fn forget_sent_reports(manager: &QsoManager, qso_id: QsoId) {
    let mut qsos = manager.qsos.write().await;
    let progress = qsos.get_mut(&qso_id).unwrap();
    progress.messages.retain(|m| {
        !(m.direction == MessageDirection::Sent
            && matches!(m.message_type, MessageType::SignalReport { .. }))
    });
}

/// AC1: K1ABC answers at -08 dB, we send -08, and K1ABC's R-15 arrives at
/// -19 dB. The logged RST_SENT is the -08 that aired, not -19.
#[tokio::test]
async fn cq_r_report_logs_the_opening_signal_report() {
    let manager = cq_station();
    let qso_id = start(&manager, false).await;
    let mut rx = manager.subscribe();

    caller_opens(&manager, Opening::Grid, Some(-8.0)).await;
    caller_r_report(&manager, -15, Some(-19.0)).await;
    let opening_sends = sends(&drain(&mut rx));
    assert_eq!(
        opening_sends,
        vec![our_report_to_caller(-8), our_rr73()],
        "we send -08 to the caller, then RR73 to its R-report"
    );

    let metadata = finish_after_r_report(&manager, &mut rx).await;
    assert_state_report(&manager, qso_id, -8).await;
    assert_rst_sent(&metadata, "-08").await;
    assert_eq!(metadata.reports.received, Some(-15));
    assert_eq!(metadata.grids.theirs.as_deref(), Some(CALLER_GRID));
    for record in [local_record(&metadata).await, shared_record(&metadata)] {
        assert!(record.contains(&field("RST_RCVD", "-15")), "{record}");
        assert!(
            record.contains(&field("GRIDSQUARE", CALLER_GRID)),
            "{record}"
        );
    }
}

/// AC2: K1ABC skips its R-report and closes with RR73 or a bare 73 at
/// -21 dB. Once our queued 73 airs, the logged RST_SENT is the -08 we sent.
#[tokio::test]
async fn cq_early_close_logs_the_opening_signal_report() {
    for close in [Close::EarlyRr73, Close::Early73] {
        let manager = cq_station();
        let qso_id = start(&manager, false).await;
        let mut rx = manager.subscribe();

        caller_opens(&manager, Opening::Grid, Some(-8.0)).await;
        caller_closes_early(&manager, close, Some(-21.0)).await;
        let close_events = drain(&mut rx);
        assert_eq!(
            sends(&close_events),
            vec![our_report_to_caller(-8), our_73()],
            "{close:?}: we send -08, then our 73 to the early close"
        );

        let metadata = confirm_held_close(&manager, &mut rx, qso_id, &close_events).await;
        assert_state_report(&manager, qso_id, -8).await;
        assert_rst_sent(&metadata, "-08").await;
        assert_eq!(metadata.reports.received, Some(-15), "{close:?}");
    }
}

/// AC3: an opening with no SNR gets the reply builder's -10, and that is what
/// the log shows. A manual retry still re-sends the state's -15, and then
/// the log shows the latest report sent, -15.
#[tokio::test]
async fn cq_missing_opening_snr_logs_the_selected_default() {
    // Grid reply with no SNR, completed through the R-report.
    let manager = cq_station();
    let qso_id = start(&manager, false).await;
    let mut rx = manager.subscribe();
    caller_opens(&manager, Opening::Grid, None).await;
    caller_r_report(&manager, -15, Some(-19.0)).await;
    assert_eq!(
        sends(&drain(&mut rx)),
        vec![our_report_to_caller(-10), our_rr73()]
    );
    let metadata = finish_after_r_report(&manager, &mut rx).await;
    assert_state_report(&manager, qso_id, -10).await;
    assert_rst_sent(&metadata, "-10").await;

    // Bare report with no SNR, closed early with RR73.
    let manager = cq_station();
    let qso_id = start(&manager, false).await;
    let mut rx = manager.subscribe();
    caller_opens(&manager, Opening::BareReport, None).await;
    caller_closes_early(&manager, Close::EarlyRr73, Some(-21.0)).await;
    let close_events = drain(&mut rx);
    assert_eq!(
        sends(&close_events),
        vec![our_report_to_caller(-10), our_73()]
    );
    let metadata = confirm_held_close(&manager, &mut rx, qso_id, &close_events).await;
    assert_state_report(&manager, qso_id, -10).await;
    assert_rst_sent(&metadata, "-10").await;

    // Manual CQ: the retry re-sends the state's latched -15, so the latest
    // report on the air is -15 and that is the one logged.
    let manager = cq_station();
    let qso_id = start(&manager, true).await;
    let mut rx = manager.subscribe();
    caller_opens(&manager, Opening::Grid, None).await;
    assert_eq!(sends(&drain(&mut rx)), vec![our_report_to_caller(-10)]);
    let last_call_at = manager
        .get_qso(qso_id)
        .await
        .unwrap()
        .metadata
        .last_call_at
        .expect("the forward advance stamps last_call_at");
    manager
        .rearm_manual_calls_at(last_call_at + SignedDuration::from_secs(15))
        .await;
    assert_eq!(
        sends(&drain(&mut rx)),
        vec![our_report_to_caller(-15)],
        "the existing manual retry re-sends the state's -15"
    );
    caller_r_report(&manager, -15, Some(-19.0)).await;
    assert_eq!(sends(&drain(&mut rx)), vec![our_rr73()]);
    let metadata = finish_after_r_report(&manager, &mut rx).await;
    assert_state_report(&manager, qso_id, -15).await;
    assert_rst_sent(&metadata, "-15").await;
}

/// AC4: with no outbound report recorded for the exchange, the log keeps the
/// estimate each arm already made: the acknowledging or closing decode's SNR,
/// else the caller's R-report value or the early-close -15.
#[tokio::test]
async fn cq_without_a_recorded_reply_keeps_the_existing_fallback() {
    // R-report with an SNR: the R-report decode's SNR.
    for (snr, expected) in [(Some(-19.0), "-19"), (None, "-12")] {
        let manager = cq_station();
        let qso_id = start(&manager, false).await;
        let mut rx = manager.subscribe();
        caller_opens(&manager, Opening::Grid, Some(-8.0)).await;
        forget_sent_reports(&manager, qso_id).await;
        caller_r_report(&manager, -12, snr).await;
        let _ = drain(&mut rx);
        let metadata = finish_after_r_report(&manager, &mut rx).await;
        assert_rst_sent(&metadata, expected).await;
    }

    // Early close: the closing decode's SNR, else -15.
    for (snr, expected) in [(Some(-21.0), "-21"), (None, "-15")] {
        let manager = cq_station();
        let qso_id = start(&manager, false).await;
        let mut rx = manager.subscribe();
        caller_opens(&manager, Opening::Grid, Some(-8.0)).await;
        forget_sent_reports(&manager, qso_id).await;
        caller_closes_early(&manager, Close::EarlyRr73, snr).await;
        let close_events = drain(&mut rx);
        let metadata = confirm_held_close(&manager, &mut rx, qso_id, &close_events).await;
        assert_rst_sent(&metadata, expected).await;
    }
}

/// AC5: a real zero report logs as +00, never mistaken for "no report", and
/// the opening reply's rounded or clamped value is the one logged.
#[tokio::test]
async fn cq_sent_report_preserves_zero_and_encoded_report_values() {
    for (snr, sent, expected) in [
        (0.4_f32, 0_i8, "+00"),
        (-0.4, 0, "+00"),
        (-7.6, -8, "-08"),
        (-42.0, -30, "-30"),
    ] {
        let manager = cq_station();
        let qso_id = start(&manager, false).await;
        let mut rx = manager.subscribe();
        caller_opens(&manager, Opening::Grid, Some(snr)).await;
        caller_r_report(&manager, -15, Some(-19.0)).await;
        assert_eq!(
            sends(&drain(&mut rx)),
            vec![our_report_to_caller(sent), our_rr73()],
            "opening at {snr} dB"
        );
        let metadata = finish_after_r_report(&manager, &mut rx).await;
        assert_state_report(&manager, qso_id, sent).await;
        assert_rst_sent(&metadata, expected).await;
    }

    // A zero report also survives the early-close path.
    let manager = cq_station();
    let qso_id = start(&manager, false).await;
    let mut rx = manager.subscribe();
    caller_opens(&manager, Opening::Grid, Some(0.0)).await;
    caller_closes_early(&manager, Close::Early73, Some(-21.0)).await;
    let close_events = drain(&mut rx);
    assert_eq!(
        sends(&close_events),
        vec![our_report_to_caller(0), our_73()]
    );
    let metadata = confirm_held_close(&manager, &mut rx, qso_id, &close_events).await;
    assert_state_report(&manager, qso_id, 0).await;
    assert_rst_sent(&metadata, "+00").await;
}
