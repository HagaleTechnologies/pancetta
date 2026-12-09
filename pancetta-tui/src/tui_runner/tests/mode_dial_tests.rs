//! PAN-532: applying a confirmed mode-switch retune to the title dial.

use super::key_tests::make_runner;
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
    r.handle_message(TuiMessage::ModeUpdate {
        mode: "FT8".to_string(),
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
