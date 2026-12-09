//! PAN-532: applying a confirmed mode-switch retune to the title dial.

use super::key_tests::{key, make_runner};
use super::*;

/// PAN-532: a confirmed mode-switch retune moves the title dial on the
/// same band; a confirmation for another mode or a band the operator has
/// since left is ignored.
#[tokio::test]
async fn mode_dial_confirmation_moves_the_title_dial() {
    let (mut r, _cmd_rx, app) = make_runner().await;
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_080_000,
    })
    .await
    .unwrap();
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.080).abs() < 1e-9);

    // Stale: confirmed for FT4, FT8 is shown.
    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT4".to_string(),
        from_hz: 14_080_000,
        dial_hz: 14_074_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.080).abs() < 1e-9);

    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT8".to_string(),
        from_hz: 14_080_000,
        dial_hz: 14_074_000,
    })
    .await
    .unwrap();
    {
        let app = app.read().await;
        assert!((app.station_info.operating_frequency - 14.074).abs() < 1e-9);
        assert_eq!(app.radio_frequency, Some(14.074));
    }

    // A Shift+F tune since the switch wins over a late confirmation.
    app.write().await.apply_manual_qsy(14_085_000);
    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT8".to_string(),
        from_hz: 14_080_000,
        dial_hz: 14_074_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.085).abs() < 1e-9);
}

/// PAN-532 (validate F1): a same-band front-panel tune moves only the
/// readback, so the title can differ from the pre-retune dial. The rig's
/// confirmation still moves the title when no operator dial command came
/// after the switch.
#[tokio::test]
async fn confirmation_after_a_front_panel_tune_moves_the_title() {
    let (mut r, _cmd_rx, app) = make_runner().await;
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_085_000,
    })
    .await
    .unwrap();
    // Front-panel tune to the FT4 standard dial on the same band.
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_080_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.085).abs() < 1e-9);
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
    })
    .await
    .unwrap();
    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT8".to_string(),
        from_hz: 14_080_000,
        dial_hz: 14_074_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.074).abs() < 1e-9);

    // A hand-tuned dial left alone (`from == to`) is shown as read, so a
    // front-panel tune before the switch does not leave a stale title.
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_085_000,
    })
    .await
    .unwrap();
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
    })
    .await
    .unwrap();
    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT8".to_string(),
        from_hz: 14_085_000,
        dial_hz: 14_085_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.085).abs() < 1e-9);

    // Never across bands.
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
    })
    .await
    .unwrap();
    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT8".to_string(),
        from_hz: 7_074_000,
        dial_hz: 7_074_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.085).abs() < 1e-9);
}

/// Codex review on PR 839: a Shift+F issued after Shift+M but handled before
/// the mode echo still wins over the switch's retune confirmation, because
/// the echo carries the dial-command count from when Shift+M was pressed.
#[tokio::test]
async fn shift_f_before_the_mode_echo_wins_over_the_retune() {
    let (mut r, cmd_rx, app) = make_runner().await;
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_080_000,
    })
    .await
    .unwrap();
    r.handle_key_event(key('M')).await.unwrap();
    let Ok(TuiCommand::CycleOperatingMode { dial_seq }) = cmd_rx.try_recv() else {
        panic!("Shift+M must emit CycleOperatingMode");
    };
    // Same-band Shift+F before the coordinator's FT8 echo is handled.
    app.write().await.apply_manual_qsy(14_085_000);
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
    })
    .await
    .unwrap();
    r.handle_message(TuiMessage::ModeDialConfirmed {
        mode: "FT8".to_string(),
        from_hz: 14_080_000,
        dial_hz: 14_074_000,
    })
    .await
    .unwrap();
    assert!((app.read().await.station_info.operating_frequency - 14.085).abs() < 1e-9);
}

/// Self-review: a confirmed retune is not an operator dial command, so two
/// quick Shift+M presses each keep their own retune confirmation.
#[tokio::test]
async fn back_to_back_mode_switches_each_apply_their_retune() {
    let (mut r, cmd_rx, app) = make_runner().await;
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_074_000,
    })
    .await
    .unwrap();
    r.handle_key_event(key('M')).await.unwrap();
    r.handle_key_event(key('M')).await.unwrap();
    let seqs: Vec<u64> = cmd_rx
        .try_iter()
        .filter_map(|c| match c {
            TuiCommand::CycleOperatingMode { dial_seq } => Some(dial_seq),
            _ => None,
        })
        .collect();
    let [first, second] = seqs[..] else {
        panic!("two CycleOperatingMode commands, got {seqs:?}");
    };
    for (mode, dial_seq, from_hz, dial_hz) in [
        ("FT4", first, 14_074_000, 14_080_000),
        ("FT8", second, 14_080_000, 14_074_000),
    ] {
        r.handle_message(TuiMessage::ModeUpdate {
            mode: mode.to_string(),
            dial_seq,
        })
        .await
        .unwrap();
        r.handle_message(TuiMessage::ModeDialConfirmed {
            mode: mode.to_string(),
            from_hz,
            dial_hz,
        })
        .await
        .unwrap();
        let shown = app.read().await.station_info.operating_frequency;
        assert!(
            (shown - dial_hz as f64 / 1e6).abs() < 1e-9,
            "{mode}: {shown}"
        );
    }
}

async fn title_contains(app: &Arc<RwLock<App>>, expected: &str) {
    let app = app.read().await;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &app).unwrap())
        .unwrap();
    let row: String = (0..160)
        .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
        .collect();
    assert!(row.contains(expected), "title was: {row}");
}

async fn manual_tune(r: &mut TuiRunner, mhz: &str) {
    r.handle_key_event(key_tests::key_shift('F')).await.unwrap();
    for c in mhz.chars() {
        r.handle_key_event(key(c)).await.unwrap();
    }
    r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
}

/// PAN-548: the `dial_seq` of each `CycleOperatingMode` queued so far, in
/// send order. The coordinator relay echoes it back in that switch's
/// `ModeUpdate`.
fn sent_mode_seqs(cmd_rx: &crossbeam_channel::Receiver<TuiCommand>) -> Vec<u64> {
    cmd_rx
        .try_iter()
        .filter_map(|c| match c {
            TuiCommand::CycleOperatingMode { dial_seq } => Some(dial_seq),
            _ => None,
        })
        .collect()
}

fn mode_update(mode: &str, dial_seq: u64) -> TuiMessage {
    TuiMessage::ModeUpdate {
        mode: mode.to_string(),
        dial_seq,
    }
}

fn confirmation(mode: &str, from_hz: u64, dial_hz: u64) -> TuiMessage {
    TuiMessage::ModeDialConfirmed {
        mode: mode.to_string(),
        from_hz,
        dial_hz,
    }
}

/// PAN-548 AC1: a Shift+F tune submitted through the key handler after
/// Shift+M, but before the FT8 echo, keeps its dial in the rendered title.
#[tokio::test]
async fn manual_dial_before_mode_echo_wins() {
    let (mut r, cmd_rx, app) = make_runner().await;
    app.write().await.station_info.mode = "FT4".into();
    r.handle_message(TuiMessage::FrequencyUpdate {
        vfo: 0,
        frequency: 14_080_000,
    })
    .await
    .unwrap();
    app.write().await.apply_manual_qsy(14_080_000);
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    manual_tune(&mut r, "14.085").await;
    let [seq] = sent_mode_seqs(&cmd_rx)[..] else {
        panic!("Shift+M must emit one CycleOperatingMode");
    };
    r.handle_message(mode_update("FT8", seq)).await.unwrap();
    r.handle_message(confirmation("FT8", 14_080_000, 14_074_000))
        .await
        .unwrap();
    title_contains(&app, "14.085 MHz 20M | FT8").await;
}

/// PAN-548 AC2: two outstanding switches followed by a manual tune keep the
/// manual dial when both echoes and confirmations arrive.
#[tokio::test]
async fn queued_mode_switches_preserve_newer_manual_dial() {
    let (mut r, cmd_rx, app) = make_runner().await;
    app.write().await.station_info.mode = "FT4".into();
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    manual_tune(&mut r, "14.085").await;
    let [first, second] = sent_mode_seqs(&cmd_rx)[..] else {
        panic!("two Shift+M presses must emit two CycleOperatingMode");
    };
    r.handle_message(mode_update("FT8", first)).await.unwrap();
    r.handle_message(confirmation("FT8", 14_080_000, 14_074_000))
        .await
        .unwrap();
    r.handle_message(mode_update("FT4", second)).await.unwrap();
    r.handle_message(confirmation("FT4", 14_074_000, 14_080_000))
        .await
        .unwrap();
    title_contains(&app, "14.085 MHz 20M | FT4").await;
}

/// PAN-548 AC3: a refused switch gets a `"Mode"` status and no
/// `ModeUpdate`, so its keypress-time `dial_seq` is never echoed. The next
/// accepted switch's echo carries its own `dial_seq`, taken after the
/// manual tune, and shows its confirmed dial. The status messages only
/// replay the relay's reply order; the TUI does not act on them here.
#[tokio::test]
async fn refused_switch_does_not_claim_the_next_echo() {
    let (mut r, cmd_rx, app) = make_runner().await;
    app.write().await.station_info.mode = "FT4".into();
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    manual_tune(&mut r, "14.080").await;
    r.handle_message(TuiMessage::StatusUpdate {
        component: "Hamlib".into(),
        status: "ready".into(),
        level: pancetta_core::DiagnosticLevel::Info,
    })
    .await
    .unwrap();
    r.handle_message(TuiMessage::StatusUpdate {
        component: "Mode".into(),
        status: "can't switch mode: 1 QSO(s) active".into(),
        level: pancetta_core::DiagnosticLevel::Warn,
    })
    .await
    .unwrap();
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    let [_refused, accepted] = sent_mode_seqs(&cmd_rx)[..] else {
        panic!("two Shift+M presses must emit two CycleOperatingMode");
    };
    r.handle_message(mode_update("FT8", accepted))
        .await
        .unwrap();
    r.handle_message(confirmation("FT8", 14_080_000, 14_074_000))
        .await
        .unwrap();
    title_contains(&app, "14.074 MHz 20M | FT8").await;
}

/// PAN-548 AC4: applying one switch's confirmation does not count as a dial
/// command, so the next outstanding switch still shows its own retune.
#[tokio::test]
async fn confirmed_retune_does_not_supersede_next_switch() {
    let (mut r, cmd_rx, app) = make_runner().await;
    app.write().await.station_info.mode = "FT4".into();
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    r.handle_key_event(key_tests::key_shift('M')).await.unwrap();
    let [first, second] = sent_mode_seqs(&cmd_rx)[..] else {
        panic!("two Shift+M presses must emit two CycleOperatingMode");
    };
    r.handle_message(mode_update("FT8", first)).await.unwrap();
    r.handle_message(confirmation("FT8", 14_080_000, 14_074_000))
        .await
        .unwrap();
    title_contains(&app, "14.074 MHz 20M | FT8").await;
    r.handle_message(mode_update("FT4", second)).await.unwrap();
    r.handle_message(confirmation("FT4", 14_074_000, 14_080_000))
        .await
        .unwrap();
    title_contains(&app, "14.080 MHz 20M | FT4").await;
}
