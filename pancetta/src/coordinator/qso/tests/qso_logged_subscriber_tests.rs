use super::cqdx_upload_tests::metadata_with_call;
use super::*;
use crate::coordinator::qso_logged::QsoLoggedRelay;
use crate::coordinator::upload_outbox::{
    start_upload_outbox, stop_upload_outbox, Delivery, OutboxTiming, OutboxTransport, UploadHealth,
};
use crate::message_bus::{ComponentId, MessageBus, MessageType};
use pancetta_dx::upload_outbox::{RetrySchedule, UploadDestination};
use pancetta_protocol::QsoLoggedState;
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use std::time::Duration;

struct AcceptingTransport(Vec<UploadDestination>);

impl OutboxTransport for AcceptingTransport {
    fn destinations(&self) -> Vec<UploadDestination> {
        self.0.clone()
    }

    async fn deliver(&self, _: UploadDestination, _: String) -> Delivery {
        Delivery::Accepted {
            duplicate: false,
            remote_id: None,
        }
    }
}

async fn completion_events(
    destinations: Vec<UploadDestination>,
    call: Option<&str>,
    close_queue: bool,
    expected: usize,
) -> (String, Vec<(String, UploadDestination, QsoLoggedState)>) {
    let bus = MessageBus::new(64).unwrap();
    let (_gateway_tx, gateway_rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let relay = QsoLoggedRelay::new(bus, Arc::new(AtomicBool::new(true)));
    let dir = tempfile::tempdir().unwrap();
    let timing = OutboxTiming {
        slow_retry: Duration::from_millis(200),
        drain_spacing: Duration::from_millis(5),
        tick: Duration::from_millis(5),
        shutdown_grace: Duration::from_millis(100),
        persist_retry: Duration::from_millis(5),
        persist_retry_cap: Duration::from_millis(20),
    };
    let shutdown = Arc::new(AtomicBool::new(false));
    let statuses = super::super::qso_upload_status::UploadStatusRegistry::shared();
    let (handle, worker) = start_upload_outbox(
        dir.path().join("queue.json"),
        Arc::new(AcceptingTransport(destinations)),
        RetrySchedule::new(3, 10, 40, 2.0, 0.0, timing.slow_retry),
        timing,
        Arc::new(Mutex::new(UploadHealth::default())),
        None,
        shutdown.clone(),
        Some(statuses.clone()),
        Some(relay.clone()),
    );
    let mut worker = Some(worker);
    if close_queue {
        let task = worker.take().unwrap();
        task.abort();
        let _ = task.await;
    }
    let (tx, rx) = tokio::sync::broadcast::channel(4);
    start_qso_upload_subscriber(
        Some(handle.clone()),
        Default::default(),
        100,
        false,
        rx,
        shutdown.clone(),
        Arc::new(crate::priority_evaluator::CachedStationLookup::new()),
        None,
        statuses.clone(),
        Some(relay),
    );
    let metadata = metadata_with_call(call);
    let qso_id = metadata.qso_id.to_string();
    tx.send(pancetta_qso::QsoEvent::QsoCompleted {
        qso_id: metadata.qso_id,
        metadata,
        state_history: vec![],
        messages: vec![],
    })
    .unwrap();
    let mut observed = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            while let Ok(message) = gateway_rx.try_recv() {
                if let MessageType::QsoUploadState {
                    qso_id,
                    destination,
                    state,
                    ..
                } = message.message_type
                {
                    observed.push((qso_id, destination, state));
                }
            }
            let registered = statuses
                .lock()
                .unwrap()
                .snapshot()
                .iter()
                .any(|s| s.uuid == qso_id);
            if registered && observed.len() >= expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("completion upload events arrive");
    if expected == 0 {
        assert!(
            gateway_rx.try_recv().is_err(),
            "disabled uploads send no event"
        );
    }
    shutdown.store(true, std::sync::atomic::Ordering::Release);
    drop(tx);
    if !close_queue {
        stop_upload_outbox(Some(handle), worker.take(), timing).await;
    } else {
        drop(handle);
    }
    (qso_id, observed)
}

#[tokio::test]
async fn completion_sends_queued_per_destination_before_worker_results() {
    use UploadDestination::{ClubLog, Eqsl};
    let (qso_id, events) = completion_events(vec![ClubLog, Eqsl], Some("K1ABC"), false, 4).await;
    assert!(events.iter().all(|(id, _, _)| *id == qso_id));
    assert_eq!(events[0], (qso_id.clone(), ClubLog, QsoLoggedState::Queued));
    assert_eq!(events[1], (qso_id.clone(), Eqsl, QsoLoggedState::Queued));
    assert!(events[2..]
        .iter()
        .all(|(_, _, state)| *state == QsoLoggedState::Uploaded));
}

#[tokio::test]
async fn unbuildable_cqdx_record_sends_held_for_cqdx() {
    use UploadDestination::Cqdx;
    let (qso_id, events) = completion_events(vec![Cqdx], None, false, 2).await;
    assert_eq!(
        events,
        vec![
            (qso_id.clone(), Cqdx, QsoLoggedState::Queued),
            (qso_id, Cqdx, QsoLoggedState::Held),
        ]
    );
}

#[tokio::test]
async fn closed_queue_sends_held_per_destination() {
    use UploadDestination::{ClubLog, Eqsl};
    let (qso_id, events) = completion_events(vec![ClubLog, Eqsl], Some("K1ABC"), true, 4).await;
    assert_eq!(
        events,
        vec![
            (qso_id.clone(), ClubLog, QsoLoggedState::Queued),
            (qso_id.clone(), Eqsl, QsoLoggedState::Queued),
            (qso_id.clone(), ClubLog, QsoLoggedState::Held),
            (qso_id, Eqsl, QsoLoggedState::Held),
        ]
    );
}

#[tokio::test]
async fn uploads_disabled_sends_no_qso_logged() {
    let (_, events) = completion_events(vec![], Some("K1ABC"), false, 0).await;
    assert!(events.is_empty());
}
