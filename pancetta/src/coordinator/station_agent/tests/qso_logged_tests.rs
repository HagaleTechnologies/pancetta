use super::tests::{
    client_decrypt_json, client_device, envs_to, fresh_ctx, hand_session, CLIENT_KEY_ID, NOW,
};
use super::*;
use crate::coordinator::qso_logged::QsoLoggedRelay;
use crate::coordinator::upload_outbox::{
    start_upload_outbox, stop_upload_outbox, Delivery, OutboxTiming, OutboxTransport, UploadHealth,
};
use crate::message_bus::{ComponentId, MessageBus};
use pancetta_dx::upload_outbox::{NewUpload, RetrySchedule, UploadDestination};
use pancetta_dx::UploadFailureClass;
use pancetta_protocol::{ServerEvent, StateSnapshot};
use std::sync::atomic::AtomicBool;

struct RejectRecord;

impl OutboxTransport for RejectRecord {
    fn destinations(&self) -> Vec<UploadDestination> {
        vec![UploadDestination::ClubLog]
    }

    async fn deliver(&self, _: UploadDestination, _: String) -> Delivery {
        Delivery::Failed {
            class: UploadFailureClass::RecordRejected,
            text: "invalid record".into(),
        }
    }
}

async fn held_upload_frame(status_authorized: bool) -> Option<serde_json::Value> {
    let identity = AgentIdentity::generate();
    let mut ctx = fresh_ctx(
        &identity.key_id(),
        HashSet::from([CLIENT_KEY_ID.to_string()]),
    );
    if status_authorized {
        ctx.peers.insert(
            CLIENT_KEY_ID.to_string(),
            PeerCtx::authorized_until(vec!["status".to_string()], NOW + 60_000),
        );
    } else {
        ctx.peers
            .insert(CLIENT_KEY_ID.to_string(), PeerCtx::unauthorized());
    }
    let device = client_device();
    let (mut session, outbound, mut transports) = hand_session(&identity, &[&device]);
    let before = envs_to(&outbound.lock().unwrap(), CLIENT_KEY_ID).len();

    let bus = MessageBus::new(64).unwrap();
    let (_gateway_tx, gateway_rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let relay = QsoLoggedRelay::new(bus, Arc::new(AtomicBool::new(true)));
    let (event_tx, event_rx) = tokio::sync::broadcast::channel::<ServerEvent>(16);
    let snapshot = tokio::sync::RwLock::new(StateSnapshot {
        frequency_hz: 14_074_000,
        split_tx_hz: 0,
        tx_policy: pancetta_core::TxPolicy::Full,
        mode: "FT8".into(),
        dx_hunter: vec![],
        active_qsos: vec![],
        pending_calls: vec![],
        recent_decodes: vec![],
    });
    let mut events = Some(event_rx);
    let dir = tempfile::tempdir().unwrap();
    let timing = OutboxTiming {
        slow_retry: Duration::from_millis(200),
        drain_spacing: Duration::from_millis(5),
        tick: Duration::from_millis(5),
        shutdown_grace: Duration::from_millis(100),
        persist_retry: Duration::from_millis(5),
        persist_retry_cap: Duration::from_millis(20),
    };
    let (handle, worker) = start_upload_outbox(
        dir.path().join("upload_outbox.json"),
        Arc::new(RejectRecord),
        RetrySchedule::new(3, 10, 40, 2.0, 0.0, timing.slow_retry),
        timing,
        Arc::new(Mutex::new(UploadHealth::default())),
        None,
        Arc::new(AtomicBool::new(false)),
        None,
        Some(relay),
    );
    let qso_id = uuid::Uuid::new_v4();
    assert!(
        handle
            .enqueue(vec![NewUpload {
                qso_id,
                destination: UploadDestination::ClubLog,
                call: "K1ABC".into(),
                payload: "<CALL:5>K1ABC<EOR>".into(),
            }])
            .await
    );

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            while let Ok(message) = gateway_rx.try_recv() {
                let held = matches!(
                    message.message_type,
                    crate::message_bus::MessageType::QsoUploadState {
                        state: pancetta_protocol::QsoLoggedState::Held,
                        ..
                    }
                );
                super::super::remote_gateway::pump_bus_message_for_tests(
                    &message.message_type,
                    &event_tx,
                    &snapshot,
                )
                .await;
                if held {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("held upload state reaches the gateway within one second");

    drain_read_stream(&mut events, &mut session, &ctx, || NOW);
    let frames = envs_to(&outbound.lock().unwrap(), CLIENT_KEY_ID);
    let result = if frames.len() > before {
        Some(client_decrypt_json(
            &mut transports[0],
            frames.last().unwrap(),
        ))
    } else {
        None
    };
    stop_upload_outbox(Some(handle), Some(worker), timing).await;
    result.map(|frame| {
        assert_eq!(frame["event"]["qsoId"], qso_id.to_string());
        frame
    })
}

#[tokio::test]
async fn held_upload_reaches_status_peer_as_qso_logged() {
    let frame = held_upload_frame(true)
        .await
        .expect("status peer receives frame");
    assert_eq!(frame["frame"], "event");
    assert_eq!(frame["event"]["event"], "qsoLogged");
    assert_eq!(frame["event"]["destination"], "clublog");
    assert_eq!(frame["event"]["state"], "held");
}

#[tokio::test]
async fn qso_logged_withheld_from_peer_without_status_capability() {
    assert!(held_upload_frame(false).await.is_none());
}
