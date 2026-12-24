//! PAN-567: the native decode loop's history tap. Every decode still reaches
//! the TUI channel when the history cannot be written or its writer stalls,
//! and the real decode thread writes the Rx line with and without the TUI.

use super::relay_native_decode;
use crate::coordinator::decode_history::{
    DecodeHistory, HistoryFile, TestOptions, WriterGate, HISTORY_FILE_SUFFIX,
};
use crate::coordinator::pipeline::{DecodeOrigin, RelayedDecode};
use pancetta_core::time::UtcTimestamp;
use pancetta_ft8::{DecodedMessage, Ft8Message, Protocol};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn warn_lines(&self) -> Vec<String> {
        self.text()
            .lines()
            .filter(|l| l.contains(" WARN ") && l.contains("pancetta::decode_history"))
            .map(str::to_string)
            .collect()
    }
}

fn capture_logs() -> (Capture, tracing::subscriber::DefaultGuard) {
    let capture = Capture(Arc::new(Mutex::new(Vec::new())));
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}

/// A history file on a full disk: every write fails.
struct FullDisk;

impl Read for FullDisk {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl Write for FullDisk {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "no space left on device",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for FullDisk {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Ok(0)
    }
}

impl HistoryFile for FullDisk {
    fn truncate_to(&mut self, _: u64) -> io::Result<()> {
        Ok(())
    }
}

fn decode(text: &str) -> DecodedMessage {
    let mut d = DecodedMessage::new(Ft8Message::from_text(text), -7.0, 1.0, 1450.0, 0.2);
    d.text = text.to_string();
    d
}

fn slot() -> UtcTimestamp {
    UtcTimestamp::from_ymd_hms(2027, 1, 5, 12, 30, 15).unwrap()
}

#[test]
fn full_disk_keeps_all_ten_decodes_flowing_with_one_warning() {
    let (capture, _guard) = capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let history = DecodeHistory::open_for_test(TestOptions {
        opener: Some(Arc::new(|_: &Path| {
            Ok(Box::new(FullDisk) as Box<dyn HistoryFile + Send>)
        })),
        ..TestOptions::new(dir.path(), slot())
    });
    let (tx, rx) = crossbeam_channel::bounded::<RelayedDecode>(500);

    for n in 0..10 {
        relay_native_decode(
            &tx,
            &history,
            &decode(&format!("CQ DL{n}ABC JO31")),
            14_074_000,
            slot(),
            Protocol::Ft8,
        );
    }
    history.drain_for_test();

    let relayed: Vec<RelayedDecode> = rx.try_iter().collect();
    assert_eq!(relayed.len(), 10, "every decode reaches the TUI");
    for (n, r) in relayed.iter().enumerate() {
        assert_eq!(r.message.text, format!("CQ DL{n}ABC JO31"), "in order");
        assert_eq!(r.origin, DecodeOrigin::Native);
        assert_eq!(r.dial_hz, 14_074_000);
    }
    let warns = capture.warn_lines();
    assert_eq!(warns.len(), 1, "exactly one warning: {warns:?}");
    assert!(warns[0].contains("no space left on device"), "{warns:?}");
}

#[test]
fn relay_never_waits_on_a_stalled_history() {
    let dir = tempfile::tempdir().unwrap();
    let gate = WriterGate::closed();
    let history = DecodeHistory::open_for_test(TestOptions {
        capacity: 2,
        gate: Some(gate.clone()),
        ..TestOptions::new(dir.path(), slot())
    });
    let (tx, rx) = crossbeam_channel::bounded::<RelayedDecode>(500);

    let started = Instant::now();
    for n in 0..10 {
        relay_native_decode(
            &tx,
            &history,
            &decode(&format!("CQ DL{n}ABC JO31")),
            14_074_000,
            slot(),
            Protocol::Ft8,
        );
    }
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "relay waited {:?}",
        started.elapsed()
    );
    assert_eq!(rx.try_iter().count(), 10, "all 10 decodes arrive");
    assert!(
        history.lost_lines() > 0,
        "lines that do not fit are counted"
    );
    gate.open();
    history.drain_for_test();
}

/// FT8 audio for `text` at `hz`, inside a 15 s window whose frame starts
/// `dt` seconds after the window's nominal start.
fn synthesized_window(text: &str, hz: f64, dt: f64) -> Vec<f32> {
    let symbols = pancetta_ft8::Ft8Encoder::new()
        .encode_message(text, None)
        .expect("encodable");
    // `modulate_symbols` adds its offset to the 1500 Hz base tone.
    let audio = pancetta_ft8::Ft8Modulator::new_default()
        .unwrap()
        .modulate_symbols(&symbols, hz - pancetta_ft8::BASE_FREQUENCY)
        .unwrap();
    let mut window = vec![0.0f32; 180_000];
    let start = ((crate::coordinator::WINDOW_LEAD_SECS + dt) * 12_000.0) as usize;
    let end = (start + audio.len()).min(window.len());
    window[start..end].copy_from_slice(&audio[..end - start]);
    window
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decode_thread_writes_the_rx_line_headless_and_with_tui() {
    for headless in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let mut coordinator = crate::coordinator::ApplicationCoordinator::new(
            pancetta_config::Config::default(),
            None,
            true, // no_audio
            headless,
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Vec::new(),
            home.path().join("config.toml"),
            true,
            Some(home.path().to_path_buf()),
        )
        .await
        .expect("coordinator creation should succeed");
        coordinator.pancetta_home_override = Some(home.path().to_path_buf());
        coordinator.init_decode_handles();
        crate::coordinator::pipeline::register_decode_bus_channels(&coordinator.message_bus)
            .await
            .unwrap();
        let tui_rx = coordinator.take_tui_decode_receiver_for_test();
        coordinator.start_ft8_pipeline().await.unwrap();

        let to_decoder = coordinator.decode_handles().unwrap().dsp_to_ft8_tx.clone();
        to_decoder
            .send(crate::coordinator::pipeline::DecodeWindow {
                samples: synthesized_window("CQ DL1ABC JO31", 1450.0, 0.2),
                dial_hz: 14_074_000,
                sweep: None,
                slot: crate::coordinator::pipeline::WindowSlot {
                    start: slot(),
                    slot_ns: pancetta_core::slot::SLOT_NS,
                },
            })
            .unwrap();

        let file = home
            .path()
            .join(".pancetta")
            .join("history")
            .join(format!("2027-01{HISTORY_FILE_SUFFIX}"));
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut found = None;
        while found.is_none() && Instant::now() < deadline {
            while tui_rx.try_recv().is_ok() {}
            if let Ok(content) = std::fs::read_to_string(&file) {
                found = content
                    .lines()
                    .find(|l| l.ends_with(" CQ DL1ABC JO31"))
                    .map(str::to_string);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        coordinator
            .shutdown_signal
            .store(true, std::sync::atomic::Ordering::Release);

        let line = found.unwrap_or_else(|| panic!("headless={headless}: no Rx line in {file:?}"));
        assert!(
            line.starts_with("270105_123015    14.074 Rx FT8 "),
            "headless={headless}: {line:?}"
        );
        let hz: i64 = line[42..47].trim().parse().expect("Hz column");
        assert!((1447..=1453).contains(&hz), "headless={headless}: {line:?}");
    }
}
