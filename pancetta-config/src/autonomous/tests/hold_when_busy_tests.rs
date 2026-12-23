//! PAN-572: `[autonomous] hold_when_busy`, the opt-in manual busy hold.
use super::*;
use crate::Config;

fn load(text: &str) -> Config {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(&path, text).unwrap();
    Config::load_from_file_with_warnings(&path).unwrap().0
}

#[test]
fn hold_when_busy_defaults_off() {
    assert!(!AutonomousConfig::default().hold_when_busy);
    assert!(!Config::default().autonomous.hold_when_busy);
}

#[test]
fn missing_hold_when_busy_parses_as_off() {
    let parsed: AutonomousConfig = toml::from_str("enabled = false\n").unwrap();
    assert!(!parsed.hold_when_busy);
    assert!(
        !load("[autonomous]\nenabled = false\n")
            .autonomous
            .hold_when_busy
    );
}

#[test]
fn hold_when_busy_true_parses() {
    let parsed: AutonomousConfig = toml::from_str("hold_when_busy = true\n").unwrap();
    assert!(parsed.hold_when_busy);
    assert!(
        load("[autonomous]\nhold_when_busy = true\n")
            .autonomous
            .hold_when_busy
    );
}
