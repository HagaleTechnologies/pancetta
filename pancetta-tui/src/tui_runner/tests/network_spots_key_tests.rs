// PAN-590. `n` with DX Hunter focused shows or hides network-only rows for
// the session, says so in the status line, sends no command, and never
// leaves the cursor (and so Space) on a row it just hid.
use super::key_tests::{key, make_runner};
use super::*;
use crate::app::{ActivePanel, DecodedMessageView, SpaceAction};
use crate::tui_runner::CqdxSpotInfo;
use pancetta_core::time::UtcTimestamp;

/// A cqdx spot group for `call` on 20m FT8 that pancetta has not decoded.
fn net_spot(call: &str) -> CqdxSpotInfo {
    CqdxSpotInfo {
        dx_call: call.into(),
        band: "20m".into(),
        mode: "FT8".into(),
        frequency_hz: 14_075_210,
        grid: Some("FN42".into()),
        rarity_tier: "rare".into(),
        reporter_count: 4,
        best_snr: Some(-5),
        confidence: 0.9,
        first_seen: UtcTimestamp::now().as_second(),
        last_seen: UtcTimestamp::now().as_second(),
        is_notable: false,
        notable_type: None,
        entity_name: "United States".into(),
        needed: true,
        atno: true,
    }
}

/// A local decode of `call` on 20m at 1200 Hz.
fn heard(call: &str) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14.074,
        mode: "FT8".to_string(),
        snr: -12,
        delta_time: 0.1,
        delta_freq: 1200.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: format!("CQ {call} PM95"),
        distance: None,
        bearing: None,
        slot_parity: None,
        is_directed_at_us: false,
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

fn shown(app: &App) -> Vec<String> {
    let mut calls: Vec<String> = app
        .displayed_dx_stations()
        .iter()
        .map(|s| s.call_sign.clone())
        .collect();
    calls.sort();
    calls
}

#[tokio::test]
async fn n_in_dx_hunter_toggles_network_rows_and_says_so() {
    let (mut r, _rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.station_info.operating_frequency = 14.074;
        a.active_panel = ActivePanel::DxHunter;
        assert!(!a.show_network_spots, "default config: network spots off");
        a.add_decoded_message(heard("JA1XYZ")).await.unwrap();
        a.merge_spot_groups(&[net_spot("K1ABC")]);
        assert_eq!(shown(&a), vec!["JA1XYZ".to_string()]);
    }

    r.handle_key_event(key('n')).await.unwrap();
    {
        let a = app.read().await;
        assert!(a.show_network_spots);
        assert_eq!(shown(&a), vec!["JA1XYZ".to_string(), "K1ABC".to_string()]);
        assert_eq!(a.status_message(), "Network spots: on");
    }

    r.handle_key_event(key('n')).await.unwrap();
    let a = app.read().await;
    assert!(!a.show_network_spots);
    assert_eq!(shown(&a), vec!["JA1XYZ".to_string()]);
    assert_eq!(a.status_message(), "Network spots: off");
}

#[tokio::test]
async fn network_spots_key_sends_no_command() {
    let (mut r, rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.active_panel = ActivePanel::DxHunter;
        a.merge_spot_groups(&[net_spot("K1ABC")]);
    }
    r.handle_key_event(key('n')).await.unwrap();
    r.handle_key_event(key('n')).await.unwrap();
    assert!(
        rx.try_recv().is_err(),
        "the network-spots toggle is display only"
    );
}

#[tokio::test]
async fn hiding_moves_the_cursor_off_a_network_row() {
    let (mut r, _rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.station_info.operating_frequency = 14.074;
        a.active_panel = ActivePanel::DxHunter;
        a.show_network_spots = true;
        a.merge_spot_groups(&[net_spot("K1ABC")]);
        a.clamp_dx_hunter_selection();
        // Heard after the cursor pinned K1ABC, so the pin stays there.
        a.add_decoded_message(heard("JA1XYZ")).await.unwrap();
        assert_eq!(a.focused_callsign().as_deref(), Some("K1ABC"));
    }

    r.handle_key_event(key('n')).await.unwrap();
    {
        let a = app.read().await;
        assert!(!a.show_network_spots);
        assert_eq!(a.focused_callsign().as_deref(), Some("JA1XYZ"));
        match a.resolve_space_action() {
            Some(SpaceAction::Call { callsign, .. }) => assert_eq!(callsign, "JA1XYZ"),
            other => panic!("Space must target the visible heard row, got {other:?}"),
        }
    }

    // With only a network row, hiding it leaves nothing for Space to call.
    let (mut r, _rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.active_panel = ActivePanel::DxHunter;
        a.show_network_spots = true;
        a.merge_spot_groups(&[net_spot("K1ABC")]);
        a.clamp_dx_hunter_selection();
        assert_eq!(a.focused_callsign().as_deref(), Some("K1ABC"));
    }
    r.handle_key_event(key('n')).await.unwrap();
    let a = app.read().await;
    assert_eq!(a.focused_callsign(), None);
    assert_eq!(a.resolve_space_action(), None);
}
