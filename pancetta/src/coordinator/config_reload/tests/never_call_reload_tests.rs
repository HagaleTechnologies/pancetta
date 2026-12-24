//! PAN-565 (AC15): a reload adds never-call entries live and keeps removed
//! ones until restart.
use super::merge_never_call_reload;
use pancetta_core::never_call::{shared, shared_check, NeverCallList};

#[test]
fn file_addition_applies_live() {
    let list = shared(NeverCallList::from_entries(["DL1ABC"]));
    let union = merge_never_call_reload(&list, &["DL1ABC".into(), "X9*".into()]);
    assert_eq!(union, ["DL1ABC", "X9*"]);
    assert!(shared_check(&list, "X91AA").is_some());
}

#[test]
fn file_removal_waits_for_restart() {
    let list = shared(NeverCallList::from_entries(["DL1ABC", "X9*"]));
    let union = merge_never_call_reload(&list, &["X9*".into()]);
    // The running list keeps DL1ABC after the file's entries, so the running
    // config differs from the file and the reload reports the key as
    // restart-required.
    assert_eq!(union, ["X9*", "DL1ABC"]);
    assert!(shared_check(&list, "DL1ABC").is_some());
}

/// Code review (PAN-565 validate): an entry inserted anywhere but the end of
/// the file's list is already blocked, so the running config must equal the
/// file and the reload must not report `never_call.calls` as restart-required.
#[test]
fn mid_list_addition_is_not_reported_as_restart_required() {
    let list = shared(NeverCallList::from_entries(["DL1ABC", "K1ABC"]));
    let file = ["DL1ABC".to_string(), "X9*".to_string(), "K1ABC".to_string()];
    let union = merge_never_call_reload(&list, &file);
    assert!(shared_check(&list, "X91AA").is_some());

    let mut running = pancetta_config::Config::default();
    running.never_call.calls = union;
    let mut saved = pancetta_config::Config::default();
    saved.never_call.calls = file.to_vec();
    let changed = super::changed_keys(&running, &saved);
    assert!(
        !changed.iter().any(|k| k.starts_with("never_call")),
        "mid-list addition reported as restart-required: {changed:?}"
    );
}

/// Reordering the file's list changes nothing that runs.
#[test]
fn reordered_list_is_not_reported_as_restart_required() {
    let list = shared(NeverCallList::from_entries(["DL1ABC", "K1ABC"]));
    let file = ["K1ABC".to_string(), "DL1ABC".to_string()];
    let union = merge_never_call_reload(&list, &file);
    assert_eq!(union, file);
}

/// Codex P2 on PR #870: an entry saved after the startup load but before the
/// watcher started reaches `reconcile_startup_window`, not
/// `apply_config_reload`. It must block the station there too, and must not
/// be reported as restart-required.
#[tokio::test]
async fn startup_window_addition_applies_live() {
    use super::tests::{diagnostics, test_coordinator, tui_rx};
    let (mut c, _audit) = test_coordinator(pancetta_config::Config::default()).await;
    let rx = tui_rx(&c).await;
    let mut saved = c.config.read().await.clone();
    saved.metadata = None;
    saved.never_call.calls = vec!["DL1ABC".into()];
    c.reconcile_startup_window(&saved).await;

    assert!(shared_check(&c.never_call, "DL1ABC").is_some());
    assert_eq!(c.config.read().await.never_call.calls, ["DL1ABC"]);
    let lines = diagnostics(&rx);
    assert!(
        !lines
            .iter()
            .any(|(_, t)| t.starts_with(super::MSG_RESTART_REQUIRED_PREFIX)),
        "a live addition was reported as restart-required: {lines:?}"
    );
}

/// A removal saved in the startup window stays in force until restart and is
/// reported as restart-required.
#[tokio::test]
async fn startup_window_removal_waits_for_restart() {
    use super::tests::{diagnostics, test_coordinator, tui_rx};
    let mut config = pancetta_config::Config::default();
    config.never_call.calls = vec!["DL1ABC".into()];
    let (mut c, _audit) = test_coordinator(config).await;
    let rx = tui_rx(&c).await;
    let mut saved = c.config.read().await.clone();
    saved.metadata = None;
    saved.never_call.calls = Vec::new();
    c.reconcile_startup_window(&saved).await;

    assert!(shared_check(&c.never_call, "DL1ABC").is_some());
    let lines = diagnostics(&rx);
    assert!(
        lines.iter().any(|(_, t)| {
            t.starts_with(super::MSG_RESTART_REQUIRED_PREFIX) && t.contains("never_call")
        }),
        "a removal must be reported as restart-required: {lines:?}"
    );
}
