//! PAN-584: the fallback sweep's kernel-table tone bank
//! (`super::sweep_tones`) against the FFT extraction it replaces, plus the
//! sweep driver's wiring of it.

use super::fft_fallback_budget_tests::{
    expected_full_grid_attempts, noise_harness_len, sweep_candidate, sweep_ctx,
};
use super::sweep_tones::{SweepScratch, SweepSlot, SweepToneBank, SweepToneCounters};
use super::w2_5_acceptance_gating_tests::build_ctx;
use super::*;

/// Relative tolerance against the symbol's largest reference tone (AC1).
const REL_TOL: f64 = 1e-10;

/// Deterministic LCG noise plus a synthetic FSK tone sequence starting at
/// `start`, centred on `f0` with the protocol's tone spacing.
fn synth_audio(pp: &ProtocolParams, len: usize, start: usize, f0: f64) -> Vec<f64> {
    let sps = pp.samples_per_symbol(SAMPLE_RATE);
    let mut lcg: u64 = 0x5eed_0584_c0de_f00d;
    let mut next = move || {
        lcg = lcg
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        lcg >> 33
    };
    let mut audio: Vec<f64> = (0..len)
        .map(|_| ((next() as i32) as f64 / i32::MAX as f64) * 0.1)
        .collect();
    let mut phase = 0.0f64;
    for sym in 0..pp.num_symbols {
        let tone = (next() % pp.num_tones as u64) as f64;
        let f = f0 + tone * pp.tone_spacing;
        let step = 2.0 * std::f64::consts::PI * f / SAMPLE_RATE as f64;
        for i in 0..sps {
            let n = start + sym * sps + i;
            if n < len {
                audio[n] += 0.5 * phase.sin();
            }
            phase += step;
        }
    }
    audio
}

/// The driver's 7 eighth-symbol time deltas.
fn time_deltas(sps: usize) -> [isize; 7] {
    let e = (sps / 8) as isize;
    [-3 * e, -2 * e, -e, 0, e, 2 * e, 3 * e]
}

/// One grid position: (time offset, frequency, slot).
type GridPos = (usize, f64, SweepSlot);

/// The driver's grid in driver order (dt outer, df inner over
/// `[0.0, -0.5, 0.5]`), computed as the driver computes it.
fn driver_grid(pp: &ProtocolParams, coarse: usize, freq_bin: usize) -> Vec<GridPos> {
    let sps = pp.samples_per_symbol(SAMPLE_RATE);
    let mut grid = Vec::new();
    for dt in time_deltas(sps) {
        let t = coarse as isize + dt;
        assert!(t >= 0);
        for (df_index, &df) in [0.0f64, -0.5, 0.5].iter().enumerate() {
            let f = freq_bin as f64 * pp.tone_spacing + 0.0 + df * pp.tone_spacing;
            grid.push((t as usize, f, SweepSlot::from_df_index(df_index)));
        }
    }
    grid
}

fn fft_reference(
    decoder: &Ft8Decoder,
    audio: &[f64],
    t: usize,
    f: f64,
) -> Ft8Result<Vec<[f64; NUM_TONES]>> {
    let mut scratch = SweepScratch::new(&decoder.protocol_params, &decoder.symbol_fft);
    par_extract_symbols_complex(
        &decoder.protocol_params,
        audio,
        t,
        f,
        &decoder.symbol_fft,
        &decoder.symbol_window,
        &mut scratch.fft_buffer,
        &mut scratch.fft_scratch,
        None,
    )
    .map(|(_, mags)| mags)
}

fn assert_close(
    pp: &ProtocolParams,
    got: &[[f64; NUM_TONES]],
    want: &[[f64; NUM_TONES]],
    what: &str,
) {
    assert_eq!(got.len(), pp.num_symbols, "{what}: symbol count");
    assert_eq!(want.len(), pp.num_symbols, "{what}: reference symbol count");
    for (s, (g, w)) in got.iter().zip(want).enumerate() {
        let peak = w.iter().cloned().fold(0.0f64, f64::max);
        assert!(peak > 0.0, "{what}: symbol {s} has no reference energy");
        for k in 0..NUM_TONES {
            if k >= pp.num_tones {
                assert_eq!(g[k], 0.0, "{what}: symbol {s} tone {k} beyond num_tones");
                continue;
            }
            let err = (g[k] - w[k]).abs();
            assert!(
                err <= REL_TOL * peak,
                "{what}: symbol {s} tone {k}: bank {} vs fft {} (err {err:e}, peak {peak})",
                g[k],
                w[k]
            );
        }
    }
}

/// AC1 driver: every grid position, in driver order, with one
/// `begin_sweep`, against the FFT extraction. Returns the bank's counters.
fn grid_matches(
    config: Ft8Config,
    len: usize,
    coarse: usize,
    freq_bin: usize,
) -> SweepToneCounters {
    let decoder = Ft8Decoder::new(config).expect("decoder");
    let pp = decoder.protocol_params.clone();
    let f0 = freq_bin as f64 * pp.tone_spacing;
    let audio = synth_audio(&pp, len, coarse, f0);
    let mut bank = SweepToneBank::new(&pp);
    bank.begin_sweep();
    for (t, f, slot) in driver_grid(&pp, coarse, freq_bin) {
        let got = bank
            .tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
            .expect("position fits")
            .to_vec();
        let want = fft_reference(&decoder, &audio, t, f).expect("position fits");
        assert_close(&pp, &got, &want, &format!("t={t} f={f} {slot:?}"));
    }
    bank.counters()
}

#[test]
fn ft8_grid_matches_fft_extraction() {
    let c = grid_matches(Ft8Config::default(), 162_000, 5_600, 160);
    // Every +0.5 trial is served from the -0.5 trial's extra bin row, so
    // the +0.5 slot never needs a table of its own: two builds, not three.
    assert_eq!(
        c,
        SweepToneCounters {
            table_builds: 2,
            kernel_passes: 14,
            shared_reuses: 7,
        },
        "FT8: centre and -0.5 tables only, the +0.5 trials served from shared bins"
    );
}

#[test]
fn ft4_grid_matches_fft_extraction() {
    let c = grid_matches(
        Ft8Config {
            protocol: crate::Protocol::Ft4,
            ..Ft8Config::default()
        },
        84_000,
        3_000,
        48,
    );
    assert_eq!(c.table_builds, 3);
    assert_eq!(c.kernel_passes, 21);
    assert_eq!(c.shared_reuses, 0);
}

#[cfg(feature = "ft2")]
#[test]
fn ft2_grid_matches_fft_extraction() {
    let c = grid_matches(
        Ft8Config {
            protocol: crate::Protocol::Ft2,
            ..Ft8Config::default()
        },
        45_000,
        2_000,
        40,
    );
    assert_eq!(c.table_builds, 2);
    assert_eq!(c.kernel_passes, 14);
    assert_eq!(c.shared_reuses, 7);
}

#[test]
fn rect_window_matches_fft_extraction() {
    let c = grid_matches(
        Ft8Config {
            fine_fft_rect_window: true,
            ..Ft8Config::default()
        },
        162_000,
        5_600,
        160,
    );
    assert_eq!(c.shared_reuses, 7);
}

fn ft8_fixture() -> (Ft8Decoder, Vec<f64>) {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let pp = decoder.protocol_params.clone();
    let audio = synth_audio(&pp, 162_000, 5_600, 1000.0);
    (decoder, audio)
}

#[test]
fn plus_half_trial_reuses_minus_half_bins_only_when_exact() {
    let (decoder, audio) = ft8_fixture();
    let pp = &decoder.protocol_params;
    let w = &decoder.symbol_window;
    let bin = SAMPLE_RATE as f64 / pp.samples_per_symbol(SAMPLE_RATE) as f64;
    let (t, t2) = (5_600usize, 5_840usize);
    let f_minus = 1000.0 - 0.5 * pp.tone_spacing;
    let f_plus = 1000.0 + 0.5 * pp.tone_spacing;
    let mut bank = SweepToneBank::new(pp);
    bank.begin_sweep();

    // The exact case: one kernel pass, one shared reuse, same magnitudes.
    bank.tone_magnitudes(&audio, t, f_minus, w, SweepSlot::MinusHalf)
        .unwrap();
    let shared = bank
        .tone_magnitudes(&audio, t, f_minus + bin, w, SweepSlot::PlusHalf)
        .unwrap()
        .to_vec();
    let c = bank.counters();
    assert_eq!((c.kernel_passes, c.shared_reuses), (1, 1));
    let want = fft_reference(&decoder, &audio, t, f_plus).unwrap();
    assert_close(pp, &shared, &want, "shared +0.5 bins");

    // A +0.5 call at another offset runs its own pass.
    bank.tone_magnitudes(&audio, t2, f_minus + bin, w, SweepSlot::PlusHalf)
        .unwrap();
    let c = bank.counters();
    assert_eq!((c.kernel_passes, c.shared_reuses), (2, 1));

    // After begin_sweep the shared bins are gone.
    bank.begin_sweep();
    bank.tone_magnitudes(&audio, t, f_minus + bin, w, SweepSlot::PlusHalf)
        .unwrap();
    let c = bank.counters();
    assert_eq!((c.kernel_passes, c.shared_reuses), (3, 1));

    // A frequency that is not f- + bin runs its own pass.
    bank.tone_magnitudes(&audio, t, f_minus, w, SweepSlot::MinusHalf)
        .unwrap();
    let off = bank
        .tone_magnitudes(&audio, t, f_minus + bin + 0.5, w, SweepSlot::PlusHalf)
        .unwrap()
        .to_vec();
    let c = bank.counters();
    assert_eq!((c.kernel_passes, c.shared_reuses), (5, 1));
    let want = fft_reference(&decoder, &audio, t, f_minus + bin + 0.5).unwrap();
    assert_close(pp, &off, &want, "unshared +0.5 at an inexact frequency");

    // And the exact case still shares after all that.
    bank.tone_magnitudes(&audio, t, f_minus + bin, w, SweepSlot::PlusHalf)
        .unwrap();
    assert_eq!(bank.counters().shared_reuses, 2);
}

#[test]
fn ft4_never_shares_bins() {
    let decoder = Ft8Decoder::new(Ft8Config {
        protocol: crate::Protocol::Ft4,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let pp = decoder.protocol_params.clone();
    let audio = synth_audio(&pp, 84_000, 3_000, 1000.0);
    let w = &decoder.symbol_window;
    let sps = pp.samples_per_symbol(SAMPLE_RATE);
    let bin = SAMPLE_RATE as f64 / sps as f64;
    let f_minus = 1000.0 - 0.5 * pp.tone_spacing;
    let mut bank = SweepToneBank::new(&pp);
    bank.begin_sweep();
    for f_plus in [f_minus + pp.tone_spacing, f_minus + bin] {
        bank.tone_magnitudes(&audio, 3_000, f_minus, w, SweepSlot::MinusHalf)
            .unwrap();
        let got = bank
            .tone_magnitudes(&audio, 3_000, f_plus, w, SweepSlot::PlusHalf)
            .unwrap()
            .to_vec();
        let want = fft_reference(&decoder, &audio, 3_000, f_plus).unwrap();
        assert_close(&pp, &got, &want, "FT4 +0.5");
    }
    let c = bank.counters();
    assert_eq!(c.kernel_passes, 4);
    assert_eq!(c.shared_reuses, 0, "FT4 tone spacing is not the FFT bin");
}

#[test]
fn insufficient_data_does_no_work() {
    let (decoder, audio) = ft8_fixture();
    let pp = &decoder.protocol_params;
    let sps = pp.samples_per_symbol(SAMPLE_RATE);
    let t = audio.len() - pp.num_symbols * sps + 1;
    let mut bank = SweepToneBank::new(pp);
    bank.begin_sweep();
    for slot in [SweepSlot::Center, SweepSlot::MinusHalf, SweepSlot::PlusHalf] {
        let err = bank
            .tone_magnitudes(&audio, t, 1000.0, &decoder.symbol_window, slot)
            .expect_err("past the end");
        let want = fft_reference(&decoder, &audio, t, 1000.0).expect_err("past the end");
        match (err, want) {
            (
                Ft8Error::InsufficientData { needed, available },
                Ft8Error::InsufficientData {
                    needed: n2,
                    available: a2,
                },
            ) => {
                assert_eq!((needed, available), (n2, a2));
                assert_eq!(needed, t + pp.num_symbols * sps);
                assert_eq!(available, audio.len());
            }
            other => panic!("unexpected errors {other:?}"),
        }
    }
    assert_eq!(bank.counters(), SweepToneCounters::default());
    assert_eq!(bank.allocated_table_bytes(), 0, "no table memory allocated");
}

#[test]
fn tables_build_once_per_slot_per_sweep() {
    // FT8: the centre and -0.5 slots build once per sweep; the +0.5 slot
    // never builds, because every +0.5 trial reuses shared bins.
    let (decoder, audio) = ft8_fixture();
    let pp = decoder.protocol_params.clone();
    let mut bank = SweepToneBank::new(&pp);
    for sweep in 1..=2u32 {
        bank.begin_sweep();
        for (t, f, slot) in driver_grid(&pp, 5_600, 160) {
            bank.tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
                .unwrap();
        }
        assert_eq!(
            bank.counters().table_builds,
            2 * sweep,
            "each slot's table is built at most once per sweep"
        );
    }
    // begin_sweep invalidates the tables: the first call of the next
    // sweep rebuilds its slot.
    bank.begin_sweep();
    bank.tone_magnitudes(
        &audio,
        5_600,
        1000.0,
        &decoder.symbol_window,
        SweepSlot::Center,
    )
    .unwrap();
    assert_eq!(bank.counters().table_builds, 5);

    // FT4 (no sharing): all three slots build, once each per sweep.
    let decoder = Ft8Decoder::new(Ft8Config {
        protocol: crate::Protocol::Ft4,
        ..Ft8Config::default()
    })
    .expect("decoder");
    let pp = decoder.protocol_params.clone();
    let audio = synth_audio(&pp, 84_000, 3_000, 1000.0);
    let mut bank = SweepToneBank::new(&pp);
    for sweep in 1..=2u32 {
        bank.begin_sweep();
        for (t, f, slot) in driver_grid(&pp, 3_000, 48) {
            bank.tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
                .unwrap();
        }
        assert_eq!(bank.counters().table_builds, 3 * sweep);
    }
}

#[test]
fn avx2_and_baseline_kernels_are_bit_identical() {
    let (decoder, audio) = ft8_fixture();
    let pp = decoder.protocol_params.clone();
    let mut fast = SweepToneBank::new(&pp);
    if !fast.uses_avx2() {
        println!("avx2_and_baseline_kernels_are_bit_identical: skipped, no AVX2 on this host");
        return;
    }
    let mut base = SweepToneBank::new(&pp);
    base.force_baseline_kernel();
    assert!(!base.uses_avx2());
    fast.begin_sweep();
    base.begin_sweep();
    for (t, f, slot) in driver_grid(&pp, 5_600, 160) {
        let a = fast
            .tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
            .unwrap()
            .to_vec();
        let b = base
            .tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
            .unwrap()
            .to_vec();
        for (s, (ra, rb)) in a.iter().zip(&b).enumerate() {
            for k in 0..NUM_TONES {
                assert_eq!(
                    ra[k].to_bits(),
                    rb[k].to_bits(),
                    "t={t} f={f} symbol {s} tone {k}: avx2 {} vs baseline {}",
                    ra[k],
                    rb[k]
                );
            }
        }
    }
}

#[test]
fn bank_buffers_are_reused_across_trials() {
    let (decoder, audio) = ft8_fixture();
    let pp = decoder.protocol_params.clone();
    let mut bank = SweepToneBank::new(&pp);
    bank.begin_sweep();
    let mut first_ptr = None;
    for (t, f, slot) in driver_grid(&pp, 5_600, 160) {
        let out = bank
            .tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
            .unwrap();
        first_ptr = Some(out.as_ptr());
    }
    let first_ptr = first_ptr.expect("grid is not empty");
    let table_bytes = bank.allocated_table_bytes();
    assert!(table_bytes > 0, "the first sweep allocated its tables");

    bank.begin_sweep();
    for (t, f, slot) in driver_grid(&pp, 5_600, 160) {
        let out = bank
            .tone_magnitudes(&audio, t, f, &decoder.symbol_window, slot)
            .unwrap();
        assert_eq!(out.as_ptr(), first_ptr, "output buffer reused");
        assert_eq!(bank.allocated_table_bytes(), table_bytes, "tables reused");
    }
}

#[test]
fn tracker_path_matches_allocating_fft_bit_for_bit() {
    let (decoder, audio) = ft8_fixture();
    let pp = &decoder.protocol_params;
    let mut scratch = SweepScratch::new(pp, &decoder.symbol_fft);
    let mut legacy_buffer = vec![Complex::new(0.0, 0.0); pp.samples_per_symbol(SAMPLE_RATE)];
    let make_tracker = |f: f64| {
        crate::freq_tracker::FrequencyTracker::new(
            f,
            SAMPLE_RATE as f64,
            crate::freq_tracker::FreqTrackerConfig::default(),
        )
    };
    for (t, f, _) in driver_grid(pp, 5_600, 160) {
        for tracker_on in [false, true] {
            let mut ta = tracker_on.then(|| make_tracker(f));
            let mut tb = tracker_on.then(|| make_tracker(f));
            let (sa, ma) = par_extract_symbols_complex(
                pp,
                &audio,
                t,
                f,
                &decoder.symbol_fft,
                &decoder.symbol_window,
                &mut scratch.fft_buffer,
                &mut scratch.fft_scratch,
                ta.as_mut(),
            )
            .unwrap();
            let (sb, mb) = legacy_extract_symbols_complex(
                pp,
                &audio,
                t,
                f,
                &decoder.symbol_fft,
                &decoder.symbol_window,
                &mut legacy_buffer,
                tb.as_mut(),
            )
            .unwrap();
            assert_eq!(sa, sb, "t={t} f={f} tracker={tracker_on}: symbols");
            for (s, (ra, rb)) in ma.iter().zip(&mb).enumerate() {
                for k in 0..NUM_TONES {
                    assert_eq!(
                        ra[k].to_bits(),
                        rb[k].to_bits(),
                        "t={t} f={f} tracker={tracker_on} symbol {s} tone {k}"
                    );
                }
            }
            if let (Some(a), Some(b)) = (ta.as_ref(), tb.as_ref()) {
                assert_eq!(a.update_count(), b.update_count());
            }
        }
    }
}

/// AC6 driver harness: a sweep-eligible candidate on a noise window long
/// enough (180,000 samples) for every grid position to fit, run through
/// the real `par_decode_candidate` at the unlimited budget.
fn run_real_sweep(config: Ft8Config) -> (u32, usize, SweepToneCounters) {
    let (decoder, audio, spectrogram) = noise_harness_len(config, 180_000);
    let ap = crate::ap::ApContext::default();
    let base = build_ctx(&decoder, &spectrogram, &audio, &ap);
    let candidate = sweep_candidate(&decoder.protocol_params, &spectrogram, 4.0);
    let full = expected_full_grid_attempts(&decoder.protocol_params, &spectrogram, &candidate);
    let sps = decoder.protocol_params.samples_per_symbol(SAMPLE_RATE);
    let coarse = candidate_offset_samples(
        candidate.time_step,
        spectrogram.time_padding,
        sps / TIME_OSR,
    );
    assert!(
        coarse as usize + 3 * (sps / 8) + decoder.protocol_params.num_symbols * sps <= audio.len(),
        "test premise: every grid position fits the window"
    );
    let stats = FftFallbackStats::default();
    let ctx = sweep_ctx(&base, &stats, DecodeBudget::unlimited(), None);
    let mut scratch = SweepScratch::new(&decoder.protocol_params, &decoder.symbol_fft);
    let result = par_decode_candidate(&ctx, &candidate, &decoder.ldpc_decoder, None, &mut scratch);
    assert!(result.is_none(), "noise must not decode");
    let (_, attempts, skips, exhausted) = stats.drain();
    assert_eq!(skips, 0);
    assert!(!exhausted);
    (attempts, full, scratch.tones.counters())
}

#[test]
fn real_sweep_shares_bins_and_counts_every_trial() {
    let (attempts, full, c) = run_real_sweep(Ft8Config::default());
    assert_eq!(full, 21);
    assert_eq!(attempts, 21, "every trial is still counted");
    assert_eq!(
        c,
        SweepToneCounters {
            table_builds: 2,
            kernel_passes: 14,
            shared_reuses: 7,
        }
    );
}

#[test]
fn real_sweep_ft4_computes_every_trial() {
    let (attempts, full, c) = run_real_sweep(Ft8Config {
        protocol: crate::Protocol::Ft4,
        ..Ft8Config::default()
    });
    assert_eq!(full, 21);
    assert_eq!(attempts, 21);
    assert_eq!(
        c,
        SweepToneCounters {
            table_builds: 3,
            kernel_passes: 21,
            shared_reuses: 0,
        }
    );
}

#[test]
fn tracker_enabled_sweep_takes_the_fft_path() {
    let (attempts, full, c) = run_real_sweep(Ft8Config {
        per_candidate_freq_tracker_enabled: true,
        ..Ft8Config::default()
    });
    assert_eq!(full, 21);
    assert_eq!(attempts, 21);
    assert_eq!(
        c,
        SweepToneCounters::default(),
        "the tracker path never touches the tone bank"
    );
}

/// Test-local copy of `par_extract_symbols_complex` as it was before
/// PAN-584 (base `ba8e006`), using the allocating `Fft::process`. The
/// tracker path must stay bit-identical to it.
// rationale: verbatim copy of the pre-change signature.
#[allow(clippy::too_many_arguments)]
fn legacy_extract_symbols_complex(
    pp: &ProtocolParams,
    audio: &[f64],
    time_offset_samples: usize,
    base_frequency: f64,
    symbol_fft: &std::sync::Arc<dyn rustfft::Fft<f64>>,
    symbol_window: &[f64],
    fft_buffer: &mut [Complex<f64>],
    freq_tracker: Option<&mut crate::freq_tracker::FrequencyTracker>,
) -> Ft8Result<(Vec<u8>, Vec<[f64; NUM_TONES]>)> {
    let sps = pp.samples_per_symbol(SAMPLE_RATE);
    let end_sample = time_offset_samples + pp.num_symbols * sps;
    if end_sample > audio.len() {
        return Err(Ft8Error::InsufficientData {
            needed: end_sample,
            available: audio.len(),
        });
    }

    let pi2 = 2.0 * std::f64::consts::PI;
    let phase_step_angle = -pi2 * base_frequency / SAMPLE_RATE as f64;
    let phase_step = Complex::new(phase_step_angle.cos(), phase_step_angle.sin());

    let mut symbols = Vec::with_capacity(pp.num_symbols);
    let mut tone_magnitudes = Vec::with_capacity(pp.num_symbols);

    // Per-Costas-block residual accumulators. Reset at the start of each
    // Costas block; consumed (and `tracker.update`d) at the end.
    let mut tracker = freq_tracker;
    // Bin width in Hz for the sps-length FFT: 12000 / 1920 = 6.25 Hz/bin.
    let hz_per_bin = SAMPLE_RATE as f64 / sps as f64;

    // Build a map symbol_index -> expected_costas_tone (or None for data).
    // This is local + small; mirrors the protocol's known sync pattern.
    let expected_costas_tone = |sym_idx: usize| -> Option<u8> {
        for (group_idx, &start) in pp.costas_positions.iter().enumerate() {
            if sym_idx >= start && sym_idx < start + pp.costas_length {
                let local = sym_idx - start;
                let arr = pp.costas_arrays[group_idx];
                return Some(arr[local]);
            }
        }
        None
    };
    // Residual accumulator for the current Costas block: (sum_residual_hz, count).
    let mut block_residual_sum: f64 = 0.0;
    let mut block_residual_count: usize = 0;

    for sym_idx in 0..pp.num_symbols {
        let sym_start = time_offset_samples + sym_idx * sps;
        let symbol_audio = &audio[sym_start..sym_start + sps];

        let initial_angle = -pi2 * base_frequency * sym_start as f64 / SAMPLE_RATE as f64;
        let mut rotator = Complex::new(initial_angle.cos(), initial_angle.sin());

        // Step 1: build the rotated, windowed input buffer for the FFT.
        for i in 0..sps {
            let w = symbol_window[i];
            fft_buffer[i] = Complex::new(
                symbol_audio[i] * w * rotator.re,
                symbol_audio[i] * w * rotator.im,
            );
            rotator *= phase_step;
        }

        // Step 2 (optional): apply tracker's running offset as an
        // additional in-place rotation. When tracker is None or its
        // offset is exactly 0.0 this is a no-op (apply early-returns),
        // preserving byte-identity with the legacy path.
        if let Some(t) = tracker.as_deref() {
            t.apply(&mut fft_buffer[..sps], sym_start);
        }

        symbol_fft.process(&mut fft_buffer[..sps]);

        let mut mags = [0.0f64; NUM_TONES];
        let mut best_tone = 0u8;
        let mut best_mag = 0.0;

        for tone in 0..pp.num_tones {
            let magnitude = fft_buffer[tone].norm();
            mags[tone] = magnitude;
            if magnitude > best_mag {
                best_mag = magnitude;
                best_tone = tone as u8;
            }
        }

        symbols.push(best_tone);
        tone_magnitudes.push(mags);

        // Step 3 (optional): if a tracker is wired AND this symbol is a
        // Costas pilot, fold its residual into the current block's
        // accumulator; at the END of a block, push the average residual
        // to the tracker.
        if tracker.is_some() {
            if let Some(expected_tone) = expected_costas_tone(sym_idx) {
                // Parabolic peak refinement around the *expected* tone
                // (not the dominant tone), because at low SNR the
                // dominant tone may be noise — but the Costas tones are
                // known a priori. δ ∈ [-0.5, +0.5] bins.
                let e = expected_tone as usize;
                if e > 0 && e + 1 < pp.num_tones {
                    let y0 = mags[e - 1];
                    let y1 = mags[e];
                    let y2 = mags[e + 1];
                    let denom = (y0 - 2.0 * y1 + y2) * 2.0;
                    if denom.abs() > 1e-12 {
                        let delta = (y0 - y2) / denom;
                        // Clamp to physical bounds [-0.5, 0.5] bins.
                        let delta_clamped = delta.clamp(-0.5, 0.5);
                        let residual_hz = delta_clamped * hz_per_bin;
                        if residual_hz.is_finite() {
                            block_residual_sum += residual_hz;
                            block_residual_count += 1;
                        }
                    }
                }
                // Check if this is the LAST symbol of the current Costas
                // block — push residual + reset.
                for &start in pp.costas_positions.iter() {
                    if sym_idx + 1 == start + pp.costas_length {
                        if block_residual_count > 0 {
                            let avg = block_residual_sum / block_residual_count as f64;
                            if let Some(ref mut t) = tracker {
                                t.update(avg);
                            }
                        }
                        block_residual_sum = 0.0;
                        block_residual_count = 0;
                        break;
                    }
                }
            }
        }
    }

    Ok((symbols, tone_magnitudes))
}
