// PAN-575: the LoTW recent-upload marker in Band Activity, DX Hunter and
// the station card — text, width-yielding and table updates.
use super::band_activity::render_band_activity;
use super::dx_hunter::render_dx_hunter;
use super::station_card::render_station_card;
use super::view_render_tests::{default_app, row_text};
use crate::app::{App, DecodedMessageView, DxStation, LotwRecentLookup, SpotSource};
use crate::theme::ThemeName;
use pancetta_core::time::UtcTimestamp;
use pancetta_core::Band;
use pancetta_dx::lotw_activity::{day_number, ActivityTable};
use ratatui::buffer::Buffer;
use ratatui::{backend::TestBackend, layout::Rect, Terminal};
use std::sync::{Arc, Mutex};

/// The fixed "today" every table date is measured against.
fn today() -> i32 {
    day_number(2026, 12, 27)
}

/// The shared invented fixture (same file pancetta-dx's tests parse).
const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/lotw-user-activity.csv"
));

/// An upload `days_ago` before the fixed today.
fn days_ago(days: i32) -> i32 {
    today() - days
}

/// Render a full date string for a day number.
fn date_of(day: i32) -> String {
    let (y, m, d) = pancetta_dx::lotw_activity::civil_from_day(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A one-row CSV for `call` uploaded `days` before today.
fn csv_row(call: &str, days: i32) -> String {
    format!("{call},{},12:00:00\n", date_of(days_ago(days)))
}

/// The lookup the coordinator builds: clone the latest table under a
/// short borrow, then judge with the 365-day limit.
fn shared_lookup(shared: &Arc<Mutex<Option<Arc<ActivityTable>>>>) -> LotwRecentLookup {
    let shared = Arc::clone(shared);
    Arc::new(move |call: &str| {
        let table = shared.lock().unwrap().clone();
        table.is_some_and(|t| t.is_recent(call, today(), 365))
    })
}

fn empty_shared() -> Arc<Mutex<Option<Arc<ActivityTable>>>> {
    Arc::new(Mutex::new(None))
}

fn lookup_for_csv(csv: &str) -> LotwRecentLookup {
    let shared = empty_shared();
    *shared.lock().unwrap() = Some(Arc::new(ActivityTable::parse(csv.as_bytes()).unwrap()));
    shared_lookup(&shared)
}

/// Render one panel into a buffer of `w`×`h`.
fn render(app: &App, w: u16, h: u16, draw: fn(&mut ratatui::Frame<'_>, Rect, &App)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, f.area(), app)).unwrap();
    term.backend().buffer().clone()
}

fn band_activity_buffer(app: &App, w: u16) -> Buffer {
    render(app, w, 20, |f, area, app| {
        render_band_activity(f, area, app).unwrap()
    })
}

fn dx_hunter_buffer(app: &App, w: u16) -> Buffer {
    render(app, w, 20, |f, area, app| {
        render_dx_hunter(f, area, app).unwrap()
    })
}

fn station_card_buffer(app: &App, w: u16) -> Buffer {
    render(app, w, 10, |f, area, app| {
        render_station_card(f, area, app).unwrap()
    })
}

fn any_row_contains(buf: &Buffer, needle: &str) -> bool {
    (0..buf.area.height).any(|y| row_text(buf, y).contains(needle))
}

/// A decode of `CQ DL1ABC JO31` through the standard ingestion path.
async fn app_with_cq(call: &str) -> App {
    let mut app = default_app().await;
    app.add_decoded_message(DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14_074_000.0,
        mode: "FT8".into(),
        snr: -7,
        delta_time: 0.5,
        delta_freq: 400.0,
        call_sign: Some(call.into()),
        grid_square: Some("JO31".into()),
        message: format!("CQ {call} JO31"),
        distance: Some(500.0),
        bearing: None,
        slot_parity: Some(pancetta_core::slot::SlotParity::Even),
        is_directed_at_us: false,
        worked_before: false,
        needed: false,
        atno: false,
        band_needed: false,
        priority_score: None,
        priority_factors: None,
        is_own_tx: false,
        external: false,
    })
    .await
    .unwrap();
    app
}

#[tokio::test]
async fn band_activity_marks_recent_upload() {
    // AC1: the fixture's DL1ABC uploaded 20 days before today.
    let mut app = app_with_cq("DL1ABC").await;
    app.lotw_lookup = Some(lookup_for_csv(FIXTURE));
    let buf = band_activity_buffer(&app, 100);
    assert!(
        any_row_contains(&buf, "DL1ABC L"),
        "expected the marker row"
    );
    assert!(any_row_contains(&buf, "CQ DL1ABC JO31"));
    // The marker reads without colour: it is plain cell text.
    let row = (0..buf.area.height)
        .map(|y| row_text(&buf, y))
        .find(|r| r.contains("DL1ABC L"))
        .unwrap();
    assert!(row.contains("DL1ABC L"));
}

#[tokio::test]
async fn band_activity_hides_old_upload() {
    // AC2: 800 days, limit 365.
    let mut app = app_with_cq("DL1ABC").await;
    app.lotw_lookup = Some(lookup_for_csv(&csv_row("DL1ABC", 800)));
    let buf = band_activity_buffer(&app, 100);
    assert!(any_row_contains(&buf, "DL1ABC"));
    assert!(
        !any_row_contains(&buf, "DL1ABC L"),
        "an 800-day upload must not be marked"
    );
    // No lookup at all: ordinary row.
    app.lotw_lookup = None;
    let buf = band_activity_buffer(&app, 100);
    assert!(!any_row_contains(&buf, "DL1ABC L"));
}

#[tokio::test]
async fn existing_rows_follow_table_updates() {
    // AC12: the row is ingested before the table loads; the marker appears
    // once the coordinator publishes, with no new decode.
    let mut app = app_with_cq("DL1ABC").await;
    let shared = empty_shared();
    app.lotw_lookup = Some(shared_lookup(&shared));
    let before = band_activity_buffer(&app, 100);
    assert!(any_row_contains(&before, "DL1ABC"));
    assert!(!any_row_contains(&before, "DL1ABC L"));
    *shared.lock().unwrap() = Some(Arc::new(ActivityTable::parse(FIXTURE.as_bytes()).unwrap()));
    let after = band_activity_buffer(&app, 100);
    assert!(any_row_contains(&after, "DL1ABC L"));
}

#[tokio::test]
async fn hunter_and_card_mark_matching_station() {
    // AC13: DX Hunter (including a spot-only row) and the card.
    let mut app = app_with_cq("DL1ABC").await;
    // A second station seen only as a network spot. PAN-590: DX Hunter
    // lists network-only rows with `show_network_spots`.
    app.show_network_spots = true;
    let mut spot_only = dx_station_template("DL2XYZ");
    spot_only.last_seen_network = Some(UtcTimestamp::now().as_second());
    app.dx_stations.insert("DL2XYZ".into(), spot_only);
    app.lotw_lookup = Some(lookup_for_csv(&format!(
        "{}{}",
        csv_row("DL1ABC", 20),
        csv_row("DL2XYZ", 20)
    )));

    for (name, theme) in [
        ("dark", crate::theme::Theme::for_name(ThemeName::Dark)),
        ("light", crate::theme::Theme::for_name(ThemeName::Light)),
        (
            "high-contrast",
            crate::theme::Theme::for_name(ThemeName::HighContrast),
        ),
    ] {
        app.theme = theme;
        let hunter = dx_hunter_buffer(&app, 100);
        assert!(
            any_row_contains(&hunter, "DL1ABC L"),
            "{name}: decoded row carries the marker"
        );
        assert!(
            any_row_contains(&hunter, "DL2XYZ L"),
            "{name}: spot-only row carries the marker"
        );
        // A selected row keeps the marker: focus DL Hunter on row 0.
        app.active_panel = crate::app::ActivePanel::DxHunter;
        app.dx_hunter_scroll = 0;
        let selected = dx_hunter_buffer(&app, 100);
        assert!(
            any_row_contains(&selected, " L"),
            "{name}: selected row keeps the marker"
        );
        app.active_panel = crate::app::ActivePanel::BandActivity;
    }

    // The card badges the focused match (Band Activity's cursor is on the
    // only decode, so that station is focused).
    app.active_panel = crate::app::ActivePanel::BandActivity;
    app.band_activity_scroll = 0;
    let card = station_card_buffer(&app, 40);
    assert!(any_row_contains(&card, "DL1ABC"));
    assert!(
        any_row_contains(&card, " LoTW"),
        "the card should carry the LoTW badge"
    );
    // The badge is a styled span in the first line's style chain.
    assert!(any_row_contains(&card, "new LoTW"));
}

#[tokio::test]
async fn markers_yield_to_existing_content_at_width_limit() {
    // AC13: the whole marker is omitted when it would clip.
    let lookup = lookup_for_csv(&csv_row("DL1ABCDX", 20));
    let mut app = app_with_cq("DL1ABCDX").await;
    app.lotw_lookup = Some(lookup.clone());

    // Band Activity with a full existing stack: a directed row carries
    // "→ " plus the need and band markers; with an 8-character call the
    // 12-cell budget is exhausted.
    if let Some(msg) = app.decoded_messages.back_mut() {
        msg.is_directed_at_us = true;
        msg.needed = true;
        msg.band_needed = true;
    }
    let buf = band_activity_buffer(&app, 100);
    assert!(any_row_contains(&buf, "DL1ABCDX"));
    assert!(
        !any_row_contains(&buf, "DL1ABCDX L"),
        "the marker must yield to the existing cell content"
    );

    // DX Hunter with a full prefix stack: ★ + ▲ + ◆ + the call.
    let mut app = app_with_cq("DL1ABCDX").await;
    app.lotw_lookup = Some(lookup);
    if let Some(station) = app.dx_stations.get_mut("DL1ABCDX") {
        station.is_notable = true;
        station.needed = true;
        station.band_needed = true;
        station.pinned = true;
    }
    let buf = dx_hunter_buffer(&app, 100);
    assert!(any_row_contains(&buf, "DL1ABCDX"));
    assert!(
        !any_row_contains(&buf, "DL1ABCDX L"),
        "the DX Hunter marker must yield to the existing cell content"
    );

    // The card omits the whole badge when the line would not fit: the
    // first line is 17 cells plus the 5-cell badge.
    let mut app = app_with_cq("DL1ABCDX").await;
    app.lotw_lookup = Some(lookup_for_csv(&csv_row("DL1ABCDX", 20)));
    app.active_panel = crate::app::ActivePanel::BandActivity;
    app.band_activity_scroll = 0;
    let narrow = station_card_buffer(&app, 22);
    assert!(any_row_contains(&narrow, "DL1ABCDX"));
    assert!(
        !any_row_contains(&narrow, " LoTW"),
        "the card badge must be omitted, not clipped"
    );
    let wide = station_card_buffer(&app, 26);
    assert!(any_row_contains(&wide, " LoTW"));
}

/// A minimal `DxStation` for a callsign (tests mutate selected fields).
fn dx_station_template(call: &str) -> DxStation {
    DxStation {
        call_sign: call.to_string(),
        grid_square: None,
        grid_origin: None,
        frequency: 14.074,
        band: Some(Band::Band20m),
        mode: "FT8".into(),
        last_seen: UtcTimestamp::now(),
        snr: 0,
        distance: None,
        bearing: None,
        worked_before: false,
        needed: false,
        atno: false,
        band_needed: false,
        priority_score: 0,
        local_rank: None,
        network_rank: None,
        source: SpotSource::Network,
        entity_name: None,
        offline_entity: None,
        rarity_tier: None,
        reporter_count: None,
        is_notable: false,
        notable_type: None,
        confidence: None,
        best_snr_network: None,
        last_seen_network: None,
        audio_offset_hz: None,
        slot_parity: None,
        spot_rf_hz: None,
        watchlisted: false,
        pinned: false,
    }
}
