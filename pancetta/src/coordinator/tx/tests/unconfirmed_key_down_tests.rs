// PAN-643: a frame whose audio played while Hamlib's route is registered,
// but whose key-down the rig never confirmed, settles as not sent. The
// worker fixtures hand Hamlib's receiver to the test, so nothing executes
// the key-downs; clearing `MessageBus::test_confirm_key_downs` models a
// Hamlib loop that discarded the key-down or got a CAT error for it.
use super::worker_gate_tests::{worker_harness, worker_harness_without_rig, Harness};
use crate::message_bus::{
    ComponentId, ComponentMessage, MessageType, QsoMessage, TransmitRequestItem, TxOrigin,
};
use crossbeam_channel::Receiver;
use pancetta_core::DiagnosticLevel;
use pancetta_qso::TxAttemptId;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const CQ_TEXT: &str = "CQ W9XYZ EN52";
const Q1_TEXT: &str = "K1ABC W9XYZ FN20";
const QA_TEXT: &str = "SM2LIY K5ARH R-14";
const QB_TEXT: &str = "C6AVD K5ARH EM10";

#[derive(Default)]
struct Seen {
    /// `(message_text, success)` per `TransmitComplete` on Autonomous.
    completions: Vec<(String, bool)>,
    /// `(qso_id, attempt_id)` per `TxFrameNotSent` on Qso.
    not_sent: Vec<(String, Option<TxAttemptId>)>,
    /// `qso_id` per `TxFrameSent` on Qso.
    sent: Vec<String>,
    /// `(target, level, text)` per `DiagnosticEvent` on the TUI.
    diagnostics: Vec<(&'static str, DiagnosticLevel, String)>,
    audio_msgs: usize,
}

impl Seen {
    fn drain(&mut self, h: &Harness, audio_rx: &Receiver<ComponentMessage>) {
        while h.hamlib_rx.try_recv().is_ok() {}
        while let Ok(msg) = h.autonomous_rx.try_recv() {
            if let MessageType::TransmitComplete {
                success,
                message_text,
                ..
            } = msg.message_type
            {
                self.completions.push((message_text, success));
            }
        }
        while let Ok(msg) = h.qso_rx.try_recv() {
            match msg.message_type {
                MessageType::QsoMessage(QsoMessage::TxFrameNotSent {
                    qso_id, attempt_id, ..
                }) => self.not_sent.push((qso_id, attempt_id)),
                MessageType::QsoMessage(QsoMessage::TxFrameSent { qso_id, .. }) => {
                    self.sent.push(qso_id)
                }
                _ => {}
            }
        }
        while let Ok(msg) = h.tui_rx.try_recv() {
            if let MessageType::DiagnosticEvent {
                target,
                level,
                text,
                ..
            } = msg.message_type
            {
                self.diagnostics.push((target, level, text));
            }
        }
        while let Ok(msg) = audio_rx.try_recv() {
            if matches!(msg.message_type, MessageType::AudioOutput { .. }) {
                self.audio_msgs += 1;
            }
        }
    }

    fn completed(&self, text: &str) -> bool {
        self.completions.iter().any(|(t, _)| t == text)
    }

    /// Texts of the `tx.ptt` Warn diagnostics for an unconfirmed key-down.
    fn unconfirmed_warnings(&self) -> Vec<&str> {
        self.diagnostics
            .iter()
            .filter(|(target, level, text)| {
                *target == "tx.ptt"
                    && *level == DiagnosticLevel::Warn
                    && text.contains("rig never confirmed transmit")
            })
            .map(|(_, _, text)| text.as_str())
            .collect()
    }

    fn any_unconfirmed_text(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|(_, _, text)| text.contains("rig never confirmed transmit"))
    }
}

/// Drain until each of `texts` has a `TransmitComplete` (or `within`
/// elapses), then once more for anything still in flight.
async fn collect(
    h: &Harness,
    audio_rx: &Receiver<ComponentMessage>,
    texts: &[&str],
    within: Duration,
) -> Seen {
    let mut seen = Seen::default();
    let deadline = Instant::now() + within;
    while Instant::now() < deadline && !texts.iter().all(|t| seen.completed(t)) {
        seen.drain(h, audio_rx);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    seen.drain(h, audio_rx);
    seen
}

async fn audio_rx(h: &Harness) -> Receiver<ComponentMessage> {
    h.coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap()
        .1
}

/// `qso_id` TX-live and one `TransmitRequest` for it.
async fn send_request(h: &Harness, text: &str, qso_id: &str, attempt: u64) {
    h.coordinator
        .active_tx_qsos
        .write()
        .unwrap()
        .insert(super::super::active_tx_qso_key(qso_id));
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: Some(TxAttemptId(attempt)),
                message_text: text.to_string(),
                frequency_offset: 1500.0,
                qso_id: Some(qso_id.into()),
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

fn refuse_confirmation(h: &Harness) {
    h.coordinator
        .message_bus
        .test_confirm_key_downs
        .store(false, Ordering::Release);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfirmed_cq_key_down_reports_a_failed_completion() {
    let h = worker_harness().await;
    assert!(h.coordinator.message_bus.has_rig_route());
    refuse_confirmation(&h);
    let audio_rx = audio_rx(&h).await;
    send_request(&h, CQ_TEXT, "cq1", 11).await;

    let seen = collect(&h, &audio_rx, &[CQ_TEXT], Duration::from_secs(60)).await;

    assert!(seen.audio_msgs >= 1, "the frame's audio still plays");
    assert_eq!(
        seen.completions,
        vec![(CQ_TEXT.to_string(), false)],
        "the autonomous caller hears one failed completion"
    );
    assert_eq!(
        seen.not_sent,
        vec![("cq1".to_string(), Some(TxAttemptId(11)))],
        "the QSO engine gets one TxFrameNotSent for attempt 11"
    );
    assert!(seen.sent.is_empty(), "no TxFrameSent: {:?}", seen.sent);
    assert_eq!(
        seen.unconfirmed_warnings(),
        vec![format!(
            "rig never confirmed transmit: '{CQ_TEXT}' not sent"
        )],
        "{:?}",
        seen.diagnostics
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfirmed_bundle_key_down_settles_every_item_as_not_sent() {
    let h = worker_harness().await;
    assert!(h.coordinator.message_bus.has_rig_route());
    refuse_confirmation(&h);
    h.coordinator
        .operating_frequency_hz
        .store(14_074_000, Ordering::Relaxed);
    {
        let mut live = h.coordinator.active_tx_qsos.write().unwrap();
        live.insert(super::super::active_tx_qso_key("qa"));
        live.insert(super::super::active_tx_qso_key("qb"));
    }
    let audio_rx = audio_rx(&h).await;
    let item = |text: &str, offset: f64, qso: &str, attempt: u64| TransmitRequestItem {
        attempt_id: Some(TxAttemptId(attempt)),
        message_text: text.to_string(),
        frequency_offset: offset,
        qso_id: Some(qso.to_string()),
        origin: TxOrigin::Local,
        remote_client_key_id: None,
    };
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::MultiTransmitRequest {
                items: vec![
                    item(QA_TEXT, 1000.0, "qa", 3),
                    item(QB_TEXT, 1600.0, "qb", 4),
                ],
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();

    let seen = collect(&h, &audio_rx, &[QA_TEXT, QB_TEXT], Duration::from_secs(60)).await;

    assert!(seen.audio_msgs >= 1, "the bundle's audio still plays");
    let mut completions = seen.completions.clone();
    completions.sort();
    assert_eq!(
        completions,
        vec![(QB_TEXT.to_string(), false), (QA_TEXT.to_string(), false)],
        "each bundle item completes once, as failed"
    );
    let mut not_sent = seen.not_sent.clone();
    not_sent.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        not_sent,
        vec![
            ("qa".to_string(), Some(TxAttemptId(3))),
            ("qb".to_string(), Some(TxAttemptId(4))),
        ],
        "each item rolls back its own attempt"
    );
    assert!(seen.sent.is_empty(), "no TxFrameSent: {:?}", seen.sent);
    assert_eq!(
        seen.unconfirmed_warnings(),
        vec!["rig never confirmed transmit: multi-TX bundle of 2 items not sent"],
        "{:?}",
        seen.diagnostics
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_rig_route_a_played_frame_still_reports_as_sent() {
    let h = worker_harness_without_rig().await;
    assert!(!h.coordinator.message_bus.has_rig_route());
    // Nothing could confirm a key-down here; the verdict must not need one.
    refuse_confirmation(&h);
    let audio_rx = audio_rx(&h).await;
    send_request(&h, Q1_TEXT, "q1", 7).await;

    let seen = collect(&h, &audio_rx, &[Q1_TEXT], Duration::from_secs(60)).await;

    assert!(seen.audio_msgs >= 1, "the frame's audio played");
    assert_eq!(seen.completions, vec![(Q1_TEXT.to_string(), true)]);
    assert_eq!(seen.sent, vec!["q1".to_string()]);
    assert!(seen.not_sent.is_empty(), "{:?}", seen.not_sent);
    assert!(!seen.any_unconfirmed_text(), "{:?}", seen.diagnostics);
}
