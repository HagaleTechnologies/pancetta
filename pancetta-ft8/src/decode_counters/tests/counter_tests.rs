//! PAN-582: behaviour tests for the `decode-counters` feature. The counters
//! are process-global, so every test serializes on one module-level lock and
//! calls [`super::reset`] first.

use std::sync::{Mutex, MutexGuard, OnceLock};

use super::{record_bp, record_sweep_start, record_sweep_success, reset, snapshot};

static LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn locked() -> MutexGuard<'static, ()> {
    let lock = LOCK.get_or_init(|| Mutex::new(()));
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn bp_histogram_records_iteration_and_convergence() {
    let _guard = locked();
    reset();
    record_bp(3, true, false);
    record_bp(100, false, false);
    record_bp(130, true, true);
    let snap = snapshot();
    assert_eq!(snap.bp_converged_at[2], 1);
    assert_eq!(snap.bp_not_converged, 1);
    assert_eq!(snap.bp_converged_at[129], 1);
    assert_eq!(snap.bp_continuations, 1);
    // Nothing else moved.
    assert_eq!(
        snap.bp_converged_at.iter().sum::<u64>(),
        2,
        "exactly two converged runs"
    );
    assert_eq!(snap.sweeps_started, 0);
}

#[test]
fn sweep_success_grid_counts_positions() {
    let _guard = locked();
    reset();
    record_sweep_start();
    record_sweep_start();
    record_sweep_success(6, 2, 21);
    // Out-of-range indices clamp into the last cell and never panic.
    record_sweep_success(90, 9, 99);
    let snap = snapshot();
    assert_eq!(snap.sweeps_started, 2);
    assert_eq!(snap.sweep_success[6][2], 2);
    assert_eq!(snap.sweep_success_trial[20], 2);
    // The clamped call landed in the same cells, nowhere else.
    for (dt, row) in snap.sweep_success.iter().enumerate() {
        for (df, &count) in row.iter().enumerate() {
            let expected = u64::from(dt == 6 && df == 2) * 2;
            assert_eq!(count, expected, "sweep_success[{dt}][{df}]");
        }
    }
}

#[test]
fn reset_clears_every_counter() {
    let _guard = locked();
    reset();
    record_bp(3, true, false);
    record_bp(100, false, false);
    record_bp(130, true, true);
    record_sweep_start();
    record_sweep_success(6, 2, 21);
    reset();
    let snap = snapshot();
    assert!(snap.bp_converged_at.iter().all(|&c| c == 0));
    assert_eq!(snap.bp_not_converged, 0);
    assert_eq!(snap.bp_continuations, 0);
    assert_eq!(snap.sweeps_started, 0);
    assert!(snap.sweep_success.iter().all(|r| r.iter().all(|&c| c == 0)));
    assert!(snap.sweep_success_trial.iter().all(|&c| c == 0));
}

#[test]
fn fixture_decode_records_bp_runs() {
    let _guard = locked();
    reset();
    let path = format!(
        "{}/tests/fixtures/wav/generated/ft8_cq.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    let reader =
        hound::WavReader::open(&path).unwrap_or_else(|e| panic!("failed to open {path}: {e}"));
    let samples: Vec<f32> = reader
        .into_samples::<i16>()
        .map(|s| s.expect("sample") as f32 / 32768.0)
        .collect();
    let mut decoder = crate::Ft8Decoder::new(crate::Ft8Config::default()).expect("decoder");
    let (messages, _report) = decoder
        .decode_window_budgeted(&samples, crate::DecodeBudget::unlimited())
        .expect("decode");
    assert!(
        !messages.is_empty(),
        "fixture must decode at least one message"
    );
    let snap = snapshot();
    let bp_runs: u64 = snap.bp_converged_at.iter().sum::<u64>() + snap.bp_not_converged;
    assert!(bp_runs >= 1, "expected at least one BP run, got {bp_runs}");
    assert!(
        snap.bp_converged_at.iter().sum::<u64>() >= 1,
        "expected at least one converged BP run"
    );
}
