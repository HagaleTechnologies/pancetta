//! PAN-582: counter plumbing between the collector and the
//! `decode-counters` feature. Without the feature every query reports
//! "unavailable" so the same collector source builds against revisions
//! that predate it (the PAN-313 precedent for optional telemetry).

#[cfg(feature = "decode-counters")]
pub fn status() -> &'static str {
    "on"
}

#[cfg(not(feature = "decode-counters"))]
pub fn status() -> &'static str {
    "unavailable"
}

/// Reset the counters before a budget pass.
#[cfg(feature = "decode-counters")]
pub fn reset() {
    pancetta_ft8::decode_counters::reset();
}

#[cfg(not(feature = "decode-counters"))]
pub fn reset() {}

/// The counters snapshot of the pass just decoded, or `null` when the
/// build lacks the feature.
#[cfg(feature = "decode-counters")]
pub fn snapshot_json() -> serde_json::Value {
    use serde_json::json;
    let snap = pancetta_ft8::decode_counters::snapshot();
    json!({
        "bp_converged_at": snap.bp_converged_at,
        "bp_not_converged": snap.bp_not_converged,
        "bp_continuations": snap.bp_continuations,
        "bp_failed_iterations": snap.bp_failed_iterations,
        "sweeps_started": snap.sweeps_started,
        "sweep_success": snap.sweep_success,
        "sweep_success_trial": snap.sweep_success_trial,
    })
}

#[cfg(not(feature = "decode-counters"))]
pub fn snapshot_json() -> serde_json::Value {
    serde_json::Value::Null
}

/// PAN-585: the environment variable that turns on the BP trajectory
/// probe (`decode_counters::enable_probe`) for one collector run.
pub const BP_PROBE_ENV: &str = "PANCETTA_BP_PROBE_OUT";

/// The probe output path from `PANCETTA_BP_PROBE_OUT`, `None` when the
/// variable is unset or empty.
fn probe_path_from_env() -> Option<std::path::PathBuf> {
    std::env::var_os(BP_PROBE_ENV)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
}

/// Open the BP probe when `PANCETTA_BP_PROBE_OUT` is set: `Ok(Some(path))`
/// once the probe is writing there, `Ok(None)` when the variable is unset
/// or empty, `Err` when the file cannot be opened.
#[cfg(feature = "decode-counters")]
pub fn enable_probe_from_env() -> Result<Option<std::path::PathBuf>, String> {
    let Some(path) = probe_path_from_env() else {
        return Ok(None);
    };
    pancetta_ft8::decode_counters::enable_probe(&path).map_err(|e| {
        format!(
            "{BP_PROBE_ENV}: cannot open the BP probe output {}: {e}",
            path.display()
        )
    })?;
    Ok(Some(path))
}

/// Without the feature there is no probe: a set `PANCETTA_BP_PROBE_OUT`
/// is an error rather than a silently empty probe file.
#[cfg(not(feature = "decode-counters"))]
pub fn enable_probe_from_env() -> Result<Option<std::path::PathBuf>, String> {
    match probe_path_from_env() {
        None => Ok(None),
        Some(_) => Err(format!(
            "{BP_PROBE_ENV} is set but this build lacks the decode-counters feature; \
rebuild with --features decode-counters"
        )),
    }
}

/// Close the BP probe opened by [`enable_probe_from_env`], flushing its
/// file. Called once at the end of a successful run.
#[cfg(feature = "decode-counters")]
pub fn disable_probe() {
    pancetta_ft8::decode_counters::disable_probe();
}

#[cfg(not(feature = "decode-counters"))]
pub fn disable_probe() {}
