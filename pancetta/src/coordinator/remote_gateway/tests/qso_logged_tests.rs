use super::server_tests::{
    connect, empty_snapshot, hello_text, next_message, spawn_gateway_shared, TEST_TOKEN,
};
use super::*;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

fn logged_message() -> MessageType {
    MessageType::QsoUploadState {
        qso_id: "qso-1".into(),
        destination: pancetta_dx::upload_outbox::UploadDestination::Cqdx,
        state: pancetta_protocol::QsoLoggedState::Held,
        remote_id: None,
        at: UtcTimestamp::now(),
    }
}

#[tokio::test]
async fn authenticated_client_receives_qso_logged() {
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
        &logged_message(),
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
    assert_eq!(frame["event"]["event"], "qsoLogged");
    assert_eq!(frame["event"]["qsoId"], "qso-1");
    assert_eq!(frame["event"]["state"], "held");
}

#[tokio::test]
async fn qso_logged_is_not_in_the_welcome_snapshot() {
    let snapshot = Arc::new(RwLock::new(empty_snapshot()));
    let (addr, evt_tx) = spawn_gateway_shared(
        snapshot.clone(),
        &[],
        Duration::from_secs(5),
        auth::GatewayLimits::production(),
    )
    .await;
    handle_bus_msg(
        &logged_message(),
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
    assert!(!welcome.to_string().contains("qsoLogged"));
}

/// PAN-570: another repository reads a fixed list of `qsoLogged` destination
/// names, so a Wavelog upload state never becomes a frame, even when it
/// reaches the gateway's bus handler directly.
#[tokio::test]
async fn pan570_client_never_receives_a_wavelog_qso_logged() {
    let wavelog = MessageType::QsoUploadState {
        qso_id: "qso-wavelog".into(),
        destination: pancetta_dx::upload_outbox::UploadDestination::Wavelog,
        state: pancetta_protocol::QsoLoggedState::Uploaded,
        remote_id: None,
        at: UtcTimestamp::now(),
    };
    assert!(
        crate::coordinator::remote_gateway::translate::server_event_from_bus(&wavelog).is_none()
    );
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
    for msg in [&wavelog, &logged_message()] {
        handle_bus_msg(
            msg,
            &AtomicU64::new(14_074_000),
            &crate::priority_evaluator::CachedStationLookup::new(),
            "K5ARH",
            &evt_tx,
            &snapshot,
            &AtomicU64::new(0),
        )
        .await;
    }
    let frame: serde_json::Value = serde_json::from_str(
        next_message(&mut ws)
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(frame["event"]["event"], "qsoLogged");
    assert_eq!(
        frame["event"]["qsoId"], "qso-1",
        "first frame is the cqdx one"
    );
    assert_eq!(frame["event"]["destination"], "cqdx");
    assert!(!frame.to_string().to_lowercase().contains("wavelog"));
}
