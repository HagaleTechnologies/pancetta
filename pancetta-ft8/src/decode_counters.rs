//! PAN-582: process-global decode counters read by the local `opt_profile`
//! example (`examples/opt_profile/`). Not part of the stable API; never on
//! in a station build.
//!
//! Everything here is inert unless the crate is built with the
//! `decode-counters` cargo feature, which only local profiling runs enable.
//! The counters are process-global atomics because the decode work runs on
//! rayon workers; they never feed back into the decoder, so the decode
//! output is byte-identical with and without the feature (invariant I22).

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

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
/// PAN-585: total BP iterations actually run by runs that did not converge
/// (an exhausted run adds its ceiling, a run the early-stop ladder stopped
/// adds the iteration it stopped at).
static BP_FAILED_ITERATIONS: AtomicU64 = AtomicU64::new(0);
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
    /// PAN-585: BP iterations spent on runs that did not converge, summed
    /// from the iterations each failed run actually ran. This is the
    /// measured form of the ticket's "iterations spent on failed attempts"
    /// (`bp_not_converged * 100` was only ever an upper bound).
    pub bp_failed_iterations: u64,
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
    BP_FAILED_ITERATIONS.store(0, Ordering::Relaxed);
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
        bp_failed_iterations: BP_FAILED_ITERATIONS.load(Ordering::Relaxed),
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

/// Record one BP run. For a converged run `iterations` is the 1-based
/// global iteration at which the syndrome cleared (a continuation counts
/// from the start of the floor run it resumed). For a failed run it is the
/// sweeps this run itself performed: the ceiling for an exhausted run, the
/// stop iteration for a run the PAN-585 early-stop ladder ended, and only
/// the additional sweeps for a continuation, whose floor run recorded its
/// own. `continuation` marks the escalation ladder's deep rung, which is
/// its own run.
pub(crate) fn record_bp(iterations: usize, converged: bool, continuation: bool) {
    if continuation {
        BP_CONTINUATIONS.fetch_add(1, Ordering::Relaxed);
    }
    if converged {
        let idx = iterations.saturating_sub(1).min(BP_HISTOGRAM_LEN - 1);
        BP_CONVERGED_AT[idx].fetch_add(1, Ordering::Relaxed);
    } else {
        BP_NOT_CONVERGED.fetch_add(1, Ordering::Relaxed);
        BP_FAILED_ITERATIONS.fetch_add(iterations as u64, Ordering::Relaxed);
        #[cfg(test)]
        THREAD_FAILED_ITERATIONS.with(|c| c.set(c.get() + iterations as u64));
    }
}

// Tests only: this thread's share of `BP_FAILED_ITERATIONS`. The global
// total is shared with every test running BP concurrently (and reset by the
// counter tests), so a test that counts its own BP runs reads this instead.
#[cfg(test)]
thread_local! {
    static THREAD_FAILED_ITERATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Tests only: failed-attempt iterations recorded on this thread so far.
#[cfg(test)]
pub(crate) fn thread_failed_iterations() -> u64 {
    THREAD_FAILED_ITERATIONS.with(|c| c.get())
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

// ---------------------------------------------------------------------------
// PAN-585: BP trajectory probe. Opt-in research sink, off unless a local
// profiling run calls [`enable_probe`] (the `opt_profile` collector does so
// when `PANCETTA_BP_PROBE_OUT` is set). It writes one line per layered BP
// run: `converged_at,c1,c2,...` where `converged_at` is the 1-based
// converging iteration (0 = never converged) and `c_i` is the unsatisfied
// parity-check count after sweep `i`, for every iteration that did not
// converge. [`disable_probe`] ends a complete capture with
// `end,<runs written>`; a capture without that line, or whose count does not
// match, is incomplete. `scripts/bp_early_stop_refit.py` reads these logs to
// refit the early-stop ladder and rejects an incomplete one. Like every
// counter here it never feeds back into the decoder.
// ---------------------------------------------------------------------------

/// Header line written once at the top of a probe file.
pub const PROBE_HEADER: &str = "converged_at,unsat_by_iteration";

/// First field of the line that ends a complete probe capture:
/// `end,<runs written>`.
pub const PROBE_END: &str = "end";

static PROBE_ENABLED: AtomicBool = AtomicBool::new(false);

struct ProbeSink {
    // Unbuffered on purpose: the sink lives in a static that is never
    // dropped, so a buffered writer would lose its tail at process exit.
    // One `write` per BP run is noise next to the run itself, and only
    // probe runs pay it.
    writer: Option<Box<dyn Write + Send>>,
    /// Run lines written since the probe opened.
    runs: u64,
    /// The first write error since the probe opened. Once set the probe is
    /// closed and [`disable_probe`] reports the capture as incomplete.
    error: Option<String>,
}

static PROBE_SINK: Mutex<ProbeSink> = Mutex::new(ProbeSink {
    writer: None,
    runs: 0,
    error: None,
});

/// Start writing BP trajectory lines to `path` (created or truncated, the
/// header written first). Replaces any probe already open.
pub fn enable_probe(path: &Path) -> std::io::Result<()> {
    enable_probe_writer(Box::new(File::create(path)?))
}

/// Start writing BP trajectory lines to `writer`, the header first.
/// Replaces any probe already open and clears its run count and error.
pub(crate) fn enable_probe_writer(mut writer: Box<dyn Write + Send>) -> std::io::Result<()> {
    writeln!(writer, "{PROBE_HEADER}")?;
    let mut sink = PROBE_SINK.lock().unwrap_or_else(|e| e.into_inner());
    sink.writer = Some(writer);
    sink.runs = 0;
    sink.error = None;
    PROBE_ENABLED.store(true, Ordering::Relaxed);
    Ok(())
}

/// Stop the probe and close its file. On success the capture ends with
/// `end,<runs>` and this returns the number of run lines written. It
/// returns an error, and writes no end line, when any write since the
/// probe opened failed: the file then holds only a prefix of the runs.
/// A no-op returning `Ok(0)` when no probe was opened.
pub fn disable_probe() -> std::io::Result<u64> {
    PROBE_ENABLED.store(false, Ordering::Relaxed);
    let mut sink = PROBE_SINK.lock().unwrap_or_else(|e| e.into_inner());
    let runs = sink.runs;
    let writer = sink.writer.take();
    if let Some(error) = sink.error.take() {
        return Err(std::io::Error::other(format!(
            "a BP probe write failed after {runs} runs ({error}); the capture is incomplete"
        )));
    }
    match writer {
        Some(mut writer) => {
            writeln!(writer, "{PROBE_END},{runs}")?;
            writer.flush()?;
            Ok(runs)
        }
        None => Ok(0),
    }
}

/// Whether a probe is open. Cheap (one relaxed load); the BP loop only
/// counts unsatisfied checks every iteration when this is true.
pub fn probe_enabled() -> bool {
    PROBE_ENABLED.load(Ordering::Relaxed)
}

/// Format one probe line (no trailing newline).
pub(crate) fn probe_line(converged_at: usize, unsat_per_iteration: &[usize]) -> String {
    let mut line = converged_at.to_string();
    for count in unsat_per_iteration {
        line.push(',');
        line.push_str(&count.to_string());
    }
    line
}

/// Append one BP run to the probe. A write error closes the probe rather
/// than disturb the decode, and is kept for [`disable_probe`] to report.
pub(crate) fn probe_record_run(converged_at: usize, unsat_per_iteration: &[usize]) {
    if !probe_enabled() {
        return;
    }
    let line = probe_line(converged_at, unsat_per_iteration);
    let mut sink = PROBE_SINK.lock().unwrap_or_else(|e| e.into_inner());
    let result = match sink.writer.as_mut() {
        Some(writer) => writeln!(writer, "{line}"),
        None => return,
    };
    match result {
        Ok(()) => sink.runs += 1,
        Err(e) => {
            PROBE_ENABLED.store(false, Ordering::Relaxed);
            sink.writer = None;
            sink.error = Some(e.to_string());
        }
    }
}

#[cfg(test)]
#[path = "decode_counters/tests/counter_tests.rs"]
mod counter_tests;
