//! PAN-569: the heard-by summary on the TX strip.
use crate::app::{App, TxQueueItem};
use crate::heard_by::{summary, HeardByReply, HeardByRow, HeardBySnapshot, StripSummary};
use crate::ui::view_render_tests::{default_app, render_app, row_text};
use pancetta_core::time::UtcTimestamp;

/// 19:49:00 UTC, the fixture's check time.
const CHECKED: i64 = 1_797_968_940;

fn at(secs: i64) -> UtcTimestamp {
    UtcTimestamp::from_second(secs).expect("in range")
}

fn row(call: &str, km: Option<u32>, hz: u64, heard: i64) -> HeardByRow {
    HeardByRow {
        callsign: call.to_string(),
        snr_db: Some(-10),
        distance_km: km,
        frequency_hz: hz,
        heard_at: at(heard),
    }
}

/// The ticket's scenario: G4AAA and JA1BBB on 20m.
fn scenario(transmitted: bool) -> HeardBySnapshot {
    HeardBySnapshot {
        last_good: Some(HeardByReply {
            checked_at: at(CHECKED),
            rows: vec![
                row("JA1BBB", Some(10_354), 14_075_130, CHECKED - 120),
                row("G4AAA", Some(7_644), 14_075_123, CHECKED - 60),
            ],
            total: 2,
        }),
        unavailable_since: None,
        transmitted_recently: transmitted,
    }
}

fn info(text: &str) -> Option<StripSummary> {
    Some(StripSummary {
        text: text.to_string(),
        unavailable: false,
    })
}

const DIAL_20M: Option<u64> = Some(14_074_000);

#[test]
fn summary_rules_table() {
    let now = at(CHECKED + 120);
    // Off.
    assert_eq!(summary(None, DIAL_20M, now), None);
    // Unavailable while transmitting recently.
    let mut down = scenario(true);
    down.unavailable_since = Some(at(CHECKED + 60));
    assert_eq!(
        summary(Some(&down), DIAL_20M, now),
        Some(StripSummary {
            text: "PSKReporter unavailable".to_string(),
            unavailable: true,
        })
    );
    // No reply yet.
    let waiting = HeardBySnapshot {
        last_good: None,
        unavailable_since: None,
        transmitted_recently: true,
    };
    assert_eq!(summary(Some(&waiting), DIAL_20M, now), None);
    // Not transmitting and nothing in the window left.
    let stale = scenario(false);
    assert_eq!(summary(Some(&stale), DIAL_20M, at(CHECKED + 3_600)), None);
    // Not transmitting but reports still in the window: shown.
    assert_eq!(
        summary(Some(&stale), DIAL_20M, now),
        info("heard by 2, best 10,354 km")
    );
    // The scenario.
    assert_eq!(
        summary(Some(&scenario(true)), DIAL_20M, now),
        info("heard by 2, best 10,354 km")
    );
    // No usable distance.
    let mut no_km = scenario(true);
    for r in &mut no_km.last_good.as_mut().unwrap().rows {
        r.distance_km = None;
    }
    assert_eq!(summary(Some(&no_km), DIAL_20M, now), info("heard by 2"));
    // Nobody on this band.
    let mut nobody = scenario(true);
    nobody.last_good.as_mut().unwrap().rows.clear();
    assert_eq!(summary(Some(&nobody), DIAL_20M, now), info("heard by 0"));
    // Twelve receivers, best 9,400 km (the ticket's example).
    let mut twelve = scenario(true);
    let rows = &mut twelve.last_good.as_mut().unwrap().rows;
    rows.clear();
    for i in 0..12u32 {
        rows.push(row(
            &format!("K{i}AA"),
            Some(9_400 - i * 100),
            14_075_000,
            CHECKED,
        ));
    }
    assert_eq!(
        summary(Some(&twelve), DIAL_20M, now),
        info("heard by 12, best 9,400 km")
    );
}

#[test]
fn summary_counts_only_the_dial_band() {
    let now = at(CHECKED + 120);
    let mut snap = scenario(true);
    snap.last_good
        .as_mut()
        .unwrap()
        .rows
        .push(row("DL4EEE", Some(12_000), 7_075_000, CHECKED));
    assert_eq!(
        summary(Some(&snap), DIAL_20M, now),
        info("heard by 2, best 10,354 km")
    );
    assert_eq!(
        summary(Some(&snap), Some(7_074_000), now),
        info("heard by 1, best 12,000 km")
    );
    // An unknown dial counts every band.
    assert_eq!(
        summary(Some(&snap), None, now),
        info("heard by 3, best 12,000 km")
    );
}

async fn strip_app(snapshot: Option<HeardBySnapshot>) -> App {
    let mut app = default_app().await;
    app.station_info.operating_frequency = 14.074;
    if let Some(s) = snapshot {
        app.apply_heard_by(s);
    }
    app
}

/// The TX strip row (`▶ NOW` or `TX NOW`) of an 80×24 render.
fn strip_row(app: &App, width: u16) -> (u16, String) {
    let buf = render_app(app, width, 24);
    (0..buf.area.height)
        .map(|y| (y, row_text(&buf, y)))
        .find(|(_, text)| text.contains("QUEUED"))
        .expect("the TX strip is drawn")
}

#[tokio::test]
async fn summary_is_flush_right_when_it_fits() {
    let app = strip_app(Some(scenario(true))).await;
    let (_, text) = crate::render_time::with_utc(at(CHECKED + 120), || strip_row(&app, 80));
    assert_eq!(
        text,
        "▶ NOW: (idle)   ⋯ QUEUED: (none)                      heard by 2, best 10,354 km"
    );
}

#[tokio::test]
async fn summary_is_dropped_when_the_strip_is_full() {
    let mut app = strip_app(Some(scenario(true))).await;
    app.tx_queued = (0..3)
        .map(|i| TxQueueItem {
            text: format!("CQ K5TEST EM12 {i}"),
            freq_hz: 1_500.0 + f64::from(i),
            qso_id: None,
            deferred: true,
        })
        .collect();
    let mut off = strip_app(None).await;
    off.tx_queued = app.tx_queued.clone();
    let now = at(CHECKED + 120);
    let (_, with) = crate::render_time::with_utc(now, || strip_row(&app, 80));
    let (_, without) = crate::render_time::with_utc(now, || strip_row(&off, 80));
    assert!(!with.contains("heard by"), "{with}");
    assert_eq!(with, without);
}

#[tokio::test]
async fn unavailable_summary_uses_the_warning_token() {
    let mut snap = scenario(true);
    snap.unavailable_since = Some(at(CHECKED + 60));
    let app = strip_app(Some(snap)).await;
    let buf = crate::render_time::with_utc(at(CHECKED + 120), || render_app(&app, 80, 24));
    let y = (0..buf.area.height)
        .find(|&y| row_text(&buf, y).contains("QUEUED"))
        .unwrap();
    let text = row_text(&buf, y);
    assert!(
        text.ends_with("                         PSKReporter unavailable"),
        "{text}"
    );
    let start = (80 - "PSKReporter unavailable".len()) as u16;
    for x in start..80 {
        let cell = &buf[(x, y)];
        assert_eq!(Some(cell.fg), app.theme.warning.fg, "cell {x}");
    }
    let ok = strip_app(Some(scenario(true))).await;
    let buf = crate::render_time::with_utc(at(CHECKED + 120), || render_app(&ok, 80, 24));
    assert_eq!(Some(buf[(79, y)].fg), ok.theme.info.fg);
}

#[tokio::test]
async fn strip_is_unchanged_when_heard_by_is_off() {
    let off = strip_app(None).await;
    let (_, text) = strip_row(&off, 80);
    assert_eq!(
        text,
        "▶ NOW: (idle)   ⋯ QUEUED: (none)                                                "
    );
    // A snapshot with nothing to say (no reply, not transmitting) draws the
    // same strip, cell for cell.
    let quiet = strip_app(Some(HeardBySnapshot {
        last_good: None,
        unavailable_since: None,
        transmitted_recently: false,
    }))
    .await;
    let now = at(CHECKED + 120);
    let a = crate::render_time::with_utc(now, || render_app(&off, 80, 24));
    let b = crate::render_time::with_utc(now, || render_app(&quiet, 80, 24));
    let (y, _) = strip_row(&off, 80);
    for x in 0..80 {
        assert_eq!(a[(x, y)], b[(x, y)], "cell {x}");
    }
}
