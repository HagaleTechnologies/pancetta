//! PAN-636: `Ft8Config::min_ap_decode_confidence` and
//! `Ft8Config::ap_llr_magnitude` reach the live AP path.
//!
//! The floor tests call each of the four `par_try_ldpc_with_*` attempt
//! functions directly on a clean signal, with a caller confidence of 0.70.
//! That is above `SCRUTINY_THRESHOLD` (0.65), so the suspicion check never
//! runs, and below 0.80, so raising the context floor to 0.80 must refuse
//! the decode the default floor (0.55) accepts. The magnitude tests call
//! the `ap::*_with_magnitude` injection helpers directly.

use super::*;
use crate::ap::{
    ApContext, ApLevel, ConfirmationToken, MyCallAp, QsoAp, QsoApProgress, RecentCallAp,
    AP_LLR_MAGNITUDE,
};

/// Caller confidence: above `SCRUTINY_THRESHOLD`, between the default floor
/// (0.55) and the raised floor (0.80).
const CALLER_CONFIDENCE: f32 = 0.70;
const RAISED_FLOOR: f32 = 0.80;

/// A clean (full-amplitude, noiseless) signal for `text`, located through
/// the real Costas sync search, with everything the AP attempt functions
/// need from it. Built the way `w26_ap_coverage_tests` builds its clean CQ
/// signal.
struct CleanSignal {
    audio: Vec<f64>,
    spectrogram: Spectrogram,
    base_llrs: Vec<f32>,
    snr_db: f32,
    base_frequency: f64,
    time_offset_s: f64,
    time_refinement: f64,
}

fn clean_signal(decoder: &Ft8Decoder, text: &str) -> CleanSignal {
    use crate::{Ft8Encoder, Ft8Modulator, WINDOW_SAMPLES};

    let mut encoder = Ft8Encoder::new();
    let symbols = encoder.encode_message(text, None).expect("encode");
    let mut modulator = Ft8Modulator::new_default().expect("modulator");
    let mut tx = modulator.modulate_symbols(&symbols, 0.0).expect("modulate");
    tx.resize(WINDOW_SAMPLES, 0.0);

    let audio = decoder.preprocess_audio(&tx).expect("preprocess");
    let spectrogram = decoder.compute_spectrogram(&audio).expect("spectrogram");
    let candidate = decoder
        .costas_sync_search_with_threshold(&spectrogram, 0.0, None)
        .expect("sync search")
        .into_iter()
        .max_by(|a, b| {
            a.sync_score
                .partial_cmp(&b.sync_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .expect("a clean full-amplitude signal must produce a sync candidate");

    let pp = &decoder.protocol_params;
    let tone_magnitudes =
        par_extract_symbols_from_spectrogram(pp, &spectrogram, &candidate, false, false);
    let base_llrs = par_compute_soft_llrs_db(pp, &tone_magnitudes);
    let sub_bin_offset = candidate.freq_sub as f64 * (pp.tone_spacing / FREQ_OSR as f64);
    let base_frequency = candidate.freq_bin as f64 * pp.tone_spacing + sub_bin_offset;
    let spec_step = pp.samples_per_symbol(SAMPLE_RATE) / TIME_OSR;
    let coarse_offset =
        candidate_offset_samples(candidate.time_step, spectrogram.time_padding, spec_step);
    let snr_db = par_estimate_snr_spectrogram(pp, &tone_magnitudes);

    CleanSignal {
        audio,
        spectrogram,
        base_llrs,
        snr_db,
        base_frequency,
        time_offset_s: coarse_offset as f64 / SAMPLE_RATE as f64,
        time_refinement: candidate.time_refinement,
    }
}

/// K1ABC (us) mid-QSO with W1AW, awaiting W1AW's confirmation.
fn qso_context() -> ApContext {
    let qso = QsoAp::new("W1AW", QsoApProgress::WaitingForConfirmation).expect("W1AW");
    ApContext {
        my_call: Some(MyCallAp::new("K1ABC").expect("K1ABC")),
        recent_calls: vec![],
        active_qso: Some(qso.clone()),
        active_qsos: vec![qso],
    }
}

/// One Ap5 content hypothesis (`RR73`) for the QSO in `ctx`.
fn content_hypothesis(ctx: &ApContext) -> crate::ap::ContentHypothesis {
    let qso = ctx
        .active_qso
        .clone()
        .expect("qso")
        .with_expected_texts(["K1ABC W1AW RR73"]);
    crate::ap::build_content_hypotheses(&qso)
        .into_iter()
        .next()
        .expect("an expected text yields a content hypothesis")
}

/// Runs `attempt` once with the decoder's default context floor and once
/// with the floor raised to [`RAISED_FLOOR`], and returns both results'
/// texts.
fn with_default_and_raised_floor(
    decoder: &Ft8Decoder,
    signal: &CleanSignal,
    ap_context: &ApContext,
    attempt: impl Fn(&DecodeContext) -> Option<DecodedMessage>,
) -> (Option<String>, Option<String>) {
    let base = super::w2_5_acceptance_gating_tests::build_ctx(
        decoder,
        &signal.spectrogram,
        &signal.audio,
        ap_context,
    );
    assert_eq!(
        base.min_ap_decode_confidence, 0.55,
        "build_ctx must carry the default floor from the decoder config"
    );
    let default_floor = attempt(&base).map(|m| m.text);
    let raised = DecodeContext {
        min_ap_decode_confidence: RAISED_FLOOR,
        ..super::w2_5_acceptance_gating_tests::build_ctx(
            decoder,
            &signal.spectrogram,
            &signal.audio,
            ap_context,
        )
    };
    let raised_floor = attempt(&raised).map(|m| m.text);
    (default_floor, raised_floor)
}

/// AC1: the context floor decides acceptance in all four live AP attempt
/// functions. Each decodes its clean signal at the default floor and
/// refuses it at 0.80.
#[test]
fn min_ap_decode_confidence_sets_every_live_ap_floor() {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let qso_text = "K1ABC W1AW RR73";
    let qso_signal = clean_signal(&decoder, qso_text);
    let ap_context = qso_context();

    // par_try_ldpc_with_ap, Ap3.
    let (default_floor, raised_floor) =
        with_default_and_raised_floor(&decoder, &qso_signal, &ap_context, |ctx| {
            par_try_ldpc_with_ap(
                ctx,
                &decoder.ldpc_decoder,
                &qso_signal.base_llrs,
                ApLevel::Ap3,
                &ap_context,
                None,
                qso_signal.snr_db,
                CALLER_CONFIDENCE,
                qso_signal.base_frequency,
                qso_signal.time_offset_s,
                qso_signal.time_refinement,
            )
        });
    assert_eq!(
        default_floor.as_deref(),
        Some(qso_text),
        "Ap3 at the default floor"
    );
    assert_eq!(raised_floor, None, "Ap3 at a 0.80 floor");

    // par_try_ldpc_with_ap4_full, RR73 token.
    let (default_floor, raised_floor) =
        with_default_and_raised_floor(&decoder, &qso_signal, &ap_context, |ctx| {
            par_try_ldpc_with_ap4_full(
                ctx,
                &decoder.ldpc_decoder,
                &qso_signal.base_llrs,
                &ap_context,
                ConfirmationToken::RR73,
                qso_signal.snr_db,
                CALLER_CONFIDENCE,
                qso_signal.base_frequency,
                qso_signal.time_offset_s,
                qso_signal.time_refinement,
            )
        });
    assert_eq!(
        default_floor.as_deref(),
        Some(qso_text),
        "AP4 full-mask at the default floor"
    );
    assert_eq!(raised_floor, None, "AP4 full-mask at a 0.80 floor");

    // par_try_ldpc_with_recent_only, W1AW at the caller position.
    let recent = RecentCallAp::new("W1AW", -10.0).expect("W1AW");
    let (default_floor, raised_floor) =
        with_default_and_raised_floor(&decoder, &qso_signal, &ap_context, |ctx| {
            par_try_ldpc_with_recent_only(
                ctx,
                &decoder.ldpc_decoder,
                &qso_signal.base_llrs,
                &recent,
                RecentInjectPos::Caller,
                qso_signal.snr_db,
                CALLER_CONFIDENCE,
                qso_signal.base_frequency,
                qso_signal.time_offset_s,
                qso_signal.time_refinement,
            )
        });
    assert_eq!(
        default_floor.as_deref(),
        Some(qso_text),
        "recent-only at the default floor"
    );
    assert_eq!(raised_floor, None, "recent-only at a 0.80 floor");

    // par_try_ldpc_with_cq.
    let cq_text = "CQ K1DEF FN42";
    let cq_signal = clean_signal(&decoder, cq_text);
    let empty = ApContext::default();
    let (default_floor, raised_floor) =
        with_default_and_raised_floor(&decoder, &cq_signal, &empty, |ctx| {
            par_try_ldpc_with_cq(
                ctx,
                &decoder.ldpc_decoder,
                &cq_signal.base_llrs,
                cq_signal.snr_db,
                CALLER_CONFIDENCE,
                cq_signal.base_frequency,
                cq_signal.time_offset_s,
                cq_signal.time_refinement,
            )
        });
    assert_eq!(
        default_floor.as_deref(),
        Some(cq_text),
        "CQ mask at the default floor"
    );
    assert_eq!(raised_floor, None, "CQ mask at a 0.80 floor");
}

/// Review fix: an acceptance pass lowers the floor to 0.41, but never above
/// a configured floor that is already lower. A clean CQ signal passes the
/// acceptance gate; at caller confidence 0.35 it is refused at the default
/// floor (relaxed to 0.41) and accepted at a 0.30 floor.
#[test]
fn relaxed_floor_never_exceeds_the_configured_ap_floor() {
    let decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
    let cq_text = "CQ K1DEF FN42";
    let signal = clean_signal(&decoder, cq_text);
    let empty = ApContext::default();
    let attempt = |floor: f32| {
        let ctx = DecodeContext {
            acceptance_gating_enabled: true,
            min_ap_decode_confidence: floor,
            ..super::w2_5_acceptance_gating_tests::build_ctx(
                &decoder,
                &signal.spectrogram,
                &signal.audio,
                &empty,
            )
        };
        par_try_ldpc_with_cq(
            &ctx,
            &decoder.ldpc_decoder,
            &signal.base_llrs,
            signal.snr_db,
            0.35,
            signal.base_frequency,
            signal.time_offset_s,
            signal.time_refinement,
        )
        .map(|m| m.text)
    };
    assert_eq!(
        attempt(0.55),
        None,
        "relaxed floor stays 0.41 at the default"
    );
    assert_eq!(
        attempt(0.30).as_deref(),
        Some(cq_text),
        "relaxed floor follows a lower AP floor"
    );
}

/// Positions in `after` that differ from `before`: the bits an injection
/// helper touched (every helper writes a non-zero magnitude over a 0.0
/// starting array, so each touched position differs).
fn touched(before: &[f32], after: &[f32]) -> Vec<usize> {
    before
        .iter()
        .zip(after)
        .enumerate()
        .filter(|(_, (b, a))| b != a)
        .map(|(i, _)| i)
        .collect()
}

fn assert_all_at_magnitude(label: &str, llrs: &[f32], magnitude: f32, expected_count: usize) {
    let zero = vec![0.0f32; llrs.len()];
    let positions = touched(&zero, llrs);
    assert_eq!(
        positions.len(),
        expected_count,
        "{label}: touched positions {positions:?}"
    );
    for pos in positions {
        assert!(
            llrs[pos] == magnitude || llrs[pos] == -magnitude,
            "{label}: position {pos} holds {} instead of ±{magnitude}",
            llrs[pos]
        );
    }
}

/// AC2: every `_with_magnitude` injection helper writes exactly `±magnitude`
/// at every position it touches, for every AP level it injects.
#[test]
fn ap_llr_magnitude_sets_injected_llr_value() {
    const MAG: f32 = 7.0;
    let ctx = qso_context();
    let hyp = content_hypothesis(&ctx);
    let recent = RecentCallAp::new("W1AW", -10.0).expect("W1AW");

    // (level, positions touched): own call 0-27, partner 29-56, i3 74-76,
    // CQ token 0-28, content bits 58-76.
    let levels = [
        (ApLevel::Ap1, 28),
        (ApLevel::Ap3, 56),
        (ApLevel::Ap4, 59),
        (ApLevel::Cq, 32),
        (ApLevel::Ap5(hyp), 56 + 19),
    ];
    for (level, expected) in levels {
        let label = format!("inject_ap_llrs_with_magnitude({level:?})");
        let mut llrs = vec![0.0f32; 174];
        crate::ap::inject_ap_llrs_with_magnitude(&mut llrs, level, &ctx, None, MAG);
        assert_all_at_magnitude(&label, &llrs, MAG, expected);
    }

    let mut llrs = vec![0.0f32; 174];
    crate::ap::inject_confirmation_token_bits_with_magnitude(
        &mut llrs,
        ConfirmationToken::RR73,
        None,
        MAG,
    );
    assert_all_at_magnitude(
        "inject_confirmation_token_bits_with_magnitude",
        &llrs,
        MAG,
        16,
    );

    let mut llrs = vec![0.0f32; 174];
    crate::ap::inject_ap2_caller_with_magnitude(&mut llrs, &recent, None, MAG);
    assert_all_at_magnitude("inject_ap2_caller_with_magnitude", &llrs, MAG, 28);

    let mut llrs = vec![0.0f32; 174];
    crate::ap::inject_recent_call_at_called_with_magnitude(&mut llrs, &recent, None, MAG);
    assert_all_at_magnitude(
        "inject_recent_call_at_called_with_magnitude",
        &llrs,
        MAG,
        28,
    );
}

/// AC2: the four public `inject_*` helpers keep the shipped magnitude. Each
/// produces exactly what its `_with_magnitude` twin produces at
/// `AP_LLR_MAGNITUDE`, on a non-trivial starting array and with and without
/// FT4 whitening.
#[test]
fn public_inject_helpers_keep_the_default_magnitude() {
    let ctx = qso_context();
    let hyp = content_hypothesis(&ctx);
    let recent = RecentCallAp::new("W1AW", -10.0).expect("W1AW");
    let start: Vec<f32> = (0..174).map(|i| (i as f32 * 0.37).sin() * 3.0).collect();
    let ft4_xor = crate::ProtocolParams::ft4().xor_sequence;

    for xor in [None, ft4_xor] {
        for level in [
            ApLevel::Ap0,
            ApLevel::Ap1,
            ApLevel::Ap2,
            ApLevel::Ap3,
            ApLevel::Ap4,
            ApLevel::Cq,
            ApLevel::Ap5(hyp.clone()),
        ] {
            let mut public = start.clone();
            let mut twin = start.clone();
            crate::ap::inject_ap_llrs(&mut public, level.clone(), &ctx, xor);
            crate::ap::inject_ap_llrs_with_magnitude(
                &mut twin,
                level.clone(),
                &ctx,
                xor,
                AP_LLR_MAGNITUDE,
            );
            assert_eq!(public, twin, "inject_ap_llrs({level:?}), xor {xor:?}");
        }

        let mut public = start.clone();
        let mut twin = start.clone();
        crate::ap::inject_confirmation_token_bits(&mut public, ConfirmationToken::RR73, xor);
        crate::ap::inject_confirmation_token_bits_with_magnitude(
            &mut twin,
            ConfirmationToken::RR73,
            xor,
            AP_LLR_MAGNITUDE,
        );
        assert_eq!(public, twin, "inject_confirmation_token_bits, xor {xor:?}");

        let mut public = start.clone();
        let mut twin = start.clone();
        crate::ap::inject_ap2_caller(&mut public, &recent, xor);
        crate::ap::inject_ap2_caller_with_magnitude(&mut twin, &recent, xor, AP_LLR_MAGNITUDE);
        assert_eq!(public, twin, "inject_ap2_caller, xor {xor:?}");

        let mut public = start.clone();
        let mut twin = start.clone();
        crate::ap::inject_recent_call_at_called(&mut public, &recent, xor);
        crate::ap::inject_recent_call_at_called_with_magnitude(
            &mut twin,
            &recent,
            xor,
            AP_LLR_MAGNITUDE,
        );
        assert_eq!(public, twin, "inject_recent_call_at_called, xor {xor:?}");
    }
}
