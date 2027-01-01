// PAN-618: with VOX, a frame or bundle keyed inside its slot has no Step 6
// wait left, so Hamlib's confirmation of the logical reservation can land
// after the worker reaches the audio handoff. The worker must wait for it,
// within a bound, instead of dropping a good frame.
use super::worker::{vox_reservation_wait, VOX_RESERVATION_WAIT};
use super::worker_gate_tests::{build_worker_harness, Harness};
use crate::message_bus::{
    ComponentId, ComponentMessage, MessageType, RigControlMessage, TransmitRequestItem, TxOrigin,
};
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Longer than any scheduling gap between key-down and handoff, well inside
/// [`VOX_RESERVATION_WAIT`].
const CONFIRM_AFTER: Duration = Duration::from_millis(100);

/// One second into an even FT8 slot, and never moving: the frame is
/// current-slot and viable, and Step 6's wait is always zero.
fn pinned() -> UtcTimestamp {
    "2026-09-12T00:00:01Z".parse().expect("timestamp")
}

async fn vox_harness() -> Harness {
    let mut cfg = pancetta_config::Config::default();
    cfg.rig.ptt.method = pancetta_config::rig::PttMethod::Vox;
    // Any other parity defers to a later slot the pinned clock never reaches.
    cfg.station.tx_self_parity = pancetta_config::station::TxSelfParity::Even;
    let h = build_worker_harness(
        cfg,
        |_| {},
        Arc::new(pancetta_agent::arm::ArmTime::now),
        Arc::new(pinned),
        true,
    )
    .await;
    h.coordinator
        .operating_frequency_hz
        .store(14_074_000, Ordering::Relaxed);
    // The test stands in for Hamlib and confirms key-downs itself.
    h.coordinator
        .message_bus
        .test_confirm_key_downs
        .store(false, Ordering::Release);
    h
}

async fn send(h: &Harness, message_type: MessageType) {
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            message_type,
            Instant::now(),
        ))
        .await
        .unwrap();
}

/// Confirm the first key-down [`CONFIRM_AFTER`] it arrives, and report
/// whether audio was queued before the worker unkeyed.
async fn audio_follows_a_late_confirmation(h: &Harness) -> bool {
    let (_, audio_rx) = h
        .coordinator
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap();
    let mut keyed = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        while let Ok(mut m) = h.hamlib_rx.try_recv() {
            match m.message_type {
                MessageType::RigControl(RigControlMessage::SetPtt { state: true }) => {
                    let attempt = m
                        .tx_drive_attempt
                        .take()
                        .expect("key-down carries its attempt");
                    keyed = Some((Instant::now(), attempt));
                }
                MessageType::RigControl(RigControlMessage::SetPtt { state: false })
                    if keyed.is_some() =>
                {
                    return false;
                }
                _ => {}
            }
        }
        if let Some((at, attempt)) = &keyed {
            if at.elapsed() >= CONFIRM_AFTER && !attempt.reservation_active() {
                attempt.confirm();
            }
        }
        while let Ok(m) = audio_rx.try_recv() {
            if let MessageType::AudioOutput { samples, .. } = m.message_type {
                if !samples.is_empty() {
                    let (_, attempt) = keyed.as_ref().expect("audio never precedes key-down");
                    assert!(attempt.reservation_active(), "audio needs the reservation");
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the worker neither played nor unkeyed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vox_frame_waits_for_a_late_reservation() {
    let h = vox_harness().await;
    send(
        &h,
        MessageType::TransmitRequest {
            attempt_id: None,
            message_text: "CQ W9XYZ EN52".to_string(),
            frequency_offset: 1500.0,
            qso_id: None,
            tx_parity: None,
            origin: TxOrigin::Local,
            remote_client_key_id: None,
        },
    )
    .await;
    assert!(
        audio_follows_a_late_confirmation(&h).await,
        "a viable frame must not be dropped before Hamlib can confirm"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vox_bundle_waits_for_a_late_reservation() {
    let h = vox_harness().await;
    for id in ["qa", "qb"] {
        h.coordinator
            .active_tx_qsos
            .write()
            .unwrap()
            .insert(super::super::active_tx_qso_key(id));
    }
    let item = |text: &str, offset: f64, qso: &str| TransmitRequestItem {
        attempt_id: None,
        message_text: text.to_string(),
        frequency_offset: offset,
        qso_id: Some(qso.to_string()),
        origin: TxOrigin::Local,
        remote_client_key_id: None,
    };
    send(
        &h,
        MessageType::MultiTransmitRequest {
            items: vec![
                item("SM2LIY K5ARH R-14", 1000.0, "qa"),
                item("C6AVD K5ARH EM10", 1600.0, "qb"),
            ],
            tx_parity: None,
            origin: TxOrigin::Local,
            remote_client_key_id: None,
        },
    )
    .await;
    assert!(
        audio_follows_a_late_confirmation(&h).await,
        "a viable bundle must not be dropped before Hamlib can confirm"
    );
}

#[test]
fn reservation_wait_never_passes_the_late_cap() {
    let slot: UtcTimestamp = "2026-09-12T00:00:00Z".parse().expect("timestamp");
    let wait = |ms| vox_reservation_wait(slot + jiff::SignedDuration::from_millis(ms), slot, 3000);
    assert_eq!(wait(-500), VOX_RESERVATION_WAIT, "before the slot");
    assert_eq!(wait(1000), VOX_RESERVATION_WAIT, "ample headroom");
    assert_eq!(wait(2900), Duration::from_millis(100), "the cap is nearer");
    assert_eq!(wait(3000), Duration::ZERO);
    assert_eq!(wait(9000), Duration::ZERO, "already past the cap");
}
