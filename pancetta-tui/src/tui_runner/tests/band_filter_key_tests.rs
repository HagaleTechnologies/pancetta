// PAN-566. Band Activity filter keys: `n` cycles the preset, `Shift+N` opens
// the text prompt, `Esc` clears; Space acts on the visible row; the filter is
// display only and sends no command.
use super::key_tests::{key, key_shift, make_runner};
use super::*;
use crate::app::{ActivePanel, DecodedMessageView};
use crate::band_filter::BandFilterPreset;

const NEEDED: [&str; 4] = ["A71BB", "3B8AA", "ZL1ABC", "VK2XYZ"];

fn view(call: &str, needed: bool) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: pancetta_core::time::UtcTimestamp::now(),
        frequency: 14_074_000.0,
        mode: "FT8".to_string(),
        snr: -10,
        delta_time: 0.0,
        delta_freq: 1500.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: format!("CQ {call} FN42"),
        distance: None,
        bearing: None,
        slot_parity: None,
        is_directed_at_us: false,
        worked_before: false,
        needed,
        atno: false,
        band_needed: false,
        priority_score: None,
        priority_factors: None,
        is_own_tx: false,
        external: false,
    }
}

/// Band Activity focused with 30 rows, 4 needed. Newest first, the needed
/// rows sit at unfiltered indices that differ from their filtered ones.
async fn thirty_rows(app: &Arc<RwLock<App>>) {
    let mut a = app.write().await;
    a.active_panel = ActivePanel::BandActivity;
    let mut needed = NEEDED.iter();
    for i in 0..26 {
        a.add_decoded_message(view(&format!("W{i}AB"), false))
            .await
            .unwrap();
        if i % 6 == 2 {
            if let Some(call) = needed.next() {
                a.add_decoded_message(view(call, true)).await.unwrap();
            }
        }
    }
    assert_eq!(a.decoded_messages.len(), 30);
}

fn shown(app: &App) -> Vec<String> {
    app.displayed_messages()
        .iter()
        .map(|m| m.call_sign.clone().unwrap_or_default())
        .collect()
}

fn top_border(app: &App) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(48, 12)).unwrap();
    term.draw(|f| crate::ui::band_activity::render_band_activity(f, f.area(), app).unwrap())
        .unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.width).map(|x| buf[(x, 0)].symbol()).collect()
}

fn down() -> KeyEvent {
    KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
}

fn esc() -> KeyEvent {
    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
}

fn enter() -> KeyEvent {
    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
}

#[tokio::test]
async fn n_selects_needed_and_shows_four_of_thirty() {
    let (mut r, _rx, app) = make_runner().await;
    thirty_rows(&app).await;
    r.handle_key_event(key('n')).await.unwrap();
    let a = app.read().await;
    assert_eq!(a.band_filter.preset, BandFilterPreset::Needed);
    assert_eq!(a.displayed_messages().len(), 4);
    assert_eq!(a.status_message(), "Band Activity filter: needed");
    let top = top_border(&a);
    assert!(top.starts_with("┌Band Activity — needed 4/30─"), "{top}");
}

#[tokio::test]
async fn n_cycles_all_needed_not_worked_cq_only() {
    let (mut r, _rx, app) = make_runner().await;
    thirty_rows(&app).await;
    let mut seen = Vec::new();
    for _ in 0..4 {
        r.handle_key_event(key('n')).await.unwrap();
        let a = app.read().await;
        seen.push((a.band_filter.preset, a.status_message().to_string()));
    }
    assert_eq!(
        seen,
        vec![
            (
                BandFilterPreset::Needed,
                "Band Activity filter: needed".into()
            ),
            (
                BandFilterPreset::NotWorked,
                "Band Activity filter: not worked on this band".into()
            ),
            (
                BandFilterPreset::CqOnly,
                "Band Activity filter: CQ only".into()
            ),
            (BandFilterPreset::All, "Band Activity filter: off".into()),
        ]
    );
}

#[tokio::test]
async fn typing_dl_keeps_only_the_dl_rows() {
    let (mut r, _rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.active_panel = ActivePanel::BandActivity;
        for c in ["DL1ABC", "DL2XYZ", "K1ABC"] {
            a.add_decoded_message(view(c, false)).await.unwrap();
        }
    }
    r.handle_key_event(key_shift('N')).await.unwrap();
    assert!(app.read().await.band_filter_prompt.visible);
    assert_eq!(
        app.read().await.status_message(),
        "Filter Band Activity: type part of a call, grid or entity"
    );
    r.handle_key_event(key('d')).await.unwrap();
    r.handle_key_event(key('l')).await.unwrap();
    r.handle_key_event(enter()).await.unwrap();
    let a = app.read().await;
    assert!(!a.band_filter_prompt.visible, "Enter closes the prompt");
    assert_eq!(a.band_filter.text, "dl");
    let mut calls = shown(&a);
    calls.sort();
    assert_eq!(calls, vec!["DL1ABC", "DL2XYZ"]);
}

#[tokio::test]
async fn space_calls_the_second_visible_needed_row() {
    let (mut r, rx, app) = make_runner().await;
    thirty_rows(&app).await;
    r.handle_key_event(key('n')).await.unwrap();
    {
        let a = app.read().await;
        assert_eq!(shown(&a)[1], "ZL1ABC");
        let raw_idx = a
            .decoded_messages
            .iter()
            .rev()
            .position(|m| m.call_sign.as_deref() == Some("ZL1ABC"))
            .unwrap();
        assert_ne!(raw_idx, 1, "unfiltered index differs from the visible one");
    }
    r.handle_key_event(down()).await.unwrap();
    r.handle_key_event(key(' ')).await.unwrap();
    let mut called = None;
    while let Ok(cmd) = rx.try_recv() {
        if let TuiCommand::CallStation { callsign, .. } = cmd {
            called = Some(callsign);
        }
    }
    assert_eq!(called.as_deref(), Some("ZL1ABC"));
}

#[tokio::test]
async fn esc_clears_the_filter_and_its_label() {
    let (mut r, _rx, app) = make_runner().await;
    thirty_rows(&app).await;
    r.handle_key_event(key('n')).await.unwrap();
    r.handle_key_event(esc()).await.unwrap();
    {
        let a = app.read().await;
        assert_eq!(a.displayed_messages().len(), 30);
        assert_eq!(a.status_message(), "Band Activity filter cleared");
        assert!(!a.band_filter.is_active());
        let top = top_border(&a);
        let rest = top.strip_prefix("┌Band Activity─").expect(&top);
        assert!(!rest.contains('—'), "no label: {top}");
        assert!(!rest.contains("needed"), "no label: {top}");
    }
    // Cycling from CQ only back to all clears it too.
    for _ in 0..4 {
        r.handle_key_event(key('n')).await.unwrap();
    }
    let a = app.read().await;
    assert_eq!(a.band_filter.preset, BandFilterPreset::All);
    assert_eq!(a.displayed_messages().len(), 30);
    assert!(top_border(&a).starts_with("┌Band Activity─"));
}

#[tokio::test]
async fn esc_unzooms_before_it_clears() {
    let (mut r, _rx, app) = make_runner().await;
    thirty_rows(&app).await;
    r.handle_key_event(key('n')).await.unwrap();
    app.write().await.zoomed = true;
    r.handle_key_event(esc()).await.unwrap();
    {
        let a = app.read().await;
        assert!(!a.zoomed);
        assert_eq!(a.band_filter.preset, BandFilterPreset::Needed);
    }
    app.write().await.stopped_by_operator = true;
    r.handle_key_event(esc()).await.unwrap();
    {
        let a = app.read().await;
        assert!(!a.stopped_by_operator);
        assert_eq!(a.band_filter.preset, BandFilterPreset::Needed);
    }
    r.handle_key_event(esc()).await.unwrap();
    assert_eq!(app.read().await.band_filter.preset, BandFilterPreset::All);
}

#[tokio::test]
async fn focus_hint_outside_band_activity() {
    let (mut r, rx, app) = make_runner().await;
    thirty_rows(&app).await;
    app.write().await.active_panel = ActivePanel::Callers;
    for k in [key('n'), key_shift('N')] {
        r.handle_key_event(k).await.unwrap();
        let a = app.read().await;
        assert_eq!(a.band_filter.preset, BandFilterPreset::All);
        assert!(!a.band_filter_prompt.visible);
        assert_eq!(
            a.status_message(),
            "Focus Band Activity (1 or Tab) to filter it"
        );
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn prompt_cancel_restores_text_and_cursor() {
    let (mut r, _rx, app) = make_runner().await;
    thirty_rows(&app).await;
    // Text "W2" kept from an earlier prompt, cursor on the second row.
    r.handle_key_event(key_shift('N')).await.unwrap();
    for c in ['w', '2'] {
        r.handle_key_event(key(c)).await.unwrap();
    }
    r.handle_key_event(enter()).await.unwrap();
    r.handle_key_event(down()).await.unwrap();
    let (text, focused) = {
        let a = app.read().await;
        (a.band_filter.text.clone(), a.focused_callsign())
    };
    assert_eq!(text, "w2");
    let focused = focused.expect("a focused row");
    // Reopen and type something that hides the focused station.
    r.handle_key_event(key_shift('N')).await.unwrap();
    for c in ['z', 'l'] {
        r.handle_key_event(key(c)).await.unwrap();
    }
    assert_ne!(app.read().await.focused_callsign(), Some(focused.clone()));
    r.handle_key_event(esc()).await.unwrap();
    let a = app.read().await;
    assert!(!a.band_filter_prompt.visible);
    assert_eq!(a.band_filter.text, "w2");
    assert_eq!(a.focused_callsign(), Some(focused.clone()));
    assert_eq!(a.get_selected_station().map(|(c, _, _)| c), Some(focused));
}

#[tokio::test]
async fn prompt_caps_text_at_twenty_characters() {
    let (mut r, _rx, app) = make_runner().await;
    thirty_rows(&app).await;
    r.handle_key_event(key_shift('N')).await.unwrap();
    for c in "abcdefghijklmnopqrstuvwxyz".chars() {
        r.handle_key_event(key(c)).await.unwrap();
    }
    assert_eq!(app.read().await.band_filter.text, "abcdefghijklmnopqrst");
    r.handle_key_event(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
        .await
        .unwrap();
    assert_eq!(app.read().await.band_filter.text, "abcdefghijklmnopqrs");
}

#[tokio::test]
async fn lowercase_q_matches_and_shift_q_still_stops() {
    let (mut r, rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.active_panel = ActivePanel::BandActivity;
        for c in ["K1QQQ", "W1AW"] {
            a.add_decoded_message(view(c, false)).await.unwrap();
        }
    }
    r.handle_key_event(key_shift('N')).await.unwrap();
    r.handle_key_event(key('q')).await.unwrap();
    {
        let a = app.read().await;
        assert!(a.band_filter_prompt.visible, "q is text, not quit");
        assert_eq!(shown(&a), vec!["K1QQQ"]);
    }
    r.handle_key_event(key_shift('Q')).await.unwrap();
    assert!(app.read().await.stopped_by_operator);
    let mut stopped = false;
    while let Ok(cmd) = rx.try_recv() {
        stopped |= matches!(cmd, TuiCommand::OperatorEmergencyStop);
    }
    assert!(stopped, "Shift+Q stops the station from inside the prompt");
}

#[tokio::test]
async fn filter_keys_send_no_command() {
    let (mut r, rx, app) = make_runner().await;
    thirty_rows(&app).await;
    let decodes = app.read().await.decoded_messages.len();
    for k in [
        key('n'),
        key('n'),
        key_shift('N'),
        key('z'),
        key('l'),
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        enter(),
        key_shift('N'),
        key('x'),
        esc(),
        esc(),
    ] {
        r.handle_key_event(k).await.unwrap();
    }
    assert!(rx.try_recv().is_err(), "the filter is display only");
    assert_eq!(app.read().await.decoded_messages.len(), decodes);
}

struct FlipNeed(std::sync::atomic::AtomicBool);

impl crate::dx_need::DxNeedLookup for FlipNeed {
    fn lookup_need(
        &self,
        call: &str,
        _: Option<&'static str>,
        _: Option<&str>,
        _: Option<&str>,
        _: f64,
        _: Option<&str>,
    ) -> crate::dx_need::DxNeedStatus {
        let flipped = self.0.load(std::sync::atomic::Ordering::Relaxed);
        crate::dx_need::DxNeedStatus {
            dxcc_needed: (call == "ZL1ABC" && flipped).then_some(false),
            ..Default::default()
        }
    }
}

#[tokio::test]
async fn need_verdict_change_reclamps_band_activity_each_frame() {
    let (mut r, rx, app) = make_runner().await;
    thirty_rows(&app).await;
    let lookup = Arc::new(FlipNeed(std::sync::atomic::AtomicBool::new(false)));
    r.dx_need_lookup = Some(lookup.clone());
    r.prepare_frame().await;
    r.handle_key_event(key('n')).await.unwrap();
    r.handle_key_event(down()).await.unwrap();
    assert_eq!(
        app.read().await.focused_callsign().as_deref(),
        Some("ZL1ABC")
    );

    // cqdx now says ZL1ABC is not needed: the next frame hides it.
    lookup.0.store(true, std::sync::atomic::Ordering::Relaxed);
    r.prepare_frame().await;
    let target = {
        let a = app.read().await;
        let calls = shown(&a);
        assert!(!calls.contains(&"ZL1ABC".to_string()), "{calls:?}");
        let focused = a.focused_callsign().expect("a visible row is focused");
        assert!(calls.contains(&focused), "{focused} not in {calls:?}");
        focused
    };
    while rx.try_recv().is_ok() {}
    r.handle_key_event(key(' ')).await.unwrap();
    let mut called = None;
    while let Ok(cmd) = rx.try_recv() {
        if let TuiCommand::CallStation { callsign, .. } = cmd {
            called = Some(callsign);
        }
    }
    assert_eq!(called, Some(target));
}
