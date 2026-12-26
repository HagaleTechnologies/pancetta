// PAN-577. The station card's short-path heading.
use super::tests::{fixture_app, fixture_view, render_at, row};
use super::*;
use crate::app::ActivePanel;
use pancetta_core::gridsquare::grid_bearing;

/// A focused app whose only decode carries `call`'s grid, distance and
/// bearing, the way the relay fills them.
async fn card_app(
    call: &str,
    grid: Option<&str>,
    distance: Option<f64>,
    bearing: Option<f64>,
) -> App {
    let mut app = fixture_app().await;
    let mut view = fixture_view(call, -7);
    view.grid_square = grid.map(str::to_string);
    view.message = match grid {
        Some(g) => format!("CQ {call} {g}"),
        None => format!("CQ {call}"),
    };
    view.distance = distance;
    view.bearing = bearing;
    app.add_decoded_message(view).await.unwrap();
    app.active_panel = ActivePanel::DxHunter;
    app.clamp_dx_hunter_selection();
    app
}

/// AC1: the grid line shows the distance and a short-path heading in whole
/// degrees that matches `grid_bearing("EM10", "JO31")`.
#[tokio::test]
async fn known_grid_shows_distance_and_heading_at_120_columns() {
    let bearing = grid_bearing("EM10", "JO31").unwrap();
    assert_eq!(bearing.round(), 39.0);
    let app = card_app("DL1ABC", Some("JO31"), Some(8300.8), Some(bearing)).await;
    let grid_row = row(&render_at(&app, 120, 6), 3);
    assert!(
        grid_row.contains("JO31 8301 km 39\u{b0} \u{b7} CQ DL1ABC JO31 (-7)"),
        "{grid_row}"
    );
}

/// AC3: a station that has sent no grid shows no heading.
#[tokio::test]
async fn no_grid_shows_no_heading() {
    let app = card_app("ZL1ABC", None, None, None).await;
    let buf = render_at(&app, 120, 6);
    let grid_row = row(&buf, 3);
    assert!(
        grid_row.contains("---- --- \u{b7} CQ ZL1ABC (-7)"),
        "{grid_row}"
    );
    for y in 0..buf.area.height {
        assert!(!row(&buf, y).contains('\u{b0}'), "{}: {}", y, row(&buf, y));
    }
}

/// AC5: an 80-column terminal keeps the call, grid, distance and heading
/// fully visible, in full Hunt and Operate frames and on the card alone.
#[tokio::test]
async fn narrow_terminal_keeps_call_grid_distance_and_heading_visible() {
    for view in [
        crate::view::ActiveView::Hunt,
        crate::view::ActiveView::Operate,
    ] {
        let mut app = card_app("DL1ABC", Some("JO31"), Some(19999.0), Some(359.4)).await;
        app.active_view = view;
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| crate::tui_runner::draw_frame(f, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("DL1ABC \u{2014}")),
            "{view:?}: no call row in {}",
            rows.join("\n")
        );
        assert!(
            rows.iter().any(|r| r.contains("JO31 19999 km 359\u{b0}")),
            "{view:?}: no grid row in {}",
            rows.join("\n")
        );
    }
    // The card drawn alone at 80x6 shows the AC1 content rows.
    let app = card_app("DL1ABC", Some("JO31"), Some(8300.8), Some(38.8186)).await;
    let buf = render_at(&app, 80, 6);
    assert!(row(&buf, 1).contains("DL1ABC"));
    assert!(row(&buf, 3).contains("JO31 8301 km 39\u{b0}"));
}

/// AC6: a bearing that rounds to 360 shows as `0°`, never `360°`.
#[tokio::test]
async fn heading_that_rounds_to_360_shows_zero() {
    let app = card_app("W0ABC", Some("EN10"), Some(1107.2), Some(359.8163)).await;
    let grid_row = row(&render_at(&app, 120, 6), 3);
    assert!(
        grid_row.contains("EN10 1107 km 0\u{b0} \u{b7} "),
        "{grid_row}"
    );
    assert!(!grid_row.contains("360\u{b0}"), "{grid_row}");
}
