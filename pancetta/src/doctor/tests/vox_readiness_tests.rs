//! PAN-618: a rig-off station that keys its interface on audio
//! (`rig.ptt.method = "vox"`) is ON-AIR READY with a manual-dial note, and
//! every other verdict blocker still applies to it.

use super::tests::fixture_ctx;
use super::*;
use pancetta_config::rig::PttMethod;

fn vox_rig_off_ctx() -> DoctorCtx {
    let mut ctx = fixture_ctx();
    let cfg = ctx.config.as_mut().unwrap();
    cfg.rig.interface.enabled = false;
    cfg.rig.ptt.method = PttMethod::Vox;
    ctx
}

fn passing_results(rig: CheckOutcome) -> Vec<(DoctorCheck, CheckOutcome)> {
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
    assert_eq!(results[5].0.name, "rig / rigctld");
    results[5].1 = rig;
    results
}

/// The real rig check passes for a rig-off VOX profile without probing
/// rigctld (both probes panic), and the report is ON-AIR READY with the
/// exact note in text and JSON.
#[test]
fn rig_off_vox_is_on_air_ready_with_manual_dial_detail() {
    let ctx = vox_rig_off_ctx();
    let rig = rigctld_outcome(
        &ctx,
        || panic!("a rig-off VOX profile must not look for rigctld"),
        |_host, _port| panic!("a rig-off VOX profile must not probe rigctld"),
    );
    assert_eq!(rig.status, CheckStatus::Pass);
    assert_eq!(rig.detail, "keys on audio (VOX); dial set by hand");
    assert!(rig.fix.is_none());

    let report = DoctorReport::from_results(&ctx, passing_results(rig));
    assert_eq!(report.verdict, Verdict::OnAirReady);
    assert_eq!(report.exit_code, 0);
    let text = report.text();
    assert!(
        text.contains("[PASS] rig / rigctld        keys on audio (VOX); dial set by hand\n"),
        "{text}"
    );
    assert!(
        text.ends_with(
            "Result: ON-AIR READY. Doctor prerequisites passed; PTT and transmit audio are not \
             tested.\n"
        ),
        "{text}"
    );
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["verdict"], "ON-AIR READY");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(json["checks"][5]["name"], "rig / rigctld");
    assert_eq!(json["checks"][5]["status"], "PASS");
    assert_eq!(
        json["checks"][5]["detail"],
        "keys on audio (VOX); dial set by hand"
    );
    assert!(json["checks"][5]["fix"].is_null());
}

/// VOX lifts only the rig-off clause: plain rig-off stays DECODE-ONLY, a
/// placeholder callsign stays DECODE-ONLY, a failed receive check stays
/// NOT READY and a missing config stays NOT CONFIGURED. CAT-on VOX still
/// runs the CAT prerequisites.
#[test]
fn vox_doctor_preserves_other_verdict_blockers() {
    // Plain rig-off (default method) is still decode-only.
    let mut plain = fixture_ctx();
    plain.config.as_mut().unwrap().rig.interface.enabled = false;
    let rig = rigctld_outcome(&plain, || false, |_host, _port| Some(false));
    assert_eq!(rig.status, CheckStatus::Warn);
    let report = DoctorReport::from_results(&plain, passing_results(rig));
    assert_eq!(report.verdict, Verdict::DecodeOnly);

    // Placeholder callsign.
    let mut placeholder = vox_rig_off_ctx();
    placeholder.config.as_mut().unwrap().station.callsign = "N0CALL".into();
    let rig = rigctld_outcome(&placeholder, || false, |_host, _port| Some(false));
    let report = DoctorReport::from_results(&placeholder, passing_results(rig));
    assert_eq!(report.verdict, Verdict::DecodeOnly);
    assert_eq!(report.exit_code, 1);

    // A failed receive check (audio level, index 3).
    let failed = vox_rig_off_ctx();
    let rig = rigctld_outcome(&failed, || false, |_host, _port| Some(false));
    let mut results = passing_results(rig);
    assert_eq!(results[3].0.name, "audio level (2 s)");
    results[3].1 = CheckOutcome {
        status: CheckStatus::Fail,
        detail: "could not capture".into(),
        fix: None,
    };
    let report = DoctorReport::from_results(&failed, results);
    assert_eq!(report.verdict, Verdict::NotReady);
    assert_eq!(report.exit_code, 3);

    // A failed transmit prerequisite other than the rig row still blocks.
    let tx_blocked = vox_rig_off_ctx();
    let report = DoctorReport::from_results(
        &tx_blocked,
        passing_results(CheckOutcome {
            status: CheckStatus::Warn,
            detail: "fixture".into(),
            fix: None,
        }),
    );
    assert_eq!(report.verdict, Verdict::DecodeOnly);

    // Missing config.
    let missing = build_ctx(Some("/nonexistent/pan618.toml".into()));
    let rig = rigctld_outcome(&missing, || false, |_host, _port| Some(false));
    let report = DoctorReport::from_results(&missing, passing_results(rig));
    assert_eq!(report.verdict, Verdict::NotConfigured);

    // CAT-on VOX keeps the CAT prerequisites: no rigctld on PATH fails.
    let mut cat_on = vox_rig_off_ctx();
    cat_on.config.as_mut().unwrap().rig.interface.enabled = true;
    let rig = rigctld_outcome(&cat_on, || false, |_host, _port| Some(false));
    assert_eq!(rig.status, CheckStatus::Fail);
    assert_ne!(rig.detail, "keys on audio (VOX); dial set by hand");
}
