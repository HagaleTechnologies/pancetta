//! PAN-357, PAN-476: the rig picker refuses PTT settings validation would
//! reject.

use super::*;
use pancetta_config::rig::{PttMethod, RigConfig};

fn live(device: Option<&str>) -> RigConfig {
    let mut rig = RigConfig::default();
    rig.interface.enabled = true;
    rig.interface.port = "/dev/ttyUSB0".into();
    rig.ptt.method = PttMethod::Cat;
    rig.ptt.device = device.map(str::to_string);
    rig
}

#[test]
fn select_rig_ptt_refusal_names_the_rule() {
    assert_eq!(
        select_rig_ptt_refusal(&live(None), "/dev/ttyUSB0", &PttMethod::SerialRts).as_deref(),
        Some(
            "rig.ptt.method = \"serial_rts\" needs rig.ptt.device, the serial port whose \
             RTS line keys the rig."
        )
    );
    assert_eq!(
        select_rig_ptt_refusal(&live(None), "/dev/ttyUSB0", &PttMethod::Cm108).as_deref(),
        Some(
            "rig.ptt.method = \"cm108\" needs rig.ptt.device, the CM108 HID device whose \
             GPIO keys the rig (for example /dev/hidraw0)."
        )
    );
    // PAN-476: cm108 still refuses a CAT port equal to rig.ptt.device.
    assert_eq!(
        select_rig_ptt_refusal(
            &live(Some("/dev/ttyUSB1")),
            "/dev/ttyUSB1",
            &PttMethod::Cm108
        )
        .as_deref(),
        Some(
            "rig.ptt.device = \"/dev/ttyUSB1\" is the CAT port (rig.interface.port). \
             cm108 needs the CM108 HID device (for example /dev/hidraw0), not a serial port."
        )
    );
    // PAN-618: vox is a keying path now; a legacy method is still refused.
    assert!(
        select_rig_ptt_refusal(&live(None), "/dev/ttyUSB0", &PttMethod::Parallel)
            .is_some_and(|r| r.contains("\"parallel\" is not implemented"))
    );
}

/// PAN-618 AC11: the rig picker's apply accepts VOX with rig control on or
/// off, with no PTT device.
#[test]
fn select_rig_accepts_vox() {
    assert_eq!(
        select_rig_ptt_refusal(&live(None), "/dev/ttyUSB0", &PttMethod::Vox),
        None
    );
    let mut off = live(None);
    off.interface.enabled = false;
    assert_eq!(
        select_rig_ptt_refusal(&off, "/dev/ttyUSB0", &PttMethod::Vox),
        None
    );
}

/// PAN-618 AC15: an idle `p` on a VOX station is refused with the
/// audio-keying line: no PTT-on is enqueued and no TX edge is shown. A
/// keyed press still unkeys (the refusal never runs on that branch).
#[tokio::test]
async fn vox_manual_ptt_refuses_idle_key_down() {
    use crate::message_bus::{MessageBus, RigControlMessage, SendIfOutcome};
    use std::sync::atomic::AtomicBool;

    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let abort = AtomicBool::new(false);

    let idle = AtomicBool::new(false);
    let press = manual_ptt_toggle(&bus, &gate, &idle, &abort, || {
        manual_ptt_vox_refusal(true).or_else(|| panic!("VOX refuses before any other gate"))
    })
    .await;
    assert_eq!(
        press,
        ManualPttPress::Refused("Can't key PTT — this interface keys on audio (VOX)".into())
    );
    assert_eq!(
        manual_ptt_feedback(&press),
        (
            None,
            Some("Can't key PTT — this interface keys on audio (VOX)".to_string())
        )
    );
    assert!(hamlib_rx.try_recv().is_err(), "no PTT-on was enqueued");
    assert_eq!(manual_ptt_vox_refusal(false), None);

    let keyed = AtomicBool::new(true);
    let press =
        manual_ptt_toggle(&bus, &gate, &keyed, &abort, || manual_ptt_vox_refusal(true)).await;
    assert_eq!(press, ManualPttPress::KeyUp(SendIfOutcome::Enqueued));
    let sent = hamlib_rx.try_recv().unwrap();
    assert!(matches!(
        sent.message_type,
        MessageType::RigControl(RigControlMessage::SetPtt { state: false })
    ));
}

#[test]
fn select_rig_ptt_refusal_allows_valid_choices() {
    for method in [PttMethod::Cat, PttMethod::None] {
        assert_eq!(
            select_rig_ptt_refusal(&live(None), "/dev/ttyUSB0", &method),
            None
        );
    }
    assert_eq!(
        select_rig_ptt_refusal(
            &live(Some("/dev/ttyUSB1")),
            "/dev/ttyUSB0",
            &PttMethod::SerialRts
        ),
        None
    );
    // PAN-476: serial_rts may share the CAT port (managed rigctld keys it).
    assert_eq!(
        select_rig_ptt_refusal(
            &live(Some("/dev/ttyUSB1")),
            "/dev/ttyUSB1",
            &PttMethod::SerialRts
        ),
        None
    );
    for (method, device) in [
        (PttMethod::SerialDtr, "/dev/ttyUSB1"),
        (PttMethod::Cm108, "/dev/hidraw0"),
    ] {
        assert_eq!(
            select_rig_ptt_refusal(&live(Some(device)), "/dev/ttyUSB0", &method),
            None,
            "{method:?}"
        );
    }
    // With rig control off the method is not checked.
    let mut off = live(None);
    off.interface.enabled = false;
    assert_eq!(
        select_rig_ptt_refusal(&off, "/dev/ttyUSB0", &PttMethod::SerialRts),
        None
    );
}
