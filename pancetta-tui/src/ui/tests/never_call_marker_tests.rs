// PAN-589: the never-call marker in Band Activity and the station card, and
// the `Shift+E` modal's hint line. The lookup is built over a real
// `SharedNeverCallList` exactly as the relay builds it, so a list change
// shows on the next render with no new decode and no `TuiMessage`.
use super::band_activity::render_band_activity;
use super::render_never_call_modal;
use super::station_card::render_station_card;
use super::view_render_tests::{default_app, row_text};
use crate::app::{ActiveQsoBanner, App, DecodedMessageView, NeverCallLookup};
use pancetta_core::never_call::{shared, shared_check, NeverCallList, SharedNeverCallList};
use pancetta_core::time::UtcTimestamp;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::{backend::TestBackend, layout::Rect, Terminal};
use std::sync::Arc;

/// A shared list over `entries`, as the coordinator builds it at startup.
fn list_of(entries: &[&str]) -> SharedNeverCallList {
    shared(NeverCallList::from_entries(entries.iter()))
}

/// The lookup the relay installs: `move |call| shared_check(&list, call)`.
fn lookup_over(list: &SharedNeverCallList) -> NeverCallLookup {
    let list = Arc::clone(list);
    Arc::new(move |call: &str| shared_check(&list, call))
}

fn render(app: &App, w: u16, h: u16, draw: fn(&mut ratatui::Frame<'_>, Rect, &App)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, f.area(), app)).unwrap();
    term.backend().buffer().clone()
}

fn band_activity_buffer(app: &App) -> Buffer {
    render(app, 100, 20, |f, area, app| {
        render_band_activity(f, area, app).unwrap()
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

/// The `(x, y)` of the first cell of `needle`, matched cell by cell.
fn find_cell(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
    let want: Vec<char> = needle.chars().collect();
    for y in 0..buf.area.height {
        let row: Vec<char> = row_text(buf, y).chars().collect();
        if let Some(x) = row.windows(want.len()).position(|w| w == want.as_slice()) {
            return Some((x as u16, y));
        }
    }
    None
}

fn fg_at(buf: &Buffer, needle: &str) -> Option<Color> {
    let (x, y) = find_cell(buf, needle).unwrap_or_else(|| panic!("{needle:?} not rendered"));
    buf[(x, y)].style().fg
}

/// Every cell of the row holding `needle`: (symbol, style), for comparing
/// one row across two renders.
fn row_cells(buf: &Buffer, needle: &str) -> Vec<(String, ratatui::style::Style)> {
    let (_, y) = find_cell(buf, needle).unwrap_or_else(|| panic!("{needle:?} not rendered"));
    (0..buf.area.width)
        .map(|x| (buf[(x, y)].symbol().to_string(), buf[(x, y)].style()))
        .collect()
}

fn cq_view(call: &str, grid: &str) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14_074_000.0,
        mode: "FT8".into(),
        snr: -5,
        delta_time: 0.1,
        delta_freq: 1200.0,
        call_sign: Some(call.into()),
        grid_square: Some(grid.into()),
        message: format!("CQ {call} {grid}"),
        distance: None,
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
    }
}

/// An App holding `views`, with focus on the TX placement panel so no row
/// carries a selection or global-focus style.
async fn app_with(views: Vec<DecodedMessageView>) -> App {
    let mut app = default_app().await;
    for v in views {
        app.add_decoded_message(v).await.unwrap();
    }
    app.active_panel = crate::app::ActivePanel::TxPlacement;
    app
}

/// An App whose Band Activity cursor is on the only decode, `call`, so the
/// station card shows it.
async fn card_app(call: &str, grid: &str) -> App {
    let mut app = default_app().await;
    app.add_decoded_message(cq_view(call, grid)).await.unwrap();
    app.active_panel = crate::app::ActivePanel::BandActivity;
    app.band_activity_scroll = 0;
    app
}

#[tokio::test]
async fn prefix_entry_marks_x91aa_row_as_excluded() {
    // AC1 (Scenario 1): `X9*` covers X91AA; K1ABC is untouched.
    let views = vec![cq_view("X91AA", "AA00"), cq_view("K1ABC", "FN42")];
    let plain = band_activity_buffer(&app_with(views.clone()).await);
    let mut app = app_with(views).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["X9*"])));
    let buf = band_activity_buffer(&app);

    assert!(any_row_contains(&buf, "⊘ X91AA"), "the X91AA row is marked");
    assert!(any_row_contains(&buf, "CQ X91AA AA00"));
    assert_eq!(
        fg_at(&buf, "X91AA "),
        app.theme.muted.fg,
        "a listed call is muted"
    );
    assert!(!any_row_contains(&buf, "⊘ K1ABC"));
    assert_eq!(
        row_cells(&buf, "CQ K1ABC FN42"),
        row_cells(&plain, "CQ K1ABC FN42"),
        "an unlisted row renders as it does with no lookup"
    );
}

#[tokio::test]
async fn live_list_change_marks_the_row_on_next_render() {
    // AC3: the marker reads the shared list at render time.
    let list = list_of(&[]);
    let mut app = app_with(vec![cq_view("DL1ABC", "JO31")]).await;
    app.never_call_lookup = Some(lookup_over(&list));
    assert!(!any_row_contains(&band_activity_buffer(&app), "⊘"));

    list.write().unwrap().insert("DL1ABC").unwrap();
    assert!(
        any_row_contains(&band_activity_buffer(&app), "⊘ DL1ABC"),
        "an insert shows on the next render with no new decode"
    );
}

#[tokio::test]
async fn rows_render_unchanged_without_a_listing() {
    // AC3: no lookup, and a lookup over an empty list, render identically.
    let mut directed = cq_view("DL1ABC", "JO31");
    directed.is_directed_at_us = true;
    directed.message = "N0CALL DL1ABC JO31".into();
    let mut needed = cq_view("3B8AA", "LG89");
    needed.needed = true;
    needed.band_needed = true;
    let views = vec![cq_view("K1ABC", "FN42"), directed, needed];

    let none = band_activity_buffer(&app_with(views.clone()).await);
    let mut app = app_with(views.clone()).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&[])));
    assert_eq!(band_activity_buffer(&app), none);

    let card_none = station_card_buffer(&card_app("K1ABC", "FN42").await, 60);
    let mut card = card_app("K1ABC", "FN42").await;
    card.never_call_lookup = Some(lookup_over(&list_of(&[])));
    assert_eq!(station_card_buffer(&card, 60), card_none);
}

#[tokio::test]
async fn marker_keeps_need_markers_and_directed_style() {
    // AC4: need markers still lead the cell.
    let mut needed = cq_view("DL1ABC", "JO31");
    needed.needed = true;
    let mut app = app_with(vec![needed]).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    assert!(any_row_contains(&band_activity_buffer(&app), "+⊘ DL1ABC"));

    // A listed station calling us keeps the directed style on its call,
    // SNR and Msg cells, so it still reads as a call to us.
    let mut directed = cq_view("DL1ABC", "JO31");
    directed.is_directed_at_us = true;
    directed.message = "N0CALL DL1ABC JO31".into();
    let mut app = app_with(vec![directed]).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    let buf = band_activity_buffer(&app);
    assert!(any_row_contains(&buf, "⊘ DL1ABC"));
    assert!(!any_row_contains(&buf, "→"));
    let directed_fg = app.theme.directed.fg;
    assert_eq!(fg_at(&buf, "DL1ABC "), directed_fg, "call cell");
    assert_eq!(fg_at(&buf, "-5 "), directed_fg, "SNR cell");
    assert_eq!(fg_at(&buf, "N0CALL DL1ABC"), directed_fg, "Msg cell");
}

#[tokio::test]
async fn marker_outranks_the_lotw_suffix() {
    // AC4: the ` L` suffix still comes last and yields when the cell plus
    // the two cells would not fit 12.
    let lotw: crate::app::LotwRecentLookup = Arc::new(|_: &str| true);
    let mut app = app_with(vec![cq_view("DL1ABC", "JO31")]).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    app.lotw_lookup = Some(Arc::clone(&lotw));
    assert!(any_row_contains(&band_activity_buffer(&app), "⊘ DL1ABC L"));

    let mut long = cq_view("DL1ABCDX", "JO31");
    long.needed = true;
    long.band_needed = true;
    let mut app = app_with(vec![long]).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABCDX"])));
    app.lotw_lookup = Some(lotw);
    let buf = band_activity_buffer(&app);
    assert!(any_row_contains(&buf, "⊘ DL1ABCDX"));
    assert!(
        !any_row_contains(&buf, "DL1ABCDX L"),
        "the LoTW suffix yields to the never-call marker"
    );
}

#[tokio::test]
async fn own_tx_rows_are_never_marked() {
    // AC4: own-TX rows never change, even with a call that is listed.
    let mut own = cq_view("DL1ABC", "JO31");
    own.is_own_tx = true;
    own.is_directed_at_us = true;
    own.message = "DL1ABC W5AU FN20".into();
    let mut app = app_with(vec![own]).await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    let buf = band_activity_buffer(&app);
    assert!(any_row_contains(&buf, "» TX"));
    assert!(!any_row_contains(&buf, "⊘"), "own TX is never marked");
}

#[tokio::test]
async fn poisoned_list_marks_every_row() {
    // AC4: a poisoned lock fails closed, as the engine refuses every call.
    let list = list_of(&[]);
    let poison = Arc::clone(&list);
    let _ = std::thread::spawn(move || {
        let _guard = poison.write().unwrap();
        panic!("poison the never-call list");
    })
    .join();
    assert!(list.is_poisoned());
    let mut app = app_with(vec![cq_view("DL1ABC", "JO31"), cq_view("K1ABC", "FN42")]).await;
    app.never_call_lookup = Some(lookup_over(&list));
    let buf = band_activity_buffer(&app);
    assert!(any_row_contains(&buf, "⊘ DL1ABC"));
    assert!(any_row_contains(&buf, "⊘ K1ABC"));
}

#[tokio::test]
async fn station_card_marks_a_listed_station() {
    // AC5: badge on line 1 and the refusal reason on the last line.
    let mut app = card_app("DL1ABC", "JO31").await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    let card = station_card_buffer(&app, 60);
    assert!(
        any_row_contains(&card, "DL1ABC — --- new ⊘ never call"),
        "line 1 carries the badge"
    );
    assert!(any_row_contains(
        &card,
        "E-window · DL1ABC is on the never-call list"
    ));
    assert!(!any_row_contains(&card, "Space=call"));
    assert_eq!(fg_at(&card, "DL1ABC —"), app.theme.muted.fg);
    assert_eq!(fg_at(&card, "⊘ never call"), app.theme.warning.fg);
}

#[tokio::test]
async fn station_card_names_the_covering_prefix() {
    // AC5: a prefix hit names its entry.
    let mut app = card_app("X91AA", "AA00").await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["X9*"])));
    let card = station_card_buffer(&app, 60);
    assert!(any_row_contains(&card, "X91AA — --- new ⊘ never call"));
    assert!(any_row_contains(
        &card,
        "E-window · X91AA is on the never-call list (X9*)"
    ));
}

#[tokio::test]
async fn station_card_badge_yields_when_narrow() {
    // AC5: line 1 is 16 cells; the badge is 13 more. Keep it whole or omit.
    let mut app = card_app("DL1ABC", "JO31").await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    let narrow = station_card_buffer(&app, 28);
    assert!(any_row_contains(&narrow, "DL1ABC — --- new"));
    assert!(!any_row_contains(&narrow, "⊘"), "omitted, not clipped");
    let wide = station_card_buffer(&app, 34);
    assert!(any_row_contains(&wide, "DL1ABC — --- new ⊘ never call"));
}

#[tokio::test]
async fn engaged_listed_station_keeps_its_qso_line() {
    // AC5: a contact in progress finishes, so its QSO line stays.
    let mut app = card_app("DL1ABC", "JO31").await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["DL1ABC"])));
    app.active_qsos.push(ActiveQsoBanner {
        their_callsign: "DL1ABC".to_string(),
        state: "Report".to_string(),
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
        qso_id: "DL1ABC-id".to_string(),
        initiated_by: "Manual".to_string(),
        ladder_labels: Vec::new(),
        ladder_ours: Vec::new(),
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
    });
    let card = station_card_buffer(&app, 60);
    assert!(any_row_contains(&card, "in QSO: Report"));
    assert!(!any_row_contains(&card, "is on the never-call list"));
    assert!(
        any_row_contains(&card, "⊘ never call"),
        "the badge still shows"
    );
}

#[tokio::test]
async fn station_card_unchanged_for_unlisted_station() {
    // AC5: a list that does not cover the station leaves the card alone.
    let plain = station_card_buffer(&card_app("DL1ABC", "JO31").await, 60);
    let mut app = card_app("DL1ABC", "JO31").await;
    app.never_call_lookup = Some(lookup_over(&list_of(&["X9*", "K1ABC"])));
    let card = station_card_buffer(&app, 60);
    assert_eq!(card, plain);
    assert!(any_row_contains(&card, "E-window · Space=call"));
}

#[tokio::test]
async fn modal_hint_follows_the_buffer() {
    // AC7: the modal's third line says what Enter will do.
    let cases: [(&str, &[&str], &str); 6] = [
        ("", &[], "Type a callsign or prefix*, Esc cancels"),
        ("DL1ABC", &[], "Enter adds DL1ABC, Esc cancels"),
        ("x9*", &[], "Enter adds X9*, Esc cancels"),
        (
            "DL1ABC",
            &["DL1ABC"],
            "Already on the never-call list, Esc cancels",
        ),
        ("X91AA", &["X9*"], "Already covered by X9*, Esc cancels"),
        (
            "X*9",
            &[],
            "Not a callsign or prefix* (a * may only end it)",
        ),
    ];
    for (buffer, entries, want) in cases {
        let mut app = default_app().await;
        app.never_call_lookup = Some(lookup_over(&list_of(entries)));
        app.never_call_modal.visible = true;
        app.never_call_modal.buffer = buffer.to_string();
        let hint = app.never_call_modal_hint();
        let mut term = Terminal::new(TestBackend::new(64, 8)).unwrap();
        term.draw(|f| {
            render_never_call_modal(f, f.area(), &app.never_call_modal, &hint, &app.theme)
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        assert!(
            row_text(&buf, 1).contains(" Never call "),
            "{buffer:?}: title"
        );
        assert!(
            row_text(&buf, 2).contains("Callsign or prefix* to never call"),
            "{buffer:?}: prompt"
        );
        assert!(
            row_text(&buf, 3).contains(&format!("> {buffer}_")),
            "{buffer:?}: buffer line"
        );
        assert!(
            row_text(&buf, 4).contains(want),
            "{buffer:?}: got {:?}",
            row_text(&buf, 4)
        );
    }
}
