//! PAN-567: every frame whose audio the real TX worker enqueues gets one
//! `Tx` line in the decode history, built from the same record as
//! `tx-log.jsonl`; a frame whose audio is not enqueued gets none.
use super::super::decode_history::HISTORY_FILE_SUFFIX;
use super::super::tx_log::{tx_log_path, TxFrameRecord};
use super::tx_log_worker_tests::fill_channel;
use super::worker_gate_tests::{await_completion, request, worker_harness, Harness};
use crate::message_bus::{
    ComponentId, ComponentMessage, MessageType, TransmitRequestItem, TxOrigin,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const TEXT: &str = "DL1ABC K5TEST EM10";

/// Every line of every `*-ALL.TXT` under `<home>/.pancetta/history`, after
/// the writer handled everything queued so far.
fn history_lines(h: &Harness) -> Vec<String> {
    let history = h
        .coordinator
        .decode_history
        .as_ref()
        .expect("the TX worker created the decode history");
    history.drain_for_test();
    let dir = history.dir().expect("history enabled").to_path_buf();
    let mut names: Vec<_> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(HISTORY_FILE_SUFFIX))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
        .iter()
        .flat_map(|n| {
            std::fs::read_to_string(dir.join(n))
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

async fn await_history_lines(h: &Harness, n: usize, within: Duration) -> Vec<String> {
    let deadline = Instant::now() + within;
    loop {
        let lines = history_lines(h);
        if lines.len() >= n || Instant::now() >= deadline {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn tx_log_records(h: &Harness) -> Vec<TxFrameRecord> {
    let path = tx_log_path(h.coordinator.pancetta_home_override.as_deref());
    std::fs::read_to_string(&path)
        .map(|content| {
            content
                .lines()
                .map(|line| serde_json::from_str(line).expect("one record per line"))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sent_frame_adds_one_tx_line_with_its_text() {
    let h = worker_harness().await;
    h.coordinator
        .operating_frequency_hz
        .store(14_074_000, Ordering::Relaxed);

    request(&h, TEXT).await;
    let (completed, _, _) = await_completion(&h, TEXT, Duration::from_secs(45)).await;
    assert_eq!(completed, Some(true), "the frame must complete");

    let lines = await_history_lines(&h, 1, Duration::from_secs(5)).await;
    assert_eq!(lines.len(), 1, "exactly one history line: {lines:?}");
    let line = &lines[0];
    assert!(
        line.contains("    14.074 Tx FT8      0  0.0 1500 DL1ABC K5TEST EM10"),
        "{line:?}"
    );
    assert!(line.ends_with(TEXT), "{line:?}");

    let records = tx_log_records(&h);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        &line[..13],
        records[0].utc.strftime("%y%m%d_%H%M%S").to_string(),
        "history and tx-log.jsonl carry one instant"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bundle_adds_one_tx_line_per_item_with_one_timestamp() {
    let h = worker_harness().await;
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::MultiTransmitRequest {
                items: vec![
                    TransmitRequestItem {
                        attempt_id: None,
                        message_text: "CQ N0CALL FN20".to_string(),
                        frequency_offset: 1000.0,
                        qso_id: None,
                        origin: TxOrigin::Local,
                        remote_client_key_id: None,
                    },
                    TransmitRequestItem {
                        attempt_id: None,
                        message_text: "CQ N0CALL EN27".to_string(),
                        frequency_offset: 1600.0,
                        qso_id: None,
                        origin: TxOrigin::Local,
                        remote_client_key_id: None,
                    },
                ],
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();

    let lines = await_history_lines(&h, 2, Duration::from_secs(45)).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].ends_with(" Tx FT8      0  0.0 1000 CQ N0CALL FN20"),
        "{lines:?}"
    );
    assert!(
        lines[1].ends_with(" Tx FT8      0  0.0 1600 CQ N0CALL EN27"),
        "{lines:?}"
    );
    assert_eq!(
        lines[0][..13],
        lines[1][..13],
        "one bundle, one key instant"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frame_whose_audio_is_not_enqueued_adds_no_tx_line() {
    let h = worker_harness().await;
    assert!(fill_channel(&h, ComponentId::Audio).await > 0);

    request(&h, TEXT).await;
    let (completed, _, ptt_on) = await_completion(&h, TEXT, Duration::from_secs(45)).await;
    assert!(completed.is_some(), "the frame must complete");
    assert!(ptt_on, "PTT keyed, so only the audio enqueue was dropped");
    assert!(history_lines(&h).is_empty(), "no audio, no history line");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tx_worker_uses_the_coordinator_history() {
    let mut h = worker_harness().await;
    let created = h
        .coordinator
        .decode_history
        .clone()
        .expect("start_transmitter_component creates the history");
    let again = h.coordinator.ensure_decode_history().await;
    assert!(Arc::ptr_eq(&created, &again));
    let home = h.coordinator.pancetta_home_override.clone().unwrap();
    assert_eq!(
        again.dir(),
        Some(home.join(".pancetta").join("history").as_path())
    );
}
