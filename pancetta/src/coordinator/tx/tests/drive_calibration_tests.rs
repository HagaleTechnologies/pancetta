use super::worker_gate_tests::{worker_harness_in_home, worker_harness_with};
use crate::message_bus::{ComponentId, ComponentMessage, MessageType, RigControlMessage};
use pancetta_config::Config;
use pancetta_core::tx_meter::TxMeterCapability;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

async fn station() -> super::worker_gate_tests::Harness {
    let mut config = Config::default();
    config.audio.auto_drive.enabled = true;
    config.audio.levels.output_gain_ceiling_db = 5.0;
    let h = worker_harness_with(config, |coordinator| {
        coordinator
            .operating_frequency_hz
            .store(14_074_000, Ordering::Release);
    })
    .await;
    *h.coordinator
        .message_bus
        .tx_meter_capability
        .lock()
        .unwrap() = Some(TxMeterCapability {
        alc: true,
        forward_power: false,
        alc_limit: None,
    });
    h
}

async fn request(h: &super::worker_gate_tests::Harness) {
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Ft8Transmitter,
            MessageType::DriveCalibrationRequest {
                tone_offset_hz: 1500.0,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn calibration_steps_from_the_floor_and_saves_one_step_below_first_onset() {
    let h = station().await;
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut levels = Vec::new();
    let mut durations = Vec::new();
    let mut on = 0;
    let mut off = 0;
    while Instant::now() < deadline && off == 0 {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = msg.message_type {
                if state {
                    on += 1;
                } else {
                    off += 1;
                }
            }
        }
        while let Ok(msg) = audio.try_recv() {
            if let MessageType::AudioOutput {
                samples,
                sample_rate,
                ..
            } = msg.message_type
            {
                if samples.is_empty() {
                    continue;
                }
                durations.push(samples.len() as u64 * 1000 / sample_rate as u64);
                let peak = samples.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
                let db = (20.0 * (peak / 0.5).log10()).round();
                levels.push(db);
                let sink = h
                    .coordinator
                    .message_bus
                    .active_drive_calibration
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap();
                sink.ticks.lock().unwrap().push((
                    Instant::now() + Duration::from_millis(200),
                    Some(if db >= -2.0 { 0.11 } else { 0.01 }),
                ));
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!((on, off), (1, 1));
    assert_eq!(levels.first(), Some(&-20.0));
    assert!(levels.contains(&-3.0));
    assert_eq!(durations[0], 750);
    assert!(durations[1..].iter().all(|d| *d == 600));
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    assert_eq!(
        h.coordinator.tx_drive.snapshot_for_band(Some(band)).db,
        -3.0
    );
    let mut reports = Vec::new();
    let report_deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < report_deadline {
        reports.extend(h.tui_rx.try_iter());
        if reports.iter().any(|msg| {
            matches!(&msg.message_type,
            MessageType::DiagnosticEvent { text, .. } if text.starts_with("Drive calibrated:"))
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(reports.iter().any(|msg| matches!(msg.message_type,
        MessageType::RigControl(RigControlMessage::TxDriveState { db, .. }) if db == -3.0)));
    assert!(
        reports.iter().any(|msg| matches!(&msg.message_type,
        MessageType::DiagnosticEvent { text, .. }
        if text == "Drive calibrated: 20 m → −3 dB (was −6 dB)")),
        "{reports:?}"
    );
    assert!(h
        .coordinator
        .message_bus
        .active_drive_calibration
        .lock()
        .unwrap()
        .is_none());
}

/// Codex P1 on #724: the saved drive is consumed by FT frames at
/// `FT_NORMALIZED_PEAK` with ceiling-dependent reservation, so the
/// calibration carrier must peak identically at the same drive. At the
/// default ceiling 0 dB a 0.5-peak carrier is 5.6 dB cooler than FT at the
/// same drive, which would leave the next FT burst above ALC onset.
#[tokio::test]
async fn calibration_carrier_rides_the_ft_drive_scale() {
    let mut config = Config::default();
    config.audio.auto_drive.enabled = true;
    let h = worker_harness_with(config, |coordinator| {
        coordinator
            .operating_frequency_hz
            .store(14_074_000, Ordering::Release);
    })
    .await;
    *h.coordinator
        .message_bus
        .tx_meter_capability
        .lock()
        .unwrap() = Some(TxMeterCapability {
        alc: true,
        forward_power: false,
        alc_limit: None,
    });
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut levels = Vec::new();
    let mut off = 0;
    while Instant::now() < deadline && off == 0 {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = msg.message_type {
                if !state {
                    off += 1;
                }
            }
        }
        while let Ok(msg) = audio.try_recv() {
            if let MessageType::AudioOutput { samples, .. } = msg.message_type {
                if samples.is_empty() {
                    continue;
                }
                // Measure the segment on the FT drive scale: an FT frame at
                // drive d peaks at FT_NORMALIZED_PEAK scaled by `apply`.
                let peak = samples.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
                let db =
                    (20.0 * (peak / super::super::tx_drive::FT_NORMALIZED_PEAK).log10()).round();
                levels.push(db);
                let sink = h
                    .coordinator
                    .message_bus
                    .active_drive_calibration
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap();
                sink.ticks.lock().unwrap().push((
                    Instant::now() + Duration::from_millis(200),
                    Some(if db >= -2.0 { 0.11 } else { 0.01 }),
                ));
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(off, 1);
    // The first segment at the −20 dB floor must peak like an FT frame at
    // −20 dB (0.95 × 10^(−20/20)), not like the 0.5-peak tune carrier.
    assert_eq!(levels.first(), Some(&-20.0), "{levels:?}");
    // The knee the rig reports is already on the FT drive scale, so one dB
    // below the first −2 dB onset is saved as-is.
    assert_eq!(
        h.coordinator.tx_drive.snapshot_for_band(Some(band)).db,
        -3.0
    );
}

#[tokio::test]
async fn drive_calibration_is_hard_muted_under_disabled_policy() {
    let h = station().await;
    h.coordinator
        .tx_policy
        .store(pancetta_core::TxPolicy::Disabled.as_u8(), Ordering::Release);
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(audio.try_recv().is_err());
    assert!(!h.hamlib_rx.try_iter().any(|msg| matches!(
        msg.message_type,
        MessageType::RigControl(RigControlMessage::SetPtt { state: true })
    )));
    assert!(h.tui_rx.try_iter().any(|msg| matches!(
        msg.message_type,
        MessageType::DiagnosticEvent {
            target: "tx.policy",
            ..
        }
    )));
}

#[tokio::test]
async fn calibration_refuses_without_alc_capability() {
    let h = station().await;
    *h.coordinator
        .message_bus
        .tx_meter_capability
        .lock()
        .unwrap() = Some(TxMeterCapability::default());
    request(&h).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!h.hamlib_rx.try_iter().any(|msg| matches!(
        msg.message_type,
        MessageType::RigControl(RigControlMessage::SetPtt { state: true })
    )));
}

struct RunResult {
    levels: Vec<f32>,
    keyed_for: Duration,
    flushed: bool,
    diagnostics: Vec<String>,
    saved_db: f32,
    persisted_db: Option<f32>,
    sink_cleared: bool,
}

async fn run_script(initial: Option<f32>, alc_for_level: impl Fn(f32) -> Option<f32>) -> RunResult {
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.audio.auto_drive.enabled = true;
    config.audio.levels.output_gain_ceiling_db = 5.0;
    let h = worker_harness_in_home(config, home.path().to_path_buf(), |coordinator| {
        coordinator
            .operating_frequency_hz
            .store(14_074_000, Ordering::Release);
    })
    .await;
    *h.coordinator
        .message_bus
        .tx_meter_capability
        .lock()
        .unwrap() = Some(TxMeterCapability {
        alc: true,
        forward_power: false,
        alc_limit: None,
    });
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    if let Some(db) = initial {
        h.coordinator.tx_drive.calibrate_band(band, db);
    }
    let before = h.coordinator.tx_drive.snapshot_for_band(Some(band)).db;
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut levels = Vec::new();
    let mut on = None;
    let mut off = None;
    let mut flushed = false;
    let mut diagnostics = Vec::new();
    while Instant::now() < deadline && off.is_none() {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = msg.message_type {
                if state {
                    assert!(on.is_none());
                    on = Some(Instant::now());
                } else {
                    off = Some(Instant::now());
                }
            }
        }
        while let Ok(msg) = audio.try_recv() {
            if let MessageType::AudioOutput {
                samples,
                flush_first,
                ..
            } = msg.message_type
            {
                if samples.is_empty() {
                    flushed |= flush_first;
                    continue;
                }
                let peak = samples.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
                let db = (20.0 * (peak / 0.5).log10()).round();
                levels.push(db);
                let sink = h
                    .coordinator
                    .message_bus
                    .active_drive_calibration
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap();
                sink.ticks.lock().unwrap().push((
                    Instant::now() + Duration::from_millis(200),
                    alc_for_level(db),
                ));
            }
        }
        while let Ok(msg) = h.tui_rx.try_recv() {
            if let MessageType::DiagnosticEvent { text, .. } = msg.message_type {
                diagnostics.push(text);
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let keyed_for = off.expect("PTT-off") - on.expect("PTT-on");
    while let Ok(msg) = h.tui_rx.try_recv() {
        if let MessageType::DiagnosticEvent { text, .. } = msg.message_type {
            diagnostics.push(text);
        }
    }
    let saved_db = h.coordinator.tx_drive.snapshot_for_band(Some(band)).db;
    let mut persisted_db = None;
    if saved_db != before {
        if let Some(path) = h.coordinator.session_state_path.as_ref() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let super::super::session_state::SessionLoad::Record(record) =
                    super::super::session_state::load(path)
                {
                    persisted_db = record.tx_drive_by_band.get("20m").map(|v| v.db);
                    if persisted_db == Some(saved_db) {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    assert!(before.is_finite());
    let sink_cleared = h
        .coordinator
        .message_bus
        .active_drive_calibration
        .lock()
        .unwrap()
        .is_none();
    RunResult {
        levels,
        keyed_for,
        flushed,
        diagnostics,
        saved_db,
        persisted_db,
        sink_cleared,
    }
}

#[tokio::test]
async fn calibration_unkeys_within_the_tune_time_limit() {
    let result = run_script(None, |_| Some(0.0)).await;
    assert!(
        result.keyed_for < Duration::from_secs(12),
        "{:?}",
        result.keyed_for
    );
    assert_eq!(result.saved_db, 5.0);
    assert!(result.sink_cleared);
}

#[tokio::test]
async fn calibration_overwrites_a_learned_value_for_the_next_transmission() {
    let result = run_script(Some(-8.0), |db| Some(if db >= -2.0 { 0.11 } else { 0.01 })).await;
    assert_eq!(result.saved_db, -3.0);
    assert_eq!(result.persisted_db, Some(-3.0));
    assert_eq!(result.levels.first(), Some(&-20.0));
    assert!(result
        .diagnostics
        .iter()
        .any(|s| s.contains("was -8 dB") || s.contains("was −8 dB")));
}

#[tokio::test]
async fn calibration_aborts_when_alc_readings_stop_mid_run() {
    let result = run_script(Some(-8.0), |_| None).await;
    assert_eq!(result.saved_db, -8.0);
    assert!(result.flushed);
    assert!(result.sink_cleared);
    assert!(result
        .diagnostics
        .iter()
        .any(|s| s.contains("ALC readings stopped mid-run")));
}

#[tokio::test]
async fn calibration_runs_are_never_sampled_after_the_end() {
    let result = run_script(None, |_| Some(0.2)).await;
    assert!(result.sink_cleared);
}

#[tokio::test]
async fn drive_calibration_aborts_on_operator_halt() {
    let h = station().await;
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    let before = h.coordinator.tx_drive.snapshot_for_band(Some(band)).db;
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut keyed = false;
    let mut flushed = false;
    let mut off = false;
    while Instant::now() < deadline && !off {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = msg.message_type {
                if state {
                    keyed = true;
                } else {
                    off = true;
                }
            }
        }
        while let Ok(msg) = audio.try_recv() {
            if let MessageType::AudioOutput {
                samples,
                flush_first,
                ..
            } = msg.message_type
            {
                if !samples.is_empty() {
                    h.coordinator
                        .abort_current_tx
                        .store(true, Ordering::Release);
                } else {
                    flushed |= flush_first;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(keyed && off && flushed);
    let mut warned = false;
    let warning_deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < warning_deadline && !warned {
        warned = h.tui_rx.try_iter().any(|msg| {
            matches!(msg.message_type,
            MessageType::DiagnosticEvent { target: "tx.drive", text, .. }
            if text.contains("operator halt"))
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(warned);
    assert_eq!(
        h.coordinator.tx_drive.snapshot_for_band(Some(band)).db,
        before
    );
}

#[tokio::test]
async fn calibration_aborts_if_audio_stalls_mid_run() {
    let h = station().await;
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    let before = h.coordinator.tx_drive.snapshot_for_band(Some(band)).db;
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut keyed = false;
    let mut off = false;
    while Instant::now() < deadline && !off {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = msg.message_type {
                if state {
                    keyed = true;
                } else {
                    off = true;
                }
            }
        }
        while let Ok(msg) = audio.try_recv() {
            if let MessageType::AudioOutput { samples, .. } = msg.message_type {
                if !samples.is_empty() {
                    h.coordinator
                        .audio_output_alive
                        .store(false, Ordering::Release);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(keyed && off);
    assert_eq!(
        h.coordinator.tx_drive.snapshot_for_band(Some(band)).db,
        before
    );
}

#[tokio::test]
async fn calibration_does_not_save_if_audio_segment_is_dropped() {
    let h = station().await;
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    let before = h.coordinator.tx_drive.snapshot_for_band(Some(band)).db;
    let _audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    // Keep the receiver attached but undrained so the calibration's first
    // AudioOutput is dropped by the bounded bus route.
    let mut full = false;
    for _ in 0..20_000 {
        let queued = h
            .coordinator
            .message_bus
            .send_message_checked(ComponentMessage::new(
                ComponentId::Tui,
                ComponentId::Audio,
                MessageType::AudioOutput {
                    samples: Vec::new(),
                    sample_rate: 48_000,
                    flush_first: false,
                    playback_started: None,
                    vox_generation: None,
                },
                Instant::now(),
            ))
            .await
            .unwrap();
        if !queued {
            full = true;
            break;
        }
    }
    assert!(full, "Audio route did not fill");
    request(&h).await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut keyed = false;
    let mut off = false;
    while Instant::now() < deadline && !off {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = msg.message_type {
                if state {
                    keyed = true;
                } else {
                    off = true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(keyed && off);
    assert_eq!(
        h.coordinator.tx_drive.snapshot_for_band(Some(band)).db,
        before
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut warned = false;
    while Instant::now() < deadline && !warned {
        warned = h.tui_rx.try_iter().any(|msg| {
            matches!(msg.message_type,
            MessageType::DiagnosticEvent { target: "tx.drive", text, .. }
            if text.contains("audio output dropped"))
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(warned);
}

/// PAN-644 (AC10): a drive calibration interrupted by a host suspend
/// unkeys within 1 s of the wake, takes one acknowledged stop flush after
/// the unkey (the normal empty-buffer teardown is bypassed), emits no
/// further carrier, keeps the band's previous drive value and reports the
/// exact suspend diagnostic. The ALC readings stay fresh throughout, so
/// the run cannot end through the missing-meter abort: only the suspend
/// stops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspended_calibration_discards_tone_and_saves_nothing() {
    assert_calibration_abandoned(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_during_calibration_teardown_discards_result() {
    assert_calibration_abandoned(true).await;
}

async fn assert_calibration_abandoned(suspend_at_teardown: bool) {
    let base = pancetta_agent::arm::ArmTime::now();
    let suspend_ms = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let started = Instant::now();
    let clock = {
        let suspend_ms = suspend_ms.clone();
        let started = started;
        let base = base;
        std::sync::Arc::new(move || {
            let awake_ms = started.elapsed().as_millis() as i64;
            let suspend = suspend_ms.load(Ordering::SeqCst);
            pancetta_agent::arm::ArmTime {
                unix_ms: base.unix_ms + awake_ms,
                monotonic: base.monotonic + Duration::from_millis(awake_ms as u64),
                suspend_aware_ms: base.suspend_aware_ms + awake_ms + suspend,
            }
        })
    };
    let mut config = Config::default();
    config.audio.auto_drive.enabled = true;
    config.audio.levels.output_gain_ceiling_db = 5.0;
    let h = super::worker_gate_tests::worker_harness_with_clock(
        config,
        |coordinator| {
            coordinator
                .operating_frequency_hz
                .store(14_074_000, Ordering::Release);
        },
        clock,
    )
    .await;
    *h.coordinator
        .message_bus
        .tx_meter_capability
        .lock()
        .unwrap() = Some(TxMeterCapability {
        alc: true,
        forward_power: false,
        alc_limit: None,
    });
    let audio = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1;
    request(&h).await;

    let mut carriers = 0usize;
    let mut empty_buffer_flushes = 0usize;
    let mut ptt_off_id = None;
    let mut flush_id = None;
    let mut wake_at = None;
    let mut off_at = None;
    let mut hold = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && (ptt_off_id.is_none() || flush_id.is_none()) {
        while let Ok(msg) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state: false }) =
                msg.message_type
            {
                assert!(ptt_off_id.replace(msg.id).is_none(), "one PTT-off");
                off_at = Some(Instant::now());
            }
        }
        while let Ok(msg) = audio.try_recv() {
            match msg.message_type {
                MessageType::AudioOutput {
                    samples,
                    sample_rate,
                    ..
                } => {
                    if samples.is_empty() {
                        empty_buffer_flushes += 1;
                        continue;
                    }
                    carriers += 1;
                    let _ = sample_rate;
                    // For teardown, a reading at the floor above the onset
                    // ends the first segment with a result ready to save.
                    let alc = if suspend_at_teardown { 1.0 } else { 0.01 };
                    let sink = h
                        .coordinator
                        .message_bus
                        .active_drive_calibration
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap();
                    sink.ticks
                        .lock()
                        .unwrap()
                        .push((Instant::now() + Duration::from_millis(200), Some(alc)));
                    if suspend_at_teardown {
                        hold = Some(h.coordinator.message_bus.hold_channel_table().await);
                    }
                }
                MessageType::AudioFlush { ack, .. } => {
                    assert!(flush_id.replace(msg.id).is_none(), "one stop flush");
                    ack.complete(true);
                }
                _ => {}
            }
        }
        let finished_measuring = h
            .coordinator
            .message_bus
            .active_drive_calibration
            .lock()
            .unwrap()
            .is_none();
        if wake_at.is_none() && carriers >= 1 && (!suspend_at_teardown || finished_measuring) {
            wake_at = Some(Instant::now());
            suspend_ms.store(60_000, Ordering::SeqCst);
            drop(hold.take());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let wake_at = wake_at.expect("one carrier segment played before the suspend");
    let ptt_off_id = ptt_off_id.expect("the suspended calibration unkeys");
    assert!(
        off_at.unwrap().duration_since(wake_at) < Duration::from_secs(1),
        "unkeyed {:?} after the wake, not within 1 s",
        off_at.unwrap().duration_since(wake_at)
    );
    let flush_id = flush_id.expect("the suspend path issues one stop flush");
    assert!(
        ptt_off_id < flush_id,
        "PTT-off (id {ptt_off_id}) precedes the stop flush (id {flush_id})"
    );
    assert_eq!(carriers, 1, "no further carrier after the wake");
    assert_eq!(
        empty_buffer_flushes, 0,
        "the normal empty-buffer teardown flush is bypassed"
    );
    // The band keeps its previous drive value: nothing was saved.
    let band = pancetta_core::Band::from_frequency(14_074_000).unwrap();
    assert_eq!(
        h.coordinator.tx_drive.snapshot_for_band(Some(band)).db,
        -6.0,
        "the interrupted calibration saves nothing"
    );
    let mut diagnostics = Vec::new();
    let report_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < report_deadline {
        diagnostics.extend(h.tui_rx.try_iter());
        if diagnostics.iter().any(|msg| {
            matches!(&msg.message_type,
                MessageType::DiagnosticEvent { text, .. }
                if text == "Drive calibration stopped — host suspended; nothing saved")
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        diagnostics.iter().any(|msg| matches!(&msg.message_type,
            MessageType::DiagnosticEvent { text, .. }
            if text == "Drive calibration stopped — host suspended; nothing saved")),
        "the exact suspend diagnostic: {:?}",
        diagnostics
            .iter()
            .filter_map(|m| match &m.message_type {
                MessageType::DiagnosticEvent { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    );
    assert!(h
        .coordinator
        .message_bus
        .active_drive_calibration
        .lock()
        .unwrap()
        .is_none());
}
