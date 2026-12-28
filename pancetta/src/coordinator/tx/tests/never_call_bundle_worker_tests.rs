//! PAN-589 (Scenario 3, AC12, AC13): a multi-frame TX bundle with a frame
//! to an unanswered partner listed on never-call after the bundle was
//! queued. Through the real TX worker: a listing before the Step 4b
//! key-time check drops only that member and keys the rest; a listing
//! after it, while the worker waits at its PTT gate, aborts the bundle
//! (Step 4d, no second re-encode). No check runs after PTT-on.
use super::worker_gate_tests::{worker_harness, worker_harness_with_slot_clock, Harness};
use crate::message_bus::{
    ComponentId, ComponentMessage, MessageType, QsoMessage, RigControlMessage, TransmitRequestItem,
    TxOrigin,
};
use jiff::SignedDuration;
use pancetta_core::never_call::{shared, NeverCallList, SharedNeverCallList};
use pancetta_core::slot::{SlotParity, SLOT_NS};
use pancetta_core::slot_clock::ManualClock;
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LISTED: &str = "DL1ABC W5AU FN20";
const KEPT: &str = "K1ABC W5AU FN20";

/// Opens unanswered manual calls to DL1ABC and K1ABC (each answering an
/// Odd CQ, so both transmit Even) on a manager whose never-call source is
/// a fresh, empty shared list, publishes the manager to the worker and
/// marks both QSOs live. Returns the list and the two QSO ids in order.
async fn open_bundle_qsos(h: &Harness) -> (SharedNeverCallList, [String; 2]) {
    let mut manager = pancetta_qso::QsoManager::new(pancetta_qso::QsoManagerConfig {
        our_callsign: "W5AU".into(), // QsoManager refuses the N0CALL placeholder
        ..Default::default()
    });
    let list = shared(NeverCallList::new());
    manager.set_never_call_source(list.clone());
    let mut ids = Vec::new();
    for (call, offset) in [("DL1ABC", 1000.0), ("K1ABC", 1600.0)] {
        ids.push(
            manager
                .respond_to_cq_manual(call.into(), offset, Some(SlotParity::Odd))
                .await
                .unwrap()
                .to_string(),
        );
    }
    h.coordinator.qso_manager_watch.send_replace(Some(manager));
    {
        let mut live = h.coordinator.active_tx_qsos.write().unwrap();
        for id in &ids {
            live.insert(super::super::active_tx_qso_key(id));
        }
    }
    h.coordinator
        .operating_frequency_hz
        .store(14_074_000, Ordering::Release);
    (list, [ids[0].clone(), ids[1].clone()])
}

async fn send_bundle(h: &Harness, ids: &[String; 2], tx_parity: Option<SlotParity>) {
    let items = [(LISTED, 1000.0, &ids[0]), (KEPT, 1600.0, &ids[1])]
        .into_iter()
        .map(|(text, frequency_offset, id)| TransmitRequestItem {
            attempt_id: None,
            message_text: text.to_string(),
            frequency_offset,
            qso_id: Some(id.clone()),
            origin: TxOrigin::Local,
            remote_client_key_id: None,
        })
        .collect();
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::MultiTransmitRequest {
                items,
                tx_parity,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

#[derive(Default)]
struct Seen {
    /// `TransmitComplete` per message text, in arrival order.
    completions: Vec<(String, bool)>,
    /// QSO ids of every `TxFrameNotSent` the QSO engine got.
    not_sent: Vec<String>,
    diagnostics: Vec<String>,
    /// Every text a `TxQueueStatus` named while something was keyed.
    sending: Vec<String>,
    /// A `TxQueueStatus` announced both items queued.
    queued_both: bool,
    ptt_on: bool,
}

impl Seen {
    fn drain(&mut self, h: &Harness) {
        for msg in h.hamlib_rx.try_iter() {
            self.ptt_on |= matches!(
                msg.message_type,
                MessageType::RigControl(RigControlMessage::SetPtt { state: true })
            );
        }
        for msg in h.tui_rx.try_iter() {
            match msg.message_type {
                MessageType::DiagnosticEvent { text, .. } => self.diagnostics.push(text),
                MessageType::TxQueueStatus { sending, queued } => {
                    let texts: Vec<&str> = queued.iter().map(|it| it.text.as_str()).collect();
                    if let Some(head) = &sending {
                        self.sending.push(head.text.clone());
                        self.sending.extend(texts.iter().map(|t| t.to_string()));
                    } else {
                        self.queued_both |= texts.contains(&LISTED) && texts.contains(&KEPT);
                    }
                }
                _ => {}
            }
        }
        for msg in h.qso_rx.try_iter() {
            if let MessageType::QsoMessage(QsoMessage::TxFrameNotSent { qso_id, .. }) =
                msg.message_type
            {
                self.not_sent.push(qso_id);
            }
        }
        for msg in h.autonomous_rx.try_iter() {
            if let MessageType::TransmitComplete {
                success,
                message_text,
                ..
            } = msg.message_type
            {
                self.completions.push((message_text, success));
            }
        }
    }

    fn completion(&self, text: &str) -> Option<bool> {
        self.completions
            .iter()
            .find(|(t, _)| t == text)
            .map(|(_, ok)| *ok)
    }

    /// Drains until both texts completed (or `within` elapses), then once
    /// more after a short settle so a late duplicate is seen.
    async fn until_both_complete(&mut self, h: &Harness, within: Duration) {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline
            && (self.completion(LISTED).is_none() || self.completion(KEPT).is_none())
        {
            self.drain(h);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.drain(h);
    }
}

/// AC12: DL1ABC is listed after the worker announced the bundle queued
/// and before its key-time check (the `ManualClock` is parked before the
/// target boundary, so the worker waits in Step 4). Only the DL1ABC frame
/// is dropped; the K1ABC frame keys and airs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listed_member_is_dropped_and_the_rest_air() {
    let boundary =
        pancetta_core::slot::next_slot_with_parity(UtcTimestamp::now(), SlotParity::Even);
    let manual = ManualClock::new(boundary - SignedDuration::from_millis(1_200));
    let h =
        worker_harness_with_slot_clock(manual.slot_clock(Arc::new(AtomicI64::new(SLOT_NS)))).await;
    let (list, ids) = open_bundle_qsos(&h).await;
    send_bundle(&h, &ids, Some(SlotParity::Even)).await;

    let mut seen = Seen::default();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && !seen.queued_both {
        seen.drain(&h);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        seen.queued_both,
        "the worker must announce both items queued"
    );
    assert!(
        !seen.ptt_on,
        "the parked clock holds the worker before keying"
    );
    assert!(
        seen.completions.is_empty(),
        "nothing settles before the key-time check: {:?}",
        seen.completions
    );

    list.write().unwrap().insert("DL1ABC").unwrap();
    let ticker_clock = manual.clone();
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ticker_clock.advance(Duration::from_millis(10));
        }
    });

    seen.until_both_complete(&h, Duration::from_secs(40)).await;
    ticker.abort();

    assert_eq!(
        seen.completion(LISTED),
        Some(false),
        "{:?}",
        seen.completions
    );
    assert!(
        seen.not_sent.contains(&ids[0]),
        "the QSO engine must hear the DL1ABC frame did not air: {:?}",
        seen.not_sent
    );
    assert!(
        seen.diagnostics.iter().any(|d| d
            == &format!(
                "dropping multi-TX item at key-time: partner is on the never-call list: '{LISTED}'"
            )),
        "{:?}",
        seen.diagnostics
    );
    assert!(seen.ptt_on, "the rest of the bundle keys");
    assert_eq!(seen.completion(KEPT), Some(true), "{:?}", seen.completions);
    assert!(
        !seen.not_sent.contains(&ids[1]),
        "the K1ABC frame aired: {:?}",
        seen.not_sent
    );
    assert!(
        !seen.sending.iter().any(|t| t == LISTED),
        "the listed frame is never shown sending: {:?}",
        seen.sending
    );
    assert!(seen.sending.iter().any(|t| t == KEPT), "{:?}", seen.sending);
}

/// AC13: DL1ABC is listed while the worker waits at its PTT gate (Step 4b
/// already passed with nothing listed). Step 4d aborts the whole bundle:
/// no PTT-on reaches Hamlib and both frames are reported unaired.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listing_after_the_key_time_check_aborts_the_bundle() {
    let h = worker_harness().await;
    let (list, ids) = open_bundle_qsos(&h).await;
    let held = h.coordinator.ptt_sync_gate.lock().await;
    send_bundle(&h, &ids, None).await;
    tokio::time::timeout(
        Duration::from_secs(40),
        h.coordinator.tx_before_ptt_gate.notified(),
    )
    .await
    .expect("worker must reach its PTT gate after building the waveform");
    assert!(!h.coordinator.ptt_active.load(Ordering::Acquire));
    list.write().unwrap().insert("DL1ABC").unwrap();
    drop(held);

    let mut seen = Seen::default();
    seen.until_both_complete(&h, Duration::from_secs(20)).await;

    assert!(!seen.ptt_on, "no PTT-on may reach Hamlib");
    assert_eq!(
        seen.completion(LISTED),
        Some(false),
        "{:?}",
        seen.completions
    );
    assert_eq!(seen.completion(KEPT), Some(false), "{:?}", seen.completions);
    for id in &ids {
        assert!(
            seen.not_sent.contains(id),
            "both frames are reported unaired: {:?}",
            seen.not_sent
        );
    }
    assert!(
        seen.diagnostics.iter().any(|d| d
            == "dropping multi-TX bundle at final pre-PTT check: 1 of 2 item(s) to a partner on the never-call list"),
        "{:?}",
        seen.diagnostics
    );
}
