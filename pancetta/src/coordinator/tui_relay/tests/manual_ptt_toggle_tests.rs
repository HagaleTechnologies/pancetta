//! PAN-635: the manual PTT toggle (`p`) reads the keyed level under
//! `ptt_sync_gate` and keeps no state of its own.

use super::*;
use crate::message_bus::{MessageBus, RigControlMessage, SendIfOutcome};
use std::sync::atomic::AtomicBool;

const REFUSED: &str = "Can't key PTT — TX is DISABLED (press g to re-enable)";

fn set_ptt(m: &ComponentMessage) -> Option<bool> {
    match m.message_type {
        MessageType::RigControl(RigControlMessage::SetPtt { state }) => Some(state),
        _ => None,
    }
}

#[tokio::test]
async fn press_keys_down_when_the_rig_is_not_keyed() {
    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(false);
    let abort = AtomicBool::new(false);
    let mut refusals = 0;
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || {
        refusals += 1;
        None
    })
    .await;
    assert_eq!(press, ManualPttPress::KeyDown(SendIfOutcome::Enqueued));
    assert_eq!(refusals, 1, "a key-down runs its refusal once");
    assert_eq!(set_ptt(&hamlib_rx.try_recv().unwrap()), Some(true));
    assert!(!abort.load(Ordering::Acquire));
}

#[tokio::test]
async fn press_during_a_worker_frame_unkeys_and_aborts_the_frame() {
    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(true);
    let abort = AtomicBool::new(false);
    let mut refused = false;
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || {
        refused = true;
        None
    })
    .await;
    assert!(!refused, "an unkey never runs the key-down refusal");
    assert_eq!(press, ManualPttPress::KeyUp(SendIfOutcome::Enqueued));
    assert!(
        abort.load(Ordering::Acquire),
        "unkeying a worker frame aborts it, as `h` does"
    );
    assert_eq!(set_ptt(&hamlib_rx.try_recv().unwrap()), Some(false));
}

#[tokio::test]
async fn press_without_a_rig_route_aborts_the_frame_without_a_warning() {
    let bus = MessageBus::new(16).unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(true);
    let abort = AtomicBool::new(false);
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || {
        panic!("an unkey must not run the key-down refusal")
    })
    .await;
    assert_eq!(press, ManualPttPress::KeyUpNoRig);
    assert!(abort.load(Ordering::Acquire));
    assert_eq!(bus.get_statistics().dropped_messages, 0);
    assert_eq!(manual_ptt_feedback(&press), (None, None));
}

#[tokio::test]
async fn undelivered_key_up_shows_the_watchdog_status() {
    let bus = MessageBus::new(16).unwrap();
    let (_, _hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(false);
    let abort = AtomicBool::new(false);
    let mut filled = 0;
    while super::super::tx::send_ptt_command(&bus, ComponentId::Tui, false, || true)
        == SendIfOutcome::Enqueued
    {
        filled += 1;
        assert!(filled <= 1000, "Hamlib's channel never filled");
    }
    bus.gain_tx_gate.store(2, Ordering::Release);
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || {
        panic!("an unkey must not run the key-down refusal")
    })
    .await;
    assert_eq!(press, ManualPttPress::KeyUp(SendIfOutcome::Dropped));
    assert_eq!(
        manual_ptt_feedback(&press),
        (None, Some("PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig".to_string()))
    );
}

#[tokio::test]
async fn press_after_a_manual_key_down_unkeys_without_abort() {
    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(false);
    let abort = AtomicBool::new(false);
    bus.gain_tx_gate.store(2, Ordering::Release);
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || None).await;
    assert_eq!(press, ManualPttPress::KeyUp(SendIfOutcome::Enqueued));
    assert!(
        !abort.load(Ordering::Acquire),
        "a manual key-down has no worker frame to abort"
    );
    assert_eq!(set_ptt(&hamlib_rx.try_recv().unwrap()), Some(false));
}

#[tokio::test]
async fn denied_key_down_does_not_flip_the_toggle() {
    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(false);
    let abort = AtomicBool::new(false);
    // A receive-gain transition holds bit 0: not keyed, and no key-down may
    // be admitted.
    bus.gain_tx_gate.store(1, Ordering::Release);
    let mut refusals = 0;
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || {
        refusals += 1;
        None
    })
    .await;
    assert_eq!(refusals, 1);
    assert_eq!(press, ManualPttPress::KeyDown(SendIfOutcome::Denied));
    assert!(hamlib_rx.try_recv().is_err());

    bus.gain_tx_gate.store(0, Ordering::Release);
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || None).await;
    assert_eq!(
        press,
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued),
        "a denied key-down leaves nothing behind"
    );
}

#[tokio::test]
async fn dropped_key_down_does_not_flip_the_toggle() {
    // No Hamlib channel: every key-down is dropped.
    let bus = MessageBus::new(16).unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(false);
    let abort = AtomicBool::new(false);
    for _ in 0..2 {
        let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || None).await;
        assert_eq!(press, ManualPttPress::KeyDown(SendIfOutcome::Dropped));
    }
}

#[tokio::test]
async fn refused_press_leaves_nothing_behind() {
    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = tokio::sync::Mutex::new(());
    let ptt_active = AtomicBool::new(false);
    let abort = AtomicBool::new(false);
    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || {
        Some(REFUSED.to_string())
    })
    .await;
    assert_eq!(press, ManualPttPress::Refused(REFUSED.to_string()));
    assert!(hamlib_rx.try_recv().is_err(), "a refusal enqueues nothing");

    let press = manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || None).await;
    assert_eq!(press, ManualPttPress::KeyDown(SendIfOutcome::Enqueued));
}

#[tokio::test]
async fn level_is_read_after_the_ptt_sync_gate_wait() {
    let bus = MessageBus::new(16).unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let ptt_active = Arc::new(AtomicBool::new(false));
    let abort = Arc::new(AtomicBool::new(false));
    let held = gate.clone().lock_owned().await;
    let task = {
        let (bus, gate, ptt_active, abort) =
            (bus.clone(), gate.clone(), ptt_active.clone(), abort.clone());
        tokio::spawn(
            async move { manual_ptt_toggle(&bus, &gate, &ptt_active, &abort, || None).await },
        )
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Stand-in for `PttGuard::new`, which stores `ptt_active` under the gate.
    ptt_active.store(true, Ordering::Release);
    drop(held);
    let press = task.await.unwrap();
    assert!(
        matches!(press, ManualPttPress::KeyUp(_)),
        "the level must be read after the gate wait, got {press:?}"
    );
    assert_eq!(set_ptt(&hamlib_rx.try_recv().unwrap()), Some(false));
}

#[test]
fn feedback_maps_each_outcome() {
    assert_eq!(
        manual_ptt_feedback(&ManualPttPress::KeyDown(SendIfOutcome::Enqueued)),
        (Some(true), None)
    );
    assert_eq!(
        manual_ptt_feedback(&ManualPttPress::KeyUp(SendIfOutcome::Enqueued)),
        (Some(false), None)
    );
    for outcome in [SendIfOutcome::Denied, SendIfOutcome::Dropped] {
        assert_eq!(
            manual_ptt_feedback(&ManualPttPress::KeyDown(outcome)),
            (
                None,
                Some("Can't key PTT — rig control did not accept the key-down".to_string())
            )
        );
    }
    assert_eq!(
        manual_ptt_feedback(&ManualPttPress::KeyUp(SendIfOutcome::Dropped)),
        (
            None,
            Some(
                "PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig"
                    .to_string()
            )
        )
    );
    assert_eq!(
        manual_ptt_feedback(&ManualPttPress::KeyUpNoRig),
        (None, None)
    );
    assert_eq!(
        manual_ptt_feedback(&ManualPttPress::Refused(REFUSED.to_string())),
        (None, Some(REFUSED.to_string()))
    );
}
