// PAN-565 (AC3, ticket Scenario 4). A Band Activity row whose station is on
// the never-call list leads its Call cell with `⊘ ` and takes
// `theme.muted`; every other row renders exactly as before.
use super::*;
use crate::app::{ActivePanel, App, DecodedMessageView};
use pancetta_core::time::UtcTimestamp;
use ratatui::buffer::Buffer;

fn view(message: &str, call: &str) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14.074,
        mode: "FT8".to_string(),
        snr: -5,
        delta_time: 0.2,
        delta_freq: 1302.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: message.to_string(),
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

fn rows() -> Vec<DecodedMessageView> {
    let mut calling_us = view("K5ARH DL1ABC/P -12", "DL1ABC/P");
    calling_us.is_directed_at_us = true;
    vec![
        view("CQ DL1ABC JO31", "DL1ABC"),
        calling_us,
        view("CQ X91AA AA00", "X91AA"),
        view("CQ K1ABC FN42", "K1ABC"),
    ]
}

/// Render `msgs` into an 80-column Band Activity panel that is not focused
/// (so no selection highlight lands on a row), after relaying `entries` as
/// the never-call list the way `TuiMessage::NeverCallUpdate` does.
async fn render(entries: &[&str], msgs: Vec<DecodedMessageView>) -> (App, Buffer) {
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    app.active_panel = ActivePanel::Callers;
    let entries: Vec<String> = entries.iter().map(|e| e.to_string()).collect();
    app.apply_never_call(&entries);
    for msg in msgs {
        app.decoded_messages.push_back(msg);
    }
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 8)).unwrap();
    term.draw(|f| render_band_activity(f, f.area(), &app).unwrap())
        .unwrap();
    let buf = term.backend().buffer().clone();
    (app, buf)
}

fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// The row holding `token`, and the buffer cell where `token` starts on it.
fn find<'a>(buf: &'a Buffer, token: &str) -> (String, &'a ratatui::buffer::Cell) {
    for y in 0..buf.area.height {
        let text = row(buf, y);
        if let Some(byte) = text.find(token) {
            let x = text[..byte].chars().count() as u16;
            return (text, &buf[(x, y)]);
        }
    }
    panic!("missing {token:?} in Band Activity");
}

#[tokio::test]
async fn listed_rows_show_the_excluded_marker() {
    let (app, buf) = render(&["DL1ABC", "X9*"], rows()).await;
    let muted = app.theme.muted.fg.unwrap();

    // An exact entry, its portable form (base-call rule) and a prefix hit.
    for call in ["⊘ DL1ABC ", "⊘ DL1ABC/P", "⊘ X91AA"] {
        let (text, cell) = find(&buf, call);
        assert_eq!(cell.fg, muted, "{call:?} not muted: {text}");
    }

    // A listed station calling us shows `⊘`, not `→`, and its Msg cell
    // keeps the directed style so it still reads as a call to us.
    let (text, _) = find(&buf, "K5ARH DL1ABC/P");
    assert!(!text.contains('→'), "row: {text}");
    let (_, msg) = find(&buf, "K5ARH DL1ABC/P");
    assert_eq!(
        msg.fg,
        app.theme
            .directed
            .add_modifier(ratatui::style::Modifier::BOLD)
            .fg
            .unwrap()
    );

    // The unlisted station keeps its plain Call cell.
    let (text, cell) = find(&buf, "K1ABC ");
    assert!(!text.contains('⊘'), "row: {text}");
    assert_ne!(cell.fg, muted, "row: {text}");
}

#[tokio::test]
async fn unlisted_rows_render_unchanged() {
    // One set of rows for both renders, so their timestamps match.
    let msgs = rows();
    let (_, before) = render(&[], msgs.clone()).await;
    // A list that covers none of the rows changes nothing on screen.
    let (_, after) = render(&["ZZ9ZZ", "Y9*"], msgs).await;
    assert_eq!(before, after);
    assert!((0..before.area.height).all(|y| !row(&before, y).contains('⊘')));
}
