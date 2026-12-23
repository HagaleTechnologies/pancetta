//! `[decode_history]` defaults, validation, merge and load (PAN-567).

use super::*;
use crate::Config;

#[test]
fn defaults_are_on_history_and_twelve_months() {
    let c: DecodeHistoryConfig = toml::from_str("").unwrap();
    assert!(c.enabled);
    assert_eq!(c.directory, "history");
    assert_eq!(c.retention_months, 12);
    assert_eq!(c, DecodeHistoryConfig::default());
    assert_eq!(Config::default().decode_history, c);
}

#[test]
fn blank_directory_is_rejected() {
    let c = DecodeHistoryConfig {
        directory: "  ".into(),
        ..Default::default()
    };
    let err = c.validate_section().unwrap_err().to_string();
    assert!(err.contains("decode_history.directory"), "{err}");

    let mut config = Config::default();
    config.decode_history.directory = String::new();
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("decode_history.directory"), "{err}");
}

#[test]
fn zero_retention_is_valid() {
    let c = DecodeHistoryConfig {
        retention_months: 0,
        ..Default::default()
    };
    c.validate_section().unwrap();
}

#[test]
fn merge_with_replaces_the_section() {
    let mut base = DecodeHistoryConfig::default();
    let overlay = DecodeHistoryConfig {
        enabled: false,
        directory: "/srv/history".into(),
        retention_months: 3,
    };
    base.merge_with(overlay.clone());
    assert_eq!(base, overlay);

    let mut config = Config::default();
    let mut other = Config::default();
    other.decode_history = overlay.clone();
    config.merge_with(other);
    assert_eq!(config.decode_history, overlay);
}

#[test]
fn absent_and_present_sections_load() {
    let dir = tempfile::tempdir().unwrap();

    let absent = dir.path().join("absent.toml");
    std::fs::write(
        &absent,
        "[station]\ncallsign = \"K5TEST\"\ngrid_square = \"EM10\"\n",
    )
    .unwrap();
    let (config, warnings) = Config::load_from_file_with_warnings(&absent).unwrap();
    assert_eq!(config.decode_history, DecodeHistoryConfig::default());
    assert!(
        !warnings.iter().any(|w| w.contains("decode_history")),
        "{warnings:?}"
    );

    let present = dir.path().join("present.toml");
    std::fs::write(
        &present,
        "[station]\ncallsign = \"K5TEST\"\ngrid_square = \"EM10\"\n\n\
         [decode_history]\nenabled = false\ndirectory = \"/srv/history\"\nretention_months = 3\n",
    )
    .unwrap();
    let (config, warnings) = Config::load_from_file_with_warnings(&present).unwrap();
    assert_eq!(
        config.decode_history,
        DecodeHistoryConfig {
            enabled: false,
            directory: "/srv/history".into(),
            retention_months: 3,
        }
    );
    assert!(
        !warnings.iter().any(|w| w.contains("Unknown config")),
        "{warnings:?}"
    );
}
