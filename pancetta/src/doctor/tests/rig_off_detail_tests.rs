//! PAN-617: the rig-off doctor detail says TX is muted (no PTT, no transmit
//! audio) and names the developer opt-ins; the verdict stays DECODE-ONLY.

use super::tests::fixture_ctx;
use super::*;

/// PAN-617: the rig-off detail says TX is muted (no PTT, no transmit
/// audio) and names the developer opt-ins; the verdict stays
/// DECODE-ONLY.
#[test]
fn rig_off_detail_names_the_tx_mute_and_optins() {
    let mut ctx = fixture_ctx();
    ctx.config.as_mut().unwrap().rig.interface.enabled = false;
    let rig = rigctld_outcome(&ctx, || false, |_host, _port| Some(false));
    assert_eq!(rig.status, CheckStatus::Warn);
    assert!(rig.detail.contains("no PTT"), "{}", rig.detail);
    assert!(rig.detail.contains("no transmit audio"), "{}", rig.detail);
    assert!(rig.detail.contains("PANCETTA_MOCK_RIG"), "{}", rig.detail);
    assert!(rig.detail.contains("--test-tx"), "{}", rig.detail);
    assert!(!rig.detail.contains("mock rig, no PTT"), "{}", rig.detail);
    let mut results: Vec<_> = build_checks()
        .into_iter()
        .map(|check| {
            (
                check,
                CheckOutcome {
                    status: CheckStatus::Pass,
                    detail: "ok".into(),
                    fix: None,
                },
            )
        })
        .collect();
    results[5].1 = rig;
    let report = DoctorReport::from_results(&ctx, results);
    assert_eq!(report.verdict, Verdict::DecodeOnly);
    assert!(report.text().contains("no transmit audio"));
}
