//! PAN-585: the LDPC early-stop ladder. The pure checkpoint decision
//! ([`BpLadder`]) over hand-written unsatisfied-check trajectories, then the
//! layered BP loop with a rule attached: a hopeless run stops early, a clean
//! run is untouched, and an early exit reports like an exhausted run.

use super::{
    bp_early_stop_rule_for, bp_early_stop_rule_for_config, BitVec, BpEarlyStopRule, BpLadder,
    LdpcDecoder, Protocol, BP_EARLY_STOP_LADDER_FT4, BP_EARLY_STOP_LADDER_FT8,
};
use crate::ldpc::LdpcEncoder;
use crate::message::{calculate_crc14, CRC_BITS, PAYLOAD_BITS};

/// Drive a ladder over `counts` (count after iteration `i + 1` at index
/// `i`) exactly as the layered loop does: observe only at checkpoints.
/// Returns the 1-based iteration the run is stopped at, or `None`.
fn stop_iteration(ladder: &'static [(usize, usize)], counts: &[usize]) -> Option<usize> {
    let mut state = BpLadder::new(ladder);
    for (idx, &count) in counts.iter().enumerate() {
        let iteration = idx + 1;
        if state.is_checkpoint(iteration) && state.observe(iteration, count) {
            return Some(iteration);
        }
    }
    None
}

/// A trajectory of `len` iterations, every count `fill`, with `overrides`
/// `(iteration, count)` applied.
fn trajectory(len: usize, fill: usize, overrides: &[(usize, usize)]) -> Vec<usize> {
    let mut counts = vec![fill; len];
    for &(iteration, count) in overrides {
        counts[iteration - 1] = count;
    }
    counts
}

/// Deterministic noise LLRs unrelated to any codeword: BP never converges.
fn noise_llrs(seed: u64) -> Vec<f32> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (0..174)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let unit = ((state >> 33) as f32) / ((1u64 << 31) as f32);
            (unit - 0.5) * 3.0
        })
        .collect()
}

/// A real codeword (non-trivial payload with its CRC) as confident LLRs,
/// with a handful of weakened and flipped bits for BP to correct.
fn codeword_llrs() -> (BitVec, Vec<f32>) {
    let mut payload: BitVec = BitVec::repeat(false, PAYLOAD_BITS);
    for i in (0..PAYLOAD_BITS).step_by(3) {
        payload.set(i, true);
    }
    let crc = calculate_crc14(&payload);
    let mut message = payload.clone();
    for i in 0..CRC_BITS {
        message.push((crc >> (CRC_BITS - 1 - i)) & 1 == 1);
    }
    let codeword = LdpcEncoder::new().encode(&message).expect("encode");
    let mut llrs: Vec<f32> = codeword
        .iter()
        .map(|bit| if *bit { -4.0 } else { 4.0 })
        .collect();
    for &i in &[7usize, 40, 99, 150] {
        llrs[i] = -llrs[i] * 0.2;
    }
    (codeword, llrs)
}

fn layered(rule: Option<BpEarlyStopRule>) -> LdpcDecoder {
    LdpcDecoder::new(100)
        .expect("decoder")
        .with_layered(true)
        .with_bp_early_stop(rule)
}

static EMPTY_LADDER: &[(usize, usize)] = &[];

/// A sweep ceiling for the seam tests; no shipped rule carries one.
const TEST_SWEEP_CEILING: usize = 50;

#[test]
fn bp_early_stop_never_stops_at_or_below_threshold() {
    // Every checkpoint count exactly at its threshold: never stopped.
    let mut counts = trajectory(100, 40, &[]);
    for &(at, threshold) in BP_EARLY_STOP_LADDER_FT8 {
        counts[at - 1] = threshold;
    }
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &counts), None);
    // Below threshold everywhere: never stopped.
    let low = trajectory(100, 2, &[]);
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &low), None);
}

#[test]
fn bp_early_stop_stops_at_first_breach() {
    let ladder = BP_EARLY_STOP_LADDER_FT8;
    let (k0, t0) = ladder[0];
    let (k1, t1) = ladder[1];
    let (k2, t2) = ladder[2];
    assert!(
        t0 > t1 && t1 > t2,
        "the FT8 table falls over its first three"
    );
    // At threshold at the first checkpoint, one over at the second: the
    // best-so-far (t1 + 1) breaches there.
    let counts = trajectory(100, 60, &[(k0, t0), (k1, t1 + 1)]);
    assert_eq!(stop_iteration(ladder, &counts), Some(k1));
    // Best-so-far t1 holds at the second checkpoint and breaches at the
    // third, however low the count was between checkpoints.
    let counts = trajectory(100, 60, &[(k0, t0), (k1, t1), (k1 + 2, 0), (k2 - 1, 1)]);
    assert!(t1 > t2);
    assert_eq!(stop_iteration(ladder, &counts), Some(k2));
    // A hopeless run (high everywhere) stops at the first checkpoint.
    let hopeless = trajectory(100, 60, &[]);
    assert_eq!(stop_iteration(ladder, &hopeless), Some(k0));
    assert_eq!(
        stop_iteration(BP_EARLY_STOP_LADDER_FT4, &hopeless),
        Some(k0)
    );
}

#[test]
fn bp_early_stop_only_fires_on_checkpoints() {
    // Counts far above every threshold between checkpoints, at threshold
    // on them: the ladder never looks between checkpoints.
    let mut counts = trajectory(100, 60, &[]);
    for &(at, threshold) in BP_EARLY_STOP_LADDER_FT8 {
        counts[at - 1] = threshold;
    }
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &counts), None);
    // Nothing before the first checkpoint: 9 iterations of garbage pass.
    assert_eq!(
        stop_iteration(BP_EARLY_STOP_LADDER_FT8, &trajectory(9, 80, &[])),
        None
    );
    // Nothing after the last checkpoint (75): a run that met every
    // checkpoint keeps going however high it climbs afterwards.
    let mut late = trajectory(100, 1, &[]);
    for count in late.iter_mut().skip(75) {
        *count = 80;
    }
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &late), None);
    // `observe` off a checkpoint changes nothing and never stops.
    let mut state = BpLadder::new(BP_EARLY_STOP_LADDER_FT8);
    assert!(!state.is_checkpoint(9));
    assert!(!state.observe(9, 80));
    assert_eq!(state.best, usize::MAX);
    assert_eq!(state.next, 0);
}

#[test]
fn bp_early_stop_best_so_far_only_falls() {
    let mut state = BpLadder::new(BP_EARLY_STOP_LADDER_FT8);
    let counts = [5usize, 9, 3, 12, 4, 30, 2, 50, 1];
    let mut previous = usize::MAX;
    for (&(at, _), &count) in BP_EARLY_STOP_LADDER_FT8.iter().zip(counts.iter()) {
        assert!(state.is_checkpoint(at));
        let _ = state.observe(at, count);
        assert!(state.best <= previous, "best rose at {at}");
        assert!(state.best <= count);
        previous = state.best;
    }
    assert_eq!(state.best, 1);
    // A best-so-far that dipped early survives later high counts: the
    // early dip at 10 keeps every later checkpoint satisfied.
    let wandering = trajectory(100, 25, &[(10, 5)]);
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &wandering), None);
}

#[test]
fn bp_early_stop_keeps_a_high_wandering_late_converger() {
    // The shape the research measured: counts that look like a failed run
    // (14-20 unsatisfied for most of the run) but that dipped to 8 at one
    // checkpoint and then clear at iteration 64. The trajectory as passed
    // holds only the 63 non-converged iterations.
    let mut counts: Vec<usize> = (1..=63).map(|i| 14 + i % 7).collect();
    counts[9] = 20; // iteration 10: within both tables' first threshold
    counts[14] = 8; // iteration 15: the dip
    counts[19] = 19;
    counts[24] = 17;
    counts[29] = 20;
    counts[39] = 15;
    counts[49] = 16;
    counts[59] = 14;
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &counts), None);
    assert_eq!(stop_iteration(BP_EARLY_STOP_LADDER_FT4, &counts), None);
    // Without the dip the same run looks hopeless and is stopped: the
    // best-so-far, not the latest count, is what keeps it.
    counts[14] = 18;
    assert!(stop_iteration(BP_EARLY_STOP_LADDER_FT8, &counts).is_some());
    // Both tables share their checkpoint iterations.
    for (ft8, ft4) in BP_EARLY_STOP_LADDER_FT8
        .iter()
        .zip(BP_EARLY_STOP_LADDER_FT4.iter())
    {
        assert_eq!(ft8.0, ft4.0);
    }
}

#[test]
fn bp_early_stop_rule_selection() {
    let ft8 = bp_early_stop_rule_for(Protocol::Ft8).expect("FT8 rule");
    assert_eq!(ft8.ladder, BP_EARLY_STOP_LADDER_FT8);
    // FT8 ships ladder-only: the 50-iteration sweep ceiling moved a decode.
    assert_eq!(ft8.sweep_iteration_ceiling, None);
    assert_eq!(ft8.sweep_budget(100), 100);
    let capped = BpEarlyStopRule {
        ladder: BP_EARLY_STOP_LADDER_FT8,
        sweep_iteration_ceiling: Some(TEST_SWEEP_CEILING),
    };
    assert_eq!(capped.sweep_budget(100), 50);
    assert_eq!(capped.sweep_budget(30), 30);
    let ft4 = bp_early_stop_rule_for(Protocol::Ft4).expect("FT4 rule");
    assert_eq!(ft4.ladder, BP_EARLY_STOP_LADDER_FT4);
    assert_eq!(ft4.sweep_iteration_ceiling, None);
    assert_eq!(ft4.sweep_budget(100), 100);
    #[cfg(feature = "ft2")]
    assert_eq!(bp_early_stop_rule_for(Protocol::Ft2), None);
    assert_eq!(bp_early_stop_rule_for_config(false, Protocol::Ft8), None);
    assert_eq!(
        bp_early_stop_rule_for_config(true, Protocol::Ft8),
        Some(ft8)
    );
    // Checkpoints strictly increase, so `is_checkpoint` walks them in order.
    for ladder in [BP_EARLY_STOP_LADDER_FT8, BP_EARLY_STOP_LADDER_FT4] {
        assert!(ladder.windows(2).all(|w| w[0].0 < w[1].0));
    }
    assert!(crate::Ft8Config::default().bp_early_stop);
}

#[test]
fn bp_early_stop_hopeless_run_stops_early() {
    let rule = bp_early_stop_rule_for(Protocol::Ft8);
    for seed in 1..=8u64 {
        let noise = noise_llrs(seed);
        let (_, without_traj, (without_iters, _), without_state) = layered(None)
            .belief_propagation_with_features_capturing(&noise, false, 100)
            .expect("bp");
        assert_eq!(without_iters, 100, "seed {seed}: no rule runs to the cap");
        assert!(without_traj.is_some());
        assert!(without_state.is_none());

        let (out, traj, (iters, _), state) = layered(rule)
            .belief_propagation_with_features_capturing(&noise, false, 100)
            .expect("bp");
        assert!(iters < 100, "seed {seed}: hopeless run ran {iters}");
        assert!(
            BP_EARLY_STOP_LADDER_FT8
                .iter()
                .any(|&(at, _)| at == usize::from(iters)),
            "seed {seed}: stopped off a checkpoint at {iters}"
        );
        assert!(state.is_none(), "no continuation state was asked for");
        // The early exit fills the trajectory from the exit row on with
        // the final LLRs (the exhausted-run convention).
        let traj = traj.expect("a failed run carries its trajectory");
        let exit = usize::from(iters).min(25);
        for (row, slot) in traj.iter().enumerate().skip(exit - 1) {
            assert_eq!(slot, &out, "seed {seed}: row {row} after the exit");
        }
    }
}

#[test]
fn bp_early_stop_continuation_runs_are_untouched() {
    // A continuation-capturing run (escalation ladder) never early-stops,
    // so its captured state is always at the full budget.
    let noise = noise_llrs(3);
    let (_, _, (iters, _), state) = layered(bp_early_stop_rule_for(Protocol::Ft8))
        .belief_propagation_with_features_capturing(&noise, true, 100)
        .expect("bp");
    assert_eq!(iters, 100);
    assert!(state.is_some());
}

#[test]
fn bp_early_stop_clean_codeword_is_untouched() {
    let (codeword, llrs) = codeword_llrs();
    let with_rule = layered(bp_early_stop_rule_for(Protocol::Ft8));
    let without = layered(None);
    let a = with_rule.decode_soft(&llrs).expect("decode with rule");
    let b = without.decode_soft(&llrs).expect("decode without rule");
    assert_eq!(a, b);
    assert_eq!(a, codeword);
    let (out_a, traj_a, (iters_a, _), _) = with_rule
        .belief_propagation_with_features_capturing(&llrs, false, 100)
        .expect("bp");
    let (out_b, traj_b, (iters_b, _), _) = without
        .belief_propagation_with_features_capturing(&llrs, false, 100)
        .expect("bp");
    assert_eq!(out_a, out_b);
    assert_eq!(iters_a, iters_b);
    assert!(traj_a.is_none() && traj_b.is_none(), "both converged");
    // The sweep entry decodes the same clean codeword identically.
    assert_eq!(
        with_rule.decode_soft_sweep(&llrs).expect("sweep decode"),
        codeword
    );
}

#[test]
fn bp_early_stop_sweep_ceiling_caps_a_sweep_trial() {
    // A rule with no ladder but a 50-iteration sweep ceiling: the sweep
    // entry's budget is 50, the ordinary entry's stays 100.
    let rule = BpEarlyStopRule {
        ladder: EMPTY_LADDER,
        sweep_iteration_ceiling: Some(TEST_SWEEP_CEILING),
    };
    let decoder = layered(Some(rule));
    let noise = noise_llrs(5);
    let (_, _, (capped, _), _) = decoder
        .belief_propagation_with_features_capturing(&noise, false, rule.sweep_budget(100))
        .expect("bp");
    assert_eq!(capped, 50);
    let (_, _, (full, _), _) = decoder
        .belief_propagation_with_features_capturing(&noise, false, 100)
        .expect("bp");
    assert_eq!(full, 100);
    // With no rule the sweep entry is exactly `decode_soft`.
    let plain = layered(None);
    assert_eq!(
        plain.decode_soft_sweep(&noise).ok(),
        plain.decode_soft(&noise).ok()
    );
}

#[test]
fn bp_early_stop_failed_run_features_report_the_full_cap() {
    // An early-stopped (or sweep-capped) failed run reports the decoder's
    // full cap in its confidence features, as before the rule, so a
    // downstream score that penalises BP iterations does not mistake an
    // OSD-rescued failure for a fast convergence.
    let decoder = layered(bp_early_stop_rule_for(Protocol::Ft8));
    let (_, traj, (stopped_at, _), _) = decoder
        .belief_propagation_with_features_capturing(&noise_llrs(11), false, 100)
        .expect("bp");
    assert!(stopped_at < 100, "the ladder stopped the run");
    assert_eq!(
        decoder.reported_bp_iterations(traj.is_some(), stopped_at),
        100
    );
    assert_eq!(decoder.reported_bp_iterations(true, 50), 100);
    // A converged run still reports where it converged, end to end.
    let (_, llrs) = codeword_llrs();
    let (_, features) = decoder
        .decode_soft_with_features(&llrs)
        .expect("clean decode");
    let used = features.bp_iterations_used.expect("bp iterations");
    assert!(
        used < 100,
        "converged run reports its iteration, got {used}"
    );
    assert_eq!(decoder.reported_bp_iterations(false, used), used);
}

#[cfg(feature = "decode-counters")]
#[test]
fn bp_failed_continuation_counts_only_its_own_sweeps() {
    // PAN-585: a 25-sweep floor run hands its state to a 75-sweep
    // continuation that also fails. The decoder ran 100 sweeps, so the
    // failed-iteration counter must grow by 25 + 75, never by
    // 25 + (25 + 75). The global total is shared with concurrent tests, so
    // this reads the thread's own share (BP runs on the calling thread).
    use super::BpContinuation;
    use crate::decode_counters::thread_failed_iterations;
    const FLOOR: usize = 25;
    const MORE: usize = 75;
    let floor = LdpcDecoder::new(FLOOR).expect("decoder").with_layered(true);
    let deep = layered(None);
    let noise = noise_llrs(7);
    let before = thread_failed_iterations();
    let (_, _, (floor_iters, _), state) = floor
        .belief_propagation_with_features_capturing(&noise, true, FLOOR)
        .expect("bp floor");
    assert_eq!(usize::from(floor_iters), FLOOR);
    let state = state.expect("continuation state");
    let mut cont = BpContinuation {
        c2v: state.c2v,
        total: state.total,
        parity_errors: 0,
        channel_llrs: [0.0; 174],
        floor_iters_done: FLOOR,
    };
    let (_, _, (total_iters, _)) = deep.belief_propagation_continue(&mut cont, MORE);
    assert_eq!(
        usize::from(total_iters),
        FLOOR + MORE,
        "noise never converges"
    );
    assert_eq!(
        thread_failed_iterations() - before,
        (FLOOR + MORE) as u64,
        "floor {FLOOR} + continuation {MORE}"
    );
}
