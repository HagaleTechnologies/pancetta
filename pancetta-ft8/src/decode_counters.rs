//! PAN-582: process-global decode counters read by the local `opt_profile`
//! example (`examples/opt_profile/`). Not part of the stable API; never on
//! in a station build.
//!
//! Everything here is inert unless the crate is built with the
//! `decode-counters` cargo feature, which only local profiling runs enable.
//! The counters are process-global atomics because the decode work runs on
//! rayon workers; they never feed back into the decoder, so the decode
//! output is byte-identical with and without the feature (invariant I22).

use std::sync::atomic::{AtomicU64, Ordering};

/// Histogram width: one cell per possible converged iteration (1-based,
/// clamped into the last cell), matching the 129+ bucket of the report.
const BP_HISTOGRAM_LEN: usize = 256;
/// Fallback-sweep grid: 7 time offsets by 3 frequency offsets.
const SWEEP_DT_LEN: usize = 7;
const SWEEP_DF_LEN: usize = 3;
/// One cell per sweep trial ordinal (1-based, clamped into the last cell).
const SWEEP_TRIAL_LEN: usize = 21;

static BP_CONVERGED_AT: [AtomicU64; BP_HISTOGRAM_LEN] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: AtomicU64 = AtomicU64::new(0);
    [ZERO; BP_HISTOGRAM_LEN]
};
static BP_NOT_CONVERGED: AtomicU64 = AtomicU64::new(0);
static BP_CONTINUATIONS: AtomicU64 = AtomicU64::new(0);
static SWEEPS_STARTED: AtomicU64 = AtomicU64::new(0);
static SWEEP_SUCCESS: [[AtomicU64; SWEEP_DF_LEN]; SWEEP_DT_LEN] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const ROW: [AtomicU64; SWEEP_DF_LEN] = {
        #[allow(clippy::declare_interior_mutable_const)]
        const ZERO: AtomicU64 = AtomicU64::new(0);
        [ZERO; SWEEP_DF_LEN]
    };
    [ROW; SWEEP_DT_LEN]
};
static SWEEP_SUCCESS_TRIAL: [AtomicU64; SWEEP_TRIAL_LEN] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: AtomicU64 = AtomicU64::new(0);
    [ZERO; SWEEP_TRIAL_LEN]
};

/// Plain-data copy of every counter, for reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Converged BP runs by 1-based iteration (clamped into the last cell).
    pub bp_converged_at: Vec<u64>,
    /// BP runs that exhausted `max_iterations` without converging.
    pub bp_not_converged: u64,
    /// BP runs that were continuation runs (the escalation ladder's deep
    /// rung), counted separately because a floor run that hands off to a
    /// continuation is itself counted as not converged.
    pub bp_continuations: u64,
    /// Fallback sweeps started (one per candidate that reached the sweep).
    pub sweeps_started: u64,
    /// Successful sweep trials by `[dt_index][df_index]` (7 by 3).
    pub sweep_success: Vec<Vec<u64>>,
    /// Successful sweep trials by 1-based trial ordinal (21 cells).
    pub sweep_success_trial: Vec<u64>,
}

/// Reset every counter to zero.
pub fn reset() {
    for cell in &BP_CONVERGED_AT {
        cell.store(0, Ordering::Relaxed);
    }
    BP_NOT_CONVERGED.store(0, Ordering::Relaxed);
    BP_CONTINUATIONS.store(0, Ordering::Relaxed);
    SWEEPS_STARTED.store(0, Ordering::Relaxed);
    for row in &SWEEP_SUCCESS {
        for cell in row {
            cell.store(0, Ordering::Relaxed);
        }
    }
    for cell in &SWEEP_SUCCESS_TRIAL {
        cell.store(0, Ordering::Relaxed);
    }
}

/// Read every counter.
pub fn snapshot() -> Snapshot {
    Snapshot {
        bp_converged_at: BP_CONVERGED_AT
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .collect(),
        bp_not_converged: BP_NOT_CONVERGED.load(Ordering::Relaxed),
        bp_continuations: BP_CONTINUATIONS.load(Ordering::Relaxed),
        sweeps_started: SWEEPS_STARTED.load(Ordering::Relaxed),
        sweep_success: SWEEP_SUCCESS
            .iter()
            .map(|row| row.iter().map(|c| c.load(Ordering::Relaxed)).collect())
            .collect(),
        sweep_success_trial: SWEEP_SUCCESS_TRIAL
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .collect(),
    }
}

/// Record one BP run. `iterations` is the 1-based global iteration count
/// (the iteration at which the syndrome cleared for a converged run,
/// `max_iterations` for an exhausted one). `continuation` marks the
/// escalation ladder's deep rung, which is its own run.
pub(crate) fn record_bp(iterations: usize, converged: bool, continuation: bool) {
    if continuation {
        BP_CONTINUATIONS.fetch_add(1, Ordering::Relaxed);
    }
    if converged {
        let idx = iterations.saturating_sub(1).min(BP_HISTOGRAM_LEN - 1);
        BP_CONVERGED_AT[idx].fetch_add(1, Ordering::Relaxed);
    } else {
        BP_NOT_CONVERGED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Record one started fallback sweep.
pub(crate) fn record_sweep_start() {
    SWEEPS_STARTED.fetch_add(1, Ordering::Relaxed);
}

/// Record one successful fallback-sweep trial at grid position
/// `(dt_index, df_index)` on its `trial_ordinal`-th admitted trial.
/// Out-of-range indices are clamped into the last cell, never panicked.
pub(crate) fn record_sweep_success(dt_index: usize, df_index: usize, trial_ordinal: u32) {
    let dt = dt_index.min(SWEEP_DT_LEN - 1);
    let df = df_index.min(SWEEP_DF_LEN - 1);
    let trial = trial_ordinal.clamp(1, SWEEP_TRIAL_LEN as u32) as usize - 1;
    SWEEP_SUCCESS[dt][df].fetch_add(1, Ordering::Relaxed);
    SWEEP_SUCCESS_TRIAL[trial].fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
#[path = "decode_counters/tests/counter_tests.rs"]
mod counter_tests;
