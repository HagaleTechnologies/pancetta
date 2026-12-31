// PAN-618 (AC13): shutdown's direct rigctld `T 0` and an audio-keyed (VOX)
// Hamlib generation.
use super::tests::build_coordinator_with_config_and_replay;
use pancetta_config::Config;

/// An installed audio-keyed (VOX) generation never keys the rig, so
/// shutdown's direct rigctld `T 0` is skipped; with no generation installed,
/// or a previous hardware one, it stays.
#[tokio::test]
async fn vox_station_skips_shutdown_direct_rigctld_ptt_off() {
    let mut config = Config::default();
    config.rig.interface.enabled = true;
    config.rig.ptt.method = pancetta_config::rig::PttMethod::Vox;
    let mut vox = build_coordinator_with_config_and_replay(config, None).await;
    assert!(
        vox.wants_direct_rigctld_ptt_off().await,
        "no Hamlib generation installed yet: the direct T 0 safety net stays"
    );
    vox.installed_audio_keyed = Some(true);
    assert!(
        !vox.wants_direct_rigctld_ptt_off().await,
        "an installed VOX generation never keyed the rig: no direct T 0"
    );
    vox.installed_audio_keyed = Some(false);
    assert!(
        vox.wants_direct_rigctld_ptt_off().await,
        "a hardware generation still installed keeps its direct unkey"
    );
}
