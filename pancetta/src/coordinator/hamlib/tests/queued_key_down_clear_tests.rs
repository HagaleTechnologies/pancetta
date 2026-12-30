//! PAN-651: an acknowledged bus PTT-off must not clear the keyed level (bit 1
//! of `gain_tx_gate`) while a key-down is queued behind it, or a spot-call QSY
//! recheck reads "not keyed" and enqueues a retune behind the key-down.

use super::pan272_ptt_off_watchdog_tests::{mock_rig, ptt, rig_reports, start_with};
use super::*;
use crate::coordinator::receive_overload::GainSafety;
use crate::coordinator::spot_call::{
    handle_spot_call, rig_is_keyed, QsyCtx, SpotCall, SpotCallCtx,
};
use crate::message_bus::SendIfOutcome;
use pancetta_hamlib::{MockRig, PttState, RigControl, Vfo};
use pancetta_tui::tui_runner::TuiMessage;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

type Coordinator = super::super::ApplicationCoordinator;

/// The spot call's dial; only retunes to it are counted.
const RETUNE_HZ: u64 = 21_074_000;

/// One held `set_ptt(Off)`: the rig signals `held` and waits for `release`.
struct HoldSlot {
    held: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl HoldSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            held: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        })
    }
}

/// Each connected `set_ptt(Off)` takes the front hold, signals `held` and waits
/// for `release`. A hold is taken only while the inner rig is connected, so the
/// watchdog's failing retries during a link drop do not use one up. Records
/// the PTT state every retune to `RETUNE_HZ` landed on, and counts the
/// PTT-offs the rig acknowledged.
struct ProbeRig {
    inner: Arc<MockRig>,
    holds: std::sync::Mutex<std::collections::VecDeque<Arc<HoldSlot>>>,
    keyed: AtomicBool,
    offs_acked: AtomicUsize,
    retunes: AtomicUsize,
    retunes_while_keyed: AtomicUsize,
}

#[async_trait::async_trait]
impl RigControl for ProbeRig {
    async fn connect(&self) -> anyhow::Result<()> {
        self.inner.connect().await
    }
    async fn disconnect(&self) -> anyhow::Result<()> {
        self.inner.disconnect().await
    }
    async fn get_status(&self) -> anyhow::Result<pancetta_hamlib::RigStatus> {
        self.inner.get_status().await
    }
    async fn set_frequency(&self, vfo: Vfo, freq: u64) -> anyhow::Result<()> {
        if freq == RETUNE_HZ {
            self.retunes.fetch_add(1, Ordering::SeqCst);
            if self.keyed.load(Ordering::SeqCst) {
                self.retunes_while_keyed.fetch_add(1, Ordering::SeqCst);
            }
        }
        self.inner.set_frequency(vfo, freq).await
    }
    async fn get_frequency(&self, vfo: Vfo) -> anyhow::Result<u64> {
        self.inner.get_frequency(vfo).await
    }
    async fn set_mode(
        &self,
        vfo: Vfo,
        mode: pancetta_hamlib::Mode,
        width: Option<i32>,
    ) -> anyhow::Result<()> {
        self.inner.set_mode(vfo, mode, width).await
    }
    async fn get_mode(&self, vfo: Vfo) -> anyhow::Result<(pancetta_hamlib::Mode, i32)> {
        self.inner.get_mode(vfo).await
    }
    async fn set_vfo(&self, vfo: Vfo) -> anyhow::Result<()> {
        self.inner.set_vfo(vfo).await
    }
    async fn get_vfo(&self) -> anyhow::Result<Vfo> {
        self.inner.get_vfo().await
    }
    async fn set_ptt(&self, vfo: Vfo, ptt: PttState) -> anyhow::Result<()> {
        if ptt == PttState::Off && self.inner.get_ptt(vfo).await.is_ok() {
            let slot = self.holds.lock().unwrap().pop_front();
            if let Some(slot) = slot {
                slot.held.notify_one();
                slot.release.notified().await;
            }
        }
        let result = self.inner.set_ptt(vfo, ptt).await;
        if result.is_ok() {
            self.keyed.store(ptt == PttState::On, Ordering::SeqCst);
            if ptt == PttState::Off {
                self.offs_acked.fetch_add(1, Ordering::SeqCst);
            }
        }
        result
    }
    async fn get_ptt(&self, vfo: Vfo) -> anyhow::Result<PttState> {
        self.inner.get_ptt(vfo).await
    }
    async fn set_power_level(&self, level: f32) -> anyhow::Result<()> {
        self.inner.set_power_level(level).await
    }
    async fn get_power_level(&self) -> anyhow::Result<f32> {
        self.inner.get_power_level().await
    }
    async fn get_s_meter(&self) -> anyhow::Result<i32> {
        self.inner.get_s_meter().await
    }
    async fn get_swr(&self) -> anyhow::Result<f32> {
        self.inner.get_swr().await
    }
    async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> anyhow::Result<()> {
        self.inner.set_memory_channel(vfo, channel).await
    }
    async fn get_memory_channel(&self, vfo: Vfo) -> anyhow::Result<i32> {
        self.inner.get_memory_channel(vfo).await
    }
    async fn set_scan(&self, vfo: Vfo, enable: bool) -> anyhow::Result<()> {
        self.inner.set_scan(vfo, enable).await
    }
    async fn get_info(&self) -> anyhow::Result<String> {
        self.inner.get_info().await
    }
}

fn keyed(c: &Coordinator) -> bool {
    rig_is_keyed(&c.ptt_active, &c.message_bus)
}

fn spot_ctx(c: &Coordinator) -> (SpotCallCtx, crossbeam_channel::Receiver<TuiMessage>) {
    let (tui_tx, tui_rx) = crossbeam_channel::unbounded();
    let (_op_tx, op_rx) = tokio::sync::watch::channel(None);
    let (_qso_tx, qso_watch) = tokio::sync::watch::channel(None);
    let ctx = SpotCallCtx {
        qsy: QsyCtx {
            bus: c.message_bus.clone(),
            operating_freq_hz: Arc::new(AtomicU64::new(14_074_000)),
            last_freq_command: Arc::new(std::sync::Mutex::new(None)),
            split_tx_hz: Arc::new(AtomicU64::new(0)),
            tui_msg_tx: tui_tx,
            operator_watch: op_rx,
        },
        ptt_active: c.ptt_active.clone(),
        tx_policy: Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_core::TxPolicy::Full.as_u8(),
        )),
        our_callsign: "W1AW".into(),
        qso_manager_watch: qso_watch,
        active_tx_offsets: Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
        ptt_sync_gate: c.ptt_sync_gate.clone(),
        spot_qsy_lock: Arc::new(tokio::sync::Mutex::new(())),
        generation: Arc::new(AtomicU64::new(0)),
        parked_call: Arc::new(std::sync::Mutex::new(None)),
        wait_cap: Duration::from_secs(8),
    };
    (ctx, tui_rx)
}

/// Polls `cond` until it holds, for at most `within`.
async fn eventually(within: Duration, cond: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// PAN-651 (the ticket's scenario): a failed bus PTT-off leaves the watchdog
/// retrying, and its retry is held in flight, so the watchdog holds the tracker
/// lock. A second bus PTT-off is held at the rig, a key-down is queued behind
/// it, and the second PTT-off is released. The command loop acknowledges it,
/// runs its clear, then waits on the tracker lock, so the level is read and a
/// spot call run while the key-down is still queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spot_call_defers_while_a_key_down_is_queued_behind_an_acknowledged_unkey() {
    let inner = mock_rig();
    let rig = Arc::new(ProbeRig {
        inner: inner.clone(),
        holds: Default::default(),
        keyed: AtomicBool::new(false),
        offs_acked: AtomicUsize::new(0),
        retunes: AtomicUsize::new(0),
        retunes_while_keyed: AtomicUsize::new(0),
    });
    let c = start_with(rig.clone()).await;

    // On(1) keys the rig; the link drops; Off(2) fails and arms the watchdog retry.
    assert_eq!(ptt(&c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&inner, PttState::On, Duration::from_secs(3)).await);
    inner.disconnect().await.unwrap();
    assert_eq!(ptt(&c, false), SendIfOutcome::Enqueued);
    assert!(
        eventually(Duration::from_secs(3), || c
            .ptt_off_unconfirmed
            .load(Ordering::Acquire))
        .await,
        "the failed PTT-off must latch ptt_off_unconfirmed"
    );
    assert!(keyed(&c), "an unacknowledged PTT-off keeps the level keyed");

    // The link returns; the watchdog's retry (A) is held in flight, holding the tracker lock.
    let (a, b) = (HoldSlot::new(), HoldSlot::new());
    rig.holds.lock().unwrap().push_back(a.clone());
    inner.connect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), a.held.notified())
        .await
        .expect("the watchdog must retry the failed unkey");

    // Off(3) reaches the rig (B) and is held; On(4) is queued behind it.
    rig.holds.lock().unwrap().push_back(b.clone());
    assert_eq!(ptt(&c, false), SendIfOutcome::Enqueued);
    tokio::time::timeout(Duration::from_secs(3), b.held.notified())
        .await
        .expect("the second PTT-off must reach the rig");
    assert_eq!(ptt(&c, true), SendIfOutcome::Enqueued);
    assert!(
        keyed(&c),
        "before the acknowledgement the level reads keyed"
    );

    // The rig acknowledges Off(3); the loop runs its clear, then waits on the tracker lock.
    // Wait for the rig's acknowledgement, then give the loop's synchronous
    // step from `set_ptt` returning to its clear ample time.
    let offs_before = rig.offs_acked.load(Ordering::SeqCst);
    b.release.notify_one();
    assert!(
        eventually(Duration::from_secs(3), || rig
            .offs_acked
            .load(Ordering::SeqCst)
            > offs_before)
        .await,
        "the rig must acknowledge the second PTT-off"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let level_after_ack = keyed(&c);

    let (ctx, tui_rx) = spot_ctx(&c);
    handle_spot_call(
        &ctx,
        SpotCall {
            callsign: "ZL1ABC".into(),
            band: "15M".into(),
            dial_hz: RETUNE_HZ,
            audio_offset_hz: Some(1500),
        },
    )
    .await;
    let parked = ctx.parked_call.lock().unwrap().clone();
    let statuses: Vec<String> = tui_rx
        .try_iter()
        .filter_map(|m| match m {
            TuiMessage::StatusUpdate { status, .. } => Some(status),
            _ => None,
        })
        .collect();

    // Release the watchdog's retry; the loop then admits On(4).
    a.release.notify_one();
    assert!(rig_reports(&inner, PttState::On, Duration::from_secs(3)).await);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let while_keyed = rig.retunes_while_keyed.load(Ordering::SeqCst);

    // Unkey: the parked call runs after the acknowledged PTT-off.
    assert_eq!(ptt(&c, false), SendIfOutcome::Enqueued);
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.retunes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let level_cleared = eventually(Duration::from_secs(1), || !keyed(&c)).await;
    c.shutdown_signal.store(true, Ordering::Release);

    assert!(
        level_after_ack,
        "level read 'not keyed' with On(4) queued behind the acknowledged Off(3)"
    );
    assert!(
        parked.is_some(),
        "the spot call must park while the key-down is queued"
    );
    assert_eq!(
        statuses,
        vec!["Queued: QSY to 15M 21.074 MHz after this frame, then call ZL1ABC"]
    );
    assert_eq!(while_keyed, 0, "a retune landed on a keyed rig");
    assert_eq!(
        rig.retunes.load(Ordering::SeqCst),
        1,
        "the parked call retunes once, after the unkey"
    );
    assert_eq!(rig.retunes_while_keyed.load(Ordering::SeqCst), 0);
    assert!(
        level_cleared,
        "the next acknowledged PTT-off clears the level"
    );
}

/// AC2: the command loop's clear drops bit 1 only when no admitted key-down is
/// waiting for the loop and none is mid-enqueue; bit 0 is kept.
#[test]
fn acknowledged_unkey_clears_only_when_no_key_down_is_queued() {
    let safety = GainSafety::default();
    let pending = || safety.key_down_pending();
    let gate = AtomicU64::new(2);
    let epoch = AtomicU64::new(0);
    clear_keyed_level_after_acknowledged_unkey(&gate, &epoch, pending);
    assert_eq!(
        gate.load(Ordering::Acquire),
        0,
        "nothing queued: the level clears"
    );

    gate.store(2, Ordering::Release);
    assert!(safety.admit_ptt(0));
    clear_keyed_level_after_acknowledged_unkey(&gate, &epoch, pending);
    assert_eq!(
        gate.load(Ordering::Acquire),
        2,
        "a queued key-down keeps bit 1"
    );
    safety.ptt_command_consumed();
    clear_keyed_level_after_acknowledged_unkey(&gate, &epoch, pending);
    assert_eq!(
        gate.load(Ordering::Acquire),
        0,
        "once taken, the next ack clears"
    );

    // Mid-enqueue (bits 2+) leaves the gate as it is; bit 0 stays; zero stays zero.
    for (before, after) in [(4 | 2, 4 | 2), (4, 4), (1 | 2, 1), (0, 0)] {
        gate.store(before, Ordering::Release);
        clear_keyed_level_after_acknowledged_unkey(&gate, &epoch, pending);
        assert_eq!(gate.load(Ordering::Acquire), after, "gate {before:#b}");
    }
}

/// AC3: while a key-down is pending, the clear never drops bit 1, even for an
/// instant. A second thread watches the bit while the clear runs.
#[test]
fn acknowledged_unkey_never_drops_the_level_for_a_queued_key_down() {
    let safety = Arc::new(GainSafety::default());
    assert!(safety.admit_ptt(0));
    let gate = Arc::new(AtomicU64::new(2));
    let epoch = AtomicU64::new(3);
    let started = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (gate, started, stop) = (gate.clone(), started.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut saw_clear = false;
            started.store(true, Ordering::Release);
            while !stop.load(Ordering::Acquire) {
                if gate.load(Ordering::Acquire) & 2 == 0 {
                    saw_clear = true;
                }
            }
            saw_clear
        })
    };
    while !started.load(Ordering::Acquire) {
        std::hint::spin_loop();
    }
    for _ in 0..500_000 {
        clear_keyed_level_after_acknowledged_unkey(&gate, &epoch, || safety.key_down_pending());
    }
    stop.store(true, Ordering::Release);
    assert!(
        !watcher.join().expect("watcher thread"),
        "bit 1 read clear while a key-down was queued behind the acknowledged unkey"
    );
    assert_eq!(gate.load(Ordering::Acquire), 2);
}

/// AC4: a key-down whose whole enqueue runs between the clear's checks and its
/// swap leaves the gate word as it was and moves only `gain_tx_epoch`. The
/// clear must give bit 1 back before it returns.
#[test]
fn acknowledged_unkey_restores_the_level_for_a_key_down_enqueued_during_the_swap() {
    let gate = AtomicU64::new(2);
    let epoch = AtomicU64::new(5);
    // Stand-in for a key-down whose whole enqueue (+4, admit, enqueue, bit 1,
    // epoch bump, -4) runs between the closure's checks and the swap: the gate
    // word ends where it started; only the epoch moves.
    clear_keyed_level_after_acknowledged_unkey(&gate, &epoch, || {
        epoch.fetch_add(1, Ordering::AcqRel);
        false
    });
    assert_eq!(
        gate.load(Ordering::Acquire),
        2,
        "bit 1 is re-set for that key-down"
    );
}
