//! PAN-582: behaviour tests for the `decode-counters` feature. The counters
//! are process-global, so every test serializes on one module-level lock and
//! calls [`super::reset`] first.

use std::sync::{Mutex, MutexGuard, OnceLock};

use super::{
    disable_probe, enable_probe, enable_probe_writer, probe_enabled, probe_line, probe_record_run,
    record_bp, record_sweep_start, record_sweep_success, reset, snapshot, PROBE_END, PROBE_HEADER,
};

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
    assert_eq!(snap.bp_failed_iterations, 0);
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

/// Twelve-second-ish window of deterministic noise (no signal), the
/// production window length.
fn noise_window() -> Vec<f32> {
    let mut state: u64 = 0x5eed_0585;
    (0..162_000)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (((state >> 33) as f32) / ((1u64 << 31) as f32) - 0.5) * 0.2
        })
        .collect()
}

#[test]
fn failed_runs_add_the_iterations_they_ran() {
    // PAN-585: a failed run adds the iterations it actually ran (37 for a
    // run the early-stop ladder ended, 100 for an exhausted one); a
    // converged run adds nothing, continuation or not.
    let _guard = locked();
    reset();
    record_bp(37, false, false);
    record_bp(100, false, false);
    record_bp(130, true, true);
    let snap = snapshot();
    assert_eq!(snap.bp_failed_iterations, 137);
    assert_eq!(snap.bp_not_converged, 2);
    reset();
    record_bp(37, false, false);
    assert_eq!(snapshot().bp_failed_iterations, 37);
    reset();
    record_bp(100, false, false);
    assert_eq!(snapshot().bp_failed_iterations, 100);
    reset();
    assert_eq!(snapshot().bp_failed_iterations, 0);
}

#[test]
fn noise_decode_failed_iterations_stay_below_the_exhausted_bound() {
    // PAN-585: with the default config (early stop on), a noise-only
    // window's failed BP runs mostly stop at a checkpoint, so the measured
    // failed iterations fall well below `bp_not_converged * 100`, the
    // figure the ticket's baseline was computed from.
    let _guard = locked();
    reset();
    let samples = noise_window();
    let mut decoder = crate::Ft8Decoder::new(crate::Ft8Config::default()).expect("decoder");
    let _ = decoder
        .decode_window_budgeted(&samples, crate::DecodeBudget::unlimited())
        .expect("decode");
    let snap = snapshot();
    assert!(
        snap.bp_not_converged > 0,
        "noise must produce failed BP runs"
    );
    assert!(
        snap.bp_failed_iterations < snap.bp_not_converged * 100,
        "failed iterations {} not below {} runs x 100",
        snap.bp_failed_iterations,
        snap.bp_not_converged
    );
}

#[test]
fn probe_line_formats_convergence_then_counts() {
    assert_eq!(probe_line(0, &[40, 38, 37]), "0,40,38,37");
    assert_eq!(probe_line(1, &[]), "1");
    assert_eq!(probe_line(4, &[9, 7, 2]), "4,9,7,2");
}

#[test]
fn probe_writes_header_then_one_line_per_run() {
    let _guard = locked();
    let path =
        std::env::temp_dir().join(format!("pancetta-pan585-probe-{}.csv", std::process::id()));
    enable_probe(&path).expect("open probe");
    assert!(probe_enabled());
    let fixture = format!(
        "{}/tests/fixtures/wav/generated/ft8_cq.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    let reader = hound::WavReader::open(&fixture)
        .unwrap_or_else(|e| panic!("failed to open {fixture}: {e}"));
    let samples: Vec<f32> = reader
        .into_samples::<i16>()
        .map(|s| s.expect("sample") as f32 / 32768.0)
        .collect();
    let mut decoder = crate::Ft8Decoder::new(crate::Ft8Config::default()).expect("decoder");
    let _ = decoder
        .decode_window_budgeted(&samples, crate::DecodeBudget::unlimited())
        .expect("decode");
    let written = disable_probe().expect("a complete probe capture");
    assert!(!probe_enabled());
    let text = std::fs::read_to_string(&path).expect("read probe");
    let _ = std::fs::remove_file(&path);
    let mut lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.pop(),
        Some(format!("{PROBE_END},{written}").as_str()),
        "a complete capture ends with its run count"
    );
    let mut lines = lines.into_iter();
    assert_eq!(lines.next(), Some(PROBE_HEADER));
    let mut runs = 0usize;
    let mut converged = 0usize;
    let mut failed = 0usize;
    for line in lines {
        // Other tests' decoders may share the process-global probe while
        // it is open; every line must still parse.
        let fields: Vec<usize> = line
            .split(',')
            .map(|f| {
                f.parse()
                    .unwrap_or_else(|_| panic!("bad probe line {line:?}"))
            })
            .collect();
        let converged_at = fields[0];
        let counts = &fields[1..];
        if converged_at == 0 {
            failed += 1;
            assert!(!counts.is_empty(), "a failed run lists its counts");
        } else {
            converged += 1;
            assert_eq!(counts.len(), converged_at - 1, "line {line:?}");
        }
        runs += 1;
    }
    assert_eq!(runs as u64, written, "the end line counts every run line");
    assert!(runs >= 1, "the fixture decode must write probe lines");
    assert!(converged >= 1, "the fixture has a converging run");
    assert!(failed + converged == runs);
}

/// A probe writer shared with the test so it can read what was written.
#[derive(Clone, Default)]
struct SharedBuf(std::sync::Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A probe writer that accepts `budget` bytes, then fails every write,
/// like a file that hits its size limit or a full disk.
struct FailAfter {
    budget: usize,
}

impl std::io::Write for FailAfter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.budget {
            return Err(std::io::Error::other("file size limit"));
        }
        self.budget -= buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn probe_write_failure_is_reported_and_leaves_no_end_line() {
    // PAN-585: a probe whose file stops accepting writes mid-run must not
    // pass for a complete capture. The header fits, the first run line
    // does not: closing the probe reports the failure.
    let _guard = locked();
    let writer = FailAfter {
        budget: PROBE_HEADER.len() + 1,
    };
    enable_probe_writer(Box::new(writer)).expect("the header fits");
    probe_record_run(0, &[40, 38, 37]);
    assert!(!probe_enabled(), "a failed write closes the probe");
    probe_record_run(3, &[9, 7]);
    let err = disable_probe().expect_err("an incomplete capture is an error");
    assert!(
        err.to_string().contains("incomplete"),
        "unexpected error: {err}"
    );
    // The failure belongs to that capture only: the next one starts clean.
    let buf = SharedBuf::default();
    enable_probe_writer(Box::new(buf.clone())).expect("open probe");
    let written = disable_probe().expect("an empty capture is complete");
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(text.starts_with(PROBE_HEADER));
    assert!(text.ends_with(&format!("{PROBE_END},{written}\n")));
}

#[test]
fn probe_complete_capture_ends_with_its_run_count() {
    let _guard = locked();
    let buf = SharedBuf::default();
    enable_probe_writer(Box::new(buf.clone())).expect("open probe");
    probe_record_run(0, &[40, 38, 37]);
    probe_record_run(3, &[9, 7]);
    let written = disable_probe().expect("complete capture");
    // Other tests' decoders may add lines while the probe is open; the end
    // line still counts exactly the run lines in the capture.
    assert!(written >= 2);
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.first(), Some(&PROBE_HEADER));
    assert_eq!(
        lines.last(),
        Some(&format!("{PROBE_END},{written}").as_str())
    );
    assert_eq!((lines.len() - 2) as u64, written);
    assert!(lines.contains(&"0,40,38,37") && lines.contains(&"3,9,7"));
    // Closing again with nothing open is a no-op.
    assert_eq!(disable_probe().expect("no probe open"), 0);
}
