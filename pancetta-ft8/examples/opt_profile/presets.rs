//! PAN-533: the station's decoder presets for the local `opt_profile`
//! collector.
//!
//! `pancetta/src/coordinator/effort.rs` `apply_effort_overrides` is
//! `pub(crate)`, so this example cannot call it. The fields each preset
//! writes for FT8 live in `station_presets.json` instead, and
//! `pancetta/src/coordinator/tests/station_presets_tests.rs` fails when the
//! table and the production overrides disagree.

use serde_json::Value;

use pancetta_ft8::{Ft8Config, Protocol};

/// The committed preset table (FT8 only).
pub const STATION_PRESETS_JSON: &str = include_str!("station_presets.json");

/// One preset: its name, the budget the station runs it at and the
/// `Ft8Config` fields it overrides, as JSON values keyed by field name.
#[derive(Debug, Clone, PartialEq)]
pub struct StationPreset {
    pub name: String,
    pub budget_ms: u64,
    pub fields: serde_json::Map<String, Value>,
}

/// Every preset in `text`, in table order. An unknown field name, a field
/// of the wrong JSON type or a missing `budget_ms` is a load error, so the
/// table cannot carry a field `config_for` would silently ignore.
pub fn load_presets(text: &str) -> Result<Vec<StationPreset>, String> {
    let root: Value =
        serde_json::from_str(text).map_err(|e| format!("station presets: invalid JSON: {e}"))?;
    if root.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err("station presets: schema must be 1".to_string());
    }
    let presets = root
        .get("presets")
        .and_then(Value::as_object)
        .ok_or_else(|| "station presets: missing \"presets\" object".to_string())?;
    let mut out = Vec::with_capacity(presets.len());
    for (name, entry) in presets {
        let budget_ms = entry
            .get("budget_ms")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("station preset {name}: missing integer budget_ms"))?;
        let fields = entry
            .get("fields")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("station preset {name}: missing \"fields\" object"))?
            .clone();
        let preset = StationPreset {
            name: name.clone(),
            budget_ms,
            fields,
        };
        // Validate every field by applying it once.
        let mut probe = Ft8Config::default();
        apply_fields(&preset, &mut probe)?;
        out.push(preset);
    }
    Ok(out)
}

/// The committed table's preset called `name`, or `None` for an unknown
/// name.
pub fn find_preset(name: &str) -> Option<StationPreset> {
    load_presets(STATION_PRESETS_JSON)
        .expect("the committed station_presets.json loads")
        .into_iter()
        .find(|p| p.name == name)
}

/// The names in the committed table, in table order.
pub fn preset_names() -> Vec<String> {
    load_presets(STATION_PRESETS_JSON)
        .expect("the committed station_presets.json loads")
        .into_iter()
        .map(|p| p.name)
        .collect()
}

fn apply_fields(preset: &StationPreset, config: &mut Ft8Config) -> Result<(), String> {
    let bad = |field: &str, want: &str| {
        format!(
            "station preset {}: field {field} must be {want}",
            preset.name
        )
    };
    for (field, value) in &preset.fields {
        match field.as_str() {
            "fine_sync_enabled" => {
                config.fine_sync_enabled = value.as_bool().ok_or_else(|| bad(field, "a bool"))?
            }
            "impulse_robust_llr" => {
                config.impulse_robust_llr = if value.is_null() {
                    None
                } else {
                    Some(
                        value
                            .as_f64()
                            .ok_or_else(|| bad(field, "a number or null"))?,
                    )
                }
            }
            "max_decode_passes" => {
                config.max_decode_passes =
                    value.as_u64().ok_or_else(|| bad(field, "an integer"))? as usize
            }
            "time_varying_subtraction_enabled" => {
                config.time_varying_subtraction_enabled =
                    value.as_bool().ok_or_else(|| bad(field, "a bool"))?
            }
            other => {
                return Err(format!(
                    "station preset {}: unknown field {other:?}",
                    preset.name
                ))
            }
        }
    }
    Ok(())
}

/// The decoder config the collector builds both decoders from:
/// `Ft8Config { protocol, ..Ft8Config::default() }`, the production
/// starting point (`coordinator/mod.rs`), with the preset's fields applied
/// when one is given. `ldpc_iterations` and `bp_early_stop` (PAN-585, the
/// `--bp-early-stop` kill switch) apply to the native decoder only (the
/// caller passes the defaults for the reference decoder).
pub fn config_for(
    preset: Option<&StationPreset>,
    protocol: Protocol,
    ldpc_iterations: usize,
    bp_early_stop: bool,
) -> Ft8Config {
    let mut config = Ft8Config {
        protocol,
        ldpc_iterations,
        ..Ft8Config::default()
    };
    set_bp_early_stop(&mut config, bp_early_stop);
    if let Some(preset) = preset {
        apply_fields(preset, &mut config).expect("preset fields validated at load");
    }
    config
}

/// PAN-585: `opt_gate.py run --base <rev>` builds this collector against a
/// base whose library predates the PAN-585 API (`Ft8Config::bp_early_stop`,
/// the BP probe, `bp_failed_iterations`) with `--cfg opt_profile_pre_pan585`,
/// so one collector source builds against both revisions. Such a library
/// has no early-stop rule: the switch is ignored there, and the run records
/// it as `null` ([`library_bp_early_stop`]).
#[cfg(not(opt_profile_pre_pan585))]
fn set_bp_early_stop(config: &mut Ft8Config, on: bool) {
    config.bp_early_stop = on;
}

#[cfg(opt_profile_pre_pan585)]
fn set_bp_early_stop(_config: &mut Ft8Config, _on: bool) {}

/// The library's default for the early-stop switch (the reference decoder
/// and the legacy form use it); `false` for a pre-PAN-585 library, which
/// has no rule.
#[cfg(not(opt_profile_pre_pan585))]
pub fn default_bp_early_stop() -> bool {
    Ft8Config::default().bp_early_stop
}

#[cfg(opt_profile_pre_pan585)]
pub fn default_bp_early_stop() -> bool {
    false
}

/// The early-stop setting the run's config identity records: the switch,
/// or `None` (JSON `null`) when the library has no early-stop rule.
#[cfg(not(opt_profile_pre_pan585))]
pub fn library_bp_early_stop(requested: bool) -> Option<bool> {
    Some(requested)
}

#[cfg(opt_profile_pre_pan585)]
pub fn library_bp_early_stop(_requested: bool) -> Option<bool> {
    None
}

#[cfg(test)]
#[path = "tests/presets_tests.rs"]
mod presets_tests;
