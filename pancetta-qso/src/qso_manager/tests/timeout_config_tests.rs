use super::TimeoutConfig;

#[test]
fn timeout_config_default_qso_stall_switch_after_is_4() {
    let config = TimeoutConfig::default();
    assert_eq!(config.qso_stall_switch_after, 4);
}

/// PAN-572: the busy hold is off unless configured, and a serialized
/// `TimeoutConfig` from before the key existed still parses (as off).
#[test]
fn hold_when_busy_defaults_off_and_old_json_parses() {
    assert!(!TimeoutConfig::default().hold_when_busy);
    let mut json = serde_json::to_value(TimeoutConfig::default()).unwrap();
    json.as_object_mut().unwrap().remove("hold_when_busy");
    let parsed: TimeoutConfig = serde_json::from_value(json).unwrap();
    assert!(!parsed.hold_when_busy);
}
