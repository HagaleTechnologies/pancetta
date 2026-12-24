// PAN-569: Shift+Y opens the heard-by view; Y and Esc close it; arrows
// scroll; Shift+Q still stops and `k` still aborts from inside it.
use super::key_tests::{banner, key, key_shift, make_runner};
use super::*;
use crate::app::ActivePanel;
use crate::heard_by::{HeardByReply, HeardByRow, HeardBySnapshot};
use pancetta_core::time::UtcTimestamp;

/// 19:49:00 UTC, the fixture's check time.
const CHECKED: i64 = 1_797_968_940;

fn at(secs: i64) -> UtcTimestamp {
    UtcTimestamp::from_second(secs).expect("in range")
}

/// `n` rows on 20m, heard relative to now so they stay in the window.
fn snapshot_with(n: usize) -> HeardBySnapshot {
    let now = UtcTimestamp::now();
    let rows = (0..n)
        .map(|i| HeardByRow {
            callsign: format!("K{i}AAA"),
            snr_db: Some(-10),
            distance_km: Some(9_000 - i as u32),
            frequency_hz: 14_075_000,
            heard_at: now - jiff::SignedDuration::from_secs(60),
        })
        .collect();
    HeardBySnapshot {
        last_good: Some(HeardByReply {
            checked_at: now,
            rows,
            total: n,
        }),
        unavailable_since: None,
        transmitted_recently: true,
    }
}

fn esc() -> KeyEvent {
    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
}

fn arrow(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn shift_y_asks_for_a_refresh_and_shows_saved_reports() {
    let (mut r, cmd_rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.station_info.operating_frequency = 14.074;
        a.apply_heard_by(HeardBySnapshot {
            last_good: Some(HeardByReply {
                checked_at: at(CHECKED),
                rows: vec![
                    HeardByRow {
                        callsign: "JA1BBB".into(),
                        snr_db: Some(-18),
                        distance_km: Some(10_354),
                        frequency_hz: 14_075_130,
                        heard_at: at(1_797_968_820),
                    },
                    HeardByRow {
                        callsign: "G4AAA".into(),
                        snr_db: Some(-10),
                        distance_km: Some(7_644),
                        frequency_hz: 14_075_123,
                        heard_at: at(1_797_968_880),
                    },
                ],
                total: 2,
            }),
            unavailable_since: None,
            transmitted_recently: true,
        });
    }
    r.handle_key_event(key_shift('Y')).await.unwrap();
    assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::RefreshHeardBy)));
    assert!(cmd_rx.try_recv().is_err(), "exactly one command");
    let mut a = app.write().await;
    assert!(a.show_heard_by);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    crate::render_time::with_utc(at(CHECKED + 120), || {
        term.draw(|f| draw_frame(f, &mut a)).unwrap();
    });
    let buf = term.backend().buffer().clone();
    let text: Vec<String> = (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect();
    assert!(
        text[3].contains("Checked 2 min ago (19:49 UTC)"),
        "{}",
        text[3]
    );
    assert!(
        text[6].contains("JA1BBB") && text[6].contains("4 min"),
        "{}",
        text[6]
    );
    assert!(
        text[7].contains("G4AAA") && text[7].contains("3 min"),
        "{}",
        text[7]
    );
}

#[tokio::test]
async fn shift_y_opens_from_every_panel() {
    for panel in [
        ActivePanel::BandActivity,
        ActivePanel::QsoStatus,
        ActivePanel::Callers,
        ActivePanel::DxHunter,
        ActivePanel::TxPlacement,
    ] {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.active_panel = panel;
        r.handle_key_event(key_shift('Y')).await.unwrap();
        assert!(app.read().await.show_heard_by, "{panel:?}");
    }
}

#[tokio::test]
async fn y_and_esc_close() {
    for close in [key_shift('Y'), key('Y'), esc()] {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_key_event(key_shift('Y')).await.unwrap();
        assert!(app.read().await.show_heard_by);
        r.handle_key_event(close).await.unwrap();
        assert!(!app.read().await.show_heard_by, "{close:?}");
    }
}

#[tokio::test]
async fn arrows_scroll() {
    let (mut r, _cmd_rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.station_info.operating_frequency = 14.074;
        a.apply_heard_by(snapshot_with(40));
    }
    r.handle_key_event(key_shift('Y')).await.unwrap();
    assert_eq!(app.read().await.heard_by_scroll, 0);
    r.handle_key_event(arrow(KeyCode::Down)).await.unwrap();
    r.handle_key_event(arrow(KeyCode::Down)).await.unwrap();
    assert_eq!(app.read().await.heard_by_scroll, 2);
    r.handle_key_event(arrow(KeyCode::Up)).await.unwrap();
    assert_eq!(app.read().await.heard_by_scroll, 1);
    for _ in 0..100 {
        r.handle_key_event(arrow(KeyCode::Down)).await.unwrap();
    }
    let max = app.read().await.heard_by_scroll;
    assert!(
        max > 1 && max < 40,
        "clamped to the rows that do not fit: {max}"
    );
    for _ in 0..100 {
        r.handle_key_event(arrow(KeyCode::Up)).await.unwrap();
    }
    assert_eq!(app.read().await.heard_by_scroll, 0);
    // A short list does not scroll.
    let (mut r, _cmd_rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.station_info.operating_frequency = 14.074;
        a.apply_heard_by(snapshot_with(2));
    }
    r.handle_key_event(key_shift('Y')).await.unwrap();
    r.handle_key_event(arrow(KeyCode::Down)).await.unwrap();
    assert_eq!(app.read().await.heard_by_scroll, 0);
}

#[tokio::test]
async fn shift_q_stops_from_the_heard_by_view() {
    let (mut r, cmd_rx, app) = make_runner().await;
    app.write().await.apply_heard_by(snapshot_with(2));
    r.handle_key_event(key_shift('Y')).await.unwrap();
    assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::RefreshHeardBy)));
    r.handle_key_event(key_shift('Q')).await.unwrap();
    assert!(matches!(
        cmd_rx.try_recv(),
        Ok(TuiCommand::OperatorEmergencyStop)
    ));
    assert!(app.read().await.stopped_by_operator);
}

#[tokio::test]
async fn heard_by_off_sends_no_command() {
    let (mut r, cmd_rx, app) = make_runner().await;
    assert!(app.read().await.heard_by.is_none());
    r.handle_key_event(key_shift('Y')).await.unwrap();
    assert!(app.read().await.show_heard_by, "the off text is shown");
    assert!(
        cmd_rx.try_recv().is_err(),
        "no command while heard-by is off"
    );
}

#[tokio::test]
async fn bare_k_aborts_through_the_heard_by_view() {
    let (mut r, cmd_rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
        a.show_heard_by = true;
    }
    r.handle_key_event(key('k')).await.unwrap();
    assert!(
        matches!(cmd_rx.try_recv(), Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"),
        "k aborts the selected QSO from the heard-by view, as from every info overlay"
    );
    assert!(app.read().await.show_heard_by);
}
