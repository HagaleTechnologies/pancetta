//! The support bundle's offline doctor registry (PAN-568): the same 11 rows
//! as the live one, with every row that would reach outside the machine
//! marked "not checked", and a rig row that never opens a socket.

use super::*;

#[test]
fn offline_registry_matches_live_names_roles_and_order() {
    let live = build_checks();
    let offline = build_offline_checks();
    assert_eq!(live.len(), offline.len(), "same row count");
    for (live_check, offline_check) in live.iter().zip(offline.iter()) {
        assert_eq!(live_check.name, offline_check.name);
        assert_eq!(
            format!("{:?}", live_check.role),
            format!("{:?}", offline_check.role),
            "role of {}",
            live_check.name
        );
    }
    let names: Vec<_> = offline.iter().map(|check| check.name).collect();
    assert_eq!(
        names,
        vec![
            "config",
            "system clock",
            "audio input device",
            "audio level (2 s)",
            "ft8_lib decoder",
            "rig / rigctld",
            "ft8_lib submodule",
            "network services",
            "log disk space",
            "microphone permission",
            "wavelog upload",
        ]
    );
}

#[test]
fn offline_rows_that_reach_out_are_not_checked() {
    let mut ctx = offline_fixture_ctx();
    ctx.config.as_mut().unwrap().rig.interface.enabled = true;

    let results: Vec<_> = build_offline_checks()
        .into_iter()
        .map(|check| {
            let outcome = (check.run)(&ctx);
            (check, outcome)
        })
        .collect();
    let outcome_of = |name: &str| {
        results
            .iter()
            .find(|(check, _)| check.name == name)
            .map(|(_, outcome)| outcome)
            .expect("row exists")
    };

    // Rows that would use the network, audio capture or macOS approval say
    // exactly that, and carry the live-doctor fix.
    for name in [
        "system clock",
        "audio level (2 s)",
        "network services",
        "wavelog upload",
    ] {
        let outcome = outcome_of(name);
        assert_eq!(outcome.detail, NOT_CHECKED_DETAIL, "detail of {name}");
        assert_eq!(
            outcome.fix.as_deref(),
            Some(NOT_CHECKED_FIX),
            "fix of {name}"
        );
        assert_eq!(outcome.status, CheckStatus::Warn, "status of {name}");
    }

    // The audio-input row names the configured input instead of enumerating
    // devices. A rate the receiver cannot use still fails the row, before
    // any device would be opened.
    let audio = outcome_of("audio input device");
    assert_eq!(
        audio.detail,
        format!(
            "not checked: support-bundle does not open audio devices (configured input: \"{}\")",
            ctx.config.as_ref().unwrap().audio.input_device
        )
    );
    let mut bad_rate_ctx = offline_fixture_ctx();
    bad_rate_ctx.config.as_mut().unwrap().audio.sample_rate = 44100;
    let bad_rate = build_offline_checks()
        .into_iter()
        .find(|check| check.name == "audio input device")
        .unwrap();
    let bad_rate_outcome = (bad_rate.run)(&bad_rate_ctx);
    assert_eq!(bad_rate_outcome.status, CheckStatus::Fail);
    assert_eq!(
        bad_rate_outcome.detail,
        pancetta_config::unsupported_sample_rate_message(44100)
    );

    // On this OS the microphone row is the live `not applicable` row; on
    // macOS it is not checked, because the bundle is not relaunched as
    // pancetta's own process.
    let microphone = outcome_of("microphone permission");
    if cfg!(target_os = "macos") {
        assert!(microphone.detail.starts_with("not checked:"));
    } else {
        assert_eq!(
            microphone.detail,
            "not applicable on this OS; audio capture is checked separately"
        );
    }

    // The rig row in the registry passes the offline closure, so it can
    // never report a probed port; the PATH step is container-dependent and
    // covered with its exact strings below.
    let rig = outcome_of("rig / rigctld");
    assert!(
        !rig.detail.contains("already listening"),
        "rig row: {}",
        rig.detail
    );

    // The exact offline detail, with the PATH step mocked present: the
    // listening probe is never called, so no socket opens.
    let offline = rigctld_outcome(&ctx, || true, |_host, _port| None);
    assert_eq!(offline.status, CheckStatus::Pass);
    assert_eq!(
        offline.detail,
        "127.0.0.1:4532 not contacted (support-bundle stays offline)"
    );

    // The report aggregates through the unchanged path and names every
    // not-checked row.
    let report = DoctorReport::from_results(&ctx, results);
    let not_checked = report.not_checked();
    for name in [
        "system clock",
        "audio input device",
        "audio level (2 s)",
        "network services",
        "wavelog upload",
    ] {
        assert!(
            not_checked.contains(&name),
            "{name} missing from not_checked()"
        );
    }
    if !cfg!(target_os = "macos") {
        assert!(!not_checked.contains(&"microphone permission"));
    }
}

#[test]
fn rigctld_offline_never_probes_and_live_still_does() {
    let ctx = offline_fixture_ctx();

    // Offline: the listening closure runs and answers `None` without
    // opening a socket (the code path that would connect is only reached
    // through the live probe below), and the detail says the port was not
    // contacted.
    let offline = rigctld_outcome(
        &ctx,
        || true,
        |host, port| {
            assert_eq!(host, "127.0.0.1");
            assert_eq!(port, 4532);
            None
        },
    );
    assert_eq!(offline.status, CheckStatus::Pass);
    assert_eq!(
        offline.detail,
        "127.0.0.1:4532 not contacted (support-bundle stays offline)"
    );

    // Live: the probe runs and a listening port reports itself.
    let live = rigctld_outcome(
        &ctx,
        || true,
        |host, port| {
            assert_eq!(host, "127.0.0.1");
            assert_eq!(port, 4532);
            Some(true)
        },
    );
    assert_eq!(
        live.detail,
        "rigctld on PATH; already listening on 127.0.0.1:4532"
    );
    let idle = rigctld_outcome(&ctx, || true, |_host, _port| Some(false));
    assert_eq!(
        idle.detail,
        "rigctld on PATH; nothing on 127.0.0.1:4532 yet (pancetta spawns it at startup)"
    );
}

#[test]
fn bundle_context_describes_load_failures_without_config_text() {
    // `build_ctx_for_bundle` stores the kind-and-line description where the
    // live context stores the full error text, so the config row cannot
    // quote the file.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("broken.toml");
    std::fs::write(
        &path,
        "[station]\ncallsign = \"K1ABC\"\n\n\npassword = \"hunter2-test\n",
    )
    .expect("fixture writes");
    let ctx = build_ctx_for_bundle(Some(path.clone()));
    let error = ctx.config_error.as_ref().expect("load error recorded");
    assert_eq!(error, "could not be parsed (TOML, line 5)");
    assert!(!error.contains("hunter2-test"));

    // The live context keeps the full message for the operator's own screen.
    let live_ctx = build_ctx(Some(path));
    let live_error = live_ctx.config_error.as_ref().expect("load error recorded");
    assert!(live_error.contains("hunter2-test"));
}

/// The same shape as the sibling modules' fixture: callsign set, rig enabled
/// with a model that resolves.
fn offline_fixture_ctx() -> DoctorCtx {
    let mut config = Config::default();
    config.station.callsign = "K1ABC".into();
    config.rig.model = "FTdx10".into();
    config.rig.interface.enabled = true;
    DoctorCtx {
        config_path: "station.toml".into(),
        config: Some(config),
        config_error: None,
    }
}
