//! PAN-617: the "rig control is off" TX hard-mute input.
//!
//! With `[rig.interface] enabled = false` the Hamlib component runs a
//! `MockRig` that accepts every key-down, so the TX worker used to modulate
//! the frame and write it to the configured output device. On a station whose
//! interface keys the radio on audio (VOX, SignaLink-class interfaces, DATA
//! VOX) the documented decode-only mode therefore transmitted. This flag lets
//! the TX hard mute (`tx::tx_hard_mute_reason`) refuse every key-down while
//! rig control is off, unless the operator chose one of the two developer
//! opt-ins that exist to transmit on the mock rig: `PANCETTA_MOCK_RIG=1` and
//! `--test-tx`.
//!
//! The Hamlib start folds plain rig-off and `PANCETTA_MOCK_RIG` into one
//! `rig_enabled = false`, so the gate cannot tell them apart from that; this
//! separate flag carries the distinction. It starts muted (fail closed) and
//! opens only when coordinator construction or a Hamlib (re)start configures
//! it from [`rig_control_off_mutes`].
//!
//! PAN-618: an explicit `rig.ptt.method = "vox"` (the I15 route
//! `AudioOnly`) is the operator's opt-in to transmit audio with rig control
//! off; the dial is then set by hand. Replay never takes that opt-in.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Shared, cloneable "rig control is off" mute. Every clone reads the same
/// state, like `pancetta_hamlib::DataModeReadiness`.
#[derive(Clone, Debug)]
pub(crate) struct RigControlOffMute {
    muted: Arc<AtomicBool>,
    /// PAN-617 test seam: when set, [`RigControlOffMute::is_muted`] reports
    /// `false` whatever the configured state, standing in for a developer
    /// opt-in. Only fixtures that need the mock rig to transmit set it
    /// (the worker harness, `WorkerHarness`, the key-down-confirmation and
    /// SWR/shutdown fixtures); the production default never does.
    #[cfg(any(test, feature = "test-harness"))]
    pub(crate) test_mock_rig_tx: Arc<AtomicBool>,
}

impl Default for RigControlOffMute {
    fn default() -> Self {
        Self::new()
    }
}

impl RigControlOffMute {
    /// A new mute starts muted: nothing transmits until construction (or a
    /// Hamlib start) has decided from the config that it may.
    pub(crate) fn new() -> Self {
        Self {
            muted: Arc::new(AtomicBool::new(true)),
            #[cfg(any(test, feature = "test-harness"))]
            test_mock_rig_tx: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Set whether rig control is off with no developer opt-in.
    pub(crate) fn configure(&self, off: bool) {
        self.muted.store(off, Ordering::Release);
    }

    /// `true` while TX must stay muted because rig control is off.
    pub(crate) fn is_muted(&self) -> bool {
        #[cfg(any(test, feature = "test-harness"))]
        if self.test_mock_rig_tx.load(Ordering::Acquire) {
            return false;
        }
        self.muted.load(Ordering::Acquire)
    }
}

/// `true` when the station must not transmit because rig control is off:
/// `[rig.interface] enabled = false` with neither developer opt-in
/// (`PANCETTA_MOCK_RIG=1`, `--test-tx`) requested, and without the operator
/// opt-in `audio_keyed`.
///
/// PAN-618: `audio_keyed` is "`ptt_line::ptt_route` resolved
/// [`PttRoute::AudioOnly`] (explicit `rig.ptt.method = "vox"`) on a live,
/// non-replay station" ([`vox_opt_in`]). That operator chose to key the
/// interface on audio, so rig-off is their manual-dial VOX station, not
/// decode-only. Every other rig-off station still mutes.
///
/// [`PttRoute::AudioOnly`]: super::ptt_line::PttRoute::AudioOnly
pub(crate) fn rig_control_off_mutes(
    interface_enabled: bool,
    mock_requested: bool,
    test_tx: Option<&str>,
    audio_keyed: bool,
) -> bool {
    !interface_enabled && !mock_requested && test_tx.is_none() && !audio_keyed
}

/// PAN-618: whether `rig` opts into transmitting with rig control off by
/// keying on audio. Only the I15 resolver decides it (`AudioOnly`), and a
/// `--replay` run never qualifies, whatever its config says.
pub(crate) fn vox_opt_in(rig: &pancetta_config::rig::RigConfig, replay: bool) -> bool {
    !replay
        && super::ptt_line::ptt_route(rig, rig.interface.enabled)
            == super::ptt_line::PttRoute::AudioOnly
}
