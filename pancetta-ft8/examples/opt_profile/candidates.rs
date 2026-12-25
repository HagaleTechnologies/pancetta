//! PAN-533: the untimed candidate pass for the local `opt_profile`
//! collector (`--candidates`).
//!
//! After every budget pass, one more unlimited native pass runs over the
//! corpus in corpus order with one persistent native decoder built from the
//! same config. Each window goes through
//! `decode_window_with_candidate_dump`, which returns the native sync
//! candidates that entered the candidate loop and whether each decoded,
//! and `ft8lib_find_candidate_seeds`, the ft8_lib leg's own sync search at
//! the 50 candidates its decode asks for. `scripts/live_recall.py` uses
//! the positions to tell a decode-stage miss (a candidate sat on the jt9
//! signal) from a candidate-search miss (none did).
//!
//! The pass is separate so the budget passes' decode sets, costs and stage
//! rows stay exactly what the cost gate sees.

use serde_json::{json, Value};

use pancetta_ft8::ft8_lib_ffi::{ft8lib_find_candidate_seeds, ftx_protocol_t};
use pancetta_ft8::{Ft8Config, Ft8Decoder, Ft8LibSeedSet, SyncCandidateRecord};

use super::args::WindowSpec;
use super::corpus::{decoded_samples, Recording};

/// The number of candidates the ft8_lib decode leg asks its sync search
/// for (`ft8_lib_ffi.rs`, `ft8lib_decode_audio_protocol`).
pub const FT8LIB_DECODE_CANDIDATES: usize = 50;

/// One ft8_lib seed converted to the leg's own decode coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeedPosition {
    pub freq_hz: f64,
    pub dt_s: f64,
    pub score: i16,
}

/// One window's candidate data.
#[derive(Debug, Clone)]
pub struct CandidateEntry {
    pub path: String,
    pub sha256: String,
    pub native_candidates: Vec<SyncCandidateRecord>,
    pub native_raw_candidates: usize,
    pub native_texts: Vec<String>,
    pub ft8lib_seeds: Vec<SeedPosition>,
}

/// Convert a seed set with the ft8_lib demo formula the decode leg uses
/// (`ft8_lib_ffi.rs`, in f32 as there):
/// `freq_hz = (min_bin + freq_offset + freq_sub/freq_osr) / symbol_period`,
/// `dt_s = (time_offset + time_sub/time_osr) * symbol_period`.
pub fn seed_positions(set: &Ft8LibSeedSet) -> Vec<SeedPosition> {
    if set.freq_osr <= 0 || set.time_osr <= 0 || set.symbol_period <= 0.0 {
        return Vec::new();
    }
    set.seeds
        .iter()
        .map(|seed| {
            let freq_hz = (set.min_bin as f32
                + seed.freq_offset as f32
                + seed.freq_sub as f32 / set.freq_osr as f32)
                / set.symbol_period;
            let dt_s = (seed.time_offset as f32 + seed.time_sub as f32 / set.time_osr as f32)
                * set.symbol_period;
            SeedPosition {
                freq_hz: f64::from(freq_hz),
                dt_s: f64::from(dt_s),
                score: seed.score,
            }
        })
        .collect()
}

/// Run the candidate pass over `recordings` in corpus order, each decoded
/// at `window` geometry, with one native decoder built from `config`.
pub fn candidate_pass(
    recordings: &[Recording],
    window: WindowSpec,
    config: &Ft8Config,
) -> Result<Vec<CandidateEntry>, String> {
    let mut native = Ft8Decoder::new(config.clone())
        .map_err(|e| format!("cannot build the candidate-pass decoder: {e}"))?;
    let mut out = Vec::with_capacity(recordings.len());
    for recording in recordings {
        let n = decoded_samples(window, config.protocol, recording.samples.len());
        let samples = &recording.samples[..n];
        let (messages, records) = native
            .decode_window_with_candidate_dump(samples)
            .map_err(|e| format!("candidate pass on {}: {e}", recording.rel_path))?;
        let native_raw_candidates = native.candidate_stage_raw_max();
        let seeds = ft8lib_find_candidate_seeds(
            samples,
            ftx_protocol_t::FTX_PROTOCOL_FT8,
            FT8LIB_DECODE_CANDIDATES,
        );
        out.push(CandidateEntry {
            path: recording.rel_path.clone(),
            sha256: recording.sha256.clone(),
            native_candidates: records,
            native_raw_candidates,
            native_texts: messages.iter().map(|m| m.text.clone()).collect(),
            ft8lib_seeds: seed_positions(&seeds),
        });
    }
    Ok(out)
}

/// The run-level `candidates` array.
pub fn candidates_json(entries: &[CandidateEntry]) -> Value {
    json!(entries
        .iter()
        .map(|e| {
            json!({
                "path": e.path,
                "sha256": e.sha256,
                "native_candidates": e
                    .native_candidates
                    .iter()
                    .map(|c| json!({
                        "freq_hz": c.freq_hz,
                        "dt_s": c.dt_s,
                        "sync_score": c.sync_score,
                        "decoded": c.decoded,
                        "pass": c.pass,
                    }))
                    .collect::<Vec<_>>(),
                "native_raw_candidates": e.native_raw_candidates,
                "native_texts": e.native_texts,
                "ft8lib_seeds": e
                    .ft8lib_seeds
                    .iter()
                    .map(|s| json!({
                        "freq_hz": s.freq_hz,
                        "dt_s": s.dt_s,
                        "score": s.score,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>())
}

#[cfg(test)]
#[path = "tests/candidates_tests.rs"]
mod candidates_tests;
