// PAN-566: the Band Activity display filter inside `displayed_messages()`,
// the one row source the renderer, the cursor and Space share.
use super::tests::{fixture_app, fixture_view};
use super::*;
use crate::band_filter::{BandFilter, BandFilterPreset};

/// The four needed calls, placed among 26 plain rows so a needed row's index
/// in the unfiltered list differs from its index in the filtered one.
const NEEDED: [&str; 4] = ["A71BB", "3B8AA", "ZL1ABC", "VK2XYZ"];

fn needed_view(call: &str) -> DecodedMessageView {
    let mut v = fixture_view(call, -15);
    v.needed = true;
    v
}

/// Band Activity focused, holding 30 rows of which 4 are needed and none is
/// directed at us.
async fn thirty_rows_four_needed() -> App {
    let mut app = fixture_app().await;
    app.active_panel = ActivePanel::BandActivity;
    let mut needed = NEEDED.iter();
    for i in 0..26 {
        app.add_decoded_message(fixture_view(&format!("W{i}AB"), -10))
            .await
            .unwrap();
        if i % 6 == 2 {
            if let Some(call) = needed.next() {
                app.add_decoded_message(needed_view(call)).await.unwrap();
            }
        }
    }
    assert_eq!(app.decoded_messages.len(), 30);
    app
}

fn shown_calls(app: &App) -> Vec<String> {
    app.displayed_messages()
        .iter()
        .map(|m| m.call_sign.clone().unwrap_or_default())
        .collect()
}

/// Move the Band Activity cursor the way an operator does (Down pins).
fn cursor_to(app: &mut App, call: &str) {
    let idx = shown_calls(app)
        .iter()
        .position(|c| c == call)
        .unwrap_or_else(|| panic!("{call} not shown"));
    app.band_activity_scroll = 0;
    app.pin_band_activity_selection();
    for _ in 0..idx {
        app.scroll_down();
    }
    assert_eq!(app.focused_callsign().as_deref(), Some(call));
}

fn selected_call(app: &App) -> Option<String> {
    app.get_selected_station().map(|(call, _, _)| call)
}

struct Verdicts(Vec<(&'static str, bool)>);

impl crate::dx_need::DxNeedLookup for Verdicts {
    fn lookup_need(
        &self,
        call: &str,
        _: Option<&'static str>,
        _: Option<&str>,
        _: Option<&str>,
        _: f64,
        _: Option<&str>,
    ) -> crate::dx_need::DxNeedStatus {
        crate::dx_need::DxNeedStatus {
            dxcc_needed: self.0.iter().find(|(c, _)| *c == call).map(|(_, v)| *v),
            ..Default::default()
        }
    }
}

#[tokio::test]
async fn needed_keeps_rows_with_the_need_marker() {
    let mut app = thirty_rows_four_needed().await;
    app.cycle_band_filter();
    assert_eq!(app.band_filter.preset, BandFilterPreset::Needed);
    let mut shown = shown_calls(&app);
    shown.sort();
    let mut expected: Vec<String> = NEEDED.iter().map(|c| c.to_string()).collect();
    expected.sort();
    assert_eq!(shown, expected);
    assert_eq!(app.band_filter_counts(), (4, 30));
    assert_eq!(app.band_filter_label().as_deref(), Some("needed 4/30"));
}

#[tokio::test]
async fn needed_follows_the_frame_verdict() {
    let mut app = thirty_rows_four_needed().await;
    app.band_filter.preset = BandFilterPreset::Needed;
    // This frame's cqdx verdict: W3AB is now needed, ZL1ABC no longer is.
    app.refresh_dx_need(Some(&Verdicts(vec![("W3AB", true), ("ZL1ABC", false)])));
    let shown = shown_calls(&app);
    assert!(shown.contains(&"W3AB".to_string()), "{shown:?}");
    assert!(!shown.contains(&"ZL1ABC".to_string()), "{shown:?}");
    assert_eq!(shown.len(), 4);
}

#[tokio::test]
async fn not_worked_hides_worked_and_callless_rows() {
    let mut app = fixture_app().await;
    let mut worked = fixture_view("K1ABC", -10);
    worked.worked_before = true;
    let fresh = fixture_view("K2ABC", -10);
    let mut callless = fixture_view("K3ABC", -10);
    callless.call_sign = None;
    let unresolved = fixture_view("<...>", -10);
    let hashed = fixture_view("<DL3AAA>", -10);
    for v in [worked, fresh, callless, unresolved, hashed] {
        app.add_decoded_message(v).await.unwrap();
    }
    app.band_filter.preset = BandFilterPreset::NotWorked;
    let mut shown = shown_calls(&app);
    shown.sort();
    assert_eq!(shown, vec!["<DL3AAA>".to_string(), "K2ABC".to_string()]);
    // Needed hides a row with no call identity too.
    let mut needed_unresolved = fixture_view("<...>", -10);
    needed_unresolved.needed = true;
    app.add_decoded_message(needed_unresolved).await.unwrap();
    app.band_filter.preset = BandFilterPreset::Needed;
    assert!(shown_calls(&app).is_empty());
}

#[tokio::test]
async fn text_matches_call_grid_and_entity_not_the_body() {
    let mut app = fixture_app().await;
    let mut dl1 = fixture_view("DL1ABC", -10);
    dl1.grid_square = Some("JO31".into());
    dl1.message = "CQ DL1ABC JO31".into();
    let dl2 = fixture_view("DL2XYZ", -10);
    let k1 = fixture_view("K1ABC", -10);
    let mut k1_to_dl = fixture_view("K1ABC", -10);
    k1_to_dl.message = "DL1ABC K1ABC -10".into();
    let ja = fixture_view("JA1XYZ", -10);
    let hashed = fixture_view("<DL3AAA>", -10);
    let unresolved = fixture_view("<...>", -10);
    for v in [dl1, dl2, k1, k1_to_dl, ja, hashed, unresolved] {
        app.add_decoded_message(v).await.unwrap();
    }
    let shown_for = |app: &mut App, text: &str| {
        app.band_filter.text = text.to_string();
        let mut shown = shown_calls(app);
        shown.sort();
        shown.dedup();
        shown
    };

    // Call, case-insensitive; the K1ABC row whose body names DL1ABC is hidden.
    assert_eq!(
        shown_for(&mut app, "dl"),
        vec!["<DL3AAA>", "DL1ABC", "DL2XYZ"]
    );
    assert_eq!(
        app.displayed_messages().len(),
        3,
        "no K1ABC row via its body"
    );
    // A resolved hash call matches by its inner call; `<...>` never matches.
    assert_eq!(shown_for(&mut app, "dl3"), vec!["<DL3AAA>"]);
    assert!(shown_for(&mut app, "<").is_empty());
    assert!(shown_for(&mut app, "...").is_empty());
    // Grid.
    assert_eq!(shown_for(&mut app, "jo3"), vec!["DL1ABC"]);
    // Entity name from the row's DX station entry.
    let germany = shown_for(&mut app, "germany");
    assert!(germany.contains(&"DL1ABC".to_string()), "{germany:?}");
    assert!(!germany.contains(&"K1ABC".to_string()), "{germany:?}");
    assert!(!germany.contains(&"JA1XYZ".to_string()), "{germany:?}");
    assert_eq!(shown_for(&mut app, "JAPAN"), vec!["JA1XYZ"]);
    // The body alone never matches.
    assert!(shown_for(&mut app, "-10").is_empty());
}

#[tokio::test]
async fn rows_calling_us_are_never_hidden() {
    let mut app = fixture_app().await;
    app.station_info.call_sign = "K5TEST".into();
    for c in ["DL2XYZ", "K1ABC", "W1AW"] {
        app.add_decoded_message(fixture_view(c, -10)).await.unwrap();
    }
    app.band_filter.text = "JA".into();
    let mut calling_us = fixture_view("DL1ABC", -7);
    calling_us.message = "K5TEST DL1ABC JO31".into();
    calling_us.is_directed_at_us = true;
    app.add_decoded_message(calling_us).await.unwrap();
    assert_eq!(shown_calls(&app), vec!["DL1ABC".to_string()]);

    // Our own TX row too, under every preset, counted in both numbers.
    let mut own = fixture_view("K5TEST", 0);
    own.call_sign = None;
    own.is_own_tx = true;
    own.is_directed_at_us = true;
    own.message = "DL1ABC K5TEST -07".into();
    app.add_decoded_message(own).await.unwrap();
    for preset in [
        BandFilterPreset::Needed,
        BandFilterPreset::NotWorked,
        BandFilterPreset::CqOnly,
    ] {
        app.band_filter.preset = preset;
        let shown = app.displayed_messages();
        assert!(
            shown
                .iter()
                .any(|m| m.call_sign.as_deref() == Some("DL1ABC")),
            "{preset:?}"
        );
        assert!(shown.iter().any(|m| m.is_own_tx), "{preset:?}");
        assert_eq!(app.band_filter_counts(), (2, 5), "{preset:?}");
    }
}

#[tokio::test]
async fn filter_change_keeps_a_visible_station_under_the_cursor() {
    let mut app = thirty_rows_four_needed().await;
    cursor_to(&mut app, "ZL1ABC");
    let before = app.band_activity_scroll;
    app.cycle_band_filter();
    assert_eq!(app.focused_callsign().as_deref(), Some("ZL1ABC"));
    assert_eq!(selected_call(&app).as_deref(), Some("ZL1ABC"));
    assert_ne!(
        app.band_activity_scroll, before,
        "index followed the station"
    );
    app.clear_band_filter();
    assert_eq!(selected_call(&app).as_deref(), Some("ZL1ABC"));
}

#[tokio::test]
async fn filter_change_moves_the_cursor_off_a_hidden_station() {
    let mut app = thirty_rows_four_needed().await;
    cursor_to(&mut app, "W20AB");
    app.cycle_band_filter();
    let shown = shown_calls(&app);
    let focused = app.focused_callsign().expect("a visible row is focused");
    assert!(shown.contains(&focused), "{focused} not in {shown:?}");
    assert_eq!(selected_call(&app), Some(focused));
    assert!(app.band_activity_scroll < shown.len());
}

#[tokio::test]
async fn hidden_arrival_does_not_shift_the_cursor() {
    let mut app = thirty_rows_four_needed().await;
    app.band_filter.preset = BandFilterPreset::Needed;
    app.clamp_band_activity_selection();
    let second = shown_calls(&app)[1].clone();
    cursor_to(&mut app, &second);
    let idx = app.band_activity_scroll;
    // Not needed: hidden by the filter.
    app.add_decoded_message(fixture_view("W99ZZ", -3))
        .await
        .unwrap();
    assert_eq!(app.band_activity_scroll, idx);
    assert_eq!(selected_call(&app), Some(second.clone()));
    // A visible arrival above still keeps the cursor on the same station.
    app.add_decoded_message(needed_view("FT8WW")).await.unwrap();
    assert_eq!(app.band_activity_scroll, idx + 1);
    assert_eq!(selected_call(&app), Some(second));
}

#[tokio::test]
async fn filter_leaves_every_raw_list_unchanged() {
    let mut app = thirty_rows_four_needed().await;
    let mut calling_us = fixture_view("DL1ABC", -7);
    calling_us.is_directed_at_us = true;
    app.add_decoded_message(calling_us).await.unwrap();
    let decodes = app.decoded_messages.len();
    let stations = app.dx_stations.len();
    let callers = app.displayed_callers().len();
    let dx_rows = app.displayed_dx_stations().len();
    for preset in [
        BandFilterPreset::Needed,
        BandFilterPreset::NotWorked,
        BandFilterPreset::CqOnly,
        BandFilterPreset::All,
    ] {
        for text in ["", "ZL", "germany"] {
            app.band_filter = BandFilter {
                preset,
                text: text.to_string(),
            };
            app.clamp_band_activity_selection();
            assert_eq!(app.decoded_messages.len(), decodes);
            assert_eq!(app.dx_stations.len(), stations);
            assert_eq!(app.displayed_callers().len(), callers);
            assert_eq!(app.displayed_dx_stations().len(), dx_rows);
        }
    }
}

#[tokio::test]
async fn clearing_rows_keeps_the_filter() {
    let mut app = thirty_rows_four_needed().await;
    app.band_filter = BandFilter {
        preset: BandFilterPreset::Needed,
        text: "ZL".into(),
    };
    app.clear_messages();
    assert!(app.decoded_messages.is_empty());
    assert_eq!(app.band_filter.preset, BandFilterPreset::Needed);
    assert_eq!(app.band_filter.text, "ZL");
    assert_eq!(
        app.band_filter_label().as_deref(),
        Some("needed \"ZL\" 0/0")
    );
    app.clear_live_decode_lists();
    assert_eq!(app.band_filter.preset, BandFilterPreset::Needed);
}

#[tokio::test]
async fn fresh_app_starts_unfiltered() {
    let app = fixture_app().await;
    assert_eq!(app.band_filter, BandFilter::default());
    assert!(!app.band_filter_prompt.visible);
    assert_eq!(app.band_filter_label(), None);
}
