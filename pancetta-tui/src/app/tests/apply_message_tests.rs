// PAN-571: `App::apply_message` is the coordinator-message handler moved out
// of `TuiRunner::handle_message`, shared by the full-screen TUI and the plain
// front end. It updates App state only and never writes to the terminal.
use super::tests::{fixture_app, fixture_view};
use super::*;
use crate::tui_runner::TuiMessage;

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
        ladder_labels: vec!["Grid".into(), "Rpt".into()],
        ladder_ours: vec![true, false],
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
async fn apply_message_updates_the_app_like_the_runner() {
    let mut app = fixture_app().await;
    assert!(app.decoded_messages.is_empty());
    assert_eq!(app.tx_policy, pancetta_core::TxPolicy::Full);
    assert!(app.active_qsos.is_empty());

    app.apply_message(TuiMessage::DecodedMessage(fixture_view("DL1ABC", -7)))
        .await;
    assert_eq!(app.decoded_messages.len(), 1);
    assert_eq!(
        app.decoded_messages.back().unwrap().call_sign.as_deref(),
        Some("DL1ABC")
    );

    app.apply_message(TuiMessage::TxPolicyUpdate {
        policy: pancetta_core::TxPolicy::Disabled,
    })
    .await;
    assert_eq!(app.tx_policy, pancetta_core::TxPolicy::Disabled);

    app.apply_message(TuiMessage::ActiveQsosUpdate {
        qsos: vec![banner("DL1ABC")],
        pending_calls: vec![],
    })
    .await;
    assert_eq!(app.active_qsos.len(), 1);
    assert_eq!(app.active_qsos[0].their_callsign, "DL1ABC");

    // The bell is the runner's job: applying it changes nothing here.
    app.apply_message(TuiMessage::AlertBell).await;
    assert_eq!(app.decoded_messages.len(), 1);
    assert_eq!(app.active_qsos.len(), 1);
}

#[test]
fn app_message_handler_never_writes_to_stdout() {
    let source = include_str!("../apply_message.rs");
    assert!(
        !source.contains("stdout"),
        "App::apply_message must not touch stdout; the TUI runner owns the bell"
    );
    assert!(
        !source.contains("\\x07"),
        "App::apply_message must not write BEL; the TUI runner owns the bell"
    );
}
