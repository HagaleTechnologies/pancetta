//! PAN-533: the station preset table and the config it builds.

use super::*;

#[test]
fn table_parses_with_three_presets() {
    let presets = load_presets(STATION_PRESETS_JSON).expect("table loads");
    let budgets: Vec<(String, u64)> = presets
        .iter()
        .map(|p| (p.name.clone(), p.budget_ms))
        .collect();
    assert_eq!(budgets.len(), 3);
    for (name, budget) in [("eco", 1), ("standard", 250), ("deep", 1000)] {
        assert!(
            budgets.contains(&(name.to_string(), budget)),
            "{name} at {budget} ms missing from {budgets:?}"
        );
    }
    assert_eq!(find_preset("deep").expect("deep").budget_ms, 1000);
    assert!(find_preset("max").is_none());
}

#[test]
fn deep_preset_sets_impulse_llr_and_one_pass() {
    let deep = find_preset("deep").expect("deep");
    let cfg = config_for(Some(&deep), Protocol::Ft8, 50, true);
    assert_eq!(cfg.impulse_robust_llr, Some(6.0));
    assert_eq!(cfg.max_decode_passes, 1);
    assert!(!cfg.fine_sync_enabled);
    assert!(!cfg.time_varying_subtraction_enabled);
    assert_eq!(cfg.protocol, Protocol::Ft8);
    assert_eq!(cfg.ldpc_iterations, 50);

    let eco = find_preset("eco").expect("eco");
    assert!(config_for(Some(&eco), Protocol::Ft8, 50, true).fine_sync_enabled);

    // No preset: the plain default, as opt_profile built it before PAN-533.
    let plain = config_for(
        None,
        Protocol::Ft8,
        Ft8Config::default().ldpc_iterations,
        Ft8Config::default().bp_early_stop,
    );
    assert_eq!(
        format!("{plain:?}"),
        format!(
            "{:?}",
            Ft8Config {
                protocol: Protocol::Ft8,
                ..Ft8Config::default()
            }
        )
    );
}

#[test]
fn unknown_field_is_a_load_error() {
    let text = r#"{"schema": 1, "presets": {"deep": {"budget_ms": 1000,
        "fields": {"max_decode_passes": 1, "osd_depth_typo": 2}}}}"#;
    let err = load_presets(text).expect_err("unknown field refused");
    assert!(err.contains("osd_depth_typo"), "{err}");

    let wrong_type = r#"{"schema": 1, "presets": {"deep": {"budget_ms": 1000,
        "fields": {"fine_sync_enabled": 1}}}}"#;
    assert!(load_presets(wrong_type).is_err());
}

#[test]
fn bp_early_stop_follows_the_flag() {
    // PAN-585: --bp-early-stop off is the kill switch; on is the default.
    assert!(Ft8Config::default().bp_early_stop);
    let off = config_for(None, Protocol::Ft8, 100, false);
    assert!(!off.bp_early_stop);
    let on = config_for(None, Protocol::Ft8, 100, true);
    assert!(on.bp_early_stop);
    // A station preset never overrides the flag.
    let deep = find_preset("deep").expect("deep");
    assert!(!config_for(Some(&deep), Protocol::Ft8, 100, false).bp_early_stop);
    assert!(config_for(Some(&deep), Protocol::Ft8, 100, true).bp_early_stop);
}
