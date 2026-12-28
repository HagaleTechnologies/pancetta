//! Refresh tests: fetch, validate, install (PAN-575).
//!
//! Every HTTP test binds loopback and names its endpoint explicitly; no
//! test ever reaches ARRL.

use super::*;
use crate::test_support::{serve_chunked, serve_recorded, TRUNCATED_BODY};
use std::time::SystemTime;

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/lotw-user-activity.csv"
));

/// A complete `200 OK` carrying `body` as `text/csv`.
fn raw_csv(content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn cache_with_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(cache_path(dir.path()), FIXTURE.as_bytes()).unwrap();
    dir
}

fn mtime(path: &std::path::Path) -> SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

/// The saved copy must survive byte for byte, with its mtime and its
/// lookups, through a rejected download.
#[tokio::test]
async fn rejected_download_preserves_cache() {
    let over_limit: &'static [u8] = vec![b'D'; MAX_CSV_BYTES + 1].leak();
    let later_row = format!("{FIXTURE}GARBAGE ROW\n");
    let html = "<html><body><h1>Temporary Error</h1></body></html>";
    let cases: Vec<(&str, String)> = vec![
        // HTTP 200 with an HTML error page: the first row fails validation.
        ("html error page", raw_csv("text/html", html)),
        // A declared Content-Length over the 16 MiB cap: never read.
        (
            "declared length over the cap",
            "HTTP/1.1 200 OK\r\nContent-Length: 16777217\r\nConnection: close\r\n\r\n".to_string(),
        ),
        // A body read failure after the status line.
        ("truncated body", TRUNCATED_BODY.to_string()),
        // A malformed row after a valid first row.
        ("malformed later row", raw_csv("text/csv", &later_row)),
    ];
    for (what, response) in cases {
        let dir = cache_with_fixture();
        let csv = cache_path(dir.path());
        let before = std::fs::read(&csv).unwrap();
        let before_mtime = mtime(&csv);
        let table_before = load_saved(dir.path()).unwrap();
        let (addr, _targets) = serve_recorded(vec![response]);
        let client = LotwActivityClient::with_mock_base_url(&format!("http://{addr}/")).unwrap();
        let err = refresh(&client, dir.path()).await.unwrap_err();
        assert!(err.to_string().len() > 0, "{what}: unrendered error");
        assert_eq!(std::fs::read(&csv).unwrap(), before, "{what}: bytes");
        assert_eq!(mtime(&csv), before_mtime, "{what}: mtime");
        let table_after = load_saved(dir.path()).unwrap();
        assert_eq!(
            table_after.last_upload_day("DL1ABC"),
            table_before.last_upload_day("DL1ABC"),
            "{what}: lookup"
        );
    }

    // A chunked body over the cap is rejected too, after streaming.
    let dir = cache_with_fixture();
    let csv = cache_path(dir.path());
    let before = std::fs::read(&csv).unwrap();
    let (addr, handle) = serve_chunked("HTTP/1.1 200 OK", over_limit, 0);
    let client = LotwActivityClient::with_mock_base_url(&format!("http://{addr}/")).unwrap();
    let err = refresh(&client, dir.path()).await.unwrap_err();
    assert!(err.to_string().contains("too large"), "chunked: {err}");
    assert_eq!(std::fs::read(&csv).unwrap(), before, "chunked: bytes");
    drop(handle);

    // The split install operation must also enforce the cap on its input.
    let err = install_download(dir.path(), over_limit.to_vec())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds"), "install: {err}");
    assert_eq!(std::fs::read(&csv).unwrap(), before, "install: bytes");
}

/// A successful refresh installs the complete CSV and returns its table.
#[tokio::test]
async fn refresh_installs_a_valid_csv() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, targets) = serve_recorded(vec![raw_csv("text/csv", FIXTURE)]);
    let client = LotwActivityClient::with_mock_base_url(&format!("http://{addr}/")).unwrap();
    let table = refresh(&client, dir.path()).await.unwrap();
    assert_eq!(table.len(), 5);
    assert_eq!(
        table.last_upload_day("DL1ABC"),
        Some(day_number(2026, 12, 7))
    );
    assert_eq!(
        std::fs::read(cache_path(dir.path())).unwrap(),
        FIXTURE.as_bytes()
    );
    assert_eq!(*targets.lock().unwrap(), vec!["/".to_string()]);
}

/// The attempt stamp is written atomically and readable back.
#[tokio::test]
async fn attempt_stamp_is_written_atomically() {
    let dir = tempfile::tempdir().unwrap();
    write_attempt_stamp(dir.path()).await.unwrap();
    let stamp = attempt_path(dir.path());
    assert!(stamp.exists());
    assert_eq!(std::fs::read(&stamp).unwrap(), b"");
    assert!(mtime(&stamp) <= SystemTime::now());
}

#[test]
fn stamp_and_install_yield_while_the_blocking_thread_is_busy() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (release, hold) = tokio::sync::oneshot::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || hold.blocking_recv());
        let mut stamp = std::pin::pin!(write_attempt_stamp(dir.path()));
        let mut install = std::pin::pin!(install_download(dir.path(), FIXTURE.as_bytes().to_vec()));
        let stamp_pending = futures_util::poll!(&mut stamp).is_pending();
        let install_pending = futures_util::poll!(&mut install).is_pending();
        let stamp_exists = attempt_path(dir.path()).exists();
        let cache_exists = cache_path(dir.path()).exists();

        release.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        assert!(stamp_pending && !stamp_exists);
        assert!(install_pending && !cache_exists);
        stamp.await.unwrap();
        install.await.unwrap();
    });
}

/// A non-loopback or HTTPS mock URL is refused before any request.
#[tokio::test]
async fn mock_url_refuses_non_loopback() {
    assert!(LotwActivityClient::with_mock_base_url("http://lotw.arrl.org/").is_err());
    assert!(LotwActivityClient::with_mock_base_url("https://127.0.0.1/x").is_err());
    assert!(LotwActivityClient::with_mock_base_url("not-a-url").is_err());
}
