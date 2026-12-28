// PAN-589. `Shift+E` opens the never-call modal prefilled from the focused
// row; Enter sends `TuiCommand::NeverCallAdd` with the normalized entry, or
// nothing when the entry is empty, malformed or already covered.
use super::key_tests::{key, key_shift, make_runner};
use super::*;
use crate::app::{ActivePanel, DecodedMessageView};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pancetta_core::never_call::{shared, shared_check, NeverCallList};
use pancetta_core::DiagnosticLevel;

fn cq(call: &str) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: pancetta_core::time::UtcTimestamp::now(),
        frequency: 14_074_000.0,
        mode: "FT8".to_string(),
        snr: -5,
        delta_time: 0.1,
        delta_freq: 1200.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: format!("CQ {call} JO31"),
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

/// The relay's lookup over a real shared list holding `entries`.
fn lookup_over(entries: &[&str]) -> crate::app::NeverCallLookup {
    let list = shared(NeverCallList::from_entries(entries.iter()));
    Arc::new(move |call: &str| shared_check(&list, call))
}

/// Band Activity focused with its cursor on the only decode, `call`.
async fn focus_band_activity_on(app: &Arc<RwLock<App>>, call: &str) {
    let mut a = app.write().await;
    a.add_decoded_message(cq(call)).await.unwrap();
    a.active_panel = ActivePanel::BandActivity;
    a.band_activity_scroll = 0;
}

async fn press(runner: &mut TuiRunner, code: KeyCode) {
    runner
        .handle_key_event(KeyEvent::new(code, KeyModifiers::NONE))
        .await
        .unwrap();
}

async fn type_text(runner: &mut TuiRunner, text: &str) {
    for c in text.chars() {
        runner.handle_key_event(key(c)).await.unwrap();
    }
}

/// Open the modal with no focused row (the TX placement panel has none).
async fn open_empty(runner: &mut TuiRunner, app: &Arc<RwLock<App>>) {
    app.write().await.active_panel = ActivePanel::TxPlacement;
    runner.handle_key_event(key_shift('E')).await.unwrap();
    let a = app.read().await;
    assert!(a.never_call_modal.visible);
    assert_eq!(a.never_call_modal.buffer, "");
}

fn status(app: &App) -> Option<(String, DiagnosticLevel)> {
    app.selected_status()
        .map(|(text, level)| (text.to_string(), level))
}

#[tokio::test]
async fn shift_e_prefills_focused_call_and_enter_adds() {
    // AC6 (Scenario 2, the TUI half).
    let (mut runner, cmd_rx, app) = make_runner().await;
    focus_band_activity_on(&app, "DL1ABC").await;
    runner.handle_key_event(key_shift('E')).await.unwrap();
    assert_eq!(runner.dispatched, vec![Action::OpenNeverCallModal]);
    {
        let a = app.read().await;
        assert!(a.never_call_modal.visible);
        assert_eq!(a.never_call_modal.buffer, "DL1ABC");
    }

    press(&mut runner, KeyCode::Enter).await;
    match cmd_rx.try_recv() {
        Ok(TuiCommand::NeverCallAdd { entry }) => assert_eq!(entry, "DL1ABC"),
        other => panic!("expected NeverCallAdd, got {other:?}"),
    }
    assert!(cmd_rx.try_recv().is_err(), "exactly one command");
    let a = app.read().await;
    assert!(!a.never_call_modal.visible);
    assert_eq!(
        status(&a),
        Some((
            "DL1ABC added to the never-call list".to_string(),
            DiagnosticLevel::Info
        ))
    );
}

#[tokio::test]
async fn shift_e_prefill_resolves_hash_renders() {
    // AC6: a focused `<DL1ABC>` prefills `DL1ABC`; `<...>` opens empty.
    for (focused, want) in [("<DL1ABC>", "DL1ABC"), ("<...>", "")] {
        let (mut runner, cmd_rx, app) = make_runner().await;
        focus_band_activity_on(&app, focused).await;
        runner.handle_key_event(key_shift('E')).await.unwrap();
        let a = app.read().await;
        assert!(a.never_call_modal.visible, "{focused}");
        assert_eq!(a.never_call_modal.buffer, want, "{focused}");
        assert!(cmd_rx.try_recv().is_err(), "opening sends nothing");
    }
}

#[tokio::test]
async fn typed_prefix_is_sent_normalized() {
    // AC7: a typed `x9*` is sent as `X9*`.
    let (mut runner, cmd_rx, app) = make_runner().await;
    open_empty(&mut runner, &app).await;
    type_text(&mut runner, "x9*").await;
    press(&mut runner, KeyCode::Enter).await;
    match cmd_rx.try_recv() {
        Ok(TuiCommand::NeverCallAdd { entry }) => assert_eq!(entry, "X9*"),
        other => panic!("expected NeverCallAdd, got {other:?}"),
    }
    let a = app.read().await;
    assert!(!a.never_call_modal.visible);
    assert_eq!(
        status(&a),
        Some((
            "X9* added to the never-call list".to_string(),
            DiagnosticLevel::Info
        ))
    );
}

#[tokio::test]
async fn covered_call_sends_nothing() {
    // AC7: a call covered by another entry closes the modal and sends
    // nothing. The same entry again re-sends it, so an add whose save failed
    // can be saved again (the relay's add and the file writer are
    // idempotent).
    for (entries, typed, want, resend) in [
        (
            &["X9*"][..],
            "X91AA",
            "X91AA is on the never-call list (X9*)",
            None,
        ),
        (
            &["DL1ABC"][..],
            "dl1abc",
            "DL1ABC is on the never-call list",
            Some("DL1ABC"),
        ),
    ] {
        let (mut runner, cmd_rx, app) = make_runner().await;
        app.write().await.never_call_lookup = Some(lookup_over(entries));
        open_empty(&mut runner, &app).await;
        type_text(&mut runner, typed).await;
        press(&mut runner, KeyCode::Enter).await;
        match resend {
            None => assert!(cmd_rx.try_recv().is_err(), "{typed}: sent a command"),
            Some(want_entry) => {
                assert!(
                    matches!(
                        cmd_rx.try_recv(),
                        Ok(TuiCommand::NeverCallAdd { entry }) if entry == want_entry
                    ),
                    "{typed}: re-sends its entry"
                );
                assert!(
                    cmd_rx.try_recv().is_err(),
                    "{typed}: sent exactly one command"
                );
            }
        }
        let a = app.read().await;
        assert!(!a.never_call_modal.visible, "{typed}: modal closes");
        assert_eq!(
            status(&a),
            Some((want.to_string(), DiagnosticLevel::Info)),
            "{typed}"
        );
    }
}

#[tokio::test]
async fn empty_and_malformed_entries_keep_the_modal_open() {
    // AC7: empty shows the Info prompt; `X*9` shows the Warn status.
    let (mut runner, cmd_rx, app) = make_runner().await;
    open_empty(&mut runner, &app).await;
    press(&mut runner, KeyCode::Enter).await;
    assert!(cmd_rx.try_recv().is_err());
    {
        let a = app.read().await;
        assert!(a.never_call_modal.visible);
        assert_eq!(
            status(&a),
            Some((
                "Enter a callsign or prefix* to never call".to_string(),
                DiagnosticLevel::Info
            ))
        );
    }

    type_text(&mut runner, "X*9").await;
    press(&mut runner, KeyCode::Enter).await;
    assert!(cmd_rx.try_recv().is_err());
    let a = app.read().await;
    assert!(a.never_call_modal.visible);
    assert_eq!(
        status(&a),
        Some((
            "Not a callsign or prefix*: X*9 (a * may only end the entry)".to_string(),
            DiagnosticLevel::Warn
        ))
    );
}

#[tokio::test]
async fn esc_closes_without_sending() {
    // AC7: Esc closes the modal and sends nothing; Backspace edits.
    let (mut runner, cmd_rx, app) = make_runner().await;
    open_empty(&mut runner, &app).await;
    type_text(&mut runner, "K1ABCX").await;
    press(&mut runner, KeyCode::Backspace).await;
    assert_eq!(app.read().await.never_call_modal.buffer, "K1ABC");
    press(&mut runner, KeyCode::Esc).await;
    assert!(cmd_rx.try_recv().is_err());
    assert!(!app.read().await.never_call_modal.visible);
}
