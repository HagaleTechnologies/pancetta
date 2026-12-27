use super::cqdx_upload_tests::metadata_with_call;
use super::*;

#[tokio::test]
async fn pan576_local_writer_logs_autonomous_contact_marked() {
    let dir = tempfile::tempdir().unwrap();
    let adif = dir.path().join("qsos.adi");
    let manager = super::replay_local_log_tests::manager();
    let subscribers = AdifSubscribers::new();
    let (writer, logger, seed) = start_local_qso_log_writers(
        false,
        &adif,
        &dir.path().join("qso.db"),
        100,
        false,
        &Default::default(),
        &manager,
        &subscribers,
    )
    .await;
    super::replay_local_log_tests::complete_one_qso(&manager).await;
    assert_eq!(
        super::replay_local_log_tests::wait_for_adif_record(&adif).await,
        1
    );
    assert!(std::fs::read_to_string(&adif)
        .unwrap()
        .contains("<APP_PANCETTA_AUTO:4>true"));
    subscribers.stop(std::time::Duration::from_secs(2)).await;
    drop(writer);
    drop(logger);
    if let LocalIndex::Ready(db) = seed {
        db.close().await;
    }
}

#[tokio::test]
async fn pan576_upload_records_carry_no_local_only_field() {
    use super::super::upload_outbox::{
        self, Delivery, OutboxTiming, OutboxTransport, UploadHealth,
    };
    use pancetta_dx::upload_outbox::{RetrySchedule, UploadDestination};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    struct RecordingTransport(Arc<Mutex<Vec<(UploadDestination, String)>>>);
    impl OutboxTransport for RecordingTransport {
        fn destinations(&self) -> Vec<UploadDestination> {
            vec![
                UploadDestination::ClubLog,
                UploadDestination::QrzLogbook,
                UploadDestination::Eqsl,
                UploadDestination::Lotw,
                UploadDestination::Wavelog,
            ]
        }
        async fn deliver(&self, destination: UploadDestination, payload: String) -> Delivery {
            self.0.lock().unwrap().push((destination, payload));
            Delivery::Accepted {
                duplicate: false,
                remote_id: None,
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let payloads = Arc::new(Mutex::new(Vec::new()));
    let statuses = super::super::qso_upload_status::UploadStatusRegistry::shared();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (handle, task) = upload_outbox::start_upload_outbox(
        dir.path().join("queue.json"),
        Arc::new(RecordingTransport(payloads.clone())),
        RetrySchedule::new(3, 5, 20, 2.0, 0.0, std::time::Duration::from_millis(100)),
        OutboxTiming::PRODUCTION,
        Arc::new(Mutex::new(UploadHealth::default())),
        None,
        shutdown.clone(),
        Some(statuses.clone()),
        None,
    );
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
        statuses,
        None,
    );
    let mut metadata = metadata_with_call(Some("DL1ABC"));
    metadata
        .tags
        .insert("APP_PANCETTA_AUTO".into(), "true".into());
    tx.send(pancetta_qso::QsoEvent::QsoCompleted {
        qso_id: metadata.qso_id,
        metadata,
        state_history: vec![],
        messages: vec![],
    })
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while payloads.lock().unwrap().len() < 5 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let payloads = payloads.lock().unwrap().clone();
    assert_eq!(payloads.len(), 5);
    for destination in [
        UploadDestination::ClubLog,
        UploadDestination::QrzLogbook,
        UploadDestination::Eqsl,
        UploadDestination::Lotw,
        UploadDestination::Wavelog,
    ] {
        assert_eq!(
            payloads.iter().filter(|(d, _)| *d == destination).count(),
            1
        );
    }
    for (destination, payload) in &payloads {
        assert!(
            payload.contains("<CALL:6>DL1ABC"),
            "{destination:?}: {payload}"
        );
        assert!(!payload.to_ascii_uppercase().contains("APP_PANCETTA_AUTO"));
    }
    shutdown.store(true, Ordering::Release);
    drop(tx);
    drop(handle);
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn pan576_cqdx_record_carries_no_local_only_field() {
    let mut metadata = metadata_with_call(Some("DL1ABC"));
    metadata
        .tags
        .insert("APP_PANCETTA_AUTO".into(), "true".into());
    let record = cqdx_record_from_metadata(&metadata).unwrap();
    assert!(!serde_json::to_string(&record)
        .unwrap()
        .contains("APP_PANCETTA_AUTO"));
}
