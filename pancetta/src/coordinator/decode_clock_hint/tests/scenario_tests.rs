use super::*;

#[test]
fn clock_off_scenario_raises_the_hint() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..15 {
        let base = 1.1 + 0.01 * (i as f64 - 7.0);
        let values: &[f64] = if i < 10 {
            &[-0.02, 0.0, 0.02]
        } else {
            &[-0.01, 0.01]
        };
        for delta in values {
            hint.record_sighting(&format!("K{i}"), base + delta, now);
        }
    }
    let result = hint.evaluate(now).unwrap();
    assert_eq!(result.stations, 15);
    assert!((result.offset_s - 1.1).abs() < 1e-9);
}

#[test]
fn normal_spread_stays_quiet() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..15 {
        let count = if i < 10 { 3 } else { 2 };
        for _ in 0..count {
            hint.record_sighting(&format!("K{i}"), 0.2, now);
        }
    }
    assert!(hint.evaluate(now).is_none());
}

#[test]
fn one_bad_station_does_not_trigger_it() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for _ in 0..30 {
        hint.record_sighting("BAD", 2.0, now);
    }
    for i in 0..10 {
        hint.record_sighting(&format!("K{i}"), 0.05 + i as f64 * 0.01, now);
    }
    let mut raw = vec![2.0; 30];
    raw.extend((0..10).map(|i| 0.05 + i as f64 * 0.01));
    assert_eq!(median(raw), Some(2.0));
    assert!(hint.evaluate(now).is_none());
}

#[test]
fn too_little_data_stays_quiet() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..4 {
        hint.record_sighting(&format!("K{}", i % 3), 1.5, now);
    }
    assert!(hint.evaluate(now).is_none());
}

#[test]
fn threshold_and_hysteresis() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..7 {
        hint.record_sighting(&format!("K{i}"), 0.7, now);
    }
    assert!(hint.evaluate(now).is_none());
    hint.record_sighting("K7", 0.7, now);
    assert!(hint.evaluate(now).is_some());
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 0.4, now);
    }
    assert!(hint.evaluate(now).is_some());
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 0.3, now);
    }
    assert!(hint.evaluate(now).is_none());
}

#[test]
fn sightings_older_than_five_minutes_do_not_count() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 1.1, now);
    }
    assert!(hint.evaluate(now).is_some());
    assert!(hint.evaluate(now + Duration::from_secs(301)).is_none());
}

#[test]
fn threshold_is_strictly_above_point_six() {
    let now = Instant::now();
    for (offset, expected) in [(0.6, false), (0.61, true), (-0.61, true)] {
        let mut hint = DecodeClockHint::default();
        for i in 0..8 {
            hint.record_sighting(&format!("K{i}"), offset, now);
        }
        assert_eq!(hint.evaluate(now).is_some(), expected);
    }
}

#[test]
fn memory_stays_bounded() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..513 {
        hint.record_sighting(&format!("K{i}"), 1.0, now + Duration::from_millis(i));
    }
    assert_eq!(hint.stations.len(), MAX_STATIONS);
    assert!(!hint.stations.contains_key("K0"));
    for _ in 0..20 {
        hint.record_sighting("K512", 1.0, now + Duration::from_secs(1));
    }
    assert_eq!(hint.stations["K512"].len(), MAX_SIGHTINGS_PER_STATION);
}

#[test]
fn eight_stations_is_enough_and_seven_is_not() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..7 {
        hint.record_sighting(&format!("K{i}"), 1.5, now);
    }
    assert!(hint.evaluate(now).is_none());
    hint.record_sighting("K7", 1.5, now);
    assert_eq!(hint.evaluate(now).unwrap().stations, 8);
}

#[test]
fn hint_clears_only_at_point_five_once_raised() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 0.7, now);
    }
    assert!(hint.evaluate(now).is_some());
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 0.4, now);
    }
    assert!((hint.evaluate(now).unwrap().offset_s - 0.55).abs() < 1e-9);
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 0.3, now);
    }
    assert!(hint.evaluate(now).is_none());
}

#[test]
fn losing_stations_clears_the_hint_at_once() {
    let now = Instant::now();
    let mut hint = DecodeClockHint::default();
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 0.7, now);
    }
    assert!(hint.evaluate(now).is_some());
    hint.stations.remove("K7");
    assert!(hint.evaluate(now).is_none());
    for i in 0..7 {
        hint.record_sighting(&format!("K{i}"), 0.4, now);
    }
    hint.record_sighting("K7", 0.55, now);
    assert!(hint.evaluate(now).is_none());
}
