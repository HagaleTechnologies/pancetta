use super::tests::{app, labels, snapshot};
use super::*;

#[tokio::test]
async fn fast_hint_says_clock_fast_or_audio_delay() {
    let mut app = app().await;
    let mut state = snapshot(&[]);
    state.clock = ClockState::Unreachable;
    state.decode_clock_hint = Some(DecodeClockHint {
        offset_ds: 11,
        stations: 15,
    });
    app.station_readiness = Some(state);
    let rendered = labels(&app);
    assert!(rendered
        .iter()
        .any(|label| label == "⚠ CLOCK FAST OR AUDIO DELAY ~1.1s"));
    assert!(rendered.iter().any(|label| label == "⚠ CLOCK UNVERIFIED"));
    let item = readiness_items(&app)
        .into_iter()
        .find(|item| item.key == ReadinessKey::DecodeClockHint)
        .unwrap();
    assert_eq!(item.severity, Severity::Warning);
    assert_eq!(item.detail, "Decodes suggest the clock is off by about 1.1 s — signals from 15 stations arrive 1.1 s late, so this computer's clock looks fast or the audio input is delayed. This is only a hint, and pancetta does not change the clock or TX timing.");
    assert_eq!(verdict(&app), Verdict::Ready);
    assert_eq!(app.acknowledge_readiness(), 2);
    assert!(!readiness_items(&app)
        .into_iter()
        .find(|item| item.key == ReadinessKey::DecodeClockHint)
        .unwrap()
        .is_visible());
}

#[tokio::test]
async fn slow_hint_says_clock_slow() {
    let mut app = app().await;
    let mut state = snapshot(&[]);
    state.decode_clock_hint = Some(DecodeClockHint {
        offset_ds: -9,
        stations: 12,
    });
    app.station_readiness = Some(state);
    let item = readiness_items(&app)
        .into_iter()
        .find(|item| item.key == ReadinessKey::DecodeClockHint)
        .unwrap();
    assert_eq!(item.label, "⚠ CLOCK SLOW ~0.9s");
    assert!(item
        .detail
        .contains("this computer's clock looks slow. An audio delay cannot make signals early"));
}

#[tokio::test]
async fn no_hint_paints_nothing_new() {
    let mut app = app().await;
    app.station_readiness = Some(snapshot(&[]));
    assert!(!readiness_items(&app)
        .iter()
        .any(|item| item.key == ReadinessKey::DecodeClockHint));
}

#[tokio::test]
async fn ack_survives_a_changed_offset() {
    let mut app = app().await;
    let mut state = snapshot(&[]);
    state.decode_clock_hint = Some(DecodeClockHint {
        offset_ds: 11,
        stations: 8,
    });
    app.station_readiness = Some(state);
    app.acknowledge_readiness();
    app.station_readiness.as_mut().unwrap().decode_clock_hint = Some(DecodeClockHint {
        offset_ds: 14,
        stations: 15,
    });
    let item = readiness_items(&app)
        .into_iter()
        .find(|item| item.key == ReadinessKey::DecodeClockHint)
        .unwrap();
    assert!(item.acknowledged);
}

#[tokio::test]
async fn hint_follows_clock_unverified_and_fits_80_columns() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut app = app().await;
    let mut state = snapshot(&[]);
    state.clock = ClockState::Unreachable;
    state.decode_clock_hint = Some(DecodeClockHint {
        offset_ds: 11,
        stations: 15,
    });
    app.station_readiness = Some(state);
    let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
    terminal
        .draw(|f| crate::ui::readiness_strip::render_readiness_strip(f, f.area(), &app))
        .unwrap();
    let strip: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(
        strip.contains("⚠ CLOCK UNVERIFIED  ⚠ CLOCK FAST OR AUDIO DELAY ~1.1s"),
        "{strip}"
    );
    assert!(!strip.contains('…'), "{strip}");
}

#[tokio::test]
async fn shift_s_shows_the_hint_detail() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut app = app().await;
    let mut state = snapshot(&[]);
    state.decode_clock_hint = Some(DecodeClockHint {
        offset_ds: 11,
        stations: 15,
    });
    app.station_readiness = Some(state);
    let mut terminal = Terminal::new(TestBackend::new(90, 25)).unwrap();
    terminal
        .draw(|f| crate::ui::render_health_panel(f, f.area(), &app))
        .unwrap();
    let panel: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(
        panel.contains("Decodes suggest the clock is off by about 1.1 s"),
        "{panel}"
    );
}
