//! PAN-635: the keyed level (`spot_call::rig_is_keyed`) follows the rig
//! through a manual key-down, the PTT safety watchdog's forced unkey and its
//! retry of a rejected unkey, so the TX badge and the manual toggle (`p`)
//! that read it are right. End to end through the real
//! `start_hamlib_component` command loop and 14 s watchdog, with an injected
//! mock rig (the fixture of `pan272_ptt_off_watchdog_tests`).

use super::*;
use crate::coordinator::tui_relay::{
    cycle_tx_policy, emergency_stop, halt_current_tx, manual_ptt_feedback, manual_ptt_toggle,
    ManualPttPress, TxPolicyCmdCtx,
};
use crate::coordinator::tx_indicator::TxIndicator;
use crate::message_bus::SendIfOutcome;
use pancetta_config::Config;
use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
use std::sync::atomic::AtomicBool;

async fn test_coordinator(config: Config) -> super::super::ApplicationCoordinator {
    let shutdown = Arc::new(AtomicBool::new(false));
    super::super::ApplicationCoordinator::new(
        config,
        None,
        true, // no_audio
        true, // headless
        None, // no WAV
        None, // no replay
        None, // no test-tx
        1500.0,
        shutdown,
        Vec::new(),                                             // no config warnings
        std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
        true,                                                   // test-only: assume TOML
        None,                                                   // PAN-270: no session-home override
    )
    .await
    .expect("coordinator creation should succeed")
}

struct Started {
    coordinator: super::super::ApplicationCoordinator,
    rig: Arc<MockRig>,
}

fn mock_rig() -> Arc<MockRig> {
    Arc::new(MockRig::new(MockRigConfig {
        connection_delay_ms: 0,
        operation_delay_ms: 0,
        ..Default::default()
    }))
}

async fn start() -> Started {
    let rig = mock_rig();
    let mut coordinator = test_coordinator(Config::default()).await;
    coordinator.test_mock_rig = Some(rig.clone());
    coordinator
        .start_hamlib_component()
        .await
        .expect("mock-rig hamlib start should succeed");
    for _ in 0..250 {
        if coordinator
            .hamlib_command_loop_ready
            .load(Ordering::Acquire)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(coordinator
        .hamlib_command_loop_ready
        .load(Ordering::Acquire));
    Started { coordinator, rig }
}

fn ptt(c: &super::super::ApplicationCoordinator, on: bool) -> SendIfOutcome {
    super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, on, || true)
}

/// Polls the mock until it reports `want`, for at most `within`. A
/// disconnected mock's `get_ptt` fails, which counts as "not yet".
async fn rig_reports(rig: &MockRig, want: PttState, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if rig.get_ptt(Vfo::Current).await.ok() == Some(want) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn unconfirmed(c: &super::super::ApplicationCoordinator) -> bool {
    c.ptt_off_unconfirmed.load(Ordering::Acquire)
}

fn keyed(c: &super::super::ApplicationCoordinator) -> bool {
    super::super::spot_call::rig_is_keyed(&c.ptt_active, &c.message_bus)
}

/// The level clears just after the rig reports receive (the loop or the
/// watchdog clears it once `set_ptt` returns), so poll it briefly.
async fn level_clears(c: &super::super::ApplicationCoordinator, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if !keyed(c) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The TX-policy command context (`h`, `g`, Shift+Q) over the started
/// coordinator's own bus, policy, abort and keyed-level atomics, as the
/// production command loop builds it.
fn policy_ctx(c: &super::super::ApplicationCoordinator) -> TxPolicyCmdCtx {
    TxPolicyCmdCtx {
        bus: c.message_bus.clone(),
        display_feed_enabled: Arc::new(AtomicBool::new(false)),
        tx_policy: c.tx_policy.clone(),
        abort_current_tx: c.abort_current_tx.clone(),
        tx_halt: c.tx_halt_handles(),
        ptt_active: c.ptt_active.clone(),
        cq_active: Arc::new(AtomicBool::new(false)),
        tune_until: Arc::new(tokio::sync::RwLock::new(None)),
        calibration_until: Arc::new(tokio::sync::RwLock::new(None)),
        tui_msg_tx: crossbeam_channel::bounded(1000).0,
    }
}

async fn press(
    c: &super::super::ApplicationCoordinator,
    gate: &tokio::sync::Mutex<()>,
    abort: &AtomicBool,
) -> ManualPttPress {
    manual_ptt_toggle(&c.message_bus, gate, &c.ptt_active, abort, || None).await
}

#[tokio::test]
async fn watchdog_forced_unkey_clears_the_keyed_level() {
    let s = start().await;
    let c = &s.coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);
    assert!(keyed(c), "an enqueued key-down sets the keyed level");

    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(25)).await,
        "the 14 s watchdog must force the rig off"
    );
    assert!(
        level_clears(c, Duration::from_secs(1)).await,
        "the watchdog's confirmed unkey must clear the keyed level"
    );
    assert_eq!(c.message_bus.gain_tx_gate.load(Ordering::Acquire) & 2, 0);
    assert!(!keyed(c));
    c.shutdown_signal.store(true, Ordering::Release);
}

#[tokio::test]
async fn watchdog_retry_of_a_rejected_unkey_clears_the_keyed_level() {
    let s = start().await;
    let c = &s.coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    s.rig.disconnect().await.unwrap();
    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        unconfirmed(c),
        "the rejected unkey latches ptt_off_unconfirmed"
    );
    assert!(keyed(c), "a rejected unkey leaves the rig keyed");

    s.rig.connect().await.unwrap();
    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_millis(1500)).await,
        "the watchdog must retry the unkey within one tick of the link returning"
    );
    assert!(
        level_clears(c, Duration::from_secs(1)).await,
        "the watchdog's successful retry must clear the keyed level"
    );
    assert!(!keyed(c));
    // `ptt_off_unconfirmed` is the readiness strip's own stuck-PTT signal,
    // which PAN-635 leaves alone. `confirm_ptt_off` clears it only for a real
    // rig (a mock rig's PTT-off confirms nothing), so on this mock it stays
    // latched while the keyed level has cleared: the two signals are separate.
    assert!(unconfirmed(c));
    c.shutdown_signal.store(true, Ordering::Release);
}

#[tokio::test]
async fn manual_key_down_lights_the_indicator_without_a_worker_edge() {
    let s = start().await;
    let c = &s.coordinator;
    let gate = tokio::sync::Mutex::new(());
    let abort = AtomicBool::new(false);
    let mut indicator = TxIndicator::new(c.ptt_active.clone(), c.message_bus.gain_tx_gate.clone());

    let first = press(c, &gate, &abort).await;
    assert_eq!(first, ManualPttPress::KeyDown(SendIfOutcome::Enqueued));
    assert_eq!(manual_ptt_feedback(&first), (Some(true), None));
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);
    assert_eq!(
        indicator.reconcile(Instant::now()),
        Some(true),
        "the level lights the badge with no worker edge"
    );

    let second = press(c, &gate, &abort).await;
    assert_eq!(second, ManualPttPress::KeyUp(SendIfOutcome::Enqueued));
    assert_eq!(manual_ptt_feedback(&second), (Some(false), None));
    assert!(!abort.load(Ordering::Acquire));
    assert!(rig_reports(&s.rig, PttState::Off, Duration::from_secs(3)).await);
    assert!(level_clears(c, Duration::from_secs(1)).await);
    assert_eq!(indicator.reconcile(Instant::now()), Some(false));
    assert_eq!(indicator.reconcile(Instant::now()), None);
    c.shutdown_signal.store(true, Ordering::Release);
}

#[tokio::test]
async fn toggle_after_the_watchdog_keys_the_rig() {
    let s = start().await;
    let c = &s.coordinator;
    let gate = tokio::sync::Mutex::new(());
    let abort = AtomicBool::new(false);
    let mut indicator = TxIndicator::new(c.ptt_active.clone(), c.message_bus.gain_tx_gate.clone());

    assert_eq!(
        press(c, &gate, &abort).await,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued)
    );
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);
    assert_eq!(indicator.reconcile(Instant::now()), Some(true));

    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(25)).await,
        "the 14 s watchdog must force the rig off"
    );
    assert!(level_clears(c, Duration::from_secs(1)).await);
    assert!(!keyed(c));
    assert_eq!(indicator.reconcile(Instant::now()), Some(false));

    assert_eq!(
        press(c, &gate, &abort).await,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued),
        "after the watchdog, one press keys the rig"
    );
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);
    c.shutdown_signal.store(true, Ordering::Release);
}

/// PAN-650: Shift+Q during a manual `p` key-down returns the rig to receive
/// at once, through the real Hamlib loop, instead of leaving it keyed until
/// the 14 s PTT safety watchdog forces it off.
#[tokio::test]
async fn emergency_stop_unkeys_a_manual_key_down() {
    let s = start().await;
    let c = &s.coordinator;
    let gate = tokio::sync::Mutex::new(());
    assert_eq!(
        press(c, &gate, &c.abort_current_tx).await,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued)
    );
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    let ctx = policy_ctx(c);
    emergency_stop(&ctx).await;

    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(1)).await,
        "Shift+Q must unkey a manual key-down at once, not after the watchdog"
    );
    assert!(
        level_clears(c, Duration::from_secs(1)).await,
        "the acknowledged PTT-off clears the keyed level"
    );
    assert_eq!(
        pancetta_core::TxPolicy::from_u8(c.tx_policy.load(Ordering::Acquire)),
        pancetta_core::TxPolicy::Disabled
    );
    assert!(c.abort_current_tx.load(Ordering::Acquire));
    c.shutdown_signal.store(true, Ordering::Release);
}

/// PAN-666: `h` during a manual `p` key-down returns the rig to receive at
/// once, through the real Hamlib loop, instead of leaving it keyed until the
/// 14 s PTT safety watchdog forces it off. `h` leaves the TX policy alone.
#[tokio::test]
async fn halt_tx_unkeys_a_manual_key_down() {
    let s = start().await;
    let c = &s.coordinator;
    let gate = tokio::sync::Mutex::new(());
    let before = c.tx_policy.load(Ordering::Acquire);
    assert_eq!(
        press(c, &gate, &c.abort_current_tx).await,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued)
    );
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    let ctx = policy_ctx(c);
    halt_current_tx(&ctx).await;

    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(1)).await,
        "h must unkey a manual key-down at once, not after the watchdog"
    );
    assert!(
        level_clears(c, Duration::from_secs(1)).await,
        "the acknowledged PTT-off clears the keyed level"
    );
    assert_eq!(
        c.tx_policy.load(Ordering::Acquire),
        before,
        "h leaves the TX policy alone"
    );
    assert!(c.abort_current_tx.load(Ordering::Acquire));
    c.shutdown_signal.store(true, Ordering::Release);
}

/// PAN-666: pressing `g` until the TX policy reads Disabled during a manual
/// `p` key-down returns the rig to receive at once, through the real Hamlib
/// loop.
#[tokio::test]
async fn cycling_to_disabled_unkeys_a_manual_key_down() {
    let s = start().await;
    let c = &s.coordinator;
    let gate = tokio::sync::Mutex::new(());
    assert_eq!(
        press(c, &gate, &c.abort_current_tx).await,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued)
    );
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    let ctx = policy_ctx(c);
    let mut presses = 0;
    while pancetta_core::TxPolicy::from_u8(c.tx_policy.load(Ordering::Acquire))
        != pancetta_core::TxPolicy::Disabled
    {
        presses += 1;
        assert!(presses <= 3, "the cycle never reached Disabled");
        cycle_tx_policy(&ctx).await;
    }

    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(1)).await,
        "g landing on Disabled must unkey a manual key-down at once"
    );
    assert!(
        level_clears(c, Duration::from_secs(1)).await,
        "the acknowledged PTT-off clears the keyed level"
    );
    assert!(c.abort_current_tx.load(Ordering::Acquire));
    c.shutdown_signal.store(true, Ordering::Release);
}

/// Review (PAN-635): the watchdog's clear must not wipe bit 1 for a key-down
/// enqueued while its `set_ptt(Off)` was in flight, nor for one still
/// mid-enqueue, or a spot-call QSY could retune behind a queued key-down.
#[test]
fn forced_unkey_keeps_the_level_for_a_key_down_sent_meanwhile() {
    use std::sync::atomic::AtomicU64;
    let gate = AtomicU64::new(2);
    let epoch = AtomicU64::new(7);

    // Nothing enqueued since the snapshot: the level clears.
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 7, || false);
    assert_eq!(gate.load(Ordering::Acquire), 0);

    // A key-down enqueued during the unkey bumped the epoch: bit 1 stays.
    gate.store(2, Ordering::Release);
    epoch.store(8, Ordering::Release);
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 7, || false);
    assert_eq!(gate.load(Ordering::Acquire) & 2, 2);

    // A key-down still mid-enqueue (bits 2+) keeps the level keyed through
    // its count; the clear leaves the gate as it is (PR #895 review), and the
    // enqueue sets bit 1 itself if Hamlib accepts it.
    gate.store(4 | 2, Ordering::Release);
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 8, || false);
    assert_eq!(gate.load(Ordering::Acquire), 4 | 2);
    gate.store(4, Ordering::Release);
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 8, || false);
    assert_eq!(gate.load(Ordering::Acquire), 4);

    // A receive-gain transition (bit 0) is left alone.
    gate.store(1 | 2, Ordering::Release);
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 8, || false);
    assert_eq!(gate.load(Ordering::Acquire), 1);
}

/// PAN-651: a key-down enqueued before the watchdog read the epoch, and
/// waiting on the tracker lock the watchdog holds, is still pending in
/// `GainSafety`. The forced unkey's clear must keep the level for it even
/// though the epoch did not move.
#[test]
fn forced_unkey_keeps_the_level_while_a_key_down_waits_for_the_command_loop() {
    use crate::coordinator::receive_overload::GainSafety;
    use std::sync::atomic::AtomicU64;
    let safety = GainSafety::default();
    let gate = AtomicU64::new(2);
    let epoch = AtomicU64::new(7);
    assert!(safety.admit_ptt(0));
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 7, || safety.key_down_pending());
    assert_eq!(
        gate.load(Ordering::Acquire),
        2,
        "a pending key-down keeps bit 1"
    );
    safety.ptt_command_consumed();
    super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 7, || safety.key_down_pending());
    assert_eq!(
        gate.load(Ordering::Acquire),
        0,
        "once taken, the clear proceeds"
    );
}

/// PR #895 review (Codex P1): the watchdog clears the keyed level inline,
/// before it releases the tracker lock, without waiting on `ptt_sync_gate`. A
/// mode retune holds that gate while it waits on the tracker lock, so a clear
/// that waited for the gate would leave the retune reading "keyed" on a rig
/// already in receive.
#[tokio::test]
async fn watchdog_clears_the_keyed_level_while_a_recheck_holds_ptt_sync_gate() {
    let s = start().await;
    let c = &s.coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    let held = c.ptt_sync_gate.lock().await;
    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(25)).await,
        "the 14 s watchdog must force the rig off"
    );
    assert!(
        level_clears(c, Duration::from_secs(1)).await,
        "a holder of ptt_sync_gate must read the watchdog's clear"
    );
    drop(held);
    c.shutdown_signal.store(true, Ordering::Release);
}

/// PR #895 review (Codex P1): with a key-down enqueued during the forced
/// unkey (the epoch moved), the clear must not drop bit 1 even for an
/// instant, or a spot-call recheck reading then would enqueue a retune behind
/// the queued key-down. A second thread watches the bit while the clear runs.
#[test]
fn forced_unkey_never_drops_the_level_for_a_key_down_sent_meanwhile() {
    use std::sync::atomic::AtomicU64;
    let gate = Arc::new(AtomicU64::new(2));
    let epoch = Arc::new(AtomicU64::new(8));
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
        super::clear_keyed_level_after_forced_unkey(&gate, &epoch, 7, || false);
    }
    stop.store(true, Ordering::Release);
    assert!(
        !watcher.join().expect("watcher thread"),
        "bit 1 read clear while a key-down sent during the unkey was pending"
    );
    assert_eq!(gate.load(Ordering::Acquire), 2);
}
