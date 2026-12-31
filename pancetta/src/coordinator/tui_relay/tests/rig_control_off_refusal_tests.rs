//! PAN-617: a rig-off station with no developer opt-in refuses `c` (start
//! CQ), Space (call a station), F4 (tune) and a manual PTT key-up with the
//! reason, and a never-configured mute refuses (fail closed).

use super::tui_relay_tests::{
    audio_alive, healthy_rig, no_pending, no_pending_frequency, not_in_flight, rig_control_on,
};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8};

/// PAN-617: rig control off with no developer opt-in.
fn rig_control_off_muted() -> crate::coordinator::rig_control_off::RigControlOffMute {
    let mute = crate::coordinator::rig_control_off::RigControlOffMute::new();
    mute.configure(true);
    mute
}

/// PAN-617: `c` on a rig-off station is refused with the reason.
#[test]
fn rig_control_off_refusal_text_startcq() {
    assert_eq!(
        rig_control_off_refusal(&rig_control_off_muted(), "start CQ").as_deref(),
        Some("Can't start CQ — rig control is off (enable [rig.interface] to transmit)"),
    );
    assert_eq!(rig_control_off_refusal(&rig_control_on(), "start CQ"), None);
}

/// PAN-617: Space on a station, rig off, is refused with the reason.
#[test]
fn rig_control_off_refusal_text_callstation() {
    assert_eq!(
        rig_control_off_refusal(&rig_control_off_muted(), &format!("call {}", "K1ABC")).as_deref(),
        Some("Can't call K1ABC — rig control is off (enable [rig.interface] to transmit)"),
    );
    assert_eq!(
        rig_control_off_refusal(&rig_control_on(), "call K1ABC"),
        None
    );
}

/// PAN-617: F4 on a rig-off station is refused with the reason.
#[test]
fn rig_control_off_refusal_text_tune() {
    assert_eq!(
        rig_control_off_refusal(&rig_control_off_muted(), "tune").as_deref(),
        Some("Can't tune — rig control is off (enable [rig.interface] to transmit)"),
    );
    assert_eq!(rig_control_off_refusal(&rig_control_on(), "tune"), None);
}

/// PAN-617: a fresh, never-configured mute refuses (fail closed).
#[test]
fn rig_control_off_refusal_fails_closed_before_configuration() {
    let fresh = crate::coordinator::rig_control_off::RigControlOffMute::new();
    assert!(rig_control_off_refusal(&fresh, "start CQ").is_some());
}

/// PAN-617, manual-PTT path: a key-up on a rig-off station is refused
/// with the gate's reason, everything else healthy.
#[test]
fn ptt_on_refusal_refuses_when_rig_control_is_off() {
    let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
    assert_eq!(
        ptt_on_refusal(
            &tx_policy,
            &Arc::new(AtomicU32::new(0)),
            &Arc::new(AtomicBool::new(true)),
            &no_pending_frequency(),
            &no_pending(),
            &not_in_flight(),
            &healthy_rig(),
            &audio_alive(),
            &{
                let gain = super::super::receive_overload::GainSafety::default();
                gain.confirmed_off(0);
                std::sync::Arc::new(gain)
            },
            &pancetta_hamlib::DataModeReadiness::new(false),
            &rig_control_off_muted(),
        ),
        Some("Can't key PTT — rig control is off".to_string())
    );
}
