//! PAN-532: applying a confirmed mode-switch retune to the title dial.

<<<<<<< HEAD
use super::key_tests::make_runner;
=======
use super::key_tests::{key, make_runner};
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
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
<<<<<<< HEAD
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
=======
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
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
<<<<<<< HEAD
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
=======
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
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
<<<<<<< HEAD
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
=======
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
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
<<<<<<< HEAD
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
=======
    let dial_seq = app.read().await.dial_command_seq();
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
        dial_seq,
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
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
<<<<<<< HEAD
=======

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
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
