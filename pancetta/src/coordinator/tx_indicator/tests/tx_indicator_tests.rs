//! PAN-635: the TX badge reconciles against the keyed level on the relay's
//! health tick, defers to an edge for [`TX_EDGE_GRACE`], and passes edges
//! through unchanged.

use super::*;
use std::sync::atomic::Ordering;

use crate::message_bus::MessageBus;

struct Fixture {
    ptt_active: Arc<AtomicBool>,
    gain_tx_gate: Arc<AtomicU64>,
    indicator: TxIndicator,
    tx: crossbeam_channel::Sender<TuiMessage>,
    rx: crossbeam_channel::Receiver<TuiMessage>,
}

fn fixture() -> Fixture {
    let ptt_active = Arc::new(AtomicBool::new(false));
    let gain_tx_gate = Arc::new(AtomicU64::new(0));
    let indicator = TxIndicator::new(ptt_active.clone(), gain_tx_gate.clone());
    let (tx, rx) = crossbeam_channel::unbounded();
    Fixture {
        ptt_active,
        gain_tx_gate,
        indicator,
        tx,
        rx,
    }
}

/// Every `TxStatus` value on the TUI channel, in order. Fails on any other
/// message: the indicator sends nothing else.
fn drain(rx: &crossbeam_channel::Receiver<TuiMessage>) -> Vec<bool> {
    rx.try_iter()
        .map(|m| match m {
            TuiMessage::TxStatus { active } => active,
            _ => panic!("the TX indicator sends only TxStatus"),
        })
        .collect()
}

#[test]
fn lost_stop_edge_clears_on_the_next_tick() {
    let mut f = fixture();
    let t0 = Instant::now();
    f.ptt_active.store(true, Ordering::Release);
    f.indicator.forward_edge(&f.tx, true, t0);
    assert_eq!(drain(&f.rx), vec![true]);

    // The frame ends; its "stopped" edge is lost on a full bus queue.
    f.ptt_active.store(false, Ordering::Release);
    assert_eq!(f.gain_tx_gate.load(Ordering::Acquire), 0);
    f.indicator
        .publish_tick(&f.tx, t0 + Duration::from_secs(13));
    let sent: Vec<TuiMessage> = f.rx.try_iter().collect();
    assert_eq!(sent.len(), 1, "exactly one correction");
    assert!(matches!(sent[0], TuiMessage::TxStatus { active: false }));

    f.indicator
        .publish_tick(&f.tx, t0 + Duration::from_secs(15));
    assert!(drain(&f.rx).is_empty(), "the next tick sends nothing");
}

#[test]
fn lost_start_edge_lights_on_the_next_tick() {
    let mut f = fixture();
    let t0 = Instant::now();
    f.indicator.forward_edge(&f.tx, false, t0);
    assert_eq!(drain(&f.rx), vec![false]);

    // A frame keys; its "started" edge is lost.
    f.ptt_active.store(true, Ordering::Release);
    f.indicator
        .publish_tick(&f.tx, t0 + Duration::from_secs(17));
    let sent: Vec<TuiMessage> = f.rx.try_iter().collect();
    assert_eq!(sent.len(), 1, "exactly one correction");
    assert!(matches!(sent[0], TuiMessage::TxStatus { active: true }));
}

#[test]
fn stop_edge_is_not_overridden_while_the_unkey_is_acknowledged() {
    let mut f = fixture();
    let t0 = Instant::now();
    // PTT-off queued, not yet acknowledged: bit 1 still set.
    f.gain_tx_gate.store(2, Ordering::Release);
    f.indicator.forward_edge(&f.tx, false, t0);
    assert_eq!(f.indicator.reconcile(t0 + Duration::from_millis(100)), None);
    assert_eq!(
        f.indicator.reconcile(t0 + Duration::from_millis(1499)),
        None
    );

    // The rig acknowledges; the level agrees with the edge.
    f.gain_tx_gate.fetch_and(!2, Ordering::AcqRel);
    assert_eq!(f.indicator.reconcile(t0 + Duration::from_secs(2)), None);
}

#[test]
fn unacknowledged_unkey_relights_after_the_grace() {
    let mut f = fixture();
    let t0 = Instant::now();
    f.gain_tx_gate.store(2, Ordering::Release);
    f.indicator.forward_edge(&f.tx, false, t0);
    assert_eq!(
        f.indicator.reconcile(t0 + Duration::from_millis(1500)),
        Some(true),
        "a rig that never acknowledged the unkey may still be on the air"
    );
}

#[test]
fn edges_pass_through_unchanged() {
    let mut f = fixture();
    let t0 = Instant::now();
    f.indicator.forward_edge(&f.tx, true, t0);
    f.indicator.forward_edge(&f.tx, true, t0);
    f.indicator.forward_edge(&f.tx, false, t0);
    f.indicator.forward_edge(&f.tx, false, t0);
    f.indicator.forward_edge(&f.tx, true, t0);
    assert_eq!(drain(&f.rx), vec![true, true, false, false, true]);
}

#[test]
fn first_tick_sends_the_idle_level() {
    let mut f = fixture();
    f.indicator.publish_tick(&f.tx, Instant::now());
    let sent: Vec<TuiMessage> = f.rx.try_iter().collect();
    assert_eq!(sent.len(), 1);
    assert!(matches!(sent[0], TuiMessage::TxStatus { active: false }));
}

#[test]
fn tick_sends_nothing_when_level_and_badge_agree() {
    let mut f = fixture();
    let t0 = Instant::now();
    f.indicator.publish_tick(&f.tx, t0);
    assert_eq!(drain(&f.rx), vec![false]);
    f.indicator.publish_tick(&f.tx, t0 + Duration::from_secs(2));
    assert!(drain(&f.rx).is_empty());

    f.ptt_active.store(true, Ordering::Release);
    f.indicator
        .forward_edge(&f.tx, true, t0 + Duration::from_secs(3));
    assert_eq!(drain(&f.rx), vec![true]);
    f.indicator
        .publish_tick(&f.tx, t0 + Duration::from_secs(10));
    assert!(drain(&f.rx).is_empty());
}

#[test]
fn keyed_level_matches_rig_is_keyed() {
    let bus = MessageBus::new(8).unwrap();
    let ptt_active = AtomicBool::new(false);
    // (ptt_active, gain_tx_gate, keyed)
    let cases = [
        (false, 0u64, false),
        (true, 0, true),
        (false, 1, false),
        (false, 2, true),
        (false, 3, true),
        (false, 4, true),
        (false, 1 | 8, true),
        (true, 1, true),
    ];
    for (ptt, gate, keyed) in cases {
        ptt_active.store(ptt, Ordering::Release);
        bus.gain_tx_gate.store(gate, Ordering::Release);
        let level = super::super::spot_call::keyed_level(&ptt_active, &bus.gain_tx_gate);
        assert_eq!(level, keyed, "ptt_active={ptt} gain_tx_gate={gate}");
        assert_eq!(
            super::super::spot_call::rig_is_keyed(&ptt_active, &bus),
            level,
            "ptt_active={ptt} gain_tx_gate={gate}"
        );
    }
}
