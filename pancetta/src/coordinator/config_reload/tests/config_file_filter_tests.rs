//! PAN-601: the config watcher reloads only on events naming the config
//! file or its symlink's current target. A write beside the config (a log
//! redirected into the data directory) used to start a reload, and each
//! reload's own log line fed the next one.

use super::*;
use std::io::Write as _;

/// A coordinator watching `path`, with a 100 ms settle, once the watch has
/// settled (macOS FSEvents can deliver a late event for the initial write)
/// and every earlier outcome is drained.
pub(super) async fn watching(
    config: &Config,
    path: &Path,
) -> (
    ApplicationCoordinator,
    crate::coordinator::audit_test_util::TempPath,
    mpsc::Receiver<ConfigReloadOutcome>,
) {
    let (mut coordinator, audit_tmp) = test_coordinator(config.clone()).await;
    coordinator.config_path = path.to_path_buf();
    coordinator.set_config_watch_path(path.to_path_buf());
    coordinator
        .start_config_reload_watcher_with_settle(Duration::from_millis(100))
        .await
        .unwrap();
    let mut rx = coordinator
        .config_reload_rx
        .take()
        .expect("watcher started");
    tokio::time::sleep(Duration::from_millis(600)).await;
    while rx.try_recv().is_ok() {}
    (coordinator, audit_tmp, rx)
}

pub(super) fn station(callsign: &str) -> Config {
    let mut config = base();
    config.station.callsign = callsign.to_string();
    config.station.grid_square = "FN42".to_string();
    config
}

fn has_callsign(outcome: &ConfigReloadOutcome, callsign: &str) -> bool {
    matches!(outcome, Ok((c, _)) if c.station.callsign == callsign)
}

/// Save `config` to `path` the way editors and deployment tools replace a
/// file atomically: write a hidden temp file beside it, then rename it over.
pub(super) fn save_by_rename(path: &Path, config: &Config) {
    let name = path.file_name().unwrap().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    std::fs::write(&tmp, toml::to_string(config).unwrap()).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

/// AC4: 20 writes to a log beside the config reach no reload outcome. One
/// remove-then-create save of the config then reloads exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sibling_writes_reach_no_reload_and_an_editor_save_reloads_once() {
    let root = temp_path("sibling-writes");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("pancetta.toml");
    let config = station("K1TEST");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let (_coordinator, _audit_tmp, mut rx) = watching(&config, &path).await;

    let log = root.join("out.log");
    for i in 0..20 {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        writeln!(file, "DEBUG Skipping reload due to debounce {i}").unwrap();
        drop(file);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    match rx.try_recv() {
        Err(mpsc::error::TryRecvError::Empty) => {}
        other => panic!("a write beside the config reached a reload: {other:?}"),
    }

    let text = toml::to_string(&station("K2TEST")).unwrap();
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K2TEST"),
        || {
            let _ = std::fs::remove_file(&path);
            std::fs::write(&path, &text).unwrap();
        },
    )
    .await;
    assert!(outcome.is_ok());
    let second = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;
    assert!(second.is_err(), "one save reloads once: {second:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// AC5: `link/pancetta.toml -> v1/station.toml`. Each rename-over save of
/// `station.toml` replaces the inode the file watch followed, so from the
/// second save on the only events name `station.toml` in `v1`. Both saves
/// must reload.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_differently_named_symlink_target_reloads_on_every_atomic_save() {
    let root = temp_path("renamed-target");
    let (link_dir, target_dir) = (root.join("link"), root.join("v1"));
    for d in [&link_dir, &target_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    let config = station("K1TEST");
    let target = target_dir.join("station.toml");
    std::fs::write(&target, toml::to_string(&config).unwrap()).unwrap();
    let link = link_dir.join("pancetta.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let (mut coordinator, _audit_tmp, mut rx) = watching(&config, &link).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(
            std::fs::canonicalize(&target_dir)
                .unwrap()
                .join("station.toml")
        )
    );
    assert_eq!(
        coordinator.config_target_dir,
        Some(std::fs::canonicalize(&target_dir).unwrap())
    );

    for callsign in ["K2TEST", "K3TEST"] {
        let edited = station(callsign);
        let outcome = resave_until(
            &mut rx,
            |outcome| has_callsign(outcome, callsign),
            || save_by_rename(&target, &edited),
        )
        .await;
        coordinator.handle_config_reload(outcome).await;
        // Wait out the library's 500 ms reload debounce before the next save.
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// AC5, PAN-196: the link is repointed at `v2/other.toml` before that file
/// exists. Once the repoint is handled, the file's creation by rename, and a
/// later rename-over save, both reload: their events name only `other.toml`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_symlink_repointed_at_a_differently_named_missing_file_reloads_when_it_is_created() {
    let root = temp_path("renamed-dangling");
    let (link_dir, old_dir, new_dir) = (root.join("link"), root.join("v1"), root.join("v2"));
    for d in [&link_dir, &old_dir, &new_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    let config = station("K1TEST");
    let old_target = old_dir.join("pancetta.toml");
    std::fs::write(&old_target, toml::to_string(&config).unwrap()).unwrap();
    let link = link_dir.join("pancetta.toml");
    std::os::unix::fs::symlink(&old_target, &link).unwrap();
    let (mut coordinator, _audit_tmp, mut rx) = watching(&config, &link).await;

    // Repoint at a file that does not exist yet: the load fails.
    let new_target = new_dir.join("other.toml");
    let tmp_link = link_dir.join(".pancetta.toml.tmp");
    let outcome = resave_until(&mut rx, Result::is_err, || {
        let _ = std::fs::remove_file(&tmp_link);
        std::os::unix::fs::symlink(&new_target, &tmp_link).unwrap();
        std::fs::rename(&tmp_link, &link).unwrap();
    })
    .await;
    assert!(!new_target.exists());
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(std::fs::canonicalize(&new_dir).unwrap().join("other.toml")),
        "the missing target's name is accepted before the file exists"
    );
    assert_eq!(
        coordinator.config_target_dir,
        Some(std::fs::canonicalize(&new_dir).unwrap())
    );

    // Create the file exactly once, by rename: no retry.
    tokio::time::sleep(Duration::from_millis(700)).await;
    save_by_rename(&new_target, &station("K2TEST"));
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let outcome = rx.recv().await.expect("channel open");
            if outcome.is_ok() {
                return outcome;
            }
        }
    })
    .await
    .expect("creating the new target is reloaded without another save");
    assert!(has_callsign(&outcome, "K2TEST"), "{outcome:?}");
    coordinator.handle_config_reload(outcome).await;

    // A later atomic save of the new target names only `other.toml` too.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let edited = station("K3TEST");
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K3TEST"),
        || save_by_rename(&new_target, &edited),
    )
    .await;
    assert!(outcome.is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

/// AC5: a repoint to another file in the same directory changes no watched
/// directory, but the watcher must accept the new name, and the file is
/// re-read once in case it was edited before that.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_same_directory_repoint_updates_the_target_file_and_asks_for_a_reread() {
    let root = temp_path("same-dir-repoint");
    let link_dir = root.join("link");
    std::fs::create_dir_all(&link_dir).unwrap();
    let config = station("K1TEST");
    let (a, b) = (link_dir.join("a.toml"), link_dir.join("b.toml"));
    std::fs::write(&a, toml::to_string(&config).unwrap()).unwrap();
    std::fs::write(&b, toml::to_string(&station("K2TEST")).unwrap()).unwrap();
    let link = link_dir.join("pancetta.toml");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    let (mut coordinator, _audit_tmp, _rx) = watching(&config, &link).await;
    let resolved_dir = std::fs::canonicalize(&link_dir).unwrap();
    assert_eq!(
        coordinator.config_target_file,
        Some(resolved_dir.join("a.toml"))
    );
    assert_eq!(coordinator.config_target_dir, None);

    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&b, &link).unwrap();
    assert!(coordinator.watch_config_target_dir().await);
    assert_eq!(
        coordinator.config_target_file,
        Some(resolved_dir.join("b.toml"))
    );
    assert_eq!(
        coordinator.config_target_dir, None,
        "the link's own directory is never watched twice"
    );
    assert!(
        !coordinator.watch_config_target_dir().await,
        "nothing moved since the last call"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Review fix: without `--config`, a data directory whose only config file
/// is `config.toml` is what the merged loader reads while the watched
/// `pancetta.toml` is absent. Saves of `config.toml` still reload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_config_a_lone_config_toml_is_the_target_and_reloads() {
    let root = temp_path("merged-config-toml");
    std::fs::create_dir_all(&root).unwrap();
    let config_toml = root.join("config.toml");
    let config = station("K1TEST");
    std::fs::write(&config_toml, toml::to_string(&config).unwrap()).unwrap();
    let (mut coordinator, _audit_tmp) = test_coordinator(config.clone()).await;
    coordinator.set_config_reload_loader(merged_loader(vec![root.clone()]));
    let watch_path = root.join("pancetta.toml");
    coordinator.config_path = watch_path.clone();
    coordinator.set_config_watch_path(watch_path);
    coordinator
        .start_config_reload_watcher_with_settle(Duration::from_millis(100))
        .await
        .unwrap();
    let mut rx = coordinator
        .config_reload_rx
        .take()
        .expect("watcher started");
    assert_eq!(
        coordinator.config_target_file,
        Some(std::fs::canonicalize(&config_toml).unwrap())
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    while rx.try_recv().is_ok() {}

    let edited = station("K2TEST");
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K2TEST"),
        || save_by_rename(&config_toml, &edited),
    )
    .await;
    assert!(outcome.is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

/// Codex review on #931: `pancetta.toml -> current.toml -> station-v1.toml`,
/// all in the config's directory. Repointing `current.toml` by rename names
/// only `current.toml` and touches neither the config's name nor the
/// target's, so the links of the chain must be accepted too.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repointing_a_link_in_the_middle_of_the_symlink_chain_reloads() {
    let root = temp_path("chain-link");
    std::fs::create_dir_all(&root).unwrap();
    let config = station("K1TEST");
    std::fs::write(
        root.join("station-v1.toml"),
        toml::to_string(&config).unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("station-v2.toml"),
        toml::to_string(&station("K2TEST")).unwrap(),
    )
    .unwrap();
    let current = root.join("current.toml");
    std::os::unix::fs::symlink("station-v1.toml", &current).unwrap();
    let link = root.join("pancetta.toml");
    std::os::unix::fs::symlink("current.toml", &link).unwrap();
    let (mut coordinator, _audit_tmp, mut rx) = watching(&config, &link).await;

    let tmp = root.join(".current.toml.tmp");
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K2TEST"),
        || {
            let _ = std::fs::remove_file(&tmp);
            std::os::unix::fs::symlink("station-v2.toml", &tmp).unwrap();
            std::fs::rename(&tmp, &current).unwrap();
        },
    )
    .await;
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(
            std::fs::canonicalize(&root)
                .unwrap()
                .join("station-v2.toml")
        )
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Codex review on #931: without `--config`, while the watched
/// `pancetta.toml` is absent, creating a config file the merged loader reads
/// from that directory reloads: first `config.json` where there was no
/// config at all, then `config.toml`, which the loader prefers over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_config_creating_a_merged_config_file_reloads() {
    let root = temp_path("merged-create");
    std::fs::create_dir_all(&root).unwrap();
    let config = station("K1TEST");
    let (mut coordinator, _audit_tmp) = test_coordinator(config.clone()).await;
    coordinator.set_config_reload_loader(merged_loader(vec![root.clone()]));
    let watch_path = root.join("pancetta.toml");
    coordinator.config_path = watch_path.clone();
    coordinator.set_config_watch_path(watch_path);
    coordinator
        .start_config_reload_watcher_with_settle(Duration::from_millis(100))
        .await
        .unwrap();
    let mut rx = coordinator
        .config_reload_rx
        .take()
        .expect("watcher started");
    assert_eq!(coordinator.config_target_file, None, "no config file yet");
    tokio::time::sleep(Duration::from_millis(600)).await;
    while rx.try_recv().is_ok() {}

    let config_json = root.join("config.json");
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K2TEST"),
        || {
            std::fs::write(
                &config_json,
                r#"{"station": {"callsign": "K2TEST", "grid_square": "FN42"}}"#,
            )
            .unwrap()
        },
    )
    .await;
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(std::fs::canonicalize(&config_json).unwrap())
    );

    tokio::time::sleep(Duration::from_millis(700)).await;
    let config_toml = root.join("config.toml");
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K3TEST"),
        || {
            std::fs::write(
                &config_toml,
                "[station]\ncallsign = \"K3TEST\"\ngrid_square = \"FN42\"\n",
            )
            .unwrap()
        },
    )
    .await;
    assert!(outcome.is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

/// The dependency list names each link of the config's chain, and without
/// `--config`, while `pancetta.toml` is absent, every merged candidate and
/// the links of its own chain; with `--config`, or once `pancetta.toml`
/// exists, no candidate.
#[cfg(unix)]
#[test]
fn dependency_files_name_every_chain_link_and_the_merged_candidates() {
    let root = temp_path("dependency-files");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("real.toml"), "").unwrap();
    std::os::unix::fs::symlink("real.toml", root.join("current.toml")).unwrap();
    std::os::unix::fs::symlink("current.toml", root.join("config.toml")).unwrap();
    let path = root.join("pancetta.toml");
    let names = |merged: bool| -> Vec<String> {
        config_dependency_files(&path, None, merged)
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };

    let merged = names(true);
    for name in [
        "config.toml",
        "current.toml",
        "real.toml",
        "pancetta.json",
        "config.json",
    ] {
        assert!(merged.contains(&name.to_string()), "{name}: {merged:?}");
    }
    assert!(names(false).is_empty(), "--config: no merged candidate");

    std::os::unix::fs::symlink("config.toml", &path).unwrap();
    let chain = names(true);
    assert!(
        chain.contains(&"config.toml".to_string()) && chain.contains(&"current.toml".to_string()),
        "the config's own chain: {chain:?}"
    );
    assert!(
        !chain.contains(&"config.json".to_string()),
        "pancetta.toml exists: no merged candidate: {chain:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Self-review on #931: `pancetta.toml -> current/station.toml`, with
/// `current -> releases/v1` a directory link in the config's directory. A
/// deploy repoints `current` by rename, which names only `current`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repointing_a_directory_link_on_the_way_to_the_config_reloads() {
    let root = temp_path("dir-link");
    let (v1, v2) = (root.join("releases/v1"), root.join("releases/v2"));
    for d in [&v1, &v2] {
        std::fs::create_dir_all(d).unwrap();
    }
    let config = station("K1TEST");
    std::fs::write(v1.join("station.toml"), toml::to_string(&config).unwrap()).unwrap();
    std::fs::write(
        v2.join("station.toml"),
        toml::to_string(&station("K2TEST")).unwrap(),
    )
    .unwrap();
    let current = root.join("current");
    std::os::unix::fs::symlink("releases/v1", &current).unwrap();
    let link = root.join("pancetta.toml");
    std::os::unix::fs::symlink("current/station.toml", &link).unwrap();
    let (mut coordinator, _audit_tmp, mut rx) = watching(&config, &link).await;

    let tmp = root.join(".current.tmp");
    let outcome = resave_until(
        &mut rx,
        |outcome| has_callsign(outcome, "K2TEST"),
        || {
            let _ = std::fs::remove_file(&tmp);
            std::os::unix::fs::symlink("releases/v2", &tmp).unwrap();
            std::fs::rename(&tmp, &current).unwrap();
        },
    )
    .await;
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(std::fs::canonicalize(&v2).unwrap().join("station.toml"))
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repointing_the_second_directory_link_reloads() {
    let root = tempfile::tempdir().unwrap();
    let v1 = root.path().join("v1");
    let v2 = root.path().join("v2");
    for dir in [&v1, &v2] {
        std::fs::create_dir(dir).unwrap();
    }
    let config = station("K1TEST");
    save_by_rename(&v1.join("station.toml"), &config);
    save_by_rename(&v2.join("station.toml"), &station("K2TEST"));
    let current = root.path().join("current");
    std::os::unix::fs::symlink("active", &current).unwrap();
    let active = root.path().join("active");
    std::os::unix::fs::symlink("v1", &active).unwrap();
    let path = root.path().join("pancetta.toml");
    std::os::unix::fs::symlink("current/station.toml", &path).unwrap();
    let (mut coordinator, _audit_tmp, mut rx) = watching(&config, &path).await;

    let replacement = root.path().join(".active.tmp");
    std::os::unix::fs::symlink("v2", &replacement).unwrap();
    std::fs::rename(&replacement, &active).unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("repointing the second directory link triggers reload")
        .unwrap();
    assert!(has_callsign(&outcome, "K2TEST"), "{outcome:?}");
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(v2.canonicalize().unwrap().join("station.toml"))
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publishing_a_missing_target_directory_reloads() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("pancetta.toml");
    std::os::unix::fs::symlink("deployment/nested/station.toml", &path).unwrap();
    let staging = root.path().join(".staging");
    std::fs::create_dir_all(staging.join("nested")).unwrap();
    save_by_rename(&staging.join("nested/station.toml"), &station("K2TEST"));
    let (mut coordinator, _audit_tmp, mut rx) = watching(&station("K1TEST"), &path).await;

    let deployment = root.path().join("deployment");
    std::fs::rename(&staging, &deployment).unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("publishing the missing directory triggers reload")
        .unwrap();
    assert!(has_callsign(&outcome, "K2TEST"), "{outcome:?}");
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config_target_dir,
        Some(deployment.join("nested").canonicalize().unwrap())
    );
}
