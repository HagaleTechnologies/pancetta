//! PAN-569: `[network.psk_reporter.heard_by] enabled` is off by default,
//! separate from uploads, parses from a partial table and survives
//! `merge_with` (I27).

use super::*;
use crate::Config;
use crate::ConfigSection;

fn parse(toml_text: &str) -> Config {
    toml::from_str(toml_text).expect("the table must parse")
}

#[test]
fn heard_by_is_off_by_default() {
    assert!(!HeardByConfig::default().enabled);
    assert!(!PskReporterConfig::default().heard_by.enabled);
    assert!(!Config::default().network.psk_reporter.heard_by.enabled);
}

#[test]
fn uploads_on_leaves_heard_by_off() {
    let parsed = parse("[network.psk_reporter]\nenabled = true\n");
    assert!(parsed.network.psk_reporter.enabled);
    assert!(
        !parsed.network.psk_reporter.heard_by.enabled,
        "turning uploads on must not turn the heard-by query on"
    );
}

#[test]
fn heard_by_table_parses_and_merges() {
    let parsed = parse("[network.psk_reporter.heard_by]\nenabled = true\n");
    assert!(parsed.network.psk_reporter.heard_by.enabled);
    assert!(
        !parsed.network.psk_reporter.enabled,
        "turning the heard-by query on must not turn uploads on"
    );

    let mut base = Config::default();
    assert!(!base.network.psk_reporter.heard_by.enabled);
    base.merge_with(parsed);
    assert!(
        base.network.psk_reporter.heard_by.enabled,
        "merge_with must carry [network.psk_reporter.heard_by] by replacement"
    );
}
