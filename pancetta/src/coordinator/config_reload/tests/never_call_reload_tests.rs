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
    // The running list keeps DL1ABC, so the running config differs from the
    // file and the reload reports the key as restart-required.
    assert_eq!(union, ["DL1ABC", "X9*"]);
    assert!(shared_check(&list, "DL1ABC").is_some());
}
