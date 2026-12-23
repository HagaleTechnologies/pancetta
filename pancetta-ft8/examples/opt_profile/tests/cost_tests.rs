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
