// PAN-617: the rig-control-off TX mute. Plain `[rig.interface] enabled =
// false` mutes TX; the developer opt-ins `PANCETTA_MOCK_RIG=1` and
// `--test-tx` keep the mock rig transmitting; the flag fails closed until
// configured.
use super::rig_control_off::{rig_control_off_mutes, RigControlOffMute};
use super::ApplicationCoordinator;
use pancetta_config::Config;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[test]
fn rig_control_off_mutes_only_plain_rig_off() {
    for interface_enabled in [false, true] {
        for mock_requested in [false, true] {
            for test_tx in [None, Some("CQ K1ABC FN20")] {
                let expected = !interface_enabled && !mock_requested && test_tx.is_none();
                assert_eq!(
                    rig_control_off_mutes(interface_enabled, mock_requested, test_tx, false),
                    expected,
                    "interface_enabled={interface_enabled} mock_requested={mock_requested} \
                     test_tx={test_tx:?}"
                );
            }
        }
    }
    assert!(rig_control_off_mutes(false, false, None, false));
}

#[test]
fn explicit_vox_opts_a_rig_off_station_into_tx_but_never_under_replay() {
    use super::rig_control_off::vox_opt_in;
    use pancetta_config::rig::{PttMethod, RigConfig};
    // PAN-618: the audio route opens the mute; nothing else changes.
    assert!(!rig_control_off_mutes(false, false, None, true));
    for method in [
        PttMethod::None,
        PttMethod::Cat,
        PttMethod::SerialRts,
        PttMethod::Cm108,
        PttMethod::Parallel,
    ] {
        let mut rig = RigConfig::default();
        rig.interface.enabled = false;
        rig.ptt.method = method.clone();
        assert!(!vox_opt_in(&rig, false), "{method:?} is not an opt-in");
        assert!(rig_control_off_mutes(
            false,
            false,
            None,
            vox_opt_in(&rig, false)
        ));
    }
    let mut vox = RigConfig::default();
    vox.ptt.method = PttMethod::Vox;
    for enabled in [false, true] {
        vox.interface.enabled = enabled;
        assert!(vox_opt_in(&vox, false), "vox, interface {enabled}");
        assert!(!vox_opt_in(&vox, true), "replay never opts in");
    }
    vox.interface.enabled = false;
    assert!(rig_control_off_mutes(
        false,
        false,
        None,
        vox_opt_in(&vox, true)
    ));
    assert!(!rig_control_off_mutes(
        false,
        false,
        None,
        vox_opt_in(&vox, false)
    ));
}

#[test]
fn a_new_mute_fails_closed_until_configured() {
    let mute = RigControlOffMute::new();
    assert!(mute.is_muted(), "an unconfigured mute must refuse TX");
    mute.configure(false);
    assert!(!mute.is_muted());
    mute.configure(true);
    assert!(mute.is_muted());
}

#[test]
fn clones_share_one_state() {
    let mute = RigControlOffMute::new();
    let clone = mute.clone();
    mute.configure(false);
    assert!(!clone.is_muted());
    clone.configure(true);
    assert!(mute.is_muted());
}

#[test]
fn the_test_optin_opens_a_muted_flag_and_clearing_it_restores_the_mute() {
    let mute = RigControlOffMute::new();
    mute.configure(true);
    mute.test_mock_rig_tx.store(true, Ordering::Release);
    assert!(!mute.is_muted());
    mute.test_mock_rig_tx.store(false, Ordering::Release);
    assert!(mute.is_muted());
}

/// `PANCETTA_MOCK_RIG` is process-global and other fixtures build
/// coordinators in parallel, so this test never sets it; it only reads it so
/// a developer running the suite with the opt-in exported still passes.
fn mock_rig_env_requested() -> bool {
    std::env::var("PANCETTA_MOCK_RIG")
        .map(|value| value.eq_ignore_ascii_case("true") || value == "1")
        .unwrap_or(false)
}

async fn coordinator(config: Config, test_tx: Option<String>) -> ApplicationCoordinator {
    let scratch = std::env::temp_dir().join(format!(
        "pancetta-pan617-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    ApplicationCoordinator::new(
        config,
        None,
        true, // no_audio
        true, // headless
        None, // no WAV
        None, // no replay
        test_tx,
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        scratch.join("config.toml"),
        true,
        Some(scratch),
    )
    .await
    .expect("coordinator creation should succeed")
}

#[tokio::test]
async fn coordinator_construction_mutes_plain_rig_off_only() {
    let env_optin = mock_rig_env_requested();

    let plain = coordinator(Config::default(), None).await;
    assert!(!Config::default().rig.interface.enabled);
    assert_eq!(
        plain.message_bus.rig_control_off.is_muted(),
        !env_optin,
        "plain rig-off mutes TX unless PANCETTA_MOCK_RIG is exported"
    );

    let test_tx = coordinator(Config::default(), Some("CQ K1ABC FN20".to_string())).await;
    assert!(
        !test_tx.message_bus.rig_control_off.is_muted(),
        "--test-tx keeps the mock rig transmitting"
    );

    let mut enabled = Config::default();
    enabled.rig.interface.enabled = true;
    let enabled = coordinator(enabled, None).await;
    assert!(
        !enabled.message_bus.rig_control_off.is_muted(),
        "rig control on never sets the rig-off mute"
    );
}
