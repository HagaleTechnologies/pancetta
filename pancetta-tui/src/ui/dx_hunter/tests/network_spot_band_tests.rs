// PAN-562. A cqdx.io network spot on another band than the dial shows its
// band in DX Hunter's Band column (PAN-345), at 120 columns and at 80.
use super::*;
use crate::tui_runner::CqdxSpotInfo;
use pancetta_core::time::UtcTimestamp;
use ratatui::buffer::Buffer;

/// One cqdx spot group for ZL1ABC on 15m (21075210 Hz).
fn zl1abc_spot_on_15m() -> CqdxSpotInfo {
    CqdxSpotInfo {
        dx_call: "ZL1ABC".into(),
        band: "15m".into(),
        mode: "FT8".into(),
        frequency_hz: 21_075_210,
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

/// Dial on 20m, DX Hunter not focused (no selection highlight), and the
/// 15m spot merged.
async fn app_with_spot_on_another_band() -> App {
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    app.show_network_spots = true;
    app.station_info.operating_frequency = 14.074;
    app.active_panel = ActivePanel::Callers;
    app.merge_spot_groups(&[zl1abc_spot_on_15m()]);
    app
}

fn lines(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// Buffer lines containing `call`.
fn row_with(buf: &Buffer, call: &str) -> Vec<String> {
    lines(buf)
        .into_iter()
        .filter(|line| line.contains(call))
        .collect()
}

/// `text` holds each of `parts`, in order.
fn in_order(text: &str, parts: &[&str]) -> bool {
    let mut rest = text;
    for part in parts {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    true
}

fn draw_full(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app).unwrap()).unwrap();
    terminal.backend().buffer().clone()
}

#[tokio::test]
async fn cqdx_spot_on_another_band_shows_its_band_at_120_columns() {
    let app = app_with_spot_on_another_band().await;

    // DX Hunter panel alone, 120 wide: every column, including Src.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 6)).unwrap();
    terminal
        .draw(|f| render_dx_hunter(f, f.area(), &app).unwrap())
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    let rows = row_with(&buf, "ZL1ABC");
    assert_eq!(rows.len(), 1, "one ZL1ABC row: {rows:#?}");
    assert!(
        in_order(&rows[0], &["NET", "ZL1ABC", "15m"]),
        "network row shows NET, the call, then its band: {}",
        rows[0]
    );

    // The whole UI at 120x30.
    let buf = draw_full(&app, 120, 30);
    let rows = row_with(&buf, "ZL1ABC");
    assert!(
        rows.iter().any(|row| in_order(row, &["ZL1ABC", "15m"])),
        "a ZL1ABC row shows 15m after the call: {rows:#?}"
    );
}

#[tokio::test]
async fn cqdx_spot_row_stays_readable_at_80_columns() {
    let app = app_with_spot_on_another_band().await;

    let buf = draw_full(&app, 80, 30);
    let rows = row_with(&buf, "ZL1ABC");
    assert!(
        rows.iter()
            .any(|row| in_order(row, &["ZL1ABC", "15m", "New Zealand"])),
        "at 80 columns a ZL1ABC row shows the call, 15m and New Zealand, unclipped: {rows:#?}"
    );
}
