use super::key_tests::make_runner;
use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn hash_caller(call: &str) -> crate::app::DecodedMessageView {
    crate::app::DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14_074_000.0,
        mode: "FT8".into(),
        snr: -15,
        delta_time: 0.0,
        delta_freq: 1234.0,
        call_sign: Some(call.into()),
        grid_square: None,
        message: format!("N0CALL {call} -15"),
        distance: None,
        bearing: None,
        slot_parity: Some(pancetta_core::slot::SlotParity::Even),
        is_directed_at_us: true,
        worked_before: false,
        needed: false,
        atno: false,
        band_needed: false,
        priority_score: None,
        priority_factors: None,
        is_own_tx: false,
        external: false,
    }
}

#[tokio::test]
async fn resolved_hash_reply_sends_plain_caller() {
    let (mut runner, rx, app) = make_runner().await;
    {
        let mut app = app.write().await;
        app.active_panel = crate::app::ActivePanel::Callers;
        app.decoded_messages.push_back(hash_caller("<VP2V/WE9G>"));
    }
    runner
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(
        matches!(rx.try_recv(), Ok(TuiCommand::RespondToCaller { callsign, frequency: 1234, dx_parity: Some(pancetta_core::slot::SlotParity::Even), snr: Some(-15.0), .. }) if callsign == "VP2V/WE9G")
    );
    {
        let mut app = app.write().await;
        app.active_panel = crate::app::ActivePanel::BandActivity;
        app.band_activity_scroll = 0;
        app.pin_band_activity_selection();
    }
    runner
        .handle_key_event(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(
        matches!(rx.try_recv(), Ok(TuiCommand::RespondToCaller { callsign, frequency: 1234, dx_parity: Some(pancetta_core::slot::SlotParity::Even), snr: Some(-15.0), .. }) if callsign == "VP2V/WE9G")
    );
}

#[tokio::test]
async fn unresolved_hash_actions_show_reason_and_send_no_command() {
    for hash in ["<...>", "<...1011>"] {
        let (mut runner, rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.active_panel = crate::app::ActivePanel::Callers;
            app.decoded_messages.push_back(hash_caller(hash));
        }
        runner
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        runner
            .handle_key_event(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.status_message(),
            "Callsign hash unresolved"
        );
        {
            let mut app = app.write().await;
            app.active_panel = crate::app::ActivePanel::BandActivity;
            app.band_activity_scroll = 0;
            app.pin_band_activity_selection();
        }
        runner
            .handle_key_event(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.status_message(),
            "Callsign hash unresolved"
        );
        assert!(rx.try_recv().is_err());
    }
}
