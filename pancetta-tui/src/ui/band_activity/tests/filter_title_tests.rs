// PAN-566. Band Activity's title carries the filter label and counts, the
// filter-text prompt sits on the bottom border, and a filter that hides every
// row says so.
use super::*;
use crate::app::{ActivePanel, App, DecodedMessageView};
use crate::band_filter::BandFilterPreset;
use pancetta_core::time::UtcTimestamp;
use ratatui::buffer::Buffer;

fn view(call: &str) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14_074_000.0,
        mode: "FT8".to_string(),
        snr: -10,
        delta_time: 0.1,
        delta_freq: 1200.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: format!("CQ {call} FN42"),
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

async fn app_with(calls: &[&str], needed: &[&str]) -> App {
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    app.active_panel = ActivePanel::BandActivity;
    for call in calls {
        let mut v = view(call);
        v.needed = needed.contains(call);
        app.add_decoded_message(v).await.unwrap();
    }
    app
}

fn render(app: &App, width: u16, height: u16) -> Buffer {
    let mut term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    term.draw(|f| render_band_activity(f, f.area(), app).unwrap())
        .unwrap();
    term.backend().buffer().clone()
}

fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// 30 calls, 4 of them needed.
fn thirty() -> (Vec<String>, Vec<&'static str>) {
    let needed = vec!["A71BB", "3B8AA", "ZL1ABC", "VK2XYZ"];
    let mut calls: Vec<String> = (0..26).map(|i| format!("W{i}AB")).collect();
    calls.extend(needed.iter().map(|c| c.to_string()));
    (calls, needed)
}

#[tokio::test]
async fn title_without_filter_is_unchanged() {
    let app = app_with(&["K1ABC", "W1AW", "DL1ABC"], &[]).await;
    let top = row(&render(&app, 48, 12), 0);
    let rest = top
        .strip_prefix("┌Band Activity")
        .unwrap_or_else(|| panic!("top: {top}"));
    assert!(
        rest.trim_end_matches('┐').chars().all(|c| c == '─'),
        "top: {top}"
    );
}

#[tokio::test]
async fn title_carries_label_and_counts() {
    let (calls, needed) = thirty();
    let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
    let mut app = app_with(&calls, &needed).await;
    app.band_filter.preset = BandFilterPreset::Needed;
    let buf = render(&app, 48, 12);
    let top = row(&buf, 0);
    assert!(
        top.starts_with("┌Band Activity — needed 4/30─"),
        "top: {top}"
    );
    // Four rows, then the empty remainder.
    let body: Vec<String> = (2..6).map(|y| row(&buf, y)).collect();
    for call in needed {
        assert!(body.iter().any(|r| r.contains(call)), "{call}: {body:?}");
    }
}

#[tokio::test]
async fn long_label_drops_the_panel_name_beside_the_counter() {
    let mut calls: Vec<String> = (0..12)
        .map(|i| format!("DL1AA{}", (b'A' + i as u8) as char))
        .collect();
    calls.extend((0..28).map(|i| format!("W{i}AB")));
    let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
    let mut app = app_with(&calls, &[]).await;
    app.band_filter.preset = BandFilterPreset::NotWorked;
    app.band_filter.text = "Fed. Rep. of Germany".into();
    assert_eq!(app.band_filter_counts(), (12, 40));
    let top = row(&render(&app, 48, 12), 0);
    assert!(
        top.starts_with("┌not worked \"Fed. Rep…\" 12/40─"),
        "top: {top}"
    );
    assert!(top.ends_with("1/12─┐"), "top: {top}");
    assert_eq!(top.chars().count(), 48);
}

#[tokio::test]
async fn filtered_empty_state_says_no_match() {
    let mut app = app_with(&["K1ABC", "W1AW"], &[]).await;
    app.band_filter.text = "JA".into();
    let buf = render(&app, 48, 6);
    assert!(
        row(&buf, 0).starts_with("┌Band Activity — \"JA\" 0/2─"),
        "top: {}",
        row(&buf, 0)
    );
    let first = row(&buf, 2);
    assert!(first.contains("No match"), "row: {first}");
    assert!(first.contains("Esc clears filter"), "row: {first}");

    // No decodes at all: today's placeholder, filter or not.
    let mut empty = app_with(&[], &[]).await;
    empty.band_filter.preset = BandFilterPreset::Needed;
    let buf = render(&empty, 48, 6);
    let first = row(&buf, 2);
    assert!(first.contains("No messages"), "row: {first}");
    assert!(first.contains("Monitoring..."), "row: {first}");
    assert!(row(&buf, 0).starts_with("┌Band Activity — needed 0/0─"));
}

#[tokio::test]
async fn prompt_draws_on_the_bottom_border() {
    let mut app = app_with(&["DL1ABC", "DL2XYZ", "K1ABC"], &[]).await;
    app.open_band_filter_prompt();
    app.band_filter_push('D');
    app.band_filter_push('L');
    let buf = render(&app, 48, 8);
    let bottom = row(&buf, 7);
    assert!(
        bottom.starts_with("└ Filter: DL_ · Enter keeps · Esc cancels ─"),
        "bottom: {bottom}"
    );

    app.band_filter.text = "Fed. Rep. of Germany".into();
    let bottom = row(&render(&app, 48, 8), 7);
    assert!(
        bottom.starts_with("└ Filter: Fed. Rep. of Germany_ ─"),
        "bottom: {bottom}"
    );
    assert!(!bottom.contains("Enter keeps"), "bottom: {bottom}");

    app.close_band_filter_prompt(true);
    let bottom = row(&render(&app, 48, 8), 7);
    assert!(
        bottom
            .trim_start_matches('└')
            .trim_end_matches('┘')
            .chars()
            .all(|c| c == '─'),
        "bottom: {bottom}"
    );
}

#[tokio::test]
async fn unfocused_label_uses_emphasis() {
    let (calls, needed) = thirty();
    let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
    let mut app = app_with(&calls, &needed).await;
    app.band_filter.preset = BandFilterPreset::Needed;
    app.active_panel = ActivePanel::Callers;
    let buf = render(&app, 48, 12);
    let top = row(&buf, 0);
    let byte = top.find("needed").unwrap_or_else(|| panic!("top: {top}"));
    let x = top[..byte].chars().count() as u16;
    let label = &buf[(x, 0)];
    assert_eq!(
        Some(label.fg),
        app.theme.emphasis.fg,
        "label cell: {label:?}"
    );
    let name = &buf[(1, 0)];
    assert_eq!(Some(name.fg), app.theme.title.fg, "name cell: {name:?}");
}
