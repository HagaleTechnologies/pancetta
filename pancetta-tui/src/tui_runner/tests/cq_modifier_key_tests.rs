// PAN-573. `Shift+J` opens the session CQ modifier prompt; Enter validates
// through the shared validator (invalid keeps the prompt open with the rule
// on the status line, blank clears), Esc cancels, and `c` sends the stored
// modifier with `TuiCommand::StartCq`.
use super::key_tests::{key, key_shift, make_runner};
use super::*;
use pancetta_core::DiagnosticLevel;

const RULE: &str = "A CQ modifier is 1 to 4 letters (DX, POTA) or exactly 3 digits (123)";

async fn type_text(r: &mut TuiRunner, text: &str) {
    for c in text.chars() {
        r.handle_key_event(key(c)).await.unwrap();
    }
}

async fn press(r: &mut TuiRunner, code: KeyCode) {
    r.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE))
        .await
        .unwrap();
}

#[tokio::test]
async fn fresh_app_has_no_modifier() {
    let (_r, _rx, app) = make_runner().await;
    let a = app.read().await;
    assert_eq!(a.cq_modifier, None);
    assert!(!a.cq_modifier_prompt.visible);
}

#[tokio::test]
async fn shift_j_opens_the_prompt() {
    let (mut r, rx, app) = make_runner().await;
    let ctx = crate::keymap::KeyContext::from_app(&*app.read().await);
    assert_eq!(
        crate::keymap::resolve(&ctx, key_shift('J')),
        Some(Action::OpenCqModifierPrompt)
    );
    r.handle_key_event(key_shift('J')).await.unwrap();
    assert_eq!(r.dispatched, vec![Action::OpenCqModifierPrompt]);
    let a = app.read().await;
    assert!(a.cq_modifier_prompt.visible);
    assert_eq!(a.cq_modifier_prompt.text, "");
    assert_eq!(
        a.status_message(),
        "CQ modifier: type DX, POTA or 123; Enter keeps, blank clears, Esc cancels"
    );
    assert!(rx.try_recv().is_err(), "the prompt sends no command");
}

#[tokio::test]
async fn toolong_is_refused_with_the_rule_on_the_status_line() {
    let (mut r, rx, app) = make_runner().await;
    app.write().await.cq_modifier = Some("DX".to_string());
    r.handle_key_event(key_shift('J')).await.unwrap();
    // Lowercase: uppercase `Q` and friends are global keys; the validator
    // uppercases what is typed.
    type_text(&mut r, "toolong").await;
    press(&mut r, KeyCode::Enter).await;
    let a = app.read().await;
    assert_eq!(
        a.cq_modifier.as_deref(),
        Some("DX"),
        "stored value unchanged"
    );
    assert!(a.cq_modifier_prompt.visible, "prompt stays open");
    assert_eq!(a.cq_modifier_prompt.text, "toolong", "typed text kept");
    assert_eq!(a.selected_status(), Some((RULE, DiagnosticLevel::Warn)));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn valid_enter_stores_and_closes() {
    let (mut r, _rx, app) = make_runner().await;
    r.handle_key_event(key_shift('J')).await.unwrap();
    type_text(&mut r, "pota").await;
    press(&mut r, KeyCode::Enter).await;
    let a = app.read().await;
    assert_eq!(a.cq_modifier.as_deref(), Some("POTA"));
    assert!(!a.cq_modifier_prompt.visible);
    assert_eq!(
        a.selected_status(),
        Some(("CQ modifier: POTA", DiagnosticLevel::Info))
    );
}

#[tokio::test]
async fn blank_enter_clears_the_modifier() {
    let (mut r, rx, app) = make_runner().await;
    app.write().await.cq_modifier = Some("DX".to_string());
    r.handle_key_event(key_shift('J')).await.unwrap();
    press(&mut r, KeyCode::Enter).await;
    {
        let a = app.read().await;
        assert_eq!(a.cq_modifier, None);
        assert!(!a.cq_modifier_prompt.visible);
        assert_eq!(
            a.selected_status(),
            Some(("CQ modifier cleared", DiagnosticLevel::Info))
        );
    }
    r.handle_key_event(key('c')).await.unwrap();
    match rx.try_recv() {
        Ok(TuiCommand::StartCq { modifier, .. }) => assert_eq!(modifier, None),
        other => panic!("expected StartCq, got {other:?}"),
    }
}

#[tokio::test]
async fn esc_cancels_and_keeps_the_modifier() {
    let (mut r, rx, app) = make_runner().await;
    app.write().await.cq_modifier = Some("DX".to_string());
    r.handle_key_event(key_shift('J')).await.unwrap();
    type_text(&mut r, "pota").await;
    press(&mut r, KeyCode::Esc).await;
    let a = app.read().await;
    assert_eq!(a.cq_modifier.as_deref(), Some("DX"));
    assert!(!a.cq_modifier_prompt.visible);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn cq_key_sends_the_modifier_with_start_cq() {
    let (mut r, rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.tx_frequency_offset = 1200.0;
    }
    r.handle_key_event(key('c')).await.unwrap();
    match rx.try_recv() {
        Ok(TuiCommand::StartCq {
            frequency_offset,
            modifier,
        }) => {
            assert_eq!(frequency_offset, 1200.0);
            assert_eq!(modifier, None);
        }
        other => panic!("expected StartCq, got {other:?}"),
    }
    app.write().await.cq_modifier = Some("POTA".to_string());
    r.handle_key_event(key('c')).await.unwrap();
    match rx.try_recv() {
        Ok(TuiCommand::StartCq {
            frequency_offset,
            modifier,
        }) => {
            assert_eq!(frequency_offset, 1200.0);
            assert_eq!(modifier.as_deref(), Some("POTA"));
        }
        other => panic!("expected StartCq, got {other:?}"),
    }
}

#[tokio::test]
async fn prompt_caps_text_at_eight_characters() {
    let (mut r, _rx, app) = make_runner().await;
    r.handle_key_event(key_shift('J')).await.unwrap();
    type_text(&mut r, "abcdefghijk").await;
    assert_eq!(app.read().await.cq_modifier_prompt.text, "abcdefgh");
    press(&mut r, KeyCode::Backspace).await;
    assert_eq!(app.read().await.cq_modifier_prompt.text, "abcdefg");
}

/// The prompt draws on the QSO Status border, so it refuses to open while
/// that panel is off screen (Monitor view, or another panel zoomed): a hidden
/// prompt would swallow `s`, `k` and every other key with nothing on screen.
#[tokio::test]
async fn shift_j_refuses_when_the_qso_status_panel_is_hidden() {
    let (mut r, rx, app) = make_runner().await;
    for (view, zoomed, panel) in [
        (
            crate::view::ActiveView::Monitor,
            false,
            crate::app::ActivePanel::Waterfall,
        ),
        (
            crate::view::ActiveView::Operate,
            true,
            crate::app::ActivePanel::BandActivity,
        ),
    ] {
        {
            let mut a = app.write().await;
            a.active_view = view;
            a.zoomed = zoomed;
            a.active_panel = panel;
        }
        r.handle_key_event(key_shift('J')).await.unwrap();
        let a = app.read().await;
        assert!(
            !a.cq_modifier_prompt.visible,
            "{view:?} zoomed={zoomed}: the prompt must not open off screen"
        );
        assert_eq!(
            a.selected_status().map(|(_, level)| level),
            Some(DiagnosticLevel::Warn)
        );
    }
    // Zoomed on QSO Status itself, the prompt is drawn and opens.
    {
        let mut a = app.write().await;
        a.active_view = crate::view::ActiveView::Operate;
        a.zoomed = true;
        a.active_panel = crate::app::ActivePanel::QsoStatus;
    }
    r.handle_key_event(key_shift('J')).await.unwrap();
    assert!(app.read().await.cq_modifier_prompt.visible);
    assert!(rx.try_recv().is_err(), "the prompt sends no command");
}
