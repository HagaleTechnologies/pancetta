//! LoTW activity lifecycle tests: startup load, weekly floor, refresh and
//! shutdown (PAN-575). All HTTP is loopback (wiremock) with invented data.

use super::*;
use pancetta_dx::lotw_activity::{cache_path, day_number};
use std::io::{self, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The invented fixture; 2026-12-27 is the fixed "today".
const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/lotw-user-activity.csv"
));

/// A time helper: 2026-12-27 00:00:00 UTC plus `secs`.
fn at(secs: i64) -> UtcTimestamp {
    UtcTimestamp::from_second(NOW_0 + secs).unwrap()
}

/// 2026-12-27 00:00:00 UTC in epoch seconds.
const NOW_0: i64 = 1_798_329_600;

fn today_day() -> i32 {
    day_number(2026, 12, 27)
}

fn task_with(dir: &std::path::Path, server: &MockServer) -> LotwActivityTask {
    let client = LotwActivityClient::with_mock_base_url(&format!("{}/", server.uri()))
        .expect("loopback mock URL");
    LotwActivityTask::new(client, dir.to_path_buf(), new_shared())
}

/// Write `bytes` and set its mtime to `secs` after the epoch.
fn write_at(path: &std::path::Path, bytes: &[u8], secs: i64) {
    std::fs::write(path, bytes).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_times(
        std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(secs as u64)),
    )
    .unwrap();
}

/// Mount a `200 OK` CSV response, expected `n` times.
async fn mount_csv(server: &MockServer, body: String, n: u64) {
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(n)
        .mount(server)
        .await;
}

#[derive(Clone, Default)]
struct WarningCapture(Arc<Mutex<Vec<u8>>>);

impl Write for WarningCapture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn fire(task: &mut LotwActivityTask) -> LotwFired {
    task.fire(&AtomicBool::new(false)).await
}

/// AC3: a valid three-day-old saved file publishes its table and sends no
/// request.
#[tokio::test]
async fn fresh_cache_is_published_without_get() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    // A response that must never be used: expected zero times.
    mount_csv(&server, FIXTURE.to_string(), 0).await;

    let mut task = task_with(dir.path(), &server);
    assert!(!task.initialize_from_disk(at(0)).await);
    assert!(task.table().is_none());

    // A saved copy written three days before "now".
    write_at(
        &cache_path(dir.path()),
        FIXTURE.as_bytes(),
        NOW_0 - 3 * 86_400,
    );
    tokio::time::pause();
    assert!(task.initialize_from_disk(at(0)).await);
    let table = task.table().expect("the saved copy is published");
    assert_eq!(
        table.last_upload_day("DL1ABC"),
        Some(day_number(2026, 12, 7))
    );

    // Not due for another four days; no request is sent.
    assert_eq!(
        fire(&mut task).await,
        LotwFired::NotDue {
            retry_in_secs: 4 * 86_400
        }
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
    // The published table still answers.
    assert!(task.table().is_some());
}

/// The production initialization path carries the saved copy's freshness
/// into the task: a valid, fresh CSV with no attempt stamp (for example a
/// restored cache) delays the first attempt by its own mtime instead of
/// downloading again at once.
#[tokio::test]
async fn production_initialization_carries_saved_freshness_into_the_task() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    // A response that must never be used: expected zero times.
    mount_csv(&server, FIXTURE.to_string(), 0).await;

    // A saved copy written three days before "now"; no attempt stamp.
    write_at(
        &cache_path(dir.path()),
        FIXTURE.as_bytes(),
        NOW_0 - 3 * 86_400,
    );

    // Production initializes the deadline from the saved copy even
    // without a persisted attempt stamp.
    let mut task = task_with(dir.path(), &server);
    tokio::time::pause();
    assert!(
        task.initialize_from_disk(at(0)).await,
        "the saved copy is usable"
    );

    // The cache's own freshness is the delay: not due for another four
    // days, and no request is sent.
    assert_eq!(
        fire(&mut task).await,
        LotwFired::NotDue {
            retry_in_secs: 4 * 86_400
        }
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn fresh_cache_deadline_uses_elapsed_time_after_startup() {
    let dir = tempfile::tempdir().unwrap();
    let csv = cache_path(dir.path());
    let server = MockServer::start().await;
    mount_csv(&server, FIXTURE.to_string(), 1).await;
    write_at(&csv, FIXTURE.as_bytes(), NOW_0 - 3 * 86_400);
    tokio::time::pause();

    let mut task = task_with(dir.path(), &server);
    assert!(task.initialize_from_disk(at(0)).await);
    // A change in apparent wall-clock age must not change the deadline
    // already derived from the startup mtime.
    write_at(&csv, FIXTURE.as_bytes(), NOW_0 - 10 * 86_400);
    tokio::time::advance(Duration::from_secs(4 * 86_400 - 1)).await;
    assert_eq!(
        fire(&mut task).await,
        LotwFired::NotDue { retry_in_secs: 1 }
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    assert_eq!(fire(&mut task).await, LotwFired::Refreshed);
}

/// AC4: an HTML error page keeps the CSV bytes, mtime and lookups, and
/// warns once for the attempt.
#[tokio::test]
async fn html_refresh_keeps_cache_and_warns_once() {
    let dir = tempfile::tempdir().unwrap();
    let csv = cache_path(dir.path());
    let html = "<html><body><h1>Temporary Error</h1></body></html>";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/html")
                .set_body_string(html),
        )
        .expect(1)
        .mount(&server)
        .await;
    write_at(&csv, FIXTURE.as_bytes(), NOW_0 - 8 * 86_400);
    let before_mtime = std::fs::metadata(&csv).unwrap().modified().unwrap();

    let mut task = task_with(dir.path(), &server);
    assert!(task.initialize_from_disk(at(0)).await);
    // This test's current-thread runtime keeps the dispatcher in scope
    // when the worker emits the warning after the awaited refresh.
    let capture = WarningCapture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    assert!(matches!(fire(&mut task).await, LotwFired::Unavailable(_)));
    drop(guard);
    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(log.lines().count(), 1, "one warning: {log}");
    assert!(log.contains("WARN lotw.activity: LoTW activity refresh failed"));
    assert!(!log.contains("<html>"), "no response body logged");

    assert_eq!(std::fs::read(&csv).unwrap(), FIXTURE.as_bytes());
    assert_eq!(
        std::fs::metadata(&csv).unwrap().modified().unwrap(),
        before_mtime
    );
    // The saved copy is still used.
    let table = task.table().expect("the prior table stands");
    assert_eq!(
        table.last_upload_day("DL1ABC"),
        Some(day_number(2026, 12, 7))
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// AC6: disabled, replay, plain and headless never start the task.
#[test]
fn lotw_activity_starts_only_for_enabled_live_tui() {
    let mut config = pancetta_config::Config::default();
    assert_eq!(
        lotw_activity_start(&config, false, false, false),
        LotwActivityStart::Off
    );

    config.network.lotw_activity.enabled = true;
    assert_eq!(
        lotw_activity_start(&config, false, false, false),
        LotwActivityStart::Run
    );
    assert_eq!(
        lotw_activity_start(&config, true, false, false),
        LotwActivityStart::Replay
    );
    assert_eq!(
        lotw_activity_start(&config, false, true, false),
        LotwActivityStart::Plain
    );
    assert_eq!(
        lotw_activity_start(&config, false, false, true),
        LotwActivityStart::Headless
    );
}

/// AC7: a missing cache refreshes, installs and publishes.
#[tokio::test]
async fn successful_refresh_replaces_and_publishes() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    mount_csv(&server, FIXTURE.to_string(), 1).await;
    // No saved copy at all: nothing delays the first attempt.
    let mut task = task_with(dir.path(), &server);
    assert!(!task.initialize_from_disk(at(0)).await);
    assert_eq!(fire(&mut task).await, LotwFired::Refreshed);
    assert_eq!(
        std::fs::read(cache_path(dir.path())).unwrap(),
        FIXTURE.as_bytes()
    );
    let table = task.table().expect("the fresh copy is published");
    assert_eq!(table.len(), 5);
    assert_eq!(
        table.last_upload_day("DL1ABC"),
        Some(day_number(2026, 12, 7))
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    // The new copy is fresh: the next fire is not due for a week.
    assert!(matches!(fire(&mut task).await, LotwFired::NotDue { .. }));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// AC7: a failed attempt, then a restart with the same data directory,
/// holds the weekly floor — silence just before the boundary, due at it.
#[tokio::test]
async fn weekly_floor_survives_failed_refresh_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    // First the failure, then a good copy.
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(500).set_body_string("upstream broken"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_csv(&server, FIXTURE.to_string(), 1).await;

    // A valid but expired copy (10 days old) so the first attempt is due.
    write_at(
        &cache_path(dir.path()),
        FIXTURE.as_bytes(),
        NOW_0 - 10 * 86_400,
    );
    let mut first = task_with(dir.path(), &server);
    assert!(first.initialize_from_disk(at(0)).await);
    let fired = fire(&mut first).await;
    let LotwFired::Unavailable(warning) = &fired else {
        panic!("expected a failure, got {fired:?}");
    };
    assert!(warning.contains("HTTP 500"), "{warning}");

    // Backdate the stamp to the injected timeline: the stamp is exactly
    // an empty file whose mtime records the attempt, so this is what a
    // restart at `at(0)` would have persisted.
    write_at(
        &pancetta_dx::lotw_activity::attempt_path(dir.path()),
        b"",
        NOW_0,
    );
    assert!(matches!(fire(&mut first).await, LotwFired::NotDue { .. }));
    // A restart with the same data directory: the stamp's mtime is the
    // persisted state, so the floor holds.
    tokio::time::pause();
    let mut restarted = task_with(dir.path(), &server);
    assert!(restarted.initialize_from_disk(at(0)).await);
    tokio::time::advance(REFRESH_INTERVAL - Duration::from_secs(1)).await;
    assert_eq!(
        fire(&mut restarted).await,
        LotwFired::NotDue { retry_in_secs: 1 }
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "no second GET yet"
    );
    // Exactly at the seven-day boundary the attempt is due again, and a
    // good response installs it.
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    assert_eq!(fire(&mut restarted).await, LotwFired::Refreshed);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert_eq!(
        std::fs::read(cache_path(dir.path())).unwrap(),
        FIXTURE.as_bytes()
    );
}

/// AC12: initialization returns while the loopback server holds its
/// response, the saved snapshot stays queryable, and a pending GET is
/// cancelled by shutdown.
#[tokio::test]
async fn pending_get_does_not_hold_initialization() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    // A response held far beyond the loopback client's 2 s timeout.
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(FIXTURE)
                .set_delay(Duration::from_secs(30)),
        )
        .expect(1)
        .mount(&server)
        .await;

    // The saved copy loads and publishes while the response is held.
    write_at(
        &cache_path(dir.path()),
        FIXTURE.as_bytes(),
        NOW_0 - 10 * 86_400,
    );
    let mut task = task_with(dir.path(), &server);
    assert!(
        task.initialize_from_disk(at(0)).await,
        "the saved copy publishes without any request"
    );
    let table = task.table().expect("queryable while a GET is pending");
    assert!(table.is_recent("DL1ABC", today_day(), 365));

    // The loop exits on shutdown while its fire is pending (the mock
    // client's own timeout is 2 s, so a non-cancelled fire would fail the
    // 1.5 s bound below).
    let shutdown = Arc::new(AtomicBool::new(false));
    let loop_task = tokio::spawn(run_lotw_activity_loop(task, shutdown.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    shutdown.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_millis(1500), loop_task)
        .await
        .expect("shutdown cancels the pending GET")
        .unwrap();
}

/// An inaccessible stamp suppresses the request and reports the error.
#[tokio::test]
async fn stamp_errors_are_reported_not_swallowed() {
    let parent = tempfile::tempdir().unwrap();
    // An attempt stamp that cannot be written: the data directory itself
    // does not exist, so the temp file cannot be created.
    let dir = parent.path().join("no-such-data-dir");
    let server = MockServer::start().await;
    mount_csv(&server, FIXTURE.to_string(), 0).await;
    let mut task = task_with(&dir, &server);
    let fired = fire(&mut task).await;
    let LotwFired::Unavailable(warning) = &fired else {
        panic!("expected a stamp failure, got {fired:?}");
    };
    assert!(warning.contains("attempt stamp"), "{warning}");
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
}
