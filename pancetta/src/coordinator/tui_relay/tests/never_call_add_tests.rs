//! PAN-589: a `Shift+E` never-call add blocks at once, then persists to the
//! config file so it survives a restart; a failed save is a visible Warn.
use super::{apply_never_call_add, ConfigFileWriteRequest, NeverCallPersist};
use pancetta_config::Config;
use pancetta_core::never_call::{shared, shared_check, NeverCallList, SharedNeverCallList};
use pancetta_core::DiagnosticLevel;
use pancetta_tui::tui_runner::TuiMessage;

struct Fixture {
    list: SharedNeverCallList,
    running: tokio::sync::RwLock<Config>,
    write_tx: tokio::sync::mpsc::UnboundedSender<ConfigFileWriteRequest>,
    write_rx: tokio::sync::mpsc::UnboundedReceiver<ConfigFileWriteRequest>,
    tui_tx: crossbeam_channel::Sender<TuiMessage>,
    tui_rx: crossbeam_channel::Receiver<TuiMessage>,
}

fn fixture() -> Fixture {
    let (write_tx, write_rx) = tokio::sync::mpsc::unbounded_channel::<ConfigFileWriteRequest>();
    let (tui_tx, tui_rx) = crossbeam_channel::unbounded::<TuiMessage>();
    Fixture {
        list: shared(NeverCallList::new()),
        running: tokio::sync::RwLock::new(Config::default()),
        write_tx,
        write_rx,
        tui_tx,
        tui_rx,
    }
}

/// Every Warn status line the relay sent for the never-call component.
fn never_call_warns(rx: &crossbeam_channel::Receiver<TuiMessage>) -> Vec<String> {
    rx.try_iter()
        .filter_map(|msg| match msg {
            TuiMessage::StatusUpdate {
                component,
                status,
                level: DiagnosticLevel::Warn,
            } if component == "never_call" => Some(status),
            _ => None,
        })
        .collect()
}

/// Take the one queued write, run it by hand as the worker would, and
/// answer it; returns the write's own error text, if any.
fn run_queued_write(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<ConfigFileWriteRequest>,
) -> Option<String> {
    let req = rx.try_recv().expect("exactly one write queued");
    assert!(rx.try_recv().is_err(), "more than one write queued");
    let result = (req.work)();
    let error = result.as_ref().err().map(ToString::to_string);
    let _ = req.respond.send(result);
    error
}

#[tokio::test]
async fn add_blocks_at_once_then_persists() {
    let mut f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(
        &path,
        "# station note\n[station]\ncallsign = 'W5AU' # keep\n",
    )
    .unwrap();

    let report = apply_never_call_add(
        "dl1abc",
        &f.list,
        &f.running,
        NeverCallPersist {
            write_tx: &f.write_tx,
            config_path: &path,
            is_toml: true,
        },
        &f.tui_tx,
    )
    .await
    .expect("a write is queued for a TOML config");

    // Blocked before the queued file write has run.
    assert!(shared_check(&f.list, "DL1ABC").is_some());
    assert_eq!(f.running.read().await.never_call.calls, ["DL1ABC"]);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("DL1ABC"));

    assert_eq!(run_queued_write(&mut f.write_rx), None);
    report.await.unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("# station note") && text.contains("# keep"),
        "{text}"
    );
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.station.callsign, "W5AU");
    assert_eq!(loaded.never_call.calls, ["DL1ABC"]);
    assert!(never_call_warns(&f.tui_rx).is_empty());
}

#[tokio::test]
async fn added_entry_survives_a_restart() {
    let mut f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");

    let report = apply_never_call_add(
        "DL1ABC",
        &f.list,
        &f.running,
        NeverCallPersist {
            write_tx: &f.write_tx,
            config_path: &path,
            is_toml: true,
        },
        &f.tui_tx,
    )
    .await
    .expect("a write is queued");
    assert_eq!(run_queued_write(&mut f.write_rx), None);
    report.await.unwrap();

    // A restart loads the file and builds the list exactly as the
    // coordinator does at startup (`shared(config.never_call.list())`).
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.never_call.calls, ["DL1ABC"]);
    assert!(loaded.never_call.list().check("DL1ABC").is_some());
    let restarted = shared(loaded.never_call.list());
    assert!(shared_check(&restarted, "DL1ABC").is_some());
    assert!(shared_check(&restarted, "K1ABC").is_none());
}

#[tokio::test]
async fn json_config_warns_and_keeps_the_block() {
    let mut f = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.json");

    let report = apply_never_call_add(
        "DL1ABC",
        &f.list,
        &f.running,
        NeverCallPersist {
            write_tx: &f.write_tx,
            config_path: &path,
            is_toml: false,
        },
        &f.tui_tx,
    )
    .await;

    assert!(report.is_none());
    assert!(
        f.write_rx.try_recv().is_err(),
        "a JSON config is never written"
    );
    assert_eq!(
        never_call_warns(&f.tui_rx),
        ["Never-call list not saved (the config file is not TOML). \
          DL1ABC is blocked until pancetta restarts."]
    );
    assert!(shared_check(&f.list, "DL1ABC").is_some());
    assert_eq!(f.running.read().await.never_call.calls, ["DL1ABC"]);
    assert!(!path.exists());
}

#[tokio::test]
async fn failed_write_warns_and_keeps_the_block() {
    let mut f = fixture();
    // The config path is a directory, so the append's read fails.
    let dir = tempfile::tempdir().unwrap();

    let report = apply_never_call_add(
        "DL1ABC",
        &f.list,
        &f.running,
        NeverCallPersist {
            write_tx: &f.write_tx,
            config_path: dir.path(),
            is_toml: true,
        },
        &f.tui_tx,
    )
    .await
    .expect("a write is queued");
    let error = run_queued_write(&mut f.write_rx).expect("the write fails");
    report.await.unwrap();

    assert_eq!(
        never_call_warns(&f.tui_rx),
        [format!(
            "Never-call list not saved ({error}). DL1ABC is blocked until pancetta restarts."
        )]
    );
    assert!(shared_check(&f.list, "DL1ABC").is_some());
    assert_eq!(f.running.read().await.never_call.calls, ["DL1ABC"]);
}
