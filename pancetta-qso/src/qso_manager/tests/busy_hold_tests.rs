//! PAN-572: hold a manual call's repeats while the DX works someone else.
//!
//! Every test runs on a pinned clock with the dial at 14.074 MHz. Our call
//! is W1ABC, the DX is ZL1ABC and the other station is K1AAA. Decodes carry
//! the pinned clock's time, and rearm/watchdog passes take explicit times.

use super::*;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use std::collections::HashSet;

const OUR: &str = "W1ABC";
const DX: &str = "ZL1ABC";
const FREQ: f64 = 1500.0;

#[derive(Clone)]
struct PinnedClock(Arc<std::sync::Mutex<UtcTimestamp>>);
impl PinnedClock {
    fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(
            pancetta_core::time::slot_grid_origin(),
        )))
    }
    fn now(&self) -> UtcTimestamp {
        *self.0.lock().unwrap()
    }
    fn set(&self, at: UtcTimestamp) {
        *self.0.lock().unwrap() = at;
    }
    fn source(&self) -> pancetta_core::time::UtcClock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

fn config(hold: bool) -> QsoManagerConfig {
    QsoManagerConfig {
        our_callsign: OUR.into(),
        our_grid: Some("FN42".into()),
        timeouts: TimeoutConfig {
            hold_when_busy: hold,
            ..TimeoutConfig::default()
        },
        contest_mode: None,
        contest_scoring: None,
        auto_sequence: AutoSequenceConfig::default(),
        duplicate_checking: DuplicateCheckConfig::default(),
        hound: HoundRegions::default(),
        active_mode: default_active_mode(),
        activation: crate::sig_reference::ActivationReference::default(),
    }
}

struct Fixture {
    clock: PinnedClock,
    t0: UtcTimestamp,
    dial: Arc<AtomicU64>,
    policy: Arc<std::sync::atomic::AtomicU8>,
    manager: QsoManager,
    rx: broadcast::Receiver<QsoEvent>,
}

fn fixture(hold: bool) -> Fixture {
    let clock = PinnedClock::new();
    let t0 = clock.now();
    let mut manager = QsoManager::with_clock_for_test(config(hold), clock.source());
    let dial = Arc::new(AtomicU64::new(14_074_000));
    manager.set_dial_frequency_source(Arc::clone(&dial));
    let policy = Arc::new(std::sync::atomic::AtomicU8::new(
        pancetta_core::TxPolicy::Full.as_u8(),
    ));
    manager.set_tx_policy_source(Arc::clone(&policy));
    let rx = manager.subscribe();
    Fixture {
        clock,
        t0,
        dial,
        policy,
        manager,
        rx,
    }
}

fn at(f: &Fixture, secs: i64) -> UtcTimestamp {
    f.t0 + SignedDuration::from_secs(secs)
}

/// Parse a three-token line into the message type the decoder would give.
fn message_for(raw: &str) -> MessageType {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts[0] == "CQ" {
        return MessageType::Cq {
            callsign: parts[parts.len() - 2].to_string(),
            grid: Some(parts[parts.len() - 1].to_string()),
            modifier: None,
        };
    }
    let (to, from, payload) = (parts[0].to_string(), parts[1].to_string(), parts[2]);
    match payload {
        "RR73" | "RRR" => MessageType::FinalConfirmation {
            to_station: to,
            from_station: from,
        },
        "73" => MessageType::SeventyThree {
            to_station: to,
            from_station: from,
        },
        p if p.starts_with("R-") || p.starts_with("R+") => MessageType::ReportAck {
            to_station: to,
            from_station: from,
            report: p[1..].parse().unwrap(),
        },
        p if p.starts_with('-') || p.starts_with('+') => MessageType::SignalReport {
            to_station: to,
            from_station: from,
            report: p.parse().unwrap(),
        },
        _ => MessageType::NonStandard {
            text: raw.to_string(),
        },
    }
}

/// Feed a decode heard at `secs` after t0 (sets the pinned clock there).
async fn decode(f: &Fixture, secs: i64, raw: &str) {
    f.clock.set(at(f, secs));
    f.manager
        .process_message(message_for(raw), raw.to_string(), FREQ, Some(-12.0))
        .await
        .unwrap();
}

fn drain(f: &mut Fixture) -> Vec<QsoEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = f.rx.try_recv() {
        out.push(ev);
    }
    out
}

/// Frames this pass emitted for `qso_id`.
fn sends_for(
    events: &[QsoEvent],
    qso_id: QsoId,
) -> Vec<(
    MessageType,
    Option<pancetta_core::slot::SlotParity>,
    Option<TxAttemptId>,
)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            QsoEvent::MessageToSend {
                qso_id: id,
                message,
                tx_parity,
                attempt_id,
                ..
            } if *id == qso_id => Some((message.clone(), *tx_parity, *attempt_id)),
            _ => None,
        })
        .collect()
}

fn same_state_refreshes(events: &[QsoEvent], qso_id: QsoId) -> usize {
    events
        .iter()
        .filter(|ev| {
            matches!(ev, QsoEvent::StateChanged { qso_id: id, old_state, new_state, .. }
                if *id == qso_id && old_state == new_state)
        })
        .count()
}

/// Rearm at `secs` after t0 and return the events it emitted.
async fn rearm(f: &mut Fixture, secs: i64) -> Vec<QsoEvent> {
    drain(f);
    f.clock.set(at(f, secs));
    f.manager.rearm_manual_calls_at(at(f, secs)).await;
    drain(f)
}

/// Open a manual call to the DX at t0 (the opening call goes out).
async fn open_call(f: &mut Fixture) -> QsoId {
    f.clock.set(f.t0);
    let id = f
        .manager
        .respond_to_cq_manual(DX.into(), FREQ, None)
        .await
        .unwrap();
    drain(f);
    id
}

fn is_call_to_dx(message: &MessageType) -> bool {
    matches!(message, MessageType::CqResponse { calling_station, responding_station, .. }
        if calling_station == DX && responding_station == OUR)
}

/// Open a call and put it on hold: busy decode at +5, held pass at +15.
async fn held_call(f: &mut Fixture) -> QsoId {
    let id = open_call(f).await;
    decode(f, 5, "K1AAA ZL1ABC -12").await;
    let events = rearm(f, 15).await;
    assert!(sends_for(&events, id).is_empty(), "the call is held");
    assert!(f.manager.busy_held_qso_ids().await.contains(&id));
    id
}

#[tokio::test]
async fn busy_decode_holds_the_next_call_without_spending_it() {
    let mut f = fixture(true);
    let id = open_call(&mut f).await;
    let before = f.manager.get_qso(id).await.unwrap();
    assert_eq!(before.metadata.call_count, 1);
    decode(&f, 5, "K1AAA ZL1ABC -12").await;
    for secs in [15, 30, 45, 60, 75, 90] {
        let events = rearm(&mut f, secs).await;
        assert!(
            sends_for(&events, id).is_empty(),
            "no call at +{secs}s while the DX is busy"
        );
        let now = f.manager.get_qso(id).await.unwrap();
        assert_eq!(now.metadata.call_count, before.metadata.call_count);
        assert_eq!(now.metadata.last_call_at, before.metadata.last_call_at);
        assert_eq!(now.metadata.first_call_at, before.metadata.first_call_at);
        assert_eq!(now.metadata.stall_cycles, before.metadata.stall_cycles);
        assert_eq!(now.metadata.tx_parity, before.metadata.tx_parity);
        let sent = |p: &QsoProgress| {
            p.messages
                .iter()
                .filter(|m| m.direction == MessageDirection::Sent)
                .count()
        };
        assert_eq!(sent(&now), sent(&before), "no Sent message appended");
        assert!(f.manager.busy_held_qso_ids().await.contains(&id));
    }
}

#[tokio::test]
async fn hold_start_refreshes_the_snapshot_once() {
    let mut f = fixture(true);
    let id = open_call(&mut f).await;
    decode(&f, 5, "K1AAA ZL1ABC -12").await;
    let first = rearm(&mut f, 15).await;
    assert_eq!(same_state_refreshes(&first, id), 1);
    let second = rearm(&mut f, 30).await;
    assert_eq!(same_state_refreshes(&second, id), 0);
}

async fn check_closing_resumes(payload: &str) {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    let parity = f.manager.get_qso(id).await.unwrap().metadata.tx_parity;
    decode(&f, 20, &format!("K1AAA ZL1ABC {payload}")).await;
    let events = rearm(&mut f, 30).await;
    let sends = sends_for(&events, id);
    assert_eq!(sends.len(), 1, "{payload}: one call on the next pass");
    assert!(is_call_to_dx(&sends[0].0), "{payload}: {:?}", sends[0].0);
    assert_eq!(sends[0].1, parity);
    assert!(sends[0].2.is_some());
    assert_eq!(f.manager.get_qso(id).await.unwrap().metadata.call_count, 2);
    assert!(!f.manager.busy_held_qso_ids().await.contains(&id));
}

#[tokio::test]
async fn dx_closing_frame_resumes_the_call_next_pass() {
    for payload in ["RR73", "RRR", "73", "RR"] {
        check_closing_resumes(payload).await;
    }
}

#[tokio::test]
async fn dx_cq_resumes_the_call() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    decode(&f, 20, "CQ ZL1ABC RE78").await;
    let events = rearm(&mut f, 30).await;
    let sends = sends_for(&events, id);
    assert_eq!(sends.len(), 1);
    assert!(is_call_to_dx(&sends[0].0));
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}

#[tokio::test]
async fn closing_frame_sent_to_the_dx_does_not_rehold() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    decode(&f, 20, "K1AAA ZL1ABC RR73").await;
    assert_eq!(sends_for(&rearm(&mut f, 30).await, id).len(), 1);
    decode(&f, 35, "ZL1ABC K1AAA 73").await;
    let events = rearm(&mut f, 45).await;
    assert_eq!(
        sends_for(&events, id).len(),
        1,
        "K1AAA's 73 frees only K1AAA"
    );
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}

#[tokio::test]
async fn dx_picking_another_caller_holds_again() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    decode(&f, 20, "K1AAA ZL1ABC RR73").await;
    assert_eq!(sends_for(&rearm(&mut f, 30).await, id).len(), 1);
    decode(&f, 35, "K2BBB ZL1ABC -10").await;
    let events = rearm(&mut f, 45).await;
    assert!(sends_for(&events, id).is_empty());
    assert!(f.manager.busy_held_qso_ids().await.contains(&id));
}

#[tokio::test]
async fn busy_mark_expires_after_the_window() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await; // busy decode at B = +5
    let events = rearm(&mut f, 5 + 89).await;
    assert!(sends_for(&events, id).is_empty(), "still held at B + 89 s");
    let events = rearm(&mut f, 5 + 90).await;
    let sends = sends_for(&events, id);
    assert_eq!(sends.len(), 1, "sends at B + 90 s");
    assert!(is_call_to_dx(&sends[0].0));
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}

#[test]
fn busy_hold_window_matches_the_autonomous_busy_window() {
    assert_eq!(
        u64::try_from(busy_hold::BUSY_HOLD_WINDOW_SECS).unwrap(),
        crate::autonomous::AutonomousConfig::default().dx_busy_window_secs
    );
}

#[tokio::test]
async fn hold_never_extends_the_manual_watchdog() {
    let mut f = fixture(true);
    let id = open_call(&mut f).await;
    let mut call_count_at_hold = None;
    for secs in (5..=300).step_by(5) {
        if secs % 30 == 10 {
            decode(&f, secs, "K1AAA ZL1ABC -12").await;
        }
        let events = rearm(&mut f, secs).await;
        if secs >= 10 {
            assert!(sends_for(&events, id).is_empty(), "held at +{secs}s");
            let count = f.manager.get_qso(id).await.unwrap().metadata.call_count;
            assert_eq!(*call_count_at_hold.get_or_insert(count), count);
        }
    }
    f.clock.set(at(&f, 301));
    f.manager.check_timeouts_at(at(&f, 301)).await;
    let still_active = f
        .manager
        .get_qso(id)
        .await
        .map(|q| q.state.is_active())
        .unwrap_or(false);
    assert!(!still_active, "the watchdog retires the call at +301 s");
    let events = rearm(&mut f, 305).await;
    assert!(
        sends_for(&events, id).is_empty(),
        "nothing after retirement"
    );
    assert_eq!(call_count_at_hold, Some(1));
}

#[tokio::test]
async fn exchange_in_progress_is_never_held() {
    let mut f = fixture(true);
    let id = open_call(&mut f).await;
    decode(&f, 10, "W1ABC ZL1ABC -10").await;
    assert!(matches!(
        f.manager.get_qso(id).await.unwrap().state,
        QsoState::SendingReport {
            their_report: Some(-10),
            ..
        }
    ));
    decode(&f, 12, "K1AAA ZL1ABC -12").await;
    let events = rearm(&mut f, 40).await;
    let sends = sends_for(&events, id);
    assert_eq!(sends.len(), 1, "our reply is still sent");
    assert!(matches!(sends[0].0, MessageType::ReportAck { .. }));
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}

#[tokio::test]
async fn dx_answer_ends_the_hold() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    decode(&f, 20, "W1ABC ZL1ABC -10").await;
    assert!(!f.manager.busy_held_qso_ids().await.contains(&id));
    let events = rearm(&mut f, 40).await;
    let sends = sends_for(&events, id);
    assert_eq!(sends.len(), 1);
    assert!(matches!(sends[0].0, MessageType::ReportAck { .. }));
}

#[tokio::test]
async fn default_off_keeps_calling_every_slot() {
    let mut f = fixture(false);
    let id = open_call(&mut f).await;
    decode(&f, 5, "K1AAA ZL1ABC -12").await;
    for (secs, count) in [(15, 2), (30, 3), (45, 4), (60, 5)] {
        let events = rearm(&mut f, secs).await;
        let sends = sends_for(&events, id);
        assert_eq!(sends.len(), 1, "one call at +{secs}s");
        assert!(is_call_to_dx(&sends[0].0));
        assert_eq!(
            f.manager.get_qso(id).await.unwrap().metadata.call_count,
            count
        );
    }
    assert_eq!(f.manager.busy_hold_mark_count(), 0);
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}

/// Per pass: the frames sent and the call count afterwards.
type Trace = Vec<(
    Vec<(MessageType, Option<pancetta_core::slot::SlotParity>)>,
    u32,
)>;

#[derive(Clone, Copy)]
enum Opener {
    Hound,
    Auto,
    FoxRole,
}

async fn trace(hold: bool, opener: Opener) -> Trace {
    let mut f = fixture(hold);
    f.clock.set(f.t0);
    let id = match opener {
        Opener::Hound => f
            .manager
            .engage_hound(DX, FREQ, Some("RE78"), None)
            .await
            .unwrap(),
        Opener::Auto => f
            .manager
            .respond_to_cq(DX.into(), FREQ, None)
            .await
            .unwrap(),
        Opener::FoxRole => {
            let id = f
                .manager
                .respond_to_cq_manual(DX.into(), FREQ, None)
                .await
                .unwrap();
            assert!(f.manager.mark_fox_role(id).await);
            id
        }
    };
    drain(&mut f);
    decode(&f, 5, "K1AAA ZL1ABC -12").await;
    let mut out = Vec::new();
    for secs in [15, 30, 45, 60] {
        let events = rearm(&mut f, secs).await;
        let sends = sends_for(&events, id)
            .into_iter()
            .map(|(m, p, _)| (m, p))
            .collect();
        let count = f
            .manager
            .get_qso(id)
            .await
            .map(|q| q.metadata.call_count)
            .unwrap_or(u32::MAX);
        out.push((sends, count));
    }
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
    out
}

#[tokio::test]
async fn hound_call_is_never_held() {
    let off = trace(false, Opener::Hound).await;
    assert!(off.iter().any(|(sends, _)| !sends.is_empty()));
    assert_eq!(trace(true, Opener::Hound).await, off);
}

#[tokio::test]
async fn auto_call_is_never_held() {
    let off = trace(false, Opener::Auto).await;
    assert!(off.iter().any(|(sends, _)| !sends.is_empty()));
    assert_eq!(trace(true, Opener::Auto).await, off);
}

#[tokio::test]
async fn fox_role_qso_is_never_held() {
    let off = trace(false, Opener::FoxRole).await;
    assert!(off.iter().any(|(sends, _)| !sends.is_empty()));
    assert_eq!(trace(true, Opener::FoxRole).await, off);
}

#[tokio::test]
async fn release_still_obeys_the_tx_policy_gate() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    f.policy.store(
        pancetta_core::TxPolicy::Disabled.as_u8(),
        std::sync::atomic::Ordering::Relaxed,
    );
    decode(&f, 20, "K1AAA ZL1ABC RR73").await;
    let events = rearm(&mut f, 30).await;
    assert!(sends_for(&events, id).is_empty(), "TX policy still gates");
    assert_eq!(f.manager.get_qso(id).await.unwrap().metadata.call_count, 1);
    f.policy.store(
        pancetta_core::TxPolicy::Full.as_u8(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let events = rearm(&mut f, 35).await;
    assert_eq!(sends_for(&events, id).len(), 1);
    assert_eq!(f.manager.get_qso(id).await.unwrap().metadata.call_count, 2);
}

#[tokio::test]
async fn hold_and_release_keep_tx_parity() {
    let mut f = fixture(true);
    let id = open_call(&mut f).await;
    let parity = f.manager.get_qso(id).await.unwrap().metadata.tx_parity;
    decode(&f, 5, "K1AAA ZL1ABC -12").await;
    rearm(&mut f, 15).await;
    assert_eq!(
        f.manager.get_qso(id).await.unwrap().metadata.tx_parity,
        parity
    );
    decode(&f, 20, "K1AAA ZL1ABC RR73").await;
    let sends = sends_for(&rearm(&mut f, 30).await, id);
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].1, parity);
    assert_eq!(
        f.manager.get_qso(id).await.unwrap().metadata.tx_parity,
        parity
    );
}

#[tokio::test]
async fn hold_is_per_call() {
    let mut f = fixture(true);
    f.clock.set(f.t0);
    let zl = f
        .manager
        .respond_to_cq_manual(DX.into(), FREQ, None)
        .await
        .unwrap();
    let ja = f
        .manager
        .respond_to_cq_manual("JA1XYZ".into(), 900.0, None)
        .await
        .unwrap();
    drain(&mut f);
    decode(&f, 5, "K1AAA ZL1ABC -12").await;
    let events = rearm(&mut f, 15).await;
    assert!(sends_for(&events, zl).is_empty());
    assert_eq!(sends_for(&events, ja).len(), 1, "the other call continues");
    let held = f.manager.busy_held_qso_ids().await;
    assert_eq!(held, HashSet::from([zl]));
}

#[tokio::test]
async fn repress_cancels_the_hold() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    drain(&mut f);
    f.clock.set(at(&f, 20));
    let again = f
        .manager
        .respond_to_cq_manual(DX.into(), FREQ, None)
        .await
        .unwrap();
    assert_eq!(again, id);
    let events = drain(&mut f);
    assert_eq!(sends_for(&events, id).len(), 1, "the press sends at once");
    assert_eq!(same_state_refreshes(&events, id), 1);
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
    let events = rearm(&mut f, 35).await;
    assert_eq!(
        sends_for(&events, id).len(),
        1,
        "calls repeat after the press"
    );
    decode(&f, 40, "K1AAA ZL1ABC -12").await;
    let events = rearm(&mut f, 50).await;
    assert!(
        sends_for(&events, id).is_empty(),
        "new busy evidence holds again"
    );
}

#[tokio::test]
async fn resend_last_tx_cancels_the_hold() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    drain(&mut f);
    f.clock.set(at(&f, 20));
    f.manager.resend_last_tx(id).await.unwrap();
    let events = drain(&mut f);
    assert_eq!(sends_for(&events, id).len(), 1, "the re-send goes out");
    assert_eq!(same_state_refreshes(&events, id), 1);
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
    let events = rearm(&mut f, 35).await;
    assert_eq!(sends_for(&events, id).len(), 1);
}

#[tokio::test]
async fn cancelled_call_leaves_no_hold() {
    let mut f = fixture(true);
    let id = held_call(&mut f).await;
    f.manager.cancel_qso(id).await.unwrap();
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
    for secs in [30, 45, 60] {
        let events = rearm(&mut f, secs).await;
        assert!(sends_for(&events, id).is_empty());
    }
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}

#[tokio::test]
async fn busy_evidence_from_another_band_does_not_hold() {
    let mut f = fixture(true);
    decode(&f, 0, "K1AAA ZL1ABC -12").await;
    f.dial
        .store(7_074_000, std::sync::atomic::Ordering::Relaxed);
    f.clock.set(at(&f, 2));
    let id = f
        .manager
        .respond_to_cq_manual(DX.into(), FREQ, None)
        .await
        .unwrap();
    let events = rearm(&mut f, 20).await;
    assert_eq!(
        sends_for(&events, id).len(),
        1,
        "40 m call ignores 20 m evidence"
    );
    assert!(f.manager.busy_held_qso_ids().await.is_empty());
}
