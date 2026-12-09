//! PAN-506 stand-in for an on-air check of PAN-498, on the current engine only.
//! Every decode in a timeline arrives one lag after the DX's slot ends: FT8
//! 0.1 to 1.7 s in 0.2 s steps, FT4 0.1 to 0.5 s in 0.1 s steps. The tests
//! check that the R-report targets every own slot and that a corrected report
//! queues the same requests as silence. Targets come from `tx_target_slot`;
//! the TX worker does not run. A one-off run with the PAN-498 guard reverted
//! kept the same own-slot targets in this sweep, so a listener cannot hear the
//! fix here; this file does not test the reverted guard.

use super::*;
use pancetta_core::slot::SlotParity;
use pancetta_core::time::{slot_grid_origin, SignedDurationExt as _};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug)]
enum Dx {
    Silent,
    CorrectedEveryDxSlot,
    CorrectedOnce,
}

fn drain(
    rx: &mut broadcast::Receiver<QsoEvent>,
    now_ms: i64,
    origin: pancetta_core::time::UtcTimestamp,
    slot_ns: i64,
    out: &mut Vec<(i64, MessageType, i64)>,
) {
    while let Ok(event) = rx.try_recv() {
        if let QsoEvent::MessageToSend {
            message, tx_parity, ..
        } = event
        {
            let now = origin + jiff::SignedDuration::from_millis(now_ms);
            let (target, _) = crate::tx_slot::tx_target_slot(
                now,
                tx_parity.expect("manual call latches parity"),
                crate::tx_slot::current_slot_acceptance_cap_ms(slot_ns, DEFAULT_TX_LATE_MAX_MS),
                slot_ns,
            );
            out.push((
                now_ms,
                message,
                (target - origin).as_nanos() as i64 / slot_ns,
            ));
        }
    }
}

async fn air_timeline(
    slot_ms: i64,
    dx: Dx,
    lag_ms: i64,
    poll_phase_ms: i64,
) -> Vec<(i64, MessageType, i64)> {
    let origin = slot_grid_origin();
    let slot_ns = slot_ms * 1_000_000;
    let wall = Arc::new(AtomicI64::new(0));
    let wall_for_clock = wall.clone();
    let mut config = QsoManagerConfig {
        our_callsign: "K5ARH".into(),
        our_grid: Some("EM10".into()),
        ..Default::default()
    };
    config.timeouts.manual_call_max_calls = 1000;
    config.timeouts.manual_call_watchdog_minutes = 60;
    let mut manager = QsoManager::new(config);
    manager.set_slot_clock(pancetta_core::SlotClock::without_step_detection(
        Arc::new(move || {
            origin + jiff::SignedDuration::from_nanos(wall_for_clock.load(Ordering::Relaxed))
        }),
        Arc::new(AtomicI64::new(slot_ns)),
    ));
    manager.set_dial_frequency_source(Arc::new(AtomicU64::new(14_074_000)));
    let mut rx = manager.subscribe();
    wall.store(500_000_000, Ordering::Relaxed);
    manager
        .respond_to_cq_manual("NP4VA".into(), 1500.0, Some(SlotParity::Odd))
        .await
        .unwrap();
    let mut out = Vec::new();
    drain(&mut rx, 500, origin, slot_ns, &mut out);

    // Polls win ties with decodes, matching the watchdog and decode ordering.
    let mut events = Vec::new();
    let mut poll = poll_phase_ms;
    while poll < 15 * slot_ms {
        if poll > 500 {
            events.push((poll, 0, 0));
        }
        poll += 5_000;
    }
    for slot in (1..=13).step_by(2) {
        if slot == 1
            || matches!(dx, Dx::CorrectedEveryDxSlot)
            || slot == 3 && matches!(dx, Dx::CorrectedOnce)
        {
            events.push(((slot + 1) * slot_ms + lag_ms, 1, slot));
        }
    }
    events.sort_unstable();
    for (at_ms, kind, slot) in events {
        wall.store(at_ms * 1_000_000, Ordering::Relaxed);
        if kind == 0 {
            manager.watchdog_pass().await;
        } else {
            let report = if slot == 1 { -13 } else { -9 };
            manager
                .process_message_with_parity(
                    MessageType::SignalReport {
                        to_station: "K5ARH".into(),
                        from_station: "NP4VA".into(),
                        report,
                    },
                    format!("K5ARH NP4VA {report}"),
                    1500.0,
                    Some(-10.0),
                    Some(SlotParity::Odd),
                )
                .await
                .unwrap();
        }
        drain(&mut rx, at_ms, origin, slot_ns, &mut out);
    }
    out
}

fn scenarios() -> impl Iterator<Item = (i64, i64, i64)> {
    [(15_000, 1_700, 200), (7_500, 500, 100)]
        .into_iter()
        .flat_map(|(slot_ms, max_lag, step)| {
            (100..=max_lag).step_by(step).flat_map(move |lag| {
                (0..5_000)
                    .step_by(100)
                    .map(move |phase| (slot_ms, lag, phase))
            })
        })
}

#[tokio::test]
async fn corrected_report_keys_the_r_report_in_every_own_tx_slot() {
    for (slot_ms, lag_ms, poll_phase_ms) in scenarios() {
        for dx in [Dx::CorrectedEveryDxSlot, Dx::CorrectedOnce] {
            let requests = air_timeline(slot_ms, dx, lag_ms, poll_phase_ms).await;
            let mut slots: Vec<_> = requests
                .into_iter()
                .filter_map(|(_, message, slot)| {
                    (matches!(message, MessageType::ReportAck { .. }) && (2..=14).contains(&slot))
                        .then_some(slot)
                })
                .collect();
            slots.sort_unstable();
            slots.dedup();
            assert_eq!(
                slots,
                [2, 4, 6, 8, 10, 12, 14],
                "slot_ms={slot_ms} lag_ms={lag_ms} poll_phase_ms={poll_phase_ms} dx={dx:?}"
            );
        }
    }
}

#[tokio::test]
async fn corrected_report_queues_the_same_requests_as_silence() {
    for (slot_ms, lag_ms, poll_phase_ms) in scenarios() {
        let silent = air_timeline(slot_ms, Dx::Silent, lag_ms, poll_phase_ms).await;
        for dx in [Dx::CorrectedEveryDxSlot, Dx::CorrectedOnce] {
            let corrected = air_timeline(slot_ms, dx, lag_ms, poll_phase_ms).await;
            assert_eq!(
                corrected, silent,
                "slot_ms={slot_ms} lag_ms={lag_ms} poll_phase_ms={poll_phase_ms} dx={dx:?}"
            );
        }
    }
}
