// PAN-590. DX Hunter hides rows for stations only the network (cqdx.io or the
// DX cluster) reported until network spots are on. Hidden rows keep their
// network data, heard rows stay visible and callable, and a cluster spot no
// longer replaces a heard row.
use super::*;
use crate::tui_runner::CqdxSpotInfo;
use pancetta_core::time::UtcTimestamp;

/// One cqdx spot group for K1ABC on 20m FT8, a needed ATNO "rare" station.
fn k1abc_spot() -> CqdxSpotInfo {
    CqdxSpotInfo {
        dx_call: "K1ABC".into(),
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

/// A local decode of K1ABC on 20m: SNR -12, audio offset 1450 Hz.
fn k1abc_heard() -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14.074,
        mode: "FT8".to_string(),
        snr: -12,
        delta_time: 0.1,
        delta_freq: 1450.0,
        call_sign: Some("K1ABC".to_string()),
        grid_square: None,
        message: "CQ K1ABC FN42".to_string(),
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

/// A DX cluster spot for `call` at 14.074 MHz.
fn cluster_spot(app: &mut App, call: &str) {
    app.add_dx_spot(
        call.to_string(),
        14_074_000.0,
        Some(pancetta_core::Band::Band20m),
        "FT8".to_string(),
        0,
        false,
        true,
        false,
        false,
    );
}

async fn app_with(show_network_spots: Option<bool>) -> App {
    let mut config = crate::config::Config::default();
    if let Some(on) = show_network_spots {
        config.ui.dx_hunter.show_network_spots = on;
    }
    let mut app = App::new(config, None).await.unwrap();
    app.station_info.operating_frequency = 14.074;
    app.active_panel = ActivePanel::DxHunter;
    app
}

fn displayed_calls(app: &App) -> Vec<String> {
    app.displayed_dx_stations()
        .iter()
        .map(|s| s.call_sign.clone())
        .collect()
}

fn rendered_lines(app: &App) -> Vec<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 8)).unwrap();
    terminal
        .draw(|f| crate::ui::dx_hunter::render_dx_hunter(f, f.area(), app).unwrap())
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

#[tokio::test]
async fn fresh_config_hides_a_network_only_row_but_keeps_its_data() {
    let mut app = app_with(None).await;
    assert!(
        !app.show_network_spots,
        "no [ui.dx_hunter] setting means network spots are off"
    );
    app.merge_spot_groups(&[k1abc_spot()]);

    assert!(
        !displayed_calls(&app).contains(&"K1ABC".to_string()),
        "a network-only row is not displayed"
    );
    let lines = rendered_lines(&app);
    assert!(
        !lines.iter().any(|l| l.contains("K1ABC")),
        "no K1ABC row on the panel: {lines:#?}"
    );

    // The row is still held and enriched by cqdx.io.
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.source, SpotSource::Network);
    assert_eq!(row.rarity_tier.as_deref(), Some("rare"));
    assert_eq!(row.reporter_count, Some(4));
    assert!(row.needed && row.atno, "cqdx needs are kept");
    assert_eq!(app.focused_callsign(), None);
    assert_eq!(app.resolve_space_action(), None);
}

#[tokio::test]
async fn config_on_shows_a_net_row_with_its_band() {
    let mut app = app_with(Some(true)).await;
    assert!(app.show_network_spots, "the config seeds the App");
    app.merge_spot_groups(&[k1abc_spot()]);

    assert_eq!(displayed_calls(&app), vec!["K1ABC".to_string()]);
    let lines = rendered_lines(&app);
    let row = lines
        .iter()
        .find(|l| l.contains("K1ABC"))
        .unwrap_or_else(|| panic!("no K1ABC row: {lines:#?}"));
    assert!(row.contains("NET"), "network-only row shows NET: {row}");
    assert!(
        row.contains("20m"),
        "network-only row shows its band: {row}"
    );
}

#[tokio::test]
async fn cluster_spot_keeps_a_heard_row_visible_and_callable() {
    let mut app = app_with(None).await;
    app.add_decoded_message(k1abc_heard()).await.unwrap();
    cluster_spot(&mut app, "K1ABC");

    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.snr, -12, "SNR kept");
    assert_eq!(row.audio_offset_hz, Some(1450), "offset kept");
    assert_eq!(row.band, Some(pancetta_core::Band::Band20m), "band kept");
    assert_eq!(row.spot_rf_hz, Some(14_074_000), "spot RF recorded");
    assert_eq!(displayed_calls(&app), vec!["K1ABC".to_string()]);

    app.dx_hunter_scroll = 0;
    app.clamp_dx_hunter_selection();
    match app.resolve_space_action() {
        Some(SpaceAction::Call {
            callsign,
            frequency,
            ..
        }) => {
            assert_eq!(callsign, "K1ABC");
            assert_eq!(frequency, 1450, "Space calls at the heard offset");
        }
        other => panic!("expected a local Call at the heard offset, got {other:?}"),
    }
}

#[tokio::test]
async fn cluster_only_row_follows_the_network_spots_setting() {
    let mut app = app_with(None).await;
    cluster_spot(&mut app, "VK3CLU");
    assert!(
        app.dx_stations.contains_key("VK3CLU"),
        "the cluster row is held"
    );
    assert!(
        displayed_calls(&app).is_empty(),
        "an unheard cluster row is hidden by default"
    );

    assert!(app.toggle_network_spots(), "n turns network spots on");
    assert_eq!(displayed_calls(&app), vec!["VK3CLU".to_string()]);
    assert!(!app.toggle_network_spots(), "n again turns them off");
    assert!(displayed_calls(&app).is_empty());

    let mut app = app_with(Some(true)).await;
    cluster_spot(&mut app, "VK3CLU");
    assert_eq!(displayed_calls(&app), vec!["VK3CLU".to_string()]);
}

#[tokio::test]
async fn cluster_spot_replaces_a_heard_row_once_it_is_stale() {
    let mut app = app_with(None).await;
    app.add_decoded_message(k1abc_heard()).await.unwrap();
    let heard_at = app.dx_stations["K1ABC"].last_seen;

    // A fresh heard row keeps its decode time: the cluster never extends it.
    cluster_spot(&mut app, "K1ABC");
    assert_eq!(app.dx_stations["K1ABC"].last_seen, heard_at);

    // Once pancetta has not heard it for the staleness window, the next
    // cluster spot replaces it with a network-only row, hidden by default.
    app.dx_stations.get_mut("K1ABC").unwrap().last_seen =
        UtcTimestamp::now() - jiff::SignedDuration::from_secs(App::DX_HUNTER_STALE_SECS + 10);
    cluster_spot(&mut app, "K1ABC");
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.audio_offset_hz, None, "the stale heard offset is gone");
    assert!(displayed_calls(&app).is_empty());
    assert!(app.toggle_network_spots());
    assert_eq!(displayed_calls(&app), vec!["K1ABC".to_string()]);
}

/// Age K1ABC's last local decode past the staleness window, as if pancetta
/// stopped hearing it 10 minutes ago.
fn age_k1abc_decode(app: &mut App) {
    let old = UtcTimestamp::now() - jiff::SignedDuration::from_secs(600);
    let row = app.dx_stations.get_mut("K1ABC").unwrap();
    row.last_seen = old;
    row.local_rank.as_mut().unwrap().at = old;
}

#[tokio::test]
async fn cqdx_spot_never_keeps_a_stale_decode_listed_as_heard() {
    let mut app = app_with(None).await;
    app.add_decoded_message(k1abc_heard()).await.unwrap();
    age_k1abc_decode(&mut app);
    assert!(displayed_calls(&app).is_empty(), "the stale row ages out");

    // cqdx.io keeps spotting it, which moves `last_seen` forward.
    app.merge_spot_groups(&[k1abc_spot()]);
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.audio_offset_hz, Some(1450), "the old offset is held");
    assert!(
        displayed_calls(&app).is_empty(),
        "with network spots off, a network spot does not list a station \
         pancetta stopped hearing as heard"
    );
    app.dx_hunter_scroll = 0;
    app.clamp_dx_hunter_selection();
    assert!(
        !matches!(app.resolve_space_action(), Some(SpaceAction::Call { .. })),
        "Space does not call the stale offset"
    );

    // With network spots on it shows, as cqdx.io still reports it.
    assert!(app.toggle_network_spots());
    assert_eq!(displayed_calls(&app), vec!["K1ABC".to_string()]);
}

#[tokio::test]
async fn cluster_spot_replaces_a_stale_decode_that_cqdx_kept_fresh() {
    let mut app = app_with(None).await;
    app.add_decoded_message(k1abc_heard()).await.unwrap();
    age_k1abc_decode(&mut app);
    app.merge_spot_groups(&[k1abc_spot()]);

    // The cqdx spot moved `last_seen`, but pancetta last decoded K1ABC 10
    // minutes ago, so a cluster spot replaces the row as for any stale one.
    cluster_spot(&mut app, "K1ABC");
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.audio_offset_hz, None, "the stale heard offset is gone");
    assert!(displayed_calls(&app).is_empty());
}
