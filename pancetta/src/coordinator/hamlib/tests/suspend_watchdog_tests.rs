//! PAN-686: the PTT safety watchdog counts keyed time on the monotonic clock
//! and on the suspend-aware clock (`ArmTime`), and forces PTT off when either
//! passes 14 s. A manual key-down (`p`) held across a host suspend is unkeyed
//! within a tick of the wake; a wall-clock step moves neither clock. End to end
//! through the real `start_hamlib_component` command loop and 1 s watchdog
//! tick, with the PAN-272 mock-rig fixture and a fully manual clock injected
//! through the `test_arm_clock` seam, so real test time never ages the timer.

use super::pan272_ptt_off_watchdog_tests::{mock_rig, rig_reports, start_with_clock};
use super::*;
use crate::coordinator::tui_relay::{manual_ptt_toggle, ManualPttPress};
use crate::message_bus::SendIfOutcome;
use pancetta_agent::arm::ArmTime;
use pancetta_hamlib::{MockRig, PttState, RigControl, Vfo};
use std::sync::atomic::{AtomicBool, AtomicI64};

type Coordinator = super::super::ApplicationCoordinator;

/// `PTT_SAFETY_TIMEOUT_SECS` in `start_hamlib_component`'s watchdog task, in
/// milliseconds. The constant is local to that task.
const WATCHDOG_LIMIT_MS: i64 = 14_000;

/// A clock that moves only when the test moves it. Awake time advances the
/// monotonic and suspend-aware clocks and wall time; suspended time advances
/// the suspend-aware clock and wall time; a wall step advances wall time only.
struct ManualArmClock {
    base: ArmTime,
    awake_ms: AtomicI64,
    suspended_ms: AtomicI64,
    wall_step_ms: AtomicI64,
}

impl ManualArmClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: ArmTime::now(),
            awake_ms: AtomicI64::new(0),
            suspended_ms: AtomicI64::new(0),
            wall_step_ms: AtomicI64::new(0),
        })
    }

    fn read(&self) -> ArmTime {
        let awake = self.awake_ms.load(Ordering::SeqCst);
        let suspended = self.suspended_ms.load(Ordering::SeqCst);
        let wall_step = self.wall_step_ms.load(Ordering::SeqCst);
        ArmTime {
            unix_ms: self.base.unix_ms + awake + suspended + wall_step,
            monotonic: self.base.monotonic + Duration::from_millis(awake as u64),
            suspend_aware_ms: self.base.suspend_aware_ms + awake + suspended,
        }
    }

    fn reader(self: &Arc<Self>) -> Arc<dyn Fn() -> ArmTime + Send + Sync> {
        let clock = Arc::clone(self);
        Arc::new(move || clock.read())
    }

    fn run_awake(&self, ms: i64) {
        self.awake_ms.fetch_add(ms, Ordering::SeqCst);
    }

    fn suspend(&self, ms: i64) {
        self.suspended_ms.fetch_add(ms, Ordering::SeqCst);
    }

    fn step_wall(&self, ms: i64) {
        self.wall_step_ms.fetch_add(ms, Ordering::SeqCst);
    }
}

async fn press(
    c: &Coordinator,
    gate: &tokio::sync::Mutex<()>,
    abort: &AtomicBool,
) -> ManualPttPress {
    manual_ptt_toggle(&c.message_bus, gate, &c.ptt_active, abort, || None).await
}

async fn rig_is_on(rig: &MockRig) -> bool {
    rig.get_ptt(Vfo::Current).await.ok() == Some(PttState::On)
}

/// Polls bit 1 of `gain_tx_gate` (the keyed level) until it reads clear.
async fn keyed_level_clears_within(c: &Coordinator, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if c.message_bus.gain_tx_gate.load(Ordering::Acquire) & 2 == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Keys the rig with `p` and waits for the mock to read On.
async fn manual_key_down(
    c: &Coordinator,
    rig: &MockRig,
    gate: &tokio::sync::Mutex<()>,
    abort: &AtomicBool,
) {
    assert_eq!(
        press(c, gate, abort).await,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued),
        "`p` on an unkeyed rig must offer a key-down"
    );
    assert!(
        rig_reports(rig, PttState::On, Duration::from_secs(3)).await,
        "the manual key-down must reach the rig"
    );
}

#[test]
fn keyed_since_overdue_rule() {
    let limit = Duration::from_millis(WATCHDOG_LIMIT_MS as u64);
    let base = ArmTime::now();
    let stamp = KeyedSince::at(base);
    let at = |awake_ms: i64, suspended_ms: i64, wall_step_ms: i64| ArmTime {
        unix_ms: base.unix_ms + awake_ms + suspended_ms + wall_step_ms,
        monotonic: base.monotonic + Duration::from_millis(awake_ms as u64),
        suspend_aware_ms: base.suspend_aware_ms + awake_ms + suspended_ms,
    };

    assert!(
        !stamp.overdue(&at(3_000, 0, 60_000), limit),
        "a 60 s wall step with 3 s keyed is not overdue"
    );
    assert!(
        !stamp.overdue(&at(14_000, 0, 0), limit),
        "exactly 14.000 s on both clocks is not overdue (strict >)"
    );
    assert!(
        stamp.overdue(&at(14_001, 0, 0), limit),
        "14.001 s on both clocks is overdue"
    );
    assert!(
        stamp.overdue(&at(3_000, 60_000, 0), limit),
        "3 s awake plus a 60 s suspend is overdue on the suspend-aware clock"
    );
    assert_eq!(stamp.elapsed_ms(&at(3_000, 60_000, 0)), (3_000, 63_000));

    let behind = |awake_ms: i64| ArmTime {
        unix_ms: base.unix_ms + awake_ms,
        monotonic: base.monotonic + Duration::from_millis(awake_ms as u64),
        suspend_aware_ms: base.suspend_aware_ms - 5_000,
    };
    assert!(
        !stamp.overdue(&behind(3_000), limit),
        "a suspend-aware reading behind the stamp counts as zero, not overdue"
    );
    assert_eq!(stamp.elapsed_ms(&behind(3_000)), (3_000, 0));
    assert!(
        stamp.overdue(&behind(14_001), limit),
        "the monotonic clock still bounds a backward suspend-aware reading"
    );

    // The Hamlib restart seed ages both clocks by the same amount.
    let seeded = KeyedSince::aged(at(10_000, 0, 0), Duration::from_millis(10_000));
    assert!(!seeded.overdue(&at(14_000, 0, 0), limit));
    assert!(seeded.overdue(&at(14_001, 0, 0), limit));
    assert!(seeded.overdue(&at(3_000, 11_001, 0), limit));
    // An age the monotonic clock cannot represent seeds both clocks at `now`,
    // as the pre-PAN-686 seed did, rather than only the suspend-aware one.
    let unrepresentable = KeyedSince::aged(at(10_000, 0, 0), Duration::MAX);
    assert_eq!(unrepresentable, KeyedSince::at(at(10_000, 0, 0)));
    assert!(!unrepresentable.overdue(&at(23_000, 0, 0), limit));
}

/// Ticket scenario 1: keyed with `p` 3 s before a 60 s suspend, the rig is
/// unkeyed within 2 s of the wake.
#[tokio::test]
async fn pan686_manual_key_down_held_across_suspend_unkeys_on_wake() {
    let clock = ManualArmClock::new();
    let rig = mock_rig();
    let c = &start_with_clock(rig.clone(), clock.reader()).await;
    let gate = tokio::sync::Mutex::new(());
    let abort = AtomicBool::new(false);

    manual_key_down(c, &rig, &gate, &abort).await;
    clock.run_awake(3_000);
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert!(
        rig_is_on(&rig).await,
        "3 s of keyed time must not trip the watchdog"
    );

    clock.suspend(60_000);
    let woke = Instant::now();
    assert!(
        rig_reports(&rig, PttState::Off, Duration::from_secs(2)).await,
        "a manual key-down held across a 60 s suspend must be unkeyed within 2 s of the wake"
    );
    eprintln!(
        "PAN-686 scenario1 wake_to_off_ms={}",
        woke.elapsed().as_millis()
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

/// Ticket scenario 2: a 60 s forward wall-clock step moves neither clock, so
/// the watchdog waits for 14 s of keyed time.
#[tokio::test]
async fn pan686_wall_clock_step_does_not_trip_watchdog_early() {
    let clock = ManualArmClock::new();
    let rig = mock_rig();
    let c = &start_with_clock(rig.clone(), clock.reader()).await;
    let gate = tokio::sync::Mutex::new(());
    let abort = AtomicBool::new(false);

    manual_key_down(c, &rig, &gate, &abort).await;
    clock.run_awake(3_000);
    clock.step_wall(60_000);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(
        rig_is_on(&rig).await,
        "a wall-clock step must not trip the watchdog after 3 s keyed"
    );

    clock.run_awake(WATCHDOG_LIMIT_MS - 3_000);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(
        rig_is_on(&rig).await,
        "exactly 14.000 s of keyed time is not past the limit"
    );

    clock.run_awake(1);
    let past_limit = Instant::now();
    assert!(
        rig_reports(&rig, PttState::Off, Duration::from_secs(2)).await,
        "past 14 s of keyed time the watchdog must force the rig off"
    );
    eprintln!(
        "PAN-686 scenario2 past14_to_off_ms={}",
        past_limit.elapsed().as_millis()
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

/// After the watchdog forces off a suspended manual key-down, the keyed level
/// clears and the next `p` gets a fresh timer on the same clock.
#[tokio::test]
async fn pan686_rekey_after_suspend_forced_unkey_gets_a_fresh_timer() {
    let clock = ManualArmClock::new();
    let rig = mock_rig();
    let c = &start_with_clock(rig.clone(), clock.reader()).await;
    let gate = tokio::sync::Mutex::new(());
    let abort = AtomicBool::new(false);

    manual_key_down(c, &rig, &gate, &abort).await;
    clock.run_awake(3_000);
    clock.suspend(60_000);
    assert!(
        rig_reports(&rig, PttState::Off, Duration::from_secs(2)).await,
        "the watchdog must force the suspended key-down off"
    );
    assert!(
        keyed_level_clears_within(c, Duration::from_secs(1)).await,
        "the acknowledged forced-off must clear the keyed level (gate={})",
        c.message_bus.gain_tx_gate.load(Ordering::Acquire)
    );

    manual_key_down(c, &rig, &gate, &abort).await;
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert!(
        rig_is_on(&rig).await,
        "a key-down after the forced-off must get a fresh timer, not the expired one"
    );
    c.shutdown_signal.store(true, Ordering::Release);
}
