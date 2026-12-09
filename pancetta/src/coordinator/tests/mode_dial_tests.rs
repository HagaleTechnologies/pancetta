//! PAN-532: standard-dial matching, the switch-to-retune hand-off and the
//! startup check.

use super::*;
use crate::message_bus::{ComponentId, MessageBus, MessageType, RigControlMessage};
use pancetta_config::OperatingMode::{Ft2, Ft4, Ft8};

const FT8_20M: u64 = 14_074_000;
const FT4_20M: u64 = 14_080_000;

#[test]
fn only_distinct_ft8_and_ft4_dials_match_within_tolerance() {
    // Exact and both 10 Hz boundaries match; 11 Hz does not.
    assert_eq!(retune_target(FT4_20M, Ft4, Ft8), Some(FT8_20M));
    assert_eq!(retune_target(FT4_20M + 10, Ft4, Ft8), Some(FT8_20M));
    assert_eq!(retune_target(FT4_20M - 10, Ft4, Ft8), Some(FT8_20M));
    assert_eq!(retune_target(FT4_20M + 11, Ft4, Ft8), None);
    assert_eq!(retune_target(FT4_20M - 11, Ft4, Ft8), None);
    // Reciprocal rule.
    assert_eq!(retune_target(FT8_20M, Ft8, Ft4), Some(FT4_20M));
    assert_eq!(retune_target(FT8_20M + 10, Ft8, Ft4), Some(FT4_20M));
    assert_eq!(retune_target(FT8_20M - 11, Ft8, Ft4), None);
    // 40m's FT4 entry has a half-kHz.
    assert_eq!(retune_target(7_047_500, Ft4, Ft8), Some(7_074_000));
    assert_eq!(retune_target(7_074_000, Ft8, Ft4), Some(7_047_500));
    // Hand-tuned, already correct, unknown and out-of-band dials.
    assert_eq!(retune_target(14_085_000, Ft4, Ft8), None);
    assert_eq!(retune_target(FT8_20M, Ft4, Ft8), None);
    assert_eq!(retune_target(0, Ft4, Ft8), None);
    assert_eq!(retune_target(12_000_000, Ft4, Ft8), None);
    // Bands without an FT4 entry (160m, 60m) never match.
    assert_eq!(retune_target(1_840_000, Ft8, Ft4), None);
    assert_eq!(standard_dial(Ft4, pancetta_core::Band::Band160m), None);
    // FT2 never inherits FT8's entry, in either direction.
    assert_eq!(standard_dial(Ft2, pancetta_core::Band::Band20m), None);
    assert_eq!(retune_target(FT8_20M, Ft8, Ft2), None);
    assert_eq!(retune_target(FT8_20M, Ft2, Ft8), None);
    assert_eq!(retune_target(FT4_20M, Ft4, Ft2), None);
    assert_eq!(retune_target(FT4_20M, Ft4, Ft4), None);
}

#[test]
fn paired_dials_agree_with_the_live_tui_band_keys() {
    // The live TUI seeds its band keys from `pancetta_tui::Config::default()`
    // (tui_relay.rs); its band keys resolve through `standard_dial`.
    let bands = pancetta_tui::Config::default().bands;
    let mut paired = 0;
    for band in &bands.bands {
        let ft8 = pancetta_tui::spot_call::standard_dial(band, "FT8").dial_hz;
        let ft4 = pancetta_tui::spot_call::standard_dial(band, "FT4");
        if ft4.fallback_note.is_some() || ft4.dial_hz == ft8 {
            // No FT4 entry: no pair, nothing to retune.
            assert_eq!(retune_target(ft8, Ft8, Ft4), None, "{}", band.name);
            continue;
        }
        paired += 1;
        assert_eq!(
            retune_target(ft4.dial_hz, Ft4, Ft8),
            Some(ft8),
            "{}: FT4 key -> FT8 key",
            band.name
        );
        assert_eq!(
            retune_target(ft8, Ft8, Ft4),
            Some(ft4.dial_hz),
            "{}: FT8 key -> FT4 key",
            band.name
        );
    }
    assert!(
        paired >= 9,
        "expected the nine paired HF/6m bands, got {paired}"
    );
}

#[test]
fn startup_mismatch_names_both_modes_and_the_band() {
    assert_eq!(
        startup_mismatch(FT4_20M, Ft8).as_deref(),
        Some("FT4 dial 14.080 MHz. FT8 uses 14.074 MHz on 20m.")
    );
    assert_eq!(
        startup_mismatch(FT8_20M, Ft4).as_deref(),
        Some("FT8 dial 14.074 MHz. FT4 uses 14.080 MHz on 20m.")
    );
    assert_eq!(
        startup_mismatch(7_074_000, Ft4).as_deref(),
        Some("FT8 dial 7.074 MHz. FT4 uses 7.0475 MHz on 40m.")
    );
    assert_eq!(startup_mismatch(FT8_20M, Ft8), None);
    assert_eq!(startup_mismatch(14_085_000, Ft8), None);
    assert_eq!(startup_mismatch(FT4_20M, Ft2), None);
    assert_eq!(format_mhz(14_080_000), "14.080");
    assert_eq!(format_mhz(7_047_500), "7.0475");
    assert_eq!(format_mhz(50_313_000), "50.313");
    assert_eq!(format_mhz(14_074_001), "14.074001");
}

#[test]
fn startup_warns_only_on_first_confirmed_real_mismatch() {
    let state = ModeDialState::default();
    // A zero read (failed or unknown) does not use up the check.
    assert_eq!(startup_check(&state, 0, Ft8), None);
    assert!(startup_check(&state, FT4_20M, Ft8).is_some());
    assert_eq!(startup_check(&state, FT4_20M, Ft8), None, "warns once");

    // A matching or hand-tuned first read uses up the check silently.
    let state = ModeDialState::default();
    assert_eq!(startup_check(&state, 14_085_000, Ft8), None);
    assert_eq!(startup_check(&state, FT4_20M, Ft8), None);

    // An operator mode switch before the first read supersedes it.
    let state = ModeDialState::default();
    assert_eq!(state.advance(), 1);
    assert_eq!(startup_check(&state, FT4_20M, Ft8), None);
}

async fn hamlib_bus() -> (
    MessageBus,
    crossbeam_channel::Receiver<crate::message_bus::ComponentMessage>,
) {
    let bus = MessageBus::new(16).unwrap();
    bus.mode_dial.set_real_cat(true);
    let (_tx, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    (bus, rx)
}

/// Validate F6: a request the bus drops (no Hamlib route) is reported to the
/// operator; a station without real CAT has nothing to request or report.
#[tokio::test]
async fn undelivered_retune_request_warns_the_operator() {
    let bus = MessageBus::new(16).unwrap();
    bus.mode_dial.set_real_cat(true);
    let generation = Some(bus.mode_dial.advance());
    assert_eq!(
        request_retune(&bus, Ft4, Ft8, generation).await.as_deref(),
        Some("Could not retune the rig for FT8. Check the dial.")
    );

    let bus = MessageBus::new(16).unwrap();
    let (_tx, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let generation = Some(bus.mode_dial.advance());
    assert_eq!(request_retune(&bus, Ft4, Ft8, generation).await, None);
    assert!(rx.try_recv().is_err(), "no CAT, no retune request");
}

#[tokio::test]
async fn refused_switch_sends_no_retune() {
    let (bus, rx) = hamlib_bus().await;
    let mut generation = None;
    let refused: Result<(), &str> =
        advancing(&bus.mode_dial, &mut generation, || Err("1 QSO(s) active"))();
    assert!(refused.is_err());
    assert_eq!(generation, None);
    assert_eq!(bus.mode_dial.current(), 0, "a refusal advances nothing");
    request_retune(&bus, Ft4, Ft8, generation).await;
    assert!(rx.try_recv().is_err(), "a refused switch sends no retune");

    // An accepted FT4 -> FT8 switch sends exactly one request.
    let mut generation = None;
    advancing(&bus.mode_dial, &mut generation, || Ok::<(), &str>(()))().unwrap();
    assert_eq!(generation, Some(1));
    request_retune(&bus, Ft4, Ft8, generation).await;
    let msg = rx.try_recv().expect("one retune request");
    assert!(matches!(
        msg.message_type,
        MessageType::RigControl(RigControlMessage::RetuneForMode {
            from: Ft4,
            to: Ft8,
            generation: 1
        })
    ));
    assert!(rx.try_recv().is_err(), "exactly one request");

    // An accepted switch into FT2 advances the generation but sends nothing.
    let mut generation = None;
    advancing(&bus.mode_dial, &mut generation, || Ok::<(), &str>(()))().unwrap();
    assert_eq!(generation, Some(2));
    request_retune(&bus, Ft4, Ft2, generation).await;
    assert!(rx.try_recv().is_err(), "no standard FT2 dial");
}

/// A fake CAT receive dial that records every write.
#[derive(Default)]
struct FakeDial {
    dial: std::sync::Mutex<u64>,
    writes: std::sync::Mutex<Vec<u64>>,
    fail_reads: std::sync::atomic::AtomicBool,
    fail_writes: bool,
    /// The rig acknowledges writes but its dial does not move.
    ignore_writes: bool,
    /// Every read after a write takes this long.
    slow_readback: Option<std::time::Duration>,
<<<<<<< HEAD
    /// Advance the paused clock before returning a post-write readback.
    advance_before_readback: Option<std::time::Duration>,
=======
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
}

impl FakeDial {
    fn at(hz: u64) -> Self {
        Self {
            dial: std::sync::Mutex::new(hz),
            ..Self::default()
        }
    }
    fn dial(&self) -> u64 {
        *self.dial.lock().unwrap()
    }
    fn writes(&self) -> Vec<u64> {
        self.writes.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl DialPort for FakeDial {
    async fn read_dial(&self) -> anyhow::Result<u64> {
        if self.fail_reads.load(std::sync::atomic::Ordering::Relaxed) {
            anyhow::bail!("read failed");
        }
<<<<<<< HEAD
        if !self.writes.lock().unwrap().is_empty() {
            if let Some(delay) = self.slow_readback {
                tokio::time::sleep(delay).await;
            }
            if let Some(delay) = self.advance_before_readback {
                tokio::time::advance(delay).await;
            }
=======
        if let Some(delay) = self.slow_readback.filter(|_| !self.writes().is_empty()) {
            tokio::time::sleep(delay).await;
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
        }
        Ok(self.dial())
    }
    async fn write_dial(&self, hz: u64) -> anyhow::Result<()> {
        self.writes.lock().unwrap().push(hz);
        if self.fail_writes {
            anyhow::bail!("RPRT -1");
        }
        if !self.ignore_writes {
            *self.dial.lock().unwrap() = hz;
        }
        Ok(())
    }
}

const FT4_TO_FT8: RetuneRequest = RetuneRequest {
    from: Ft4,
    to: Ft8,
    generation: 1,
};

#[tokio::test]
async fn eligible_retune_writes_once_and_confirms() {
    let rig = FakeDial::at(FT4_20M);
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(
        outcome,
        RetuneOutcome::Retuned {
            from_hz: FT4_20M,
            to_hz: FT8_20M
        }
    );
    assert_eq!(rig.writes(), vec![FT8_20M]);
    assert_eq!(outcome.warning(Ft8), None);

    let rig = FakeDial::at(FT8_20M);
    let back = RetuneRequest {
        from: Ft8,
        to: Ft4,
        generation: 2,
    };
    assert!(matches!(
        execute_retune(&rig, back, || true, || false, || false, |_| {}).await,
        RetuneOutcome::Retuned { to_hz: FT4_20M, .. }
    ));
    assert_eq!(rig.writes(), vec![FT4_20M]);
}

#[tokio::test]
async fn ineligible_retune_leaves_cat_dial_alone() {
    // Hand-tuned.
    let rig = FakeDial::at(14_085_000);
    assert_eq!(
        execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await,
        RetuneOutcome::NotStandard {
            dial_hz: 14_085_000
        }
    );
    // Keyed.
    let rig = FakeDial::at(FT4_20M);
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || true, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::Keyed);
    assert_eq!(
        outcome.warning(Ft8).as_deref(),
        Some("Rig is transmitting. Check the dial for FT8.")
    );
    assert!(rig.writes().is_empty());
    // Stale: a newer switch or operator change superseded the request.
    assert_eq!(
        execute_retune(&rig, FT4_TO_FT8, || false, || false, || false, |_| {}).await,
        RetuneOutcome::Stale
    );
    // Shutdown or an active QSO.
    assert_eq!(
        execute_retune(&rig, FT4_TO_FT8, || true, || false, || true, |_| {}).await,
        RetuneOutcome::Blocked
    );
    // Superseded while the read was in flight: only the first check passes.
    let checks = std::sync::atomic::AtomicU32::new(0);
    let still_current = || checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
    assert_eq!(
        execute_retune(&rig, FT4_TO_FT8, still_current, || false, || false, |_| {}).await,
        RetuneOutcome::Stale
    );
    assert!(rig.writes().is_empty(), "no ineligible request writes");
    assert_eq!(rig.dial(), FT4_20M);
}

#[tokio::test]
async fn failed_retune_does_not_queue_a_replay() {
    let warn = Some("Could not retune the rig for FT8. Check the dial.");
    // Failed read.
    let rig = FakeDial::at(FT4_20M);
    rig.fail_reads
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::ReadFailed);
    assert_eq!(outcome.warning(Ft8).as_deref(), warn);
    assert!(rig.writes().is_empty());

    // Rejected write: one attempt, no retry.
    let rig = FakeDial {
        fail_writes: true,
        ..FakeDial::at(FT4_20M)
    };
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::WriteFailed { target_hz: FT8_20M });
    assert_eq!(outcome.warning(Ft8).as_deref(), warn);
    assert_eq!(rig.writes(), vec![FT8_20M]);

    // Acknowledged, but the readback stays old through the settle interval.
    let rig = FakeDial {
        ignore_writes: true,
        ..FakeDial::at(FT4_20M)
    };
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::Unconfirmed { target_hz: FT8_20M });
    assert_eq!(outcome.warning(Ft8).as_deref(), warn);
    assert_eq!(rig.writes(), vec![FT8_20M], "the write is issued once");
    assert_eq!(rig.dial(), FT4_20M);
}

/// Validate F7: a readback that only completes after the settle interval
<<<<<<< HEAD
/// never confirms, even when it matches. This pins the outcome;
/// `executor_returns_by_the_settle_deadline_even_when_a_read_hangs` pins the
/// elapsed time.
=======
/// never confirms, even when it matches. The read is not cancelled midway.
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
#[tokio::test(start_paused = true)]
async fn readback_after_the_settle_deadline_never_confirms() {
    let rig = FakeDial {
        slow_readback: Some(std::time::Duration::from_millis(
            pancetta_core::types::band::FREQ_COMMAND_SETTLE_MS + 1_000,
        )),
        ..FakeDial::at(FT4_20M)
    };
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::Unconfirmed { target_hz: FT8_20M });
    assert_eq!(rig.writes(), vec![FT8_20M]);
}
<<<<<<< HEAD

/// PAN-546: a readback that hangs past the settle deadline is cancelled
/// there, so the executor returns within the settle window.
#[tokio::test(start_paused = true)]
async fn executor_returns_by_the_settle_deadline_even_when_a_read_hangs() {
    let settle =
        std::time::Duration::from_millis(pancetta_core::types::band::FREQ_COMMAND_SETTLE_MS);
    let rig = FakeDial {
        slow_readback: Some(std::time::Duration::from_secs(60)),
        ..FakeDial::at(FT4_20M)
    };
    let start = tokio::time::Instant::now();
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::Unconfirmed { target_hz: FT8_20M });
    assert_eq!(rig.writes(), vec![FT8_20M], "the write is issued once");
    assert!(
        start.elapsed() <= settle,
        "took {:?}, settle window {settle:?}",
        start.elapsed()
    );
}

/// The timeout can yield a ready readback after its deadline. Exercise the
/// executor's separate check before that matching readback can confirm.
#[tokio::test(start_paused = true)]
async fn readback_completing_past_the_deadline_in_one_poll_never_confirms() {
    let rig = FakeDial {
        advance_before_readback: Some(std::time::Duration::from_millis(
            pancetta_core::types::band::FREQ_COMMAND_SETTLE_MS + 1,
        )),
        ..FakeDial::at(FT4_20M)
    };
    let outcome = execute_retune(&rig, FT4_TO_FT8, || true, || false, || false, |_| {}).await;
    assert_eq!(outcome, RetuneOutcome::Unconfirmed { target_hz: FT8_20M });
    assert_eq!(rig.dial(), FT8_20M);
}
=======
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
