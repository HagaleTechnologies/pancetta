// PAN-572: a manual call held while its DX is busy shows
// "waiting, DX busy" in the banner, the multi-QSO table and the detail view.
use super::view_render_tests::{default_app, row_text};
use crate::app::ActiveQsoBanner;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

const HELD: &str = "waiting, DX busy";

fn banner(call: &str, qso_id: &str, state: &str, started_secs_ago: i64) -> ActiveQsoBanner {
    ActiveQsoBanner {
        their_callsign: call.to_string(),
        state: state.to_string(),
        started_at: UtcTimestamp::now() - SignedDuration::from_secs(started_secs_ago),
        frequency_hz: 1500.0,
        tx_parity: None,
        last_tx_text: None,
        last_tx_at: None,
        last_rx_text: None,
        last_rx_at: None,
        snr_rx: None,
        report_sent: None,
        report_received: None,
        exchange_count: 3,
        qso_id: qso_id.to_string(),
        initiated_by: "Manual".to_string(),
        ladder_labels: vec![
            "Grid".to_string(),
            "Rpt".to_string(),
            "R-Rpt".to_string(),
            "RR73".to_string(),
            "73".to_string(),
        ],
        ladder_ours: vec![true, false, true, false, true],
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
    }
}

fn held_banner() -> ActiveQsoBanner {
    ActiveQsoBanner {
        now_line: HELD.to_string(),
        next_line: "call when the DX is free".to_string(),
        ..banner("ZL1ABC", "qso-zl", HELD, 65)
    }
}

fn render_with(
    w: u16,
    h: u16,
    draw: impl FnOnce(&mut ratatui::Frame<'_>, ratatui::layout::Rect),
) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, f.area())).unwrap();
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| row_text(buf, y)).collect()
}

#[tokio::test]
async fn banner_shows_waiting_dx_busy() {
    let mut app = default_app().await;
    app.apply_active_qsos(vec![held_banner()], Vec::new());
    let buf = render_with(100, 1, |f, area| {
        super::active_qsos::render_active_qsos(f, area, &app)
    });
    let row = row_text(&buf, 0);
    assert!(
        row.contains("QSO: ZL1ABC (waiting, DX busy · "),
        "banner: {row}"
    );
}

#[tokio::test]
async fn table_label_takes_the_step_cell_and_keeps_columns_aligned() {
    let mut app = default_app().await;
    let mut other = banner("JA1XYZ", "qso-ja", "sending rpt", 30);
    other.ladder_index = 1;
    other.exchange_count = 4;
    app.apply_active_qsos(vec![held_banner(), other], Vec::new());
    let buf = render_with(80, 12, |f, area| {
        super::qso_status::render_qso_status(f, area, &app).unwrap()
    });
    let rows = rows(&buf);
    let held = rows
        .iter()
        .find(|r| r.contains("ZL1ABC"))
        .unwrap_or_else(|| panic!("held row missing: {rows:#?}"));
    let other = rows
        .iter()
        .find(|r| r.contains("JA1XYZ"))
        .unwrap_or_else(|| panic!("other row missing: {rows:#?}"));
    assert!(held.contains("waiting, DX busy "), "held row: {held}");
    assert!(!held.contains("busyGrid"), "held row: {held}");
    // Column positions in characters (the marker is multi-byte).
    let col = |row: &str, needle: &str| {
        let byte = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} in {row}"));
        row[..byte].chars().count()
    };
    assert_eq!(
        col(held, "---"),
        col(other, "---"),
        "SNR column\n{held}\n{other}"
    );
    assert_eq!(
        col(held, "---") + 6,
        col(other, "---") + 6,
        "Exch column follows SNR"
    );
    let exch_held = col(held, "  3");
    let exch_other = col(other, "  4");
    assert_eq!(exch_held, exch_other, "Exch column\n{held}\n{other}");
}

#[tokio::test]
async fn detail_view_shows_waiting_dx_busy() {
    let mut app = default_app().await;
    app.apply_active_qsos(vec![held_banner()], Vec::new());
    let buf = render_with(80, 20, |f, area| {
        super::qso_status::render_qso_status(f, area, &app).unwrap()
    });
    let text = rows(&buf).join("\n");
    assert!(text.contains("State: waiting, DX busy"), "{text}");
    assert!(
        text.contains("Now : waiting, DX busy   Next: call when the DX is free"),
        "{text}"
    );
}
