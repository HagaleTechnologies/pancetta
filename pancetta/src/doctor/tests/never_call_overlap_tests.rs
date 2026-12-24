//! PAN-565: `doctor`'s config check warns when a station is on both the
//! watchlist and the never-call list (AC13).
use super::*;

#[test]
fn check_config_warns_on_watchlist_never_call_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(
        &path,
        "[station]\ncallsign = 'K5TEST'\ngrid_square = 'EM10'\n\
         [watchlist]\npinned = ['DL1ABC']\n\
         [never_call]\ncalls = ['DL1ABC', 'X9*']\n",
    )
    .unwrap();
    let ctx = build_ctx(Some(path.clone()));
    assert!(ctx.config_error.is_none(), "{:?}", ctx.config_error);
    let outcome = (check_config().run)(&ctx);
    assert_eq!(outcome.status, CheckStatus::Warn);
    assert_eq!(
        outcome.detail,
        "valid, but DL1ABC is on both the watchlist and the never-call list (never-call wins)"
    );
    assert_eq!(
        outcome.fix.as_deref(),
        Some("remove it from [watchlist] pinned or [never_call] calls")
    );

    std::fs::write(
        &path,
        "[station]\ncallsign = 'K5TEST'\ngrid_square = 'EM10'\n\
         [watchlist]\npinned = ['DL1ABC', 'X91AA', 'K1ABC']\n\
         [never_call]\ncalls = ['DL1ABC', 'X9*']\n",
    )
    .unwrap();
    let outcome = (check_config().run)(&build_ctx(Some(path.clone())));
    assert!(
        outcome.detail.contains("DL1ABC and 1 more"),
        "{}",
        outcome.detail
    );

    // No overlap: the check passes as before, and the registry still lists
    // 11 checks (PAN-570 appended the advisory `wavelog upload` row).
    std::fs::write(
        &path,
        "[station]\ncallsign = 'K5TEST'\ngrid_square = 'EM10'\n\
         [never_call]\ncalls = ['DL1ABC']\n",
    )
    .unwrap();
    let outcome = (check_config().run)(&build_ctx(Some(path)));
    assert_eq!(outcome.status, CheckStatus::Pass);
    assert_eq!(build_checks().len(), 11);
}
