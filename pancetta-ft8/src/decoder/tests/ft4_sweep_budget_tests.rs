//! PAN-591: FT4's legacy FFT sweep obeys the decode budget, and FT4's
//! "S1-floor" + "S1-sweep" split of a candidate's attempt equals the
//! whole attempt. Moved out of `decoder.rs`'s inline
//! `fft_fallback_budget_tests` (AGENTS.md test placement); shares its
//! noise harness and sweep helpers.

use super::fft_fallback_budget_tests::{
    expected_full_grid_attempts, noise_harness_for, run_sweep, sweep_candidate, sweep_ctx,
};
use super::w2_5_acceptance_gating_tests::build_ctx;
use super::*;

/// PAN-591 AC2: FT4's sweep obeys the budget exactly as FT8's does.
/// Refused at entry when the budget has expired or has less than the
/// 20 ms sweep estimate left; a per-trial refusal stops it mid-grid;
/// an unlimited budget runs the full grid. Each refusal is one budget
/// skip and marks the pass exhausted. Real extraction counts on a real
/// FT4 decoder, spectrogram and grid.
#[test]
fn ft4_sweep_obeys_the_budget() {
    let (decoder, audio, spectrogram) = noise_harness_for(Ft8Config {
        protocol: crate::Protocol::Ft4,
        ..Ft8Config::default()
    });
    let ap = crate::ap::ApContext::default();
    let base = build_ctx(&decoder, &spectrogram, &audio, &ap);
    let candidate = sweep_candidate(&decoder.protocol_params, &spectrogram, 4.0);
    let full = expected_full_grid_attempts(&decoder.protocol_params, &spectrogram, &candidate);
    assert!(full > 3, "test premise: a multi-trial FT4 grid, got {full}");

    // Expired budget: refused at entry.
    {
        let stats = FftFallbackStats::default();
        let ctx = sweep_ctx(
            &base,
            &stats,
            DecodeBudget::until(Instant::now() - Duration::from_millis(1)),
            None,
        );
        assert!(run_sweep(&decoder, &ctx, &candidate).is_none());
        let (_, attempts, skips, exhausted) = stats.drain();
        assert_eq!(attempts, 0, "FT4: an expired budget must not extract");
        assert_eq!(skips, 1);
        assert!(exhausted);
    }

    // 10 ms left < the 20 ms sweep estimate: refused at entry.
    {
        let stats = FftFallbackStats::default();
        let ctx = sweep_ctx(
            &base,
            &stats,
            DecodeBudget::until(Instant::now() + Duration::from_millis(10)),
            None,
        );
        assert!(run_sweep(&decoder, &ctx, &candidate).is_none());
        let (_, attempts, skips, exhausted) = stats.drain();
        assert_eq!(attempts, 0, "FT4: insufficient headroom must not extract");
        assert_eq!(skips, 1);
        assert!(exhausted);
    }

    // Per-trial refusal after three trials: stops mid-grid.
    {
        let stats = FftFallbackStats::default();
        let admit_first_three = |tried: u32| tried < 3;
        let ctx = sweep_ctx(
            &base,
            &stats,
            DecodeBudget::unlimited(),
            Some(&admit_first_three),
        );
        assert!(run_sweep(&decoder, &ctx, &candidate).is_none());
        let (_, attempts, skips, exhausted) = stats.drain();
        assert_eq!(attempts, 3, "FT4 sweep must stop after the refused trial");
        assert_eq!(skips, 1);
        assert!(exhausted);
    }

    // Unlimited: the full grid, no skips, not exhausted.
    {
        let stats = FftFallbackStats::default();
        let ctx = sweep_ctx(&base, &stats, DecodeBudget::unlimited(), None);
        let _ = run_sweep(&decoder, &ctx, &candidate);
        let (_, attempts, skips, exhausted) = stats.drain();
        assert_eq!(attempts, full as u32);
        assert_eq!(skips, 0);
        assert!(!exhausted);
    }
}

/// A real FT4 signal: one clean full-amplitude FT4 transmission 0.5 s
/// into an FT4-sized window, with the decoder's sync candidates.
fn ft4_real_signal() -> (Ft8Decoder, Vec<f64>, Spectrogram, Vec<CostasCandidate>) {
    use crate::{Ft8Encoder, Ft8Modulator};
    let decoder = Ft8Decoder::new(Ft8Config {
        protocol: crate::Protocol::Ft4,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let params = decoder.protocol_params.clone();
    let mut encoder = Ft8Encoder::with_protocol(params.clone());
    let symbols = encoder
        .encode_message_protocol("CQ K5ARH EM10", None)
        .expect("encode");
    let mut modulator = Ft8Modulator::new_default().expect("modulator");
    let wave = modulator
        .modulate_symbols_protocol(&symbols, 0.0, &params)
        .expect("modulate");
    let mut tx = vec![0.0f32; SAMPLE_RATE as usize / 2];
    tx.extend(wave);
    tx.resize(params.window_samples(SAMPLE_RATE), 0.0);
    let audio = decoder.preprocess_audio(&tx).expect("preprocess");
    let spectrogram = decoder.compute_spectrogram(&audio).expect("spectrogram");
    let mut candidates = decoder
        .costas_sync_search_with_threshold(&spectrogram, 0.0, None)
        .expect("sync search");
    candidates.sort_by(|a, b| b.sync_score.total_cmp(&a.sync_score));
    (decoder, audio, spectrogram, candidates)
}

/// PAN-591 AC3 (unit half): FT4's "S1-floor" + "S1-sweep" split of
/// one candidate's attempt gives the same result as the whole attempt
/// — `CoarseOnly`, falling back to `FollowUpOnly`, equals `Whole` in
/// text, SNR, frequency and time offset, with the same sweep trial
/// count. Covers a coarse success (the strong candidate), coarse
/// failures around it that the sweep may or may not recover, and a
/// pure-noise candidate.
#[test]
fn split_attempt_equals_whole_attempt() {
    type Key = Option<(String, u32, u64, u64)>;
    fn key(m: Option<DecodedMessage>) -> Key {
        m.map(|m| {
            (
                m.text,
                m.snr_db.to_bits(),
                m.frequency_offset.to_bits(),
                m.time_offset.to_bits(),
            )
        })
    }
    fn compare(
        decoder: &Ft8Decoder,
        base: &DecodeContext,
        candidate: &CostasCandidate,
    ) -> (Key, Key, u32) {
        let sps = decoder.protocol_params.samples_per_symbol(SAMPLE_RATE);
        let mut buf = vec![Complex::new(0.0, 0.0); sps];
        let run = |part: AttemptPart, stats: &FftFallbackStats, buf: &mut [Complex<f64>]| {
            let ctx = sweep_ctx(base, stats, DecodeBudget::unlimited(), None);
            par_decode_candidate_part(&ctx, candidate, &decoder.ldpc_decoder, None, buf, part)
        };
        let whole_stats = FftFallbackStats::default();
        let whole = run(AttemptPart::Whole, &whole_stats, &mut buf);
        let split_stats = FftFallbackStats::default();
        let coarse = run(AttemptPart::CoarseOnly, &split_stats, &mut buf);
        let coarse_hit = coarse.is_some();
        let split = coarse.or_else(|| run(AttemptPart::FollowUpOnly, &split_stats, &mut buf));
        let whole_attempts = whole_stats.drain().1;
        assert_eq!(
            whole_attempts,
            split_stats.drain().1,
            "same sweep trials for {candidate:?}"
        );
        if coarse_hit {
            assert_eq!(whole_attempts, 0, "a coarse success never sweeps");
        }
        (key(whole), key(split), whole_attempts)
    }

    let (decoder, audio, spectrogram, candidates) = ft4_real_signal();
    let ap = crate::ap::ApContext::default();
    let base = build_ctx(&decoder, &spectrogram, &audio, &ap);
    let mut coarse_successes = 0;
    let mut swept = 0;
    for candidate in candidates.iter().take(24) {
        let (whole, split, attempts) = compare(&decoder, &base, candidate);
        assert_eq!(whole, split, "split != whole for {candidate:?}");
        if whole.is_some() && attempts == 0 {
            coarse_successes += 1;
        }
        if attempts > 0 {
            swept += 1;
        }
    }
    assert!(
        coarse_successes > 0,
        "the strong FT4 candidate must decode on its coarse attempt"
    );
    assert!(swept > 0, "some coarse failure must reach the sweep");

    // Pure noise: both forms fail, after the same full sweep.
    let (decoder, audio, spectrogram) = noise_harness_for(Ft8Config {
        protocol: crate::Protocol::Ft4,
        ..Ft8Config::default()
    });
    let base = build_ctx(&decoder, &spectrogram, &audio, &ap);
    let candidate = sweep_candidate(&decoder.protocol_params, &spectrogram, 4.0);
    let (whole, split, attempts) = compare(&decoder, &base, &candidate);
    assert_eq!(whole, None);
    assert_eq!(split, None);
    assert_eq!(
        attempts as usize,
        expected_full_grid_attempts(&decoder.protocol_params, &spectrogram, &candidate)
    );
}
