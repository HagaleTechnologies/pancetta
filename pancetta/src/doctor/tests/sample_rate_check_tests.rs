//! PAN-619: `doctor`'s `audio input device` row fails an `[audio]
//! sample_rate` the receiver cannot decimate, with the same sentence config
//! validation prints, so the verdict is never DECODE-ONLY or ON-AIR READY.
use super::*;

const SENTENCE_22050: &str = "[audio] sample_rate = 22050 is not supported. The receiver needs \
     a whole multiple of 12000 Hz: use 48000 (the default), 96000 or 192000.";

#[test]
fn sample_rate_outcome_passes_only_supported_rates() {
    for rate in pancetta_config::SUPPORTED_SAMPLE_RATES {
        assert!(
            sample_rate_outcome(rate).is_none(),
            "{rate} Hz is usable and must not fail the audio check"
        );
    }

    let outcome = sample_rate_outcome(22_050).expect("22050 Hz must fail the audio check");
    assert_eq!(outcome.status, CheckStatus::Fail);
    assert_eq!(outcome.detail, SENTENCE_22050);
    assert_eq!(
        outcome.detail,
        pancetta_config::unsupported_sample_rate_message(22_050)
    );
    assert_eq!(
        outcome.fix.as_deref(),
        Some("set [audio] sample_rate = 48000 in the config file")
    );

    for rate in [8_000, 11_025, 16_000, 24_000, 44_100, 88_200, 176_400] {
        let outcome = sample_rate_outcome(rate).expect("an unusable rate must fail");
        assert_eq!(outcome.status, CheckStatus::Fail, "{rate} Hz");
        assert_eq!(
            outcome.detail,
            pancetta_config::unsupported_sample_rate_message(rate)
        );
    }
}

#[test]
fn audio_check_fails_on_22050_and_verdict_is_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(
        &path,
        "[station]\ncallsign = 'K5TEST'\ngrid_square = 'EM10'\n\
         [audio]\nsample_rate = 22050\n",
    )
    .unwrap();
    let ctx = build_ctx(Some(path));
    assert!(
        ctx.config.is_some(),
        "the file parses, so later checks still see the config"
    );
    let config_error = ctx
        .config_error
        .as_deref()
        .expect("validation must reject 22050 Hz");
    assert!(config_error.contains(SENTENCE_22050), "{config_error}");

    // The audio row fails with the sentence before it enumerates devices, so
    // the result does not depend on what sound hardware this host has.
    let audio = (check_audio_device().run)(&ctx);
    assert_eq!(audio.status, CheckStatus::Fail);
    assert_eq!(audio.detail, SENTENCE_22050);

    // Every other check passing cannot lift the verdict to DECODE-ONLY or
    // ON-AIR READY. `CheckOutcome` has no `Clone`, so the audio check runs
    // again inside the map.
    let results = build_checks()
        .into_iter()
        .map(|check| {
            let outcome = if check.name == "audio input device" {
                (check.run)(&ctx)
            } else {
                CheckOutcome {
                    status: CheckStatus::Pass,
                    detail: "ok".into(),
                    fix: None,
                }
            };
            (check, outcome)
        })
        .collect();
    let report = DoctorReport::from_results(&ctx, results);
    assert_eq!(report.verdict, Verdict::NotReady);
    assert_eq!(report.exit_code, 3);

    // The audio row alone forces NOT READY: with the config error cleared, a
    // failing Receive-role row still blocks the verdict.
    let mut cleared = DoctorCtx {
        config_path: ctx.config_path.clone(),
        config: ctx.config.clone(),
        config_error: None,
    };
    if let Some(cfg) = cleared.config.as_mut() {
        cfg.rig.interface.enabled = true;
    }
    let results = build_checks()
        .into_iter()
        .map(|check| {
            let outcome = if check.name == "audio input device" {
                (check.run)(&cleared)
            } else {
                CheckOutcome {
                    status: CheckStatus::Pass,
                    detail: "ok".into(),
                    fix: None,
                }
            };
            (check, outcome)
        })
        .collect();
    let report = DoctorReport::from_results(&cleared, results);
    assert_eq!(report.verdict, Verdict::NotReady);
    assert_eq!(report.exit_code, 3);
}
