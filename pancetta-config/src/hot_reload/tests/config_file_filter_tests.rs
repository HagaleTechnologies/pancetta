//! PAN-601: the watcher also watches the config's parent directory, so a
//! write to any other file there (a log redirected beside `pancetta.toml`)
//! used to start a reload, and a reload's own log line fed the next one.
//! Only events naming the config file, or its symlink's current target,
//! reload now.

use super::*;
use notify::event::{AccessKind, CreateKind, DataChange, ModifyKind, RemoveKind, RenameMode};
use std::io::Write as _;
use tokio::time::sleep;

fn config_with_callsign(callsign: &str) -> Config {
    let mut config = Config::default();
    config.station.callsign = callsign.to_string();
    config
}

/// Start a watcher on `<dir>/pancetta.toml` holding `callsign`, with
/// validation off and no debounce, so every accepted event loads and a
/// rejected one is visible as a missing event. Lets the watch settle (macOS
/// FSEvents can deliver a late event for the initial write), then drains.
async fn watching(
    dir: &Path,
    callsign: &str,
) -> (
    ConfigHotReload,
    broadcast::Receiver<ConfigReloadEvent>,
    PathBuf,
) {
    let path = dir.join("pancetta.toml");
    let config = config_with_callsign(callsign);
    config.save_to_file(&path).unwrap();
    let (mut manager, mut event_rx) = ConfigHotReload::new(config, &path).unwrap();
    manager.set_validation(false);
    manager.set_debounce_duration(Duration::ZERO);
    manager.start_watching().await.unwrap();
    sleep(Duration::from_millis(500)).await;
    while event_rx.try_recv().is_ok() {}
    (manager, event_rx, path)
}

/// The next event that loaded `callsign`, within 10 s. Events for content
/// read part-way through the save, and removal reports, are skipped.
async fn reloaded(event_rx: &mut broadcast::Receiver<ConfigReloadEvent>, callsign: &str) -> Config {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match event_rx.recv().await {
                Ok(ConfigReloadEvent {
                    config: Some(config),
                    ..
                }) if config.station.callsign == callsign => return config,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("event channel closed"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("a reload carrying {callsign} within 10 s"))
}

/// AC2: the filter compares file names, so the config's own name and its
/// symlink target's name reload, in any path shape, and nothing else does.
#[test]
fn should_reload_accepts_only_the_config_file_or_its_target() {
    let config_name = Some(OsStr::new("pancetta.toml"));
    let target_name: &[OsString] = &[OsString::from("station.toml")];
    let none: &[OsString] = &[];
    let accepts = |event: &Event, targets: &[OsString]| {
        ConfigHotReload::should_reload(event, config_name, targets)
    };
    let reload_kinds = [
        EventKind::Create(CreateKind::File),
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
        EventKind::Modify(ModifyKind::Any),
        EventKind::Remove(RemoveKind::File),
    ];

    for kind in reload_kinds {
        for path in ["/x/pancetta.toml", "./pancetta.toml", "pancetta.toml"] {
            let event = Event::new(kind).add_path(PathBuf::from(path));
            assert!(accepts(&event, none), "{kind:?} {path}");
        }
        let target = Event::new(kind).add_path(PathBuf::from("/y/station.toml"));
        assert!(accepts(&target, target_name), "{kind:?} target");
        assert!(
            !accepts(&target, none),
            "{kind:?}: a target name is accepted only once set"
        );
        // Every name set is accepted: a link in the middle of the config's
        // symlink chain (Codex review on #931).
        let chain: &[OsString] = &[
            OsString::from("station.toml"),
            OsString::from("current.toml"),
        ];
        let link = Event::new(kind).add_path(PathBuf::from("/x/current.toml"));
        assert!(accepts(&link, chain), "{kind:?} chain link");
        assert!(accepts(&target, chain), "{kind:?} chain target");
        assert!(!accepts(&link, target_name), "{kind:?} link not set");
        for path in [
            "/x/out.log",
            "/x/.pancetta.toml.tmp",
            "/x/pancetta.toml.bak",
        ] {
            let event = Event::new(kind).add_path(PathBuf::from(path));
            assert!(!accepts(&event, target_name), "{kind:?} {path}");
        }
        // notify reports some backends' events without a path: fail toward
        // reloading.
        assert!(accepts(&Event::new(kind), none), "{kind:?} with no path");
        // A config path with no file name keeps the old kind-only rule.
        let sibling = Event::new(kind).add_path(PathBuf::from("/x/out.log"));
        assert!(
            ConfigHotReload::should_reload(&sibling, None, none),
            "{kind:?} with no config name"
        );
    }

    // A tmp-file-then-rename save names the config as the rename's target,
    // and a backup rename names it as the source.
    for (from, to) in [
        ("/x/.pancetta.toml.tmp", "/x/pancetta.toml"),
        ("/x/pancetta.toml", "/x/pancetta.toml~"),
        ("/y/.station.toml.tmp", "/y/station.toml"),
    ] {
        let event = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(PathBuf::from(from))
            .add_path(PathBuf::from(to));
        assert!(accepts(&event, target_name), "rename {from} -> {to}");
    }
    let unrelated = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path(PathBuf::from("/x/out.log"))
        .add_path(PathBuf::from("/x/out.log.1"));
    assert!(!accepts(&unrelated, target_name), "log rotation");

    // Reading the config is not a change, whichever file it names.
    for kind in [
        EventKind::Access(AccessKind::Any),
        EventKind::Access(AccessKind::Close(notify::event::AccessMode::Write)),
        EventKind::Any,
        EventKind::Other,
    ] {
        let event = Event::new(kind).add_path(PathBuf::from("/x/pancetta.toml"));
        assert!(!accepts(&event, target_name), "{kind:?}");
        assert!(!accepts(&Event::new(kind), none), "{kind:?} with no path");
    }
}

/// AC1: writes to another file in the config's directory start no reload,
/// while a save of the config later in the same test does, so a watcher
/// that stopped reporting cannot pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sibling_writes_do_not_reload_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, mut event_rx, path) = watching(dir.path(), "TEST1").await;

    let log = dir.path().join("out.log");
    for i in 0..20 {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        writeln!(file, "Configuration reloaded successfully {i}").unwrap();
        drop(file);
        sleep(Duration::from_millis(100)).await;
    }
    sleep(Duration::from_millis(600)).await;
    match event_rx.try_recv() {
        Err(broadcast::error::TryRecvError::Empty) => {}
        other => panic!("a sibling write reloaded the config: {other:?}"),
    }
    assert_eq!(manager.get_config().await.station.callsign, "TEST1");

    config_with_callsign("TEST2").save_to_file(&path).unwrap();
    reloaded(&mut event_rx, "TEST2").await;
    assert_eq!(manager.get_config().await.station.callsign, "TEST2");
}

/// AC3: an editor's remove-then-create save still reloads, and the reload
/// carries the new file's content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_editor_remove_then_create_save_reloads_the_new_content() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, mut event_rx, path) = watching(dir.path(), "TEST1").await;

    std::fs::remove_file(&path).unwrap();
    config_with_callsign("TEST2").save_to_file(&path).unwrap();
    let config = reloaded(&mut event_rx, "TEST2").await;
    assert_eq!(config.station.callsign, "TEST2");
    assert_eq!(manager.get_config().await.station.callsign, "TEST2");
}
