//! PAN-582: JSON result building and stage aggregation for the local
//! `opt_profile` collector. Full-precision values (f32 SNR, f64
//! frequency) serialized by `serde_json`.

use serde_json::{json, Value};

use super::args::{Mode, WindowSpec};
use super::presets::StationPreset;
use super::window::WindowRecord;
use pancetta_ft8::Protocol;

/// Aggregated stage rows: `(label, elapsed_ms, done, skipped)` summed
/// across every window (and every multipass repetition) of a pass. A
/// label that appears twice in one report sums into one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageRow {
    pub label: String,
    pub elapsed_ms: u64,
    pub done: u64,
    pub skipped: u64,
}

pub fn sum_stages(records: &[WindowRecord]) -> Vec<StageRow> {
    let mut rows: Vec<StageRow> = Vec::new();
    for record in records {
        for (label, ms, done, skipped) in &record.stages {
            if let Some(row) = rows.iter_mut().find(|r| r.label == *label) {
                row.elapsed_ms += u64::from(*ms);
                row.done += u64::from(*done);
                row.skipped += u64::from(*skipped);
            } else {
                rows.push(StageRow {
                    label: (*label).to_string(),
                    elapsed_ms: u64::from(*ms),
                    done: u64::from(*done),
                    skipped: u64::from(*skipped),
                });
            }
        }
    }
    rows
}

fn window_json(record: &WindowRecord) -> Value {
    let entries = |list: &[super::window::DecodeEntry]| {
        list.iter()
            .map(|e| {
                json!({
                    "text": e.text,
                    "snr_db": e.snr_db,
                    "freq_hz": e.freq_hz,
                    "dt_s": e.dt_s,
                })
            })
            .collect::<Vec<_>>()
    };
    json!({
        "path": record.path,
        "decoded_samples": record.decoded_samples,
        "reference": entries(&record.reference),
        "native": entries(&record.native),
        "delivered": entries(&record.delivered),
        "reference_ms": record.reference_ms,
        "native_ms": record.native_ms,
        "wall_ms": record.wall_ms,
        "cpu_ms": record.cpu_ms,
        "instructions": record.instructions,
        "instructions_multiplexed": record.instructions_multiplexed,
        "budget_exhausted": record.budget_exhausted,
        "passes_run": record.passes_run,
        "stages": record
            .stages
            .iter()
            .map(|(l, ms, done, skipped)| json!([l, ms, done, skipped]))
            .collect::<Vec<_>>(),
    })
}

/// PAN-533: the run fields `scripts/live_recall.py` reads. Both are
/// `null` in the JSON when absent, so a run without the flags differs from
/// a pre-PAN-533 run only by the added null keys (`opt_gate.py` reads
/// identity key by key and ignores them).
#[derive(Debug, Clone, Default)]
pub struct LiveRecallFields<'a> {
    /// The `--station-preset` both decoders were built from.
    pub station_preset: Option<&'a StationPreset>,
    /// The `--candidates` pass's run-level array.
    pub candidates: Option<Value>,
}

/// The whole run as one JSON object (schema 1).
#[allow(clippy::too_many_arguments)]
pub fn build_run_json(
    label: &str,
    revision: &str,
    collector_id: &str,
    host: Value,
    protocol: Protocol,
    mode: Mode,
    window: WindowSpec,
    budgets_ms: &[u64],
    ldpc_iterations: usize,
    recordings: Value,
    passes: &[Value],
    live_recall: LiveRecallFields<'_>,
) -> Value {
    json!({
        "schema": 1,
        "kind": "pancetta-opt-gate-run",
        "label": label,
        "revision": revision,
        "collector_id": collector_id,
        "host": host,
        "config": {
            "protocol": protocol_name(protocol),
            "mode": mode.as_str(),
            "window": window_name(window),
            "budgets_ms": budgets_ms,
            "ldpc_iterations": ldpc_iterations,
            "ap_context": "default",
            "budget_anchor": "dispatch",
            "counters": super::counters::status(),
            "station_preset": live_recall.station_preset.map(|p| p.name.clone()),
            "station_preset_budget_ms": live_recall.station_preset.map(|p| p.budget_ms),
            "decoder_overrides": live_recall.station_preset.map(|p| Value::Object(p.fields.clone())),
        },
        "recordings": recordings,
        "passes": passes,
        "candidates": live_recall.candidates,
    })
}

/// One budget pass as JSON: the budget, the per-window records and the
/// counters snapshot.
pub fn build_pass_json(budget_ms: u64, records: &[WindowRecord], counters: Value) -> Value {
    json!({
        "budget_ms": budget_ms,
        "windows": records.iter().map(window_json).collect::<Vec<_>>(),
        "counters": counters,
    })
}

pub fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Ft4 => "ft4",
        Protocol::Ft8 => "ft8",
        #[cfg(feature = "ft2")]
        Protocol::Ft2 => "ft2",
    }
}

pub fn window_name(window: WindowSpec) -> String {
    match window {
        WindowSpec::Recorded => "recorded".to_string(),
        WindowSpec::Production => "production".to_string(),
        WindowSpec::Samples(n) => n.to_string(),
    }
}

#[cfg(test)]
#[path = "tests/results_tests.rs"]
mod results_tests;
