//! PAN-592/PAN-600: AP retry counting and FT8/FT4 budget admission,
//! the `ap-retry` stage's partner-first order, and FT2 unchanged.
//!
//! One BP run is one `LdpcDecoder::decode_soft` call made by an AP helper.
//! These tests call `par_try_ap_decode` directly with an `ApRetryStats`
//! accumulator in the context and read its counters.

use super::*;
use crate::ap::{ApContext, MyCallAp, QsoAp, QsoApProgress, RecentCallAp};
use crate::WINDOW_SAMPLES;
use std::collections::HashSet;

const POOL_20: [&str; 20] = [
    "W1AW", "K2ABC", "N3XYZ", "W4QQ", "K5RT", "N6LL", "W7AB", "K8ZZ", "N9EE", "W0DX", "G4ABC",
    "F5XYZ", "DL1AA", "JA1BC", "VK2DE", "ZL3FG", "EA4HI", "I5JK", "PA0LM", "OH2NO",
];

/// Deterministic noise, the same LCG as `tests/test_signal_generator.rs`'s
/// `add_gaussian_noise`, so the burst signal matches the integration tests.
fn add_lcg_noise(samples: &mut [f32], snr_db: f32) {
    let signal_power: f32 = samples.iter().map(|&x| x * x).sum::<f32>() / samples.len() as f32;
    let noise_std = if signal_power < 1e-12 {
        0.01
    } else {
        (signal_power / 10.0_f32.powf(snr_db / 10.0)).sqrt()
    };
    let mut seed = 12345u32;
    for sample in samples.iter_mut() {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        let r1 = ((seed >> 16) % 32768) as f32 / 16384.0 - 1.0;
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        let r2 = ((seed >> 16) % 32768) as f32 / 16384.0 - 1.0;
        *sample += (r1 + r2) * 0.5 * noise_std;
    }
}

fn noise_window() -> Vec<f32> {
    let mut samples = vec![0.0f32; WINDOW_SAMPLES];
    add_lcg_noise(&mut samples, 0.0);
    samples
}

/// The weak `K1ABC W1AW RR73` burst signal of `ap_injection_ordering_tests`.
fn burst_window() -> Vec<f32> {
    let mut encoder = crate::Ft8Encoder::new();
    let symbols = encoder
        .encode_message("K1ABC W1AW RR73", None)
        .expect("encode");
    let mut modulator = crate::Ft8Modulator::new_default().expect("modulator");
    let mut audio = modulator.modulate_symbols(&symbols, 0.0).expect("modulate");
    audio.resize(WINDOW_SAMPLES, 0.0);
    add_lcg_noise(&mut audio, -28.0);
    let sps = 1920;
    add_lcg_noise(&mut audio[7 * sps..26 * sps], -24.0);
    audio
}

fn context(my: bool, calls: &[&str], qso: bool) -> ApContext {
    ApContext {
        my_call: my.then(|| MyCallAp::new("K1ABC").expect("K1ABC")),
        recent_calls: calls
            .iter()
            .map(|c| RecentCallAp::new(c, -10.0).expect("call encodes"))
            .collect(),
        active_qso: qso
            .then(|| QsoAp::new("W1AW", QsoApProgress::WaitingForConfirmation).expect("W1AW")),
        active_qsos: vec![],
    }
}

/// Spectrogram, preprocessed audio and sync candidates (best first).
struct Window {
    audio: Vec<f64>,
    spectrogram: Spectrogram,
    candidates: Vec<CostasCandidate>,
}

fn prepare(decoder: &Ft8Decoder, samples: &[f32]) -> Window {
    let audio = decoder.preprocess_audio(samples).expect("preprocess");
    let spectrogram = decoder.compute_spectrogram(&audio).expect("spectrogram");
    let mut candidates = decoder
        .costas_sync_search_with_threshold(&spectrogram, 0.0, None)
        .expect("sync search");
    candidates.sort_by(|a, b| {
        b.sync_score
            .partial_cmp(&a.sync_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    assert!(!candidates.is_empty(), "sync search found no candidate");
    Window {
        audio,
        spectrogram,
        candidates,
    }
}

/// Run one AP retry on `candidate` and return (result, drained stats).
fn retry(
    decoder: &Ft8Decoder,
    window: &Window,
    candidate: &CostasCandidate,
    ap: &ApContext,
    budget: DecodeBudget,
    admission: Option<&(dyn Fn(u32) -> bool + Send + Sync)>,
) -> (Option<DecodedMessage>, (u32, u32, u32, u32, u32)) {
    let stats = ApRetryStats::default();
    let ctx = DecodeContext {
        ap_active: true,
        budget,
        ap_retry_stats: Some(&stats),
        ap_retry_admission: admission,
        ..super::w2_5_acceptance_gating_tests::build_ctx(
            decoder,
            &window.spectrogram,
            &window.audio,
            ap,
        )
    };
    let result = par_try_ap_decode(&ctx, candidate, &decoder.ldpc_decoder, &HashSet::new(), 0);
    (result, stats.drain())
}

/// AC2: an undecoded candidate costs 2 x (1 + P) BP runs with my call and
/// P recent calls, 2 x (1 + P + 5) with an active QSO awaiting
/// confirmation, and 2 x 2P with recent calls but no my call.
#[test]
fn bp_runs_follow_the_hypothesis_count() {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let window = prepare(&decoder, &noise_window());
    let candidate = &window.candidates[0];

    let cases: Vec<(bool, usize, bool, u32)> = vec![
        (true, 0, false, 2),
        (true, 1, false, 4),
        (true, 20, false, 42),
        (true, 0, true, 12),
        (true, 1, true, 14),
        (true, 20, true, 52),
        (false, 1, false, 4),
        (false, 20, false, 80),
    ];
    for (my, p, qso, expected) in cases {
        let ap = context(my, &POOL_20[..p], qso);
        let (result, (_, candidates, bp_runs, decodes, skipped)) = retry(
            &decoder,
            &window,
            candidate,
            &ap,
            DecodeBudget::unlimited(),
            None,
        );
        assert!(result.is_none(), "noise must not decode: {:?}", result);
        assert_eq!(candidates, 1);
        assert_eq!(decodes, 0);
        assert_eq!(skipped, 0);
        assert_eq!(
            bp_runs, expected,
            "my_call={my} P={p} qso={qso}: expected {expected} BP runs"
        );
    }
}

/// AC2: a candidate an AP retry decodes counts once in `decodes`.
#[test]
fn a_rescued_candidate_counts_one_decode() {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let window = prepare(&decoder, &burst_window());
    let ap = context(true, &["W1AW"], false);
    let mut rescued = false;
    for candidate in window.candidates.iter().take(10) {
        let (result, (_, candidates, bp_runs, decodes, skipped)) = retry(
            &decoder,
            &window,
            candidate,
            &ap,
            DecodeBudget::unlimited(),
            None,
        );
        assert_eq!(candidates, 1);
        assert_eq!(skipped, 0);
        if let Some(message) = result {
            assert_eq!(message.text, "K1ABC W1AW RR73");
            assert!(message.ap_level > 0);
            assert_eq!(decodes, 1);
            assert!((1..=4).contains(&bp_runs), "bp_runs={bp_runs}");
            rescued = true;
            break;
        }
        assert_eq!(decodes, 0);
    }
    assert!(rescued, "an AP retry must rescue the burst signal");
}

/// AC3: on FT8 an expired budget admits no AP BP run, and the candidate
/// counts once in `skipped`.
#[test]
fn expired_budget_admits_no_ap_bp_run() {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let window = prepare(&decoder, &noise_window());
    let ap = context(true, &POOL_20, true);
    let (result, (_, candidates, bp_runs, decodes, skipped)) = retry(
        &decoder,
        &window,
        &window.candidates[0],
        &ap,
        DecodeBudget::until(Instant::now()),
        None,
    );
    assert!(result.is_none());
    assert_eq!(bp_runs, 0);
    assert_eq!(decodes, 0);
    assert_eq!(candidates, 1);
    assert_eq!(skipped, 1);
}

/// AC3: admission is checked between hypotheses: the seam admits the first
/// five, exactly five BP runs happen, and the candidate counts once in
/// `skipped`.
#[test]
fn admission_stops_between_hypotheses() {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let window = prepare(&decoder, &noise_window());
    let ap = context(true, &POOL_20, false);
    let first_five = |admitted: u32| admitted < 5;
    let (result, (_, candidates, bp_runs, _, skipped)) = retry(
        &decoder,
        &window,
        &window.candidates[0],
        &ap,
        DecodeBudget::unlimited(),
        Some(&first_five),
    );
    assert!(result.is_none());
    assert_eq!(bp_runs, 5);
    assert_eq!(candidates, 1);
    assert_eq!(skipped, 1);
}

/// AC4: candidates within 31.25 Hz of the partner go first, each group in
/// rank order; with no partner frequency the order is plain rank order.
#[test]
fn ap_retry_order_puts_partner_neighbourhood_first() {
    let eligible = [
        (0, 400.0),
        (3, 1490.0),
        (4, 2100.0),
        (7, 1531.25),
        (9, 1469.0),
        (12, 1450.0),
        (15, 1500.0),
    ];
    let (partner, others) = ap_retry_order(&eligible, Some(1500.0));
    assert_eq!(partner, vec![3, 7, 9, 15]);
    assert_eq!(others, vec![0, 4, 12]);

    let (partner, others) = ap_retry_order(&eligible, None);
    assert!(partner.is_empty());
    assert_eq!(others, vec![0, 3, 4, 7, 9, 12, 15]);
}

fn decoder_for(protocol: crate::Protocol) -> Ft8Decoder {
    Ft8Decoder::new(Ft8Config {
        protocol,
        ..Ft8Config::default()
    })
    .expect("decoder")
}

#[test]
fn ft4_expired_budget_admits_no_ap_bp_run() {
    let decoder = decoder_for(crate::Protocol::Ft4);
    let window = prepare(&decoder, &noise_window());
    let ap = context(true, &POOL_20, true);
    let (result, (_, candidates, runs, decodes, skipped)) = retry(
        &decoder,
        &window,
        &window.candidates[0],
        &ap,
        DecodeBudget::until(Instant::now()),
        None,
    );
    assert!(result.is_none());
    assert_eq!((candidates, runs, decodes, skipped), (1, 0, 0, 1));
}

#[test]
fn ft4_admission_stops_between_hypotheses() {
    let decoder = decoder_for(crate::Protocol::Ft4);
    let window = prepare(&decoder, &noise_window());
    let ap = context(true, &POOL_20, false);
    let admission = |admitted| admitted < 5;
    let (result, (_, candidates, runs, decodes, skipped)) = retry(
        &decoder,
        &window,
        &window.candidates[0],
        &ap,
        DecodeBudget::unlimited(),
        Some(&admission),
    );
    assert!(result.is_none());
    assert_eq!((candidates, runs, decodes, skipped), (1, 5, 0, 1));
}

#[test]
fn ft4_unlimited_runs_the_whole_ladder() {
    let decoder = decoder_for(crate::Protocol::Ft4);
    let window = prepare(&decoder, &noise_window());
    for (qso, expected) in [(false, 42), (true, 52)] {
        let ap = context(true, &POOL_20, qso);
        let (result, (_, candidates, runs, decodes, skipped)) = retry(
            &decoder,
            &window,
            &window.candidates[0],
            &ap,
            DecodeBudget::unlimited(),
            None,
        );
        assert!(result.is_none());
        assert_eq!((candidates, runs, decodes, skipped), (1, expected, 0, 0));
    }
}

#[cfg(feature = "ft2")]
fn assert_ap_retry_ignores_the_budget(protocol: crate::Protocol) {
    let decoder = decoder_for(protocol);
    let window = prepare(&decoder, &noise_window());
    let ap = context(true, &POOL_20, false);
    let (result, (_, candidates, bp_runs, _, skipped)) = retry(
        &decoder,
        &window,
        &window.candidates[0],
        &ap,
        DecodeBudget::until(Instant::now()),
        None,
    );
    assert!(result.is_none(), "noise must not decode: {result:?}");
    assert_eq!(candidates, 1);
    assert_eq!(skipped, 0, "{protocol:?} never refuses an AP retry");
    assert_eq!(bp_runs, 42, "{protocol:?}: 2 x (1 + 20) BP runs");
}

/// FT2 still admits the full AP ladder under an expired budget.
#[cfg(feature = "ft2")]
#[test]
fn ft2_ap_retry_ignores_the_budget() {
    assert_ap_retry_ignores_the_budget(crate::Protocol::Ft2);
}
