// PAN-571: `App::space_outcome` is Space's command and status text as one
// value, shared by the TUI's Space key and the plain front end's `call N`.
use super::tests::{fixture_app, fixture_view, fixture_view_directed};
use super::*;
use crate::tui_runner::TuiCommand;
use pancetta_core::DiagnosticLevel;

fn banner(call: &str) -> ActiveQsoBanner {
    ActiveQsoBanner {
        their_callsign: call.into(),
        state: "Waiting Report".into(),
        started_at: UtcTimestamp::now(),
        frequency_hz: 1500.0,
        tx_parity: None,
        last_tx_text: None,
        last_tx_at: None,
        last_rx_text: None,
        last_rx_at: None,
        snr_rx: None,
        report_sent: None,
        report_received: None,
        exchange_count: 0,
        qso_id: format!("{call}-id"),
        initiated_by: "Manual".into(),
        ladder_labels: vec![],
        ladder_ours: vec![],
        ladder_index: 0,
        now_line: String::new(),
        next_line: String::new(),
        call_count: 0,
        max_calls: 0,
        watchdog_deadline: None,
        dx_last_activity: None,
        hound: false,
        pending_freq_drift_hz: None,
        pending_freq_drift_since: None,
    }
}

#[tokio::test]
async fn space_outcome_call_carries_call_station_and_calling_text() {
    let mut app = fixture_app().await;
    app.active_panel = ActivePanel::BandActivity;
    app.add_decoded_message(fixture_view("DL5XYZ", -3))
        .await
        .unwrap();
    app.band_activity_scroll = 0;

    let Some(SpaceAction::Call {
        callsign,
        frequency,
        dx_parity,
    }) = app.resolve_space_action()
    else {
        panic!("a pure CQer resolves to Call");
    };
    let outcome = app.space_outcome();
    let expected = TuiCommand::CallStation {
        callsign,
        frequency,
        dx_parity,
    };
    assert_eq!(
        format!("{:?}", outcome.command),
        format!("{:?}", Some(expected))
    );
    assert_eq!(outcome.status, "Calling DL5XYZ...");
    assert_eq!(outcome.level, DiagnosticLevel::Info);
}

#[tokio::test]
async fn space_outcome_reply_carries_respond_to_caller_and_replying_text() {
    let mut app = fixture_app().await;
    app.active_panel = ActivePanel::BandActivity;
    app.add_decoded_message(fixture_view_directed("DL5XYZ", -10))
        .await
        .unwrap();
    app.band_activity_scroll = 0;

    let Some(SpaceAction::Reply {
        callsign,
        frequency,
        dx_parity,
        step,
        snr,
    }) = app.resolve_space_action()
    else {
        panic!("a decode directed at us resolves to Reply");
    };
    let outcome = app.space_outcome();
    assert_eq!(
        outcome.status,
        format!("Replying {} to DL5XYZ", reply_step_label(step))
    );
    let expected = TuiCommand::RespondToCaller {
        callsign,
        frequency,
        dx_parity,
        step,
        snr,
    };
    assert_eq!(
        format!("{:?}", outcome.command),
        format!("{:?}", Some(expected))
    );
    assert_eq!(outcome.level, DiagnosticLevel::Info);
}

#[tokio::test]
async fn space_outcome_none_texts_match_the_tui() {
    // Engaged: the station already has a live QSO.
    let mut app = fixture_app().await;
    app.active_panel = ActivePanel::BandActivity;
    app.add_decoded_message(fixture_view("DL5XYZ", -3))
        .await
        .unwrap();
    app.band_activity_scroll = 0;
    app.active_qsos = vec![banner("DL5XYZ")];
    let outcome = app.space_outcome();
    assert!(outcome.command.is_none());
    assert_eq!(
        outcome.status,
        "DL5XYZ already has an active QSO \u{2014} cancel it first"
    );
    assert_eq!(outcome.level, DiagnosticLevel::Warn);

    // Nothing focused, but a caller's hash is unresolved.
    let mut app = fixture_app().await;
    let mut hashed = fixture_view_directed("DL5XYZ", -10);
    hashed.call_sign = Some("<...>".to_string());
    app.add_decoded_message(hashed).await.unwrap();
    app.active_panel = ActivePanel::TxPlacement;
    assert!(app.focused_callsign().is_none());
    let outcome = app.space_outcome();
    assert!(outcome.command.is_none());
    assert_eq!(outcome.status, "Callsign hash unresolved");
    assert_eq!(outcome.level, DiagnosticLevel::Warn);

    // Nothing selected at all.
    let mut app = fixture_app().await;
    app.active_panel = ActivePanel::BandActivity;
    let outcome = app.space_outcome();
    assert!(outcome.command.is_none());
    assert_eq!(outcome.status, "No station selected");
    assert_eq!(outcome.level, DiagnosticLevel::Warn);
}
