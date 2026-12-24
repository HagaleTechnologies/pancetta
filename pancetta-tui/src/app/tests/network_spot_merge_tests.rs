// PAN-562. A cqdx.io network spot never hides a locally heard row: the row
// keeps its SNR, audio offset and band, and Space still calls at the heard
// offset. A network-only row takes the PAN-287 spot call.
use super::*;
use crate::tui_runner::CqdxSpotInfo;
use pancetta_core::time::UtcTimestamp;
use ratatui::buffer::Buffer;

/// One cqdx spot group for ZL1ABC at `frequency_hz`.
fn zl1abc_spot(frequency_hz: u64) -> CqdxSpotInfo {
    CqdxSpotInfo {
        dx_call: "ZL1ABC".into(),
        band: "15m".into(),
        mode: "FT8".into(),
        frequency_hz,
        grid: Some("RF72".into()),
        rarity_tier: "rare".into(),
        reporter_count: 4,
        best_snr: Some(-5),
        confidence: 0.9,
        first_seen: UtcTimestamp::now().as_second(),
        last_seen: UtcTimestamp::now().as_second(),
        is_notable: false,
        notable_type: None,
        entity_name: "New Zealand".into(),
        needed: false,
        atno: false,
    }
}

/// A local decode of ZL1ABC on 20m: SNR -12, audio offset 1450 Hz.
fn zl1abc_heard() -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14.074,
        mode: "FT8".to_string(),
        snr: -12,
        delta_time: 0.1,
        delta_freq: 1450.0,
        call_sign: Some("ZL1ABC".to_string()),
        grid_square: None,
        message: "CQ ZL1ABC RF72".to_string(),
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

/// Dial on 20m, DX Hunter not focused.
async fn app_on_20m() -> App {
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    app.station_info.operating_frequency = 14.074;
    app.active_panel = ActivePanel::Callers;
    app
}

fn assert_local_row_kept(app: &App, after: &str) {
    let row = &app.dx_stations["ZL1ABC"];
    assert_eq!(row.snr, -12, "{after}: SNR");
    assert_eq!(row.audio_offset_hz, Some(1450), "{after}: audio offset");
    assert_eq!(
        row.band,
        Some(pancetta_core::Band::Band20m),
        "{after}: band"
    );
    assert_eq!(row.source, SpotSource::Both, "{after}: source");
}

fn row_with(buf: &Buffer, call: &str) -> String {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .find(|line| line.contains(call))
        .unwrap_or_else(|| panic!("no row for {call}"))
}

#[tokio::test]
async fn network_spot_keeps_a_local_rows_snr_and_offset() {
    let mut app = app_on_20m().await;
    // PAN-590: a heard row shows with network spots off (the default).
    assert!(!app.show_network_spots);
    app.add_decoded_message(zl1abc_heard()).await.unwrap();

    app.merge_spot_groups(&[zl1abc_spot(14_075_210)]);
    assert_local_row_kept(&app, "spot on the same band");
    app.merge_spot_groups(&[zl1abc_spot(21_075_210)]);
    assert_local_row_kept(&app, "spot on another band");

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 6)).unwrap();
    terminal
        .draw(|f| crate::ui::dx_hunter::render_dx_hunter(f, f.area(), &app).unwrap())
        .unwrap();
    let row = row_with(terminal.backend().buffer(), "ZL1ABC");
    assert!(row.contains("RX+N"), "merged row shows RX+N: {row}");
    assert!(row.contains("-12"), "merged row keeps the local SNR: {row}");
}

#[tokio::test]
async fn space_on_a_spotted_local_row_calls_at_the_heard_offset() {
    let mut app = app_on_20m().await;
    // PAN-590: a heard row stays callable with network spots off.
    assert!(!app.show_network_spots);
    app.add_decoded_message(zl1abc_heard()).await.unwrap();
    app.merge_spot_groups(&[zl1abc_spot(21_075_210)]);
    app.active_panel = ActivePanel::DxHunter;
    app.dx_hunter_scroll = 0;

    match app.resolve_space_action() {
        Some(SpaceAction::Call {
            callsign,
            frequency,
            ..
        }) => {
            assert_eq!(callsign, "ZL1ABC");
            assert_eq!(frequency, 1450);
        }
        other => panic!("expected a local Call at the heard offset, got {other:?}"),
    }
}

#[tokio::test]
async fn space_on_a_cqdx_row_uses_the_spot_call() {
    let mut app = app_on_20m().await;
    app.show_network_spots = true;
    app.merge_spot_groups(&[zl1abc_spot(21_075_210)]);
    app.active_panel = ActivePanel::DxHunter;
    app.dx_hunter_scroll = 0;

    assert_eq!(
        app.resolve_space_action(),
        Some(SpaceAction::CallSpot {
            callsign: "ZL1ABC".into(),
            band: "15M".into(),
            dial_hz: 21_074_000,
            audio_offset_hz: Some(1210),
        })
    );
}

#[tokio::test]
async fn network_only_row_follows_the_latest_spots_band() {
    let mut app = app_on_20m().await;
    app.show_network_spots = true;
    app.merge_spot_groups(&[zl1abc_spot(14_075_210)]);
    assert_eq!(
        app.dx_stations["ZL1ABC"].band,
        Some(pancetta_core::Band::Band20m)
    );

    // The DX moves to 15m: the Band column follows the band Space tunes to.
    app.merge_spot_groups(&[zl1abc_spot(21_075_210)]);
    let row = &app.dx_stations["ZL1ABC"];
    assert_eq!(row.source, SpotSource::Network);
    assert_eq!(row.band, Some(pancetta_core::Band::Band15m));
    assert_eq!(row.spot_rf_hz, Some(21_075_210));
    assert!((row.frequency - 21.07521).abs() < 1e-9, "{}", row.frequency);

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 6)).unwrap();
    terminal
        .draw(|f| crate::ui::dx_hunter::render_dx_hunter(f, f.area(), &app).unwrap())
        .unwrap();
    let row = row_with(terminal.backend().buffer(), "ZL1ABC");
    assert!(row.contains("15m"), "Band column shows 15m: {row}");
}
