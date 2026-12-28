//! PAN-575: `[network.lotw_activity]` defaults, partial-table parsing,
//! replacement merge (I27) and the `max_age_days` bound.

use super::*;
use crate::Config;

fn parse(toml_text: &str) -> Config {
    toml::from_str(toml_text).expect("the table must parse")
}

#[test]
fn defaults_are_off_with_a_year_limit() {
    let section = LotwActivityConfig::default();
    assert!(!section.enabled);
    assert_eq!(section.max_age_days, 365);
    let config = Config::default();
    assert!(!config.network.lotw_activity.enabled);
    assert_eq!(config.network.lotw_activity.max_age_days, 365);
}

#[test]
fn partial_table_loads_the_documented_defaults() {
    let parsed = parse("[network.lotw_activity]\nenabled = true\n");
    assert!(parsed.network.lotw_activity.enabled);
    assert_eq!(parsed.network.lotw_activity.max_age_days, 365);
}

#[test]
fn explicit_override_survives_the_real_merge() {
    let parsed = parse("[network.lotw_activity]\nenabled = true\nmax_age_days = 30\n");
    let mut base = Config::default();
    assert!(!base.network.lotw_activity.enabled);
    base.merge_with(parsed);
    assert!(base.network.lotw_activity.enabled);
    assert_eq!(base.network.lotw_activity.max_age_days, 30);
}

#[test]
fn the_upload_setting_stays_separate() {
    let parsed = parse("[network.lotw]\nenabled = true\n");
    assert!(parsed.network.lotw.enabled);
    assert!(
        !parsed.network.lotw_activity.enabled,
        "turning LoTW uploads on must not turn the activity marker on"
    );
    let parsed = parse("[network.lotw_activity]\nenabled = true\n");
    assert!(!parsed.network.lotw.enabled);
}

#[test]
fn zero_age_limit_is_rejected_by_validation() {
    let mut config = parse("[network.lotw_activity]\nenabled = true\n");
    config.network.lotw_activity.max_age_days = 0;
    let err = config.validate().expect_err("zero must be rejected");
    let message = err.to_string();
    assert!(
        message.contains("network.lotw_activity.max_age_days must be at least 1"),
        "unexpected error: {message}"
    );
    // The default and a partial table still validate.
    assert!(Config::default().validate().is_ok());
    assert!(parse("[network.lotw_activity]\nenabled = true\n")
        .validate()
        .is_ok());
    assert!(parse("[network.lotw_activity]\nmax_age_days = 1\n")
        .validate()
        .is_ok());
}

/// AC5 in one place: documented defaults, partial-table defaults, a real
/// merge that carries an explicit override, and the zero rejection.
#[test]
fn lotw_activity_config_defaults_merge_and_validation() {
    assert!(!Config::default().network.lotw_activity.enabled);
    assert_eq!(Config::default().network.lotw_activity.max_age_days, 365);
    let partial = parse("[network.lotw_activity]\nenabled = true\n");
    assert!(partial.network.lotw_activity.enabled);
    assert_eq!(partial.network.lotw_activity.max_age_days, 365);
    let mut merged = Config::default();
    merged.merge_with(parse(
        "[network.lotw_activity]\nenabled = true\nmax_age_days = 30\n",
    ));
    assert!(merged.network.lotw_activity.enabled);
    assert_eq!(merged.network.lotw_activity.max_age_days, 30);
    let mut zero = merged.clone();
    zero.network.lotw_activity.max_age_days = 0;
    assert!(zero.validate().is_err());
}
