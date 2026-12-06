use super::tests::caller_fixture;
use super::*;

#[tokio::test]
async fn unresolved_callers_show_a_reason_without_a_callable_row() {
    use ratatui::{backend::TestBackend, Terminal};
    let mut app = App::new(crate::config::Config::default(), None)
        .await
        .unwrap();
    app.active_panel = ActivePanel::Callers;
    app.decoded_messages.push_back(caller_fixture("<...>"));
    app.decoded_messages.push_back(caller_fixture("<...1011>"));
    assert!(app.displayed_callers().is_empty());
    let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
    terminal
        .draw(|f| render_callers(f, Rect::new(0, 0, 50, 12), &app).unwrap())
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(text.contains("Callers (hash unresolved)"));
    assert!(text.contains("No one"));
    app.decoded_messages.clear();
    app.decoded_messages.push_back(caller_fixture("K9ZZ"));
    let mut unrelated = caller_fixture("<...1011>");
    unrelated.is_directed_at_us = false;
    app.decoded_messages.push_back(unrelated);
    terminal
        .draw(|f| render_callers(f, Rect::new(0, 0, 50, 12), &app).unwrap())
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(!text.contains("hash unresolved"));
}
