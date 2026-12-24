// PAN-570: Wavelog deliveries through the real client and the real worker.
use super::tests::{schedule, serve_sequence, wait_until, TIMING};
use super::*;
use pancetta_dx::upload_outbox::{UploadDestination::Wavelog, OUTBOX_FILE_NAME};
use pancetta_tui::upload_status::{TargetUploadStatus, UploadState, UploadTarget};

const TOKEN: &str = "wl2_0123456789abcdef";
const RECORD: &str = "<CALL:6>DL1ABC<QSO_DATE:8>20261222<TIME_ON:6>140211<EOR>";

fn wavelog_config(url: String) -> pancetta_config::network::WavelogConfig {
    pancetta_config::network::WavelogConfig {
        enabled: true,
        url,
        token: TOKEN.into(),
        station_profile_id: 1,
        allow_private_targets: true,
    }
}

fn created(body: &str) -> String {
    format!(
        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

fn status_line(line: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

/// The worker with a real Wavelog client against `addr`, one registered
/// DL1ABC contact, and the uploads queued.
struct WavelogRig {
    _dir: tempfile::TempDir,
    path: PathBuf,
    uuid: Uuid,
    health: Arc<std::sync::Mutex<UploadHealth>>,
    statuses: crate::coordinator::qso_upload_status::SharedUploadStatusRegistry,
    _handle: UploadOutboxHandle,
}

impl WavelogRig {
    async fn start(addr: std::net::SocketAddr) -> Self {
        let wavelog = build_wavelog_client(
            &wavelog_config(format!("http://{addr}")),
            crate::coordinator::target_guard::system_lookup(),
        )
        .expect("an opted-in loopback Wavelog builds a client");
        let clients = LogbookClients {
            lotw: None,
            clublog: None,
            qrz: None,
            eqsl: None,
            cqdx: None,
            wavelog: Some(wavelog),
        };
        assert_eq!(clients.destinations(), vec![Wavelog]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OUTBOX_FILE_NAME);
        let health = Arc::new(std::sync::Mutex::new(UploadHealth::default()));
        let statuses = crate::coordinator::qso_upload_status::UploadStatusRegistry::shared();
        let uuid = Uuid::new_v4();
        statuses.lock().unwrap().register(
            &uuid.to_string(),
            "DL1ABC",
            vec![(UploadTarget::Wavelog, TargetUploadStatus::pending("queued"))],
        );
        let handle = start_upload_outbox(
            path.clone(),
            Arc::new(clients),
            schedule(),
            TIMING,
            health.clone(),
            None,
            Arc::new(AtomicBool::new(false)),
            Some(statuses.clone()),
            None,
        )
        .0;
        assert!(
            handle
                .enqueue(vec![NewUpload {
                    qso_id: uuid,
                    destination: Wavelog,
                    call: "DL1ABC".into(),
                    payload: RECORD.into(),
                }])
                .await
        );
        Self {
            _dir: dir,
            path,
            uuid,
            health,
            statuses,
            _handle: handle,
        }
    }

    fn state(&self) -> Option<(UploadState, String)> {
        self.statuses
            .lock()
            .unwrap()
            .snapshot()
            .iter()
            .find(|s| s.uuid == self.uuid.to_string())
            .and_then(|s| {
                s.targets
                    .iter()
                    .find(|(t, _)| *t == UploadTarget::Wavelog)
                    .map(|(_, st)| (st.state, st.reason.clone()))
            })
    }

    fn queue_is_empty(&self) -> bool {
        OutboxStore::open(self.path.clone()).0.is_empty()
    }
}

/// Long enough for every quick retry and one slow-lane retry to have run.
async fn wait_past_the_retry_schedule() {
    tokio::time::sleep(Duration::from_millis(10 + 20 + 40) + TIMING.slow_retry * 2).await;
}

#[tokio::test]
async fn pan570_wavelog_503_then_201_is_delivered_from_the_outbox() {
    let (addr, served) = serve_sequence(vec![
        status_line(
            "503 Service Unavailable",
            r#"{"error":{"code":"internal_error","message":"down"}}"#,
        ),
        created(r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#),
    ]);
    let rig = WavelogRig::start(addr).await;
    wait_until(|| *served.lock().unwrap() == 2).await;
    wait_until(|| rig.state().map(|s| s.0) == Some(UploadState::Accepted)).await;
    wait_until(|| rig.queue_is_empty()).await;
    assert_eq!(*served.lock().unwrap(), 2, "two requests in total");
}

#[tokio::test]
async fn pan570_wavelog_skipped_duplicate_is_uploaded_and_not_retried() {
    let (addr, served) = serve_sequence(vec![
        created(r#"{"data":{"parsed":1,"imported":0,"skipped":1,"messages":[]}}"#),
        // Would be answered only if the worker retried the duplicate.
        created(r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#),
    ]);
    let rig = WavelogRig::start(addr).await;
    wait_until(|| rig.state().map(|s| s.0) == Some(UploadState::Accepted)).await;
    wait_until(|| rig.queue_is_empty()).await;
    wait_past_the_retry_schedule().await;
    assert_eq!(*served.lock().unwrap(), 1, "a duplicate is never retried");
}

#[tokio::test]
async fn pan570_wavelog_401_stops_the_lane_with_an_authentication_error() {
    let unauthorized = status_line(
        "401 Unauthorized",
        r#"{"error":{"code":"invalid_token","message":"Invalid token"}}"#,
    );
    let (addr, served) = serve_sequence(vec![unauthorized.clone(), unauthorized]);
    let rig = WavelogRig::start(addr).await;
    wait_until(|| rig.state().map(|s| s.0) == Some(UploadState::Rejected)).await;
    let (_, reason) = rig.state().unwrap();
    assert!(reason.contains("login rejected"), "{reason}");
    let login_rejection = || {
        rig.health
            .lock()
            .unwrap()
            .destinations
            .iter()
            .find(|d| d.destination == Wavelog)
            .and_then(|d| d.login_rejected.clone())
    };
    wait_until(|| login_rejection().is_some()).await;
    let login_text = login_rejection().expect("Wavelog carries a login rejection");
    assert!(
        login_text.contains("Wavelog authentication failed"),
        "{login_text}"
    );
    assert!(!login_text.contains(TOKEN));
    wait_past_the_retry_schedule().await;
    assert_eq!(*served.lock().unwrap(), 1, "no retry loop after a 401");
    let (store, quarantine) = OutboxStore::open(rig.path.clone());
    assert!(quarantine.is_none());
    assert_eq!(store.entries().len(), 1, "the contact is kept, not dropped");
    assert_eq!(store.entries()[0].destination, Wavelog);
}

#[tokio::test]
async fn pan570_queue_file_never_holds_the_wavelog_token() {
    let (addr, served) = serve_sequence(vec![status_line(
        "503 Service Unavailable",
        &format!(r#"{{"error":{{"code":"internal_error","message":"echo {TOKEN}"}}}}"#),
    )]);
    let rig = WavelogRig::start(addr).await;
    wait_until(|| *served.lock().unwrap() == 1).await;
    wait_until(|| {
        OutboxStore::open(rig.path.clone())
            .0
            .entries()
            .first()
            .is_some_and(|e| e.attempts >= 1)
    })
    .await;
    let bytes = std::fs::read_to_string(&rig.path).unwrap();
    assert!(bytes.contains("DL1ABC"), "the queued record is on disk");
    assert!(!bytes.contains(TOKEN), "the token is never queued: {bytes}");
    assert!(!bytes.contains("station_profile_id"));
}

#[tokio::test]
async fn pan570_wavelog_client_applies_the_private_target_guard() {
    for allow_private_targets in [false, true] {
        let (addr, served) = serve_sequence(vec![created(
            r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#,
        )]);
        let resolved = addr;
        let lookup: crate::coordinator::target_guard::TargetLookup =
            Arc::new(move |_name| Box::pin(async move { Ok(vec![resolved]) }));
        let builder = crate::coordinator::target_guard::guard_builder(
            reqwest::Client::builder(),
            allow_private_targets,
            lookup,
        );
        let client = pancetta_dx::WavelogClient::new(
            &format!("http://log.example.com:{}", addr.port()),
            TOKEN.into(),
            1,
            builder,
        )
        .unwrap();
        let result = client.upload_adif(RECORD).await;
        if allow_private_targets {
            assert_eq!(result.unwrap(), pancetta_dx::QsoUploadOutcome::Logged);
            assert_eq!(*served.lock().unwrap(), 1);
        } else {
            let error = result.expect_err("a public name resolving to loopback is refused");
            assert!(!error.upload_failure_text().contains(TOKEN));
            // Retrying cannot help: the lane stops and the text names the fix.
            assert_eq!(
                error.upload_failure_class(),
                pancetta_dx::UploadFailureClass::LoginRejected
            );
            assert!(
                error
                    .upload_failure_text()
                    .contains("network.wavelog.allow_private_targets"),
                "{}",
                error.upload_failure_text()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(*served.lock().unwrap(), 0, "the guard never connects");
        }
    }
}

/// A `tracing` writer into a shared buffer.
#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[test]
fn pan570_unvalidated_private_wavelog_url_builds_no_client() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let mut cfg = wavelog_config("http://192.168.1.20".into());
    cfg.allow_private_targets = false;
    let clients = tracing::subscriber::with_default(subscriber, || {
        build_logbook_clients(
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            "K1ABC",
            &Default::default(),
            &cfg,
        )
    });
    assert!(clients.wavelog.is_none(), "no client for a refused target");
    assert!(clients.destinations().is_empty());
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("network.wavelog.allow_private_targets"),
        "{logs}"
    );
    assert!(logs.contains("Wavelog upload disabled"), "{logs}");
    assert!(!logs.contains(TOKEN), "{logs}");
    assert!(!logs.contains("192.168.1.20"), "{logs}");
}
