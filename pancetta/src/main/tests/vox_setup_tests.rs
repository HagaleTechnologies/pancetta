// PAN-618: the setup wizard offers VOX and applies it without a PTT device.
use super::*;
use pancetta_config::rig::PttMethod;

/// PAN-618 AC10: VOX is the sixth option, after the five existing ones
/// (whose ordinals do not move), asks for no PTT device, and is kept with
/// CAT on or off. Its summary row reads the same label.
#[test]
fn wizard_offers_and_applies_vox_without_a_device() {
    let methods = wizard_ptt_methods();
    assert_eq!(methods.len(), 6);
    assert_eq!(
        methods[5],
        (PttMethod::Vox, "VOX (the interface keys on audio)")
    );
    assert_eq!(methods[0].0, PttMethod::None);
    assert_eq!(methods[4].0, PttMethod::Cm108);
    assert_eq!(wizard_ptt_device_prompt(&PttMethod::Vox), None);

    for cat_enabled in [false, true] {
        let mut cfg = Config::default();
        cfg.rig.interface.enabled = cat_enabled;
        cfg.rig.interface.port = "/dev/ttyUSB0".to_string();
        let chosen = apply_wizard_ptt_choice(&cfg, PttMethod::Vox, None)
            .unwrap_or_else(|reason| panic!("VOX refused with CAT {cat_enabled}: {reason}"));
        assert_eq!(chosen.rig.ptt.method, PttMethod::Vox);
        assert_eq!(chosen.rig.ptt.device, None);
        assert_eq!(
            wizard_ptt_summary(&chosen.rig.ptt),
            "VOX (the interface keys on audio)"
        );
        // No managed-rigctld note: rigctld never keys a VOX station.
        assert_eq!(wizard_rigctld_note(&chosen), None);
        chosen
            .validate()
            .unwrap_or_else(|e| panic!("VOX config invalid with CAT {cat_enabled}: {e}"));
    }
}
