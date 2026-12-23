//! PAN-569: the heard-by model (rows, filters, formats, status lines).
use super::*;
use crate::app::App;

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

/// The edge-case fixture as the coordinator relays it.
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

fn snapshot(rows: Vec<HeardByRow>, transmitted: bool) -> HeardBySnapshot {
    let total = rows.len();
    HeardBySnapshot {
        last_good: Some(HeardByReply {
            checked_at: at(CHECKED),
            rows,
            total,
        }),
        unavailable_since: None,
        transmitted_recently: transmitted,
    }
}

#[tokio::test]
async fn apply_drops_rows_with_unsafe_callsigns() {
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    let mut snap = snapshot(
        vec![
            row("EVIL\u{1b}[31m", Some(-1), None, 14_075_000, CHECKED),
            row(" g4aaa ", Some(-10), Some(7_644), 14_075_123, CHECKED),
            row("", None, None, 14_075_000, CHECKED),
            row("ABCDEFGHIJKLMNOPQRSTU", None, None, 14_075_000, CHECKED),
            row("K1DDD-1", Some(-5), None, 14_075_140, CHECKED),
            row("BAD\u{7f}", None, None, 14_075_000, CHECKED),
        ],
        true,
    );
    snap.last_good.as_mut().unwrap().total = 6;
    app.heard_by_scroll = 9;
    app.apply_heard_by(snap);
    let stored = app.heard_by.as_ref().unwrap().last_good.as_ref().unwrap();
    let calls: Vec<&str> = stored.rows.iter().map(|r| r.callsign.as_str()).collect();
    assert_eq!(calls, vec!["G4AAA", "K1DDD-1"]);
    assert_eq!(
        app.heard_by_scroll, 1,
        "scroll clamps to the remaining rows"
    );
    for r in &stored.rows {
        assert!(!r.callsign.chars().any(char::is_control));
    }
}

/// PAN-571 moved the coordinator-message handler into `App::apply_message`,
/// shared by the full-screen TUI and `--plain`; the heard-by snapshot must
/// still reach `apply_heard_by` through it, callsign checks included.
#[tokio::test]
async fn apply_message_routes_heard_by_snapshot() {
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    assert!(app.heard_by.is_none());
    let snap = snapshot(
        vec![
            row("G4AAA", Some(-10), Some(7_644), 14_075_123, CHECKED),
            row("EVIL\u{1b}[31m", Some(-1), None, 14_075_000, CHECKED),
        ],
        true,
    );
    app.apply_message(crate::tui_runner::TuiMessage::HeardBy(snap))
        .await;
    let stored = app.heard_by.as_ref().unwrap().last_good.as_ref().unwrap();
    let calls: Vec<&str> = stored.rows.iter().map(|r| r.callsign.as_str()).collect();
    assert_eq!(calls, vec!["G4AAA"]);
}

#[test]
fn callsign_rule_table() {
    for (raw, want) in [
        ("G4AAA", Some("G4AAA")),
        (" ja1bbb ", Some("JA1BBB")),
        ("K1DDD-1", Some("K1DDD-1")),
        ("VE3/G4AAA", Some("VE3/G4AAA")),
        ("ABCDEFGHIJKLMNOPQRST", Some("ABCDEFGHIJKLMNOPQRST")),
        ("ABCDEFGHIJKLMNOPQRSTU", None),
        ("", None),
        ("   ", None),
        ("EVIL\u{1b}[31m", None),
        ("A B", None),
        ("É1A", None),
    ] {
        assert_eq!(sanitize_receiver_callsign(raw).as_deref(), want, "{raw:?}");
    }
}

#[test]
fn rows_sort_farthest_first_unknown_last() {
    let mut rows = vec![
        row("W5FFF", Some(-21), None, 14_075_110, 100),
        row("AAA", None, None, 14_075_110, 200),
        row("G4AAA", Some(-10), Some(7_644), 14_075_123, 100),
        row("JA1BBB", Some(-18), Some(10_354), 14_075_130, 50),
        row("BBB", None, Some(7_644), 14_075_123, 100),
        row("CCC", None, Some(7_644), 14_075_123, 150),
    ];
    sort_rows(&mut rows);
    let calls: Vec<&str> = rows.iter().map(|r| r.callsign.as_str()).collect();
    assert_eq!(calls, vec!["JA1BBB", "CCC", "BBB", "G4AAA", "AAA", "W5FFF"]);
}

#[test]
fn format_km_and_age() {
    assert_eq!(format_km(Some(10_354)), "10,354 km");
    assert_eq!(format_km(Some(7_644)), "7,644 km");
    assert_eq!(format_km(Some(999)), "999 km");
    assert_eq!(format_km(Some(1_000_000)), "1,000,000 km");
    assert_eq!(format_km(Some(0)), "0 km");
    assert_eq!(format_km(None), "—");
    let now = at(CHECKED);
    assert_eq!(format_age(at(CHECKED), now), "<1 min");
    assert_eq!(format_age(at(CHECKED - 59), now), "<1 min");
    assert_eq!(format_age(at(CHECKED - 60), now), "1 min");
    assert_eq!(format_age(at(CHECKED - 29 * 60 - 59), now), "29 min");
    assert_eq!(
        format_age(at(CHECKED + 600), now),
        "<1 min",
        "future counts as <1 min"
    );
    assert_eq!(format_snr(Some(-18)), "-18");
    assert_eq!(format_snr(None), "—");
}

#[test]
fn view_filters_band_and_window() {
    let snap = snapshot(edge_rows(), true);
    let now = at(CHECKED + 30);
    let view = HeardByView::build(&snap, Some(14_074_000), now);
    let calls: Vec<&str> = view
        .rows_on_band
        .iter()
        .map(|r| r.callsign.as_str())
        .collect();
    assert_eq!(calls, vec!["JA1BBB", "G4AAA", "K1DDD-1", "VE3CCC", "W5FFF"]);
    assert_eq!(view.other_band_count, 1);
    assert_eq!(view.band_name, Some("20m"));
    let lines: Vec<String> = view.rows_on_band.iter().map(|r| row_line(r, now)).collect();
    assert_eq!(
        lines,
        vec![
            " JA1BBB                 -18   10,354 km    2 min",
            " G4AAA                  -10    7,644 km    1 min",
            " K1DDD-1                 -5    2,427 km   <1 min",
            " VE3CCC                   —    1,944 km    6 min",
            " W5FFF                  -21           —    2 min",
        ]
    );
    assert_eq!(
        header_line(),
        " Call                   SNR    Distance    Heard"
    );

    // Unknown dial: every band listed, no other-band count.
    let all = HeardByView::build(&snap, None, now);
    assert_eq!(all.rows_on_band.len(), 6);
    assert_eq!(all.other_band_count, 0);
    assert_eq!(all.band_name, None);

    // 40m dial: DL4EEE listed, the five 20m rows counted.
    let forty = HeardByView::build(&snap, Some(7_074_000), now);
    assert_eq!(forty.rows_on_band.len(), 1);
    assert_eq!(forty.other_band_count, 5);

    // Window: VE3CCC (19:43:00) is 1,800 s old at 20:13:00 and stays;
    // one second later it drops out.
    let edge = at(1_797_968_580 + HEARD_BY_WINDOW_SECS);
    let kept = HeardByView::build(&snap, Some(14_074_000), edge);
    assert!(kept.rows_on_band.iter().any(|r| r.callsign == "VE3CCC"));
    let later = HeardByView::build(
        &snap,
        Some(14_074_000),
        at(1_797_968_581 + HEARD_BY_WINDOW_SECS),
    );
    assert!(!later.rows_on_band.iter().any(|r| r.callsign == "VE3CCC"));
}

#[test]
fn status_line_table() {
    let now = at(CHECKED + 120);
    let off = status_line(None, Some("20m"), now);
    assert_eq!(
        off,
        OFF_TEXT.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    );

    let idle = HeardBySnapshot {
        last_good: None,
        unavailable_since: None,
        transmitted_recently: false,
    };
    assert_eq!(
        status_line(Some(&idle), Some("20m"), now),
        vec![
            "No transmission in the last 30 min, so pancetta has not asked",
            "PSKReporter. Transmit, then open this view again.",
        ]
    );
    let waiting = HeardBySnapshot {
        transmitted_recently: true,
        ..idle.clone()
    };
    assert_eq!(
        status_line(Some(&waiting), Some("20m"), now),
        vec!["Waiting for the first PSKReporter reply (at most one query per 5 min)."]
    );

    let fresh = snapshot(edge_rows(), true);
    assert_eq!(
        status_line(Some(&fresh), Some("20m"), now),
        vec!["Checked 2 min ago (19:49 UTC) · 20m · last 30 min"]
    );
    assert_eq!(
        status_line(Some(&fresh), Some("20m"), at(CHECKED + 30)),
        vec!["Checked just now (19:49 UTC) · 20m · last 30 min"]
    );
    assert_eq!(
        status_line(Some(&fresh), None, now),
        vec!["Checked 2 min ago (19:49 UTC) · last 30 min"]
    );
    let paused = snapshot(edge_rows(), false);
    assert_eq!(
        status_line(Some(&paused), Some("20m"), now),
        vec!["Checked 2 min ago (19:49 UTC) · 20m · paused until you transmit"]
    );
    let mut down = snapshot(edge_rows(), true);
    down.unavailable_since = Some(at(CHECKED + 300));
    assert_eq!(
        status_line(Some(&down), Some("20m"), at(CHECKED + 420)),
        vec!["PSKReporter unavailable · showing the reply from 7 min ago (19:49 UTC)"]
    );
    let down_empty = HeardBySnapshot {
        last_good: None,
        unavailable_since: Some(at(CHECKED)),
        transmitted_recently: true,
    };
    assert_eq!(
        status_line(Some(&down_empty), Some("20m"), now),
        vec!["PSKReporter unavailable · no reports yet"]
    );
    assert_eq!(
        empty_line(Some("20m")),
        "Nobody has reported your signal on 20m in the last 30 min."
    );
    assert_eq!(
        footer_line(1),
        " +1 on other bands · reports from pskreporter.info, display only"
    );
    assert_eq!(
        footer_line(0),
        " Reports from pskreporter.info. Display only: nothing here changes TX."
    );
}
