// PAN-604: the supervisor restarts a crashed Autonomous task on the same
// coordinator, the restarted task keeps the TX-placement waterfall feed, and
// the shared restart budget (I35) still stops a crash loop.
use super::{build_coordinator, drain, wait_for_next_slot_tick};
use crate::coordinator::{ApplicationCoordinator, ComponentState};
use crate::message_bus::{ComponentId, ComponentMessage, MessageType};
use crossbeam_channel::Receiver;
use std::sync::atomic::Ordering;
use std::time::Duration;

const DEGRADED: &str = "Autonomous operator failed -- manual operation only";

/// Live (unfinished) Autonomous task handles.
fn live_autonomous(c: &ApplicationCoordinator) -> usize {
    c.named_task_handles
        .iter()
        .filter(|(id, h)| *id == ComponentId::Autonomous && !h.is_finished())
        .count()
}

/// Abort the running Autonomous task the way a crash ends it (the
/// supervisor treats any non-`Ok(Ok(()))` outcome as a crash) and wait
/// until its handle reports finished.
async fn crash_autonomous(c: &ApplicationCoordinator) {
    for (id, h) in &c.named_task_handles {
        if *id == ComponentId::Autonomous {
            h.abort();
        }
    }
    for _ in 0..400 {
        if live_autonomous(c) == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the aborted Autonomous task never finished");
}

fn autonomous_state(c: &ApplicationCoordinator) -> Option<ComponentState> {
    c.component_status
        .try_read()
        .expect("status map free")
        .get(&ComponentId::Autonomous)
        .map(|s| s.state.clone())
}

fn supervisor_texts(tui: &Receiver<ComponentMessage>) -> Vec<String> {
    drain(tui)
        .into_iter()
        .filter_map(|m| match m.message_type {
            MessageType::DiagnosticEvent {
                target: "supervisor",
                text,
                ..
            } => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn second_start_on_one_coordinator_returns_ok() {
    let mut c = build_coordinator(false, true).await;
    c.start_autonomous_component().await.expect("first start");
    crash_autonomous(&c).await;
    c.start_autonomous_component()
        .await
        .expect("a second start on the same coordinator returns Ok");
    assert_eq!(live_autonomous(&c), 1);
    crash_autonomous(&c).await;
    c.start_autonomous_component()
        .await
        .expect("a third start on the same coordinator returns Ok");
    assert_eq!(live_autonomous(&c), 1);
    c.shutdown_signal.store(true, Ordering::Release);
}

#[tokio::test]
async fn supervisor_restart_keeps_the_waterfall_feed() {
    let mut c = build_coordinator(false, true).await;
    let (_tui_tx, tui) = c
        .message_bus
        .create_channel(ComponentId::Tui)
        .await
        .unwrap();
    for id in [ComponentId::Ft8Transmitter, ComponentId::Qso] {
        c.message_bus.create_channel(id).await.unwrap();
    }
    c.start_autonomous_component().await.expect("first start");
    crash_autonomous(&c).await;
    // Rows the decoder sent while no task read them.
    let wf_tx = c
        .waterfall_to_auto_tx
        .clone()
        .expect("sender wired in new()");
    wf_tx.send(vec![vec![0.9f32; 100]]).unwrap();
    wf_tx.send(vec![vec![0.9f32; 100]]).unwrap();

    c.check_task_handles().await;

    assert_eq!(autonomous_state(&c), Some(ComponentState::Running));
    assert_eq!(live_autonomous(&c), 1, "exactly one restarted task");
    assert_eq!(
        c.waterfall_to_auto_rx.len(),
        0,
        "rows queued while no task read them are dropped before the restart"
    );
    assert_eq!(
        supervisor_texts(&tui),
        vec![format!("Autonomous {DEGRADED} -- restarting in 2s")]
    );

    wf_tx.send(vec![vec![0.001f32; 100]]).unwrap();
    wait_for_next_slot_tick().await;
    assert!(
        drain(&tui)
            .iter()
            .any(|m| matches!(m.message_type, MessageType::TxPlacementUpdate { .. })),
        "the restarted task reads the decoder's sender and feeds TX placement"
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

#[tokio::test]
async fn crash_loop_stops_after_five_restarts() {
    let mut c = build_coordinator(false, true).await;
    let (_tui_tx, tui) = c
        .message_bus
        .create_channel(ComponentId::Tui)
        .await
        .unwrap();
    c.start_autonomous_component().await.expect("first start");
    // Backoff sleeps are tokio sleeps; the budget window is std time.
    tokio::time::pause();
    for restart in 1..=5 {
        crash_autonomous(&c).await;
        c.check_task_handles().await;
        assert_eq!(
            autonomous_state(&c),
            Some(ComponentState::Running),
            "restart {restart}"
        );
        assert_eq!(live_autonomous(&c), 1, "restart {restart}");
    }
    crash_autonomous(&c).await;
    c.check_task_handles().await;
    assert_eq!(
        autonomous_state(&c),
        Some(ComponentState::Failed(DEGRADED.to_string()))
    );
    assert_eq!(live_autonomous(&c), 0, "no sixth restart");
    let texts = supervisor_texts(&tui);
    let expected: Vec<String> = ["2s", "4s", "8s", "16s", "32s"]
        .iter()
        .map(|b| format!("Autonomous {DEGRADED} -- restarting in {b}"))
        .chain([
            "Autonomous restarted too many times -- giving up, needs a manual restart".to_string(),
            format!("Autonomous {DEGRADED}"),
        ])
        .collect();
    assert_eq!(texts, expected);
    c.shutdown_signal.store(true, Ordering::Release);
}
