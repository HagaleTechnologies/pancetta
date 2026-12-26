//! PAN-586: the layered sweep's bits are pinned against a frozen copy of
//! the pre-change sweep. The change monomorphises the atanh step into the
//! sweep; this test proves the production sweep still executes the exact
//! same float operations, bit for bit, for every atanh variant.

use super::*;

/// Verbatim copy of `LdpcDecoder::layered_bp_sweep` as it was BEFORE
/// PAN-586 (function-pointer atanh, quadratic product recompute). Never
/// edit this body: it is the reference the production sweep must match.
fn reference_layered_bp_sweep(
    decoder: &LdpcDecoder,
    total: &mut [f32; 174],
    c2v: &mut [[f32; 7]; 83],
    atanh_fn: fn(f32) -> f32,
) {
    let num_checks = decoder.parity_check_matrix.num_checks;
    for check_idx in 0..num_checks {
        let connected_vars = decoder
            .parity_check_matrix
            .get_connected_variables(check_idx);
        let degree = connected_vars.len();

        // Extrinsic variable-to-check messages from current
        // posteriors (remove this check's last contribution).
        let mut ext = [0.0f32; 7];
        for pos in 0..degree {
            ext[pos] = total[connected_vars[pos]] - c2v[check_idx][pos];
        }

        match decoder.algorithm {
            LdpcAlgorithm::SumProduct => {
                let mut tanh_half = [0.0f32; 7];
                for (pos, slot) in tanh_half.iter_mut().enumerate().take(degree) {
                    *slot = fast_tanh(ext[pos] * 0.5);
                }
                for target_pos in 0..degree {
                    let mut product = 1.0f32;
                    for (pos, &th) in tanh_half.iter().enumerate().take(degree) {
                        if pos != target_pos {
                            product *= th;
                        }
                    }
                    let new_msg = 2.0 * atanh_fn(product);
                    let var_idx = connected_vars[target_pos];
                    total[var_idx] += new_msg - c2v[check_idx][target_pos];
                    c2v[check_idx][target_pos] = new_msg;
                }
            }
            LdpcAlgorithm::MinSum {
                normalization_factor,
            } => {
                let mut total_sign: i8 = 1;
                let mut min1_mag = f32::MAX;
                let mut min2_mag = f32::MAX;
                let mut min1_pos: usize = 0;
                let mut signs = [1i8; 7];

                for (pos, &e) in ext.iter().enumerate().take(degree) {
                    let s = if e < 0.0 { -1i8 } else { 1i8 };
                    signs[pos] = s;
                    total_sign *= s;

                    let mag = e.abs();
                    if mag < min1_mag {
                        min2_mag = min1_mag;
                        min1_mag = mag;
                        min1_pos = pos;
                    } else if mag < min2_mag {
                        min2_mag = mag;
                    }
                }

                for pos in 0..degree {
                    let edge_sign = total_sign * signs[pos];
                    let mag = if pos == min1_pos { min2_mag } else { min1_mag };
                    let new_msg = edge_sign as f32 * mag * normalization_factor;
                    let var_idx = connected_vars[pos];
                    total[var_idx] += new_msg - c2v[check_idx][pos];
                    c2v[check_idx][pos] = new_msg;
                }
            }
        }
    }
}

/// Deterministic f32 in [-1, 1) from a PCG-ish LCG: no dependency, no
/// platform RNG, same sequence everywhere.
struct Lcg(u64);

impl Lcg {
    fn next_f32(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as f32) / ((1u64 << 31) as f32) - 1.0
    }
}

/// All-zero codeword (every LLR positive) plus scaled noise: the standard
/// layered-BP input shape. Low amplitudes keep BP unconverged, so all 100
/// sweeps run and the saturated (|tanh| near 1) region is exercised.
fn codeword_llrs(seed: u64, amplitude: f32) -> [f32; 174] {
    let mut rng = Lcg(seed);
    let mut llrs = [0.0f32; 174];
    for llr in llrs.iter_mut() {
        *llr = amplitude + rng.next_f32();
    }
    llrs
}

/// Pure noise: BP never converges, every sweep runs.
fn noise_llrs(seed: u64, scale: f32) -> [f32; 174] {
    let mut rng = Lcg(seed);
    let mut llrs = [0.0f32; 174];
    for llr in llrs.iter_mut() {
        *llr = rng.next_f32() * scale;
    }
    llrs
}

fn assert_sweep_bits_identical(llrs: &[f32; 174], pade: bool, sweeps: usize, label: &str) {
    let decoder = LdpcDecoder::new(100)
        .unwrap()
        .with_layered(true)
        .with_pade_atanh(pade);
    let atanh_fn: fn(f32) -> f32 = if pade {
        fast_atanh_pade_piecewise
    } else {
        fast_atanh
    };

    let mut prod_total = *llrs;
    let mut prod_c2v = [[0.0f32; 7]; 83];
    let mut ref_total = *llrs;
    let mut ref_c2v = [[0.0f32; 7]; 83];

    for sweep in 0..sweeps {
        decoder.layered_bp_sweep(&mut prod_total, &mut prod_c2v);
        reference_layered_bp_sweep(&decoder, &mut ref_total, &mut ref_c2v, atanh_fn);

        for v in 0..174 {
            assert_eq!(
                prod_total[v].to_bits(),
                ref_total[v].to_bits(),
                "{label}: total[{v}] diverged at sweep {sweep} (pade={pade})"
            );
        }
        for c in 0..83 {
            for p in 0..7 {
                assert_eq!(
                    prod_c2v[c][p].to_bits(),
                    ref_c2v[c][p].to_bits(),
                    "{label}: c2v[{c}][{p}] diverged at sweep {sweep} (pade={pade})"
                );
            }
        }
    }
}

#[test]
fn sweep_bits_match_the_frozen_pre_pan586_sweep() {
    // Codeword-bearing inputs across amplitudes: from confident (BP
    // converges fast) to marginal (runs the full 100 sweeps).
    for (i, amplitude) in [5.0f32, 2.0, 1.0, 0.6, 0.35].iter().enumerate() {
        for seed in [7u64, 1001] {
            assert_sweep_bits_identical(
                &codeword_llrs(seed + i as u64, *amplitude),
                true,
                100,
                "codeword",
            );
            assert_sweep_bits_identical(
                &codeword_llrs(seed + i as u64, *amplitude),
                false,
                100,
                "codeword",
            );
        }
    }
    // Pure noise: never converges, every sweep of all 100 runs.
    for (i, scale) in [1.0f32, 0.4].iter().enumerate() {
        for seed in [13u64, 2026] {
            assert_sweep_bits_identical(&noise_llrs(seed + i as u64, *scale), true, 100, "noise");
            assert_sweep_bits_identical(&noise_llrs(seed + i as u64, *scale), false, 100, "noise");
        }
    }
}

#[test]
fn sweep_bits_match_the_frozen_pre_pan586_sweep_minsum() {
    // The MinSum arm shares the monomorphised body; pin it too.
    let llrs = codeword_llrs(7, 1.0);
    let mut decoder = LdpcDecoder::new(100)
        .unwrap()
        .with_layered(true)
        .with_pade_atanh(true);
    decoder.algorithm = LdpcAlgorithm::MinSum {
        normalization_factor: 1.0,
    };
    let mut prod_total = llrs;
    let mut prod_c2v = [[0.0f32; 7]; 83];
    let mut ref_total = llrs;
    let mut ref_c2v = [[0.0f32; 7]; 83];
    for sweep in 0..100 {
        decoder.layered_bp_sweep(&mut prod_total, &mut prod_c2v);
        reference_layered_bp_sweep(&decoder, &mut ref_total, &mut ref_c2v, fast_atanh);
        for v in 0..174 {
            assert_eq!(
                prod_total[v].to_bits(),
                ref_total[v].to_bits(),
                "minsum: total[{v}] diverged at sweep {sweep}"
            );
        }
    }
}
