use super::super::ApplicationCoordinator;
use crate::message_bus::{ComponentId, ComponentMessage, MessageType};
use pancetta_config::Config;
use pancetta_protocol::QsoEndedOutcome;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

type Rx = crossbeam_channel::Receiver<ComponentMessage>;
const OFFSET: f64 = 1500.0;

async fn coordinator_with_feed(home: &std::path::Path) -> ApplicationCoordinator {
    let mut config = Config::default();
    config.station.callsign = "W1ABC".into();
    config.network.remote_gateway.enabled = true;
    config.network.remote_gateway.auth_token = Some("a".repeat(64));
    let mut coordinator = ApplicationCoordinator::new(
        config,
        None,
        true,
        true,
        None,
        None,
        None,
        OFFSET,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        home.join("pancetta.toml"),
        true,
        None,
    )
    .await
    .unwrap();
    coordinator.pancetta_home_override = Some(home.to_path_buf());
    coordinator
}

fn manager_of(coordinator: &ApplicationCoordinator) -> pancetta_qso::QsoManager {
    coordinator
        .qso_manager_watch
        .borrow()
        .clone()
        .expect("manager published")
}
async fn wait_for_qso_consumer(coordinator: &ApplicationCoordinator) {
    let mut ready = coordinator.qso_consumer_ready.subscribe();
    tokio::time::timeout(Duration::from_secs(30), ready.wait_for(|ready| *ready))
        .await
        .unwrap()
        .unwrap();
}
async fn next_ended(rx: &Rx) -> (String, String, QsoEndedOutcome, Option<String>) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(msg) = rx.try_recv() {
                assert!(
                    !matches!(msg.message_type, MessageType::QsoUploadState { .. }),
                    "a terminal event must not create a qsoLogged upload state"
                );
                if let MessageType::QsoEnded {
                    qso_id,
                    their_callsign,
                    outcome,
                    reason,
                    at,
                } = msg.message_type
                {
                    assert!(serde_json::to_value(at)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .ends_with('Z'));
                    return (qso_id, their_callsign, outcome, reason);
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("terminal event arrives")
}
async fn open_answered(manager: &pancetta_qso::QsoManager, call: &str) -> pancetta_qso::QsoId {
    let id = manager.start_cq(OFFSET, None, false, None).await.unwrap();
    manager
        .process_message(
            pancetta_qso::MessageType::CqResponse {
                calling_station: "W1ABC".into(),
                responding_station: call.into(),
                grid: Some("FN31".into()),
            },
            format!("W1ABC {call} FN31"),
            OFFSET,
            Some(-10.0),
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn completed_qso_sends_qso_ended_completed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_with_feed(tmp.path()).await;
    let (_, rx) = coordinator
        .message_bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    coordinator
        .operating_frequency_hz
        .store(14_074_000, Ordering::Relaxed);
    coordinator.start_qso_component().await.unwrap();
    wait_for_qso_consumer(&coordinator).await;
    let manager = manager_of(&coordinator);
    let id = open_answered(&manager, "K1DEF").await;
    manager
        .process_message(
            pancetta_qso::MessageType::ReportAck {
                to_station: "W1ABC".into(),
                from_station: "K1DEF".into(),
                report: -12,
            },
            "W1ABC K1DEF R-12".into(),
            OFFSET,
            Some(-11.0),
        )
        .await
        .unwrap();
    manager
        .process_message(
            pancetta_qso::MessageType::SeventyThree {
                to_station: "W1ABC".into(),
                from_station: "K1DEF".into(),
            },
            "W1ABC K1DEF 73".into(),
            OFFSET,
            Some(-11.0),
        )
        .await
        .unwrap();
    let ended = next_ended(&rx).await;
    assert_eq!(
        ended,
        (
            id.to_string(),
            "K1DEF".into(),
            QsoEndedOutcome::Completed,
            None
        )
    );
    assert!(!rx
        .try_iter()
        .any(|msg| matches!(msg.message_type, MessageType::QsoEnded { .. })));
    coordinator.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_qsos_send_qso_ended_with_their_outcome_and_no_qso_logged() {
    let tmp = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_with_feed(tmp.path()).await;
    let (_, rx) = coordinator
        .message_bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    coordinator.start_qso_component().await.unwrap();
    wait_for_qso_consumer(&coordinator).await;
    let manager = manager_of(&coordinator);
    for (call, why, outcome, name) in [
        (
            "K9FAIL",
            pancetta_qso::QsoFailureReason::UserCancelled,
            QsoEndedOutcome::Aborted,
            "UserCancelled",
        ),
        (
            "K9TIME",
            pancetta_qso::QsoFailureReason::Timeout,
            QsoEndedOutcome::TimedOut,
            "Timeout",
        ),
    ] {
        let id = open_answered(&manager, call).await;
        manager.fail_qso(id, why).await.unwrap();
        assert_eq!(
            next_ended(&rx).await,
            (id.to_string(), call.into(), outcome, Some(name.into()))
        );
    }
    assert!(!rx.try_iter().any(|msg| matches!(
        msg.message_type,
        MessageType::QsoUploadState { .. } | MessageType::QsoEnded { .. }
    )));
    coordinator.shutdown().await.unwrap();
}

#[tokio::test]
async fn cq_rr73_timeout_outcome_reaches_history_and_adif_once() {
    use crate::message_bus::QsoOutcome;
    use pancetta_core::time::UtcTimestamp;
    use pancetta_qso::{AdifProcessor, QsoEvent, QsoState, UnsentAttemptPayload};

    for aired in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mut coordinator = coordinator_with_feed(tmp.path()).await;
        coordinator.config.write().await.station.callsign = "W5AU".into();
        let (_, remote_rx) = coordinator
            .message_bus
            .create_channel(ComponentId::RemoteGateway)
            .await
            .unwrap();
        let (_, tui_rx) = coordinator
            .message_bus
            .create_channel(ComponentId::Tui)
            .await
            .unwrap();
        let (_, tx_rx) = coordinator
            .message_bus
            .create_channel(ComponentId::Ft8Transmitter)
            .await
            .unwrap();
        coordinator
            .operating_frequency_hz
            .store(14_074_000, Ordering::Relaxed);
        coordinator.start_qso_component().await.unwrap();
        wait_for_qso_consumer(&coordinator).await;
        let manager = manager_of(&coordinator);
        let mut events = manager.subscribe();
        let id = manager.start_cq(OFFSET, None, false, None).await.unwrap();
        manager
            .process_message(
                pancetta_qso::MessageType::CqResponse {
                    calling_station: "W5AU".into(),
                    responding_station: "K1ABC".into(),
                    grid: Some("FN31".into()),
                },
                "K1ABC W5AU FN31".into(),
                OFFSET,
                Some(-9.0),
            )
            .await
            .unwrap();
        manager
            .process_message(
                pancetta_qso::MessageType::ReportAck {
                    to_station: "W5AU".into(),
                    from_station: "K1ABC".into(),
                    report: -12,
                },
                "W5AU K1ABC R-12".into(),
                OFFSET,
                Some(-7.0),
            )
            .await
            .unwrap();
        let t0 = match manager.get_qso(id).await.unwrap().state {
            QsoState::WaitingForConfirmation { started_at, .. } => started_at,
            other => panic!("{other:?}"),
        };
        let (attempt, message_text) = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                QsoEvent::MessageToSend {
                    qso_id,
                    message: pancetta_qso::MessageType::FinalConfirmation { .. },
                    attempt_id: Some(attempt),
                    ..
                } if qso_id == id => Some((attempt, "K1ABC W5AU RR73".to_string())),
                _ => None,
            })
            .expect("RR73 emitted");
        // The TX channel exists, so forwarding cannot settle the attempt as unsent.
        let _forwarded: Vec<_> = tx_rx.try_iter().collect();
        let completions = Arc::new(tokio::sync::Mutex::new(Default::default()));
        if aired {
            crate::coordinator::qso::handle_tx_frame_sent(
                &manager,
                &completions,
                &id.to_string(),
                &message_text,
                &UnsentAttemptPayload {
                    frequency_hz: OFFSET,
                    remote_binding: None,
                },
                UtcTimestamp::now(),
                Some(attempt),
            )
            .await;
        } else {
            crate::coordinator::qso::handle_tx_frame_not_sent(
                &manager,
                &completions,
                &id.to_string(),
                &message_text,
                None,
                Some(attempt),
            )
            .await;
        }
        manager
            .check_timeouts_at(t0 + jiff::SignedDuration::from_millis(45_100))
            .await;
        if aired {
            manager
                .process_message(
                    pancetta_qso::MessageType::SeventyThree {
                        to_station: "W5AU".into(),
                        from_station: "K1ABC".into(),
                    },
                    "K1ABC W5AU 73".into(),
                    OFFSET,
                    Some(-8.0),
                )
                .await
                .unwrap();
            manager
                .check_timeouts_at(t0 + jiff::SignedDuration::from_secs(60))
                .await;
        }
        let expected = if aired {
            QsoEndedOutcome::Completed
        } else {
            QsoEndedOutcome::TimedOut
        };
        assert_eq!(
            next_ended(&remote_rx).await,
            (
                id.to_string(),
                "K1ABC".into(),
                expected,
                (!aired).then(|| "Timeout".into())
            )
        );
        let mut got_history = false;
        let mut got_recent = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !(got_history && got_recent) && std::time::Instant::now() < deadline {
            for event in tui_rx.try_iter() {
                match event.message_type {
                    MessageType::QsoHistoryEntry {
                        call_sign, success, ..
                    } if call_sign == "K1ABC" => {
                        assert_eq!(success, aired);
                        got_history = true;
                    }
                    MessageType::RecentQsoOutcome(row) if row.callsign == "K1ABC" => {
                        assert!(matches!(
                            (aired, row.outcome),
                            (true, QsoOutcome::Completed) | (false, QsoOutcome::Failed(_))
                        ));
                        got_recent = true;
                    }
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            got_history && got_recent,
            "terminal outcome reaches both TUI feeds"
        );
        assert!(!remote_rx
            .try_iter()
            .any(|event| matches!(event.message_type, MessageType::QsoEnded { .. })));
        coordinator.shutdown().await.unwrap();
        let adif_path = tmp.path().join(".pancetta").join("qsos.adi");
        let adif = std::fs::read_to_string(adif_path).unwrap_or_default();
        let parsed = AdifProcessor::new().parse_string(&adif).unwrap();
        assert_eq!(parsed.records.len(), usize::from(aired));
        if aired {
            let fields = &parsed.records[0].fields;
            for (name, want) in [
                ("CALL", "K1ABC"),
                ("RST_SENT", "-09"),
                ("RST_RCVD", "-12"),
                ("GRIDSQUARE", "FN31"),
            ] {
                assert_eq!(
                    fields.get(name).map(|field| field.value.as_str()),
                    Some(want),
                    "{name}"
                );
            }
        }
    }
}
