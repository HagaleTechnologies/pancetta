//! PAN-476: `ptt_route` is the one mapping from `rig.ptt` to a keying path,
//! `rigctld_command` carries its `-P`/`-p` pair, and a rigctld-keyed method
//! keys only through pancetta's own matching managed child.

use super::*;
use crate::coordinator::ApplicationCoordinator;
use pancetta_config::rig::PttPolarity;

const CAT: &str = "/dev/ttyUSB0";

#[test]
fn rigctld_opens_device_matches_the_cat_port_or_the_ptt_device() {
    let rig = rig_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1"));
    let ptt = rigctld_ptt(&rig);
    assert!(rigctld_opens_device(CAT, CAT, None));
    assert!(rigctld_opens_device("/dev/ttyUSB1", CAT, Some(&ptt)));
    assert!(!rigctld_opens_device("/dev/ttyUSB2", CAT, Some(&ptt)));
    assert!(!rigctld_opens_device("/dev/ttyUSB1", CAT, None));
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("serial");
    let link = dir.path().join("link");
    std::fs::write(&real, "").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(rigctld_opens_device(
            link.to_str().unwrap(),
            real.to_str().unwrap(),
            None
        ));
        let linked_ptt = rigctld_ptt(&rig_with(
            PttMethod::SerialDtr,
            Some(real.to_str().unwrap()),
        ));
        assert!(rigctld_opens_device(
            link.to_str().unwrap(),
            CAT,
            Some(&linked_ptt)
        ));
    }
}

fn rig_with(method: PttMethod, device: Option<&str>) -> RigConfig {
    let mut rig = RigConfig::default();
    rig.interface.enabled = true;
    rig.interface.port = CAT.to_string();
    rig.ptt.method = method;
    rig.ptt.device = device.map(str::to_string);
    rig
}

fn rigctld_ptt(rig: &RigConfig) -> RigctldPtt {
    match ptt_route(rig, true) {
        PttRoute::Rigctld(ptt) => ptt,
        other => panic!("expected PttRoute::Rigctld, got {other:?}"),
    }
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
fn route_is_cat_while_rig_control_is_off() {
    for method in ALL_METHODS {
        if method == PttMethod::Vox {
            // PAN-618: VOX keeps its audio-only route with CAT off.
            continue;
        }
        for device in [None, Some(CAT), Some("/dev/hidraw0")] {
            let rig = rig_with(method.clone(), device);
            assert_eq!(
                ptt_route(&rig, false),
                PttRoute::Cat,
                "{method:?} {device:?}"
            );
        }
    }
}

#[test]
fn none_and_cat_route_to_cat() {
    for method in [PttMethod::None, PttMethod::Cat] {
        let rig = rig_with(method.clone(), Some("/dev/ttyUSB1"));
        assert_eq!(ptt_route(&rig, true), PttRoute::Cat, "{method:?}");
    }
}

#[test]
fn vox_routes_to_audio_only_with_and_without_cat() {
    // PAN-618: the interface keys on audio. Neither CAT state, nor a stray
    // device or CAT port, gives VOX a hardware keying path.
    for device in [None, Some(CAT), Some("/dev/ttyUSB1"), Some("/dev/hidraw0")] {
        for interface_enabled in [true, false] {
            let mut rig = rig_with(PttMethod::Vox, device);
            rig.interface.enabled = interface_enabled;
            for rig_enabled in [true, false] {
                assert_eq!(
                    ptt_route(&rig, rig_enabled),
                    PttRoute::AudioOnly,
                    "{device:?} interface {interface_enabled} rig_enabled {rig_enabled}"
                );
            }
            assert_eq!(line_target(&rig, true), None);
            assert_eq!(line_target(&rig, false), None);
        }
    }
    // Only VOX takes the audio route.
    for method in ALL_METHODS {
        if method == PttMethod::Vox {
            continue;
        }
        let rig = rig_with(method.clone(), Some("/dev/ttyUSB1"));
        assert_ne!(ptt_route(&rig, true), PttRoute::AudioOnly, "{method:?}");
        assert_ne!(ptt_route(&rig, false), PttRoute::AudioOnly, "{method:?}");
    }
}

#[test]
fn refused_settings_route_to_refused() {
    let mut cases = vec![
        rig_with(PttMethod::Serial, Some("/dev/ttyUSB1")),
        rig_with(PttMethod::Parallel, None),
        rig_with(PttMethod::SerialRts, None),
        rig_with(PttMethod::SerialDtr, Some("  ")),
        rig_with(PttMethod::Cm108, None),
        rig_with(PttMethod::Cm108, Some(CAT)),
    ];
    let mut negative = rig_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1"));
    negative.ptt.polarity = PttPolarity::Negative;
    cases.push(negative);
    for mut rig in cases {
        let mut live = rig.interface.clone();
        live.enabled = true;
        let expected = rig.ptt.refusal(&live).expect("validation refuses it");
        assert_eq!(
            ptt_route(&rig, true),
            PttRoute::Refused(expected.clone()),
            "{:?}",
            rig.ptt
        );
        // Even a config whose interface flag says off (built without
        // validation) is refused once the caller says rig control is live.
        rig.interface.enabled = false;
        assert_eq!(ptt_route(&rig, true), PttRoute::Refused(expected));
    }
}

#[test]
fn separate_port_serial_rts_keeps_the_pancetta_line() {
    let rig = rig_with(PttMethod::SerialRts, Some(" /dev/ttyUSB1 "));
    assert_eq!(ptt_route(&rig, true), PttRoute::Line("/dev/ttyUSB1".into()));
    assert_eq!(line_target(&rig, true), Some("/dev/ttyUSB1".into()));
}

#[test]
fn shared_port_serial_rts_routes_to_rigctld_rts_on_the_cat_port() {
    let mut rig = rig_with(PttMethod::SerialRts, Some(" /dev/ttyUSB0 "));
    rig.interface.port = "/dev/ttyUSB0 ".into();
    let ptt = rigctld_ptt(&rig);
    assert_eq!(ptt.ptt_type(), "RTS");
    assert_eq!(ptt.device(), CAT);
    assert_eq!(ptt.to_string(), "-P RTS -p /dev/ttyUSB0");
    assert_eq!(line_target(&rig, true), None, "pancetta opens no line");
}

#[cfg(unix)]
#[test]
fn serial_rts_on_a_link_to_the_cat_port_routes_to_rigctld() {
    let dir = tempfile::tempdir().unwrap();
    let cat = dir.path().join("ttyCAT");
    std::fs::write(&cat, b"").unwrap();
    let link = dir.path().join("by-id-link");
    std::os::unix::fs::symlink(&cat, &link).unwrap();
    let cat = cat.to_str().unwrap().to_string();
    let mut rig = rig_with(PttMethod::SerialRts, Some(link.to_str().unwrap()));
    rig.interface.port = cat.clone();
    let ptt = rigctld_ptt(&rig);
    assert_eq!(ptt.ptt_type(), "RTS");
    assert_eq!(ptt.device(), cat, "-p repeats the CAT port string");
    assert_eq!(line_target(&rig, true), None);

    rig.ptt.method = PttMethod::SerialDtr;
    let ptt = rigctld_ptt(&rig);
    assert_eq!(ptt.ptt_type(), "DTR");
    assert_eq!(ptt.device(), cat);
}

#[test]
fn serial_dtr_routes_to_rigctld_dtr() {
    let rig = rig_with(PttMethod::SerialDtr, Some(" /dev/ttyUSB1 "));
    let ptt = rigctld_ptt(&rig);
    assert_eq!(ptt.to_string(), "-P DTR -p /dev/ttyUSB1");

    let rig = rig_with(PttMethod::SerialDtr, Some(CAT));
    assert_eq!(rigctld_ptt(&rig).to_string(), "-P DTR -p /dev/ttyUSB0");
    assert_eq!(line_target(&rig, true), None);
}

#[test]
fn cm108_routes_to_rigctld_cm108() {
    let rig = rig_with(PttMethod::Cm108, Some(" /dev/hidraw0 "));
    let ptt = rigctld_ptt(&rig);
    assert_eq!(ptt.ptt_type(), "CM108");
    assert_eq!(ptt.device(), "/dev/hidraw0");
    assert_eq!(ptt.to_string(), "-P CM108 -p /dev/hidraw0");
    assert_eq!(line_target(&rig, true), None);
}

#[test]
fn managed_rigctld_argv_carries_the_ptt_type() {
    for (method, device, tail) in [
        (
            PttMethod::Cm108,
            "/dev/hidraw0",
            ["-P", "CM108", "-p", "/dev/hidraw0"],
        ),
        (
            PttMethod::SerialDtr,
            "/dev/ttyUSB1",
            ["-P", "DTR", "-p", "/dev/ttyUSB1"],
        ),
        (PttMethod::SerialRts, CAT, ["-P", "RTS", "-p", CAT]),
    ] {
        let ptt = rigctld_ptt(&rig_with(method.clone(), Some(device)));
        let command = ApplicationCoordinator::rigctld_command(
            3073,
            CAT,
            38400,
            "127.0.0.1",
            4532,
            Some(&ptt),
        );
        assert_eq!(command.get_program(), "rigctld");
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let mut expected: Vec<&str> = vec![
            "-m",
            "3073",
            "-r",
            CAT,
            "-s",
            "38400",
            "-t",
            "4532",
            "-T",
            "127.0.0.1",
        ];
        expected.extend(tail);
        assert_eq!(args, expected, "{method:?}");
    }
    let command =
        ApplicationCoordinator::rigctld_command(3073, CAT, 38400, "127.0.0.1", 4532, None);
    let args: Vec<String> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(!args.iter().any(|a| a == "-P" || a == "-p"), "{args:?}");
}

#[test]
fn rigctld_ptt_refusal_needs_the_matching_managed_child() {
    let wanted = rigctld_ptt(&rig_with(PttMethod::Cm108, Some("/dev/hidraw0")));
    let other = rigctld_ptt(&rig_with(PttMethod::SerialDtr, Some("/dev/hidraw0")));
    let endpoint = "127.0.0.1:4532";
    let not_started = "PTT: rig.ptt.method = \"cm108\" keys through a rigctld that pancetta \
                       starts with -P CM108 -p /dev/hidraw0, but the rigctld listening on \
                       127.0.0.1:4532 was not started that way by this pancetta. TX will not \
                       key. Stop that rigctld and restart pancetta, or set rig.ptt.method = \
                       \"cat\" to key through that rigctld's own PTT settings.";
    let not_running = "PTT: rig.ptt.method = \"cm108\" keys through a rigctld that pancetta \
                       starts with -P CM108 -p /dev/hidraw0, but that rigctld is not running \
                       (it failed to start or exited). TX will not key; check the rigctld lines \
                       in the log and restart pancetta.";
    let not_listening = "PTT: Managed rigctld was still not listening after 8 s at \
                         127.0.0.1:4532. TX will not key. Check the rigctld log, then restart \
                         pancetta or reselect the rig.";
    let wait = Some(Duration::from_secs(8));
    let method = PttMethod::Cm108;
    for listening in [true, false] {
        for bind_timeout in [None, wait] {
            assert_eq!(
                rigctld_ptt_refusal(
                    &method,
                    &wanted,
                    Some(&wanted),
                    listening,
                    bind_timeout,
                    endpoint
                ),
                None,
                "the matching managed child keys (listening {listening}, {bind_timeout:?})"
            );
        }
    }
    for bind_timeout in [None, wait] {
        assert_eq!(
            rigctld_ptt_refusal(&method, &wanted, None, true, bind_timeout, endpoint).as_deref(),
            Some(not_started),
            "an external listener keeps its refusal ({bind_timeout:?})"
        );
        assert_eq!(
            rigctld_ptt_refusal(&method, &wanted, Some(&other), true, bind_timeout, endpoint)
                .as_deref(),
            Some(not_started),
            "a managed child spawned for another method is not this one"
        );
    }
    assert_eq!(
        rigctld_ptt_refusal(&method, &wanted, None, false, None, endpoint).as_deref(),
        Some(not_running)
    );
    assert_eq!(
        rigctld_ptt_refusal(&method, &wanted, Some(&other), false, None, endpoint).as_deref(),
        Some(not_running)
    );
    // PAN-541: a live managed child that never listened within the wait.
    assert_eq!(
        rigctld_ptt_refusal(&method, &wanted, None, false, wait, endpoint).as_deref(),
        Some(not_listening)
    );
    assert_eq!(
        rigctld_ptt_refusal(
            &method,
            &wanted,
            None,
            false,
            Some(Duration::from_millis(1500)),
            endpoint
        )
        .as_deref(),
        Some(
            "PTT: Managed rigctld was still not listening after 1500 ms at 127.0.0.1:4532. TX \
             will not key. Check the rigctld log, then restart pancetta or reselect the rig."
        )
    );
}

/// PAN-618: the audio-keyed adapter acknowledges key-down and release
/// itself (the mock rig never sees `set_ptt`), reports the reservation, and
/// with rig control off hides the mock's simulated SWR from I20.
#[tokio::test]
async fn audio_keyed_rig_reserves_without_reaching_the_rig() {
    use pancetta_hamlib::{MockRig, PttState, RigControl, Vfo};
    let mock = Arc::new(MockRig::default());
    let rig = AudioKeyedRig::new(mock.clone()).without_rig_meters();
    rig.connect().await.unwrap();
    rig.set_ptt(Vfo::Current, PttState::On).await.unwrap();
    assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::On);
    assert_eq!(mock.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
    rig.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
    assert!(!rig.reports_swr().await.unwrap());
    assert!(rig.get_swr().await.is_err());
    rig.set_frequency(Vfo::Current, 14_074_000).await.unwrap();
    assert_eq!(mock.get_frequency(Vfo::Current).await.unwrap(), 14_074_000);
}
