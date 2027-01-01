use super::*;
use pancetta_qso::TxAttemptId;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;

const CHANNELS: [ComponentId; 4] = [
    ComponentId::Hamlib,
    ComponentId::Tui,
    ComponentId::Autonomous,
    ComponentId::Qso,
];

/// A bus with every channel an aborted sleep step sends on.
struct Station {
    bus: MessageBus,
    rxs: Vec<crossbeam_channel::Receiver<ComponentMessage>>,
}

impl Station {
    async fn new() -> Self {
        let bus = MessageBus::new(64).unwrap();
        let mut rxs = Vec::new();
        for id in CHANNELS {
            rxs.push(bus.create_channel(id).await.unwrap().1);
        }
        Self { bus, rxs }
    }

    /// Every payload received, per channel (in `CHANNELS` order).
    fn drain(&self) -> Vec<Vec<String>> {
        self.rxs
            .iter()
            .map(|rx| {
                std::iter::from_fn(|| rx.try_recv().ok())
                    .map(|m| format!("{:?}", m.message_type))
                    .collect()
            })
            .collect()
    }
}

/// The worker state one `on_sleep_outcome` call borrows.
struct World {
    station: Station,
    _audit_tmp: crate::coordinator::audit_test_util::TempPath,
    audit_log: pancetta_agent::audit::AuditLog,
    display_feed_enabled: Arc<AtomicBool>,
    arm: Arc<std::sync::Mutex<pancetta_agent::arm::ArmState>>,
    guard: PttGuard,
    pivoted_once: HashMap<String, (String, f64)>,
    pivoted_from: PivotReplaced,
    shutdown: Arc<AtomicBool>,
}

impl World {
    async fn new() -> Self {
        let station = Station::new().await;
        let guard = PttGuard::new(
            station.bus.clone(),
            Arc::new(AtomicBool::new(false)),
            &Arc::new(tokio::sync::Mutex::new(())),
            &Arc::new(AtomicU64::new(0)),
            &Arc::new(AtomicU64::new(0)),
            &PendingPttOff::default(),
        )
        .await;
        let audit_tmp =
            crate::coordinator::audit_test_util::TempPath::new("pancetta-tx-sleep-outcome");
        Self {
            station,
            audit_log: pancetta_agent::audit::AuditLog::new(audit_tmp.path()),
            _audit_tmp: audit_tmp,
            display_feed_enabled: Arc::new(AtomicBool::new(false)),
            arm: Arc::new(std::sync::Mutex::new(pancetta_agent::arm::ArmState::new())),
            guard,
            pivoted_once: HashMap::new(),
            pivoted_from: PivotReplaced::new(),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    fn ctx(&mut self) -> AbortCtx<'_> {
        AbortCtx {
            message_bus: &self.station.bus,
            audit_log: &self.audit_log,
            display_feed_enabled: &self.display_feed_enabled,
            remote_tx_arm: &self.arm,
            remote_client_key_id: None,
            ptt_guard: &mut self.guard,
            pivoted_once: &mut self.pivoted_once,
            pivoted_from: &mut self.pivoted_from,
            shutdown: &self.shutdown,
            sample_rate: 12_000,
        }
    }

    /// Records a Step 4b/4c pivot of `qso_id` that replaced [`replaced`].
    fn pivot(&mut self, qso_id: &str) -> String {
        let key = super::super::active_tx_qso_key(qso_id);
        self.pivoted_once
            .insert(key.clone(), ("K1ABC W9XYZ R-05".to_string(), 1500.0));
        self.pivoted_from.insert(key.clone(), replaced());
        key
    }
}

fn replaced() -> ReplacedFrame {
    (
        "K1ABC W9XYZ -10".to_string(),
        pancetta_qso::UnsentAttemptPayload {
            frequency_hz: 1500.0,
            remote_binding: None,
        },
        Some(TxAttemptId(7)),
    )
}

fn item(text: &str, qso_id: &str, attempt: u64) -> crate::message_bus::TransmitRequestItem {
    crate::message_bus::TransmitRequestItem {
        attempt_id: Some(TxAttemptId(attempt)),
        message_text: text.to_string(),
        frequency_offset: 1500.0,
        qso_id: Some(qso_id.to_string()),
        origin: crate::message_bus::TxOrigin::Local,
        remote_client_key_id: None,
    }
}

fn is_ptt_off(payload: &str) -> bool {
    payload
        == format!(
            "{:?}",
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetPtt { state: false })
        )
}

#[test]
fn abort_log_lines_are_byte_identical() {
    let playback = SleepPhase::Playback {
        playback_end: tokio::time::Instant::now(),
    };
    let cases = [
        (
            TxShape::Single,
            SleepPhase::PreSlot,
            SleepAbort::Shutdown,
            "TX aborted between PTT and slot by shutdown",
        ),
        (
            TxShape::Single,
            SleepPhase::PreSlot,
            SleepAbort::Operator,
            "TX aborted between PTT and slot by operator (F8)",
        ),
        (
            TxShape::Single,
            SleepPhase::PreSlot,
            SleepAbort::Disarm,
            "TX aborted between PTT and slot: remote arm no longer permits it",
        ),
        (
            TxShape::Single,
            playback,
            SleepAbort::Shutdown,
            "TX aborted during playback by shutdown",
        ),
        (
            TxShape::Single,
            playback,
            SleepAbort::Operator,
            "TX aborted during playback by operator (F8)",
        ),
        (
            TxShape::Single,
            playback,
            SleepAbort::Disarm,
            "TX aborted during playback: remote arm no longer permits it",
        ),
        (
            TxShape::Bundle,
            SleepPhase::PreSlot,
            SleepAbort::Shutdown,
            "Multi-TX aborted between PTT and slot by shutdown",
        ),
        (
            TxShape::Bundle,
            SleepPhase::PreSlot,
            SleepAbort::Operator,
            "Multi-TX aborted between PTT and slot by operator (F8)",
        ),
        (
            TxShape::Bundle,
            SleepPhase::PreSlot,
            SleepAbort::Disarm,
            "Multi-TX aborted between PTT and slot: remote arm no longer permits it",
        ),
        (
            TxShape::Bundle,
            playback,
            SleepAbort::Shutdown,
            "Multi-TX aborted during playback by shutdown",
        ),
        (
            TxShape::Bundle,
            playback,
            SleepAbort::Operator,
            "Multi-TX aborted during playback by operator (F8)",
        ),
        (
            TxShape::Bundle,
            playback,
            SleepAbort::Disarm,
            "Multi-TX aborted during playback: remote arm no longer permits it",
        ),
        (
            TxShape::Single,
            SleepPhase::PreSlot,
            SleepAbort::HostSuspend,
            "TX aborted between PTT and slot: host suspended",
        ),
        (
            TxShape::Single,
            playback,
            SleepAbort::HostSuspend,
            "TX aborted during playback: host suspended",
        ),
        (
            TxShape::Bundle,
            SleepPhase::PreSlot,
            SleepAbort::HostSuspend,
            "Multi-TX aborted between PTT and slot: host suspended",
        ),
        (
            TxShape::Bundle,
            playback,
            SleepAbort::HostSuspend,
            "Multi-TX aborted during playback: host suspended",
        ),
    ];
    for (shape, phase, abort, line) in cases {
        assert_eq!(
            sleep_abort_log_line(shape, phase, abort),
            line,
            "{shape:?} {phase:?} {abort:?}"
        );
    }
}

#[tokio::test]
async fn preslot_disarm_unwinds_the_single_frame_pivot() {
    let mut world = World::new().await;
    let key = world.pivot("qso-1");
    let mut pivoted_this_key = Some(key.clone());
    let flow = on_sleep_outcome(
        SleepOutcome::AbortedByDisarm,
        SleepPhase::PreSlot,
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        },
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert!(pivoted_this_key.is_none());
    assert!(!world.pivoted_once.contains_key(&key));
    assert!(!world.pivoted_from.contains_key(&key));
    assert!(
        !world.guard.armed,
        "PTT-off delivered stands the guard down"
    );
    let got = world.station.drain();
    assert_eq!(got[0].len(), 1);
    assert!(is_ptt_off(&got[0][0]), "Hamlib got {:?}", got[0]);

    let want = Station::new().await;
    report_unaired_frame(
        &want.bus,
        "K1ABC W9XYZ R-05".to_string(),
        Some("qso-1".to_string()),
        Some(TxAttemptId(9)),
        Some(replaced()),
    )
    .await
    .unwrap();
    let want = want.drain();
    assert_eq!(
        got[2..],
        want[2..],
        "Autonomous and Qso settle the replaced frame"
    );
    assert!(
        got[3].iter().any(|m| m.contains("K1ABC W9XYZ -10")),
        "the QSO's rollback names the replaced frame: {:?}",
        got[3]
    );
}

#[tokio::test]
async fn preslot_disarm_unwinds_bundle_pivots_per_item() {
    let mut world = World::new().await;
    let key = world.pivot("qso-1");
    let items = vec![
        item("K1ABC W9XYZ R-05", "qso-1", 9),
        item("K2DEF W9XYZ RR73", "qso-2", 11),
    ];
    let keys = vec![key.clone()];
    let flow = on_sleep_outcome(
        SleepOutcome::AbortedByDisarm,
        SleepPhase::PreSlot,
        SleepInFlight::Bundle {
            items: &items,
            pivoted_this_bundle_keys: &keys,
        },
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert!(!world.pivoted_once.contains_key(&key));
    assert!(!world.pivoted_from.contains_key(&key));
    assert!(!world.guard.armed);
    let got = world.station.drain();
    assert_eq!(got[0].len(), 1);
    assert!(is_ptt_off(&got[0][0]), "Hamlib got {:?}", got[0]);

    let want = Station::new().await;
    for (item, pivot) in items.iter().zip([Some(replaced()), None]) {
        report_unaired_frame(
            &want.bus,
            item.message_text.clone(),
            item.qso_id.clone(),
            item.attempt_id,
            pivot,
        )
        .await
        .unwrap();
    }
    let want = want.drain();
    assert_eq!(
        got[2..],
        want[2..],
        "only the pivoted item carries the replaced frame"
    );
}

#[tokio::test]
async fn completed_continues_and_sends_nothing() {
    let mut world = World::new().await;
    let items = vec![item("K1ABC W9XYZ R-05", "qso-1", 9)];
    for phase in [
        SleepPhase::PreSlot,
        SleepPhase::Playback {
            playback_end: tokio::time::Instant::now(),
        },
    ] {
        let mut pivoted_this_key = None;
        let flow = on_sleep_outcome(
            SleepOutcome::Completed,
            phase,
            SleepInFlight::Single {
                message_text: "K1ABC W9XYZ R-05",
                frequency_offset: 1500.0,
                qso_id: Some("qso-1"),
                attempt_id: Some(TxAttemptId(9)),
                pivoted_this_key: &mut pivoted_this_key,
            },
            world.ctx(),
        )
        .await;
        assert!(matches!(flow, ControlFlow::Continue(())));
        let flow = on_sleep_outcome(
            SleepOutcome::Completed,
            phase,
            SleepInFlight::Bundle {
                items: &items,
                pivoted_this_bundle_keys: &[],
            },
            world.ctx(),
        )
        .await;
        assert!(matches!(flow, ControlFlow::Continue(())));
    }
    assert!(world.station.drain().iter().all(Vec::is_empty));
    assert!(world.guard.armed, "the guard stays armed");
}

#[tokio::test]
async fn superseded_is_handed_back_unchanged() {
    let mut world = World::new().await;
    let message = || MessageType::TxQueueStatus {
        sending: None,
        queued: Vec::new(),
    };
    let mut pivoted_this_key = None;
    let flow = on_sleep_outcome(
        SleepOutcome::Superseded(message()),
        SleepPhase::PreSlot,
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        },
        world.ctx(),
    )
    .await;
    match flow {
        ControlFlow::Break(SleepBreak::Superseded(got)) => {
            assert_eq!(format!("{got:?}"), format!("{:?}", message()));
        }
        ControlFlow::Break(SleepBreak::Exit(exit)) => {
            panic!("expected Superseded, got {exit:?}")
        }
        ControlFlow::Continue(()) => panic!("expected Superseded, got Continue"),
    }
    assert!(world.station.drain().iter().all(Vec::is_empty));
    assert!(world.guard.armed);
}

/// PAN-642: register the Audio channel on `world`'s bus (only these tests
/// do, so the four-channel `Station::drain` of the others is unchanged) and
/// spawn a consumer that takes every `AudioFlush`, records its id and, when
/// `ack` is set, completes its ack. Held acks stay alive until the consumer
/// ends, so none is dropped (a drop would trigger a resend).
async fn audio_consumer(
    world: &World,
    ack: bool,
) -> (
    Arc<std::sync::Mutex<Vec<u64>>>,
    Arc<AtomicBool>,
    tokio::task::JoinHandle<()>,
) {
    let (_, rx) = world
        .station
        .bus
        .create_channel(ComponentId::Audio)
        .await
        .unwrap();
    let ids = Arc::new(std::sync::Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (ids2, stop2) = (ids.clone(), stop.clone());
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while !stop2.load(Ordering::Acquire) {
            while let Ok(message) = rx.try_recv() {
                if let MessageType::AudioFlush { ack: flush_ack, .. } = message.message_type {
                    ids2.lock().unwrap().push(message.id);
                    if ack {
                        flush_ack.complete(true);
                    } else {
                        held.push(flush_ack);
                    }
                }
            }
            sleep(Duration::from_millis(1)).await;
        }
        drop(held);
    });
    (ids, stop, task)
}

/// Every message on `rx` as `(id, Debug payload)`.
fn drain_ids(rx: &crossbeam_channel::Receiver<ComponentMessage>) -> Vec<(u64, String)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|m| (m.id, format!("{:?}", m.message_type)))
        .collect()
}

async fn operator_playback_abort_unkeys_then_flushes_then_reports(bundle: bool) {
    let mut world = World::new().await;
    let (flush_ids, stop, consumer) = audio_consumer(&world, true).await;
    let items = vec![
        item("K1ABC W9XYZ R-05", "qso-1", 9),
        item("K2DEF W9XYZ RR73", "qso-2", 11),
    ];
    let mut pivoted_this_key = None;
    let in_flight = if bundle {
        SleepInFlight::Bundle {
            items: &items,
            pivoted_this_bundle_keys: &[],
        }
    } else {
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        }
    };
    let flow = on_sleep_outcome(
        SleepOutcome::AbortedByOperator,
        SleepPhase::Playback {
            playback_end: tokio::time::Instant::now() + Duration::from_secs(10),
        },
        in_flight,
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert!(
        !world.guard.armed,
        "a delivered PTT-off stands the guard down"
    );
    stop.store(true, Ordering::Release);
    consumer.await.unwrap();
    let flushes = flush_ids.lock().unwrap().clone();
    assert_eq!(flushes.len(), 1, "exactly one AudioFlush: {flushes:?}");
    let flush = flushes[0];
    let hamlib = drain_ids(&world.station.rxs[0]);
    let offs: Vec<u64> = hamlib
        .iter()
        .filter(|(_, p)| is_ptt_off(p))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(offs.len(), 1, "exactly one SetPtt(false): {hamlib:?}");
    assert!(
        offs[0] < flush,
        "PTT-off (id {}) precedes AudioFlush (id {flush})",
        offs[0]
    );
    let autonomous = drain_ids(&world.station.rxs[2]);
    let qso = drain_ids(&world.station.rxs[3]);
    let completes: Vec<&(u64, String)> = autonomous
        .iter()
        .filter(|(_, p)| p.starts_with("TransmitComplete"))
        .collect();
    let not_sent: Vec<&(u64, String)> = qso
        .iter()
        .filter(|(_, p)| p.starts_with("QsoMessage(TxFrameNotSent"))
        .collect();
    let frames = if bundle { 2 } else { 1 };
    assert_eq!(completes.len(), frames, "Autonomous got {autonomous:?}");
    assert_eq!(not_sent.len(), frames, "Qso got {qso:?}");
    for (id, payload) in completes.iter().chain(not_sent.iter()) {
        assert!(
            flush < *id,
            "AudioFlush (id {flush}) precedes {payload} (id {id})"
        );
    }
    let hamlib_rx = world.station.rxs[0].clone();
    drop(world);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !drain_ids(&hamlib_rx).iter().any(|(_, p)| is_ptt_off(p)),
        "the stood-down guard's Drop sends no second PTT-off"
    );
}

/// PAN-642 (AC3): an F8 halt during a single frame's playback unkeys through
/// the guard, then flushes, then reports, and the guard's `Drop` sends no
/// second unkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_playback_abort_unkeys_then_flushes_then_reports_single() {
    operator_playback_abort_unkeys_then_flushes_then_reports(false).await;
}

/// PAN-642 (AC3): the same for a two-item bundle; both reports follow the
/// flush.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_playback_abort_unkeys_then_flushes_then_reports_bundle() {
    operator_playback_abort_unkeys_then_flushes_then_reports(true).await;
}

/// PAN-642 (AC4): with no ack, the halt waits at most the 250 ms floor,
/// never the 10 s left of the frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_playback_abort_without_an_ack_returns_within_a_second() {
    let mut world = World::new().await;
    let (flush_ids, stop, consumer) = audio_consumer(&world, false).await;
    let mut pivoted_this_key = None;
    let start = tokio::time::Instant::now();
    let flow = on_sleep_outcome(
        SleepOutcome::AbortedByOperator,
        SleepPhase::Playback {
            playback_end: start + Duration::from_secs(10),
        },
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        },
        world.ctx(),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert!(elapsed >= Duration::from_millis(250), "waited {elapsed:?}");
    assert!(elapsed < Duration::from_secs(1), "waited {elapsed:?}");
    stop.store(true, Ordering::Release);
    consumer.await.unwrap();
    assert!(!flush_ids.lock().unwrap().is_empty(), "a flush was sent");
}

/// PAN-642 (AC7): a pre-slot F8 abort queued no audio, so it sends no flush
/// and no unkey of its own; its unkey stays the guard's `Drop`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_preslot_abort_sends_no_flush() {
    let mut world = World::new().await;
    let (_, audio_rx) = world
        .station
        .bus
        .create_channel(ComponentId::Audio)
        .await
        .unwrap();
    let mut pivoted_this_key = None;
    let flow = on_sleep_outcome(
        SleepOutcome::AbortedByOperator,
        SleepPhase::PreSlot,
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        },
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert_eq!(audio_rx.len(), 0, "no Audio message on a pre-slot abort");
    let hamlib = drain_ids(&world.station.rxs[0]);
    assert!(
        !hamlib.iter().any(|(_, p)| is_ptt_off(p)),
        "no PTT-off before the guard drops: {hamlib:?}"
    );
    assert!(world.guard.armed, "the guard's Drop still unkeys");
}

// ── PAN-644: a suspend abort preserves pivot attempt ownership ──

/// AC11: with a live tombstone, the pre-slot suspend abort unwinds it and
/// settles through `report_unaired_frame`, so the still-queued producing
/// request stays eligible to send and owns its Autonomous outcome; when
/// the wait already absorbed that producer, the interrupted frame settles
/// as itself. Both paths release PTT first, and neither queues audio.
async fn suspend_preserves_pivot_attempt_ownership_single(absorbed: bool) {
    let mut world = World::new().await;
    let key = world.pivot("qso-1");
    let mut rollbacks = PivotAbsorbed::new();
    if absorbed {
        absorb_pivot_duplicate(
            "qso-1",
            &mut world.pivoted_once,
            &mut world.pivoted_from,
            &mut rollbacks,
        );
    }
    let mut pivoted_this_key = Some(key.clone());
    let flow = on_sleep_outcome(
        SleepOutcome::HostSuspended(Duration::from_secs(60)),
        SleepPhase::PreSlot,
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        },
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert!(pivoted_this_key.is_none());
    assert!(!world.pivoted_once.contains_key(&key));
    assert!(!world.pivoted_from.contains_key(&key));
    assert!(
        !world.guard.armed,
        "PTT-off delivered stands the guard down"
    );
    let got = world.station.drain();
    assert_eq!(got[0].len(), 1);
    assert!(is_ptt_off(&got[0][0]), "Hamlib got {:?}", got[0]);

    // The settle matches `report_unaired_frame` for the same pivot state:
    // the replaced frame rolls back once when the tombstone was live, and
    // the interrupted frame settles as itself when it was absorbed.
    let want = Station::new().await;
    report_unaired_frame(
        &want.bus,
        "K1ABC W9XYZ R-05".to_string(),
        Some("qso-1".to_string()),
        Some(TxAttemptId(9)),
        if absorbed { None } else { Some(replaced()) },
    )
    .await
    .unwrap();
    let want = want.drain();
    assert_eq!(
        got[2..],
        want[2..],
        "Autonomous and Qso settle the interrupted frame's ownership"
    );
    assert!(
        got[3].iter().any(|m| m.contains("TxFrameNotSent")),
        "the QSO settle is a TxFrameNotSent: {:?}",
        got[3]
    );
    if absorbed {
        assert_absorbed_rollback_once(&world.station, &mut rollbacks).await;
    }
}

#[tokio::test]
async fn suspend_preserves_pivot_attempt_ownership_single_live_tombstone() {
    suspend_preserves_pivot_attempt_ownership_single(false).await;
}

#[tokio::test]
async fn suspend_preserves_pivot_attempt_ownership_single_absorbed_producer() {
    suspend_preserves_pivot_attempt_ownership_single(true).await;
}

/// AC11: the bundle twin — every item settles unaired, the live pivot
/// tombstone is unwound per item, and PTT is released first.
#[tokio::test]
async fn suspend_preserves_pivot_attempt_ownership_bundle() {
    assert_suspend_bundle_pivot(false).await;
}

#[tokio::test]
async fn suspend_preserves_bundle_absorbed_pivot_attempt_ownership() {
    assert_suspend_bundle_pivot(true).await;
}

async fn assert_suspend_bundle_pivot(absorbed: bool) {
    let mut world = World::new().await;
    let key = world.pivot("qso-1");
    let mut rollbacks = PivotAbsorbed::new();
    if absorbed {
        absorb_pivot_duplicate(
            "qso-1",
            &mut world.pivoted_once,
            &mut world.pivoted_from,
            &mut rollbacks,
        );
    }
    let items = vec![
        item("K1ABC W9XYZ R-05", "qso-1", 9),
        item("K2DEF W9XYZ RR73", "qso-2", 11),
    ];
    let keys = vec![key.clone()];
    let flow = on_sleep_outcome(
        SleepOutcome::HostSuspended(Duration::from_secs(60)),
        SleepPhase::PreSlot,
        SleepInFlight::Bundle {
            items: &items,
            pivoted_this_bundle_keys: &keys,
        },
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    assert!(!world.pivoted_once.contains_key(&key));
    assert!(!world.pivoted_from.contains_key(&key));
    assert!(!world.guard.armed);
    let got = world.station.drain();
    assert_eq!(got[0].len(), 1);
    assert!(is_ptt_off(&got[0][0]), "Hamlib got {:?}", got[0]);

    let want = Station::new().await;
    for (item, pivot) in items.iter().zip([(!absorbed).then(replaced), None]) {
        report_unaired_frame(
            &want.bus,
            item.message_text.clone(),
            item.qso_id.clone(),
            item.attempt_id,
            pivot,
        )
        .await
        .unwrap();
    }
    let want = want.drain();
    assert_eq!(
        got[2..],
        want[2..],
        "only the pivoted item carries the replaced frame"
    );
    if absorbed {
        assert_absorbed_rollback_once(&world.station, &mut rollbacks).await;
    }
}

async fn assert_absorbed_rollback_once(station: &Station, rollbacks: &mut PivotAbsorbed) {
    report_absorbed_pivot_rollbacks(&station.bus, rollbacks).await;
    report_absorbed_pivot_rollbacks(&station.bus, rollbacks).await;
    assert!(rollbacks.is_empty());
    assert!(
        station.rxs[2].is_empty(),
        "the interrupted attempt owns the Autonomous outcome"
    );
    let qso: Vec<_> = station.rxs[3].try_iter().collect();
    assert_eq!(qso.len(), 1, "the replaced attempt rolls back once");
    assert!(matches!(
        &qso[0].message_type,
        MessageType::QsoMessage(crate::message_bus::QsoMessage::TxFrameNotSent {
            qso_id,
            attempt_id: Some(TxAttemptId(7)),
            ..
        }) if qso_id == "qso-1"
    ));
}

/// AC11: a playback suspend with a pivot — the interrupted frame settles
/// as itself through the failed completion (its replaced attempt rolls
/// back through the absorbed-pivot drain), PTT released before the flush,
/// the flush before the reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_preserves_pivot_attempt_ownership_in_playback() {
    let mut world = World::new().await;
    let (flush_ids, stop, consumer) = audio_consumer(&world, true).await;
    let key = world.pivot("qso-1");
    // The wait absorbed the producing request before the suspend fired.
    let mut rollbacks = PivotAbsorbed::new();
    absorb_pivot_duplicate(
        "qso-1",
        &mut world.pivoted_once,
        &mut world.pivoted_from,
        &mut rollbacks,
    );
    let mut pivoted_this_key = Some(key.clone());
    let flow = on_sleep_outcome(
        SleepOutcome::HostSuspended(Duration::from_secs(60)),
        SleepPhase::Playback {
            playback_end: tokio::time::Instant::now() + Duration::from_secs(10),
        },
        SleepInFlight::Single {
            message_text: "K1ABC W9XYZ R-05",
            frequency_offset: 1500.0,
            qso_id: Some("qso-1"),
            attempt_id: Some(TxAttemptId(9)),
            pivoted_this_key: &mut pivoted_this_key,
        },
        world.ctx(),
    )
    .await;
    assert!(matches!(
        flow,
        ControlFlow::Break(SleepBreak::Exit(TxExit::NextRequest))
    ));
    // The playback arm does not unwind the pivot tombstone: in the real
    // flow the wait already absorbed the producing request (the maps were
    // cleared above), and the replaced attempt rolls back through the
    // worker's absorbed-pivot drain, not here.
    assert!(
        !world.guard.armed,
        "a delivered PTT-off stands the guard down"
    );
    stop.store(true, Ordering::Release);
    consumer.await.unwrap();
    let flushes = flush_ids.lock().unwrap().clone();
    assert_eq!(flushes.len(), 1, "exactly one AudioFlush: {flushes:?}");
    let flush = flushes[0];
    let hamlib = drain_ids(&world.station.rxs[0]);
    let off = hamlib
        .iter()
        .filter(|(_, p)| is_ptt_off(p))
        .map(|(id, _)| *id)
        .min()
        .expect("one PTT-off");
    assert!(
        off < flush,
        "PTT-off (id {off}) precedes AudioFlush (id {flush})"
    );
    let autonomous = drain_ids(&world.station.rxs[2]);
    let qso = drain_ids(&world.station.rxs[3]);
    let completes: Vec<&(u64, String)> = autonomous
        .iter()
        .filter(|(_, p)| p.starts_with("TransmitComplete"))
        .collect();
    let not_sent: Vec<&(u64, String)> = qso
        .iter()
        .filter(|(_, p)| p.starts_with("QsoMessage(TxFrameNotSent"))
        .collect();
    assert_eq!(completes.len(), 1, "Autonomous got {autonomous:?}");
    assert_eq!(not_sent.len(), 1, "Qso got {qso:?}");
    for (id, payload) in completes.iter().chain(not_sent.iter()) {
        assert!(
            flush < *id,
            "AudioFlush (id {flush}) precedes {payload} (id {id})"
        );
    }
    // The interrupted frame settles as itself: its own attempt id.
    assert!(
        not_sent[0].1.contains("TxAttemptId(9)"),
        "the settle names the interrupted frame's attempt: {}",
        not_sent[0].1
    );
    assert_absorbed_rollback_once(&world.station, &mut rollbacks).await;
}
