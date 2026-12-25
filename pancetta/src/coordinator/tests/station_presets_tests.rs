//! PAN-533: drift guard for the `opt_profile` station preset table.
//!
//! `pancetta-ft8/examples/opt_profile/station_presets.json` copies, for
//! FT8, the `Ft8Config` fields `apply_effort_overrides` writes for Eco,
//! Standard and Deep, because the example cannot call this crate-private
//! function. These tests fail when the two disagree, so the shipped-pipeline
//! recall tool (`scripts/live_recall.py`) always measures the config the
//! station runs.

use super::*;

const TABLE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../pancetta-ft8/examples/opt_profile/station_presets.json"
));

fn table() -> serde_json::Value {
    serde_json::from_str(TABLE).expect("station_presets.json is valid JSON")
}

fn ft8_default() -> Ft8Config {
    Ft8Config {
        protocol: pancetta_ft8::Protocol::Ft8,
        ..Ft8Config::default()
    }
}

/// Apply one preset's JSON fields the way `opt_profile`'s `presets.rs`
/// does. Every field name `apply_effort_overrides` can write is listed; an
/// unknown one panics.
fn apply_json_fields(fields: &serde_json::Map<String, serde_json::Value>, config: &mut Ft8Config) {
    for (name, value) in fields {
        match name.as_str() {
            "fine_sync_enabled" => {
                config.fine_sync_enabled = value.as_bool().expect("fine_sync_enabled bool")
            }
            "impulse_robust_llr" => config.impulse_robust_llr = value.as_f64(),
            "max_decode_passes" => {
                config.max_decode_passes =
                    value.as_u64().expect("max_decode_passes integer") as usize
            }
            "time_varying_subtraction_enabled" => {
                config.time_varying_subtraction_enabled = value
                    .as_bool()
                    .expect("time_varying_subtraction_enabled bool")
            }
            other => panic!("station_presets.json: unknown field {other:?}"),
        }
    }
}

fn preset_entry<'a>(table: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    table["presets"]
        .get(name)
        .unwrap_or_else(|| panic!("station_presets.json lacks preset {name}"))
}

#[test]
fn json_table_matches_apply_effort_overrides() {
    let table = table();
    let presets = table["presets"].as_object().expect("presets object");
    assert_eq!(
        presets.len(),
        3,
        "the table covers exactly eco, standard and deep"
    );
    for (name, effort) in [
        ("eco", DecodeEffort::Eco),
        ("standard", DecodeEffort::Standard),
        ("deep", DecodeEffort::Deep),
    ] {
        let entry = preset_entry(&table, name);
        let budget_ms = entry["budget_ms"].as_u64().expect("budget_ms");
        assert_eq!(
            budget_ms,
            preset_budget_ms(effort, HardwareTier::Fast),
            "{name}: budget_ms"
        );

        let mut production = ft8_default();
        apply_effort_overrides(effort, HardwareTier::Fast, budget_ms, &mut production);

        let mut from_table = ft8_default();
        apply_json_fields(
            entry["fields"].as_object().expect("fields object"),
            &mut from_table,
        );

        assert_eq!(
            format!("{production:?}"),
            format!("{from_table:?}"),
            "{name}: station_presets.json disagrees with apply_effort_overrides"
        );
    }
}

#[test]
fn auto_tiers_map_to_the_table() {
    let table = table();
    for (tier, name, effort) in [
        (HardwareTier::Fast, "deep", DecodeEffort::Deep),
        (HardwareTier::Moderate, "standard", DecodeEffort::Standard),
        (HardwareTier::Slow, "eco", DecodeEffort::Eco),
    ] {
        assert_eq!(resolve_effective_effort(DecodeEffort::Auto, tier), effort);
        let budget_ms = preset_budget_ms(DecodeEffort::Auto, tier);
        assert_eq!(
            Some(budget_ms),
            preset_entry(&table, name)["budget_ms"].as_u64(),
            "Auto on {tier:?}"
        );
    }
    assert_eq!(
        preset_budget_ms(DecodeEffort::Auto, HardwareTier::Fast),
        1000
    );
    assert_eq!(
        resolve_effective_effort(DecodeEffort::Auto, HardwareTier::Fast),
        DecodeEffort::Deep
    );
}

#[test]
#[should_panic(expected = "unknown field")]
fn unknown_field_is_rejected() {
    let fields = serde_json::json!({"max_decode_passes": 1, "osd_depth": 2});
    let mut config = ft8_default();
    apply_json_fields(fields.as_object().expect("object"), &mut config);
}
