use super::tests::sources;
use super::*;

#[test]
fn sntp_result_wins_over_the_decode_hint() {
    let sources = sources();
    let now = Instant::now();
    for i in 0..15 {
        sources
            .decode_clock_hint
            .lock()
            .unwrap()
            .record_sighting(&format!("K{i}"), 1.1, now);
    }
    for status in [
        ClockStatus::Pending,
        ClockStatus::InSpec,
        ClockStatus::Skewed,
        ClockStatus::Rechecking,
    ] {
        sources.clock_skew.set_status(status);
        assert_eq!(sources.snapshot(false, false).decode_clock_hint, None);
    }
    for status in [ClockStatus::NotMonitored, ClockStatus::Unreachable] {
        sources.clock_skew.set_status(status);
        assert_eq!(
            sources.snapshot(false, false).decode_clock_hint,
            Some(DecodeClockHint {
                offset_ds: 11,
                stations: 15
            })
        );
    }
}

#[test]
fn decode_hint_leaves_the_clock_warning_and_tx_gate_alone() {
    let sources = sources();
    sources.clock_skew.set_status(ClockStatus::Unreachable);
    for i in 0..8 {
        sources.decode_clock_hint.lock().unwrap().record_sighting(
            &format!("K{i}"),
            1.1,
            Instant::now(),
        );
    }
    let before = sources.clock_skew.warning();
    let snapshot = sources.snapshot(false, false);
    assert_eq!(snapshot.clock, ClockState::Unreachable);
    assert_eq!(sources.clock_skew.warning(), before);
    assert_eq!(sources.clock_skew.status(), ClockStatus::Unreachable);
    assert!(snapshot.tx_mute_causes.is_empty());
}

#[test]
fn snapshot_pushes_only_when_the_rounded_hint_changes() {
    let sources = sources();
    sources.clock_skew.set_status(ClockStatus::Unreachable);
    for i in 0..8 {
        sources.decode_clock_hint.lock().unwrap().record_sighting(
            &format!("K{i}"),
            1.11,
            Instant::now(),
        );
    }
    let first = sources.snapshot(false, false);
    let mut publisher = ReadinessPublisher::default();
    assert_eq!(publisher.observe(&first), (true, false));
    for i in 0..8 {
        sources.decode_clock_hint.lock().unwrap().record_sighting(
            &format!("K{i}"),
            1.12,
            Instant::now(),
        );
    }
    let second = sources.snapshot(false, false);
    assert_eq!(first, second);
    assert_eq!(publisher.observe(&second), (false, false));
}

#[test]
fn poisoned_hint_lock_still_reads() {
    let sources = sources();
    sources.clock_skew.set_status(ClockStatus::Unreachable);
    for i in 0..8 {
        sources.decode_clock_hint.lock().unwrap().record_sighting(
            &format!("K{i}"),
            1.1,
            Instant::now(),
        );
    }
    let poison = sources.decode_clock_hint.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poison.lock().unwrap();
        panic!("poison hint lock");
    })
    .join();
    assert_eq!(
        sources.snapshot(false, false).decode_clock_hint,
        Some(DecodeClockHint {
            offset_ds: 11,
            stations: 8
        })
    );
}
