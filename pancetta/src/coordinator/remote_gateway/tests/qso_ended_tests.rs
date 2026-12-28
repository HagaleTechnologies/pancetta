use super::server_tests::{
    connect, empty_snapshot, hello_text, next_message, spawn_gateway_shared, TEST_TOKEN,
};
use super::*;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

fn ended_message() -> MessageType {
    MessageType::QsoEnded {
        qso_id: "qso-1".into(),
        their_callsign: "K1ABC".into(),
        outcome: pancetta_protocol::QsoEndedOutcome::TimedOut,
        reason: Some("Timeout".into()),
        at: UtcTimestamp::now(),
    }
}

#[tokio::test]
async fn authenticated_client_receives_qso_ended() {
    let snapshot = Arc::new(RwLock::new(empty_snapshot()));
    let (addr, evt_tx) = spawn_gateway_shared(
        snapshot.clone(),
        &[],
        Duration::from_secs(5),
        auth::GatewayLimits::production(),
    )
    .await;
    let (mut ws, _) = connect(addr, None).await.unwrap();
    ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
        .await
        .unwrap();
    let _welcome = next_message(&mut ws).await.unwrap().unwrap();
    handle_bus_msg(
        &ended_message(),
        &AtomicU64::new(14_074_000),
        &crate::priority_evaluator::CachedStationLookup::new(),
        "K5ARH",
        &evt_tx,
        &snapshot,
        &AtomicU64::new(0),
    )
    .await;
    let frame: serde_json::Value = serde_json::from_str(
        next_message(&mut ws)
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(frame["frame"], "event");
    assert_eq!(frame["event"]["event"], "qsoEnded");
    assert_eq!(frame["event"]["qsoId"], "qso-1");
    assert_eq!(frame["event"]["outcome"], "timedOut");
    assert_eq!(frame["event"]["reason"], "Timeout");
    assert_eq!(frame["event"]["theirCallsign"], "K1ABC");
}

#[tokio::test]
async fn qso_ended_is_not_in_the_welcome_snapshot() {
    let snapshot = Arc::new(RwLock::new(empty_snapshot()));
    let (addr, evt_tx) = spawn_gateway_shared(
        snapshot.clone(),
        &[],
        Duration::from_secs(5),
        auth::GatewayLimits::production(),
    )
    .await;
    handle_bus_msg(
        &ended_message(),
        &AtomicU64::new(14_074_000),
        &crate::priority_evaluator::CachedStationLookup::new(),
        "K5ARH",
        &evt_tx,
        &snapshot,
        &AtomicU64::new(0),
    )
    .await;
    let (mut ws, _) = connect(addr, None).await.unwrap();
    ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
        .await
        .unwrap();
    let welcome: serde_json::Value = serde_json::from_str(
        next_message(&mut ws)
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(welcome["frame"], "welcome");
    assert!(!welcome.to_string().contains("qsoEnded"));
}
