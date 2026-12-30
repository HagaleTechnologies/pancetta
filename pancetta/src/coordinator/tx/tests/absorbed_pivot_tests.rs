//! PAN-649: a key-time pivot whose producing request a Step 6/8 wait drops
//! still settles both attempts, through the real TX worker.
//!
//! The fixture is the ticket's shape. QSO `q` has a 1500 Hz request
//! (attempt 11) and a mirrored, queued 1550 Hz intent (attempt 22). The
//! request pivots to the intent at Step 4c and is held at the PTT gate while
//! the request that produced the intent is queued behind it. Once the gate
//! opens, the pre-slot or playback wait drains that producing request, so it
//! never reaches Step 0-dup. Whether the pivoted frame airs or is refused,
//! Autonomous hears exactly one outcome for it, and the QSO engine gets the
//! 1500 Hz frame's rollback.

use super::tx_log_worker_tests::fill_channel;
use super::worker_gate_tests::{
    is_ptt_on, relocation_manager, second_relocation_qso, wait_for_ptt_gate, worker_harness,
    worker_harness_with_clock, worker_harness_with_config, Harness,
};
use crate::coordinator::{active_tx_qso_key, LatestTxIntent};
use crate::message_bus::{
    ComponentId, ComponentMessage, MessageType, QsoMessage, TransmitRequestItem, TxOrigin,
};
use pancetta_agent::arm::{ArmTime, ConsentChannel, VerifiedArmGrant};
use pancetta_config::Config;
use pancetta_core::time::UtcTimestamp;
use pancetta_qso::TxAttemptId;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CQ: &str = "CQ W5AU FN20";
const REPLY: &str = "K1ABC W5AU FN20";
const CLIENT: &str = "client-a";
const VIA_PIVOT: &str = "already sent via pivot";

/// Who a request comes from: the local station, or station-agent client
/// `client-a`.
#[derive(Clone, Copy)]
enum Binding {
    Local,
    Remote,
}

impl Binding {
    fn source(self) -> ComponentId {
        match self {
            Binding::Local => ComponentId::Autonomous,
            Binding::Remote => ComponentId::StationAgent,
        }
    }

    fn origin(self) -> TxOrigin {
        match self {
            Binding::Local => TxOrigin::Local,
            Binding::Remote => TxOrigin::Remote,
        }
    }

    fn client(self) -> Option<String> {
        match self {
            Binding::Local => None,
            Binding::Remote => Some(CLIENT.to_string()),
        }
    }
}

/// `worker_gate_tests::mirror_intent` with an attempt and a binding.
fn mirror_intent_with_attempt(
    h: &Harness,
    id: &str,
    binding: Binding,
    text: &str,
    frequency_offset: f64,
    attempt: u64,
) {
    h.coordinator.latest_tx_intent.write().unwrap().insert(
        active_tx_qso_key(id),
        LatestTxIntent {
            attempt_id: Some(TxAttemptId(attempt)),
            message_text: text.into(),
            frequency_offset,
            tx_parity: None,
            origin: binding.origin(),
            remote_client_key_id: binding.client(),
            request_queued: true,
        },
    );
}

async fn send_request(
    h: &Harness,
    binding: Binding,
    id: &str,
    text: &str,
    frequency_offset: f64,
    attempt: u64,
) {
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            binding.source(),
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: Some(TxAttemptId(attempt)),
                message_text: text.into(),
                frequency_offset,
                qso_id: Some(id.into()),
                tx_parity: None,
                origin: binding.origin(),
                remote_client_key_id: binding.client(),
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

/// One local `MultiTransmitRequest` of `(qso_id, text, offset, attempt)`.
async fn send_bundle(h: &Harness, items: [(&str, &str, f64, u64); 2]) {
    let items = items
        .into_iter()
        .map(
            |(id, text, frequency_offset, attempt)| TransmitRequestItem {
                attempt_id: Some(TxAttemptId(attempt)),
                message_text: text.into(),
                frequency_offset,
                qso_id: Some(id.into()),
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
        )
        .collect();
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::MultiTransmitRequest {
                items,
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

/// Holds the PTT gate while the single-frame fixture's 1500 Hz request
/// (attempt 11) pivots at Step 4c to the mirrored 1550 Hz intent (attempt
/// 22), then queues the producing 1550 Hz request behind it. `before_release`
/// runs while the frame is still held. Returns the QSO manager, which the
/// test keeps alive, and the QSO id.
async fn pivot_at_the_gate(
    h: &Harness,
    binding: Binding,
    before_release: impl FnOnce(&Harness),
) -> (pancetta_qso::QsoManager, String) {
    let (manager, id) = relocation_manager(h).await;
    let id = id.to_string();
    mirror_intent_with_attempt(h, &id, binding, CQ, 1550.0, 22);
    let held = h.coordinator.ptt_sync_gate.lock().await;
    send_request(h, binding, &id, CQ, 1500.0, 11).await;
    wait_for_ptt_gate(h).await;
    send_request(h, binding, &id, CQ, 1550.0, 22).await;
    before_release(h);
    drop(held);
    (manager, id)
}

/// What the worker reported for one QSO. Attempts are the `TxAttemptId`
/// numbers.
#[derive(Debug, Default, PartialEq)]
struct QsoOutcomes {
    /// `TransmitComplete` to Autonomous as `(success, attempt)`.
    completions: Vec<(bool, Option<u64>)>,
    /// `TxFrameSent` to Qso as `(aired offset, attempt)`.
    sent: Vec<(f64, Option<u64>)>,
    /// `TxFrameNotSent` to Qso as `(attempt, replaced offset)`.
    not_sent: Vec<(Option<u64>, Option<f64>)>,
}

/// Drains Hamlib, TUI, Autonomous and Qso, recording PTT-ons, diagnostics
/// (as `target: text`) and each tracked QSO's outcomes.
struct Recorder<'a> {
    h: &'a Harness,
    ids: Vec<String>,
    qsos: Vec<QsoOutcomes>,
    ptt_on: usize,
    diagnostics: Vec<String>,
}

impl<'a> Recorder<'a> {
    fn new(h: &'a Harness, ids: &[&str]) -> Self {
        Self {
            h,
            ids: ids.iter().map(|id| (*id).to_string()).collect(),
            qsos: ids.iter().map(|_| QsoOutcomes::default()).collect(),
            ptt_on: 0,
            diagnostics: Vec::new(),
        }
    }

    fn outcomes(&mut self, qso_id: &str) -> Option<&mut QsoOutcomes> {
        let slot = self.ids.iter().position(|id| id == qso_id)?;
        self.qsos.get_mut(slot)
    }

    fn drain(&mut self) {
        let h = self.h;
        self.ptt_on += h.hamlib_rx.try_iter().filter(is_ptt_on).count();
        for msg in h.tui_rx.try_iter() {
            if let MessageType::DiagnosticEvent { target, text, .. } = msg.message_type {
                self.diagnostics.push(format!("{target}: {text}"));
            }
        }
        for msg in h.autonomous_rx.try_iter() {
            if let MessageType::TransmitComplete {
                success,
                qso_id: Some(qso_id),
                attempt_id,
                ..
            } = msg.message_type
            {
                if let Some(q) = self.outcomes(&qso_id) {
                    q.completions.push((success, attempt_id.map(|a| a.0)));
                }
            }
        }
        for msg in h.qso_rx.try_iter() {
            match msg.message_type {
                MessageType::QsoMessage(QsoMessage::TxFrameSent {
                    qso_id,
                    aired,
                    attempt_id,
                    ..
                }) => {
                    if let Some(q) = self.outcomes(&qso_id) {
                        q.sent.push((aired.frequency_hz, attempt_id.map(|a| a.0)));
                    }
                }
                MessageType::QsoMessage(QsoMessage::TxFrameNotSent {
                    qso_id,
                    replaced,
                    attempt_id,
                    ..
                }) => {
                    if let Some(q) = self.outcomes(&qso_id) {
                        q.not_sent
                            .push((attempt_id.map(|a| a.0), replaced.map(|r| r.frequency_hz)));
                    }
                }
                _ => {}
            }
        }
    }

    /// Drains until `done` holds or `within` elapses; returns whether it held.
    async fn until(&mut self, within: Duration, done: impl Fn(&Self) -> bool) -> bool {
        let deadline = Instant::now() + within;
        loop {
            self.drain();
            if done(self) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn until_ptt_on(&mut self) {
        assert!(
            self.until(Duration::from_secs(40), |r| r.ptt_on >= 1).await,
            "the pivoted frame never keyed"
        );
    }

    /// Until Autonomous has an outcome for every tracked QSO (60 s cap), then
    /// 2 s more, so a duplicate report would be caught.
    async fn settle(&mut self) {
        self.until(Duration::from_secs(60), |r| {
            r.qsos.iter().all(|q| !q.completions.is_empty())
        })
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        self.drain();
    }

    fn assert_no_via_pivot_drop(&self) {
        assert!(
            !self.diagnostics.iter().any(|d| d.contains(VIA_PIVOT)),
            "no request may be dropped as {VIA_PIVOT:?}: {:?}",
            self.diagnostics
        );
    }

    fn assert_diagnostic(&self, expected: &str) {
        assert!(
            self.diagnostics.iter().any(|d| d == expected),
            "missing diagnostic {expected:?}: {:?}",
            self.diagnostics
        );
    }
}

/// The outcome of a refused pivot (AC2 to AC5): one failure for the pivoted
/// frame's own attempt, its own not-sent report, then the replaced frame's.
fn refused_pivot() -> QsoOutcomes {
    QsoOutcomes {
        completions: vec![(false, Some(22))],
        sent: Vec::new(),
        not_sent: vec![(Some(22), None), (Some(11), Some(1500.0))],
    }
}

const SLOT_MS: i64 = 15_000;

fn ms_into_slot() -> i64 {
    UtcTimestamp::now().as_millisecond().rem_euclid(SLOT_MS)
}

/// Waits until the wall clock is 4 to 10 s into a 15 s slot, so a frame sent
/// now targets the next slot and waits out the full PTT lead. A copy of
/// `abort_transcripts.rs`'s private helper.
async fn wait_for_send_window() {
    loop {
        let pos = ms_into_slot();
        if (4_000..10_000).contains(&pos) {
            return;
        }
        let wait = (4_050 - pos).rem_euclid(SLOT_MS).max(5);
        tokio::time::sleep(Duration::from_millis(wait as u64)).await;
    }
}

/// The arm clock the worker's Step 6/8 waits read: `base` plus an offset,
/// frozen between moves (the `abort_transcripts.rs` shape). Every other arm
/// check reads `ArmTime::now`.
struct ArmClock {
    base: ArmTime,
    elapsed_ms: Arc<AtomicI64>,
}

impl ArmClock {
    fn new() -> Self {
        Self {
            base: ArmTime::now(),
            elapsed_ms: Arc::new(AtomicI64::new(0)),
        }
    }

    fn reader(&self) -> Arc<dyn Fn() -> ArmTime + Send + Sync> {
        let base = self.base;
        let elapsed_ms = self.elapsed_ms.clone();
        Arc::new(move || {
            let ms = elapsed_ms.load(Ordering::SeqCst);
            ArmTime {
                unix_ms: base.unix_ms + ms,
                monotonic: base.monotonic + Duration::from_millis(ms as u64),
                suspend_aware_ms: base.suspend_aware_ms + ms,
            }
        })
    }

    /// Moves the clock to 1 ms past `t` on each of its three clocks.
    fn move_past(&self, t: ArmTime) {
        let monotonic_ms = i64::try_from(
            t.monotonic
                .saturating_duration_since(self.base.monotonic)
                .as_nanos()
                .div_ceil(1_000_000),
        )
        .expect("test runs for less than an age");
        let ms = monotonic_ms
            .max(t.unix_ms - self.base.unix_ms)
            .max(t.suspend_aware_ms - self.base.suspend_aware_ms)
            + 1;
        self.elapsed_ms.store(ms, Ordering::SeqCst);
    }

    fn advance(&self, ms: i64) {
        self.elapsed_ms.fetch_add(ms, Ordering::SeqCst);
    }
}

/// Arms `client-a` at real time `now` for `lifetime_ms`, with every signed
/// deadline at least 600 s away.
fn arm_client_a(h: &Harness, now: ArmTime, lifetime_ms: i64, jti: &str) {
    let mut arm = h.coordinator.remote_tx_arm.lock().unwrap();
    arm.set_channel_consent(ConsentChannel::StationAgent, true, now.unix_ms);
    arm.arm(
        VerifiedArmGrant {
            operator_callsign: "N0CALL".into(),
            ttl_ms: lifetime_ms,
            armed_until_ms: now.unix_ms + 900_000,
            capability_exp_ms: now.unix_ms + 600_000,
            tx_enabled_until_ms: now.unix_ms + 600_000,
            effective_ttl_ms: lifetime_ms,
            heartbeat_interval_sec: 10,
            scope_tx: true,
            jti: jti.into(),
            client_key_id: CLIENT.into(),
        },
        now,
    );
    assert!(arm.tx_permitted(now, ConsentChannel::StationAgent));
}

/// A remote-capable harness with a 2000 ms PTT lead, so the Step 6 wait
/// spans the whole lead, and `client-a` armed for 600 s once the clock is in
/// the send window.
async fn remote_harness(clock: &ArmClock) -> Harness {
    let mut cfg = Config::default();
    cfg.station.ptt_lead_ms = 2000;
    let h = worker_harness_with_clock(cfg, |_| {}, clock.reader()).await;
    wait_for_send_window().await;
    let now = ArmTime::now();
    arm_client_a(&h, now, 600_000, "pan649-arm");
    clock.move_past(now);
    h
}

/// AC1 (ticket scenario 1). The pivoted frame airs, and the 1500 Hz frame it
/// replaced is rolled back. Its tombstone is gone, so a later request with
/// the pivoted text and offset keys rather than being dropped as already
/// sent.
#[tokio::test]
async fn keyed_pivot_rolls_back_the_frame_it_replaced() {
    let h = worker_harness().await;
    let (_manager, id) = pivot_at_the_gate(&h, Binding::Local, |_| {}).await;
    let mut rec = Recorder::new(&h, &[&id]);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1, "the pivoted frame keys once");
    assert_eq!(
        rec.qsos[0],
        QsoOutcomes {
            completions: vec![(true, Some(22))],
            sent: vec![(1550.0, Some(22))],
            not_sent: vec![(Some(11), Some(1500.0))],
        },
        "the pivoted frame reports its own airing and the replaced frame rolls back"
    );
    rec.assert_no_via_pivot_drop();

    mirror_intent_with_attempt(&h, &id, Binding::Local, CQ, 1550.0, 33);
    send_request(&h, Binding::Local, &id, CQ, 1550.0, 33).await;
    let mut rec = Recorder::new(&h, &[&id]);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1, "the re-send keys");
    assert_eq!(
        rec.qsos[0],
        QsoOutcomes {
            completions: vec![(true, Some(33))],
            sent: vec![(1550.0, Some(33))],
            not_sent: Vec::new(),
        },
        "the re-send airs as itself"
    );
    rec.assert_no_via_pivot_drop();
}

/// AC2 (ticket scenario 2, Decision 8). The remote frame's arm is fresh for
/// the Step 6 wait, which reads the injected clock, and stale by Step 7,
/// which reads real time, so the audio send is denied.
#[tokio::test]
async fn pivot_denied_at_audio_delivery_settles_both_attempts() {
    let clock = ArmClock::new();
    let h = remote_harness(&clock).await;
    let (_manager, id) = pivot_at_the_gate(&h, Binding::Remote, |h| {
        let t0 = ArmTime::now();
        arm_client_a(h, t0, 700, "pan649-rearm");
        clock.move_past(t0);
    })
    .await;
    let mut rec = Recorder::new(&h, &[&id]);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1, "the pivoted frame keys before Step 7");
    assert_eq!(rec.qsos[0], refused_pivot());
    rec.assert_diagnostic(
        "agent.tx: Remote TX denied (arm went stale before audio delivery: 'CQ W5AU FN20' at 1550 Hz)",
    );
}

/// AC3 (ticket scenario 2). The Step 6 wait has dropped the producing
/// request when the remote arm goes stale 400 ms after PTT-on, so the wait
/// aborts by disarm.
#[tokio::test]
async fn pivot_disarmed_before_the_slot_settles_both_attempts() {
    let clock = ArmClock::new();
    let h = remote_harness(&clock).await;
    let (_manager, id) = pivot_at_the_gate(&h, Binding::Remote, |_| {}).await;
    let mut rec = Recorder::new(&h, &[&id]);
    rec.until_ptt_on().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    clock.advance(600_000);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1);
    assert_eq!(rec.qsos[0], refused_pivot());
    rec.assert_diagnostic(
        "agent.tx: Remote TX interrupted (disarmed mid-transmission: 'CQ W5AU FN20' at 1550 Hz)",
    );
}

/// AC4 (ticket scenario 2). The Audio channel is full, so the Step 7 audio
/// send returns `Dropped` and the keyed frame never airs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pivot_whose_audio_never_enqueues_settles_both_attempts() {
    let h = worker_harness().await;
    assert!(fill_channel(&h, ComponentId::Audio).await > 0);
    let (_manager, id) = pivot_at_the_gate(&h, Binding::Local, |_| {}).await;
    let mut rec = Recorder::new(&h, &[&id]);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1, "exactly one PTT-on");
    assert_eq!(rec.qsos[0], refused_pivot());
}

/// AC5. The operator's F8 lands 400 ms after PTT-on, after the Step 6 wait
/// dropped the producing request.
#[tokio::test]
async fn pivot_aborted_by_the_operator_before_the_slot_settles_both_attempts() {
    let mut cfg = Config::default();
    cfg.station.ptt_lead_ms = 2000;
    let h = worker_harness_with_config(cfg).await;
    wait_for_send_window().await;
    let (_manager, id) = pivot_at_the_gate(&h, Binding::Local, |_| {}).await;
    let mut rec = Recorder::new(&h, &[&id]);
    rec.until_ptt_on().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    h.coordinator
        .abort_current_tx
        .store(true, Ordering::Release);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1);
    assert_eq!(rec.qsos[0], refused_pivot());
}

/// AC6: a two-item bundle (`qa` 1500 Hz attempt 11, `qb` 2200 Hz attempt 33)
/// pivots at Step 4b to mirrored intents (`qa` 1550 Hz attempt 22, `qb`
/// 2250 Hz attempt 44), and the producers are queued while it is held at the
/// PTT gate. Each item airs as its intent and rolls back the frame it
/// replaced.
async fn assert_keyed_bundle_pivot_rolls_back_each_replaced_frame(one_bundle_produced_both: bool) {
    let h = worker_harness().await;
    let (manager, qa) = relocation_manager(&h).await;
    let qa = qa.to_string();
    let qb = second_relocation_qso(&h, &manager).await;
    mirror_intent_with_attempt(&h, &qa, Binding::Local, CQ, 1550.0, 22);
    mirror_intent_with_attempt(&h, &qb, Binding::Local, REPLY, 2250.0, 44);
    let held = h.coordinator.ptt_sync_gate.lock().await;
    send_bundle(&h, [(&qa, CQ, 1500.0, 11), (&qb, REPLY, 2200.0, 33)]).await;
    wait_for_ptt_gate(&h).await;
    if one_bundle_produced_both {
        send_bundle(&h, [(&qa, CQ, 1550.0, 22), (&qb, REPLY, 2250.0, 44)]).await;
    } else {
        send_request(&h, Binding::Local, &qa, CQ, 1550.0, 22).await;
        send_request(&h, Binding::Local, &qb, REPLY, 2250.0, 44).await;
    }
    drop(held);

    let mut rec = Recorder::new(&h, &[&qa, &qb]);
    rec.settle().await;
    assert_eq!(rec.ptt_on, 1, "the bundle keys once");
    assert_eq!(
        rec.qsos[0],
        QsoOutcomes {
            completions: vec![(true, Some(22))],
            sent: vec![(1550.0, Some(22))],
            not_sent: vec![(Some(11), Some(1500.0))],
        },
        "qa"
    );
    assert_eq!(
        rec.qsos[1],
        QsoOutcomes {
            completions: vec![(true, Some(44))],
            sent: vec![(2250.0, Some(44))],
            not_sent: vec![(Some(33), Some(2200.0))],
        },
        "qb"
    );
}

/// AC6, producers as two `TransmitRequest`s, which the wait drops through
/// `IncomingDuringTx::Drop`.
#[tokio::test]
async fn keyed_bundle_pivot_rolls_back_each_replaced_frame() {
    assert_keyed_bundle_pivot_rolls_back_each_replaced_frame(false).await;
}

/// AC6, producers as one `MultiTransmitRequest`, whose items the wait strips
/// as already sent.
#[tokio::test]
async fn keyed_bundle_pivot_rolls_back_each_replaced_frame_when_one_bundle_produced_both() {
    assert_keyed_bundle_pivot_rolls_back_each_replaced_frame(true).await;
}
