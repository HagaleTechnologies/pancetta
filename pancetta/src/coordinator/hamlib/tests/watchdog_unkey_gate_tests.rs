//! PAN-634: the PTT safety watchdog's acknowledged forced-off clears the
//! keyed reservation (bit 1 of `gain_tx_gate`), and only that bit, as the
//! command loop's acknowledged PTT-off does. End to end through the real
//! `start_hamlib_component` command loop and watchdog, with the PAN-272
//! mock-rig fixture.

use super::pan272_ptt_off_watchdog_tests::{
    mock_rig, ptt, rig_reports, start, start_with, start_with_config, GatedOffRig,
};
use super::*;
use crate::coordinator::band_hop::{execute_band_hop, BandHopCtx, BandHopOutcome};
use crate::coordinator::spot_call::rig_is_keyed;
use crate::message_bus::SendIfOutcome;
use pancetta_core::Band;
use pancetta_hamlib::{PttState, RigControl, Vfo};
use std::sync::atomic::{AtomicBool, AtomicU64};

type Coordinator = super::super::ApplicationCoordinator;

const FROM_HZ: u64 = 14_074_000;
const TO_HZ: u64 = 21_074_000;
const KEYED_WAITING: &str = "Band hop 20m -> 15m waiting: rig is keyed";

fn gate(c: &Coordinator) -> u64 {
    c.message_bus.gain_tx_gate.load(Ordering::Acquire)
}

fn keyed(c: &Coordinator) -> bool {
    rig_is_keyed(&c.ptt_active, &c.message_bus)
}

/// Polls `keyed(c)` until it reads false, for at most `within`. The watchdog
/// clears the gate after `set_ptt(Off)` returns, so the mock can read Off a
/// moment before the clear.
async fn keyed_clears_within(c: &Coordinator, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if !keyed(c) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Polls the gate until bit 1 reads clear, for at most `within`.
async fn bit1_clears_within(c: &Coordinator, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if gate(c) & 2 == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A band hop context on the coordinator's own bus, keyed flag and
/// `ptt_sync_gate`, with the dial on 20 m.
fn hop_ctx(c: &Coordinator) -> BandHopCtx {
    BandHopCtx {
        bus: c.message_bus.clone(),
        operating_frequency_hz: Arc::new(AtomicU64::new(FROM_HZ)),
        last_freq_command: Arc::new(std::sync::Mutex::new(None)),
        split_tx_hz: Arc::new(AtomicU64::new(0)),
        display_feed_enabled: Arc::new(AtomicBool::new(false)),
        ptt_active: c.ptt_active.clone(),
        ptt_sync_gate: c.ptt_sync_gate.clone(),
        qso_transition_gate: Arc::new(tokio::sync::Mutex::new(())),
        active_is_ft4: false,
        fox_mode: Arc::new(AtomicBool::new(false)),
    }
}

/// An autonomous needed-activity hop, 20 m -> 15 m.
fn hop_reason() -> pancetta_qso::BandHopReason {
    pancetta_qso::BandHopReason::NeededActivity {
        from: Some(Band::Band20m),
        to: Band::Band15m,
        to_needed: 2,
        to_atno: 0,
        from_needed: 0,
        idle_mins: 10,
        grey_line: None,
    }
}

/// Scenarios 1 and 3: a manual key-down holds the hop back while the rig is
/// keyed; once the 14 s watchdog forces it off and the rig acknowledges, the
/// hop proceeds. Real time: the watchdog tracker is a `std::time::Instant`.
#[tokio::test]
async fn pan634_watchdog_forced_off_of_manual_key_down_frees_band_hop() {
    let s = start().await;
    let c = &s.coordinator;
    let ctx = hop_ctx(c);
    let reason = hop_reason();

    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(
        rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await,
        "the manual key-down must reach the rig"
    );
    assert!(
        keyed(c),
        "a keyed rig must read as keyed (gate={})",
        gate(c)
    );
    assert_eq!(
        execute_band_hop(&ctx, TO_HZ, &reason, None).await,
        BandHopOutcome::Waiting(KEYED_WAITING.to_string()),
        "the hop must wait while the rig is genuinely keyed"
    );
    assert_eq!(ctx.operating_frequency_hz.load(Ordering::Acquire), FROM_HZ);

    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_secs(25)).await,
        "the 14 s PTT safety watchdog must force the manual key-down off"
    );
    assert!(
        keyed_clears_within(c, Duration::from_secs(1)).await,
        "rig_is_keyed must be false after the watchdog's acknowledged forced-off (gate={})",
        gate(c)
    );
    assert_eq!(gate(c) & 2, 0, "the keyed reservation must be released");

    assert_eq!(
        execute_band_hop(&ctx, TO_HZ, &reason, None).await,
        BandHopOutcome::Moved {
            previous_hz: FROM_HZ,
            dial_hz: TO_HZ,
        },
        "the hop must proceed once the watchdog has forced the rig back to receive"
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

/// Scenario 2: a PTT-off the rig rejected, then the watchdog's retry
/// succeeds. `remote_qsy_refusal` refuses with "the rig is transmitting"
/// exactly when `rig_is_keyed` is true, so a remote `setFrequency` is no
/// longer refused for that reason.
#[tokio::test]
async fn pan634_watchdog_retry_of_rejected_unkey_clears_keyed() {
    let s = start().await;
    let c = &s.coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);
    let keyed_at = Instant::now();

    s.rig.disconnect().await.unwrap();
    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        keyed(c),
        "an unacknowledged PTT-off must keep the reservation (gate={})",
        gate(c)
    );

    s.rig.connect().await.unwrap();
    assert!(
        rig_reports(&s.rig, PttState::Off, Duration::from_millis(1500)).await,
        "the watchdog must retry the unkey within one tick of the link returning"
    );
    assert!(
        keyed_at.elapsed() < Duration::from_secs(14),
        "the 14 s ceiling cannot explain that unkey"
    );
    assert!(
        keyed_clears_within(c, Duration::from_secs(1)).await,
        "rig_is_keyed must be false after the watchdog's acknowledged retry (gate={})",
        gate(c)
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

/// The watchdog clears bit 1 only: the receive-gain bit (0) survives.
#[tokio::test]
async fn pan634_watchdog_clear_keeps_gain_bit() {
    let s = start().await;
    let c = &s.coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    s.rig.disconnect().await.unwrap();
    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(gate(c), 2, "only the keyed reservation is set");
    c.message_bus.gain_tx_gate.fetch_add(1, Ordering::AcqRel);

    s.rig.connect().await.unwrap();
    assert!(rig_reports(&s.rig, PttState::Off, Duration::from_millis(1500)).await);
    assert!(
        bit1_clears_within(c, Duration::from_secs(1)).await,
        "the watchdog's acknowledged retry must clear bit 1 (gate={})",
        gate(c)
    );
    assert_eq!(gate(c), 1, "only bit 1 may be cleared");
    assert!(!keyed(c), "a receive-gain transition is not a key-down");
    c.shutdown_signal.store(true, Ordering::Release);
}

/// PAN-635 (PR #895 review): a key-down still mid-enqueue (bits 2+) may have
/// set bit 1 without having bumped the epoch yet, so the watchdog leaves the
/// whole gate alone. The next acknowledged PTT-off from the bus releases it.
#[tokio::test]
async fn pan634_watchdog_clear_stands_down_for_a_mid_enqueue_key_down() {
    let s = start().await;
    let c = &s.coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

    s.rig.disconnect().await.unwrap();
    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(gate(c), 2, "only the keyed reservation is set");
    c.message_bus.gain_tx_gate.fetch_add(4, Ordering::AcqRel);

    s.rig.connect().await.unwrap();
    assert!(rig_reports(&s.rig, PttState::Off, Duration::from_millis(1500)).await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        gate(c),
        6,
        "a mid-enqueue key-down keeps bit 1 and its count"
    );
    assert!(keyed(c));

    c.message_bus.gain_tx_gate.fetch_sub(4, Ordering::AcqRel);
    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    assert!(
        keyed_clears_within(c, Duration::from_secs(3)).await,
        "an acknowledged bus PTT-off releases the reservation (gate={})",
        gate(c)
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

/// A manual key-down enqueued while the watchdog's retry is in flight keeps
/// its reservation: the command loop admits it after the watchdog releases
/// the tracker lock and re-asserts bit 1.
#[tokio::test]
async fn pan634_key_down_racing_watchdog_retry_keeps_its_reservation() {
    let inner = mock_rig();
    let rig = Arc::new(GatedOffRig {
        inner: inner.clone(),
        hold_next_off: AtomicBool::new(false),
        off_held: tokio::sync::Notify::new(),
        release_off: tokio::sync::Notify::new(),
    });
    let coordinator = start_with(rig.clone()).await;
    let c = &coordinator;
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    assert!(rig_reports(&inner, PttState::On, Duration::from_secs(3)).await);

    inner.disconnect().await.unwrap();
    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(keyed(c));

    // Hold the watchdog's next retry in flight, then restore the link.
    rig.hold_next_off.store(true, Ordering::SeqCst);
    inner.connect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), rig.off_held.notified())
        .await
        .expect("the watchdog must retry the failed unkey");

    // A manual key-down lands while that retry is in flight.
    assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
    tokio::time::sleep(Duration::from_millis(300)).await;
    rig.release_off.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        rig_reports(&inner, PttState::On, Duration::from_secs(2)).await,
        "the racing key-down must reach the rig after the retry"
    );
    assert!(
        keyed(c),
        "the racing key-down must keep its reservation (gate={})",
        gate(c)
    );
    assert_eq!(inner.get_ptt(Vfo::Current).await.unwrap(), PttState::On);

    assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
    assert!(rig_reports(&inner, PttState::Off, Duration::from_secs(3)).await);
    assert!(
        keyed_clears_within(c, Duration::from_secs(1)).await,
        "an acknowledged bus PTT-off releases the reservation (gate={})",
        gate(c)
    );
    c.shutdown_signal.store(true, Ordering::Release);
}

/// PAN-618: under VOX the waveform keys the radio, so the watchdog's forced
/// unkey must also cut playback. It advances the output generation (the
/// output callback then discards the queued samples) and keeps the
/// audio-keyed bit, with no TX worker running.
#[tokio::test]
async fn pan618_watchdog_forced_off_cuts_vox_audio() {
    let mut config = pancetta_config::Config::default();
    config.rig.ptt.method = pancetta_config::rig::PttMethod::Vox;
    let c = start_with_config(mock_rig(), config).await;
    assert_eq!(ptt(&c, true), SendIfOutcome::Enqueued);
    let keyed_by = Instant::now() + Duration::from_secs(3);
    while !keyed(&c) && Instant::now() < keyed_by {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(keyed(&c), "the reservation must be held");
    let before = c.vox_halt_generation.load(Ordering::Acquire);
    assert_eq!(before & 1, 1, "VOX playback must be audio-keyed");

    assert!(
        keyed_clears_within(&c, Duration::from_secs(25)).await,
        "the 14 s watchdog must force the reservation off"
    );
    assert_eq!(
        c.vox_halt_generation.load(Ordering::Acquire),
        before + 2,
        "the forced unkey must cut VOX playback"
    );
    c.shutdown_signal.store(true, Ordering::Release);
}
