use crate::coordinator::{
    pipeline::{DecodeWindow, WindowSlot},
    wsjtx_dt::{is_ft8lib_origin, test_support::synthesized_ft8_window},
};
use crate::message_bus::{ComponentId, MessageType};
use pancetta_config::{Config, OperatingMode};
use pancetta_core::{slot::SLOT_NS, time::UtcTimestamp};
use pancetta_ft8::DecodedMessage;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn punctual_station_reads_zero_in_all_txt_and_wsjtx_udp() {
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.network.wsjtx_udp.enabled = true;
    let mut coordinator = crate::coordinator::ApplicationCoordinator::new(
        config,
        None,
        true,
        true,
        None,
        None,
        None,
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        home.path().join("config.toml"),
        true,
        Some(home.path().to_path_buf()),
    )
    .await
    .unwrap();
    coordinator.pancetta_home_override = Some(home.path().to_path_buf());
    coordinator.init_decode_handles();
    crate::coordinator::pipeline::register_decode_bus_channels(&coordinator.message_bus)
        .await
        .unwrap();
    let tui_rx = coordinator.take_tui_decode_receiver_for_test();
    let (_, udp_rx) = coordinator
        .message_bus
        .create_channel(ComponentId::WsjtxUdp)
        .await
        .unwrap();
    coordinator.start_ft8_pipeline().await.unwrap();
    let mut window = synthesized_ft8_window("CQ DL1ABC JO31", 1450.0, 0.5);
    window.resize(180_000, 0.0);
    coordinator
        .decode_handles()
        .unwrap()
        .dsp_to_ft8_tx
        .send(DecodeWindow {
            samples: window,
            dial_hz: 14_074_000,
            sweep: None,
            slot: WindowSlot {
                start: UtcTimestamp::from_ymd_hms(2027, 1, 5, 12, 30, 15).unwrap(),
                slot_ns: SLOT_NS,
            },
        })
        .unwrap();
    let file = home.path().join(".pancetta/history/2027-01-ALL.TXT");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut line = None;
    let mut tui: Option<DecodedMessage> = None;
    let mut udp: Option<DecodedMessage> = None;
    while Instant::now() < deadline && (line.is_none() || tui.is_none() || udp.is_none()) {
        if let Ok(content) = std::fs::read_to_string(&file) {
            line = content
                .lines()
                .find(|l| l.ends_with(" CQ DL1ABC JO31"))
                .map(str::to_string);
        }
        while let Ok(d) = tui_rx.try_recv() {
            if d.message.text == "CQ DL1ABC JO31" {
                tui = Some(d.message);
            }
        }
        while let Ok(event) = udp_rx.try_recv() {
            if let MessageType::DecodedMessage(d) = event.message_type {
                if d.text == "CQ DL1ABC JO31" {
                    udp = Some(d);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    coordinator.shutdown_signal.store(true, Ordering::Release);
    let line = line.expect("ALL.TXT Rx line");
    assert!(
        line[37..42].trim().parse::<f64>().unwrap().abs() <= 0.1,
        "{line}"
    );
    let udp = udp.expect("UDP bus decode");
    let tui = tui.expect("TUI decode");
    let crate::coordinator::wsjtx_udp::codec::OutMsg::Decode { delta_time, .. } =
        crate::coordinator::wsjtx_udp::decode_to_msg(&udp, OperatingMode::Ft8).unwrap()
    else {
        panic!()
    };
    assert!(delta_time.abs() <= 0.1);
    for d in [&udp, &tui] {
        let expected = 0.5 + if is_ft8lib_origin(d) { 0.16 } else { 0.0 };
        assert!((d.time_offset - expected).abs() <= 0.1, "{}", d.time_offset);
    }
}
