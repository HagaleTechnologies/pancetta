//! PAN-567: the coordinator creates one decode history, shares it, and
//! leaves it disabled under `--replay` and `enabled = false`.

use super::*;
use crate::coordinator::config_reload::ReloadApplyPlan;
use pancetta_config::Config;
use std::sync::atomic::AtomicBool;

async fn coordinator_in(
    home: &Path,
    config: Config,
    replay: bool,
    headless: bool,
) -> ApplicationCoordinator {
    let mut coordinator = ApplicationCoordinator::new(
        config,
        None,
        true, // no_audio
        headless,
        None, // no WAV
        replay.then(|| home.join("replay-input.wav")),
        None, // no test-tx
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        home.join("config.toml"),
        true,
        Some(home.to_path_buf()),
    )
    .await
    .expect("coordinator creation should succeed");
    coordinator.pancetta_home_override = Some(home.to_path_buf());
    coordinator
}

fn plant(dir: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    fs::write(
        &path,
        "200105_000000     7.074 Rx FT8     -1  0.0 1000 CQ K1ABC FN42\n",
    )
    .unwrap();
    path
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn sample_line(utc: UtcTimestamp) -> HistoryLine {
    let mut decode = DecodedMessage::new(
        pancetta_ft8::Ft8Message::from_text("CQ DL1ABC JO31"),
        -7.0,
        1.0,
        1450.0,
        0.2,
    );
    decode.text = "CQ DL1ABC JO31".to_string();
    HistoryLine::rx(utc, 14_074_000, pancetta_ft8::Protocol::Ft8, &decode)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_is_created_once_and_shared_by_decoder_and_tx_worker() {
    let home = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_in(home.path(), Config::default(), false, true).await;

    let first = coordinator.ensure_decode_history().await;
    let second = coordinator.ensure_decode_history().await;
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        first.dir(),
        Some(home.path().join(".pancetta").join("history").as_path())
    );

    coordinator.init_decode_handles();
    crate::coordinator::pipeline::register_decode_bus_channels(&coordinator.message_bus)
        .await
        .unwrap();
    // Twice: the supervisor-restart path reuses the same handle.
    coordinator.start_ft8_pipeline().await.unwrap();
    coordinator.start_ft8_pipeline().await.unwrap();
    assert!(Arc::ptr_eq(
        coordinator.decode_history.as_ref().unwrap(),
        &first
    ));
    coordinator
        .shutdown_signal
        .store(true, std::sync::atomic::Ordering::Release);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_mode_history_is_disabled_and_touches_nothing() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".pancetta").join("history");
    let planted = plant(&dir, "2020-01-ALL.TXT");
    let mut coordinator = coordinator_in(home.path(), Config::default(), true, true).await;
    assert!(coordinator.replay_mode());

    let history = coordinator.ensure_decode_history().await;
    assert_eq!(history.dir(), None, "no writer thread under --replay");
    let started = std::time::Instant::now();
    history.record(sample_line(
        UtcTimestamp::from_ymd_hms(2027, 1, 5, 12, 30, 15).unwrap(),
    ));
    assert!(started.elapsed() < std::time::Duration::from_millis(100));
    history.drain_for_test();

    assert!(planted.exists(), "replay never prunes");
    assert_eq!(names_in(&dir), vec!["2020-01-ALL.TXT".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_history_writes_and_prunes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".pancetta").join("history");
    let planted = plant(&dir, "2020-01-ALL.TXT");
    let mut config = Config::default();
    config.decode_history.enabled = false;
    let mut coordinator = coordinator_in(home.path(), config, false, true).await;

    let history = coordinator.ensure_decode_history().await;
    assert_eq!(history.dir(), None, "no writer thread when off");
    history.record(sample_line(
        UtcTimestamp::from_ymd_hms(2027, 1, 5, 12, 30, 15).unwrap(),
    ));
    history.drain_for_test();

    assert!(planted.exists(), "off never prunes");
    assert_eq!(names_in(&dir), vec!["2020-01-ALL.TXT".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configured_directory_and_retention_reach_the_writer() {
    let home = tempfile::tempdir().unwrap();
    let custom = tempfile::tempdir().unwrap();
    let planted = plant(custom.path(), "2020-01-ALL.TXT");
    let mut config = Config::default();
    config.decode_history.directory = custom.path().to_string_lossy().to_string();
    config.decode_history.retention_months = 1;
    let mut coordinator = coordinator_in(home.path(), config, false, true).await;

    let history = coordinator.ensure_decode_history().await;
    assert_eq!(history.dir(), Some(custom.path()));
    history.drain_for_test();
    assert!(
        !planted.exists(),
        "the configured retention pruned at start"
    );

    let now = UtcTimestamp::now();
    history.record(sample_line(now));
    history.drain_for_test();
    let written = fs::read_to_string(custom.path().join(file_name_for(now))).unwrap();
    assert!(
        written.ends_with(&format!("CQ DL1ABC JO31{LINE_ENDING}")),
        "{written:?}"
    );
    assert!(!home.path().join(".pancetta").join("history").exists());
}

#[test]
fn changing_decode_history_settings_requires_restart() {
    let old = Config::default();
    let cases: [(&str, fn(&mut Config)); 3] = [
        ("decode_history.enabled", |c| {
            c.decode_history.enabled = false
        }),
        ("decode_history.directory", |c| {
            c.decode_history.directory = "/srv/history".into()
        }),
        ("decode_history.retention_months", |c| {
            c.decode_history.retention_months = 3
        }),
    ];
    for (key, change) in cases {
        let mut new = old.clone();
        change(&mut new);
        let plan = ReloadApplyPlan::decide(&old, &new, false);
        assert!(
            plan.restart_required_keys.iter().any(|k| k == key),
            "{key} must be restart-required: {:?}",
            plan.restart_required_keys
        );
    }
}
