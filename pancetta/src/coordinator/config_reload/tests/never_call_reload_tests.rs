//! PAN-565 (AC15): a reload adds never-call entries live and keeps removed
//! ones until restart.
use super::{changed_keys, merge_never_call_reload};
use pancetta_config::Config;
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
    // The running list keeps DL1ABC, so the running config differs from the
    // file and the reload reports the key as restart-required.
    assert_eq!(union, ["X9*", "DL1ABC"]);
    assert!(shared_check(&list, "DL1ABC").is_some());

    let mut new = Config::default();
    new.never_call.calls = vec!["X9*".into()];
    let mut running = Config::default();
    running.never_call.calls = union;
    assert!(changed_keys(&running, &new).contains(&"never_call.calls".to_string()));
}

/// An entry added anywhere but the end of the file's list applies live and
/// leaves the running config equal to the file, so `apply_config_reload`
/// lists no `never_call.calls` restart key for it.
#[test]
fn mid_list_addition_is_not_reported_as_restart_required() {
    let list = shared(NeverCallList::from_entries(["DL1ABC", "X9*"]));
    let mut new = Config::default();
    new.never_call.calls = vec!["AA1AA".into(), "DL1ABC".into(), "X9*".into()];
    let mut running = Config::default();
    running.never_call.calls = merge_never_call_reload(&list, &new.never_call.calls);
    assert!(shared_check(&list, "AA1AA").is_some());
    assert!(
        !changed_keys(&running, &new)
            .iter()
            .any(|k| k.starts_with("never_call")),
        "running {:?} vs file {:?}",
        running.never_call.calls,
        new.never_call.calls
    );
}
