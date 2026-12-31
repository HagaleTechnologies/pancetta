//! PAN-644: a transmission interrupted by a host suspend is abandoned on
//! wake — unkeyed within 1 s of the wake, its unplayed audio flushed, and
//! the attempt settled as not sent. A wall-clock step alone keeps the
//! PAN-483 rule: a playing frame finishes.
//!
//! The worker runs for real (real transmitter and bus, simulated rig
//! route, acknowledged audio flush) over two synchronized injected clocks:
//! a `ManualClock` wall source ticked at real awake speed and stepped on
//! wake, and the worker's `ArmTime` clock, whose wall follows the manual
//! clock, whose monotonic reading follows real awake elapsed, and whose
//! suspend-aware reading carries the injected suspend gap. `wake(ms)`
//! advances wall and suspend-aware together while monotonic stays on awake
//! time — the Linux/macOS wake signature. The wall-step control moves the
//! wall source alone and proves the shared slot clock resynced.

use super::stopped_audio_flush_tests::{plays_count, Ev, Tap};
use super::worker_gate_tests::{worker_harness_with_clocks, Harness};
use super::*;
use crate::message_bus::{TransmitRequestItem, TxOrigin};
use pancetta_agent::arm::ArmTime;
use pancetta_core::slot::SLOT_NS;
use pancetta_core::slot_clock::ManualClock;
use pancetta_qso::TxAttemptId;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
const FRAME: &str = "CQ N0CALL FN20";
const BUNDLE_TEXTS: [&str; 2] = ["CQ N0CALL FN20", "CQ N0CALL EN27"];
/// The worker's FT8 sample rate (`start_transmitter_component_with_clock`).
const SAMPLE_RATE: u64 = 12_000;

/// The station under injected clocks (see the module doc).
struct SuspendStation {
    h: Harness,
    manual: ManualClock,
    /// Added to the suspend-aware reading only: the simulated suspend.
    suspend_ms: Arc<AtomicI64>,
    /// A clone of the worker's own slot clock: one shared detector, so a
    /// resync this handle observes is the one the worker observed.
    slot_probe: pancetta_core::SlotClock,
    ticker: tokio::task::JoinHandle<()>,
}

impl Drop for SuspendStation {
    fn drop(&mut self) {
        self.ticker.abort();
    }
}

/// Build the station with the wall source starting `before_boundary_ms`
/// before the next real slot boundary (leave room for a long PTT lead).
async fn suspend_station(cfg: pancetta_config::Config, before_boundary_ms: i64) -> SuspendStation {
    let base = ArmTime::now();
    let awake_started = Instant::now();
    let suspend_ms = Arc::new(AtomicI64::new(0));
    let boundary = pancetta_core::slot::next_slot_start_with_period(
        UtcTimestamp::now(),
        SignedDuration::ZERO,
        SLOT_NS,
    );
    let manual = ManualClock::new(boundary - SignedDuration::from_millis(before_boundary_ms));
    let arm_clock: Arc<dyn Fn() -> ArmTime + Send + Sync> = {
        let manual = manual.clone();
        let suspend_ms = suspend_ms.clone();
        let awake_started = awake_started;
        let base = base;
        Arc::new(move || {
            let awake_ms = awake_started.elapsed().as_millis() as i64;
            let suspend = suspend_ms.load(Ordering::SeqCst);
            ArmTime {
                unix_ms: manual.now().as_millisecond(),
                monotonic: base.monotonic + Duration::from_millis(awake_ms as u64),
                suspend_aware_ms: base.suspend_aware_ms + awake_ms + suspend,
            }
        })
    };
    let slot_clock = manual.slot_clock(Arc::new(AtomicI64::new(SLOT_NS)));
    let slot_probe = slot_clock.clone();
    let h = worker_harness_with_clocks(cfg, arm_clock, slot_clock).await;
    h.coordinator
        .operating_frequency_hz
        .store(14_074_000, Ordering::Release);
    let ticker_clock = manual.clone();
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ticker_clock.advance(Duration::from_millis(10));
        }
    });
    SuspendStation {
        h,
        manual,
        suspend_ms,
        slot_probe,
        ticker,
    }
}

impl SuspendStation {
    /// Simulated wake from a `suspend_ms` suspend: the wall jumps forward
    /// by the suspended time and the suspend-aware clock carries the gap,
    /// while monotonic elapsed stays on awake time.
    fn wake(&self, suspend_ms: i64) {
        self.suspend_ms.store(suspend_ms, Ordering::SeqCst);
        self.manual
            .step_wall(SignedDuration::from_millis(suspend_ms));
    }

    /// A suspend gap with no wall movement (below the slot resync
    /// threshold, as a sub-second suspend would be).
    fn inject_gap(&self, gap_ms: i64) {
        self.suspend_ms.store(gap_ms, Ordering::SeqCst);
    }

    fn stop_ticker(&self) {
        self.ticker.abort();
    }
}

async fn send_frame(h: &Harness, text: &str, qso: &str, attempt: u64) {
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: Some(pancetta_qso::TxAttemptId(attempt)),
                message_text: text.to_string(),
                frequency_offset: 1500.0,
                qso_id: Some(qso.to_string()),
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

async fn send_bundle(h: &Harness, attempts: [u64; 2]) {
    let items = BUNDLE_TEXTS
        .iter()
        .zip([1000.0, 1600.0])
        .zip(attempts)
        .map(|((text, frequency_offset), attempt)| TransmitRequestItem {
            attempt_id: Some(pancetta_qso::TxAttemptId(attempt)),
            message_text: (*text).to_string(),
            frequency_offset,
            qso_id: Some(format!("qso-{}", attempt)),
            origin: TxOrigin::Local,
            remote_client_key_id: None,
        })
        .collect();
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::MultiTransmitRequest {
                items,
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

async fn request_tune(h: &Harness, duration_secs: u32) {
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Ft8Transmitter,
            MessageType::TuneRequest {
                duration_secs,
                tone_offset_hz: 1500.0,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

fn admit_qsos(h: &Harness, qsos: &[&str]) {
    let mut active = h.coordinator.active_tx_qsos.write().unwrap();
    for qso in qsos {
        active.insert(super::super::active_tx_qso_key(qso));
    }
}

fn completions(log: &[Ev]) -> Vec<(bool, &str, Option<TxAttemptId>)> {
    log.iter()
        .filter_map(|e| match e {
            Ev::Complete {
                text,
                success,
                attempt_id,
                ..
            } => Some((*success, text.as_str(), *attempt_id)),
            _ => None,
        })
        .collect()
}

fn qso_not_sent(log: &[Ev]) -> Vec<(&str, Option<TxAttemptId>)> {
    log.iter()
        .filter_map(|e| match e {
            Ev::QsoNotSent {
                text, attempt_id, ..
            } => Some((text.as_str(), *attempt_id)),
            _ => None,
        })
        .collect()
}

fn qso_sent(log: &[Ev]) -> Vec<(&str, Option<TxAttemptId>)> {
    log.iter()
        .filter_map(|e| match e {
            Ev::QsoSent {
                text, attempt_id, ..
            } => Some((text.as_str(), *attempt_id)),
            _ => None,
        })
        .collect()
}

fn ptt_off_count(log: &[Ev]) -> usize {
    log.iter().filter(|e| matches!(e, Ev::PttOff(_))).count()
}

/// AC1: a local frame 4 s into its 12.64 s playback, suspended 60 s, is
/// unkeyed within 1 s of the wake — exactly one PTT-off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_frame_unkeys_within_one_second_of_wake() {
    let station = suspend_station(pancetta_config::Config::default(), 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    admit_qsos(h, &["qso-wake"]);
    send_frame(h, FRAME, "qso-wake", 21).await;
    assert!(
        tap.pump_until(h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the frame enters playback: {:?}",
        tap.log
    );
    assert!(
        !tap.ring.is_empty(),
        "the model ring holds the frame's samples"
    );
    tap.pump_for(h, Duration::from_secs(4)).await;
    let play = tap.plays()[0];
    let wake_at = Instant::now();
    station.wake(60_000);
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOff(id) if *id > play)))
            .await,
        "the wake unkeys the rig: {:?}",
        tap.log
    );
    assert!(
        wake_at.elapsed() < Duration::from_secs(1),
        "unkeyed {:?} after the wake, not within 1 s",
        wake_at.elapsed()
    );
    station.stop_ticker();
    assert_eq!(
        ptt_off_count(&tap.log),
        1,
        "exactly one PTT-off: {:?}",
        tap.log
    );
}

/// AC2: on the wake the worker releases PTT before issuing the flush, the
/// production relay mapping clears the pending samples in the model ring,
/// and the abandoned attempt is never replayed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_frame_discards_unplayed_audio_after_unkey() {
    let station = suspend_station(pancetta_config::Config::default(), 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    admit_qsos(h, &["qso-wake"]);
    send_frame(h, FRAME, "qso-wake", 21).await;
    assert!(
        tap.pump_until(h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the frame enters playback: {:?}",
        tap.log
    );
    let play = tap.plays()[0];
    tap.pump_for(h, Duration::from_secs(4)).await;
    station.wake(60_000);
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOff(id) if *id > play)))
            .await,
        "the wake unkeys the rig: {:?}",
        tap.log
    );
    let off = tap.ptt_off_after(play);
    assert!(
        tap.pump_until(h, Duration::from_secs(2), |l| l
            .iter()
            .any(|e| matches!(e, Ev::Flush(_))))
            .await,
        "the unkeyed frame's audio is flushed: {:?}",
        tap.log
    );
    let flushes = tap.flushes();
    assert_eq!(flushes.len(), 1, "one stop flush: {:?}", tap.log);
    assert!(
        off < flushes[0],
        "the worker releases PTT before issuing the flush: {:?}",
        tap.log
    );
    assert!(
        tap.ring.is_empty(),
        "the relay mapping cleared the pending samples ({} left)",
        tap.ring.len()
    );
    // No replay of the abandoned attempt: no further key-down or enqueue.
    tap.pump_for(h, Duration::from_millis(400)).await;
    assert_eq!(
        tap.plays().len(),
        1,
        "the abandoned attempt's audio is never re-enqueued: {:?}",
        tap.log
    );
    assert!(
        !tap.log
            .iter()
            .any(|e| matches!(e, Ev::PttOn(id) if *id > off)),
        "no second key-down from the abandoned attempt: {:?}",
        tap.log
    );
    station.stop_ticker();
}

/// AC3: after the flush acknowledgement, a suspended local frame sends a
/// failed `TransmitComplete` and a `TxFrameNotSent` for its attempt, and
/// no `TxFrameSent`. Nothing settles while the ack is pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_frame_reports_unsent_after_flush_ack() {
    let station = suspend_station(pancetta_config::Config::default(), 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, false).await;
    admit_qsos(h, &["qso-wake"]);
    send_frame(h, FRAME, "qso-wake", 21).await;
    assert!(
        tap.pump_until(h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the frame enters playback: {:?}",
        tap.log
    );
    tap.pump_for(h, Duration::from_secs(4)).await;
    station.wake(60_000);
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOff(_))))
            .await,
        "the wake unkeys the rig: {:?}",
        tap.log
    );
    assert!(
        tap.pump_until(h, Duration::from_secs(2), |l| l
            .iter()
            .any(|e| matches!(e, Ev::Flush(_))))
            .await,
        "the unkeyed frame's audio is flushed: {:?}",
        tap.log
    );
    // While the flush ack is pending, neither outcome arrives.
    tap.pump_for(h, Duration::from_millis(120)).await;
    assert!(
        completions(&tap.log).is_empty()
            && qso_not_sent(&tap.log).is_empty()
            && qso_sent(&tap.log).is_empty(),
        "no outcome while the flush ack is pending: {:?}",
        tap.log
    );
    // The output callback finally runs on wake: apply the pending flush
    // (the ring clears) and settle the ack.
    tap.settle_held_flushes();
    assert!(
        tap.ring.is_empty(),
        "the applied flush cleared the model ring"
    );
    assert!(
        tap.pump_until(h, Duration::from_secs(3), |l| !completions(l).is_empty()
            && !qso_not_sent(l).is_empty())
            .await,
        "the suspended frame settles after the ack: {:?}",
        tap.log
    );
    assert_eq!(
        completions(&tap.log),
        vec![(false, FRAME, Some(TxAttemptId(21)))],
        "one failed TransmitComplete: {:?}",
        tap.log
    );
    assert_eq!(
        qso_not_sent(&tap.log),
        vec![(FRAME, Some(TxAttemptId(21)))],
        "one TxFrameNotSent"
    );
    assert!(
        qso_sent(&tap.log).is_empty(),
        "no TxFrameSent for the abandoned attempt: {:?}",
        tap.log
    );
    station.stop_ticker();
}

/// AC4: a two-item bundle suspended mid-playback uses one unkey and one
/// successful stop flush, and settles both attempts as unsent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspended_bundle_flushes_once_and_reports_both_attempts_unsent() {
    let mut cfg = pancetta_config::Config::default();
    cfg.autonomous.max_concurrent_qsos = 2;
    let station = suspend_station(cfg, 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    admit_qsos(h, &["qso-31", "qso-32"]);
    send_bundle(h, [31, 32]).await;
    assert!(
        tap.pump_until(h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the bundle enters playback: {:?}",
        tap.log
    );
    let play = tap.plays()[0];
    tap.pump_for(h, Duration::from_secs(4)).await;
    station.wake(60_000);
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOff(id) if *id > play)))
            .await,
        "the wake unkeys the rig: {:?}",
        tap.log
    );
    let off = tap.ptt_off_after(play);
    assert!(
        tap.pump_until(h, Duration::from_secs(3), |l| {
            l.iter().any(|e| matches!(e, Ev::Flush(_)))
                && completions(l).len() == 2
                && qso_not_sent(l).len() == 2
        })
        .await,
        "the flush arrives and both attempts settle: {:?}",
        tap.log
    );
    let flushes = tap.flushes();
    assert_eq!(flushes.len(), 1, "one stop flush: {:?}", tap.log);
    assert_eq!(ptt_off_count(&tap.log), 1, "one PTT-off: {:?}", tap.log);
    assert!(off < flushes[0], "unkey before flush: {:?}", tap.log);
    let expected = [
        (BUNDLE_TEXTS[0], Some(TxAttemptId(31))),
        (BUNDLE_TEXTS[1], Some(TxAttemptId(32))),
    ];
    let failed = completions(&tap.log);
    let not_sent = qso_not_sent(&tap.log);
    for (text, attempt_id) in expected {
        assert!(failed.contains(&(false, text, attempt_id)), "{failed:?}");
        assert!(not_sent.contains(&(text, attempt_id)), "{not_sent:?}");
    }
    assert!(
        qso_sent(&tap.log).is_empty(),
        "no TxFrameSent for a suspended bundle: {:?}",
        tap.log
    );
    assert!(tap.ring.is_empty(), "the flushed bundle's samples are gone");
    station.stop_ticker();
}

/// AC5: a 2 s forward wall-clock step 4 s into a local frame, with zero
/// suspend gap, lands a real slot-clock resync and the frame still plays
/// to its natural end: one unkey, no flush, `TransmitComplete(success)`
/// and `TxFrameSent`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wall_step_mid_playback_finishes_and_reports_sent() {
    let station = suspend_station(pancetta_config::Config::default(), 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    admit_qsos(h, &["qso-wake"]);
    send_frame(h, FRAME, "qso-wake", 21).await;
    assert!(
        tap.pump_until(h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the frame enters playback: {:?}",
        tap.log
    );
    let play_seen_at = Instant::now();
    tap.pump_for(h, Duration::from_secs(4)).await;
    let resync_before = station.slot_probe.read().resync_epoch;
    // Wall only: no suspend gap (the wall-step control).
    station.manual.step_wall(SignedDuration::from_secs(2));
    let resync_after = station.slot_probe.read().resync_epoch;
    assert!(
        resync_after > resync_before,
        "the +2 s step landed a real slot-clock resync ({} → {})",
        resync_before,
        resync_after
    );
    assert!(
        tap.pump_until(h, Duration::from_secs(15), |l| !completions(l).is_empty()
            && !qso_sent(l).is_empty())
            .await,
        "the frame plays to its end: {:?}",
        tap.log
    );
    assert_eq!(
        completions(&tap.log),
        vec![(true, FRAME, Some(TxAttemptId(21)))],
        "the wall-stepped frame reports sent: {:?}",
        tap.log
    );
    assert_eq!(
        qso_sent(&tap.log),
        vec![(FRAME, Some(TxAttemptId(21)))],
        "one TxFrameSent"
    );
    assert!(
        qso_not_sent(&tap.log).is_empty(),
        "no TxFrameNotSent: {:?}",
        tap.log
    );
    assert!(
        tap.flushes().is_empty(),
        "a wall step alone flushes nothing: {:?}",
        tap.log
    );
    assert_eq!(ptt_off_count(&tap.log), 1, "one unkey at the natural end");
    // The natural end, against the actual queued sample duration.
    let duration_ms = tap.plays[0].len() as u64 * 1000 / SAMPLE_RATE;
    let elapsed = tap
        .last_ptt_off_at
        .expect("one PTT-off")
        .duration_since(play_seen_at);
    assert!(
        elapsed + Duration::from_millis(200) >= Duration::from_millis(duration_ms),
        "unkeyed {elapsed:?} after playback was observed, earlier than the {duration_ms} ms of queued audio"
    );
    assert!(
        elapsed < Duration::from_millis(duration_ms) + Duration::from_secs(3),
        "unkeyed {elapsed:?} after playback was observed, later than the queued audio"
    );
    station.stop_ticker();
}

/// AC6: with the rig keyed before audio starts (a 2 s PTT lead), a 500 ms
/// suspend gap — below the 1 s slot resync threshold, so PAN-483 lets it
/// through — stops the pending frame: PTT released, the attempt settled
/// without starting audio, and no flush (no waveform queued).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_during_ptt_lead_drops_the_frame_before_audio() {
    assert_suspend_before_audio(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_while_audio_admission_waits_drops_single_and_bundle() {
    tokio::join!(
        assert_suspend_before_audio(true, false),
        assert_suspend_before_audio(true, true),
    );
}

async fn assert_suspend_before_audio(hold_audio_route: bool, bundle: bool) {
    let mut cfg = pancetta_config::Config::default();
    cfg.station.ptt_lead_ms = 2_000;
    cfg.autonomous.max_concurrent_qsos = 2;
    let station = suspend_station(cfg, 3_000).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    if bundle {
        admit_qsos(h, &["qso-31", "qso-32"]);
        send_bundle(h, [31, 32]).await;
    } else {
        admit_qsos(h, &["qso-lead"]);
        send_frame(h, FRAME, "qso-lead", 22).await;
    }
    assert!(
        tap.pump_until(h, Duration::from_secs(40), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOn(_))))
            .await,
        "the frame keys for its lead: {:?}",
        tap.log
    );
    assert!(
        tap.plays().is_empty(),
        "no audio queued before the slot starts: {:?}",
        tap.log
    );
    let hold = if hold_audio_route {
        let hold = h.coordinator.message_bus.hold_channel_table().await;
        // Let Step 6 finish with awake clocks while Step 7 is blocked
        // acquiring the bus channel table to enqueue its audio.
        let lead_end = station.manual.now() + SignedDuration::from_millis(2_200);
        tokio::time::timeout(Duration::from_secs(5), async {
            while station.manual.now() < lead_end {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the keyed lead elapsed");
        Some(hold)
    } else {
        None
    };
    let wake_at = Instant::now();
    station.inject_gap(500);
    drop(hold);
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOff(_))))
            .await,
        "the wake releases the keyed rig: {:?}",
        tap.log
    );
    assert!(
        wake_at.elapsed() < Duration::from_secs(1),
        "unkeyed {:?} after the wake",
        wake_at.elapsed()
    );
    assert!(
        tap.plays().is_empty(),
        "the frame's audio never started: {:?}",
        tap.log
    );
    let expected: &[(&str, u64)] = if bundle {
        &[(BUNDLE_TEXTS[0], 31), (BUNDLE_TEXTS[1], 32)]
    } else {
        &[(FRAME, 22)]
    };
    assert!(
        tap.pump_until(h, Duration::from_secs(3), |l| {
            completions(l).len() == expected.len() && qso_not_sent(l).len() == expected.len()
        })
        .await,
        "the suspended lead settles every attempt: {:?}",
        tap.log
    );
    for &(text, attempt) in expected {
        let attempt_id = Some(TxAttemptId(attempt));
        assert!(completions(&tap.log).contains(&(false, text, attempt_id)));
        assert!(qso_not_sent(&tap.log).contains(&(text, attempt_id)));
    }
    assert!(
        tap.flushes().is_empty(),
        "nothing was queued, so no flush: {:?}",
        tap.log
    );
    assert_eq!(ptt_off_count(&tap.log), 1);
    station.stop_ticker();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tune_suspended_while_audio_admission_waits_never_queues_tone() {
    let station = suspend_station(pancetta_config::Config::default(), 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    let probe = &h.coordinator.key_down_probe;
    probe.armed.store(true, Ordering::Release);
    request_tune(h, 12).await;
    tokio::time::timeout(Duration::from_secs(5), probe.reached.notified())
        .await
        .expect("tune reached key-down");
    let hold = h.coordinator.message_bus.hold_channel_table().await;
    probe.release.notify_one();
    assert!(
        tap.pump_until(h, Duration::from_secs(1), |l| {
            l.iter().any(|e| matches!(e, Ev::PttOn(_)))
        })
        .await,
        "tune keyed: {:?}",
        tap.log
    );

    // Let the keyed worker reach the locked audio route before wake.
    tokio::time::sleep(Duration::from_millis(100)).await;
    station.wake(60_000);
    drop(hold);
    assert!(
        tap.pump_until(h, Duration::from_secs(1), |l| ptt_off_count(l) == 1)
            .await
    );
    assert!(
        tap.plays().is_empty(),
        "no tone admitted after wake: {:?}",
        tap.log
    );
    assert!(tap.flushes().is_empty(), "no tone to flush: {:?}", tap.log);
}

/// AC9: a 12 s tune suspended 1 s into its tone unkeys within 1 s of the
/// wake, and the model ring clears after the unkey. No frame outcome
/// exists for a tone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspended_tune_unkeys_and_flushes() {
    let station = suspend_station(pancetta_config::Config::default(), 1_200).await;
    let h = &station.h;
    let mut tap = Tap::new(h, true).await;
    request_tune(h, 12).await;
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| plays_count(l) == 1)
            .await,
        "the tune tone is queued: {:?}",
        tap.log
    );
    let tone = tap.plays()[0];
    assert!(!tap.ring.is_empty(), "the tone is in the model ring");
    tap.pump_for(h, Duration::from_secs(1)).await;
    let wake_at = Instant::now();
    station.wake(60_000);
    assert!(
        tap.pump_until(h, Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, Ev::PttOff(id) if *id > tone)))
            .await,
        "the wake unkeys the tune: {:?}",
        tap.log
    );
    assert!(
        wake_at.elapsed() < Duration::from_secs(1),
        "unkeyed {:?} after the wake",
        wake_at.elapsed()
    );
    let off = tap.ptt_off_after(tone);
    assert!(
        tap.pump_until(h, Duration::from_secs(2), |l| {
            l.iter().any(|e| matches!(e, Ev::Flush(_)))
        })
        .await,
        "the unkeyed tune is flushed: {:?}",
        tap.log
    );
    let flushes = tap.flushes();
    assert_eq!(flushes.len(), 1, "one stop flush: {:?}", tap.log);
    assert!(off < flushes[0], "unkey before flush: {:?}", tap.log);
    assert!(
        tap.ring.is_empty(),
        "the tone's samples are flushed after the unkey"
    );
    assert!(
        completions(&tap.log).is_empty() && qso_not_sent(&tap.log).is_empty(),
        "a tone emits no frame outcome: {:?}",
        tap.log
    );
    station.stop_ticker();
}
