use super::tests::{fixture_app, fixture_view_directed};
use super::*;

#[tokio::test]
async fn caller_selection_survives_hash_render_change() {
    let mut app = fixture_app().await;
    app.station_info.call_sign = "K5ARH".to_string();
    app.add_decoded_message(fixture_view_directed("<VP2V/WE9G>", -10))
        .await
        .unwrap();
    app.callers_scroll = 0;
    app.clamp_callers_selection();
    app.add_decoded_message(fixture_view_directed("K9ZZ", -8))
        .await
        .unwrap();
    app.add_decoded_message(fixture_view_directed("VP2V/WE9G", -6))
        .await
        .unwrap();
    let callers = app.displayed_callers();
    assert_eq!(callers.len(), 2);
    assert_eq!(callers[0].call_sign.as_deref(), Some("VP2V/WE9G"));
    assert_eq!(
        app.selected_caller().and_then(|m| m.call_sign.as_deref()),
        Some("VP2V/WE9G")
    );
    app.add_decoded_message(fixture_view_directed("<VP2V/WE9G>", -5))
        .await
        .unwrap();
    assert_eq!(
        app.displayed_callers()[0].call_sign.as_deref(),
        Some("<VP2V/WE9G>")
    );
    assert_eq!(
        app.selected_caller().and_then(|m| m.call_sign.as_deref()),
        Some("<VP2V/WE9G>")
    );
    app.add_decoded_message(fixture_view_directed("WE9G", -3))
        .await
        .unwrap();
    assert_eq!(app.displayed_callers().len(), 3);
    assert_eq!(
        app.selected_caller().and_then(|m| m.call_sign.as_deref()),
        Some("<VP2V/WE9G>")
    );
}

#[tokio::test]
async fn restored_caller_count_uses_resolved_identity() {
    let mut app = fixture_app().await;
    app.station_info.call_sign = "K5ARH".to_string();
    app.add_decoded_message(fixture_view_directed("<VP2V/WE9G>", -10))
        .await
        .unwrap();
    app.add_decoded_message(fixture_view_directed("VP2V/WE9G", -6))
        .await
        .unwrap();
    app.add_decoded_message(fixture_view_directed("K9ZZ", -8))
        .await
        .unwrap();
    app.add_decoded_message(fixture_view_directed("<...1011>", -4))
        .await
        .unwrap();
    assert_eq!(app.displayed_callers().len(), 2);
    assert!(app.has_unresolved_caller_hash());
    assert_eq!(directed_caller_count(&app.decoded_messages), 2);
}
