//! PAN-357, PAN-476: `rig.ptt.method` is refused at validation unless it has
//! a keying path. `serial_rts`, `serial_dtr` and `cm108` need a device and
//! positive polarity; only `cm108` refuses the CAT port.

use super::*;

fn rig_with(method: PttMethod, enabled: bool) -> RigConfig {
    let mut rig = RigConfig::default();
    rig.interface.enabled = enabled;
    rig.interface.port = "/dev/ttyUSB0".to_string();
    rig.ptt.method = method;
    rig
}

fn validation_message(rig: &RigConfig) -> String {
    match rig.validate_section() {
        Err(ConfigError::Validation(message)) => message,
        other => panic!("expected ConfigError::Validation, got {other:?}"),
    }
}

fn unimplemented_sentence(name: &str) -> String {
    format!(
        "rig.ptt.method = \"{name}\" is not implemented. Use \"cat\" or \"none\" to key through \
         rigctld, \"serial_rts\" or \"serial_dtr\" with rig.ptt.device to key a serial line, \
         \"cm108\" with rig.ptt.device to key a CM108 GPIO, or \"vox\" to key on audio."
    )
}

const ALL_METHODS: [PttMethod; 11] = [
    PttMethod::None,
    PttMethod::Cat,
    PttMethod::Serial,
    PttMethod::Parallel,
    PttMethod::Usb,
    PttMethod::SoundCard,
    PttMethod::Vox,
    PttMethod::Network,
    PttMethod::SerialRts,
    PttMethod::SerialDtr,
    PttMethod::Cm108,
];

#[test]
fn unimplemented_methods_are_refused_while_rig_control_is_on() {
    for (method, name) in [
        (PttMethod::Parallel, "parallel"),
        (PttMethod::Usb, "usb"),
        (PttMethod::SoundCard, "sound_card"),
        (PttMethod::Network, "network"),
    ] {
        let rig = rig_with(method.clone(), true);
        assert_eq!(
            validation_message(&rig),
            unimplemented_sentence(name),
            "{method:?} must be refused with the not-implemented sentence"
        );
        let err = rig.validate_section().unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("Validation error: {}", unimplemented_sentence(name))
        );
    }
}

#[test]
fn plain_serial_is_refused_and_points_to_serial_rts() {
    let rig = rig_with(PttMethod::Serial, true);
    assert_eq!(
        validation_message(&rig),
        "rig.ptt.method = \"serial\" is not implemented: it does not say which line keys the \
         rig. Use \"serial_rts\" or \"serial_dtr\" with rig.ptt.device."
    );
}

#[test]
fn none_and_cat_still_validate() {
    for method in [PttMethod::None, PttMethod::Cat] {
        let rig = rig_with(method.clone(), true);
        assert!(
            rig.validate_section().is_ok(),
            "{method:?} must validate with rig control on: {:?}",
            rig.validate_section()
        );
    }
}

#[test]
fn vox_validates_with_cat_on_or_off_and_needs_no_device() {
    // PAN-618: the interface keys on audio, so there is no PTT device to name.
    for enabled in [true, false] {
        let rig = rig_with(PttMethod::Vox, enabled);
        assert_eq!(rig.ptt.device, None);
        assert!(
            rig.validate_section().is_ok(),
            "vox must validate with rig control {}: {:?}",
            if enabled { "on" } else { "off" },
            rig.validate_section()
        );
        assert_eq!(rig.ptt.refusal(&rig.interface), None);
    }
}

#[test]
fn methods_are_not_checked_while_rig_control_is_off() {
    for method in ALL_METHODS {
        let rig = rig_with(method.clone(), false);
        assert!(
            rig.validate_section().is_ok(),
            "{method:?} must validate with rig control off: {:?}",
            rig.validate_section()
        );
    }
}

#[test]
fn serial_rts_accepts_the_ticket_spelling_and_writes_snake_case() {
    for spelling in ["serial_rts", "serial-rts"] {
        let ptt: PttConfig = toml::from_str(&format!(
            "method = \"{spelling}\"\ndevice = \"/dev/ttyUSB1\"\n"
        ))
        .unwrap_or_else(|e| panic!("{spelling} must parse: {e}"));
        assert_eq!(ptt.method, PttMethod::SerialRts, "{spelling}");
        let written = toml::to_string(&ptt).expect("PttConfig serializes");
        assert!(
            written.contains("method = \"serial_rts\""),
            "a save writes the snake_case name, got:\n{written}"
        );
        assert!(!written.contains("serial-rts"), "{written}");
    }
    assert_eq!(PttMethod::SerialRts.config_name(), "serial_rts");
}

#[test]
fn serial_rts_needs_a_device() {
    let sentence = "rig.ptt.method = \"serial_rts\" needs rig.ptt.device, the serial port whose \
                    RTS line keys the rig.";
    for device in [None, Some(""), Some("   ")] {
        let mut rig = rig_with(PttMethod::SerialRts, true);
        rig.ptt.device = device.map(str::to_string);
        assert_eq!(validation_message(&rig), sentence, "device {device:?}");
    }
}

#[test]
fn serial_rts_accepts_the_cat_port() {
    let mut rig = rig_with(PttMethod::SerialRts, true);
    rig.ptt.device = Some(" /dev/ttyUSB0 ".to_string());
    rig.interface.port = " /dev/ttyUSB0".to_string();
    assert!(
        rig.validate_section().is_ok(),
        "serial_rts on the CAT port must validate (PAN-476): {:?}",
        rig.validate_section()
    );
    assert_eq!(rig.ptt.refusal(&rig.interface), None);

    // A blank device and negative polarity are still refused.
    rig.ptt.device = Some("  ".to_string());
    assert!(validation_message(&rig).contains("needs rig.ptt.device"));
    rig.ptt.device = Some("/dev/ttyUSB0".to_string());
    rig.ptt.polarity = PttPolarity::Negative;
    assert!(validation_message(&rig).contains("\"negative\" is not implemented for serial_rts"));
}

#[test]
fn serial_rts_refuses_negative_polarity() {
    let mut rig = rig_with(PttMethod::SerialRts, true);
    rig.ptt.device = Some("/dev/ttyUSB1".to_string());
    rig.ptt.polarity = PttPolarity::Negative;
    assert_eq!(
        validation_message(&rig),
        "rig.ptt.polarity = \"negative\" is not implemented for serial_rts: an inverted RTS line \
         would key the rig whenever pancetta is not holding it."
    );
}

#[test]
fn serial_rts_with_a_separate_device_validates() {
    let mut rig = rig_with(PttMethod::SerialRts, true);
    rig.ptt.device = Some("/dev/ttyUSB1".to_string());
    assert!(
        rig.validate_section().is_ok(),
        "{:?}",
        rig.validate_section()
    );
    assert_eq!(rig.ptt.refusal(&rig.interface), None);
}

#[test]
fn cm108_and_serial_dtr_parse_and_write_snake_case() {
    for (spelling, method, name) in [
        ("cm108", PttMethod::Cm108, "cm108"),
        ("serial_dtr", PttMethod::SerialDtr, "serial_dtr"),
        ("serial-dtr", PttMethod::SerialDtr, "serial_dtr"),
    ] {
        let ptt: PttConfig = toml::from_str(&format!(
            "method = \"{spelling}\"\ndevice = \"/dev/hidraw0\"\n"
        ))
        .unwrap_or_else(|e| panic!("{spelling} must parse: {e}"));
        assert_eq!(ptt.method, method, "{spelling}");
        let written = toml::to_string(&ptt).expect("PttConfig serializes");
        assert!(
            written.contains(&format!("method = \"{name}\"")),
            "a save writes the snake_case name {name}, got:\n{written}"
        );
        assert!(!written.contains("serial-dtr"), "{written}");
        assert_eq!(method.config_name(), name);
    }
}

#[test]
fn cm108_needs_a_hid_device() {
    let sentence = "rig.ptt.method = \"cm108\" needs rig.ptt.device, the CM108 HID device whose \
                    GPIO keys the rig (for example /dev/hidraw0).";
    for device in [None, Some(""), Some("   ")] {
        let mut rig = rig_with(PttMethod::Cm108, true);
        rig.ptt.device = device.map(str::to_string);
        assert_eq!(validation_message(&rig), sentence, "device {device:?}");
    }
}

#[test]
fn serial_dtr_needs_a_device() {
    let sentence = "rig.ptt.method = \"serial_dtr\" needs rig.ptt.device, the serial port whose \
                    DTR line keys the rig.";
    for device in [None, Some(""), Some("   ")] {
        let mut rig = rig_with(PttMethod::SerialDtr, true);
        rig.ptt.device = device.map(str::to_string);
        assert_eq!(validation_message(&rig), sentence, "device {device:?}");
    }
}

#[test]
fn cm108_refuses_the_cat_port() {
    let mut rig = rig_with(PttMethod::Cm108, true);
    rig.ptt.device = Some(" /dev/ttyUSB0 ".to_string());
    assert_eq!(
        validation_message(&rig),
        "rig.ptt.device = \"/dev/ttyUSB0\" is the CAT port (rig.interface.port). cm108 needs \
         the CM108 HID device (for example /dev/hidraw0), not a serial port."
    );
}

#[test]
fn serial_dtr_accepts_the_cat_port() {
    let mut rig = rig_with(PttMethod::SerialDtr, true);
    rig.ptt.device = Some(" /dev/ttyUSB0 ".to_string());
    assert!(
        rig.validate_section().is_ok(),
        "serial_dtr on the CAT port must validate: {:?}",
        rig.validate_section()
    );
}

#[test]
fn rigctld_keyed_methods_refuse_negative_polarity() {
    for (method, device, sentence) in [
        (
            PttMethod::SerialDtr,
            "/dev/ttyUSB1",
            "rig.ptt.polarity = \"negative\" is not implemented for serial_dtr: rigctld raises \
             DTR to transmit and has no setting for an inverted line.",
        ),
        (
            PttMethod::Cm108,
            "/dev/hidraw0",
            "rig.ptt.polarity = \"negative\" is not implemented for cm108: rigctld drives the \
             CM108 GPIO high to transmit and has no setting for an inverted pin.",
        ),
    ] {
        let mut rig = rig_with(method.clone(), true);
        rig.ptt.device = Some(device.to_string());
        rig.ptt.polarity = PttPolarity::Negative;
        assert_eq!(validation_message(&rig), sentence, "{method:?}");
    }
}

#[test]
fn cm108_and_serial_dtr_with_a_device_validate() {
    for (method, device) in [
        (PttMethod::Cm108, "/dev/hidraw0"),
        (PttMethod::SerialDtr, "/dev/ttyUSB1"),
    ] {
        let mut rig = rig_with(method.clone(), true);
        rig.ptt.device = Some(device.to_string());
        assert!(
            rig.validate_section().is_ok(),
            "{method:?} on {device}: {:?}",
            rig.validate_section()
        );
        assert_eq!(rig.ptt.refusal(&rig.interface), None);
    }
}
