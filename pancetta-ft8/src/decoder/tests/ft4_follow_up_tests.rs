//! PAN-591: the FT4 floor's follow-up order, its claim-order dispatcher,
//! and which protocols defer floor follow-ups or budget the FFT sweep.

use super::*;

fn cand(freq_bin: usize, freq_sub: usize, time_step: usize, sync_score: f64) -> CostasCandidate {
    CostasCandidate {
        time_step,
        freq_bin,
        freq_sub,
        sync_score,
        time_refinement: 0.0,
    }
}

/// AC5: candidates outside every coarse decode's shadow go first, by
/// descending sync score; a shadowed candidate goes last even with the
/// best score.
#[test]
fn follow_up_order_puts_clear_candidates_first_by_sync_score() {
    let floor = [
        // 0: coarse-decoded at bin 100, sub 0, step 40.
        cand(100, 0, 40, 8.0),
        // 1: 100.5 tones, step 41, score 9 — shadowed by #0.
        cand(100, 1, 41, 9.0),
        // 2: bin 130, step 10, score 5 — clear.
        cand(130, 0, 10, 5.0),
        // 3: bin 200, step 60, score 7 — clear.
        cand(200, 0, 60, 7.0),
    ];
    let decoded = [true, false, false, false];
    assert_eq!(follow_up_order(&floor, &decoded), vec![3, 2, 1]);
}

/// AC5: coarse-decoded candidates get no follow-up, and equal sync scores
/// keep rank (index) order within a group.
#[test]
fn follow_up_order_skips_coarse_decodes_and_breaks_ties_by_rank() {
    let floor = [
        cand(100, 0, 40, 6.0),
        cand(300, 0, 40, 6.0),
        cand(500, 0, 40, 9.0),
        cand(700, 0, 40, 6.0),
        cand(900, 0, 40, 6.0),
    ];
    let decoded = [false, false, true, false, false];
    let order = follow_up_order(&floor, &decoded);
    assert!(!order.contains(&2), "a coarse decode gets no follow-up");
    assert_eq!(order, vec![0, 1, 3, 4]);

    // Nothing decoded: every candidate, by score then rank.
    let none = [false; 5];
    assert_eq!(follow_up_order(&floor, &none), vec![2, 0, 1, 3, 4]);

    // Everything decoded: no follow-ups.
    assert!(follow_up_order(&floor, &[true; 5]).is_empty());
}

/// AC5: the shadow window is 1.0 tone and 2 time steps, both inclusive;
/// 1.5 tones or 3 steps away is clear.
#[test]
fn shadow_window_is_one_tone_and_one_symbol() {
    assert_eq!(FOLLOW_UP_SHADOW_TONES, 1.0);
    assert_eq!(FOLLOW_UP_SHADOW_STEPS, 2.0);
    // Decoded at 100.0 tones, step 40. Each probe has a higher score than
    // the clear reference (#2), so it sorts after #2 only when shadowed.
    let probe = |freq_bin: usize, freq_sub: usize, time_step: usize| -> bool {
        let floor = [
            cand(100, 0, 40, 5.0),
            cand(freq_bin, freq_sub, time_step, 9.0),
            cand(1000, 0, 200, 4.0),
        ];
        let order = follow_up_order(&floor, &[true, false, false]);
        assert_eq!(order.len(), 2);
        order == vec![2, 1]
    };
    // Exactly 1.0 tone away (either side), same step: shadowed.
    assert!(probe(101, 0, 40));
    assert!(probe(99, 0, 40));
    // Exactly 2 steps away (either side), same tone: shadowed.
    assert!(probe(100, 0, 42));
    assert!(probe(100, 0, 38));
    // Both limits at once: shadowed.
    assert!(probe(101, 0, 42));
    // 1.5 tones away: clear.
    assert!(!probe(101, 1, 40));
    assert!(!probe(98, 1, 40));
    // 3 steps away: clear.
    assert!(!probe(100, 0, 43));
    assert!(!probe(100, 0, 37));
}

/// AC6: positions 0..n are claimed once each from one cursor, position k
/// always runs `order[k]`, and one worker runs them in order.
#[test]
fn claim_in_order_claims_every_position_once_in_order() {
    let order: Vec<usize> = (0..64).rev().collect();
    for workers in [1, 4] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .expect("pool");
        let results = pool.install(|| {
            claim_in_order(
                &order,
                workers,
                || 0u32,
                |calls, i| {
                    *calls += 1;
                    i * 10
                },
            )
        });
        assert_eq!(results.len(), order.len(), "{workers} workers");
        let mut positions: Vec<usize> = results.iter().map(|r| r.0).collect();
        for &(k, i, r) in &results {
            assert_eq!(i, order[k], "{workers} workers: position {k}");
            assert_eq!(r, i * 10);
        }
        if workers == 1 {
            assert_eq!(
                positions,
                (0..64).collect::<Vec<_>>(),
                "1 worker runs in order"
            );
            let run: Vec<usize> = results.iter().map(|r| r.1).collect();
            assert_eq!(run, order);
        }
        positions.sort_unstable();
        assert_eq!(positions, (0..64).collect::<Vec<_>>(), "{workers} workers");
    }
    // An empty order runs nothing; more workers than work is fine.
    assert!(claim_in_order(&[], 4, || (), |_, i| i).is_empty());
    assert_eq!(claim_in_order(&[7], 8, || (), |_, i| i), vec![(0, 7, 7)]);
}

/// AC4: only FT4 defers floor follow-ups (FT8 keeps its whole-attempt
/// floor and its stage rows); FT8 and FT4 budget the sweep, FT2 does not.
#[test]
fn follow_up_deferral_is_ft4_only() {
    assert!(floor_follow_up_deferred(crate::Protocol::Ft4));
    assert!(!floor_follow_up_deferred(crate::Protocol::Ft8));
    assert!(fft_fallback_budgeted(crate::Protocol::Ft8));
    assert!(fft_fallback_budgeted(crate::Protocol::Ft4));
    #[cfg(feature = "ft2")]
    {
        assert!(!floor_follow_up_deferred(crate::Protocol::Ft2));
        assert!(!fft_fallback_budgeted(crate::Protocol::Ft2));
    }
}
