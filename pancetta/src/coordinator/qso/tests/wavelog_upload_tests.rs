//! PAN-570 scenario 1: a completed QSO reaches the operator's Wavelog server
//! as one ADIF import, through the real subscriber, worker and client.
use super::cqdx_upload_tests::metadata_with_call;

#[tokio::test]
async fn pan570_completed_qso_posts_one_adif_record_to_wavelog() {
    use super::super::upload_outbox::{self, OutboxTiming, UploadHealth};
    use pancetta_dx::upload_outbox::{OutboxStore, RetrySchedule};
    use pancetta_tui::upload_status::{UploadState, UploadTarget};
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "wl2_0123456789abcdef";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/index.php/api/v2/qso"))
        .respond_with(ResponseTemplate::new(201).set_body_raw(
            r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#,
            "application/json",
        ))
        .mount(&server)
        .await;
    let wavelog_cfg = pancetta_config::network::WavelogConfig {
        enabled: true,
        url: server.uri(),
        token: TOKEN.into(),
        station_profile_id: 1,
        allow_private_targets: true,
    };
    let clients = upload_outbox::build_logbook_clients(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &Default::default(),
        "K5ARH",
        &Default::default(),
        &wavelog_cfg,
    );
    assert!(clients.wavelog.is_some());
    let dir = tempfile::tempdir().unwrap();
    let statuses = super::super::qso_upload_status::UploadStatusRegistry::shared();
    let shutdown = Arc::new(AtomicBool::new(false));
    let path = dir.path().join("queue.json");
    let (handle, task) = upload_outbox::start_upload_outbox(
        path.clone(),
        Arc::new(clients),
        RetrySchedule::new(3, 10, 40, 2.0, 0.0, Duration::from_millis(100)),
        OutboxTiming::PRODUCTION,
        Arc::new(Mutex::new(UploadHealth::default())),
        None,
        shutdown.clone(),
        Some(statuses.clone()),
        None,
    );
    let (tx, rx) = tokio::sync::broadcast::channel(4);
    super::start_qso_upload_subscriber(
        Some(handle.clone()),
        Default::default(),
        100,
        false,
        rx,
        shutdown.clone(),
        Arc::new(crate::priority_evaluator::CachedStationLookup::new()),
        None,
        statuses.clone(),
        None,
    );
    let metadata = metadata_with_call(Some("DL1ABC"));
    let uuid = metadata.qso_id;
    tx.send(pancetta_qso::QsoEvent::QsoCompleted {
        qso_id: uuid,
        metadata,
        state_history: vec![],
        messages: vec![],
    })
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let accepted = statuses.lock().unwrap().snapshot().iter().any(|s| {
                s.uuid == uuid.to_string()
                    && s.state(UploadTarget::Wavelog) == Some(UploadState::Accepted)
            });
            if accepted && OutboxStore::open(path.clone()).0.entries().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the contact is accepted by Wavelog and leaves the outbox");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "exactly one request");
    let request = &requests[0];
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url.path(), "/index.php/api/v2/qso");
    assert_eq!(
        request
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["import_type"], "adif");
    assert_eq!(body["station_profile_id"], 1);
    let adif = body["adif"].as_str().unwrap();
    assert!(adif.contains("<CALL:6>DL1ABC"), "{adif}");
    assert!(adif.trim_end().ends_with("<EOR>"), "{adif}");

    shutdown.store(true, Ordering::Release);
    drop(tx);
    drop(handle);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}
