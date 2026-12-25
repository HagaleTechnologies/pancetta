// PAN-583: the autonomous task waits on its inbox instead of polling it. An
// idle task must let the runtime park, an operator edit must still apply
// promptly between slots, and a slot poll must never drop an edit that waits
// for the operator lock.
use super::build_coordinator;
use crate::coordinator::ApplicationCoordinator;
use crate::message_bus::{
    ComponentId, ComponentMessage, DurableDelivery, MessageType, WatchlistAction,
};
use crossbeam_channel::Receiver;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Registers the channels the autonomous task sends to, then starts it.
/// Returns the Tui receiver; the other receivers are kept alive in the bus.
async fn start(c: &mut ApplicationCoordinator) -> Receiver<ComponentMessage> {
    let (_tui_tx, tui_rx) = c
        .message_bus
        .create_channel(ComponentId::Tui)
        .await
        .expect("Tui channel should not already exist");
    for id in [ComponentId::Ft8Transmitter, ComponentId::Qso] {
        c.message_bus
            .create_channel(id)
            .await
            .expect("channel should not already exist");
    }
    c.start_autonomous_component()
        .await
        .expect("start_autonomous_component must succeed");
    tui_rx
}

fn pin(callsign: &str) -> ComponentMessage {
    ComponentMessage::new(
        ComponentId::Tui,
        ComponentId::Autonomous,
        MessageType::WatchlistEdit {
            callsign: callsign.to_string(),
            action: WatchlistAction::Pin,
        },
        Instant::now(),
    )
}

/// Blocks until a `DxWatchlistUpdate` listing `callsign` reaches the Tui
/// channel, or `deadline` passes. Returns when it arrived.
fn wait_for_listing(
    tui_rx: &Receiver<ComponentMessage>,
    callsign: &str,
    deadline: Instant,
) -> Option<Instant> {
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let message = tui_rx.recv_timeout(remaining).ok()?;
        if let MessageType::DxWatchlistUpdate { callsigns, .. } = message.message_type {
            if callsigns.iter().any(|c| c == callsign) {
                return Some(Instant::now());
            }
        }
    }
}

#[tokio::test]
async fn an_idle_autonomous_task_lets_the_runtime_park() {
    let mut c = build_coordinator(false, true).await;
    let _tui_rx = start(&mut c).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let metrics = tokio::runtime::Handle::current().metrics();
    let parks_before = metrics.worker_park_count(0);
    let busy_before = metrics.worker_total_busy_duration(0);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let parks = metrics.worker_park_count(0) - parks_before;
    let busy = metrics.worker_total_busy_duration(0) - busy_before;
    c.shutdown_signal.store(true, Ordering::Release);

    eprintln!("idle autonomous task over 2 s: parks={parks} busy={busy:?}");
    assert!(
        parks >= 4,
        "the runtime must park between slot polls: parks={parks} busy={busy:?}"
    );
    assert!(
        busy < Duration::from_millis(250),
        "an idle autonomous task must leave the runtime idle: parks={parks} busy={busy:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watchlist_edit_between_slots_applies_within_50_ms() {
    // Non-headless: a headless coordinator persists each edit to the shared
    // test config path.
    let mut c = build_coordinator(false, false).await;
    let tui_rx = start(&mut c).await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    let mut latencies = Vec::with_capacity(20);
    for i in 0..20u64 {
        // Spread the sends across the 250 ms slot poll.
        tokio::time::sleep(Duration::from_millis(37 + (i * 53) % 211)).await;
        while tui_rx.try_recv().is_ok() {}
        let callsign = format!("K{i}PAN");
        let sent = Instant::now();
        assert_ne!(
            c.message_bus.send_message_durable(pin(&callsign)).await,
            DurableDelivery::Dropped
        );
        let arrived = tokio::task::block_in_place(|| {
            wait_for_listing(&tui_rx, &callsign, sent + Duration::from_secs(2))
        })
        .unwrap_or_else(|| panic!("the edit for {callsign} was not applied within 2 s"));
        latencies.push(arrived - sent);
    }
    c.shutdown_signal.store(true, Ordering::Release);

    latencies.sort();
    eprintln!("watchlist edit latencies: {latencies:?}");
    assert!(
        latencies[17] <= Duration::from_millis(50),
        "90th percentile over 50 ms: {latencies:?}"
    );
    assert!(
        latencies[19] < Duration::from_millis(250),
        "an edit waited for a slot poll: {latencies:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watchlist_edit_survives_slot_polls_while_the_operator_lock_is_held() {
    let mut c = build_coordinator(false, false).await;
    let tui_rx = start(&mut c).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Hold the operator lock as the TUI spot call or Hamlib's mode dial can.
    let operator = c
        .autonomous_operator_watch
        .borrow()
        .clone()
        .expect("the autonomous task publishes its operator");
    let held = operator.lock().await;
    assert_ne!(
        c.message_bus.send_message_durable(pin("K9LCK")).await,
        DurableDelivery::Dropped
    );
    // Three 250 ms slot polls pass while the edit waits for the lock.
    tokio::time::sleep(Duration::from_millis(800)).await;
    drop(held);

    let arrived = tokio::task::block_in_place(|| {
        wait_for_listing(&tui_rx, "K9LCK", Instant::now() + Duration::from_secs(2))
    });
    c.shutdown_signal.store(true, Ordering::Release);
    assert!(
        arrived.is_some(),
        "the edit was dropped while it waited for the operator lock"
    );
}
