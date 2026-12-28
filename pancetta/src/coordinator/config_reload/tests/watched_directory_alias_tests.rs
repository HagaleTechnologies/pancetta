//! PAN-671: Linux reports events under the spelling used to watch a symlinked directory.
use super::config_file_filter_tests::{save_by_rename, station, watching};
use super::*;
use std::os::unix::fs::symlink;

fn scored(score: f64) -> Config {
    let mut config = station("K1TEST");
    config.autonomous.min_dx_score = score;
    config
}

fn linked_root(root: &Path) -> (PathBuf, PathBuf) {
    let real = root.join("real");
    std::fs::create_dir(&real).unwrap();
    let link = root.join("link");
    symlink("real", &link).unwrap();
    (real, link.join("pancetta.toml"))
}

async fn applied(
    coordinator: &mut ApplicationCoordinator,
    rx: &mut mpsc::Receiver<ConfigReloadOutcome>,
    expected: f64,
) {
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let outcome = rx.recv().await.expect("watcher channel open");
            if matches!(&outcome, Ok((config, _)) if config.autonomous.min_dx_score == expected) {
                break outcome;
            }
        }
    })
    .await
    .expect("changed config reached the watcher");
    coordinator.handle_config_reload(outcome).await;
    assert_eq!(
        coordinator.config.read().await.autonomous.min_dx_score,
        expected
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    while rx.try_recv().is_ok() {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repoints_second_directory_link_in_a_symlinked_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let (real, path) = linked_root(root.path());
    for version in ["v1", "v2"] {
        std::fs::create_dir(real.join(version)).unwrap();
    }
    save_by_rename(&real.join("v1/station.toml"), &scored(0.2));
    save_by_rename(&real.join("v2/station.toml"), &scored(0.3));
    symlink("current/station.toml", real.join("pancetta.toml")).unwrap();
    symlink("active", real.join("current")).unwrap();
    symlink("v1", real.join("active")).unwrap();
    let (mut coordinator, _audit, mut rx) = watching(&scored(0.2), &path).await;
    symlink("v2", real.join(".active.tmp")).unwrap();
    std::fs::rename(real.join(".active.tmp"), real.join("active")).unwrap();
    applied(&mut coordinator, &mut rx, 0.3).await;
    assert_eq!(
        coordinator.config_target_file,
        Some(real.join("v2/station.toml"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publishes_missing_target_in_a_symlinked_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let (real, path) = linked_root(root.path());
    symlink("deployment/nested/station.toml", real.join("pancetta.toml")).unwrap();
    let staging = real.join(".staging");
    std::fs::create_dir_all(staging.join("nested")).unwrap();
    save_by_rename(&staging.join("nested/station.toml"), &scored(0.3));
    let (mut coordinator, _audit, mut rx) = watching(&scored(0.2), &path).await;
    assert!(coordinator.config_target_file.is_none());
    std::fs::rename(&staging, real.join("deployment")).unwrap();
    applied(&mut coordinator, &mut rx, 0.3).await;
    assert_eq!(
        coordinator.config_target_dir,
        Some(real.join("deployment/nested"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saves_target_repeatedly_in_a_symlinked_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let (real, path) = linked_root(root.path());
    symlink("current.toml", real.join("pancetta.toml")).unwrap();
    symlink("v1.toml", real.join("current.toml")).unwrap();
    let target = real.join("v1.toml");
    save_by_rename(&target, &scored(0.2));
    let (mut coordinator, _audit, mut rx) = watching(&scored(0.2), &path).await;
    for score in [0.3, 0.4] {
        save_by_rename(&target, &scored(score));
        applied(&mut coordinator, &mut rx, score).await;
    }
    std::fs::write(&target, toml::to_string(&scored(0.5)).unwrap()).unwrap();
    applied(&mut coordinator, &mut rx, 0.5).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repoints_file_link_in_a_symlinked_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let (real, path) = linked_root(root.path());
    symlink("current.toml", real.join("pancetta.toml")).unwrap();
    symlink("v1.toml", real.join("current.toml")).unwrap();
    save_by_rename(&real.join("v1.toml"), &scored(0.2));
    save_by_rename(&real.join("v2.toml"), &scored(0.4));
    let (mut coordinator, _audit, mut rx) = watching(&scored(0.2), &path).await;
    save_by_rename(&real.join("v1.toml"), &scored(0.3));
    applied(&mut coordinator, &mut rx, 0.3).await;
    symlink("v2.toml", real.join(".current.toml.tmp")).unwrap();
    std::fs::rename(real.join(".current.toml.tmp"), real.join("current.toml")).unwrap();
    applied(&mut coordinator, &mut rx, 0.4).await;
    assert_eq!(coordinator.config_target_file, Some(real.join("v2.toml")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ignores_same_named_sibling_in_a_symlinked_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let (real, path) = linked_root(root.path());
    let deployment = root.path().join("deployment");
    std::fs::create_dir(&deployment).unwrap();
    symlink("../deployment/station.toml", real.join("pancetta.toml")).unwrap();
    let target = deployment.join("station.toml");
    save_by_rename(&target, &scored(0.2));
    let (mut coordinator, _audit, mut rx) = watching(&scored(0.2), &path).await;
    save_by_rename(&real.join("station.toml"), &scored(0.3));
    std::fs::write(real.join("out.log"), "unrelated").unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(1100), rx.recv())
        .await
        .is_err());
    save_by_rename(&target, &scored(0.4));
    applied(&mut coordinator, &mut rx, 0.4).await;
}
