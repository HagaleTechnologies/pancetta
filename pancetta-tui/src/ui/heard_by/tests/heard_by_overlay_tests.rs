//! PAN-569: the heard-by overlay, drawn at 80×24 and compared row by row
//! with the design frames.
use crate::app::App;
use crate::heard_by::{HeardByReply, HeardByRow, HeardBySnapshot};
use crate::ui::view_render_tests::{default_app, row_text};
use pancetta_core::time::UtcTimestamp;
use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

/// 19:49:00 UTC, the fixture's check time.
const CHECKED: i64 = 1_797_968_940;

fn at(secs: i64) -> UtcTimestamp {
    UtcTimestamp::from_second(secs).expect("in range")
}

fn row(call: &str, snr: Option<i32>, km: Option<u32>, hz: u64, heard: i64) -> HeardByRow {
    HeardByRow {
        callsign: call.to_string(),
        snr_db: snr,
        distance_km: km,
        frequency_hz: hz,
        heard_at: at(heard),
    }
}

fn reply(rows: Vec<HeardByRow>) -> Option<HeardByReply> {
    let total = rows.len();
    Some(HeardByReply {
        checked_at: at(CHECKED),
        rows,
        total,
    })
}

/// The ticket's scenario reply, as the coordinator relays it.
fn scenario_rows() -> Vec<HeardByRow> {
    vec![
        row("JA1BBB", Some(-18), Some(10_354), 14_075_130, 1_797_968_820),
        row("G4AAA", Some(-10), Some(7_644), 14_075_123, 1_797_968_880),
    ]
}

/// The edge-case fixture's six valid receivers, as relayed.
fn edge_rows() -> Vec<HeardByRow> {
    vec![
        row("K1DDD-1", Some(-5), Some(2_427), 14_075_140, 1_797_968_925),
        row("G4AAA", Some(-10), Some(7_644), 14_075_123, 1_797_968_880),
        row("W5FFF", Some(-21), None, 14_075_110, 1_797_968_850),
        row("JA1BBB", Some(-18), Some(10_354), 14_075_130, 1_797_968_820),
        row("DL4EEE", Some(-12), Some(8_076), 7_075_000, 1_797_968_700),
        row("VE3CCC", None, Some(1_944), 14_075_100, 1_797_968_580),
    ]
}

fn snapshot(rows: Vec<HeardByRow>) -> HeardBySnapshot {
    HeardBySnapshot {
        last_good: reply(rows),
        unavailable_since: None,
        transmitted_recently: true,
    }
}

async fn overlay_app(snapshot: Option<HeardBySnapshot>, dial_mhz: f64) -> App {
    let mut app = default_app().await;
    app.station_info.operating_frequency = dial_mhz;
    if let Some(s) = snapshot {
        app.apply_heard_by(s);
    }
    app.show_heard_by = true;
    app
}

fn draw(app: &mut App, now: UtcTimestamp) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    crate::render_time::with_utc(now, || {
        term.draw(|f| crate::tui_runner::draw_frame(f, app))
            .unwrap();
    });
    term.backend().buffer().clone()
}

/// The box rows (y 2..=21, x 2..=77) of an 80×24 frame.
fn box_rows(buf: &Buffer) -> Vec<String> {
    (2..=21)
        .map(|y| row_text(buf, y).chars().skip(2).take(76).collect())
        .collect()
}

/// A design frame as 20 rows of 76 cells.
fn frame(rows: &[&str]) -> Vec<String> {
    let out: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
    assert_eq!(out.len(), 20);
    for r in &out {
        assert_eq!(r.chars().count(), 76, "{r}");
    }
    out
}

const TOP: &str = "┌ Heard by — ↑↓ scroll, Esc/Y close ───────────────────────────────────────┐";
const BOTTOM: &str = "└──────────────────────────────────────────────────────────────────────────┘";
const BLANK: &str = "│                                                                          │";
const FOOTER: &str = "│ Reports from pskreporter.info. Display only: nothing here changes TX.    │";

fn with_blanks(top: &[&'static str], footer: Option<&'static str>) -> Vec<&'static str> {
    let mut rows = vec![TOP];
    rows.extend_from_slice(top);
    let body = 18 - footer.is_some() as usize;
    while rows.len() < 1 + body {
        rows.push(BLANK);
    }
    if let Some(f) = footer {
        rows.push(f);
    }
    rows.push(BOTTOM);
    rows
}

#[tokio::test]
async fn lists_farthest_first_with_snr_distance_and_age() {
    let mut app = overlay_app(Some(snapshot(scenario_rows())), 14.074).await;
    let buf = draw(&mut app, at(CHECKED + 120));
    let want = with_blanks(
        &[
            "│ Checked 2 min ago (19:49 UTC) · 20m · last 30 min                        │",
            BLANK,
            "│ Call                   SNR    Distance    Heard                          │",
            "│ JA1BBB                 -18   10,354 km    4 min                          │",
            "│ G4AAA                  -10    7,644 km    3 min                          │",
        ],
        Some(FOOTER),
    );
    assert_eq!(box_rows(&buf), frame(&want));
}

#[tokio::test]
async fn edge_reply_frame_matches_design() {
    let mut app = overlay_app(Some(snapshot(edge_rows())), 14.074).await;
    let buf = draw(&mut app, at(CHECKED + 30));
    let want = with_blanks(
        &[
            "│ Checked just now (19:49 UTC) · 20m · last 30 min                         │",
            BLANK,
            "│ Call                   SNR    Distance    Heard                          │",
            "│ JA1BBB                 -18   10,354 km    2 min                          │",
            "│ G4AAA                  -10    7,644 km    1 min                          │",
            "│ K1DDD-1                 -5    2,427 km   <1 min                          │",
            "│ VE3CCC                   —    1,944 km    6 min                          │",
            "│ W5FFF                  -21           —    2 min                          │",
        ],
        Some("│ +1 on other bands · reports from pskreporter.info, display only          │"),
    );
    assert_eq!(box_rows(&buf), frame(&want));
}

#[tokio::test]
async fn unavailable_keeps_last_good_reports() {
    let mut snap = snapshot(scenario_rows());
    snap.unavailable_since = Some(at(CHECKED + 300));
    let mut app = overlay_app(Some(snap), 14.074).await;
    let buf = draw(&mut app, at(CHECKED + 420));
    let want = with_blanks(
        &[
            "│ PSKReporter unavailable · showing the reply from 7 min ago (19:49 UTC)   │",
            BLANK,
            "│ Call                   SNR    Distance    Heard                          │",
            "│ JA1BBB                 -18   10,354 km    9 min                          │",
            "│ G4AAA                  -10    7,644 km    8 min                          │",
        ],
        Some(FOOTER),
    );
    assert_eq!(box_rows(&buf), frame(&want));
    // The status row is drawn in the warning token.
    assert_eq!(Some(buf[(4, 3)].fg), app.theme.warning.fg);
}

#[tokio::test]
async fn state_texts_match_design() {
    // Empty state.
    let mut empty = snapshot(Vec::new());
    empty.last_good.as_mut().unwrap().checked_at = at(CHECKED + 60);
    let mut app = overlay_app(Some(empty), 14.074).await;
    let buf = draw(&mut app, at(CHECKED + 120));
    assert_eq!(
        box_rows(&buf),
        frame(&with_blanks(
            &[
                "│ Checked 1 min ago (19:50 UTC) · 20m · last 30 min                        │",
                BLANK,
                "│ Nobody has reported your signal on 20m in the last 30 min.               │",
            ],
            Some(FOOTER),
        ))
    );

    // Loading.
    let waiting = HeardBySnapshot {
        last_good: None,
        unavailable_since: None,
        transmitted_recently: true,
    };
    let mut app = overlay_app(Some(waiting.clone()), 14.074).await;
    let buf = draw(&mut app, at(CHECKED));
    assert_eq!(
        box_rows(&buf),
        frame(&with_blanks(
            &["│ Waiting for the first PSKReporter reply (at most one query per 5 min).   │"],
            Some(FOOTER),
        ))
    );

    // Not transmitting.
    let idle = HeardBySnapshot {
        transmitted_recently: false,
        ..waiting
    };
    let mut app = overlay_app(Some(idle), 14.074).await;
    let buf = draw(&mut app, at(CHECKED));
    assert_eq!(
        box_rows(&buf),
        frame(&with_blanks(
            &[
                "│ No transmission in the last 30 min, so pancetta has not asked            │",
                "│ PSKReporter. Transmit, then open this view again.                        │",
            ],
            Some(FOOTER),
        ))
    );

    // Off.
    let mut app = overlay_app(None, 14.074).await;
    let buf = draw(&mut app, at(CHECKED));
    assert_eq!(
        box_rows(&buf),
        frame(&with_blanks(
            &[
                "│ Heard-by is off. To see who hears you, set                               │",
                "│   [network.psk_reporter.heard_by]                                        │",
                "│   enabled = true                                                         │",
                "│ and restart. pancetta then sends your callsign (and nothing else) to     │",
                "│ retrieve.pskreporter.info, at most once every 5 minutes, and only        │",
                "│ within 30 minutes of a transmission.                                     │",
            ],
            None,
        ))
    );
}

#[tokio::test]
async fn old_rows_drop_out_after_30_minutes() {
    let mut app = overlay_app(Some(snapshot(scenario_rows())), 14.074).await;
    // JA1BBB heard 19:47:00 is 1,801 s old; G4AAA (19:48:00) is 1,741 s.
    let buf = draw(&mut app, at(1_797_968_820 + 1_801));
    let rows = box_rows(&buf);
    assert!(!rows.iter().any(|r| r.contains("JA1BBB")));
    assert!(rows.iter().any(|r| r.contains("G4AAA")));
}

#[tokio::test]
async fn other_band_rows_are_counted_not_listed() {
    let mut app = overlay_app(Some(snapshot(edge_rows())), 7.074).await;
    let buf = draw(&mut app, at(CHECKED + 30));
    let rows = box_rows(&buf);
    assert!(rows[1].contains("· 40m ·"), "{}", rows[1]);
    assert!(rows.iter().any(|r| r.contains("DL4EEE")));
    assert!(!rows.iter().any(|r| r.contains("JA1BBB")));
    assert!(rows[18].starts_with("│ +5 on other bands"), "{}", rows[18]);
}

#[tokio::test]
async fn unknown_dial_lists_every_band() {
    let mut app = overlay_app(Some(snapshot(edge_rows())), 0.0).await;
    let buf = draw(&mut app, at(CHECKED + 30));
    let rows = box_rows(&buf);
    assert_eq!(
        rows[1],
        "│ Checked just now (19:49 UTC) · last 30 min                               │"
    );
    for call in ["JA1BBB", "DL4EEE", "G4AAA", "K1DDD-1", "VE3CCC", "W5FFF"] {
        assert!(rows.iter().any(|r| r.contains(call)), "{call}");
    }
    assert_eq!(rows[18], FOOTER);
}

#[tokio::test]
async fn no_control_characters_reach_the_buffer() {
    let mut rows = edge_rows();
    rows.push(row(
        "EVIL\u{1b}[31m",
        Some(-1),
        Some(20_000),
        14_075_000,
        CHECKED,
    ));
    rows.push(row("BEL\u{7}", Some(-1), Some(19_000), 14_075_000, CHECKED));
    let mut snap = snapshot(rows);
    snap.unavailable_since = Some(at(CHECKED + 10));
    let mut app = overlay_app(Some(snap), 14.074).await;
    let buf = draw(&mut app, at(CHECKED + 30));
    for cell in buf.content() {
        assert!(
            !cell.symbol().chars().any(char::is_control),
            "control character in {:?}",
            cell.symbol()
        );
    }
    let text: String = (0..24).map(|y| row_text(&buf, y)).collect();
    assert!(!text.contains("EVIL"));
    assert!(!text.contains("BEL"));
}
