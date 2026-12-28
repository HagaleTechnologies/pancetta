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
