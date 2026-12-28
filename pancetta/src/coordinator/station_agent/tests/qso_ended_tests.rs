use super::tests::{
    client_decrypt_json, client_device, envs_to, fresh_ctx, hand_session, CLIENT_KEY_ID, NOW,
};
use super::*;
use crate::coordinator::qso_ended::{self, QsoEndedChange};
use crate::message_bus::{ComponentId, MessageBus};
use pancetta_protocol::{ServerEvent, StateSnapshot};
use std::sync::atomic::AtomicBool;

async fn qso_ended_frame(status_authorized: bool) -> Option<serde_json::Value> {
    let identity = AgentIdentity::generate();
    let mut ctx = fresh_ctx(
        &identity.key_id(),
        HashSet::from([CLIENT_KEY_ID.to_string()]),
    );
    ctx.peers.insert(
        CLIENT_KEY_ID.to_string(),
        if status_authorized {
            PeerCtx::authorized_until(vec!["status".into()], NOW + 60_000)
        } else {
            PeerCtx::unauthorized()
        },
    );
    let device = client_device();
    let (mut session, outbound, mut transports) = hand_session(&identity, &[&device]);
    let before = envs_to(&outbound.lock().unwrap(), CLIENT_KEY_ID).len();
    let bus = MessageBus::new(64).unwrap();
    let (_, rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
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
    qso_ended::send(
        &bus,
        &AtomicBool::new(true),
        QsoEndedChange::failed(
            "q1".into(),
            "K1ABC".into(),
            &pancetta_qso::QsoFailureReason::Timeout,
        ),
    )
    .await;
    let message = rx.try_recv().unwrap();
    super::super::remote_gateway::pump_bus_message_for_tests(
        &message.message_type,
        &event_tx,
        &snapshot,
    )
    .await;
    let mut events = Some(event_rx);
    drain_read_stream(&mut events, &mut session, &ctx, || NOW);
    let frames = envs_to(&outbound.lock().unwrap(), CLIENT_KEY_ID);
    (frames.len() > before).then(|| client_decrypt_json(&mut transports[0], frames.last().unwrap()))
}

#[tokio::test]
async fn qso_ended_reaches_status_peer() {
    let frame = qso_ended_frame(true)
        .await
        .expect("status peer receives event");
    assert_eq!(frame["frame"], "event");
    assert_eq!(frame["event"]["event"], "qsoEnded");
    assert_eq!(frame["event"]["qsoId"], "q1");
    assert_eq!(frame["event"]["outcome"], "timedOut");
    assert_eq!(frame["event"]["reason"], "Timeout");
}

#[tokio::test]
async fn qso_ended_withheld_from_peer_without_status_capability() {
    assert!(qso_ended_frame(false).await.is_none());
}
