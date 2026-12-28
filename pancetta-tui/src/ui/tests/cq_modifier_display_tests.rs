// PAN-573: the QSO Status title shows the session CQ modifier the next `c`
// sends (`QSO Status — CQ POTA`, count form `QSO Status (2/3) — CQ POTA`),
// and the `Shift+J` prompt draws on the panel's bottom border.
use super::qso_status::{qso_status_title, render_qso_status};
use super::view_render_tests::{default_app, row_text};
use crate::app::QsoStatus;
use ratatui::{backend::TestBackend, Terminal};

fn status(active: bool) -> QsoStatus {
    QsoStatus {
        active,
        ..QsoStatus::default()
    }
}

#[tokio::test]
async fn title_shows_the_pending_modifier() {
    let mut app = default_app().await;
    assert_eq!(qso_status_title(&app), "QSO Status", "no suffix when unset");

    app.cq_modifier = Some("POTA".to_string());
    assert_eq!(qso_status_title(&app), "QSO Status — CQ POTA");

    app.qso_statuses = vec![status(true), status(true), status(false)];
    assert_eq!(qso_status_title(&app), "QSO Status (2/3) — CQ POTA");

    app.cq_modifier = None;
    assert_eq!(qso_status_title(&app), "QSO Status (2/3)");
}

#[tokio::test]
async fn title_draws_on_the_panel_border() {
    let mut app = default_app().await;
    app.cq_modifier = Some("DX".to_string());
    let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
    term.draw(|f| render_qso_status(f, f.area(), &app).unwrap())
        .unwrap();
    let top = row_text(term.backend().buffer(), 0);
    assert!(top.contains("QSO Status — CQ DX"), "top: {top}");
}

#[tokio::test]
async fn prompt_draws_on_the_bottom_border() {
    let mut app = default_app().await;
    app.open_cq_modifier_prompt();
    for c in "POT".chars() {
        app.cq_modifier_prompt.push(c);
    }
    let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
    term.draw(|f| render_qso_status(f, f.area(), &app).unwrap())
        .unwrap();
    let bottom = row_text(term.backend().buffer(), 15);
    assert!(
        bottom.starts_with("└ CQ modifier: POT_ · Enter keeps · Esc cancels ─"),
        "bottom: {bottom}"
    );

    app.cancel_cq_modifier_prompt();
    let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
    term.draw(|f| render_qso_status(f, f.area(), &app).unwrap())
        .unwrap();
    let bottom = row_text(term.backend().buffer(), 15);
    assert!(!bottom.contains("CQ modifier"), "bottom: {bottom}");
}

#[tokio::test]
async fn hidden_qso_panel_shows_the_prompt_and_rule_in_the_footer() {
    let mut app = default_app().await;
    app.active_view = crate::view::ActiveView::Monitor;
    app.open_cq_modifier_prompt();
    for c in "TOOLONG".chars() {
        app.cq_modifier_prompt.push(c);
    }
    app.submit_cq_modifier_prompt();

    let mut term = Terminal::new(TestBackend::new(80, 2)).unwrap();
    term.draw(|f| super::render_status_bar(f, f.area(), &app))
        .unwrap();
    let buffer = term.backend().buffer();
    assert!(row_text(buffer, 0).starts_with(pancetta_core::ft8_tokens::CQ_MODIFIER_RULE));
    assert!(row_text(buffer, 1).contains("CQ modifier: TOOLONG_ · Enter keeps · Esc cancels"));
}

#[tokio::test]
async fn cq_modifier_rule_stays_visible_during_a_completion_toast() {
    let mut app = default_app().await;
    app.completion_toast = Some(crate::upload_status::CompletionToast::start(
        "qso-1",
        "K1ABC",
        None,
        crate::render_time::now(),
    ));
    app.open_cq_modifier_prompt();
    for c in "TOOLONG".chars() {
        app.cq_modifier_prompt.push(c);
    }
    app.submit_cq_modifier_prompt();

    let mut term = Terminal::new(TestBackend::new(100, 2)).unwrap();
    term.draw(|f| super::render_status_bar(f, f.area(), &app))
        .unwrap();
    let status = row_text(term.backend().buffer(), 0);
    assert!(
        status.starts_with(pancetta_core::ft8_tokens::CQ_MODIFIER_RULE),
        "{status}"
    );

    app.cancel_cq_modifier_prompt();
    term.draw(|f| super::render_status_bar(f, f.area(), &app))
        .unwrap();
    assert!(row_text(term.backend().buffer(), 0).contains("K1ABC logged"));
}

#[tokio::test]
async fn directed_cq_refusal_shows_the_reason_at_minimum_width() {
    let mut app = default_app().await;
    app.cq_modifier = Some("POTA".to_string());
    app.set_relay_status(
        "CQ POTA needs a standard callsign: PJ4/K5TEST cannot carry one. Clear the modifier \
         (Shift+J, blank, Enter) to send a plain CQ."
            .to_string(),
        pancetta_core::DiagnosticLevel::Warn,
    );

    let mut term = Terminal::new(TestBackend::new(super::MIN_TERMINAL_WIDTH, 2)).unwrap();
    term.draw(|f| super::render_status_bar(f, f.area(), &app))
        .unwrap();
    let status = row_text(term.backend().buffer(), 0);
    assert!(
        status.contains("CQ POTA needs a standard callsign: PJ4/K5TEST cannot carry one."),
        "{status}"
    );

    // This result belongs to the request already sent, even if the operator
    // changes the modifier for the next CQ while the request is pending.
    app.cq_modifier = Some("DX".to_string());
    term.draw(|f| super::render_status_bar(f, f.area(), &app))
        .unwrap();
    let status = row_text(term.backend().buffer(), 0);
    assert!(
        status.contains("CQ POTA needs a standard callsign: PJ4/K5TEST cannot carry one."),
        "{status}"
    );
}
