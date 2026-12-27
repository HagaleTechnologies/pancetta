// PAN-577. The relay's heading, end to end to the station card.
use super::*;
use crate::coordinator::pipeline::{DecodeOrigin, RelayedDecode};
use crate::priority_evaluator::CachedStationLookup;
use pancetta_core::gridsquare::{grid_bearing, grid_to_coordinates};

/// The relay's own conversion with our grid `home`, through
/// `relay_station_coords`.
fn view_from(home: &str, text: &str) -> pancetta_tui::DecodedMessageView {
    let lookup = CachedStationLookup::new();
    let scorer = pancetta_qso::PriorityScorer::new(
        pancetta_qso::priority::PriorityWeights::default(),
        Box::new(lookup.clone()),
    );
    let message = pancetta_ft8::DecodedMessage::from_ft8lib(text, 1302.0, -7.0, 0);
    let relayed = RelayedDecode {
        message,
        dial_hz: 14_074_000,
        origin: DecodeOrigin::Native,
    };
    let mut last_grids = RelayCache::default();
    let mut last_rank_inputs = RelayCache::default();
    decoded_view_for_relay(
        &relayed,
        &mut RelayDecodeCtx {
            last_grids: &mut last_grids,
            last_rank_inputs: &mut last_rank_inputs,
            station_coords: relay_station_coords(home),
            lookup: &lookup,
            scorer: &scorer,
            our_callsign: "K5ARH",
            protocol_mode: 0,
        },
    )
}

/// An app that ingested `view`, with the station focused for the card.
async fn app_with(view: pancetta_tui::DecodedMessageView) -> pancetta_tui::app::App {
    let mut app = pancetta_tui::app::App::new(pancetta_tui::Config::default(), None)
        .await
        .unwrap();
    app.add_decoded_message(view).await.unwrap();
    app.active_panel = pancetta_tui::app::ActivePanel::DxHunter;
    app.clamp_dx_hunter_selection();
    app
}

/// The station card rendered from `app` at `width` columns, rows joined.
fn card_text(app: &pancetta_tui::app::App, width: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 6)).unwrap();
    terminal
        .draw(|f| {
            pancetta_tui::ui::station_card::render_station_card(f, f.area(), app).unwrap();
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..6)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// AC2: EM10 to JO31 reaches the card as 8301 km at the same heading
/// `grid_bearing` gives, stored on the `DxStation` row too.
#[tokio::test]
async fn em10_to_jo31_heading_reaches_the_station_card() {
    let view = view_from("EM10", "CQ DL1ABC JO31");
    let core = grid_bearing("EM10", "JO31").unwrap();
    assert_eq!(core.round() as i64, 39);
    assert_eq!(view.bearing.map(|b| b.round() as i64), Some(39));
    assert_eq!(view.distance.map(|d| d.round() as i64), Some(8301));
    let app = app_with(view).await;
    assert_eq!(
        app.dx_stations["DL1ABC"].bearing.map(|b| b.round() as i64),
        Some(39)
    );
    let card = card_text(&app, 120);
    assert!(
        card.contains("JO31 8301 km 39\u{b0} \u{b7} CQ DL1ABC JO31"),
        "{card}"
    );
}

/// AC4: a gridless decode shows no heading anywhere on the card.
#[tokio::test]
async fn gridless_decode_reaches_the_card_without_a_heading() {
    let view = view_from("EM10", "CQ ZL1ABC");
    assert!(view.grid_square.is_none());
    assert!(view.distance.is_none());
    assert!(view.bearing.is_none());
    let app = app_with(view).await;
    let card = card_text(&app, 120);
    assert!(!card.contains('\u{b0}'), "{card}");
}

/// AC7: headings near north and across the date line, through the relay,
/// agree with `grid_bearing` at whole degrees.
#[tokio::test]
async fn headings_near_north_and_across_the_date_line() {
    // (home grid, frame, remote grid, expected heading)
    const ROWS: &[(&str, &str, &str, u16)] = &[
        ("EM10mm", "CQ W0ABC EN10", "EN10", 0),
        ("EM10pm", "CQ W0ABC EN10", "EN10", 359),
        ("EM10jm", "CQ W0ABC EN10", "EN10", 1),
        ("EM10", "CQ W0ABC EN10", "EN10", 0),
        ("RQ55", "CQ UA0ABC AQ55", "AQ55", 80),
        ("AQ55", "CQ UA0ABC RQ55", "RQ55", 280),
        ("BL11", "CQ ZL2AB RF70", "RF70", 203),
        ("PM95", "CQ KL7XX BP51", "BP51", 36),
    ];
    for (home, text, remote, heading) in ROWS {
        let app = app_with(view_from(home, text)).await;
        let card = card_text(&app, 120);
        assert!(
            card.contains(&format!(" km {heading}\u{b0} \u{b7} ")),
            "home {home}: {card}"
        );
        let core = (grid_bearing(home, remote).unwrap().round() as u16) % 360;
        assert_eq!(core, *heading, "home {home}");
        if *home == "EM10mm" {
            assert!(!card.contains("360\u{b0}"), "{card}");
        }
    }
}

/// AC9: the placeholder home grid `AA00aa` gives no distance and no
/// heading; `relay_station_coords` treats it (and unparseable grids) as
/// unknown and passes real grids through.
#[tokio::test]
async fn placeholder_grid_gives_no_distance_or_heading() {
    for bad in ["AA00aa", "aa00AA", " AA00aa ", ""] {
        assert!(relay_station_coords(bad).is_none(), "{bad:?}");
    }
    assert_eq!(
        relay_station_coords("EM10"),
        grid_to_coordinates("EM10").ok()
    );
    assert_eq!(
        relay_station_coords("FN31pr"),
        grid_to_coordinates("FN31pr").ok()
    );

    let view = view_from("AA00aa", "CQ DL1ABC JO31");
    assert_eq!(view.grid_square.as_deref(), Some("JO31"));
    assert!(view.distance.is_none());
    assert!(view.bearing.is_none());
    let app = app_with(view).await;
    let card = card_text(&app, 120);
    assert!(card.contains("JO31 --- \u{b7} CQ DL1ABC JO31"), "{card}");
    assert!(!card.contains('\u{b0}'), "{card}");
}
