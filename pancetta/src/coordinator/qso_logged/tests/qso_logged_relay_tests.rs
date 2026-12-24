use super::*;
use crate::message_bus::ComponentId;

#[test]
fn wire_state_maps_every_upload_state() {
    assert_eq!(
        wire_state(UploadState::Pending),
        Some(QsoLoggedState::Queued)
    );
    assert_eq!(
        wire_state(UploadState::Accepted),
        Some(QsoLoggedState::Uploaded)
    );
    assert_eq!(
        wire_state(UploadState::Rejected),
        Some(QsoLoggedState::Held)
    );
    assert_eq!(wire_state(UploadState::Failed), Some(QsoLoggedState::Held));
    assert_eq!(wire_state(UploadState::Unknown), None);
}

#[test]
fn wire_destination_names() {
    let names: Vec<_> = UploadDestination::ALL
        .into_iter()
        .filter_map(wire_destination)
        .collect();
    assert_eq!(names, ["clublog", "qrz", "eqsl", "cqdx", "lotw"]);
    // PAN-570: the frame's fixed name list never gains Wavelog.
    assert_eq!(wire_destination(UploadDestination::Wavelog), None);
}

#[tokio::test]
async fn pan570_wavelog_changes_never_reach_the_gateway() {
    let (relay, rx, _) = setup().await;
    for state in [
        QsoLoggedState::Queued,
        QsoLoggedState::Uploaded,
        QsoLoggedState::Held,
    ] {
        relay
            .send(QsoLoggedChange::new(
                "one".to_string(),
                UploadDestination::Wavelog,
                state,
                None,
            ))
            .await;
    }
    assert_eq!(rx.len(), 0, "no Wavelog change reaches the gateway");
    assert!(
        relay.last_sent.lock().unwrap().is_empty(),
        "a Wavelog change takes no dedupe slot"
    );
    // A named destination still flows through the same relay.
    relay.send(change("one", QsoLoggedState::Queued)).await;
    assert_eq!(rx.len(), 1);
}

async fn setup() -> (
    QsoLoggedRelay,
    crossbeam_channel::Receiver<crate::message_bus::ComponentMessage>,
    Arc<AtomicBool>,
) {
    let bus = MessageBus::new(16).unwrap();
    let (_, rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let enabled = Arc::new(AtomicBool::new(true));
    (QsoLoggedRelay::new(bus, enabled.clone()), rx, enabled)
}

fn change(id: &str, state: QsoLoggedState) -> QsoLoggedChange {
    QsoLoggedChange::new(id.to_string(), UploadDestination::Cqdx, state, None)
}

#[tokio::test]
async fn unchanged_state_is_not_resent() {
    let (relay, rx, _) = setup().await;
    relay.send(change("one", QsoLoggedState::Queued)).await;
    relay.send(change("one", QsoLoggedState::Queued)).await;
    assert_eq!(rx.len(), 1);
}

#[tokio::test]
async fn changed_state_is_sent() {
    let (relay, rx, _) = setup().await;
    relay.send(change("one", QsoLoggedState::Queued)).await;
    relay.send(change("one", QsoLoggedState::Uploaded)).await;
    assert_eq!(rx.len(), 2);
}

#[tokio::test]
async fn dedup_memory_is_bounded() {
    let (relay, _rx, _) = setup().await;
    for i in 0..=QSO_LOGGED_DEDUP_CAPACITY {
        relay
            .send(change(&i.to_string(), QsoLoggedState::Queued))
            .await;
    }
    assert_eq!(
        relay.last_sent.lock().unwrap().len(),
        QSO_LOGGED_DEDUP_CAPACITY
    );
}

#[tokio::test]
async fn no_message_when_display_feed_disabled() {
    let (relay, rx, enabled) = setup().await;
    enabled.store(false, std::sync::atomic::Ordering::Relaxed);
    relay.send(change("one", QsoLoggedState::Queued)).await;
    assert!(rx.is_empty());
}
