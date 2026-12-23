//! PAN-567: where `[decode_history] directory` resolves.

use super::*;

fn data_dir() -> PathBuf {
    PathBuf::from("/data/.pancetta")
}

fn home() -> PathBuf {
    PathBuf::from("/home/op")
}

#[test]
fn default_directory_is_history_inside_the_data_dir() {
    let default = pancetta_config::DecodeHistoryConfig::default().directory;
    assert_eq!(
        resolve_history_dir(&default, &data_dir(), Some(home().as_path())).unwrap(),
        data_dir().join("history")
    );
}

#[test]
fn relative_directory_joins_the_data_dir() {
    assert_eq!(
        resolve_history_dir("logs/all", &data_dir(), Some(home().as_path())).unwrap(),
        data_dir().join("logs/all")
    );
}

#[test]
fn absolute_directory_is_kept() {
    let absolute = std::env::temp_dir().join("pancetta-history-abs");
    assert!(absolute.is_absolute());
    assert_eq!(
        resolve_history_dir(
            absolute.to_str().unwrap(),
            &data_dir(),
            Some(home().as_path())
        )
        .unwrap(),
        absolute
    );
}

#[test]
fn home_relative_directory_expands() {
    assert_eq!(
        resolve_history_dir("~", &data_dir(), Some(home().as_path())).unwrap(),
        home().join("")
    );
    assert_eq!(
        resolve_history_dir("~/x", &data_dir(), Some(home().as_path())).unwrap(),
        home().join("x")
    );
    assert_eq!(
        resolve_history_dir("~\\x", &data_dir(), Some(home().as_path())).unwrap(),
        home().join("x")
    );
}

#[test]
fn tilde_without_home_is_an_error() {
    assert!(resolve_history_dir("~/x", &data_dir(), None).is_err());
    assert!(resolve_history_dir("~", &data_dir(), None).is_err());
}
