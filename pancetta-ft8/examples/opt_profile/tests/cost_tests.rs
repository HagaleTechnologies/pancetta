//! PAN-582: CPU-time and instruction-counter sources. These tests must
//! not assume host capabilities: the instruction counter may legitimately
//! be unavailable (`perf_event_paranoid`), in which case the reason must
//! be named.

use super::*;

#[cfg(unix)]
#[test]
fn cpu_time_advances_for_busy_loop() {
    let before = cpu_ms().expect("cpu time on unix");
    // A busy loop with at least 20 ms of guaranteed CPU work.
    let start = std::time::Instant::now();
    let mut acc: u64 = 0;
    let mut i: u64 = 0;
    while start.elapsed().as_millis() < 20 {
        acc = acc.wrapping_add(std::hint::black_box(i));
        i += 1;
    }
    std::hint::black_box(acc);
    let after = cpu_ms().expect("cpu time on unix");
    assert!(
        after > before,
        "CPU time must advance over a 20 ms busy loop: {before} -> {after}"
    );
}

#[cfg(not(unix))]
#[test]
fn cpu_time_advances_for_busy_loop() {
    // Off unix the source is named as unsupported, not silently zero.
    assert!(cpu_ms().is_none());
}

#[test]
fn instruction_counter_is_available_or_names_reason() {
    let state = InstructionsState::open_and_self_test();
    match &state {
        InstructionsState::Available {
            self_test_instructions,
            ..
        } => {
            assert!(
                *self_test_instructions >= 10_000_000,
                "self-test counted {self_test_instructions}"
            );
            assert!(state.read().is_some(), "counter stays readable");
        }
        InstructionsState::Unavailable { reason } => {
            assert!(!reason.is_empty(), "an unavailable counter names a reason");
            assert!(state.read().is_none());
            assert!(!state.available());
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn perf_attr_is_64_bytes() {
    assert_eq!(std::mem::size_of::<PerfEventAttrV0>(), 64);
}

#[cfg(target_os = "linux")]
#[test]
fn perf_open_failure_reason_names_the_real_errno() {
    // Only a permission refusal gets the perf_event_paranoid advice.
    let eperm = perf_open_failure_reason(libc::EPERM, "4");
    assert!(
        eperm.starts_with("perf_event_open failed with EPERM"),
        "{eperm}"
    );
    assert!(eperm.contains("kernel.perf_event_paranoid = 4"), "{eperm}");
    let eacces = perf_open_failure_reason(libc::EACCES, "3");
    assert!(
        eacces.starts_with("perf_event_open failed with EACCES"),
        "{eacces}"
    );
    assert!(
        eacces.contains("kernel.perf_event_paranoid = 3"),
        "{eacces}"
    );
    // A missing hardware counter is named as itself, without the advice.
    for errno in [libc::ENOENT, libc::EOPNOTSUPP, libc::ENOSYS] {
        let reason = perf_open_failure_reason(errno, "2");
        assert!(
            reason.starts_with(&format!("perf_event_open failed with errno {errno} (")),
            "{reason}"
        );
        assert!(!reason.contains("perf_event_paranoid"), "{reason}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn perf_open_failure_errno_comes_from_errno_not_the_return_value() {
    // A too-small attr size is rejected before any counter is created.
    // libc::syscall returns -1 for every failure, so -(rc) is always 1
    // (EPERM); the real errno must be read from last_os_error.
    let mut attr = PerfEventAttrV0::instructions_inherited();
    attr.size = 1;
    // SAFETY: the syscall only reads `attr`, a valid repr(C) struct; on the
    // unexpected success path the returned fd is closed immediately.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_perf_event_open,
            &attr as *const PerfEventAttrV0,
            0 as libc::c_long,
            -1 as libc::c_long,
            -1 as libc::c_long,
            PERF_FLAG_FD_CLOEXEC,
        )
    };
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    if rc >= 0 {
        // SAFETY: `rc` is a fresh fd owned by nothing else.
        unsafe { libc::close(rc as libc::c_int) };
    }
    assert_eq!(rc, -1, "libc::syscall reports failure as -1");
    assert_ne!(errno, 0, "the failure leaves a real errno");
    // Whatever the host returns (E2BIG for the size, EPERM under seccomp,
    // EACCES under perf_event_paranoid, ENOSYS), the reason names it.
    let reason = perf_open_failure_reason(errno, "x");
    let named = match errno {
        libc::EPERM => reason.contains("EPERM"),
        libc::EACCES => reason.contains("EACCES"),
        _ => reason.contains(&format!("errno {errno} ")),
    };
    assert!(named, "errno {errno} not named in: {reason}");
}

#[test]
fn counted_instructions_rejects_a_multiplexed_interval() {
    // The counter ran for the whole interval: the raw delta is complete.
    assert_eq!(counted_instructions(1_000, 500, 500), Some(1_000));
    // The PMU was overcommitted and the counter was scheduled out for
    // part of the interval: the raw delta is incomplete, so unavailable
    // rather than compared as if it were a full measurement.
    assert_eq!(counted_instructions(1_000, 500, 400), None);
    // No time passed (or macOS, which reports no timing): not multiplexed.
    assert_eq!(counted_instructions(7, 0, 0), Some(7));
}

#[test]
fn interval_instructions_catches_multiplexing_that_starts_mid_run() {
    // Clean when the counter opened, multiplexed partway through the run:
    // the per-interval deltas show it even though `before` was clean.
    let before = CounterRead {
        value: 100,
        time_enabled: 1_000,
        time_running: 1_000,
    };
    let after = CounterRead {
        value: 300,
        time_enabled: 2_000,
        time_running: 1_500,
    };
    assert_eq!(interval_instructions(before, after), None);
}

#[test]
fn interval_instructions_counts_a_clean_interval_after_earlier_multiplexing() {
    // Multiplexed before this window started (cumulative running < enabled)
    // but scheduled for the whole of this interval: this window's delta is
    // a complete measurement.
    let before = CounterRead {
        value: 100,
        time_enabled: 1_000,
        time_running: 500,
    };
    let after = CounterRead {
        value: 300,
        time_enabled: 2_000,
        time_running: 1_500,
    };
    assert_eq!(interval_instructions(before, after), Some(200));
}
