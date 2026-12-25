//! PAN-582: the per-window production decode pass for the local
//! `opt_profile` collector: the ft8_lib reference pass overlapped with
//! the budgeted native pass (`run_overlapped_passes`), then
//! `merge_ft8lib_first`, then `drop_unresolved_hash_twins` — the exact
//! shipped window path, with a neutral `ApContext` and the deadline
//! anchored at window dispatch.

use std::time::{Duration, Instant};

use pancetta_ft8::budget::DecodeBudget;
use pancetta_ft8::merge::{drop_unresolved_hash_twins, merge_ft8lib_first};
use pancetta_ft8::window_execution::run_overlapped_passes;
use pancetta_ft8::{ApContext, DecodedMessage, Ft8Config, Ft8Decoder, Protocol};

use super::args::Mode;
use super::cost::{cpu_ms, interval_instructions, InstructionsState};

/// One decode, at full precision, as the gate compares it.
#[derive(Debug, Clone)]
pub struct DecodeEntry {
    pub text: String,
    pub snr_db: f32,
    pub freq_hz: f64,
    pub dt_s: f64,
}

impl DecodeEntry {
    fn of(msg: &DecodedMessage) -> Self {
        Self {
            text: msg.text.clone(),
            snr_db: msg.snr_db,
            freq_hz: msg.frequency_offset,
            dt_s: msg.time_offset,
        }
    }
}

/// One window's result: the three decode sets, the costs and the budget
/// report.
#[derive(Debug, Clone, Default)]
pub struct WindowRecord {
    pub path: String,
    pub decoded_samples: usize,
    pub reference: Vec<DecodeEntry>,
    pub native: Vec<DecodeEntry>,
    pub delivered: Vec<DecodeEntry>,
    pub reference_ms: f64,
    pub native_ms: f64,
    pub wall_ms: f64,
    pub cpu_ms: f64,
    /// Instructions over the window, `None` when unavailable or multiplexed.
    pub instructions: Option<u64>,
    /// The counter was multiplexed (PMU overcommitted) for part of the
    /// window, so `instructions` is `None` rather than an incomplete count.
    pub instructions_multiplexed: bool,
    pub budget_exhausted: bool,
    pub passes_run: u32,
    pub stages: Vec<(&'static str, u32, u32, u32)>,
}

/// The overlap's output, unwrapped: both decode sets, the native pass's
/// budget report and each branch's decode duration.
#[derive(Debug)]
pub struct PassOutput {
    pub reference: Vec<DecodedMessage>,
    pub native: Vec<DecodedMessage>,
    pub report: pancetta_ft8::DecodeBudgetReport,
    pub reference_ms: f64,
    pub native_ms: f64,
}

/// The production overlap: the ft8_lib reference pass on a scoped child
/// thread, the budgeted native pass on the calling thread, joined before
/// returning. Merge and twin-drop happen in the caller.
///
/// `reference_decoder` is moved into the overlap's reference closure
/// (the child thread); `None` skips the reference pass (`--mode
/// native`). `Mode::Ref` skips the native pass. Both still merge, so a
/// single-side run reports the same delivered set the ticket's example
/// did.
pub fn production_pass(
    reference_decoder: Option<Ft8Decoder>,
    native: &mut Ft8Decoder,
    protocol: Protocol,
    mode: Mode,
    samples: &[f32],
    budget: DecodeBudget,
) -> PassOutput {
    let out = run_overlapped_passes(
        move || match reference_decoder {
            Some(decoder) => {
                decoder
                    .decode_window_ft8lib_with_context_and_capture(samples, protocol)
                    .0
            }
            None => Vec::new(),
        },
        || {
            if mode == Mode::Ref {
                (Vec::new(), pancetta_ft8::DecodeBudgetReport::default())
            } else {
                native
                    .decode_window_with_ap_scoped_partner_budgeted(
                        samples,
                        &ApContext::default(),
                        None,
                        None,
                        budget,
                    )
                    .expect("native decode")
            }
        },
    );
    if out.reference.is_none() || out.native.is_none() {
        panic!("a decode pass panicked");
    }
    let reference = out.reference.expect("checked above");
    let (native, report) = out.native.expect("checked above");
    PassOutput {
        reference,
        native,
        report,
        reference_ms: out.reference_elapsed.as_secs_f64() * 1_000.0,
        native_ms: out.native_elapsed.as_secs_f64() * 1_000.0,
    }
}

/// Decode one window through the production path: the overlap above,
/// then `merge_ft8lib_first`, then `drop_unresolved_hash_twins`.
///
/// `native` is the budget pass's long-lived native decoder. A fresh
/// reference decoder is built here from `reference_config` (the caller's
/// config: the plain default, or a PAN-533 station preset), before
/// `measure_window` starts the timers and anchors the deadline, so its
/// construction is neither window cost nor budget: the station builds its
/// reference decoder once and reuses it. The window's protocol is
/// `reference_config.protocol`.
pub fn decode_one_window(
    native: &mut Ft8Decoder,
    reference_config: &Ft8Config,
    mode: Mode,
    rel_path: &str,
    samples: &[f32],
    budget_ms: u64,
    instructions: &InstructionsState,
) -> WindowRecord {
    let protocol = reference_config.protocol;
    let reference_decoder = (mode != Mode::Native)
        .then(|| Ft8Decoder::new(reference_config.clone()).expect("reference decoder"));
    measure_window(
        reference_decoder,
        native,
        protocol,
        mode,
        rel_path,
        samples,
        budget_ms,
        instructions,
    )
}

/// The measured part of `decode_one_window`, given an already-built
/// reference decoder (moved to the overlap's child thread). The deadline
/// is anchored at entry, window dispatch (the `t0` below), which is also
/// when the costs start.
#[allow(clippy::too_many_arguments)]
pub fn measure_window(
    reference_decoder: Option<Ft8Decoder>,
    native: &mut Ft8Decoder,
    protocol: Protocol,
    mode: Mode,
    rel_path: &str,
    samples: &[f32],
    budget_ms: u64,
    instructions: &InstructionsState,
) -> WindowRecord {
    let t0 = Instant::now();
    let cpu0 = cpu_ms();
    let instr0 = instructions.read();

    let budget = if budget_ms == 0 {
        DecodeBudget::unlimited()
    } else {
        DecodeBudget::until(t0 + Duration::from_millis(budget_ms))
    };

    let pass = production_pass(reference_decoder, native, protocol, mode, samples, budget);

    let reference = pass
        .reference
        .iter()
        .map(DecodeEntry::of)
        .collect::<Vec<_>>();
    let native = pass.native.iter().map(DecodeEntry::of).collect::<Vec<_>>();
    let merged = merge_ft8lib_first(pass.reference, pass.native);
    let (delivered, _dropped) = drop_unresolved_hash_twins(merged.messages, protocol);

    let wall = t0.elapsed();
    let cpu = cpu_ms().unwrap_or(f64::NAN);
    let (instr, instr_multiplexed) = match (instr0, instructions.read()) {
        (Some(a), Some(b)) => match interval_instructions(a, b) {
            Some(count) => (Some(count), false),
            None => (None, true),
        },
        _ => (None, false),
    };

    WindowRecord {
        path: rel_path.to_string(),
        decoded_samples: samples.len(),
        reference,
        native,
        delivered: delivered.iter().map(DecodeEntry::of).collect::<Vec<_>>(),
        reference_ms: pass.reference_ms,
        native_ms: pass.native_ms,
        wall_ms: wall.as_secs_f64() * 1_000.0,
        cpu_ms: match (cpu0, cpu) {
            (Some(a), b) if !b.is_nan() => b - a,
            _ => f64::NAN,
        },
        instructions: instr,
        instructions_multiplexed: instr_multiplexed,
        budget_exhausted: pass.report.budget_exhausted,
        passes_run: pass.report.passes_run,
        stages: pass.report.stages.clone(),
    }
}

#[cfg(test)]
#[path = "tests/window_tests.rs"]
mod window_tests;
