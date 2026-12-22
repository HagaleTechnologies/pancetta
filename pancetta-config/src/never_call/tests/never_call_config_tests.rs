//! PAN-565: `[never_call]` config section (AC13, AC14).

use super::*;
use crate::Config;

#[test]
fn default_is_empty() {
    assert!(Config::default().never_call.calls.is_empty());
    let cfg: Config = toml::from_str("[never_call]\n").unwrap();
    assert!(cfg.never_call.calls.is_empty());
    let cfg: Config = toml::from_str("").unwrap();
    assert!(cfg.never_call.calls.is_empty());
    assert!(Config::default().validate().is_ok());
}

#[test]
fn entries_are_normalized() {
    let cfg: Config =
        toml::from_str("[never_call]\ncalls = [' dl1abc ', 'x9*', 'W1/DL1ABC']\n").unwrap();
    assert_eq!(cfg.never_call.calls, ["DL1ABC", "X9*", "W1/DL1ABC"]);
    assert!(cfg.never_call.validate_section().is_ok());
    let list = cfg.never_call.list();
    assert!(list.check("DL1ABC/P").is_some());
    assert!(list.check("X91AA").is_some());
}

#[test]
fn malformed_entries_are_rejected() {
    for bad in ["", "*", "X*9", "DL1-ABC"] {
        let cfg = NeverCallConfig {
            calls: vec![bad.to_string()],
        };
        match cfg.validate_section() {
            Err(ConfigError::InvalidValue { field, value }) => {
                assert_eq!(field, "never_call.calls");
                assert_eq!(value, bad);
            }
            other => panic!("{bad:?} should be rejected, got {other:?}"),
        }
        let full = Config {
            never_call: cfg,
            ..Config::default()
        };
        assert!(full
            .validate()
            .unwrap_err()
            .to_string()
            .contains("never_call.calls"));
    }
}

#[test]
fn watchlist_overlap_warns_once_per_pinned_call() {
    let cfg: Config = toml::from_str(
        "[watchlist]\npinned = ['DL1ABC', 'X91AA', 'K1ABC']\n\
         [never_call]\ncalls = ['DL1ABC', 'X9*']\n",
    )
    .unwrap();
    assert_eq!(
        cfg.never_call.watchlist_overlap_warnings(&cfg.watchlist),
        vec![
            "[never_call] DL1ABC is also pinned in [watchlist]: never-call wins, so pancetta \
             alerts on it but never calls it"
                .to_string(),
            "[never_call] X91AA is also pinned in [watchlist] (matched by X9*): never-call \
             wins, so pancetta alerts on it but never calls it"
                .to_string(),
        ]
    );
    assert_eq!(
        cfg.never_call.watchlist_overlap(&cfg.watchlist),
        ["DL1ABC", "X91AA"]
    );

    // Every loader that returns warnings carries them.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(
        &path,
        "[watchlist]\npinned = ['DL1ABC', 'X91AA', 'K1ABC']\n\
         [never_call]\ncalls = ['DL1ABC', 'X9*']\n",
    )
    .unwrap();
    let (_, warnings) = Config::load_from_file_with_warnings(&path).unwrap();
    let overlap: Vec<_> = warnings
        .iter()
        .filter(|w| w.starts_with("[never_call]"))
        .collect();
    assert_eq!(overlap.len(), 2, "{warnings:?}");
    let (_, report) = Config::load_from_file_with_report(&path).unwrap();
    assert_eq!(
        report
            .warnings
            .iter()
            .filter(|w| w.starts_with("[never_call]"))
            .count(),
        2
    );
}
