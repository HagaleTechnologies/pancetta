use anyhow::Result;
use pancetta_core::time::UtcTimestamp;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tokio::time::interval;
use tracing::{debug, error, info, span, warn, Level};

const RIGCTLD_STDERR_MAX_LINE_BYTES: usize = 8 * 1024;

/// Drain continuously, retaining only a bounded prefix even without newlines.
/// The file logger uses a nonblocking writer; no queue backpressure is added here.
fn drain_child_stderr_to_warn(mut stderr: impl std::io::Read + Send + 'static) {
    fn emit(bytes: &[u8], overflow: usize) {
        let bytes = if overflow == 0 {
            bytes.strip_suffix(b"\r").unwrap_or(bytes)
        } else {
            bytes
        };
        if bytes.is_empty() && overflow == 0 {
            return;
        }
        let line = String::from_utf8_lossy(bytes);
        if overflow == 0 {
            warn!(target: "rigctld", "{line}");
        } else {
            warn!(target: "rigctld", "{line} [+{overflow} bytes]");
        }
    }

    let mut chunk = [0u8; 4096];
    let mut line = Vec::with_capacity(RIGCTLD_STDERR_MAX_LINE_BYTES);
    let mut overflow = 0usize;
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) => {
                emit(&line, overflow);
                return;
            }
            Ok(count) => {
                for &byte in &chunk[..count] {
                    if byte == b'\n' {
                        emit(&line, overflow);
                        line.clear();
                        overflow = 0;
                    } else if line.len() < RIGCTLD_STDERR_MAX_LINE_BYTES {
                        line.push(byte);
                    } else {
                        overflow = overflow.saturating_add(1);
                    }
                }
            }
            Err(error) => {
                warn!(target: "rigctld", "stderr read failed: {error}");
                return;
            }
        }
    }
}

// Serialize tests that replace the process-wide external-rigctld address.
#[cfg(test)]
static RIGCTLD_TEST_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// The command owner alone executes gain transactions. In particular, polling
// and the watchdog may unkey, but never issue an attenuator setter.
#[derive(Default)]
struct ReceiveOverloadRuntime {
    policy: super::receive_overload::OverloadPolicy,
    sweep_configured: bool,
    generation: Option<u64>,
    steps: Option<Vec<i32>>,
    discovery: Option<tokio::task::JoinHandle<Result<Vec<i32>>>>,
    stopped: bool,
    last_boundary: Option<i64>,
    failed_generation: Option<u64>,
    recovery_after: Option<Instant>,
}

impl Drop for ReceiveOverloadRuntime {
    fn drop(&mut self) {
        if let Some(discovery) = self.discovery.take() {
            discovery.abort();
        }
    }
}

async fn overload_notice(bus: &crate::message_bus::MessageBus, warning: bool, text: String) {
    let level = if warning {
        warn!(target: "rig.rx_overload", "{text}");
        pancetta_core::DiagnosticLevel::Warn
    } else {
        info!(target: "rig.rx_overload", "{text}");
        pancetta_core::DiagnosticLevel::Info
    };
    super::tx::emit_diagnostic_full(
        bus,
        crate::message_bus::ComponentId::Hamlib,
        "rig.rx_overload",
        level,
        text,
        None,
        None,
    )
    .await;
}

/// Front-panel MOX or another CAT client can key the rig without a Pancetta
/// command. The poll loop calls this while the overload guard is receiving; a
/// failed read records nothing, so window_validity rejects the gap.
async fn observe_hardware_ptt(
    rig: &dyn pancetta_hamlib::RigControl,
    safety: &super::receive_overload::GainSafety,
) -> Result<()> {
    let asked_ms = UtcTimestamp::now().as_millisecond();
    if rig.get_ptt(pancetta_hamlib::Vfo::Current).await? == pancetta_hamlib::PttState::Off {
        safety.observed_ptt_off(asked_ms);
    } else {
        safety.observed_ptt_on(UtcTimestamp::now().as_millisecond());
    }
    Ok(())
}

impl ReceiveOverloadRuntime {
    #[allow(clippy::too_many_arguments)]
    async fn tick(
        &mut self,
        rig: &Arc<dyn pancetta_hamlib::RigControl + Send + Sync>,
        bus: &crate::message_bus::MessageBus,
        measurements: &crossbeam_channel::Receiver<super::receive_overload::Measurement>,
        connection: &std::sync::atomic::AtomicU64,
        capture_epoch: &std::sync::atomic::AtomicU64,
        dial: &std::sync::atomic::AtomicU64,
        mode: &std::sync::atomic::AtomicU8,
        ptt_active: &std::sync::atomic::AtomicBool,
        gate: &tokio::sync::Mutex<()>,
        in_flight: &std::sync::atomic::AtomicU32,
        tx_policy: &std::sync::atomic::AtomicU8,
        configured_parity: pancetta_config::station::TxSelfParity,
        lead_ms: i64,
        shutdown: &std::sync::atomic::AtomicBool,
    ) {
        use super::receive_overload::{Identity, StepOutcome};
        // The sweep owns gain from setup through restoration and then ends the
        // session. Do not count windows across its different candidate gains.
        if self.sweep_configured {
            self.policy.reset();
            measurements.try_iter().for_each(drop);
            return;
        }
        let generation = rig.connection_generation();
        connection.store(generation, Ordering::Release);
        // Failed/aborted gain transactions remain inhibited until the rig owner
        // has confirmed fresh stable state on a new connection.
        if bus.receive_gain.blocked()
            && !bus.receive_gain.gain_reserved()
            && self
                .recovery_after
                .is_none_or(|next| Instant::now() >= next)
        {
            self.recovery_after = Some(Instant::now() + Duration::from_millis(500));
            if rig.get_ptt(pancetta_hamlib::Vfo::Current).await.ok()
                == Some(pancetta_hamlib::PttState::Off)
            {
                if let (Ok(a), Ok(b)) = (rig.get_attenuator().await, rig.get_attenuator().await) {
                    if a == b {
                        bus.receive_gain
                            .recover_gain(UtcTimestamp::now().as_millisecond());
                    }
                }
            }
            self.stopped = self.failed_generation == Some(generation);
            self.policy.reset();
        }
        // Only recovery of an existing failure runs outside FT8: measurement,
        // discovery and ATT changes are FT8-only.
        if mode.load(Ordering::Acquire) != pancetta_config::OperatingMode::Ft8.as_u8() {
            self.policy.reset();
            measurements.try_iter().for_each(drop);
            return;
        }
        if !bus.receive_gain.receiving()
            && !bus.receive_gain.blocked()
            && !ptt_active.load(Ordering::Acquire)
            && self
                .recovery_after
                .is_none_or(|next| Instant::now() >= next)
        {
            self.recovery_after = Some(Instant::now() + Duration::from_millis(500));
            let reserved = gate.try_lock().is_ok_and(|_guard| {
                !ptt_active.load(Ordering::Acquire)
                    && bus.gain_tx_intents.load(Ordering::Acquire) == 0
                    && bus.receive_gain.reserve_recovery()
            });
            if reserved {
                // Unknown startup/reconnect state cannot count as receive.
                // Confirm Off and acknowledge an unkey once, rather than
                // touching every ordinary receive capture with a timestamp.
                let confirmation = tokio::time::timeout(Duration::from_millis(500), async {
                    let off = rig.get_ptt(pancetta_hamlib::Vfo::Current).await?
                        == pancetta_hamlib::PttState::Off;
                    if off {
                        rig.set_ptt(
                            pancetta_hamlib::Vfo::Current,
                            pancetta_hamlib::PttState::Off,
                        )
                        .await?;
                    }
                    anyhow::Ok(off)
                })
                .await;
                if confirmation.is_err() {
                    let _ = rig.disconnect().await;
                }
                bus.receive_gain.end_recovery(
                    matches!(confirmation, Ok(Ok(true)))
                        .then(|| UtcTimestamp::now().as_millisecond()),
                );
            }
        }
        if self.generation != Some(generation) {
            // Never delay queued key-off behind a capability probe while keyed.
            if ptt_active.load(Ordering::Acquire)
                || (!bus.receive_gain.receiving() && !bus.receive_gain.blocked())
            {
                return;
            }
            self.generation = Some(generation);
            self.policy.reset();
            self.steps = None;
            self.stopped = false;
            if let Some(discovery) = self.discovery.take() {
                discovery.abort();
            }
            // The backend probes on a separate socket. Never await its network
            // work in the ready command owner, including after reconnection.
            let rig = rig.clone();
            self.discovery = Some(tokio::spawn(async move {
                rig.supported_attenuator_steps().await
            }));
            // Let an immediately available result complete without delaying CAT.
            tokio::task::yield_now().await;
        }
        if self
            .discovery
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            match self.discovery.take().expect("finished discovery").await {
                Ok(Ok(steps)) => self.steps = Some(steps),
                _ => overload_notice(bus, true, "Receive overload guard unavailable: supported attenuator steps could not be read; no automatic attenuation will be applied.".into()).await,
            }
        }
        let now = UtcTimestamp::now().as_millisecond();
        for measurement in measurements.try_iter() {
            if measurement.slot >= now.div_euclid(15000) - 1 {
                self.policy.observe(measurement);
            } else {
                self.policy.reset();
            }
        }
        let Some(pending) = self.policy.pending() else {
            return;
        };
        let identity = Identity {
            dial_hz: dial.load(Ordering::Acquire),
            connection_generation: generation,
            gain_epoch: bus.receive_gain.epoch(),
            capture_epoch: capture_epoch.load(Ordering::Acquire),
        };
        if pending.identity != identity
            || shutdown.load(Ordering::Acquire)
            || mode.load(Ordering::Acquire) != pancetta_config::OperatingMode::Ft8.as_u8()
            || pancetta_core::Band::from_frequency(identity.dial_hz).is_none()
        {
            self.policy.reset();
            return;
        }
        if self.stopped {
            return;
        }
        let Some(steps) = self.steps.as_ref() else {
            return;
        };
        let Some((slot, _)) = super::receive_overload::boundary_opportunity(now, lead_ms) else {
            return;
        };
        if self.last_boundary == Some(slot) {
            return;
        }
        self.last_boundary = Some(slot);
        let tx_enabled = pancetta_core::TxPolicy::from_u8(tx_policy.load(Ordering::Acquire))
            != pancetta_core::TxPolicy::Disabled;
        let tx_slot = match configured_parity {
            pancetta_config::station::TxSelfParity::Even => slot.rem_euclid(2) == 0,
            pancetta_config::station::TxSelfParity::Odd => slot.rem_euclid(2) == 1,
            pancetta_config::station::TxSelfParity::Auto => false,
        };
        let reserved = {
            let Ok(_guard) = gate.try_lock() else {
                return;
            };
            !ptt_active.load(Ordering::Acquire)
                && !(tx_enabled && tx_slot)
                && in_flight.load(Ordering::Acquire) == 0
                && bus.gain_tx_intents.load(Ordering::Acquire) == 0
                && bus.receive_gain.reserve()
        };
        if !reserved {
            return;
        }
        let remaining = slot * 15000 - 250 - UtcTimestamp::now().as_millisecond();
        if remaining <= 0 {
            bus.receive_gain.cancel_gain();
            return;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(remaining as u64);
        let outcome = super::receive_overload::execute_step(
            rig.as_ref(),
            &bus.receive_gain,
            steps,
            deadline,
            || {
                !shutdown.load(Ordering::Acquire)
                    && dial.load(Ordering::Acquire) == identity.dial_hz
                    && capture_epoch.load(Ordering::Acquire) == identity.capture_epoch
                    && rig.connection_generation() == generation
                    && mode.load(Ordering::Acquire) == pancetta_config::OperatingMode::Ft8.as_u8()
                    && in_flight.load(Ordering::Acquire) == 0
            },
        )
        .await;
        let band = pancetta_core::Band::from_frequency(identity.dial_hz).expect("validated band");
        match outcome {
            Ok(StepOutcome::Increased { old, new }) => {
                self.policy.applied();
                overload_notice(bus, false, format!("Receive overload on {band}: peak {:.1} dBFS; attenuator increased from {old} dB to {new} dB.", pending.peak_dbfs)).await;
            }
            Ok(StepOutcome::Maximum { current }) => {
                if self.policy.at_maximum() {
                    overload_notice(bus, true, format!("Receive overload on {band}: peak {:.1} dBFS; attenuator is already at its maximum of {current} dB.", pending.peak_dbfs)).await;
                }
            }
            Ok(StepOutcome::Deferred) => {}
            Err(error) => {
                self.failed_generation = Some(generation);
                self.stopped = true;
                self.policy.reset();
                warn!(target: "rig.rx_overload", %error, "ATT transaction failed");
                overload_notice(bus, true, format!("Receive overload guard stopped on {band}: attenuator command failed; rig gain must be checked before automatic changes resume.")).await;
            }
        }
    }
}

/// Maximum time to wait for the rig's initial connect + frequency read before
/// proceeding with startup.  A QSO takes ≥ 15 s (one FT8 slot) to complete,
/// so anything under that is safe.  If the rig misses this window the poll
/// loop (every 500 ms) will catch up; only the very first seconds of operation
/// may stamp the wrong band.
const RIG_INITIAL_READ_TIMEOUT: Duration = Duration::from_secs(8);

/// PAN-541: how long, after the 2 s settle, startup keeps probing a freshly
/// spawned managed rigctld for `cm108`, `serial_dtr` or RTS on the CAT port.
/// rigctld binds its port only after `rig_open()` returns, which can take
/// longer than the settle. The budget covers one fully retried slow-rig open.
/// After a prompt teardown, a PAN-59 live switch that waits out the whole
/// budget still answers inside the rig picker's 20 s timer. A slow teardown
/// plus a late bind can pass it, and the picker then reports a timeout while
/// the switch finishes and reports its own outcome.
const MANAGED_RIGCTLD_BIND_WAIT: Duration = Duration::from_secs(8);

/// PAN-541: the longest single connect attempt that starts inside
/// [`MANAGED_RIGCTLD_BIND_WAIT`]; such an attempt also ends by the deadline,
/// so a hanging non-loopback host cannot overrun the budget. The last probe,
/// at the deadline, uses [`MANAGED_RIGCTLD_FINAL_CONNECT_TIMEOUT`] instead.
const MANAGED_RIGCTLD_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// PAN-541: the longest pause between failed probes of a managed rigctld.
const MANAGED_RIGCTLD_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// PAN-541: the connect timeout of the last probe, which starts at the
/// [`MANAGED_RIGCTLD_BIND_WAIT`] deadline so a listener that came up during
/// the final pause is still found. The whole wait ends at most this long
/// after the deadline.
const MANAGED_RIGCTLD_FINAL_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);

/// PAN-541: what the bounded probe of a freshly spawned managed rigctld found.
pub(super) enum ManagedRigctldBind {
    /// A socket opened at the endpoint. Startup holds it through the
    /// endpoint, PTT-argument and liveness checks, then drops it; the client
    /// dials its own connections (PAN-540).
    Listening(tokio::net::TcpStream),
    /// The child was still alive when the wait of this length ran out.
    NotListening(Duration),
    /// The child exited (its handle is cleared) or its state could not be
    /// read (its handle stays for teardown). Neither authorizes PTT.
    Gone,
}

/// PAN-19 HIGH follow-up (round 3, Codex P1): maximum ADDITIONAL time to
/// wait -- on top of whatever `RIG_INITIAL_READ_TIMEOUT` above already
/// spent -- for the Hamlib task's message loop to confirm it has actually
/// started consuming commands, before `start_hamlib_component` returns.
///
/// `TxInhibitGuard` (health.rs) releases the moment `restart_component`'s
/// await -- which bottoms out in this function returning -- completes.
/// Since the HIGH fix above made `children_tx` fire BEFORE the connect/
/// PTT-off/frequency-read sequence (correctly, to stop a slow rig from
/// bailing startup), "children published" no longer implies "the message
/// loop exists to consume a `SetPtt` command" -- that sequence still
/// budgets ~11s worst case (5s connect + 3s PTT-off retry + 3s
/// frequency-read retry). Without this wait, TX could be un-inhibited up
/// to that ~11s BEFORE a queued PTT-on command can actually be consumed,
/// leaving it stuck unprocessed while TX starts keying audio.
///
/// This is independent of, and stacks after, `RIG_INITIAL_READ_TIMEOUT`
/// (both wait on the same underlying "connect/ptt/freq sequence finished"
/// moment, signaled by two separate oneshots fired together -- see
/// `loop_ready_tx`/`initial_read_tx` -- so in the common case this second
/// wait resolves instantly once the first one already did). 15s gives a
/// combined worst-case budget of up to 23s, comfortably past the
/// documented ~11s, before conceding.
///
/// Mirrors `RIG_INITIAL_READ_TIMEOUT`'s fail-safe shape: on timeout, log
/// and continue -- this must NEVER bail/fail the restart (that would
/// reintroduce the exact regression the HIGH fix closed: a slow rig must
/// never hard-fail startup). Being LATE to un-inhibit is safe (TX stays
/// inhibited a few seconds longer than ideal); being EARLY is not (TX
/// could un-mute with a queued PTT-on command still unprocessed) -- this
/// fails safe in the correct direction.
const HAMLIB_LOOP_READY_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct HamlibChildren {
    pub(crate) poll: tokio::task::AbortHandle,
    pub(crate) watchdog: tokio::task::AbortHandle,
}

/// How the wait for the Hamlib message loop's readiness signal
/// (`loop_ready_rx`, wrapped in a `tokio::time::timeout`) resolved.
///
/// PAN-19 round-5 review (Codex P1): a oneshot `Receiver<()>`'s `.await`
/// output is `Result<(), RecvError>`, so wrapped in `timeout()` the full
/// type is `Result<Result<(), RecvError>, Elapsed>`. An earlier version of
/// this fix matched a bare `Ok(_)` on the OUTER `Result` as "ready" --
/// which also matches `Ok(Err(RecvError))` (the timeout did NOT elapse,
/// but the sender was dropped WITHOUT sending -- e.g. the spawned Hamlib
/// task panicked or was cancelled after publishing its child handles but
/// before reaching the message loop). Extracted as a small, pure,
/// directly-testable classification so the three outcomes can't be
/// conflated again: only `Ready` is genuine readiness; `SenderDropped` and
/// `TimedOut` are both non-ready, but are NOT interchangeable --
/// `start_hamlib_component` treats a dropped sender as a hard failure
/// (bail; the generation is provably dead) and a timeout as a soft one
/// (log and proceed; the generation may just be slow).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopReadyOutcome {
    /// The message loop confirmed it's actually consuming commands.
    Ready,
    /// The sender was dropped without sending -- the task is gone
    /// (panicked/cancelled) and will never reach its message loop.
    SenderDropped,
    /// Neither happened within the bounded wait; genuinely unknown.
    TimedOut,
}

pub(crate) fn classify_loop_ready(
    result: Result<Result<(), tokio::sync::oneshot::error::RecvError>, tokio::time::error::Elapsed>,
) -> LoopReadyOutcome {
    match result {
        Ok(Ok(())) => LoopReadyOutcome::Ready,
        Ok(Err(_)) => LoopReadyOutcome::SenderDropped,
        Err(_) => LoopReadyOutcome::TimedOut,
    }
}

#[cfg(test)]
mod classify_loop_ready_tests {
    use super::*;

    #[tokio::test]
    async fn ready_when_the_signal_is_genuinely_received() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let _ = tx.send(());
        let result = tokio::time::timeout(Duration::from_millis(50), rx).await;
        assert_eq!(classify_loop_ready(result), LoopReadyOutcome::Ready);
    }

    /// PAN-19 round-5 review (Codex P1): the exact bug this guards
    /// against -- a dropped sender (the spawned Hamlib task panicked or
    /// was cancelled before it could signal ready) must NOT be classified
    /// as `Ready`. This is the discriminator `start_hamlib_component`'s
    /// match now relies on to bail (keeping TX inhibited) instead of
    /// reporting a dead generation as ready to un-inhibit TX.
    #[tokio::test]
    async fn sender_dropped_is_not_confused_with_ready() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        drop(tx);
        let result = tokio::time::timeout(Duration::from_millis(50), rx).await;
        assert_eq!(
            classify_loop_ready(result),
            LoopReadyOutcome::SenderDropped,
            "a dropped sender must be classified as SenderDropped, distinct from Ready"
        );
    }

    /// The flip side: a genuine timeout (sender alive, never sent) must
    /// classify separately from a dropped sender -- `start_hamlib_component`
    /// treats the two very differently (bail vs. soft log-and-continue).
    #[tokio::test]
    async fn genuine_timeout_is_classified_separately_from_a_dropped_sender() {
        let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
        // `_tx` stays alive (not dropped, not sent) -- the wait must
        // genuinely time out rather than resolve early for either reason.
        let result = tokio::time::timeout(Duration::from_millis(20), rx).await;
        assert_eq!(classify_loop_ready(result), LoopReadyOutcome::TimedOut);
    }
}

/// PAN-19 round-11 review (Codex P1): clears `hamlib_command_loop_ready`
/// back to `false` the instant the Hamlib message loop exits, for ANY
/// reason -- normal shutdown, a child-crash bail, a disconnected command
/// channel, or even an unexpected panic.
///
/// Rounds 8-9 correctly set the flag `true` when the loop starts, but
/// there was no symmetric guarantee it went back to `false` when the loop
/// died: `tx_restart_inhibit` isn't raised until the supervisor's own
/// up-to-5s health-check tick notices the finished task, so without this
/// a transmit could pass the TX key-time gate (`tx_hard_mute_reason` in
/// `tx.rs`) during that window and play audio with no PTT command
/// consumer left to key/unkey the rig.
///
/// Matches this codebase's existing RAII-cleanup-on-any-exit pattern --
/// `RemoteTxDisarmGuard` in `station_agent/mod.rs` is the precedent, bound
/// before a critical section starts and unconditionally cleaning up on
/// `Drop` regardless of how the scope exits (including panic-unwind), so
/// the exit path doesn't need to be enumerated one by one.
///
/// PAN-19 round-17 review (Codex P1): "keep readiness cleanup scoped to
/// its Hamlib generation". Round 16 gave the poll and watchdog child
/// tasks their OWN copy of this guard (constructed fresh each generation),
/// which is correct for the normal case -- but it missed `hamlib_orphans`:
/// a watchdog retained across a restart specifically because teardown
/// couldn't confirm PTT-off keeps running (and keeps holding ITS guard,
/// from the OLD generation) until a LATER, successful generation proves
/// itself PTT-safe and aborts it. When that abort finally lands, the OLD
/// guard's `Drop` would otherwise unconditionally clear the SAME shared
/// `hamlib_command_loop_ready` atomic the NEW generation already
/// correctly set `true` -- permanently muting an otherwise healthy
/// restart, since nothing else ever sets it back.
///
/// Fix: every guard now carries the generation it belongs to
/// (`generation`) alongside a shared, live view of whichever generation
/// is CURRENT (`current_generation`, `ApplicationCoordinator::
/// hamlib_generation`, bumped once at the top of every
/// `start_hamlib_component` call). `Drop` only clears the flag if those
/// still match -- a guard from a generation that's since been superseded
/// is a no-op, while a guard whose generation is STILL current (the
/// overwhelmingly common case: normal shutdown, a genuine crash within
/// the same generation) clears exactly as before.
struct HamlibLoopReadyGuard {
    flag: Arc<std::sync::atomic::AtomicBool>,
    generation: u64,
    current_generation: Arc<std::sync::atomic::AtomicU64>,
    vox_halt_generation: Option<Arc<std::sync::atomic::AtomicU64>>,
}

impl HamlibLoopReadyGuard {
    fn new(
        flag: Arc<std::sync::atomic::AtomicBool>,
        generation: u64,
        current_generation: Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        Self {
            flag,
            generation,
            current_generation,
            vox_halt_generation: None,
        }
    }

    fn with_vox_halt_generation(mut self, generation: Arc<std::sync::atomic::AtomicU64>) -> Self {
        self.vox_halt_generation = Some(generation);
        self
    }
}

impl Drop for HamlibLoopReadyGuard {
    fn drop(&mut self) {
        if self.current_generation.load(Ordering::Acquire) == self.generation {
            self.flag.store(false, Ordering::Release);
            if let Some(generation) = &self.vox_halt_generation {
                super::tx_halt::invalidate_vox_audio(generation);
            }
        }
        // else: a newer generation has since taken over -- this guard
        // belongs to a superseded generation, so its clear is stale and
        // must be a no-op (the flag now reflects the NEW generation's own
        // state, which this guard has no authority over).
    }
}

/// PAN-19 round-17 review (Codex P1): "prevent stale readiness after the
/// liveness check". An ABA race in the message loop's own
/// readiness-reporting call site: `child_crashed()` (which the real call
/// site backs with `child_task_crashed`) could return `false` (all
/// children alive at check time), but a child could then exit in the
/// narrow window between THAT check and the `flag.store(true, ..)` write
/// -- its own per-child guard (round 16) would clear this SAME flag to
/// `false` in that instant, and the write here, already in flight, would
/// then resurrect it back to `true` for a generation that has already
/// lost a command consumer.
///
/// `JoinHandle::is_finished()` (what `child_task_crashed` ultimately
/// reads) is monotonic -- a task that has finished never becomes
/// unfinished again -- so re-running the SAME liveness check immediately
/// AFTER the store closes that exact window: if a child died in the gap,
/// this second check reliably catches it and corrects the flag back down
/// rather than trusting the now-stale positive write. Returns `true` only
/// when readiness was durably published (children were alive both before
/// AND immediately after the store); `false` otherwise, with the flag
/// left (or corrected) to `false`.
///
/// Takes the liveness check as an injectable closure (rather than calling
/// `child_task_crashed` directly) so this exact race is directly,
/// deterministically unit-testable -- a real concurrent child-exit-mid-
/// write race can't be reproduced reliably by timing alone, but a stub
/// closure that returns `false` then `true` reproduces the EXACT sequence
/// of observations the real race produces.
fn publish_loop_readiness_if_children_alive(
    flag: &Arc<std::sync::atomic::AtomicBool>,
    mut child_crashed: impl FnMut() -> bool,
) -> bool {
    if child_crashed() {
        return false;
    }
    flag.store(true, Ordering::Release);
    if child_crashed() {
        // A child died in the check-to-store gap -- the store above just
        // resurrected a stale `true`. Correct it back down.
        flag.store(false, Ordering::Release);
        return false;
    }
    true
}

#[cfg(test)]
mod publish_loop_readiness_if_children_alive_tests {
    use super::*;

    #[test]
    fn publishes_readiness_when_children_stay_alive_through_both_checks() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let published = publish_loop_readiness_if_children_alive(&flag, || false);
        assert!(
            published,
            "readiness must publish when nothing ever crashed"
        );
        assert!(
            flag.load(Ordering::Acquire),
            "the flag must end up true when readiness was published"
        );
    }

    #[test]
    fn withholds_readiness_when_a_child_is_already_dead_before_the_first_check() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let published = publish_loop_readiness_if_children_alive(&flag, || true);
        assert!(
            !published,
            "readiness must be withheld when a child is already dead"
        );
        assert!(
            !flag.load(Ordering::Acquire),
            "the flag must never be set true when a child was already dead"
        );
    }

    /// PAN-19 round-17 review (Codex P1) regression guard: the actual ABA
    /// race this function closes. The first check sees "alive" (`false`);
    /// by the time the second check runs (immediately after the store), a
    /// child has died in that gap (`true`). The stale `true` write must be
    /// corrected back down, not left resurrected.
    #[test]
    fn corrects_a_stale_resurrected_flag_when_a_child_dies_between_the_two_checks() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut call_count = 0;
        let published = publish_loop_readiness_if_children_alive(&flag, || {
            call_count += 1;
            // First call (pre-store check): alive. Second call
            // (post-store recheck): died in the gap.
            call_count > 1
        });
        assert!(
            !published,
            "readiness must be withheld when a child died in the check-to-store gap"
        );
        assert_eq!(call_count, 2, "test setup: both checks must have run");
        assert!(
            !flag.load(Ordering::Acquire),
            "a child dying in the check-to-store gap must correct the flag back to false, not \
             leave it resurrected to true by the in-flight store"
        );
    }
}

#[cfg(test)]
mod hamlib_loop_ready_guard_tests {
    use super::*;

    /// PAN-19 round-11 review (Codex P1) regression guard: after the loop
    /// has reported ready, forcing it to exit must clear
    /// `hamlib_command_loop_ready` back to `false` IMMEDIATELY -- not
    /// waiting for any external supervisor tick (the up-to-5s
    /// `check_task_handles` health-check cycle).
    #[test]
    fn drop_clears_the_flag_immediately() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        flag.store(true, Ordering::Release);
        let current_generation = Arc::new(std::sync::atomic::AtomicU64::new(1));
        {
            let _guard = HamlibLoopReadyGuard::new(flag.clone(), 1, current_generation.clone());
            assert!(
                flag.load(Ordering::Acquire),
                "test setup: flag should be true while guarded"
            );
        }
        assert!(
            !flag.load(Ordering::Acquire),
            "the guard's Drop must clear the readiness flag the instant its scope ends -- not \
             waiting for any external supervisor tick"
        );
    }

    /// The whole point of using an RAII guard here (matching
    /// `RemoteTxDisarmGuard`'s precedent) rather than an explicit
    /// end-of-function call: it must ALSO clear the flag when the scope
    /// exits via an unexpected panic, not just a normal return/bail --
    /// an explicit call at the "end" of the function would never run in
    /// that case.
    #[test]
    fn drop_clears_the_flag_even_on_panic_unwind() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        flag.store(true, Ordering::Release);
        let flag_for_panic = flag.clone();
        let current_generation = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let current_generation_for_panic = current_generation.clone();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = HamlibLoopReadyGuard::new(flag_for_panic, 1, current_generation_for_panic);
            panic!("simulated unexpected panic inside the Hamlib message loop");
        }));
        assert!(
            result.is_err(),
            "test setup: the closure should have panicked"
        );

        assert!(
            !flag.load(Ordering::Acquire),
            "the guard's Drop must clear the readiness flag even when the scope exits via a \
             panic, not just a normal return"
        );
    }

    /// PAN-19 round-17 review (Codex P1) regression guard: "keep readiness
    /// cleanup scoped to its Hamlib generation". The exact scenario the
    /// finding describes: an OLD generation's guard (e.g. an orphaned
    /// watchdog's, retained across a restart because teardown couldn't
    /// confirm PTT-off) is still alive when a NEW generation starts and
    /// correctly sets readiness `true`. When the OLD guard finally drops
    /// (the orphan gets aborted once the new generation proves itself
    /// safe), it must NOT clobber the flag back to `false` -- the flag
    /// belongs to the NEW generation now.
    #[test]
    fn a_stale_guard_from_a_superseded_generation_does_not_clobber_the_current_generations_flag() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let current_generation = Arc::new(std::sync::atomic::AtomicU64::new(1));

        // The OLD generation's guard, tagged generation 1 -- constructed
        // while generation 1 was current, mirroring an orphaned
        // watchdog's guard that outlives its own generation.
        let old_guard = HamlibLoopReadyGuard::new(flag.clone(), 1, current_generation.clone());

        // A NEW generation starts: bumps the shared counter and sets
        // readiness true for itself.
        current_generation.store(2, Ordering::Release);
        flag.store(true, Ordering::Release);

        // The OLD generation's guard is now dropped (its orphaned
        // watchdog finally gets aborted). It must NOT clear the flag --
        // it no longer belongs to the current generation.
        drop(old_guard);

        assert!(
            flag.load(Ordering::Acquire),
            "a stale guard from a superseded generation must not clobber the current \
             generation's readiness flag back to false"
        );
    }

    /// The flip side: a guard whose generation IS still current must keep
    /// clearing the flag exactly as before -- the fix must not become so
    /// conservative that it stops clearing altogether.
    #[test]
    fn a_guard_still_in_its_own_generation_still_clears_the_flag() {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let current_generation = Arc::new(std::sync::atomic::AtomicU64::new(1));

        let guard = HamlibLoopReadyGuard::new(flag.clone(), 1, current_generation.clone());
        drop(guard);

        assert!(
            !flag.load(Ordering::Acquire),
            "a guard whose generation is still current must still clear the flag on drop"
        );
    }
}

/// PAN-19 round-16 review (Codex P1): "keep restored rig state pending
/// through CAT application". Bumps `hamlib_command_in_flight`'s count on
/// construction and back down on `Drop` -- unlike `HamlibLoopReadyGuard`
/// above (which only ever clears, never sets), this one brackets a
/// specific, short-lived critical section: the message loop's underlying
/// `set_frequency`/`set_split_freq`/`set_split` CAT call. Constructed
/// immediately before that call starts and dropped immediately after it
/// resolves (success OR failure -- `Drop` doesn't care which), so
/// `tx_hard_mute_reason`'s pending-state check sees "in flight" for the
/// CAT call's entire duration, closing the window round 14's pending-slot
/// check alone couldn't see: a pending command already handed off to the
/// channel (slot cleared) but not yet applied. Same RAII-cleanup-on-any-
/// exit precedent as `HamlibLoopReadyGuard` (`RemoteTxDisarmGuard` in
/// `station_agent/mod.rs`) -- panic-unwind or task cancellation during the
/// CAT call still clears it, so a crash mid-call can never leave PTT
/// permanently muted.
///
/// PAN-19 round-19 review (Codex P1): "count every pending command
/// handoff". `hamlib_command_in_flight` is now a count (`AtomicU32`), not
/// a boolean -- there can legitimately be TWO outstanding handoffs at
/// once (a pending `SetFrequency` AND `SetSplit` delivered together).
/// [`new`] increments on construction and decrements on drop, for a
/// FRESH handoff this guard is entirely responsible for counting.
/// [`adopt`] does NOT increment -- it takes over an EXISTING increment
/// someone else already made (the producer side, `mark_in_flight_then_send`,
/// for a message that turns out NOT to be superseded and is about to be
/// applied) and decrements it on drop, so that increment is retired
/// exactly once, not double-counted.
struct HamlibCommandInFlightGuard(Arc<std::sync::atomic::AtomicU32>);

impl HamlibCommandInFlightGuard {
    /// Increments on construction; use for a handoff this guard is
    /// entirely responsible for counting (nothing else incremented for
    /// it first).
    fn new(count: Arc<std::sync::atomic::AtomicU32>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count)
    }

    /// Does NOT increment -- adopts (takes over responsibility for
    /// decrementing) an increment someone else already made. Use when
    /// this guard is retiring a handoff the producer side already
    /// counted via `mark_in_flight_then_send`, so the SAME increment
    /// isn't counted twice.
    fn adopt(count: Arc<std::sync::atomic::AtomicU32>) -> Self {
        Self(count)
    }
}

impl Drop for HamlibCommandInFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod hamlib_command_in_flight_guard_tests {
    use super::*;

    /// The count must be bumped for the guard's ENTIRE lifetime -- `new`
    /// increments immediately, not lazily.
    #[test]
    fn new_increments_the_count_immediately() {
        let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let _guard = HamlibCommandInFlightGuard::new(count.clone());
        assert_eq!(
            count.load(Ordering::Acquire),
            1,
            "constructing the guard must bump the in-flight count immediately"
        );
    }

    /// Symmetric with `HamlibLoopReadyGuard`: `Drop` decrements it,
    /// whether the CAT call this guard brackets succeeded or failed -- the
    /// guard itself is outcome-agnostic; `finish_rig_command` handles the
    /// outcome separately (pending slot / tracker), this guard only ever
    /// tracks "how many calls are currently in flight".
    #[test]
    fn drop_decrements_the_count_regardless_of_outcome() {
        let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        {
            let _guard = HamlibCommandInFlightGuard::new(count.clone());
            assert_eq!(
                count.load(Ordering::Acquire),
                1,
                "test setup: count should be 1 while guarded"
            );
        }
        assert_eq!(
            count.load(Ordering::Acquire),
            0,
            "the guard's Drop must decrement the in-flight count the instant its scope ends"
        );
    }

    /// Same panic-unwind safety net as `HamlibLoopReadyGuard` -- a panic
    /// mid-CAT-call must not leave PTT permanently muted by a stuck
    /// in-flight count.
    #[test]
    fn drop_decrements_the_count_even_on_panic_unwind() {
        let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let count_for_panic = count.clone();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = HamlibCommandInFlightGuard::new(count_for_panic);
            panic!("simulated unexpected panic mid-CAT-call");
        }));
        assert!(
            result.is_err(),
            "test setup: the closure should have panicked"
        );

        assert_eq!(
            count.load(Ordering::Acquire),
            0,
            "the guard's Drop must decrement the in-flight count even when the scope exits via \
             a panic"
        );
    }

    /// PAN-19 round-19 review (Codex P1): the actual bug finding #1
    /// describes. TWO outstanding handoffs (frequency + split) at once --
    /// the count must reach 2, and only drop to 0 once BOTH guards have
    /// dropped, not after just the first.
    #[test]
    fn two_concurrent_guards_both_contribute_and_both_must_drop_to_reach_zero() {
        let count = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let frequency_guard = HamlibCommandInFlightGuard::new(count.clone());
        let split_guard = HamlibCommandInFlightGuard::new(count.clone());
        assert_eq!(
            count.load(Ordering::Acquire),
            2,
            "two independent handoffs must both contribute to the count"
        );

        drop(frequency_guard);
        assert_eq!(
            count.load(Ordering::Acquire),
            1,
            "dropping only the FIRST of two guards must leave the count at 1, not 0 -- the \
             second handoff is still outstanding"
        );

        drop(split_guard);
        assert_eq!(
            count.load(Ordering::Acquire),
            0,
            "dropping the second guard must bring the count back to 0"
        );
    }

    /// `adopt` must NOT increment -- it takes over an existing increment
    /// (the producer's) rather than adding a new one.
    #[test]
    fn adopt_does_not_increment_but_still_decrements_on_drop() {
        let count = Arc::new(std::sync::atomic::AtomicU32::new(1)); // producer already incremented
        {
            let _guard = HamlibCommandInFlightGuard::adopt(count.clone());
            assert_eq!(
                count.load(Ordering::Acquire),
                1,
                "adopt must not add a SECOND increment on top of the producer's existing one"
            );
        }
        assert_eq!(
            count.load(Ordering::Acquire),
            0,
            "adopt's guard must still decrement (retire) the adopted increment on drop"
        );
    }
}

/// PAN-277: ceiling on the command loop's shutdown drain when the
/// coordinator never sets `hamlib_drain_stop`.
pub(crate) const HAMLIB_SHUTDOWN_DRAIN_CEILING: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrainAdmit {
    /// A PTT-off: run it through the normal `SetPtt` arm.
    Execute,
    /// A PTT-off after one was confirmed during this drain.
    DiscardRedundantUnkey,
    /// A key-down: never executed once shutdown has begun.
    DiscardKeyDown,
    /// Any other command: dropped without CAT I/O.
    Discard,
}

/// PAN-277: the command loop's state after it sees the shutdown flag.
#[derive(Debug)]
pub(crate) struct ShutdownDrain {
    started: Instant,
    pub(crate) unkey_confirmed: bool,
}

impl ShutdownDrain {
    pub(crate) fn new(started: Instant) -> Self {
        Self {
            started,
            unkey_confirmed: false,
        }
    }
    pub(crate) fn ceiling_passed(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= HAMLIB_SHUTDOWN_DRAIN_CEILING
    }
    pub(crate) fn admit(&self, message: &MessageType) -> DrainAdmit {
        use crate::message_bus::RigControlMessage::SetPtt;
        match message {
            MessageType::RigControl(SetPtt { state: false }) if self.unkey_confirmed => {
                DrainAdmit::DiscardRedundantUnkey
            }
            MessageType::RigControl(SetPtt { state: false }) => DrainAdmit::Execute,
            MessageType::RigControl(SetPtt { state: true }) => DrainAdmit::DiscardKeyDown,
            _ => DrainAdmit::Discard,
        }
    }
}

/// Whether a spawned Hamlib child task (poll loop or PTT watchdog)
/// terminated unexpectedly and the outer message-loop task should treat
/// that as a crash.
///
/// Both children exit cleanly (and expectedly) once `shutdown` flips. A
/// child can observe `shutdown` and return between the outer loop's own
/// `!shutdown.load(...)` guard and this check running -- without
/// re-checking `shutdown` here too, that race gets misclassified as a
/// crash: `teardown_hamlib()` runs (up to ~10s of PTT-off retries) and a
/// Hamlib restart gets dispatched while the process is shutting down
/// (PAN-19 MEDIUM #1).
///
/// Order matters here (PAN-19 round-1 review, Codex P2): evaluate
/// `is_finished()` FIRST and only THEN re-check `shutdown`, not the other
/// way around. Checking `shutdown` before `is_finished()` still leaves a
/// gap -- if `shutdown` flips true immediately after that read returns
/// `false`, a child can observe the flip, exit because of it, and have
/// `is_finished()` see that exit, but the bail decision would still be
/// gated on the STALE pre-flip `shutdown` read, so it fires anyway. By
/// checking `is_finished()` first (a child must actually be finished for
/// the `&&` to even reach the second operand) and re-reading `shutdown`
/// only at that point -- as close in time to the observed exit as
/// possible -- the second read is far more likely to already reflect a
/// flip that caused it.
///
/// PAN-28 (Codex round-1 on PR #303): generic over the two reads, rather
/// than a concrete `&AtomicBool`/`&[JoinHandle]` wrapper delegating to a
/// separately-tested ordering helper, so the check-order regression test
/// (`child_task_crashed_tests::fixed_order_survives_a_shutdown_flip_the_old_order_misses`)
/// drives THIS EXACT function with scripted reads instead of a real race
/// -- a prior version split the ordering into an extracted
/// `crashed_by_check_order` helper that the test drove directly, which
/// left the WIRING at each real call site (which closure is passed as
/// `is_finished` vs `shutdown_is_set`, or whether a future edit bypasses
/// the helper and inlines the check differently) completely untested: the
/// helper's own test would keep passing even if a call site's wiring, or
/// the body here, regressed to the old (broken) order. Collapsing them
/// into one generic function closes that gap — there is no other place
/// the ordering logic could live.
pub(crate) fn child_task_crashed(
    mut is_finished: impl FnMut() -> bool,
    mut shutdown_is_set: impl FnMut() -> bool,
) -> bool {
    is_finished() && !shutdown_is_set()
}

use crate::message_bus::{ComponentId, ComponentMessage, MessageBus, MessageType};

/// Rig connection state surfaced to the TUI as a station-panel badge.
///
/// The coordinator stores this in an [`std::sync::atomic::AtomicU8`] (see
/// [`ApplicationCoordinator::rig_conn_state`](super::ApplicationCoordinator))
/// written by the hamlib connect/poll loop. Round-trips via
/// [`RigConnState::as_u8`] / [`RigConnState::from_u8`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum RigConnState {
    /// No connection attempted yet, or rig control disabled (mock rig).
    #[default]
    NotConnected,
    /// Connected to rigctld and last poll succeeded.
    Connected,
    /// Was connected but recent polls are failing (rigctld may have crashed).
    PollingFailed,
}

impl RigConnState {
    /// Stable `u8` encoding for atomic storage (fixed mapping).
    pub(crate) fn as_u8(self) -> u8 {
        match self {
            RigConnState::NotConnected => 0,
            RigConnState::Connected => 1,
            RigConnState::PollingFailed => 2,
        }
    }

    /// Decode from the stable `u8` encoding; unknown values map to the safe
    /// default ([`RigConnState::NotConnected`]).
    pub(crate) fn from_u8(v: u8) -> Self {
        match v {
            1 => RigConnState::Connected,
            2 => RigConnState::PollingFailed,
            _ => RigConnState::NotConnected,
        }
    }
}

/// PAN-206: result of reconciling one rig split observation with the TX gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitPollOutcome {
    Changed(u64),
    Unchanged,
    /// The rig answered but cannot report split (unsupported verb, bad or
    /// zero frequency). Best-effort: does not affect CAT-link health.
    Unobservable,
    /// A split read failed AND left the CAT link disconnected (timeout, EOF,
    /// incomplete `s` reply). Counts as a failed poll so a persistent
    /// split-read transport failure reaches `PollingFailed` and the TX hard
    /// mute instead of being masked by the preceding frequency read.
    LinkLost,
    Skipped,
}

impl SplitPollOutcome {
    /// Whether the enclosing poll tick still counts as a successful poll.
    fn keeps_poll_ok(self) -> bool {
        !matches!(self, SplitPollOutcome::LinkLost)
    }
}

/// Separate from CAT-link health: an unsupported split read must not mute TX.
#[derive(Debug, Default)]
struct SplitReadHealth {
    unobservable: bool,
}

impl SplitReadHealth {
    /// Log once per unavailable episode; any successful read re-arms it.
    fn note_outcome(&mut self, outcome: SplitPollOutcome) -> bool {
        match outcome {
            SplitPollOutcome::Unobservable => {
                let first = !self.unobservable;
                self.unobservable = true;
                first
            }
            SplitPollOutcome::Changed(_) | SplitPollOutcome::Unchanged => {
                self.unobservable = false;
                false
            }
            // Link health is RigPollHealth's job; a dropped link says
            // nothing about whether the rig supports split readback.
            SplitPollOutcome::LinkLost | SplitPollOutcome::Skipped => false,
        }
    }
}

/// Reconcile the gate's split input without issuing any split commands.
/// Best-effort, like S-meter reads: callers must NOT count Unobservable
/// toward poll_ok / RigPollHealth, but MUST count LinkLost as a failed poll.
/// A failed read preserves commanded state. Callers only invoke this while
/// the rig reports Connected, so a post-failure Disconnected status means
/// the split read itself broke the link.
async fn reconcile_polled_split(
    rig: &dyn pancetta_hamlib::RigControl,
    split_tx_hz: &std::sync::atomic::AtomicU64,
    in_flight: &std::sync::atomic::AtomicU32,
    fence: &crate::message_bus::SplitObservationFence,
) -> SplitPollOutcome {
    let Some(revision) = fence.snapshot() else {
        return SplitPollOutcome::Skipped;
    };
    if in_flight.load(Ordering::Acquire) != 0 {
        return SplitPollOutcome::Skipped;
    }
    let previous = split_tx_hz.load(Ordering::Relaxed);
    let tx_hz = match rig.get_split().await {
        Err(_) => return split_read_failure(rig).await,
        Ok((false, _)) => 0,
        Ok((true, _)) => match rig.get_split_freq().await {
            // Zero means simplex to the gate, not an unknown split frequency.
            Ok(frequency) if frequency != 0 => frequency,
            _ => return split_read_failure(rig).await,
        },
    };
    // A split command may have been queued, applied, or retried during the
    // CAT awaits. The fence also covers the gap before its consumer starts.
    // Publishing under the same lock as command creation closes the final
    // check/store race without taking any lock on the PTT enqueue path.
    fence
        .publish(revision, || {
            if in_flight.load(Ordering::Acquire) != 0 {
                return SplitPollOutcome::Skipped;
            }
            match split_tx_hz.compare_exchange(
                previous,
                tx_hz,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) if previous != tx_hz => SplitPollOutcome::Changed(tx_hz),
                Ok(_) => SplitPollOutcome::Unchanged,
                Err(_) => SplitPollOutcome::Skipped,
            }
        })
        .unwrap_or(SplitPollOutcome::Skipped)
}

/// Classify a failed split read: unsupported readback on a live link, or a
/// transport failure that dropped the link (rigctld clears its connected flag
/// on timeout, EOF and incomplete replies).
async fn split_read_failure(rig: &dyn pancetta_hamlib::RigControl) -> SplitPollOutcome {
    match rig.get_status().await {
        Ok(status) if status.connection_state == pancetta_hamlib::ConnectionState::Connected => {
            SplitPollOutcome::Unobservable
        }
        _ => SplitPollOutcome::LinkLost,
    }
}

/// Echo rig readback through the same display-only event as commanded split.
async fn emit_split_status(
    bus: &MessageBus,
    display_feed_enabled: &std::sync::atomic::AtomicBool,
    tx_hz: u64,
) {
    let message = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::SplitStatus { tx_hz },
        Instant::now(),
    );
    let _ = bus.send_message(message).await;
    super::remote_gateway::relay_to_gateway(
        bus,
        display_feed_enabled,
        ComponentId::Hamlib,
        MessageType::SplitStatus { tx_hz },
    )
    .await;
}

/// Hamlib poll loop tick. PAN-291 reads TX meters on every keyed tick, so this
/// must stay at or below 500 ms for at least one reading per second.
pub(crate) const HAMLIB_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Consecutive failed 500 ms polls before the link counts as lost (5 s).
pub(crate) const RIG_POLL_FAILED_THRESHOLD: u32 = 10;
/// First poll-loop redial after this many failed polls (2 s).
const RIG_REDIAL_FIRST_GAP: u32 = 4;
/// Redial gap cap, in failed polls (30 s).
const RIG_REDIAL_MAX_GAP: u32 = 60;

/// What one poll result changed, as reported by [`RigPollHealth::on_poll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RigPollTransition {
    /// Nothing changed: still healthy, or still failing.
    Steady,
    /// A poll succeeded after at least one failure. `from_polling_failed`
    /// is `true` when the failures had already reached
    /// [`RIG_POLL_FAILED_THRESHOLD`] (the link had been reported lost).
    Recovered { from_polling_failed: bool },
    /// The failure count just reached [`RIG_POLL_FAILED_THRESHOLD`]. Fires
    /// once per outage.
    PollingFailed,
}

/// PAN-206: startup split reconciliation can mark the link `PollingFailed`
/// before this generation's poll loop has counted a single failure. Treat the
/// first successful poll after that as a recovery from `PollingFailed`, so the
/// hard mute clears (and the restore is announced) exactly as it would after
/// ten counted failures.
fn startup_aware_transition(
    transition: RigPollTransition,
    poll_ok: bool,
    link_marked_failed: bool,
) -> RigPollTransition {
    match transition {
        RigPollTransition::Steady if poll_ok && link_marked_failed => {
            RigPollTransition::Recovered {
                from_polling_failed: true,
            }
        }
        RigPollTransition::Recovered {
            from_polling_failed,
        } => RigPollTransition::Recovered {
            from_polling_failed: from_polling_failed || link_marked_failed,
        },
        other => other,
    }
}

/// PAN-115: the poll loop's failure counting and redial schedule, pulled out of
/// the spawned task so it can be unit-tested.
pub(crate) struct RigPollHealth {
    consecutive_failures: u32,
    next_redial_at: u32,
    redial_gap: u32,
}

impl RigPollHealth {
    pub(crate) fn new() -> Self {
        Self {
            consecutive_failures: 0,
            next_redial_at: RIG_REDIAL_FIRST_GAP,
            redial_gap: RIG_REDIAL_FIRST_GAP,
        }
    }

    /// Consecutive failed polls so far (0 while healthy).
    pub(crate) fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Record one poll result and report the edge it caused, if any.
    pub(crate) fn on_poll(&mut self, ok: bool) -> RigPollTransition {
        if ok {
            let failures = self.consecutive_failures;
            *self = Self::new();
            if failures == 0 {
                RigPollTransition::Steady
            } else {
                RigPollTransition::Recovered {
                    from_polling_failed: failures >= RIG_POLL_FAILED_THRESHOLD,
                }
            }
        } else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            if self.consecutive_failures == RIG_POLL_FAILED_THRESHOLD {
                RigPollTransition::PollingFailed
            } else {
                RigPollTransition::Steady
            }
        }
    }

    /// Call only while the client reports Disconnected. True when a redial is due;
    /// advancing the schedule (gap doubles, capped at [`RIG_REDIAL_MAX_GAP`]).
    pub(crate) fn redial_due(&mut self) -> bool {
        if self.consecutive_failures < self.next_redial_at {
            return false;
        }
        self.next_redial_at = self.consecutive_failures.saturating_add(self.redial_gap);
        self.redial_gap = (self.redial_gap.saturating_mul(2)).min(RIG_REDIAL_MAX_GAP);
        true
    }
}

#[cfg(test)]
mod rig_poll_health_tests {
    use super::*;

    #[test]
    fn ten_consecutive_failures_report_polling_failed_exactly_once() {
        let mut h = RigPollHealth::new();
        for _ in 0..9 {
            assert_eq!(h.on_poll(false), RigPollTransition::Steady);
        }
        assert_eq!(h.on_poll(false), RigPollTransition::PollingFailed);
        for _ in 0..20 {
            assert_eq!(h.on_poll(false), RigPollTransition::Steady);
        }
    }

    #[test]
    fn success_after_polling_failed_reports_recovery_from_polling_failed() {
        let mut h = RigPollHealth::new();
        for _ in 0..12 {
            h.on_poll(false);
        }
        assert_eq!(
            h.on_poll(true),
            RigPollTransition::Recovered {
                from_polling_failed: true
            }
        );
        assert_eq!(h.on_poll(true), RigPollTransition::Steady);
    }

    #[test]
    fn a_short_blip_recovers_without_a_polling_failed_edge() {
        let mut h = RigPollHealth::new();
        for _ in 0..3 {
            assert_eq!(h.on_poll(false), RigPollTransition::Steady);
        }
        assert_eq!(
            h.on_poll(true),
            RigPollTransition::Recovered {
                from_polling_failed: false
            }
        );
    }

    #[test]
    fn steady_success_reports_steady() {
        let mut h = RigPollHealth::new();
        assert_eq!(h.on_poll(true), RigPollTransition::Steady);
        assert_eq!(h.on_poll(true), RigPollTransition::Steady);
    }

    fn redial_failure_counts(h: &mut RigPollHealth, failures: u32) -> Vec<u32> {
        let mut due_at = Vec::new();
        for _ in 0..failures {
            h.on_poll(false);
            if h.redial_due() {
                due_at.push(h.consecutive_failures());
            }
        }
        due_at
    }

    #[test]
    fn redial_backs_off_from_two_seconds_to_thirty() {
        let mut h = RigPollHealth::new();
        assert_eq!(
            redial_failure_counts(&mut h, 200),
            vec![4, 8, 16, 32, 64, 124, 184]
        );
    }

    #[test]
    fn a_successful_poll_resets_the_redial_schedule() {
        let mut h = RigPollHealth::new();
        assert_eq!(redial_failure_counts(&mut h, 40), vec![4, 8, 16, 32]);
        h.on_poll(true);
        assert_eq!(redial_failure_counts(&mut h, 5), vec![4]);
    }
}

impl super::ApplicationCoordinator {
    pub(crate) async fn teardown_hamlib(&mut self) {
        super::tx_halt::invalidate_vox_audio(&self.vox_halt_generation);
        self.message_bus.data_mode.invalidate();
        for orphan in self.hamlib_orphans.drain(..) {
            orphan.abort();
        }

        let mut ptt_off = false;
        // PAN-89: the still-running watchdog can confirm a PTT-off while the
        // attempts below fail; snapshot the confirmation count so the
        // failure latch below does not overwrite that confirmation.
        let confirms_before = self.ptt_off_confirmations.load(Ordering::SeqCst);
        if let Some(rig) = self.rig_handle.as_ref() {
            for attempt in 1..=3 {
                match rig
                    .set_ptt(
                        pancetta_hamlib::Vfo::Current,
                        pancetta_hamlib::PttState::Off,
                    )
                    .await
                {
                    Ok(()) => {
                        ptt_off = true;
                        if self.ptt_active.load(Ordering::Acquire) {
                            self.last_ptt_off_ms
                                .store(super::now_epoch_ms(), Ordering::Release);
                        }
                        self.ptt_active.store(false, Ordering::Release);
                        self.message_bus
                            .receive_gain
                            .confirmed_off(UtcTimestamp::now().as_millisecond());
                        // PAN-89: the rig accepted PTT off.
                        confirm_ptt_off(
                            &self.ptt_off_unconfirmed,
                            &self.ptt_off_confirmations,
                            self.rig_handle_is_real,
                        );
                        break;
                    }
                    Err(error) => {
                        warn!("Hamlib teardown PTT-off attempt {attempt} failed: {error}");
                        // PAN-19 LOW / round-2 review (Codex P1): this loop
                        // runs on the coordinator's main supervision task
                        // (`run_main_loop`'s `select!` -> `check_task_handles`
                        // -> `handle_finished_task` -> `teardown_component` ->
                        // here), so all 3 attempts x up to 3s send + this
                        // 500ms sleep (up to ~10s worst case) stalls that
                        // task's own re-entry into `select!` -- a second,
                        // concurrent component failure sits undiscovered in
                        // `named_task_handles` until this returns.
                        //
                        // An earlier version of this fix skipped this sleep
                        // whenever another component's task had already
                        // finished, to shorten that stall. Codex's round-2
                        // review correctly flagged that as a regression: it
                        // let an unrelated failure elsewhere burn through all
                        // 3 PTT-off attempts back-to-back, with no pause for
                        // a transiently-unavailable rig link to recover
                        // between tries -- weakening the very confirmed-unkey
                        // guarantee this retry loop exists to provide. If the
                        // failure was the watchdog child itself, the
                        // retained-orphan path means nothing can retry later
                        // either, so the radio could stay keyed into the
                        // restart backoff. That's a correctness regression
                        // that outweighs the latency win, so it's reverted:
                        // this sleep is now unconditional again, regardless
                        // of what else is happening in the coordinator.
                        //
                        // Decoupling this loop from the supervision task
                        // properly (spawning it independently and having
                        // `start_hamlib_component` await its completion
                        // before a new generation's connect sequence, rather
                        // than the direct call chain awaiting it here) would
                        // require `hamlib_orphans`/`hamlib_children` to
                        // become thread-safely shared state so a spawned
                        // task can mutate them without `&mut self` -- a
                        // broader, riskier change to this same TX-safety
                        // -critical surface (including the MEDIUM #2 orphan
                        // -draining fix immediately below) than is
                        // justified for a latency-only improvement. Left as
                        // a read-only, non-mutating diagnostic instead: log
                        // (don't act on) a concurrent failure so it's at
                        // least VISIBLE in the log/diagnostic stream sooner,
                        // without shortening this loop's own pacing at all.
                        if self
                            .named_task_handles
                            .iter()
                            .any(|(id, handle)| *id != ComponentId::Hamlib && handle.is_finished())
                        {
                            warn!(
                                "Hamlib teardown PTT-off retry {attempt}/3: another component's \
                                 task has also finished and is waiting to be processed once \
                                 this teardown completes"
                            );
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        }

        if let Some(children) = self.hamlib_children.take() {
            children.poll.abort();
            if ptt_off {
                children.watchdog.abort();
            } else {
                self.hamlib_orphans.push(children.watchdog);
                // PAN-89: latch until the rig confirms a later PTT-off
                // (`confirm_ptt_off`); the readiness strip shows it. A
                // confirmation that landed during the attempts (the
                // watchdog's forced off) wins over this failure.
                latch_ptt_off_unconfirmed_unless_confirmed_since(
                    &self.ptt_off_unconfirmed,
                    &self.ptt_off_confirmations,
                    confirms_before,
                );
                super::tx::emit_diagnostic(
                    &self.message_bus,
                    "supervisor",
                    pancetta_core::DiagnosticLevel::Error,
                    "Hamlib teardown could not force PTT off; watchdog retained".to_string(),
                    None,
                )
                .await;
            }
        }

        if let Ok((sender, receiver)) = self
            .message_bus
            .get_or_create_channel(ComponentId::Hamlib)
            .await
        {
            let mut safe_messages = Vec::new();
            while let Ok(message) = receiver.try_recv() {
                // A stale key-up is the only command that is unsafe after a
                // restart. Preserve unkeys, frequency, mode, and split state
                // so teardown cannot silently desynchronize the rig.
                if !matches!(
                    message.message_type,
                    MessageType::RigControl(crate::message_bus::RigControlMessage::SetPtt {
                        state: true
                    })
                ) {
                    safe_messages.push(message);
                } else {
                    self.message_bus.receive_gain.ptt_command_consumed();
                }
            }
            if ptt_off {
                self.message_bus
                    .receive_gain
                    .confirmed_off(UtcTimestamp::now().as_millisecond());
            }
            for message in safe_messages {
                self.replay_or_fallback(&sender, message).await;
            }
        }
    }

    /// Replay one drained-and-preserved Hamlib message back onto its
    /// channel, with a bounded retry (never an unbounded block) and,
    /// specifically for a preserved `SetPtt { state: false }` unkey, a
    /// last-resort fallback that commands the rig directly rather than
    /// silently dropping it.
    ///
    /// PAN-19 LOW / round-2 review (Codex P1): `Sender::send` on a bounded
    /// crossbeam channel BLOCKS the current thread if the channel is full.
    /// `teardown_hamlib`'s drain (immediately before this is called) just
    /// freed the same number of slots this replays, so normally there's
    /// room -- but a concurrent producer filling the channel in between
    /// (this whole sequence has `.await` points in it) could still leave it
    /// full by the time we get here, which would block this async fn's
    /// underlying executor thread instead of yielding.
    ///
    /// An earlier version of this fix used a single `try_send`, silently
    /// dropping the message on `Full`. Codex's round-2 review correctly
    /// flagged that as unsafe: the message being dropped can be a preserved
    /// `SetPtt { state: false }` unkey, or frequency/split state, and
    /// dropping it means the restarted consumer never receives it /
    /// operates with stale rig state. Fix (bounded, not unbounded, so this
    /// still can't reintroduce the original blocking risk): a few short
    /// `try_send` attempts with brief waits give a transient producer race
    /// a real chance to clear, so the common case still delivers the
    /// message rather than dropping on the first contention. `SetPtt {
    /// state: false }` additionally gets a last-resort fallback that
    /// bypasses the channel entirely -- these bounded attempts don't just
    /// preserve a MESSAGE, they preserve the actual safety property (the
    /// rig getting the unkey command), so if the channel still won't take
    /// it, command PTT off DIRECTLY via `self.rig_handle` (exactly what the
    /// direct retry loop in `teardown_hamlib` already does) rather than
    /// give up. Only non-safety-critical message types (frequency/mode/
    /// split) are allowed to log-and-drop as an absolute last resort.
    async fn replay_or_fallback(
        &mut self,
        sender: &crossbeam_channel::Sender<ComponentMessage>,
        message: ComponentMessage,
    ) {
        const REPLAY_RETRY_ATTEMPTS: u32 = 5;
        const REPLAY_RETRY_DELAY: Duration = Duration::from_millis(20);

        let is_ptt_off = matches!(
            message.message_type,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetPtt { state: false })
        );

        // `Option` (not a bare `ComponentMessage`) so the borrow checker
        // can see that "not delivered" always leaves a value here to fall
        // back on, across every loop exit path (the `Ok(())` arm consumes
        // it with nothing to give back, but that path always sets
        // `delivered = true`, which we check before ever touching
        // `pending` again below).
        let mut delivered = false;
        let mut pending = Some(message);
        for attempt in 1..=REPLAY_RETRY_ATTEMPTS {
            let attempted = pending.take().expect(
                "pending is always Some at the top of each iteration: only the Ok(()) arm \
                 leaves it None, and that arm always breaks the loop",
            );
            match sender.try_send(attempted) {
                Ok(()) => {
                    delivered = true;
                    break;
                }
                Err(crossbeam_channel::TrySendError::Full(returned)) => {
                    pending = Some(returned);
                    if attempt < REPLAY_RETRY_ATTEMPTS {
                        tokio::time::sleep(REPLAY_RETRY_DELAY).await;
                    }
                }
                Err(crossbeam_channel::TrySendError::Disconnected(returned)) => {
                    // No receiver at all on THIS channel -- retrying here
                    // can't help, but `pending` is still reassigned so the
                    // fallback below (direct PTT-off command, or queuing
                    // SetFrequency/SetSplit for the NEXT generation) still
                    // has the message to work with.
                    pending = Some(returned);
                    break;
                }
            }
        }

        if delivered {
            return;
        }

        let pending = pending
            .expect("not delivered implies the Full/Disconnected arm above reassigned pending");

        if is_ptt_off {
            warn!(
                "Hamlib teardown: replay channel stayed full for a preserved PTT-off command -- \
                 commanding PTT off directly instead of dropping it"
            );
            if let Some(rig) = self.rig_handle.as_ref() {
                match rig
                    .set_ptt(
                        pancetta_hamlib::Vfo::Current,
                        pancetta_hamlib::PttState::Off,
                    )
                    .await
                {
                    Ok(()) => {
                        if self.ptt_active.load(Ordering::Acquire) {
                            self.last_ptt_off_ms
                                .store(super::now_epoch_ms(), Ordering::Release);
                        }
                        self.ptt_active.store(false, Ordering::Release);
                        self.message_bus
                            .receive_gain
                            .confirmed_off(UtcTimestamp::now().as_millisecond());
                        // PAN-89: the rig accepted PTT off.
                        confirm_ptt_off(
                            &self.ptt_off_unconfirmed,
                            &self.ptt_off_confirmations,
                            self.rig_handle_is_real,
                        );
                    }
                    Err(e) => {
                        error!(
                            "Hamlib teardown: direct PTT-off fallback also failed: {}",
                            e
                        );
                    }
                }
            }
        } else {
            // PAN-19 round-5 review (Codex P1): don't just log-and-drop
            // `SetFrequency`/`SetSplit` here -- stash the LATEST of each
            // into a supervisor-owned pending slot (`self.
            // hamlib_pending_frequency`/`hamlib_pending_split`, living on
            // `self`, not inside the spawned task, so it survives this
            // generation's teardown) and deliver it to the NEXT Hamlib
            // generation once its message loop confirms readiness (see
            // the `LoopReadyOutcome::Ready` arm in `start_hamlib_component`
            // below). `SetFrequency` is largely self-healing (the poll
            // loop re-reads/re-publishes the rig's actual frequency every
            // 500ms), but `SetSplit` is NOT -- nothing else in this
            // codebase re-asserts split state, so silently dropping it
            // could leave the rig holding stale split config (e.g. still
            // split-on with an old TX frequency) with nothing to notice or
            // correct it, a real off-frequency-TX risk. Only the latest of
            // each type is kept (overwrite, not append) -- no need to
            // replay a stale sequence of intermediate changes, just the
            // final desired state. Anything else that reaches here (in
            // practice nothing else survives the drain's safe-message
            // filter and this loop's own message-type handling) still
            // logs-and-drops as a last resort.
            match &pending.message_type {
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                    vfo,
                    ..
                }) => {
                    warn!(
                        "Hamlib teardown: replay channel stayed full for a SetFrequency \
                         command -- queuing it for the next Hamlib generation instead of \
                         dropping it"
                    );
                    // PAN-19 round-19 review (Codex P1): "preserve the
                    // newest split in teardown fallback" -- same
                    // newest-wins comparison `finish_rig_command` already
                    // uses, reused here (not reimplemented) so this
                    // SEPARATE overwrite site can't revert an already-
                    // retained NEWER pending command to a stale older one.
                    //
                    // PAN-35: keyed by the message's own VFO -- an older
                    // VFO-A command draining through this fallback must
                    // never clobber (or be judged against) a still-correct
                    // pending VFO-B command, and vice versa.
                    let vfo = frequency_vfo(*vfo);
                    if let Ok(mut slots) = self.hamlib_pending_frequency.lock() {
                        if should_replace_pending_slot(&pending, slots.get(&vfo)) {
                            slots.insert(vfo, pending);
                        }
                    }
                }
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                    ..
                }) => {
                    warn!(
                        "Hamlib teardown: replay channel stayed full for a SetSplit command -- \
                         queuing it for the next Hamlib generation instead of dropping it \
                         (a dropped SetSplit is not self-healing and could leave the rig \
                         holding stale split state)"
                    );
                    // PAN-19 round-19 review (Codex P1): same reasoning as
                    // SetFrequency above.
                    if let Ok(mut slot) = self.hamlib_pending_split.lock() {
                        if should_replace_pending_slot(&pending, slot.as_ref()) {
                            *slot = Some(pending);
                        }
                    }
                }
                _ => {
                    warn!(
                        "Hamlib teardown: dropping a replayed message, channel still full \
                         after {REPLAY_RETRY_ATTEMPTS} attempts"
                    );
                }
            }
        }
    }

    /// Map a configured `rig.model` value to its Hamlib model number.
    ///
    /// PAN-340: resolution runs through the shared offline resolver
    /// (`pancetta_hamlib::resolve_model`), which accepts any name in the
    /// bundled Hamlib catalog, a manufacturer-qualified name, or a numeric
    /// model ID. Kept as an `Option` wrapper for callers that only need
    /// recognition (the TUI live-switch gate); callers that report to an
    /// operator use the resolver's error body directly.
    pub fn hamlib_model_id(model: &str) -> Option<u32> {
        pancetta_hamlib::resolve_model(model).ok()
    }

    /// PAN-541: the managed-rigctld bind budget; tests can shorten it.
    fn managed_rigctld_bind_wait(&self) -> Duration {
        #[cfg(test)]
        if let Some(wait) = self.test_managed_rigctld_bind_wait {
            return wait;
        }
        MANAGED_RIGCTLD_BIND_WAIT
    }

    /// PAN-541: whether the managed rigctld child is still running. A
    /// confirmed exit clears the handle. An unreadable state answers `None`
    /// and keeps the handle for teardown.
    fn managed_rigctld_alive(&mut self) -> Option<bool> {
        let Some(child) = self.rigctld_process.as_ref() else {
            return Some(false);
        };
        let status = match child.lock() {
            Ok(mut child) => child.try_wait(),
            Err(_) => {
                warn!("Cannot check the managed rigctld during startup: child lock poisoned");
                return None;
            }
        };
        match status {
            Ok(None) => Some(true),
            Ok(Some(status)) => {
                warn!("rigctld exited during startup ({status})");
                self.rigctld_process = None;
                Some(false)
            }
            Err(e) => {
                warn!("Cannot check the managed rigctld during startup: {e}");
                None
            }
        }
    }

    /// PAN-541: probe a freshly spawned managed rigctld until it listens,
    /// exits, or the bind budget runs out. The first probe runs at once;
    /// each later one follows a pause of at most
    /// [`MANAGED_RIGCTLD_RETRY_INTERVAL`]. Pauses and probes that start
    /// before the deadline end by it. The last probe starts at the deadline
    /// and gets [`MANAGED_RIGCTLD_FINAL_CONNECT_TIMEOUT`], so a listener that
    /// is up by the deadline is found. Liveness is checked after every
    /// failed probe, and the budget expiry is reported only for a child that
    /// is still alive.
    pub(super) async fn wait_for_managed_rigctld(
        &mut self,
        endpoint: (&str, u16),
    ) -> ManagedRigctldBind {
        let budget = self.managed_rigctld_bind_wait();
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let started = tokio::time::Instant::now();
            let last = started >= deadline;
            let attempt = if last {
                MANAGED_RIGCTLD_FINAL_CONNECT_TIMEOUT
            } else {
                (deadline - started).min(MANAGED_RIGCTLD_CONNECT_TIMEOUT)
            };
            if let Ok(Ok(stream)) =
                tokio::time::timeout(attempt, tokio::net::TcpStream::connect(endpoint)).await
            {
                return ManagedRigctldBind::Listening(stream);
            }
            #[cfg(test)]
            if let Some(hook) = self.test_managed_rigctld_after_failed_probe.as_mut() {
                hook();
            }
            match self.managed_rigctld_alive() {
                Some(true) => {}
                Some(false) | None => return ManagedRigctldBind::Gone,
            }
            if last {
                warn!(
                    "Managed rigctld was still not listening after {} at {}:{}",
                    super::ptt_line::format_bind_wait(budget),
                    endpoint.0,
                    endpoint.1
                );
                return ManagedRigctldBind::NotListening(budget);
            }
            let now = tokio::time::Instant::now();
            tokio::time::sleep_until(deadline.min(now + MANAGED_RIGCTLD_RETRY_INTERVAL)).await;
        }
    }

    /// Build the managed `rigctld` command for a resolved model ID (PAN-340).
    ///
    /// The model ID arrives already resolved ([`Self::hamlib_model_id`] /
    /// `pancetta_hamlib::resolve_model`) and is passed as its own argv
    /// element — never concatenated into a shell string, and never the raw
    /// `rig.model` input. Host, TCP port, serial port and baud behavior are
    /// unchanged from the inline construction this replaced. Stdout is
    /// discarded; stderr is piped (PAN-332) so the managed spawn's
    /// `drain_child_stderr_to_warn` reader can log it at WARN.
    ///
    /// PAN-476: with `ptt`, `-P <TYPE> -p <device>` follows `-T <host>` as
    /// four separate argv elements, so rigctld keys that line on `T 1`/`T 0`.
    /// Only `ptt_line::ptt_route` builds a [`super::ptt_line::RigctldPtt`].
    pub(crate) fn rigctld_command(
        model_id: u32,
        serial_port: &str,
        baud_rate: u32,
        listen_host: &str,
        listen_port: u16,
        ptt: Option<&super::ptt_line::RigctldPtt>,
    ) -> std::process::Command {
        let mut command = std::process::Command::new("rigctld");
        command.args([
            "-m",
            &model_id.to_string(),
            "-r",
            serial_port,
            "-s",
            &baud_rate.to_string(),
            "-t",
            &listen_port.to_string(),
            "-T",
            listen_host,
        ]);
        if let Some(ptt) = ptt {
            command.args(["-P", ptt.ptt_type(), "-p", ptt.device()]);
        }
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        command
    }

    /// SECURITY (I-10 / I-11): validate the `station.interface.port` device
    /// spec before handing it to rigctld's `-r` argument. Accepts only shapes
    /// that look like a real serial device or a `host:port` network rig.
    /// Linux serial: `/dev/ttyUSB<N>`, `/dev/ttyACM<N>`, `/dev/ttyS<N>`.
    /// macOS serial: `/dev/cu.*`, `/dev/tty.*` (dev machine uses
    /// `/dev/cu.usbserial-*`). Windows serial: `COM<N>`. Network rig:
    /// `host:port`, where `port` parses as a `u16` in `1..=65535` (I-11
    /// port-range check). Everything else (bare `/dev/tty`, `/dev/null`,
    /// malformed/out-of-range network ports, arbitrary paths) is rejected.
    pub(crate) fn device_path_looks_safe(port_field: &str) -> bool {
        // Linux serial: /dev/ttyUSB<N>, /dev/ttyACM<N>, /dev/ttyS<N> with a
        // trailing all-digit index.
        let linux_serial = |prefix: &str| {
            port_field
                .strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        if linux_serial("/dev/ttyUSB") || linux_serial("/dev/ttyACM") || linux_serial("/dev/ttyS") {
            return true;
        }
        // macOS callout/tty devices: /dev/cu.* and /dev/tty.* (require a
        // non-empty suffix after the dot so a bare "/dev/tty" is rejected).
        if let Some(suffix) = port_field
            .strip_prefix("/dev/cu.")
            .or_else(|| port_field.strip_prefix("/dev/tty."))
        {
            return !suffix.is_empty();
        }
        // Windows serial: COM<N>.
        if let Some(n) = port_field.strip_prefix("COM") {
            return !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        }
        // Network rig: host:port. Port must be a valid u16 (1..=65535).
        // rsplit so IPv6-ish hosts still parse on the final ':' segment;
        // host non-emptiness is required, but host *content* stays a warn
        // (see RIGCTLD_HOST handling) for remote-rig operability.
        if let Some((host, port)) = port_field.rsplit_once(':') {
            if host.is_empty() {
                return false;
            }
            return matches!(port.parse::<u16>(), Ok(p) if p >= 1);
        }
        false
    }

    /// The rig used while rig control is off: `MockRig::default()`, or the
    /// PAN-251 test seam's injected rig.
    fn rig_control_disabled_rig(&self) -> Arc<dyn pancetta_hamlib::RigControl + Send + Sync> {
        #[cfg(test)]
        if let Some(rig) = self.test_mock_rig.clone() {
            return rig;
        }
        Arc::new(pancetta_hamlib::MockRig::default())
    }

    /// PAN-686: the clock the PTT safety watchdog reads, `ArmTime::now`, or
    /// the test seam's injected clock. One closure per Hamlib generation stamps
    /// each key-down, seeds a restart and ticks the watchdog.
    fn hamlib_arm_clock(&self) -> Arc<dyn Fn() -> pancetta_agent::arm::ArmTime + Send + Sync> {
        #[cfg(test)]
        if let Some(clock) = self.test_arm_clock.clone() {
            return clock;
        }
        Arc::new(pancetta_agent::arm::ArmTime::now)
    }

    pub(crate) async fn start_hamlib_component(&mut self) -> Result<()> {
        self.rigctld_start_deferred = false;
        let span = span!(Level::INFO, "start_hamlib");
        let _enter = span.enter();

        info!("Starting Hamlib component");

        // PAN-19 round-7 review (Codex P1): reset the independent
        // TX-key-time readiness flag at the START of every call (first
        // boot AND every restart) -- PTT stays blocked (via
        // `tx_hard_mute_reason` in `tx.rs`) until it's explicitly set back
        // to `true` below, regardless of what `tx_restart_inhibit`/
        // `TxInhibitGuard` are doing. See `hamlib_command_loop_ready`'s
        // doc comment in `coordinator/mod.rs` for the full reasoning.
        self.hamlib_command_loop_ready
            .store(false, Ordering::Release);
        self.message_bus.data_mode.invalidate();

        // PAN-19 round-17 review (Codex P1): "keep readiness cleanup
        // scoped to its Hamlib generation". Bump the generation epoch
        // ONCE, right here, before anything else this call spawns can
        // read it -- every `HamlibLoopReadyGuard` constructed during this
        // generation (message loop, poll, watchdog) tags itself with
        // `this_generation`, and its `Drop` becomes a no-op once a LATER
        // call bumps this counter again (e.g. an orphaned watchdog
        // retained from an OLD generation, per `hamlib_orphans`, whose
        // guard would otherwise clobber the flag a NEW generation already
        // correctly set). See `hamlib_generation`'s doc comment in
        // `coordinator/mod.rs`.
        let this_generation = self.hamlib_generation.fetch_add(1, Ordering::AcqRel) + 1;

        // PAN-19 round-17 review (Codex P1): "cover the pending-command
        // handoff before CAT starts". Reset alongside
        // `hamlib_command_loop_ready` above -- a stuck-nonzero
        // `hamlib_command_in_flight` (e.g. the producer-side handoff set
        // it, then the task that would have cleared it crashed before
        // ever reaching that point) must never survive past the NEXT
        // restart. See that field's doc comment in `coordinator/mod.rs`.
        self.hamlib_command_in_flight.store(0, Ordering::Release);

        if self
            .rigctld_process
            .as_deref()
            .is_some_and(super::ptt_line::managed_rigctld_exited)
        {
            self.rigctld_process.take();
        }

        let (hamlib_tx, hamlib_rx) = self
            .message_bus
            .get_or_create_channel(ComponentId::Hamlib)
            .await?;
        let message_bus = self.message_bus.clone();
        let gain_tx_gate = self.message_bus.gain_tx_gate.clone();
        let display_feed_enabled = self.display_feed_enabled.clone();

        let receive_gain_config = self.config.clone();
        let receive_gain_epoch = self.receive_gain_epoch.clone();

        // Read rig config before spawning
        let overload_measurements = self.overload_measurements.1.clone();
        let overload_connection = self.overload_connection.clone();
        let overload_capture_epoch = self.overload_capture_epoch.clone();
        let overload_gate = self.ptt_sync_gate.clone();
        let overload_mode = self.active_protocol_mode();
        let overload_tx_policy = self.tx_policy.clone();
        let overload_sweep_configured = self.gain_sweep_options.is_some();
        let overload_config = self.config.read().await;
        let overload_enabled = overload_config.rig.receive_overload_guard.enabled
            && !self.no_audio
            && !self.replay_mode();
        let overload_lead_ms =
            (super::resolve_window_lead_secs(&overload_config.decoder) * 1000.0) as i64;
        let overload_parity = overload_config.station.tx_self_parity;
        drop(overload_config);
        let rig_config = {
            let config = self.config.read().await;
            config.rig.clone()
        };

        // Use mock rig only if explicitly requested via env var
        let use_mock = std::env::var("PANCETTA_MOCK_RIG")
            .map(|v| v.to_lowercase() == "true" || v == "1")
            .unwrap_or(false);
        let rig_enabled = rig_config.interface.enabled && !use_mock;
        // PAN-532: the mode-switch retune and the startup dial check act on
        // real CAT only, never on mock or replay frequency data.
        let mode_dial_real = rig_enabled && !self.replay_mode();
        self.message_bus.mode_dial.set_real_cat(mode_dial_real);
        let mode_dial_tx_qsos = self.active_tx_qsos.clone();
        self.message_bus
            .data_mode
            .configure(rig_enabled && rig_config.data_mode.is_some());
        // PAN-617: re-derive the rig-control-off TX mute on every (re)start,
        // from the same `use_mock` read and the coordinator's `--test-tx`.
        self.message_bus
            .rig_control_off
            .configure(super::rig_control_off::rig_control_off_mutes(
                rig_config.interface.enabled,
                use_mock,
                self.test_tx.as_deref(),
                // PAN-618: the same I15 route decides the VOX opt-in.
                super::rig_control_off::vox_opt_in(&rig_config, self.replay_mode()),
            ));
        let data_mode_policy = rig_config
            .normalized_data_mode()?
            .map(|mode| pancetta_hamlib::DataModePolicy::new(mode, rig_config.data_passband_hz))
            .transpose()?;

        // Spawn rigctld as a managed child process if rig is enabled
        // and no external rigctld is already running
        let rigctld_port: u16 = std::env::var("RIGCTLD_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(4532);
        let rigctld_host =
            std::env::var("RIGCTLD_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());

        // SECURITY (I-11): rigctld talks to the radio over an unauthenticated
        // TCP socket. The default 127.0.0.1 keeps it loopback-only; if the
        // user explicitly sets RIGCTLD_HOST to a non-loopback address, anyone
        // who can reach that port can drive the rig (key TX, change frequency,
        // etc.). We deliberately keep this a *warning*, not a hard reject:
        // some operators legitimately run rigctld on a separate machine
        // (remote rig) and a hard block would break them. (Port-range
        // validation for any `host:port` device spec is enforced below.)
        if rigctld_host != "127.0.0.1" && rigctld_host != "localhost" && rigctld_host != "::1" {
            warn!(
                "RIGCTLD_HOST is set to a non-loopback address ({}). The \
                 rigctld TCP port is unauthenticated; anyone who can reach \
                 it can drive the radio. Use a firewall or revert to \
                 127.0.0.1 if you didn't intend this.",
                rigctld_host
            );
        }

        if rig_enabled {
            // SECURITY (I-10): rig_config.interface.port is interpolated into
            // the rigctld -r argument and identifies the serial device the
            // daemon will open. Args are passed as a vec (no shell), so
            // command-injection isn't a risk, but a hostile/typo'd config
            // could still ask rigctld to open an unrelated path. Restrict to
            // the shapes that look like a real serial / network rig spec
            // (see `device_path_looks_safe`):
            //   - /dev/ttyUSB<N> / ttyACM<N> / ttyS<N>   (Linux USB-serial)
            //   - /dev/cu.* and /dev/tty.*               (macOS — dev machine)
            //   - COM<N>                                 (Windows)
            //   - host:port                              (rigctld network rig)
            let port_field = &rig_config.interface.port;
            if !port_field.is_empty() && !Self::device_path_looks_safe(port_field) {
                warn!(
                    "Refusing to spawn rigctld with suspicious port path \
                     '{}'. Expected /dev/ttyUSB<N>|ttyACM<N>|ttyS<N>, \
                     /dev/cu.*, /dev/tty.*, COM<N>, or host:port (valid \
                     1-65535 port) — adjust station.interface.port in config.",
                    port_field
                );
                report_rig_error(
                    &self.message_bus,
                    format!(
                        "Rig CAT disabled: suspicious [rig.interface].port '{port_field}' — \
                         run `pancetta setup` to pick a real serial port."
                    ),
                )
                .await;
                return Ok(());
            }
        }

        // PAN-476: `ptt_line::ptt_route` is the one mapping from `rig.ptt`
        // to a keying path: CAT, pancetta's own RTS line on a separate port
        // (PAN-357), or managed rigctld spawned with `-P`/`-p`.
        let ptt_route = super::ptt_line::ptt_route(&rig_config, rig_enabled);
        let wanted_rigctld_ptt = match &ptt_route {
            super::ptt_line::PttRoute::Rigctld(ptt) => Some(ptt.clone()),
            _ => None,
        };
        // PAN-357: `rig.ptt.method = "serial_rts"` on a separate port keys
        // the RTS line of `rig.ptt.device` instead of CAT. Reconcile the
        // coordinator's single line with this start's target, then (below)
        // wrap the rig so every `set_ptt` (command loop, watchdog, teardown,
        // overload guard) drives the line and every other call still reaches
        // rigctld. PAN-476: this runs before any rigctld spawn, so a port
        // pancetta held is released before rigctld opens it.
        let ptt_line_target = match &ptt_route {
            super::ptt_line::PttRoute::Line(device) => Some(device.clone()),
            _ => None,
        };
        #[cfg(test)]
        let ptt_line_target = self.test_ptt_line_device.clone().or(ptt_line_target);
        let mut line_blocks_rigctld = false;
        if let Err(e) = self
            .ptt_line
            .configure(ptt_line_target.clone(), &rig_config.interface.port)
            .await
        {
            warn!("Serial PTT: {e:#}");
            let unreleased = self.ptt_line.unreleased_device();
            line_blocks_rigctld = unreleased.as_deref().is_some_and(|device| {
                super::ptt_line::rigctld_opens_device(
                    device,
                    &rig_config.interface.port,
                    wanted_rigctld_ptt.as_ref(),
                )
            });
            let consequence = if line_blocks_rigctld {
                "Managed rigctld startup is blocked until the previous PTT line is confirmed low."
            } else if unreleased.is_some() {
                "TX keys with the new PTT settings once that line is confirmed low."
            } else if self.ptt_line.has_device() {
                "TX will not key until the port opens; each key-down retries it."
            } else {
                "TX will not key until rig.ptt.device names a separate port."
            };
            report_rig_error(
                &self.message_bus,
                format!("Serial PTT: {e:#}. {consequence}"),
            )
            .await;
        }

        let endpoint = (rigctld_host.as_str(), rigctld_port);
        let mut listening_stream = None;
        // PAN-541: the bind budget a live managed child ran out, if it did.
        let mut managed_bind_timeout = None;
        if rig_enabled {
            listening_stream = tokio::net::TcpStream::connect(endpoint).await.ok();
            if listening_stream.is_some() {
                info!(
                    "rigctld already running on {}:{}",
                    rigctld_host, rigctld_port
                );
            } else if line_blocks_rigctld {
                self.rigctld_start_deferred = true;
                warn!("Skipping managed rigctld startup until the previous PTT line is released");
            } else if let Ok(model_id) = pancetta_hamlib::resolve_model(&rig_config.model) {
                // rigctld knows the correct serial parameters (stop bits, parity,
                // flow control) for each rig model -- we only need to specify
                // model, port, and baud rate.
                let ptt_note = wanted_rigctld_ptt
                    .as_ref()
                    .map(|ptt| format!(", ptt={ptt}"))
                    .unwrap_or_default();
                info!(
                    "Spawning rigctld: model={} (hamlib {}), port={}, baud={}{}",
                    rig_config.model,
                    model_id,
                    rig_config.interface.port,
                    rig_config.interface.baud_rate,
                    ptt_note
                );

                match Self::rigctld_command(
                    model_id,
                    &rig_config.interface.port,
                    rig_config.interface.baud_rate,
                    &rigctld_host,
                    rigctld_port,
                    wanted_rigctld_ptt.as_ref(),
                )
                .spawn()
                {
                    Ok(mut child) => {
                        info!("rigctld spawned (PID {})", child.id());
                        if let Some(stderr) = child.stderr.take() {
                            // Detached reader ends at EOF when the managed child exits.
                            tokio::task::spawn_blocking(move || drain_child_stderr_to_warn(stderr));
                        }
                        self.rigctld_process = Some(Arc::new(std::sync::Mutex::new(child)));
                        self.rigctld_spawned_ptt = wanted_rigctld_ptt
                            .clone()
                            .map(|ptt| (ptt, rigctld_host.clone(), rigctld_port));
                        // Give rigctld time to bind the port and open the serial device
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        if self
                            .rigctld_process
                            .as_deref()
                            .is_some_and(super::ptt_line::managed_rigctld_exited)
                        {
                            warn!("rigctld exited during startup");
                            self.rigctld_process = None;
                        } else if wanted_rigctld_ptt.is_some() {
                            // PAN-541: rigctld binds only after `rig_open()`
                            // returns, which a slow rig can push past the
                            // settle. Keep probing the live child for a
                            // bounded time instead of refusing PTT for the
                            // whole session after one refused connect.
                            match self.wait_for_managed_rigctld(endpoint).await {
                                ManagedRigctldBind::Listening(stream) => {
                                    listening_stream = Some(stream);
                                }
                                ManagedRigctldBind::NotListening(wait) => {
                                    managed_bind_timeout = Some(wait);
                                }
                                ManagedRigctldBind::Gone => {}
                            }
                        }
                    }
                    Err(e) => {
                        warn!(
                            "Failed to spawn rigctld: {}. Install hamlib: {}",
                            e,
                            hamlib_install_hint()
                        );
                        report_rig_error(
                            &self.message_bus,
                            format!(
                                "rigctld failed to start ({e}) — no CAT/PTT this session. \
                                 Fix: {}",
                                hamlib_install_hint()
                            ),
                        )
                        .await;
                    }
                }
            } else {
                // PAN-340: the same resolver message config validation shows.
                // Validation normally catches this earlier, but startup can
                // receive constructed configs and must still refuse to spawn
                // with an unresolved model.
                let reason = pancetta_hamlib::resolve_model(&rig_config.model)
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "unresolved rig.model".to_string());
                warn!("Unresolved rig.model: {reason}");
                report_rig_error(
                    &self.message_bus,
                    format!(
                        "Rig CAT disabled: {reason}. Run `rigctl -l` to find your model, \
                         then set rig.model to its numeric ID, or run an external rigctld \
                         and set RIGCTLD_HOST/RIGCTLD_PORT."
                    ),
                )
                .await;
            }
        }

        // Keep the socket opened during the managed-child check, so the
        // daemon it reached is the child checked below. After this, the
        // client asks the managed-PTT authority on each connect (PAN-540):
        // a redial can key only while that same child is still running.
        let daemon_listening = listening_stream.is_some();
        let managed_rigctld_ptt = self
            .rigctld_spawned_ptt
            .as_ref()
            .filter(|(_, host, port)| (host.as_str(), *port) == endpoint)
            .filter(|_| {
                daemon_listening
                    && self
                        .rigctld_process
                        .as_deref()
                        .is_some_and(super::ptt_line::managed_rigctld_running)
            })
            .map(|(ptt, _, _)| ptt);
        let ptt_refusal = match &ptt_route {
            super::ptt_line::PttRoute::Refused(reason) => Some(format!("PTT: {reason}")),
            super::ptt_line::PttRoute::Rigctld(ptt) => {
                let refusal = super::ptt_line::rigctld_ptt_refusal(
                    &rig_config.ptt.method,
                    ptt,
                    managed_rigctld_ptt,
                    daemon_listening,
                    managed_bind_timeout,
                    &format!("{rigctld_host}:{rigctld_port}"),
                );
                if refusal.is_none() {
                    info!(
                        "PTT keys through managed rigctld ({ptt}, rig.ptt.method = {})",
                        rig_config.ptt.method.config_name()
                    );
                }
                refusal
            }
            super::ptt_line::PttRoute::Cat
            | super::ptt_line::PttRoute::Line(_)
            | super::ptt_line::PttRoute::AudioOnly => None,
        };
        if let Some(reason) = &ptt_refusal {
            warn!("{reason}");
            report_rig_error(&self.message_bus, reason.clone()).await;
        }

        drop(listening_stream);
        let managed_ptt_authority = self
            .rigctld_process
            .clone()
            .filter(|_| wanted_rigctld_ptt.is_some() && ptt_refusal.is_none())
            .map(super::ptt_line::managed_ptt_authority);
        // PAN-618: `rig.ptt.method = "vox"` keys on audio (I15 route
        // `AudioOnly`), with or without CAT.
        let audio_keyed = ptt_route == super::ptt_line::PttRoute::AudioOnly;
        let rig: Arc<dyn pancetta_hamlib::RigControl + Send + Sync> = if !rig_enabled {
            info!("Rig control disabled, using mock rig");
            self.rig_control_disabled_rig()
        } else {
            info!("Connecting to rigctld at {}:{}", rigctld_host, rigctld_port);
            let client = pancetta_hamlib::RigctldClient::new(pancetta_hamlib::RigctldConfig {
                host: rigctld_host.clone(),
                port: rigctld_port,
                ..Default::default()
            })
            .with_ptt_refusal(ptt_refusal)
            // PAN-618: a VOX rig is never keyed over CAT, not even the
            // data-mode connect's `T 0`.
            .with_audio_keyed(audio_keyed);
            let client = match managed_ptt_authority {
                Some(authority) => client.with_managed_ptt_authority(authority),
                None => client,
            };
            let client = match data_mode_policy {
                Some(policy) => client.with_data_mode(policy, self.message_bus.data_mode.clone()),
                None => client,
            };
            Arc::new(client)
        };
        // PAN-618: the audio-keyed adapter acknowledges every key-down and
        // unkey itself, so neither rigctld nor the mock rig ever sees a PTT
        // command; CAT (when enabled) still sets the dial, split and mode. A
        // retained RTS line below still wraps it, so that line is unkeyed
        // before VOX takes over.
        let rig: Arc<dyn pancetta_hamlib::RigControl + Send + Sync> = if audio_keyed {
            info!(
                "PTT keys on audio (rig.ptt.method = vox): no PTT command is sent{}",
                if rig_enabled {
                    "; CAT sets the dial"
                } else {
                    "; the dial is set by hand"
                }
            );
            let keyed = super::ptt_line::AudioKeyedRig::new(rig);
            let keyed = if rig_enabled {
                keyed
            } else {
                keyed.without_rig_meters()
            };
            Arc::new(if rig_enabled && rig_config.data_mode.is_some() {
                keyed.with_data_mode(self.message_bus.data_mode.clone())
            } else {
                keyed
            })
        } else {
            rig
        };

        // A line the reconcile could not switch away from (it may still be
        // asserted) keeps the wrapper even when the new settings key by CAT:
        // the wrapper's unkeys drive that line and its `get_ptt` reports it,
        // so the watchdog and the PAN-272 latch stay RTS-aware, and its
        // key-downs are refused until the line is confirmed low (PR #745
        // review).
        let line_retained = ptt_line_target.is_none() && self.ptt_line.has_device();
        let rig: Arc<dyn pancetta_hamlib::RigControl + Send + Sync> =
            if ptt_line_target.is_some() || line_retained {
                match ptt_line_target.as_deref() {
                    Some(device) => {
                        info!("PTT keys the RTS line of {device} (rig.ptt.method = serial_rts)")
                    }
                    None => warn!(
                        "Serial PTT: the previous PTT line may still be asserted; TX is \
                         refused until it is confirmed low"
                    ),
                }
                let keyed = super::ptt_line::LineKeyedRig::new(rig, self.ptt_line.clone());
                let keyed = if line_retained {
                    keyed.keying_cat_after_release()
                } else {
                    keyed
                };
                // Only a managed data mode guards key-downs and CAT
                // mutations, as it does inside `RigctldClient`.
                Arc::new(if rig_config.data_mode.is_some() {
                    keyed.with_data_mode(self.message_bus.data_mode.clone())
                } else {
                    keyed
                })
            } else {
                rig
            };
        self.rig_handle = Some(rig.clone());
        self.rig_handle_is_real = rig_enabled;
        self.installed_audio_keyed = Some(audio_keyed && !line_retained);
        // A retained line can temporarily refuse TX. Once it releases, the
        // installed adapter keys on audio without another Hamlib start.
        self.tx_halt_handles()
            .set_audio_keyed(audio_keyed && !self.replay_mode());

        let operating_frequency_hz = self.operating_frequency_hz.clone();
        let ptt_active = self.ptt_active.clone();
        let last_ptt_on_ms = self.last_ptt_on_ms.clone();
        // PAN-686: the watchdog's one clock, captured once for this generation.
        let arm_clock = self.hamlib_arm_clock();
        // PAN-251: SWR protection. The trip runs the same station-wide halt
        // as Shift+Q. Rig settings apply on restart, so snapshot them here.
        let swr_halt = self.tx_halt_handles();
        let swr_protection = rig_config.power_control.protection.clone();
        let tx_restart_inhibit = self.tx_restart_inhibit.clone();
        let rig_conn_state = self.rig_conn_state.clone();
        // PAN-89: cleared (via `confirm_ptt_off`) wherever this generation's
        // rig accepts a PTT-off -- startup, the PTT watchdog's forced off and
        // the command loop's `SetPtt { state: false }`. PAN-272: also latched
        // by the command loop when that unkey fails with the watchdog armed.
        let ptt_off_unconfirmed = self.ptt_off_unconfirmed.clone();
        let ptt_off_confirmations = self.ptt_off_confirmations.clone();
        // C9 dedup anchor (most recent pancetta-initiated SetFrequency) — the
        // poll loop reads it to tell an operator dial move (tear down) from a
        // pancetta-commanded change (already torn down by the TUI / autonomous
        // site; must NOT double-fire).
        let last_freq_command = self.last_freq_command.clone();
        // PAN-19 round-10 review (Codex P1): the poll loop retries
        // `deliver_pending_hamlib_state` every ~500ms tick for the rest of
        // this generation's lifetime, so a command that finds the channel
        // momentarily full on the FIRST attempt (in `start_hamlib_component`,
        // after this task starts) isn't stranded until the next restart --
        // see `deliver_pending_hamlib_state`'s doc comment.
        let hamlib_pending_frequency_for_polling = self.hamlib_pending_frequency.clone();
        let hamlib_pending_split_for_polling = self.hamlib_pending_split.clone();
        let hamlib_tx_for_polling = hamlib_tx.clone();
        // PAN-19 round-17 review (Codex P1): "cover the pending-command
        // handoff before CAT starts" -- see `deliver_pending_hamlib_state`'s
        // doc comment.
        let hamlib_command_in_flight_for_polling = self.hamlib_command_in_flight.clone();
        let split_tx_hz_for_polling = self.split_tx_frequency_hz();
        let operating_frequency_hz_for_polling = self.operating_frequency_hz.clone();
        let split_tx_hz_for_startup = self.split_tx_frequency_hz();
        // PAN-19 round-15 review (Codex P1): "keep TX muted until restored
        // rig state is applied". The message loop's own SetFrequency/
        // SetSplit arms need to reach the pending slots directly -- on a
        // `rig_poll.set_frequency`/`set_split_freq`/`set_split` FAILURE,
        // the loop re-populates the corresponding slot (see those arms
        // below) so the PTT gate (`tx_hard_mute_reason`'s round-14 check)
        // stays closed and the polling task's round-10 retry gets another
        // real attempt at the CAT command -- not just a resend of a
        // message that was already "consumed" off the channel but never
        // actually accepted by the rig.
        let hamlib_pending_frequency_for_loop = self.hamlib_pending_frequency.clone();
        // PAN-532: a dial command stamped after a mode retune was requested
        // supersedes it.
        let last_freq_command_for_retune = last_freq_command.clone();
        // PAN-532: a confirmed retune clears the allocator's old-dial data,
        // as an operator QSY does (`spot_call::invalidate_allocator_band_state`).
        let mode_dial_operator_watch = self.autonomous_operator_watch.subscribe();
        let hamlib_pending_split_for_loop = self.hamlib_pending_split.clone();
        // PAN-19 round-11 review (Codex P1): "do not deliver stale split
        // state after newer commands". The pending-queue retry above
        // doesn't know whether a NEWER SetFrequency/SetSplit has already
        // gone through the normal send path since the pending item was
        // captured -- naively redelivering it could apply a stale value
        // AFTER a correct, newer one, reverting good state (e.g. TX
        // frequency via split) to bad. Track the message `id` (a global,
        // strictly monotonic counter -- see `generate_message_id` in
        // message_bus.rs, already on every `ComponentMessage`) of the most
        // recent SetFrequency/SetSplit command THIS message loop has
        // actually seen, whether it arrived via the normal send path or a
        // pending-queue redelivery -- see the message loop's own
        // SetFrequency/SetSplit arms below for where this gets written,
        // and the poll loop's retry call for where it gets checked before
        // ever re-injecting a stale pending command. Fresh (`None`) each
        // generation -- a pending item surviving a restart is still
        // correctly compared against whatever the NEW generation applies,
        // since the compared `id`s are globally monotonic, not
        // per-generation.
        // PAN-35: keyed by `pancetta_hamlib::Vfo` -- see that field's doc
        // comment on `hamlib_pending_frequency` in `coordinator/mod.rs` for
        // why a single shared value conflated VFO A and VFO B.
        let last_applied_frequency_id: Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let last_applied_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));
        let last_applied_frequency_id_for_polling = last_applied_frequency_id.clone();
        let last_applied_split_id_for_polling = last_applied_split_id.clone();
        // A third clone for `start_hamlib_component`'s OWN (first,
        // outside-the-spawned-task) `deliver_pending_hamlib_state` call
        // below -- the other two are moved into the spawned task (one for
        // the message loop's own writes, one further into the poll loop's
        // nested spawn for reads), so this function's own later use needs
        // its own handle taken before that move happens.
        let last_applied_frequency_id_for_start = last_applied_frequency_id.clone();
        let last_applied_split_id_for_start = last_applied_split_id.clone();
        // PAN-19 round-19 review (Codex P1): "retire the handoff marker
        // when discarding stale state". Tracks the message `id` of
        // whichever SetFrequency/SetSplit handoff `mark_in_flight_then_send`
        // (producer side, in `deliver_pending_hamlib_state`) most recently
        // incremented `hamlib_command_in_flight` for -- so that WHOEVER
        // retires this specific message at the consumer side (whether it's
        // actually applied via `HamlibCommandInFlightGuard::adopt`, or
        // discarded as superseded by the message loop's own supersession
        // check without ever reaching a guard) can find and clear the ONE
        // matching increment, instead of leaving it stranded. See
        // `take_producer_mark_if_matching`'s doc comment for the full
        // reasoning. Same per-generation-fresh, per-kind-separate shape as
        // `last_applied_frequency_id`/`last_applied_split_id` above.
        // PAN-35: keyed by VFO, same reasoning as `last_applied_frequency_id`
        // above -- otherwise a VFO-B handoff's mark could overwrite VFO-A's
        // still-unretired one when `deliver_pending_hamlib_state` delivers
        // both in the same pass, stranding VFO-A's in-flight increment.
        let producer_marked_frequency_id: Arc<
            std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>,
        > = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let producer_marked_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));
        let producer_marked_frequency_id_for_polling = producer_marked_frequency_id.clone();
        let producer_marked_split_id_for_polling = producer_marked_split_id.clone();
        let producer_marked_frequency_id_for_start = producer_marked_frequency_id.clone();
        let producer_marked_split_id_for_start = producer_marked_split_id.clone();

        // Oneshot used to gate startup: the spawned task signals here once the
        // initial connect + get_frequency have completed (or failed).  We await
        // this with a bounded timeout so the QSO pipeline doesn't go live while
        // the dial atomic is still 0, which would cause the first-slot QSO
        // completion to log the wrong band.
        let (initial_read_tx, initial_read_rx) = tokio::sync::oneshot::channel::<()>();
        let (children_tx, children_rx) = tokio::sync::oneshot::channel();
        // PAN-19 HIGH follow-up (round 3, Codex P1): a SEPARATE oneshot from
        // `initial_read_tx` -- both fire together, right as the spawned
        // task's message loop is about to start (see `loop_ready_tx.send`
        // below), but `initial_read_rx` is already consumed by its own
        // `tokio::time::timeout(...)` call further down (a `oneshot::
        // Receiver` can't be awaited twice, and a timeout drops the future
        // it wraps), so gating the SEPARATE "safe to un-inhibit TX" wait on
        // it directly isn't possible. See `HAMLIB_LOOP_READY_TIMEOUT` above
        // for why this wait exists at all.
        let (loop_ready_tx, loop_ready_rx) = tokio::sync::oneshot::channel::<()>();
        // PAN-19 round-12 review (Codex P1): "retain the old watchdog until
        // PTT-off is confirmed". A SEPARATE oneshot (not reusing
        // `initial_read_tx`, which is `!rig_enabled`-gated and used for an
        // unrelated purpose) that the spawned task fires right after its
        // own startup connect+PTT-off attempt, carrying whether it's now
        // safe to abort an orphaned watchdog retained from a prior failed
        // teardown: `true` if THIS generation's own `set_ptt(Off)`
        // succeeded, or if it started with an already-active PTT tracker
        // (a real timer its own watchdog will act on) -- see the send
        // site's comment below for the full reasoning. Only awaited when
        // there's actually an orphan to protect (see the drain site) so
        // ordinary startups (no prior failed teardown) never pay for it.
        let (ptt_safe_tx, ptt_safe_rx) = tokio::sync::oneshot::channel::<bool>();

        let hamlib_handle = {
            let shutdown = self.shutdown_signal.clone();
            let hamlib_drain_stop = self.hamlib_drain_stop.clone();
            // PAN-19 round-8 review (Codex P1): the spawned task itself is
            // the true source of truth for this flag -- see the comment at
            // the readiness-reporting call site below for why.
            let hamlib_command_loop_ready = self.hamlib_command_loop_ready.clone();
            // PAN-19 round-17 review (Codex P1): "keep readiness cleanup
            // scoped to its Hamlib generation" -- see `hamlib_generation`'s
            // doc comment in `coordinator/mod.rs`.
            let hamlib_generation = self.hamlib_generation.clone();
            let vox_halt_generation = self.vox_halt_generation.clone();
            // PAN-19 round-16 review (Codex P1): "keep restored rig state
            // pending through CAT application" -- see this field's doc
            // comment in `coordinator/mod.rs`.
            let hamlib_command_in_flight = self.hamlib_command_in_flight.clone();

            tokio::spawn(async move {
                let mut last_gain_band = None;
                // PAN-19 HIGH: the poll + PTT-watchdog child tasks are spawned
                // and their abort handles published via `children_tx` FIRST,
                // BEFORE the initial `rig.connect()` / PTT-off / frequency-read
                // sequence below -- deliberately, not incidentally. Spawning
                // them doesn't need a live connection: `rig_poll` is a cheap
                // `Arc::clone` of the same `Arc<dyn RigControl>` `rig` (no
                // network I/O to construct), and the poll loop already
                // tolerates a not-yet-connected rig fine (`get_status()`
                // returns `Disconnected` gracefully rather than erroring, so
                // the first tick or two just count as a `consecutive_failures`
                // poll miss, same as any other transient failure).
                //
                // Previously `children_tx.send` happened AFTER the connect
                // sequence, at essentially the same wall-clock time as
                // `initial_read_tx.send` (only a few non-blocking lines
                // later). Worst case that sequence budgets ~5s (rig connect)
                // + 3s (`set_ptt` retry) + 3s (`get_frequency` retry) ≈ 11s.
                // The caller first awaits `initial_read_rx` with an 8s
                // timeout (`RIG_INITIAL_READ_TIMEOUT`) and, on timeout, logs
                // a warning and continues (fine, working as intended) --
                // but it THEN awaits `children_rx` with a hardcoded 1s
                // timeout starting from t=8s. If T ≈ 11s, `children_tx`
                // fires outside that 8s-9s window, so the 1s wait times out
                // too -- and THAT timeout aborts the task and bails out of
                // `start_hamlib_component` entirely, failing startup (or
                // burning a restart attempt) on exactly the "rig is slow"
                // condition Hamlib restart exists to recover from. Spawning
                // the children up front means `children_tx` fires almost
                // immediately on task start, independent of how long
                // `rig.connect()`/`get_frequency()` take.
                // `message_bus` itself gets moved into the poll task below
                // (it's used there directly, not via a separately-named
                // clone); the connect sequence -- now running AFTER that
                // spawn -- needs its own clone to report a connect failure.
                // The Hamlib-side "PTT is on" tracker: set by every accepted
                // `SetPtt(true)` from any source (manual PTT included) and read
                // by the PTT watchdog below. Created before the poll task is
                // spawned so SWR protection (PAN-251) can see it too.
                // PAN-686: the seed's age is wall-derived (the TX worker's
                // `last_ptt_on_ms`) and applies to both of its clocks.
                let initial_ptt_on = if ptt_active.load(Ordering::Acquire) {
                    let last_ms = super::now_epoch_ms()
                        .saturating_sub(last_ptt_on_ms.load(Ordering::Acquire));
                    Some(KeyedSince::aged(
                        arm_clock(),
                        Duration::from_millis(last_ms),
                    ))
                } else {
                    None
                };
                let ptt_on_since: Arc<RwLock<Option<KeyedSince>>> =
                    Arc::new(RwLock::new(initial_ptt_on));
                let ptt_on_since_poll = ptt_on_since.clone();
                // PAN-272: the command loop's last PTT-off failed while
                // `ptt_on_since` was armed, so the radio may still be keyed.
                // Set by a failed command-loop unkey, cleared by a confirmed
                // unkey (command loop or watchdog) or a new key-down. The
                // watchdog treats it as overdue and retries every tick. Read
                // and written only while holding the `ptt_on_since` lock, so
                // the flag and the tracker always change together.
                let ptt_unkey_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let message_bus_for_connect = message_bus.clone();
                let rig_poll = Arc::clone(&rig);
                let rig_for_polling = Arc::clone(&rig_poll);
                let shutdown_for_polling = shutdown.clone();
                let op_freq_for_polling = operating_frequency_hz.clone();
                let ptt_active_poll = ptt_active.clone();
                let rig_conn_state_poll = rig_conn_state.clone();
                // C9 dial-poll teardown plumbing.
                let last_freq_command_poll = last_freq_command.clone();
                let mode_dial_mode_poll = overload_mode.clone();
                let display_feed_enabled_poll = display_feed_enabled.clone();
                // PAN-19 round-16 review (Codex P1): "clear readiness as
                // soon as either Hamlib child exits" -- see the guard
                // construction at the top of this task's body below.
                let hamlib_command_loop_ready_for_polling = hamlib_command_loop_ready.clone();
                // PAN-19 round-17 review (Codex P1): "keep readiness
                // cleanup scoped to its Hamlib generation" -- see
                // `HamlibLoopReadyGuard`'s doc comment.
                let hamlib_generation_for_polling = hamlib_generation.clone();
                let vox_halt_generation_for_polling = vox_halt_generation.clone();
                let mut spawned_handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();

                spawned_handles.push(tokio::spawn(async move {
                    // PAN-19 round-16 review (Codex P1): "clear readiness
                    // as soon as either Hamlib child exits". Round 11's
                    // `HamlibLoopReadyGuard` only lives on the message
                    // loop itself, so it only clears readiness when THAT
                    // loop notices (between messages) that a child died --
                    // if this poll task dies (panic, or falls out of its
                    // `while` loop) while the message loop is separately
                    // blocked awaiting a slow multi-second CAT call
                    // (`set_frequency`/`set_split`), readiness stays
                    // `true` for that whole window: a PTT-on could pass
                    // the gate and queue during it, then get consumed and
                    // key the rig once the CAT call finally returns and
                    // the message loop bails, having never actually
                    // checked this child's death before that PTT-on was
                    // already on its way to audio playback. Reusing
                    // `HamlibLoopReadyGuard` here (same guard type as the
                    // message loop's own, same underlying flag) means
                    // THIS child clears readiness itself, directly, the
                    // instant it ends for any reason -- independent of
                    // whether the message loop has gotten back around to
                    // its own `child_task_crashed` check yet.
                    let _poll_ready_guard = HamlibLoopReadyGuard::new(
                        hamlib_command_loop_ready_for_polling,
                        this_generation,
                        hamlib_generation_for_polling,
                    )
                    .with_vox_halt_generation(vox_halt_generation_for_polling);
                    let mut poll_interval = interval(HAMLIB_POLL_INTERVAL);
                    // PAN-115: failure counting + redial schedule (5 s to
                    // PollingFailed; redial 2 s backing off to 30 s).
                    let mut poll_health = RigPollHealth::new();
                    let mut split_read_health = SplitReadHealth::default();
                    let mut overload_ptt_read_failing = false;
                    // PAN-251: one SWR guard per Hamlib session.
                    let mut swr_guard =
                        super::swr_guard::SwrGuard::new(&swr_protection, rig_enabled);
                    // PAN-291: TX power/ALC readback and the ALC overdrive
                    // warning, on the same keyed tick as SWR.
                    let mut alc_guard = super::tx_meter::AlcGuard::new(&swr_protection);
                    let mut tx_meter_plan: Option<super::tx_meter::TxMeterPlan> = None;
                    // A new rig session must not inherit the previous rig's ALC capability.
                    *message_bus.tx_meter_capability.lock().unwrap() = None;
                    // C9 dial-poll band-change detection: the frequency this
                    // poll loop last *accepted* as the current dial. Seeded to
                    // the rig's already-read startup frequency so the first poll
                    // doesn't false-fire (`is_band_change(0, _)` is also false,
                    // belt and braces). Updated only when the loop accepts a new
                    // reading, so a teardown fires at most once per dial move.
                    let mut last_seen_freq: u64 = op_freq_for_polling.load(Ordering::Relaxed);
                    // S-meter poll: every 4th frequency tick (one
                    // STRENGTH read per 2s). Modest on purpose — each
                    // read is a rigctld round-trip on the same serial
                    // CAT link the TX path uses, and the TUI only
                    // renders it for situational awareness.
                    const S_METER_EVERY_N_TICKS: u32 = 4;
                    let mut tick_count: u32 = 0;

                    while !shutdown_for_polling.load(Ordering::Acquire) {
                        poll_interval.tick().await;
                        tick_count = tick_count.wrapping_add(1);

                        // PAN-19 round-10 review (Codex P1): retry any
                        // still-pending SetFrequency/SetSplit command every
                        // tick for the rest of THIS generation's lifetime,
                        // not just once at startup (see
                        // `deliver_pending_hamlib_state`'s doc comment for
                        // the full reasoning). Cheap no-op when both
                        // pending slots are empty (the common case).
                        deliver_pending_hamlib_state(
                            &hamlib_pending_frequency_for_polling,
                            &hamlib_pending_split_for_polling,
                            &last_applied_frequency_id_for_polling,
                            &last_applied_split_id_for_polling,
                            &hamlib_tx_for_polling,
                            &hamlib_command_in_flight_for_polling,
                            &producer_marked_frequency_id_for_polling,
                            &producer_marked_split_id_for_polling,
                        );

                        // PAN-115: redial a disconnected rigctld from here.
                        // `get_status()` only reads the client's cached
                        // `connected` flag; before PAN-115 the only thing that
                        // reconnected a dropped socket was the TX worker's
                        // own `SetPtt` (`send_command_with_retry`'s reconnect,
                        // pancetta-hamlib/src/rigctld.rs). The TX hard mute now
                        // refuses PTT while the link is `PollingFailed`, so
                        // without this the link (and TX) would never recover.
                        let mut status = rig_for_polling.get_status().await;
                        if rig_enabled
                            && !matches!(
                                &status,
                                Ok(s) if s.connection_state
                                    == pancetta_hamlib::ConnectionState::Connected
                            )
                            && poll_health.redial_due()
                        {
                            match rig_for_polling.connect().await {
                                Ok(()) => {
                                    info!("Rig CAT redial succeeded");
                                    status = rig_for_polling.get_status().await;
                                }
                                // `connect()` already logs its own error.
                                Err(e) => debug!("Rig CAT redial failed: {e}"),
                            }
                        }

                        let poll_ok = if let Ok(status) = status {
                            if status.connection_state
                                == pancetta_hamlib::ConnectionState::Connected
                            {
                                // PAN-532: a mode retune that wrote or
                                // published during this read makes it stale.
                                let dial_epoch = message_bus.mode_dial.dial_epoch();
                                if let Ok(freq) = rig_for_polling
                                    .get_frequency(pancetta_hamlib::Vfo::Current)
                                    .await
                                {
                                    publish_polled_frequency(
                                        &message_bus,
                                        &display_feed_enabled_poll,
                                        dial_epoch,
                                        &op_freq_for_polling,
                                        freq,
                                        mode_dial_real,
                                        &mode_dial_mode_poll,
                                        &last_freq_command_poll,
                                        &mut last_seen_freq,
                                    )
                                    .await;

                                    // Batch 95: real rig S-meter for the
                                    // TUI. Best-effort — a failed read
                                    // (rig busy, no STRENGTH support)
                                    // skips the update rather than
                                    // counting as a poll failure; the
                                    // TUI shows the reading as stale
                                    // after 10s of silence.
                                    if tick_count.is_multiple_of(S_METER_EVERY_N_TICKS) {
                                        if let Ok(db) = rig_for_polling.get_s_meter().await {
                                            let s_msg = ComponentMessage::new(
                                                ComponentId::Hamlib,
                                                ComponentId::Tui,
                                                MessageType::RigControl(
                                                    crate::message_bus::RigControlMessage::SignalStrengthResponse {
                                                        db_over_s9: db,
                                                    },
                                                ),
                                                Instant::now(),
                                            );
                                            let _ = message_bus.send_message(s_msg).await;
                                            super::remote_gateway::relay_to_gateway(
                                                &message_bus,
                                                &display_feed_enabled_poll,
                                                ComponentId::Hamlib,
                                                MessageType::RigControl(
                                                    crate::message_bus::RigControlMessage::SignalStrengthResponse {
                                                        db_over_s9: db,
                                                    },
                                                ),
                                            )
                                            .await;
                                        }
                                    }

                                    // SWR — only meaningful while keyed (needs
                                    // forward power). Poll every tick during TX so
                                    // the status bar tracks across the ~12.6s
                                    // burst; skipped entirely on RX.
                                    // PAN-251: SWR protection. Best-effort like the
                                    // S-meter read: never affects poll_ok. The
                                    // capability probe runs once per Hamlib session.
                                    if swr_guard.needs_capability_probe() {
                                        let cap = super::swr_guard::probe_swr_capability(
                                            rig_for_polling.as_ref(),
                                        )
                                        .await;
                                        super::swr_guard::act(
                                            swr_guard.note_capability(cap),
                                            &message_bus,
                                            &swr_halt,
                                            &display_feed_enabled_poll,
                                        )
                                        .await;
                                    }
                                    // PAN-291: probe the TX meters once per Hamlib
                                    // session, after the SWR probe, so a probe that
                                    // dropped the link fails fast here.
                                    if tx_meter_plan.is_none() {
                                        let plan = super::tx_meter::probe_tx_meters(
                                            rig_for_polling.as_ref(),
                                        )
                                        .await;
                                        let capability = plan.capability(alc_guard.alc_limit());
                                        *message_bus.tx_meter_capability.lock().unwrap() = Some(capability);
                                        let _ = message_bus
                                            .send_message(ComponentMessage::new(
                                                ComponentId::Hamlib,
                                                ComponentId::Tui,
                                                MessageType::RigControl(
                                                    crate::message_bus::RigControlMessage::TxMeterCapability(capability),
                                                ),
                                                Instant::now(),
                                            ))
                                            .await;
                                        tx_meter_plan = Some(plan);
                                    }
                                    let keyed = super::swr_guard::poll_sees_keyed(
                                        &ptt_active_poll,
                                        &ptt_on_since_poll,
                                    )
                                    .await;
                                    super::swr_guard::swr_poll_step(
                                        rig_for_polling.as_ref(),
                                        &mut swr_guard,
                                        keyed,
                                        &message_bus,
                                        &swr_halt,
                                        &display_feed_enabled_poll,
                                    )
                                    .await;
                                    if let Some(plan) = tx_meter_plan.as_ref() {
                                        super::tx_meter::tx_meter_poll_step_with_dial(
                                            rig_for_polling.as_ref(),
                                            plan,
                                            &mut alc_guard,
                                            keyed,
                                            &message_bus,
                                            &operating_frequency_hz_for_polling,
                                            &split_tx_hz_for_polling,
                                        )
                                        .await;
                                    }
                                    // PAN-206: every successful frequency poll also
                                    // observes split. An unsupported read does not
                                    // affect poll_ok or the CAT-link hard mute; a
                                    // read that dropped the link fails this poll.
                                    let outcome = reconcile_polled_split(
                                        rig_for_polling.as_ref(),
                                        &split_tx_hz_for_polling,
                                        &hamlib_command_in_flight_for_polling,
                                        &message_bus.split_observation_fence,
                                    ).await;
                                    // Note successes as well as failures so the
                                    // one-time warning re-arms after recovery.
                                    if split_read_health.note_outcome(outcome) {
                                        warn!(
                                            target: "rig.split",
                                            "Rig cannot report split state — rig-side split changes are not observed; \
                                             TX band check keeps pancetta's own split state"
                                        );
                                    }
                                    if outcome == SplitPollOutcome::LinkLost {
                                        debug!(
                                            target: "rig.split",
                                            "Split read dropped the CAT link — counting this poll as failed"
                                        );
                                    }
                                    if let SplitPollOutcome::Changed(tx_hz) = outcome {
                                        emit_split_status(&message_bus, &display_feed_enabled_poll, tx_hz).await;
                                    }
                                    // PAN-246: observe hardware PTT outside the
                                    // command loop, so no key-down waits on it.
                                    if overload_enabled
                                        && message_bus.receive_gain.receiving()
                                        && !ptt_active_poll.load(Ordering::Acquire)
                                    {
                                        let failing = observe_hardware_ptt(
                                            rig_for_polling.as_ref(),
                                            &message_bus.receive_gain,
                                        )
                                        .await
                                        .is_err();
                                        if failing && !overload_ptt_read_failing {
                                            overload_notice(&message_bus, true, "Receive overload guard paused: rig PTT state could not be read; receive windows are not counted until it can.".into()).await;
                                        }
                                        overload_ptt_read_failing = failing;
                                    }
                                    outcome.keeps_poll_ok()
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        };

                        let link_marked_failed = rig_enabled
                            && RigConnState::from_u8(rig_conn_state_poll.load(Ordering::Acquire))
                                == RigConnState::PollingFailed;
                        match startup_aware_transition(
                            poll_health.on_poll(poll_ok),
                            poll_ok,
                            link_marked_failed,
                        ) {
                            RigPollTransition::Steady => {}
                            RigPollTransition::Recovered {
                                from_polling_failed,
                            } => {
                                // Recovered — reflect Connected for a real rig
                                // so a transient blip clears the badge (and,
                                // PAN-115, the TX hard mute).
                                if rig_enabled {
                                    rig_conn_state_poll.store(
                                        RigConnState::Connected.as_u8(),
                                        Ordering::Release,
                                    );
                                    if from_polling_failed {
                                        info!("Rig CAT connection restored — TX re-enabled");
                                        super::tx::emit_diagnostic(
                                            &message_bus,
                                            "rig.cat",
                                            pancetta_core::DiagnosticLevel::Info,
                                            "Rig CAT connection restored — TX re-enabled".into(),
                                            None,
                                        )
                                        .await;
                                    }
                                }
                            }
                            RigPollTransition::PollingFailed => {
                                tx_meter_plan = None;
                                *message_bus.tx_meter_capability.lock().unwrap() = None;
                                warn!(
                                    "Rig polling has failed {} consecutive times -- rigctld may have crashed. \
                                     Check rigctld process and restart Pancetta if needed.",
                                    poll_health.consecutive_failures()
                                );
                                // Surface the degraded state to the TUI badge
                                // and (PAN-115) the TX hard mute.
                                if rig_enabled {
                                    rig_conn_state_poll.store(
                                        RigConnState::PollingFailed.as_u8(),
                                        Ordering::Release,
                                    );
                                    report_rig_error(
                                        &message_bus,
                                        "Rig CAT connection lost (no reply for 5 s) — TX inhibited until it reconnects".into(),
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                }));

                // PTT safety watchdog: force PTT off if a transmission runs
                // longer than expected. FT8 transmissions are 12.64s within a
                // 15s slot, so 14s is a safe ceiling — long enough for any
                // legitimate FT8 TX, short enough to never bleed into the
                // next slot. Catches stuck/crashed pipelines.
                const PTT_SAFETY_TIMEOUT_SECS: u64 = 14;
                // `initial_ptt_on`/`ptt_on_since` are created above the poll
                // task spawn (PAN-251) so the SWR guard sees manual PTT too.

                // Spawn the PTT watchdog as a background task
                let rig_for_watchdog = Arc::clone(&rig_poll);
                let ptt_watchdog_tracker = ptt_on_since.clone();
                let arm_clock_watchdog = arm_clock.clone();
                let ptt_unkey_failed_watchdog = ptt_unkey_failed.clone();
                let overload_watchdog_safety = message_bus_for_connect.receive_gain.clone();
                // PAN-634, PAN-635: the watchdog's acknowledged forced-off clears
                // the keyed level (bit 1), as the command loop's does. The epoch,
                // the enqueue count and the generation guard that clear.
                let gain_tx_gate_watchdog = message_bus_for_connect.gain_tx_gate.clone();
                let gain_tx_epoch_watchdog = message_bus_for_connect.gain_tx_epoch.clone();
                let ptt_sync_gate_watchdog = overload_gate.clone();
                let hamlib_generation_for_gate_clear = hamlib_generation.clone();
                let shutdown_for_watchdog = shutdown.clone();
                let ptt_active_watchdog = ptt_active.clone();
                let ptt_off_unconfirmed_watchdog = ptt_off_unconfirmed.clone();
                let ptt_off_confirmations_watchdog = ptt_off_confirmations.clone();
                let drive_attempt_watchdog =
                    message_bus_for_connect.active_tx_drive_attempt.clone();
                // PAN-19 round-16 review (Codex P1): same reasoning as the
                // poll task's own guard above -- see that comment.
                let hamlib_command_loop_ready_for_watchdog = hamlib_command_loop_ready.clone();
                // PAN-19 round-17 review (Codex P1): "keep readiness
                // cleanup scoped to its Hamlib generation" -- CRITICAL for
                // this specific task: if `teardown_hamlib` can't confirm
                // PTT-off, THIS watchdog is the one retained indefinitely
                // in `hamlib_orphans`, still running (and still holding
                // this guard) across however many FUTURE restarts happen
                // before it's finally aborted. Without generation-tagging,
                // its eventual drop would clobber whatever generation is
                // current AT THAT FUTURE POINT -- see
                // `HamlibLoopReadyGuard`'s doc comment.
                let hamlib_generation_for_watchdog = hamlib_generation.clone();
                let vox_halt_generation_for_watchdog = vox_halt_generation.clone();
                let vox_halt_generation_for_forced_off = vox_halt_generation.clone();
                spawned_handles.push(tokio::spawn(async move {
                    let _watchdog_ready_guard = HamlibLoopReadyGuard::new(
                        hamlib_command_loop_ready_for_watchdog,
                        this_generation,
                        hamlib_generation_for_watchdog,
                    )
                    .with_vox_halt_generation(vox_halt_generation_for_watchdog);
                    let mut watchdog_interval = interval(Duration::from_secs(1));
                    loop {
                        watchdog_interval.tick().await;
                        if shutdown_for_watchdog.load(Ordering::Acquire) {
                            break;
                        }

                        // PAN-272: read the flag under the tracker's lock so
                        // the pair is consistent, and hold that lock until the
                        // PTT-off below completes. A command-loop key-down takes
                        // the same lock before it is admitted and releases it
                        // before its `set_ptt(On)`, so a retry of a failed unkey
                        // either sees that key-down's fresh timer and cleared
                        // flag and stands down, or finishes before the key-down
                        // is sent. It cannot land after a superseding key-down
                        // from this generation's command loop and cut the new
                        // transmission off (PR #612 review).
                        let mut guard = ptt_watchdog_tracker.write().await;
                        let unkey_failed = ptt_unkey_failed_watchdog.load(Ordering::Acquire);
                        // PAN-634, PAN-635: every enqueued key-down bumps this
                        // epoch. One enqueued from here on must keep the keyed
                        // level set (see the `Ok` arm).
                        let gain_tx_epoch_at_lock = gain_tx_epoch_watchdog.load(Ordering::Acquire);

                        if let Some(on_since) = *guard {
                            // PAN-686: sampled under the lock, so a key-down
                            // stamp can never be newer than this reading.
                            let now = arm_clock_watchdog();
                            // PAN-272: a PTT-off the rig rejected is overdue at
                            // once, so the watchdog retries it every tick
                            // instead of waiting for the 14 s ceiling. PAN-686:
                            // keyed time counts on either clock, so a host
                            // suspend the rig was keyed through counts too.
                            let overdue = on_since
                                .overdue(&now, Duration::from_secs(PTT_SAFETY_TIMEOUT_SECS));
                            if overdue || unkey_failed {
                                // PAN-439: a burst the watchdog cuts short never
                                // trains drive. (A rejected unkey is reported after
                                // the worker's delivered release, so this cannot
                                // undo a burst the worker already completed.)
                                if overdue {
                                    if let Ok(mut slot) = drive_attempt_watchdog.lock() {
                                        if let Some(attempt) = slot.take() {
                                            attempt.invalidate();
                                        }
                                    }
                                }
                                // PAN-618: under VOX the waveform itself keys the
                                // radio, and the audio-keyed adapter's release stops
                                // no audio. Cut playback first, without the TX worker.
                                // A watchdog orphaned from an older generation has no
                                // authority over the current generation's audio.
                                if overdue
                                    && hamlib_generation_for_gate_clear.load(Ordering::Acquire)
                                        == this_generation
                                {
                                    super::tx_halt::invalidate_vox_audio(
                                        &vox_halt_generation_for_forced_off,
                                    );
                                }
                                if overdue {
                                    let (awake_ms, with_suspend_ms) = on_since.elapsed_ms(&now);
                                    error!(
                                        "PTT SAFETY WATCHDOG: PTT has been on for >{} seconds -- forcing OFF (keyed {} ms awake, {} ms including suspend)",
                                        PTT_SAFETY_TIMEOUT_SECS, awake_ms, with_suspend_ms
                                    );
                                } else {
                                    error!(
                                        "PTT SAFETY WATCHDOG: retrying a PTT-off the rig did not acknowledge"
                                    );
                                }
                                match rig_for_watchdog
                                    .set_ptt(
                                        pancetta_hamlib::Vfo::Current,
                                        pancetta_hamlib::PttState::Off,
                                    )
                                    .await
                                {
                                    Ok(_) => {
                                        warn!("PTT SAFETY WATCHDOG: PTT forced off successfully");
                                        overload_watchdog_safety.confirmed_off(UtcTimestamp::now().as_millisecond());
                                        // PAN-272: a failed unkey was already delivered,
                                        // so its TX worker guard cleared `ptt_active`.
                                        // A set flag now belongs to the next
                                        // transmission, whose key-down waits on this lock.
                                        if !unkey_failed {
                                            ptt_active_watchdog.store(false, Ordering::Release);
                                        }
                                        confirm_ptt_off(
                                            &ptt_off_unconfirmed_watchdog,
                                            &ptt_off_confirmations_watchdog,
                                            rig_enabled,
                                        );
                                        // Only clear timer on success -- retry on next tick if it fails.
                                        // PAN-272: the lock held since the check means no
                                        // key-down was recorded while `set_ptt` was in flight.
                                        *guard = None;
                                        ptt_unkey_failed_watchdog.store(false, Ordering::Release);
                                        // PAN-635: the rig acknowledged receive, so the
                                        // keyed level (bit 1, set by every key-down
                                        // enqueue) clears here too, as the command
                                        // loop's acknowledged PTT-off does. Without it a
                                        // manual key-down the watchdog forced off still
                                        // reads as keyed, and the next `p` sends PTT-off.
                                        // A key-down enqueued while `set_ptt` was in
                                        // flight keeps the bit (it waits on this lock in
                                        // the command loop before re-asserting it).
                                        // PAN-651: so does any key-down the command
                                        // loop has not taken yet, even one enqueued
                                        // before the epoch read.
                                        // PR #895 review (Codex P1): the clear never drops
                                        // bit 1 for a key-down enqueued meanwhile, even for
                                        // an instant. It runs here, before the tracker lock
                                        // is released, so a recheck waiting on that lock or
                                        // on `ptt_sync_gate` reads the cleared level. The
                                        // gate is only tried, never awaited: the watchdog
                                        // holds the tracker lock, and `retune_for_mode`
                                        // takes the gate and then the tracker. When free,
                                        // holding it keeps gated key-downs and rechecks out
                                        // of the clear.
                                        // PAN-634: skipped in a watchdog orphaned from
                                        // an older generation, whose tracker lock does
                                        // not serialize the current command loop. The
                                        // skip over-reports "keyed", the safe direction.
                                        if hamlib_generation_for_gate_clear
                                            .load(Ordering::Acquire)
                                            == this_generation
                                        {
                                            let _ptt_sync = ptt_sync_gate_watchdog.try_lock();
                                            clear_keyed_level_after_forced_unkey(
                                                &gain_tx_gate_watchdog,
                                                &gain_tx_epoch_watchdog,
                                                gain_tx_epoch_at_lock,
                                                || overload_watchdog_safety.key_down_pending(),
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        error!(
                                            "PTT SAFETY WATCHDOG: failed to force PTT off: {} -- will retry in 1s",
                                            e
                                        );
                                    }
                                }
                            }
                        }
                    }
                }));

                let _ = children_tx.send(HamlibChildren {
                    poll: spawned_handles[0].abort_handle(),
                    watchdog: spawned_handles[1].abort_handle(),
                });

                // Initial connect + PTT-off + frequency-read sequence. Uses
                // `rig` directly (not `rig_poll`) -- both are clones of the
                // same underlying `Arc<dyn RigControl>`, so this is
                // equivalent, but keeps the polling task's own capture
                // (`rig_poll`/`rig_for_polling`) visibly separate from this
                // one-shot startup sequence.
                // PAN-19 round-12 review (Codex P1): tracks whether THIS
                // generation's own startup `set_ptt(Off)` succeeded, so it
                // can be combined with `initial_ptt_on` below into the
                // `ptt_safe_tx` signal that gates aborting an orphaned
                // watchdog retained from a prior failed teardown.
                let mut startup_ptt_off_succeeded = false;
                let mut startup_connected = false;
                match rig.connect().await {
                    Ok(_) => {
                        info!("Rig connected successfully");
                        startup_connected = true;
                        match rig
                            .set_ptt(
                                pancetta_hamlib::Vfo::Current,
                                pancetta_hamlib::PttState::Off,
                            )
                            .await
                        {
                            Ok(()) => {
                                startup_ptt_off_succeeded = true;
                                confirm_ptt_off(
                                    &ptt_off_unconfirmed,
                                    &ptt_off_confirmations,
                                    rig_enabled,
                                );
                            }
                            Err(e) => warn!("Startup PTT-off failed: {e}"),
                        }
                        // Only flag a *real* CAT link as Connected — a mock rig
                        // (rig control disabled) stays NotConnected so the TUI
                        // badge never claims a radio is attached when none is.
                        if rig_enabled {
                            rig_conn_state
                                .store(RigConnState::Connected.as_u8(), Ordering::Release);
                        }
                        // Read the rig's current frequency immediately so we start
                        // on whatever band the radio is already tuned to, rather
                        // than assuming 20m.
                        match rig.get_frequency(pancetta_hamlib::Vfo::Current).await {
                            Ok(freq) => {
                                last_gain_band = pancetta_core::Band::from_frequency(freq);
                                operating_frequency_hz.store(freq, Ordering::Relaxed);
                                info!(
                                    "Rig initial frequency: {} Hz ({:.3} MHz)",
                                    freq,
                                    freq as f64 / 1_000_000.0
                                );
                                report_startup_dial(
                                    &message_bus_for_connect,
                                    mode_dial_real,
                                    freq,
                                    &overload_mode,
                                )
                                .await;
                            }
                            Err(e) => {
                                warn!("Could not read initial rig frequency: {}", e);
                            }
                        }
                    }
                    Err(e) => {
                        error!("Failed to connect to rig: {}. Continuing without.", e);
                        rig_conn_state.store(RigConnState::NotConnected.as_u8(), Ordering::Release);
                        if rig_enabled {
                            report_rig_error(
                                &message_bus_for_connect,
                                format!(
                                    "Rig connect failed ({e}). Check the radio is powered on \
                                     and the USB cable; verify with `pancetta test-rig`, then \
                                     restart pancetta."
                                ),
                            )
                            .await;
                        }
                    }
                }

                // PAN-19 round-12 review (Codex P1): "retain the old
                // watchdog until PTT-off is confirmed". Tell
                // `start_hamlib_component` whether it's now safe to abort
                // an orphaned watchdog retained from a prior failed
                // teardown -- `true` if THIS generation's own startup
                // PTT-off just succeeded above, OR if this generation
                // started with `initial_ptt_on` already `Some` (an
                // already-active PTT tracker with a real timer, so THIS
                // generation's own watchdog -- spawned above -- is already
                // capable of protecting against a stuck key on its own).
                // Neither condition holding means nothing has yet
                // established that PTT is safe for this new generation, so
                // the retained orphan -- possibly the only thing still
                // trying to unkey the radio -- must not be aborted yet.
                let _ = ptt_safe_tx.send(startup_ptt_off_succeeded || initial_ptt_on.is_some());

                // Signal that the initial connect + read sequence is done (or
                // gave up).  The receiver in start_hamlib_component is waiting
                // with a bounded timeout; send errors are harmless (timeout
                // already elapsed).
                let _ = initial_read_tx.send(());

                // PAN-206: observe the rig's split before readiness is
                // published below. The poll loop's first connected tick can
                // be up to 500 ms away, and until then the gate would check
                // a split the rig never reported. An unsupported read keeps
                // today's behavior; the poll loop logs it once. A read that
                // dropped the CAT link marks the link failed (TX hard mute)
                // so readiness cannot let PTT key on an unobserved split;
                // the poll loop clears it on its next successful poll.
                if startup_connected {
                    match reconcile_polled_split(
                        rig.as_ref(),
                        &split_tx_hz_for_startup,
                        &hamlib_command_in_flight,
                        &message_bus_for_connect.split_observation_fence,
                    )
                    .await
                    {
                        SplitPollOutcome::Changed(tx_hz) => {
                            emit_split_status(
                                &message_bus_for_connect,
                                &display_feed_enabled,
                                tx_hz,
                            )
                            .await;
                        }
                        SplitPollOutcome::LinkLost if rig_enabled => {
                            rig_conn_state
                                .store(RigConnState::PollingFailed.as_u8(), Ordering::Release);
                            report_rig_error(
                                &message_bus_for_connect,
                                "Rig CAT link dropped while reading split at startup — \
                                 TX inhibited until it reconnects"
                                    .into(),
                            )
                            .await;
                        }
                        _ => {}
                    }
                }

                // PAN-19 round-8 review (Codex P1, two findings addressed
                // together at this one call site so neither reintroduces an
                // ordering issue against the other):
                //
                // 1) "Set readiness when the late Hamlib loop starts" -- an
                //    earlier version only sent `loop_ready_tx` here and let
                //    `start_hamlib_component`'s caller-side receive (within
                //    its bounded `HAMLIB_LOOP_READY_TIMEOUT`) be the ONLY
                //    place `hamlib_command_loop_ready` got set `true`. If
                //    that bounded wait had already elapsed (dropping the
                //    receiver) by the time we reach this point -- i.e. the
                //    combined ~23s of waits upstream in
                //    `start_hamlib_component` weren't enough -- this send
                //    would have no receiver, and the atomic would NEVER
                //    flip `true`, permanently muting TX (until the NEXT
                //    restart) even once the rig genuinely recovers. Fix:
                //    the atomic's true source of truth is THIS spawned task
                //    setting it directly, right here, independent of
                //    whether anyone is still listening on the oneshot.
                //    `start_hamlib_component`'s own wait/timeout stays only
                //    as a startup-latency signal for logging/classification
                //    (`LoopReadyOutcome`), not as the sole trigger for the
                //    atomic flag anymore.
                //
                // 2) "Verify child liveness before publishing loop
                //    readiness" -- reporting readiness unconditionally here
                //    ignored that the poll/watchdog children could have
                //    ALREADY crashed during the connect/PTT-off/frequency
                //    -read sequence above -- moments before the `while`
                //    loop's own `child_task_crashed` check (its very first
                //    line) would catch exactly that and bail the whole
                //    generation. That left a brief window where TX was
                //    reported ready/un-muted for a generation already about
                //    to die with no command consumer. Fix: reuse the SAME
                //    `child_task_crashed` check the loop uses on its first
                //    iteration -- if a child is already dead, withhold
                //    readiness entirely (neither the oneshot send nor the
                //    atomic flag) and fall straight through to the loop's
                //    own crash-handling bail below. The caller sees this as
                //    `loop_ready_tx` being dropped without sending, i.e.
                //    `LoopReadyOutcome::SenderDropped`, which already (round
                //    -5) correctly bails and keeps TX inhibited.
                // PAN-19 round-11 review (Codex P1): `_hamlib_loop_ready_guard`
                // lives for the rest of this async block (through the
                // `while` loop below, until the block returns/bails/panics)
                // -- when readiness WAS reported, its `Drop` clears
                // `hamlib_command_loop_ready` back to `false` the instant
                // this task ends, for any reason. `None` when readiness was
                // withheld (child already dead, per round-8): the flag was
                // never set true, so there's nothing to clear.
                //
                // PAN-19 round-17 review (Codex P1): "prevent stale
                // readiness after the liveness check". See
                // `publish_loop_readiness_if_children_alive`'s doc comment
                // for the ABA race this closes.
                let _hamlib_loop_ready_guard =
                    if publish_loop_readiness_if_children_alive(&hamlib_command_loop_ready, || {
                        child_task_crashed(
                            || spawned_handles.iter().any(|handle| handle.is_finished()),
                            || shutdown.load(Ordering::Acquire),
                        )
                    }) {
                        let _ = loop_ready_tx.send(());
                        Some(
                            HamlibLoopReadyGuard::new(
                                hamlib_command_loop_ready.clone(),
                                this_generation,
                                hamlib_generation.clone(),
                            )
                            .with_vox_halt_generation(vox_halt_generation),
                        )
                    } else {
                        // Either already dead before the check, or died in
                        // the check-to-store gap -- report nothing.
                        // `loop_ready_tx` drops without sending when this
                        // task ends (via the bail just below);
                        // `hamlib_command_loop_ready` is left/corrected to
                        // `false`.
                        None
                    };

                if message_bus_for_connect.receive_gain.gain_reserved() {
                    // An aborted earlier owner cannot finish its reservation.
                    message_bus_for_connect.receive_gain.fail_gain();
                }
                if startup_ptt_off_succeeded {
                    message_bus_for_connect
                        .receive_gain
                        .confirmed_off(UtcTimestamp::now().as_millisecond());
                }
                let mut overload = ReceiveOverloadRuntime::default();
                overload.sweep_configured = overload_sweep_configured;
                // Process messages
                // PAN-277: the shutdown flag switches the loop into a drain instead of ending it.
                let mut drain: Option<ShutdownDrain> = None;
                loop {
                    if drain.is_none() && shutdown.load(Ordering::Acquire) {
                        info!("Hamlib: shutdown seen; draining queued PTT-off before stopping");
                        drain = Some(ShutdownDrain::new(Instant::now()));
                    }
                    // Read the stop before the queue, so a PTT-off queued before the stop is
                    // always seen by `try_recv` below.
                    let drain_stop_requested =
                        drain.is_some() && hamlib_drain_stop.load(Ordering::Acquire);
                    if drain
                        .as_ref()
                        .is_some_and(|d| d.ceiling_passed(Instant::now()))
                    {
                        warn!("Hamlib: shutdown drain ceiling reached; stopping");
                        break;
                    }

                    if child_task_crashed(
                        || spawned_handles.iter().any(|handle| handle.is_finished()),
                        || shutdown.load(Ordering::Acquire),
                    ) {
                        anyhow::bail!("Hamlib polling or PTT-watchdog child terminated");
                    }
                    match hamlib_rx.try_recv() {
                        Ok(message) => {
                            if let Some(d) = drain.as_ref() {
                                match d.admit(&message.message_type) {
                                    DrainAdmit::Execute => {}
                                    DrainAdmit::DiscardKeyDown => {
                                        message_bus_for_connect.receive_gain.ptt_command_consumed();
                                        warn!("Hamlib: discarding PTT-on queued during shutdown");
                                        continue;
                                    }
                                    DrainAdmit::DiscardRedundantUnkey => {
                                        debug!("Hamlib: PTT-off already confirmed during shutdown drain");
                                        continue;
                                    }
                                    DrainAdmit::Discard => continue,
                                }
                            }

                            if let MessageType::RigControl(ref rig_msg) = message.message_type {
                                match rig_msg {
                                    crate::message_bus::RigControlMessage::SetFrequency {
                                        vfo,
                                        frequency,
                                    } => {
                                        overload_capture_epoch.fetch_add(1, Ordering::AcqRel);
                                        // PAN-35: which VFO this specific
                                        // command targets -- every
                                        // supersession/in-flight-mark check
                                        // below is scoped to just this VFO's
                                        // own tracking, never the other's.
                                        let vfo_enum = frequency_vfo(*vfo);
                                        // PAN-19 round-11/12 review (Codex
                                        // P1): re-check supersession right
                                        // here, at the loop's single
                                        // consumption point, so a stale
                                        // pending command that slipped into
                                        // the channel BEHIND a newer one
                                        // already queued (a race the
                                        // send-time check in
                                        // `deliver_pending_hamlib_state`
                                        // can't see) still gets dropped
                                        // instead of applied.
                                        if is_frequency_superseded(
                                            &message,
                                            vfo_enum,
                                            &last_applied_frequency_id,
                                        ) {
                                            // PAN-19 round-19 review (Codex
                                            // P1): "retire the handoff
                                            // marker when discarding stale
                                            // state" -- if this discarded
                                            // message was the producer's
                                            // own marked handoff, nothing
                                            // else will ever retire its
                                            // increment (the guard that
                                            // normally does that is never
                                            // constructed on this
                                            // `continue` path), so retire
                                            // it here directly.
                                            if take_frequency_producer_mark_if_matching(
                                                &message,
                                                vfo_enum,
                                                &producer_marked_frequency_id,
                                            ) {
                                                hamlib_command_in_flight
                                                    .fetch_sub(1, Ordering::AcqRel);
                                            }
                                            warn!(
                                                target: "rig",
                                                "Discarding a stale SetFrequency command \
                                                 superseded by one already applied"
                                            );
                                            continue;
                                        }
                                        // PAN-252: recheck at the serialized CAT consumer,
                                        // including manual PTT not held by the TX worker.
                                        if message.source == ComponentId::StationAgent
                                            && (ptt_active.load(Ordering::Acquire)
                                                || ptt_on_since.read().await.is_some())
                                        {
                                            if take_frequency_producer_mark_if_matching(
                                                &message,
                                                vfo_enum,
                                                &producer_marked_frequency_id,
                                            ) {
                                                hamlib_command_in_flight
                                                    .fetch_sub(1, Ordering::AcqRel);
                                            }
                                            warn!(target: "rig", "Discarding a remote SetFrequency while the rig is keyed (PAN-252)");
                                            continue;
                                        }
                                        // PAN-19 round-15 review (Codex P1):
                                        // "keep TX muted until restored rig
                                        // state is applied". Only record
                                        // this message's id as applied
                                        // (`record_applied`) once
                                        // `set_frequency` has actually
                                        // SUCCEEDED -- recording it
                                        // unconditionally beforehand (the
                                        // pre-round-15 behavior) could mark
                                        // a still-wrong rig state as
                                        // "applied", wrongly superseding a
                                        // still-correct pending item. On
                                        // failure, (re)populate the pending
                                        // slot so the PTT gate stays closed
                                        // and the round-10 polling retry
                                        // gets another real attempt at the
                                        // CAT command -- not just a resend
                                        // of a message already consumed off
                                        // the channel. `finish_rig_command`
                                        // is the shared post-I/O step both
                                        // arms use.
                                        //
                                        // PAN-19 round-16 review (Codex
                                        // P1): "keep restored rig state
                                        // pending through CAT application".
                                        // `_in_flight_guard` marks
                                        // `hamlib_command_in_flight` true
                                        // for exactly the duration of the
                                        // I/O call below -- a PTT-on gated
                                        // through `tx_hard_mute_reason`
                                        // WHILE this await is in flight
                                        // must see the rig's state as not
                                        // yet confirmed, even though the
                                        // pending slot itself may already
                                        // be empty (cleared at hand-off
                                        // time by `deliver_pending_hamlib_state`,
                                        // before this call even started).
                                        let io_ok = {
                                            // PAN-19 round-19 review (Codex
                                            // P1): if this message was the
                                            // producer's own marked
                                            // handoff, ADOPT its existing
                                            // increment (don't add a
                                            // second one) -- otherwise this
                                            // is a fresh send with nothing
                                            // to adopt, so count it
                                            // ourselves.
                                            let _in_flight_guard =
                                                if take_frequency_producer_mark_if_matching(
                                                    &message,
                                                    vfo_enum,
                                                    &producer_marked_frequency_id,
                                                ) {
                                                    HamlibCommandInFlightGuard::adopt(
                                                        hamlib_command_in_flight.clone(),
                                                    )
                                                } else {
                                                    HamlibCommandInFlightGuard::new(
                                                        hamlib_command_in_flight.clone(),
                                                    )
                                                };
                                            // A front-panel QSY is observation only, but it
                                            // changes the old band for this commanded retune.
                                            if matches!(
                                                vfo_enum,
                                                pancetta_hamlib::Vfo::Current
                                                    | pancetta_hamlib::Vfo::A
                                            ) {
                                                last_gain_band = gain_band_before_retune(
                                                    rig_poll.as_ref(),
                                                    vfo_enum,
                                                    last_gain_band,
                                                )
                                                .await;
                                            }
                                            let gain_crossing = matches!(
                                                vfo_enum,
                                                pancetta_hamlib::Vfo::Current
                                                    | pancetta_hamlib::Vfo::A
                                            ) && gain_band_crossing(
                                                last_gain_band,
                                                pancetta_core::Band::from_frequency(*frequency),
                                            );
                                            let _capture_guard = gain_crossing.then(|| {
                                                ReceiveGainCaptureGuard::new(
                                                    receive_gain_epoch.clone(),
                                                )
                                            });
                                            match rig_poll.set_frequency(vfo_enum, *frequency).await
                                            {
                                                Ok(()) => {
                                                    // Only the receive VFO changes receive gain. Retry
                                                    // delivery re-enters this same serialized arm.
                                                    if matches!(
                                                        vfo_enum,
                                                        pancetta_hamlib::Vfo::Current
                                                            | pancetta_hamlib::Vfo::A
                                                    ) {
                                                        apply_receive_gain_preset(
                                                            rig_poll.as_ref(),
                                                            &receive_gain_config,
                                                            &mut last_gain_band,
                                                            *frequency,
                                                        )
                                                        .await;
                                                    }
                                                    true
                                                }
                                                Err(e) => {
                                                    error!("Failed to set frequency: {}", e);
                                                    false
                                                }
                                            }
                                        };
                                        finish_frequency_command(
                                            io_ok,
                                            &message,
                                            vfo_enum,
                                            &last_applied_frequency_id,
                                            &hamlib_pending_frequency_for_loop,
                                        );
                                    }
                                    crate::message_bus::RigControlMessage::SetPtt { state } => {
                                        // PAN-272: a key-down holds the watchdog
                                        // tracker's lock from before admission until
                                        // its tracker update, so it waits for a
                                        // watchdog PTT-off already in flight instead
                                        // of being cut off by it (see the watchdog).
                                        // Taken before `ptt_command_consumed`, so that
                                        // PTT-off's `confirmed_off` still sees this key
                                        // as pending. Every `continue` below drops it.
                                        let keydown_tracker = if *state {
                                            Some(ptt_on_since.write().await)
                                        } else {
                                            None
                                        };
                                        if *state {
                                            message_bus_for_connect
                                                .receive_gain
                                                .ptt_command_consumed();
                                        }
                                        if *state && !message_bus_for_connect.data_mode.is_ready() {
                                            warn!("Discarding PTT-on: rig data mode is not ready");
                                            continue;
                                        }
                                        // Revalidate queued key-downs at the rig owner too.
                                        // Since PAN-651 an acknowledged earlier unkey keeps
                                        // the reservation while this key-down is pending, so
                                        // re-asserting bit 1 is a backstop for the gain-sweep
                                        // restore's `store(0)`. The bit-0 check still discards
                                        // a key-down that a receive-gain transition overtook.
                                        if *state
                                            && gain_tx_gate
                                                .fetch_update(
                                                    Ordering::AcqRel,
                                                    Ordering::Acquire,
                                                    |value| {
                                                        if value & 1 == 0 {
                                                            Some(value | 2)
                                                        } else {
                                                            None
                                                        }
                                                    },
                                                )
                                                .is_err()
                                        {
                                            warn!(
                                                "Discarding PTT-on during receive-gain transition"
                                            );
                                            continue;
                                        }
                                        if *state && tx_restart_inhibit.load(Ordering::Acquire) != 0
                                        {
                                            warn!(
                                                "Discarding PTT-on while Hamlib restart inhibit is active"
                                            );
                                            continue;
                                        }
                                        if *state
                                            && !message_bus_for_connect
                                                .receive_gain
                                                .hardware_ptt_on(
                                                    UtcTimestamp::now().as_millisecond(),
                                                )
                                        {
                                            continue;
                                        }
                                        // Update PTT watchdog tracker. A key-down arms it
                                        // before the CAT call, so a key-down whose
                                        // `set_ptt(On)` fails is still watched. PAN-272: an
                                        // unkey leaves it armed here; only the rig's `Ok`
                                        // below clears it.
                                        if let Some(mut guard) = keydown_tracker {
                                            // PAN-272: a key-down after a failed unkey
                                            // supersedes it with a fresh timer, so the new
                                            // transmission does not inherit the old,
                                            // expired deadline. The swap runs on every
                                            // accepted key-down, never behind a
                                            // short-circuit. Duplicate key-downs still
                                            // cannot extend a live timer.
                                            let stale =
                                                ptt_unkey_failed.swap(false, Ordering::AcqRel);
                                            if guard.is_none() || stale {
                                                *guard = Some(KeyedSince::at(arm_clock()));
                                                debug!("PTT watchdog: PTT ON, timer started");
                                            }
                                        }
                                        // PAN-272: a confirmation that races a failing
                                        // unkey (the watchdog's) must win, as in teardown.
                                        let confirms_before =
                                            ptt_off_confirmations.load(Ordering::SeqCst);

                                        let ptt = if *state {
                                            pancetta_hamlib::PttState::On
                                        } else {
                                            pancetta_hamlib::PttState::Off
                                        };
                                        match rig_poll
                                            .set_ptt(pancetta_hamlib::Vfo::Current, ptt)
                                            .await
                                        {
                                            Ok(()) => {
                                                info!(
                                                    target: "pancetta::tx.ptt",
                                                    "rig set_ptt {} OK",
                                                    if *state { "ON" } else { "OFF" }
                                                );
                                                if *state {
                                                    if let Ok(mut slot) = message_bus_for_connect
                                                        .active_tx_drive_attempt
                                                        .lock()
                                                    {
                                                        if let Some(old) = slot.take() {
                                                            old.stop();
                                                        }
                                                        if let Some(attempt) =
                                                            message.tx_drive_attempt.as_ref()
                                                        {
                                                            attempt.confirm();
                                                            *slot = Some(attempt.clone());
                                                        }
                                                    }
                                                } else if let Ok(mut slot) = message_bus_for_connect
                                                    .active_tx_drive_attempt
                                                    .lock()
                                                {
                                                    if let Some(attempt) = slot.take() {
                                                        attempt.stop();
                                                    }
                                                }
                                                if !*state {
                                                    if let Some(d) = drain.as_mut() {
                                                        d.unkey_confirmed = true;
                                                    }
                                                    message_bus_for_connect
                                                        .receive_gain
                                                        .confirmed_off(
                                                            UtcTimestamp::now().as_millisecond(),
                                                        );
                                                    // PAN-651: keep the keyed level while a
                                                    // key-down is queued behind this PTT-off.
                                                    clear_keyed_level_after_acknowledged_unkey(
                                                        &gain_tx_gate,
                                                        &message_bus_for_connect.gain_tx_epoch,
                                                        || {
                                                            message_bus_for_connect
                                                                .receive_gain
                                                                .key_down_pending()
                                                        },
                                                    );
                                                    confirm_ptt_off(
                                                        &ptt_off_unconfirmed,
                                                        &ptt_off_confirmations,
                                                        rig_enabled,
                                                    );
                                                    // PAN-272: the rig acknowledged the
                                                    // unkey, so the watchdog can stand down.
                                                    let mut guard = ptt_on_since.write().await;
                                                    *guard = None;
                                                    ptt_unkey_failed
                                                        .store(false, Ordering::Release);
                                                    debug!("PTT watchdog: PTT OFF confirmed, timer cleared");
                                                }
                                            }
                                            Err(e) => {
                                                error!("Failed to set PTT: {}", e);
                                                if !*state {
                                                    // PAN-272: the radio may still be keyed.
                                                    // Keep the tracker and its original
                                                    // key-down time, make the watchdog retry
                                                    // on its next tick, and raise the
                                                    // readiness strip's PTT blocker. With no
                                                    // tracker there is no evidence the rig is
                                                    // keyed: no key-down was recorded, or the
                                                    // watchdog already confirmed an unkey.
                                                    let armed = {
                                                        let guard = ptt_on_since.write().await;
                                                        let armed = guard.is_some();
                                                        if armed {
                                                            ptt_unkey_failed
                                                                .store(true, Ordering::Release);
                                                        }
                                                        armed
                                                    };
                                                    if armed {
                                                        latch_ptt_off_unconfirmed_unless_confirmed_since(
                                                            &ptt_off_unconfirmed,
                                                            &ptt_off_confirmations,
                                                            confirms_before,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    crate::message_bus::RigControlMessage::GetReceiveGain {
                                        frequency,
                                        request_id,
                                    } => {
                                        let response = match read_receive_gain(rig_poll.as_ref(), *frequency).await {
                                            Ok((preamp_db, att_db)) => crate::message_bus::RigControlMessage::ReceiveGainResponse {
                                                frequency: *frequency, request_id: *request_id, preamp_db, att_db,
                                            },
                                            Err(error) => crate::message_bus::RigControlMessage::ReceiveGainError {
                                                frequency: *frequency, request_id: *request_id, error: error.to_string(),
                                            },
                                        };
                                        let reply = ComponentMessage::new(
                                            ComponentId::Hamlib,
                                            message.source,
                                            MessageType::RigControl(response),
                                            Instant::now(),
                                        );
                                        let _ = message_bus_for_connect.send_message(reply).await;
                                    }
                                    crate::message_bus::RigControlMessage::SetSplit {
                                        enabled,
                                        tx_frequency,
                                    } => {
                                        overload_capture_epoch.fetch_add(1, Ordering::AcqRel);
                                        // PAN-19 round-11/12 review (Codex
                                        // P1): same consumption-time
                                        // supersession re-check as
                                        // SetFrequency above.
                                        if is_superseded(&message, &last_applied_split_id) {
                                            // PAN-19 round-19 review (Codex
                                            // P1): same "retire the
                                            // producer's mark on discard"
                                            // reasoning as SetFrequency
                                            // above.
                                            if take_producer_mark_if_matching(
                                                &message,
                                                &producer_marked_split_id,
                                            ) {
                                                hamlib_command_in_flight
                                                    .fetch_sub(1, Ordering::AcqRel);
                                            }
                                            warn!(
                                                target: "rig",
                                                "Discarding a stale SetSplit command superseded \
                                                 by one already applied"
                                            );
                                            continue;
                                        }
                                        // PAN-19 round-15 review (Codex P1):
                                        // "keep TX muted until restored rig
                                        // state is applied". `split_applied`
                                        // aggregates BOTH underlying CAT
                                        // calls when enabling split
                                        // (`set_split_freq` + `set_split`)
                                        // -- either failing means the rig's
                                        // split state is NOT what this
                                        // message intended, so the message
                                        // is not recorded as applied and
                                        // gets (re)queued for the round-10
                                        // retry instead, exactly like
                                        // SetFrequency above.
                                        // PAN-19 round-16 review (Codex
                                        // P1): "keep restored rig state
                                        // pending through CAT application"
                                        // -- same `_in_flight_guard`
                                        // reasoning as SetFrequency above,
                                        // bracketing BOTH underlying CAT
                                        // calls (`set_split_freq` +
                                        // `set_split`) when enabling.
                                        let split_applied = {
                                            // PAN-19 round-19 review (Codex
                                            // P1): adopt the producer's
                                            // existing increment if this
                                            // is its marked handoff, same
                                            // reasoning as SetFrequency
                                            // above.
                                            let _in_flight_guard = if take_producer_mark_if_matching(
                                                &message,
                                                &producer_marked_split_id,
                                            ) {
                                                HamlibCommandInFlightGuard::adopt(
                                                    hamlib_command_in_flight.clone(),
                                                )
                                            } else {
                                                HamlibCommandInFlightGuard::new(
                                                    hamlib_command_in_flight.clone(),
                                                )
                                            };
                                            if *enabled {
                                                let freq_result =
                                                    rig_poll.set_split_freq(*tx_frequency).await;
                                                if let Err(e) = &freq_result {
                                                    warn!(target: "rig.split", "set_split_freq failed: {}", e);
                                                }
                                                let on_result = rig_poll
                                                    .set_split(true, pancetta_hamlib::Vfo::B)
                                                    .await;
                                                match &on_result {
                                                    Ok(()) => info!(
                                                        target: "rig.split",
                                                        "split ON, TX {} Hz",
                                                        tx_frequency
                                                    ),
                                                    Err(e) => warn!(
                                                        target: "rig.split",
                                                        "set_split(on) failed: {}",
                                                        e
                                                    ),
                                                }
                                                freq_result.is_ok() && on_result.is_ok()
                                            } else {
                                                match rig_poll
                                                    .set_split(false, pancetta_hamlib::Vfo::A)
                                                    .await
                                                {
                                                    Ok(()) => {
                                                        info!(target: "rig.split", "split OFF");
                                                        true
                                                    }
                                                    Err(e) => {
                                                        warn!(target: "rig.split", "set_split(off) failed: {}", e);
                                                        false
                                                    }
                                                }
                                            }
                                        };
                                        finish_rig_command(
                                            split_applied,
                                            &message,
                                            &last_applied_split_id,
                                            &hamlib_pending_split_for_loop,
                                        );
                                    }
                                    crate::message_bus::RigControlMessage::RetuneForMode {
                                        from,
                                        to,
                                        generation,
                                    } => {
                                        if !rig_enabled {
                                            // No CAT: nothing to retune or report.
                                            continue;
                                        }
                                        let request = super::mode_dial::RetuneRequest {
                                            from: *from,
                                            to: *to,
                                            generation: *generation,
                                        };
                                        let outcome = retune_for_mode(
                                            rig_poll.as_ref(),
                                            request,
                                            message.timestamp,
                                            &message_bus_for_connect,
                                            &overload_gate,
                                            &overload_mode,
                                            &ptt_active,
                                            &ptt_on_since,
                                            &shutdown,
                                            &mode_dial_tx_qsos,
                                            &hamlib_command_in_flight,
                                            &overload_capture_epoch,
                                            &split_tx_hz_for_startup,
                                            &hamlib_pending_frequency_for_loop,
                                            &last_freq_command_for_retune,
                                            &operating_frequency_hz,
                                        )
                                        .await;
                                        if let super::mode_dial::RetuneOutcome::Retuned {
                                            to_hz,
                                            ..
                                        } = outcome
                                        {
                                            last_gain_band =
                                                pancetta_core::Band::from_frequency(to_hz);
                                            // The PTT gate is released. Off the
                                            // command loop, so a busy operator
                                            // lock never stalls CAT.
                                            let operator =
                                                mode_dial_operator_watch.borrow().clone();
                                            if let Some(operator) = operator {
                                                tokio::spawn(async move {
                                                    operator
                                                        .lock()
                                                        .await
                                                        .invalidate_band_scoped_state();
                                                });
                                            }
                                        }
                                        report_retune_outcome(
                                            &message_bus_for_connect,
                                            request,
                                            outcome,
                                        )
                                        .await;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) if drain.is_some() => {
                            if drain_stop_requested {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }

                        Err(crossbeam_channel::TryRecvError::Empty) => {
                            if overload_enabled && rig_enabled {
                                overload
                                    .tick(
                                        &rig_poll,
                                        &message_bus_for_connect,
                                        &overload_measurements,
                                        &overload_connection,
                                        &overload_capture_epoch,
                                        &operating_frequency_hz,
                                        &overload_mode,
                                        &ptt_active,
                                        &overload_gate,
                                        &hamlib_command_in_flight,
                                        &overload_tx_policy,
                                        overload_parity,
                                        overload_lead_ms,
                                        &shutdown,
                                    )
                                    .await;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                    }
                }

                // Cancel spawned polling/watchdog tasks on shutdown
                for handle in spawned_handles {
                    handle.abort();
                }

                info!("Hamlib component stopped");
                Ok(())
            })
        };

        let hamlib_abort = hamlib_handle.abort_handle();
        self.named_task_handles
            .push((ComponentId::Hamlib, hamlib_handle));

        // On the rig-enabled path: block here (bounded) until the spawned task
        // has completed its initial connect + get_frequency sequence.  This
        // guarantees that `operating_frequency_hz` is non-zero before
        // `start_qso_component` runs, so a QSO that completes in the first
        // slot logs the correct band.
        //
        // On the mock / rig-disabled path: the receiver fires immediately after
        // the spawned task calls `initial_read_tx.send(())`, so there's no
        // meaningful delay.
        //
        // If the rig is slow or absent the timeout fires, we log a warning and
        // carry on — the poll loop (every 500 ms) will catch up; only the first
        // few seconds of operation could stamp band=0.
        //
        // PAN-5 verify fix (hamlib.rs restart handshake race): this wait is NOT
        // gated on `first_start`. teardown_hamlib() never clears self.rig_handle,
        // so first_start is false on every restart — gating this wait on it meant
        // a restart fell straight through to the children_rx wait below with only
        // its hardcoded 1s timeout, no time for the spawned task's connect()
        // (RigctldClient budgets 5000ms + retries) + set_ptt(Off) + get_frequency()
        // to complete. That guaranteed the 1s timeout fired on every restart,
        // aborting the task and bail!-ing startup — on exactly the condition
        // (rig/rigctld unreachable) a Hamlib restart exists to recover from.
        // Waiting here on every start means children_tx.send has typically
        // already fired (or is about to) by the time the 1s children_rx wait
        // below runs, regardless of first_start.
        if rig_enabled {
            match tokio::time::timeout(RIG_INITIAL_READ_TIMEOUT, initial_read_rx).await {
                Ok(_) => {
                    info!(
                        target: "rig",
                        "Rig initial frequency read complete before QSO pipeline start"
                    );
                }
                Err(_) => {
                    warn!(
                        target: "rig",
                        "Rig frequency not read within {}s at startup — band may be wrong \
                         until the rig responds or you press a band key",
                        RIG_INITIAL_READ_TIMEOUT.as_secs()
                    );
                }
            }
        }

        self.hamlib_children = Some(
            match tokio::time::timeout(Duration::from_secs(1), children_rx).await {
                Ok(Ok(children)) => children,
                Ok(Err(_)) => {
                    hamlib_abort.abort();
                    anyhow::bail!("Hamlib task exited before publishing child teardown handles");
                }
                Err(_) => {
                    hamlib_abort.abort();
                    anyhow::bail!("Hamlib child teardown handles were not published within 1s");
                }
            },
        );

        // PAN-19 HIGH follow-up (round 3, Codex P1): don't return (and thus
        // don't let the caller's `TxInhibitGuard` release) until the
        // message loop has actually confirmed it can consume commands, or
        // this generous, NON-fatal timeout elapses -- see
        // `HAMLIB_LOOP_READY_TIMEOUT`'s doc comment for the full reasoning.
        // In the common case (rig responded before/around
        // `RIG_INITIAL_READ_TIMEOUT` above already elapsed, or the mock/
        // disabled-rig path) `loop_ready_tx` has already fired by now, so
        // this resolves immediately with no added latency. NEVER bail/fail
        // here on timeout -- a slow rig must still start up successfully;
        // it just means TX stays inhibited a little longer than ideal,
        // which is the safe direction to be wrong in.
        // PAN-19 round-8 review (Codex P1): `hamlib_command_loop_ready` is
        // no longer set from here at all -- the spawned task itself is now
        // the sole source of truth (it sets the atomic directly, right
        // before sending `loop_ready_tx`, guarded by its own
        // `child_task_crashed` check; see that call site above). Setting
        // it AGAIN here on `Ready` would just be a redundant (harmless,
        // but confusing) second writer of the same value; setting it
        // unconditionally on the `!rig_enabled` path (an earlier version
        // did both) could actually be WRONG -- it would report readiness
        // before the spawned task's own liveness check has necessarily
        // run. This wait now exists purely as a startup-latency signal for
        // logging/classification, not as a trigger for the atomic flag.
        if rig_enabled {
            // PAN-19 round-5 review (Codex P1): see `classify_loop_ready`'s
            // doc comment for why the three outcomes are handled
            // differently. `SenderDropped` (the generation is provably
            // dead, OR the spawned task's own child-liveness check withheld
            // readiness per round-8 above) mirrors `children_rx`'s own
            // `Ok(Err(_))` arm just above and bails the same way; that
            // propagates through `restart_component`'s `Err(e)` branch in
            // `health.rs`, where `TxInhibitGuard` is leaked (PAN-19 MEDIUM
            // #3) rather than released for a generation that was never
            // alive to consume anything. `self.hamlib_children`/
            // `self.rig_handle` are left set to this (now-dead)
            // generation's stale values on that path; that's fine --
            // `hamlib_handle` is already registered in `named_task_handles`,
            // so the supervisor's own next `check_task_handles` tick will
            // notice it finished, run `teardown_hamlib()` to clean up
            // properly, and dispatch a fresh restart through the normal
            // crash-recovery path. `TimedOut` stays the soft, non-bailing
            // path -- a slow rig must never hard-fail startup (the
            // regression the HIGH fix closed, which must stay closed) --
            // and, per round-8, no longer needs to do anything to the
            // atomic flag either: the spawned task will have already set
            // it (or not) by the time it actually reaches its loop,
            // independent of whether this wait is still listening.
            match classify_loop_ready(
                tokio::time::timeout(HAMLIB_LOOP_READY_TIMEOUT, loop_ready_rx).await,
            ) {
                LoopReadyOutcome::Ready => {
                    info!(target: "rig", "Hamlib message loop ready to consume commands");
                }
                LoopReadyOutcome::SenderDropped => {
                    hamlib_abort.abort();
                    anyhow::bail!(
                        "Hamlib task exited before its message loop could confirm readiness"
                    );
                }
                LoopReadyOutcome::TimedOut => {
                    warn!(
                        target: "rig",
                        "Hamlib message loop not confirmed ready within an additional {}s -- \
                         proceeding anyway; a queued PTT command may be processed late, and \
                         PTT stays gated at TX key-time until the loop confirms readiness",
                        HAMLIB_LOOP_READY_TIMEOUT.as_secs()
                    );
                }
            }
        }

        // PAN-19 round-5 review (Codex P1): deliver any `SetFrequency`/
        // `SetSplit` command a PRIOR generation's teardown couldn't
        // replay (see `replay_or_fallback`) to THIS generation now that
        // its message loop has either confirmed readiness or we're
        // proceeding best-effort past `HAMLIB_LOOP_READY_TIMEOUT` -- in
        // both cases `hamlib_tx` is a fresh channel the new loop will
        // drain, so a `try_send` here either lands immediately or sits
        // ready for the loop to pick up. Not reached on the
        // `LoopReadyOutcome::SenderDropped` bail path above (this
        // generation is dead; the pending item stays queued for the NEXT
        // restart attempt instead), nor on the mock/disabled-rig path's
        // own equally-fast startup -- called unconditionally here so
        // both get it. PAN-19 round-10 review (Codex P1): this is only
        // the FIRST attempt for this generation -- the Hamlib polling
        // task's own tick loop (see its spawn above) retries this every
        // ~500ms for the rest of the generation's lifetime, so a command
        // that finds the brand-new channel momentarily full right here
        // isn't stranded until the next restart.
        deliver_pending_hamlib_state(
            &self.hamlib_pending_frequency,
            &self.hamlib_pending_split,
            &last_applied_frequency_id_for_start,
            &last_applied_split_id_for_start,
            &hamlib_tx,
            &self.hamlib_command_in_flight,
            &producer_marked_frequency_id_for_start,
            &producer_marked_split_id_for_start,
        );

        // PAN-19 MEDIUM #2 (round 1) + round-12 review (Codex P1) "retain
        // the old watchdog until PTT-off is confirmed": `teardown_hamlib`
        // only drains+aborts `hamlib_orphans` at the START of the NEXT
        // teardown call. A watchdog orphaned by a teardown whose 3 PTT-off
        // attempts all failed (see `teardown_hamlib` below) would
        // otherwise survive past THIS successful restart, holding a stale
        // `ptt_on_since` from the OLD generation -- so it's tempting to
        // abort it as soon as this new generation's children are
        // published. But round-1's original fix did exactly that
        // unconditionally, and round-12 found the real gap: publishing
        // children only means the new poll/watchdog tasks exist, NOT that
        // PTT is confirmed safe -- the new generation's own startup
        // PTT-off (see `ptt_safe_tx.send` above) hasn't necessarily run or
        // succeeded yet, and if the TX worker had already cleared
        // `ptt_active` after queueing an unconsumed unkey, the new
        // watchdog could start with no active timer either. Aborting the
        // retained orphan in that scenario would remove the only task
        // still trying to unkey a physically-keyed radio.
        //
        // Only pay for the wait when there's actually an orphan to
        // protect -- ordinary startups (no prior failed teardown) skip it
        // entirely, so this adds no latency to the common case.
        if !self.hamlib_orphans.is_empty() {
            let confirmed_safe = orphan_safe_to_abort(
                tokio::time::timeout(RIG_INITIAL_READ_TIMEOUT, ptt_safe_rx).await,
            );
            // PAN-19 round-17 review (Codex P1): "recheck watchdog
            // liveness before releasing the orphan". `confirmed_safe`
            // above is a BUFFERED signal that can go stale between when
            // it was sent and now -- re-verify the replacement
            // watchdog's liveness FRESH, immediately before acting on
            // it, rather than trusting only the earlier confirmation.
            let replacement_watchdog_alive = self
                .hamlib_children
                .as_ref()
                .is_some_and(|children| !children.watchdog.is_finished());
            if orphan_release_is_safe(confirmed_safe, replacement_watchdog_alive) {
                for orphan in self.hamlib_orphans.drain(..) {
                    orphan.abort();
                }
            } else {
                warn!(
                    target: "rig",
                    "Hamlib restart: retaining {} orphaned PTT watchdog(s) from a prior \
                     failed teardown -- the new generation hasn't confirmed PTT-off is safe \
                     yet (or its replacement watchdog is no longer alive to act on it); will \
                     retry at the next teardown or restart",
                    self.hamlib_orphans.len()
                );
            }
        }

        info!("Hamlib component started");
        Ok(())
    }
}

/// A live rig-config-switch request (PAN-59), routed from the TUI
/// command-relay task (which only holds cloned `Arc`/channel handles, never
/// `&mut ApplicationCoordinator`) into `run_main_loop` (the only place that
/// already holds `&mut self` in a loop). See
/// `docs/superpowers/specs/2026-09-02-pan-59-live-rig-switch-design.md`.
pub struct HamlibReconnectRequest {
    pub respond: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
}

/// PAN-59 final-review fix (I-1a): thin wrapper the TUI command-relay task
/// (`tui_relay.rs`'s `TuiCommand::SelectRig` arm) can call to validate a rig
/// model BEFORE persisting anything or requesting a live reconnect.
/// Without this, an unrecognized `rig.model` string was silently persisted
/// and `start_hamlib_component` would fall through to build a
/// `RigctldClient` pointing at a port nothing is listening on, still
/// reporting success.
///
/// This defers to the same recognized-model table `start_hamlib_component`
/// itself uses ([`ApplicationCoordinator::hamlib_model_id`]), so the two
/// can never silently disagree. (PAN-331 removed the `pancetta-hamlib`
/// feature, so rig control is always compiled in.)
pub(crate) fn model_recognized(model: &str) -> bool {
    super::ApplicationCoordinator::hamlib_model_id(model).is_some()
}

impl super::ApplicationCoordinator {
    pub(crate) async fn start_deferred_rigctld(&mut self) {
        if !self.rigctld_start_deferred
            || self.shutdown_signal.load(Ordering::Acquire)
            || self.ptt_active.load(Ordering::Acquire)
            || self.ptt_line.unreleased_device().is_some()
        {
            return;
        }
        info!("Previous PTT line confirmed low; starting deferred managed rigctld");
        self.rigctld_start_deferred = false;
        let (respond, response) = tokio::sync::oneshot::channel();
        self.handle_hamlib_reconnect_request(HamlibReconnectRequest { respond })
            .await;
        if let Ok(Err(error)) = response.await {
            warn!("Deferred managed rigctld start failed: {error:#}");
        }
    }

    /// PAN-611: recover rig control after the managed rigctld child exited
    /// mid-session. Runs on every 5 s health tick of the supervised main
    /// loop. An external rigctld (no tracked child) never enters this path.
    ///
    /// Each tick: detect a confirmed exit of the tracked child (one WARN per
    /// dead child); complete a recovery once CAT answers a running child
    /// (pays back leaked TX inhibits, one INFO); otherwise respawn through
    /// [`Self::handle_hamlib_reconnect_request`], the supervised restart
    /// that holds the TX inhibit, tears down (PTT-off) and kills the old
    /// child before spawning. A respawn is refused while PTT is active,
    /// while a previous PTT line is not confirmed low, and once the shared
    /// Hamlib [`super::restart_budget::RestartBudget`] (5 per 10 minutes)
    /// refuses: then rig control is reported failed and TX stays inhibited
    /// until an explicit reconnect succeeds.
    pub(crate) async fn recover_dead_managed_rigctld(&mut self) {
        if self.shutdown_signal.load(Ordering::Acquire) {
            return;
        }
        let mock_rig = std::env::var("PANCETTA_MOCK_RIG")
            .map(|v| v.to_lowercase() == "true" || v == "1")
            .unwrap_or(false);
        if mock_rig || !self.config.read().await.rig.interface.enabled {
            return;
        }

        // Detection. A poisoned lock still reads the child (as
        // `managed_rigctld_exited` does), so a dead one is always seen.
        if let Some(child) = self.rigctld_process.as_ref() {
            let status = child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_wait();
            match status {
                Ok(Some(status)) => {
                    let recovery = self
                        .managed_rigctld_recovery
                        .get_or_insert_with(Default::default);
                    if !recovery.warned {
                        recovery.warned = true;
                        warn!(
                            "Managed rigctld exited ({status}) — recovering rig control automatically"
                        );
                        crate::coordinator::tx::emit_diagnostic(
                            &self.message_bus,
                            "hamlib",
                            pancetta_core::DiagnosticLevel::Warn,
                            format!(
                                "Managed rigctld exited ({status}) — recovering rig control \
                                 automatically"
                            ),
                            None,
                        )
                        .await;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    debug!("Cannot read the managed rigctld status: {e}");
                    return;
                }
            }
        }
        let Some(recovery) = self.managed_rigctld_recovery else {
            return;
        };

        // Completion: CAT answers a running child, or a listener the
        // restart adopted (no tracked child). Covers a respawn whose CAT
        // confirm ran out (a slow bind leaked one TX inhibit; the poll
        // loop's redial has since reached the new child) and any other
        // restart that replaced the dead child, even after the budget ran
        // out. A dead child stays tracked until a restart kills it, so this
        // never fires for the child that died.
        let child_running = self
            .rigctld_process
            .as_deref()
            .is_some_and(super::ptt_line::managed_rigctld_running);
        let cat_up = self.rig_conn_state.load(Ordering::Acquire) == RigConnState::Connected.as_u8()
            && self.hamlib_command_loop_ready.load(Ordering::Acquire);
        if cat_up && (child_running || self.rigctld_process.is_none()) {
            self.finish_managed_rigctld_recovery().await;
            return;
        }
        if recovery.exhausted || child_running {
            return;
        }

        // Attempt. The deferred-start path owns a spawn waiting on a PTT
        // line; it runs first on the same tick.
        if self.rigctld_start_deferred
            || self.ptt_active.load(Ordering::Acquire)
            || self.ptt_line.unreleased_device().is_some()
        {
            return;
        }
        let now = Instant::now();
        if !self.restart_budget.may_restart(ComponentId::Hamlib, now) {
            error!(
                "Hamlib restarted too many times — rig control failed, needs manual recovery \
                 (re-apply the rig or restart pancetta)"
            );
            self.component_status
                .write()
                .await
                .entry(ComponentId::Hamlib)
                .or_insert_with(super::ComponentStatus::new_running);
            self.report_restart_budget_exhausted(
                ComponentId::Hamlib,
                "restarted too many times — rig control failed, needs manual recovery",
            )
            .await;
            // Terminal until an explicit reconnect succeeds: keep TX
            // inhibited regardless of link state (supervisor parity).
            let tx_inhibit = super::health::TxInhibitGuard::for_component(
                ComponentId::Hamlib,
                self.tx_restart_inhibit.clone(),
            );
            self.hamlib_leaked_tx_inhibits += 1;
            std::mem::forget(tx_inhibit);
            if let Some(recovery) = self.managed_rigctld_recovery.as_mut() {
                recovery.exhausted = true;
            }
            return;
        }
        self.restart_budget
            .record_attempt_and_backoff(ComponentId::Hamlib, now);
        if let Some(recovery) = self.managed_rigctld_recovery.as_mut() {
            // The next child's exit gets its own WARN.
            recovery.warned = false;
        }
        info!("Restarting rig control: spawning a new managed rigctld");
        let (respond, response) = tokio::sync::oneshot::channel();
        self.handle_hamlib_reconnect_request(HamlibReconnectRequest { respond })
            .await;
        if let Ok(Err(error)) = response.await {
            if self
                .rigctld_process
                .as_deref()
                .is_some_and(super::ptt_line::managed_rigctld_running)
            {
                info!("New managed rigctld is running; waiting for CAT to answer ({error:#})");
            } else {
                warn!("Managed rigctld restart failed: {error:#}");
            }
        }
    }

    /// PAN-611: end a managed-rigctld recovery once CAT answers: pay back
    /// leaked Hamlib TX inhibits, clear a `Failed` Hamlib state and log the
    /// recovery once. A no-op when no recovery is in progress.
    async fn finish_managed_rigctld_recovery(&mut self) {
        if self.managed_rigctld_recovery.take().is_none() {
            return;
        }
        if self.hamlib_leaked_tx_inhibits > 0 {
            let owed = std::mem::take(&mut self.hamlib_leaked_tx_inhibits);
            self.tx_restart_inhibit.fetch_sub(owed, Ordering::AcqRel);
        }
        if let Some(status) = self
            .component_status
            .write()
            .await
            .get_mut(&ComponentId::Hamlib)
        {
            if matches!(status.state, super::ComponentState::Failed(_)) {
                status.state = super::ComponentState::Running;
            }
        }
        info!("Managed rigctld recovery complete — CAT restored, TX re-enabled");
    }

    /// Handle a PAN-59 live rig-config-switch request: refuse while PTT is
    /// active (tearing down Hamlib mid-key-down would yank CAT/PTT control
    /// out from under an active transmission -- the same safety instinct as
    /// `TxInhibitGuard`), otherwise reconnect via the same
    /// teardown/restart pair the crash-restart path already uses so the
    /// freshly-persisted `self.config.rig` takes effect.
    pub(crate) async fn handle_hamlib_reconnect_request(&mut self, req: HamlibReconnectRequest) {
        if self.ptt_active.load(Ordering::Acquire) {
            let _ = req.respond.send(Err(anyhow::anyhow!(
                "cannot switch rig while PTT is active -- release PTT and retry"
            )));
            return;
        }

        // I3 fix (PAN-59 review): the crash-restart path
        // (`health.rs::handle_finished_task`) raises `tx_restart_inhibit`
        // via this same guard BEFORE tearing down, so TX stays hard-muted
        // (through `tx_hard_mute_reason`) for the whole teardown/restart
        // window. The `ptt_active` check above is only a one-time
        // check-then-act load -- without this guard, a `TogglePtt` or the
        // TX worker could still key the rig between that load and
        // `teardown_hamlib`'s first `.await`. Construct it here, before
        // anything else, so the reconnect window is inhibited exactly like
        // a crash-restart window is.
        let tx_inhibit = super::health::TxInhibitGuard::for_component(
            ComponentId::Hamlib,
            self.tx_restart_inhibit.clone(),
        );

        // C2 fix (PAN-59 review): unlike the crash-restart path (which only
        // ever runs after `check_task_handles` has already removed the
        // finished task's entry from `named_task_handles`), this reconnect
        // runs against a Hamlib task that is still ALIVE. If we don't
        // remove+abort its entry here, `teardown_hamlib` aborting its
        // poll/watchdog children causes the OLD message loop to notice and
        // bail within ~10ms -- but its now-finished handle stays in
        // `named_task_handles` (with `start_hamlib_component` below having
        // ALSO pushed a fresh entry for the new generation), so the next
        // `check_task_handles` pass rediscovers the stale OLD handle and
        // processes it as a fresh "crash", dispatching another
        // teardown+restart against the brand-new generation -- which bails
        // the same way, repeating, burning `RestartBudget` slots until TX
        // is permanently inhibited. Removing (and aborting, so it stops
        // racing `teardown_hamlib`'s channel-drain for messages still on
        // the Hamlib bus) the current live entry here, before teardown even
        // starts, means only ONE Hamlib entry -- the new generation's --
        // ever exists once this call returns.
        if let Some(index) = self
            .named_task_handles
            .iter()
            .position(|(id, _)| *id == ComponentId::Hamlib)
        {
            let (_, old_handle) = self.named_task_handles.remove(index);
            old_handle.abort();
        }

        self.teardown_hamlib().await;

        // C1 fix (PAN-59 review): `start_hamlib_component`'s rigctld-spawn
        // logic only spawns a fresh `rigctld` when nothing is already
        // listening on the configured host:port -- an `already_running`
        // TCP-connect probe. The OLD managed `rigctld` (spawned with the
        // OLD `-m model -r port -s baud`) is still bound to that port at
        // this point (nothing else kills it), so without this the probe
        // finds it, skips spawning a new one, and the fresh
        // `RigctldClient` just reconnects to the SAME old daemon --
        // meaning none of the operator's model/port/baud changes ever take
        // effect, even though the call reports success. Kill it now, AFTER
        // `teardown_hamlib` (not before): `teardown_hamlib`'s PTT-off retry
        // loop is a real safety backstop that talks to the rig through
        // `self.rig_handle`, which for this (about-to-be-replaced)
        // generation is still a connection to THIS OLD rigctld -- killing
        // it first would sever that connection and defeat the very retry
        // loop that guarantees the rig gets unkeyed before we tear down.
        if let Some(child) = self.rigctld_process.take() {
            let pid = child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .id();
            info!(
                "PAN-59 rig switch: stopping managed rigctld (PID {pid}) so a fresh one spawns \
                 with the new model/port/baud"
            );
            super::ptt_line::kill_managed_rigctld(&child);
        }

        let mut result = self.start_hamlib_component().await;

        // I-1b fix (PAN-59 final review): `start_hamlib_component` returns
        // `Ok(())` on essentially every rig-config failure -- an
        // unrecognized `rig.model` (falls through to build a
        // `RigctldClient` pointing at a port nothing is listening on) or a
        // port that fails `device_path_looks_safe` (returns `Ok(())`
        // *before* ever spawning the message loop, leaving
        // `hamlib_command_loop_ready` permanently `false`) both report
        // success today even though no real CAT/PTT control came up. When
        // rig control is enabled and not mocked, confirm the connection
        // actually came up before telling the operator the switch
        // succeeded.
        //
        // `start_hamlib_component` has already (on the `rig_enabled` path)
        // synchronously awaited its own `initial_read_rx` (connect
        // attempt) and `loop_ready_rx` (message loop confirmation) before
        // returning, so both `rig_conn_state` and
        // `hamlib_command_loop_ready` have normally already settled one
        // way or the other by the time we get here. The short poll below
        // is just a safety margin for the rare case where those internal
        // waits timed out right at their boundary.
        if result.is_ok() {
            let mock_rig = std::env::var("PANCETTA_MOCK_RIG")
                .map(|v| v.to_lowercase() == "true" || v == "1")
                .unwrap_or(false);
            let rig_enabled = {
                let config = self.config.read().await;
                config.rig.interface.enabled
            } && !mock_rig;

            if rig_enabled {
                let cat_up = |this: &Self| {
                    this.rig_conn_state.load(Ordering::Relaxed) == RigConnState::Connected.as_u8()
                        && this.hamlib_command_loop_ready.load(Ordering::Acquire)
                };
                let mut confirmed = cat_up(self);
                for _ in 0..5 {
                    if confirmed {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    confirmed = cat_up(self);
                }
                if !confirmed {
                    result = Err(anyhow::anyhow!(
                        "config saved but CAT did not come up — check rig connection"
                    ));
                }
            }
        }

        match &result {
            Ok(()) => {
                // Normal recovery: let `tx_inhibit` drop here, releasing
                // the inhibit exactly as the crash-restart path's `Ok(())`
                // arm does.
                //
                // Bug fix (PAN-59 post-review): a PRIOR call to this same
                // handler may have taken the `Err(_)` arm below and leaked
                // its own `TxInhibitGuard` into `hamlib_leaked_tx_inhibits`
                // (e.g. operator tried a dead port, then fixed it and
                // retried). Unlike the crash-restart path
                // (`health.rs::handle_finished_task`'s `Ok(())` arm), this
                // handler never checked for that debt on a later success --
                // so a failed-then-successful live-switch sequence left TX
                // permanently hard-muted even though CAT is now confirmed
                // up. Pay back any such debt here, exactly like
                // `handle_finished_task` does.
                if self.hamlib_leaked_tx_inhibits > 0 {
                    let owed = std::mem::take(&mut self.hamlib_leaked_tx_inhibits);
                    self.tx_restart_inhibit.fetch_sub(owed, Ordering::AcqRel);
                }
                // PAN-611: CAT is confirmed up, so a managed-rigctld death
                // recovery (automatic, or re-armed by re-applying the rig
                // after its budget ran out) is complete.
                self.finish_managed_rigctld_recovery().await;
            }
            Err(_) => {
                // Terminal for this attempt: `start_hamlib_component`
                // failed, so (per its own early-return semantics) either no
                // fresh Hamlib task is running at all, or the one it did
                // push already aborted itself -- nothing is left consuming
                // the Hamlib bus channel right now. Leak the guard (mirror
                // `handle_finished_task`'s `leak_tx_inhibit` semantics
                // exactly) so TX stays inhibited rather than un-muting with
                // no confirmed PTT control, and track the leaked increment
                // so a later successful crash-restart recovery pays it back
                // (see `handle_finished_task`'s `Ok(())` arm).
                self.hamlib_leaked_tx_inhibits += 1;
                std::mem::forget(tx_inhibit);
            }
        }

        let _ = req.respond.send(result);
    }
}

/// PAN-35 (round-16 review, Codex P2): maps a `SetFrequency` message's raw
/// `vfo: u8` wire field to the physical VFO it targets. Single source for
/// the `0 => A, else => B` convention every SetFrequency call site already
/// used inline (the rig-I/O call below, and now the pending/supersession
/// bookkeeping too) -- reused rather than duplicated so the two can never
/// silently disagree about which VFO a given message means.
fn frequency_vfo(vfo: u8) -> pancetta_hamlib::Vfo {
    if vfo == 0 {
        pancetta_hamlib::Vfo::A
    } else {
        pancetta_hamlib::Vfo::B
    }
}

/// PAN-35 (round-16 review, Codex P2): the VFO-aware sibling of
/// [`is_superseded`]. A single shared `last_applied_id` conflated VFO A and
/// VFO B -- a newer VFO-A command applying would wrongly mark an older,
/// still-correct, still-pending VFO-B command as superseded (changing A
/// does not supersede B). Looks up only the entry for `vfo`, so each VFO's
/// supersession history is tracked and compared independently.
fn is_frequency_superseded(
    message: &ComponentMessage,
    vfo: pancetta_hamlib::Vfo,
    last_applied_id: &std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>>,
) -> bool {
    last_applied_id
        .lock()
        .ok()
        .and_then(|last| last.get(&vfo).copied())
        .is_some_and(|last_id| last_id > message.id)
}

/// PAN-35: the VFO-aware sibling of [`record_applied`].
fn record_frequency_applied(
    message: &ComponentMessage,
    vfo: pancetta_hamlib::Vfo,
    last_applied_id: &std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>>,
) {
    if let Ok(mut last) = last_applied_id.lock() {
        last.insert(vfo, message.id);
    }
}

/// PAN-35: the VFO-aware sibling of [`finish_rig_command`]. Reuses
/// [`should_replace_pending_slot`] unchanged (it only ever compared two
/// messages by id, never cared about storage shape) against this VFO's own
/// map entry, so a failed VFO-A retry can never be preserved over -- or
/// clobbered by -- VFO-B's independent retry state.
fn finish_frequency_command(
    io_ok: bool,
    message: &ComponentMessage,
    vfo: pancetta_hamlib::Vfo,
    last_applied_id: &std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>>,
    pending_slots: &std::sync::Arc<
        std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    >,
) {
    if io_ok {
        record_frequency_applied(message, vfo, last_applied_id);
    } else if let Ok(mut slots) = pending_slots.lock() {
        if should_replace_pending_slot(message, slots.get(&vfo)) {
            slots.insert(vfo, message.clone());
        }
    }
}

/// PAN-35: the VFO-aware sibling of [`mark_in_flight_then_send`]. Marking
/// the in-flight handoff under a single shared `producer_marked_id` (as
/// `mark_in_flight_then_send` does for SetSplit, which has no VFO
/// dimension) would let a VFO-B handoff overwrite VFO-A's still-unretired
/// mark whenever both are delivered in the same
/// `deliver_pending_hamlib_state` pass -- stranding VFO-A's
/// `hamlib_command_in_flight` increment forever (the same failure class
/// round 19 fixed for the single-slot case). Keying by `vfo` keeps the two
/// handoffs' marks independent.
#[allow(clippy::result_large_err)] // ComponentMessage returned so it can be requeued; see mark_in_flight_then_send's own allow.
fn mark_frequency_in_flight_then_send(
    message: ComponentMessage,
    vfo: pancetta_hamlib::Vfo,
    hamlib_command_in_flight: &std::sync::Arc<std::sync::atomic::AtomicU32>,
    producer_marked_id: &std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>>,
    mut send: impl FnMut(ComponentMessage) -> Result<(), ComponentMessage>,
) -> Result<(), ComponentMessage> {
    hamlib_command_in_flight.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut marked) = producer_marked_id.lock() {
        marked.insert(vfo, message.id);
    }
    match send(message) {
        Ok(()) => Ok(()),
        Err(returned) => {
            hamlib_command_in_flight.fetch_sub(1, Ordering::AcqRel);
            if let Ok(mut marked) = producer_marked_id.lock() {
                marked.remove(&vfo);
            }
            Err(returned)
        }
    }
}

/// PAN-35: the VFO-aware sibling of [`take_producer_mark_if_matching`].
fn take_frequency_producer_mark_if_matching(
    message: &ComponentMessage,
    vfo: pancetta_hamlib::Vfo,
    producer_marked_id: &std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>>,
) -> bool {
    let Ok(mut marked) = producer_marked_id.lock() else {
        return false;
    };
    if marked.get(&vfo) == Some(&message.id) {
        marked.remove(&vfo);
        true
    } else {
        false
    }
}

/// Deliver any pending `SetFrequency`/`SetSplit` command left over from a
/// prior failed teardown replay (see `replay_or_fallback`) onto `sender`,
/// instead of leaving it silently lost.
///
/// A free function (not a `&mut self` method) because PAN-19 round-10
/// review (Codex P1) needs this reachable from TWO independent call sites
/// that don't share a `&mut self`:
///   - `start_hamlib_component`, once at startup after the new
///     generation's message loop confirms (or is en route to confirming)
///     readiness.
///   - The Hamlib polling task's own ~500ms tick loop, which retries this
///     for the remainder of the CURRENT generation's lifetime -- the
///     original round-7 fix only ever attempted delivery once, at
///     startup; if the brand-new channel happened to be momentarily full
///     at that exact instant, the pending command sat stranded until the
///     NEXT full Hamlib restart even though the channel likely had room
///     again moments later. `pending_frequency`/`pending_split` are
///     `Arc<Mutex<..>>` specifically so both call sites can reach them
///     without `&mut self`.
///
/// Best-effort: a `try_send` failure here just means the channel is
/// somehow already under pressure right now -- log, put the message back
/// in its slot (round-7's fix), and let it try again on the next call
/// (round-10's fix) rather than retrying in a tight loop right here.
///
/// `last_applied_frequency_id`/`last_applied_split_id` are PAN-19 round-11
/// review (Codex P1): "do not deliver stale split state after newer
/// commands". Round-10's periodic retry didn't know whether a NEWER
/// SetFrequency/SetSplit had already gone through the normal send path
/// (applied by the message loop) since the pending item was captured --
/// blindly redelivering it could apply a stale value AFTER a correct,
/// newer one, reverting good state (e.g. TX frequency via split) to bad.
/// Each pending message carries its own globally-monotonic `id` (see
/// `generate_message_id` in message_bus.rs); if the message loop has
/// already applied a SetFrequency/SetSplit with a NEWER id than the
/// pending one, the pending item is provably stale -- drop it (don't put
/// it back in its slot) instead of delivering it.
///
/// PAN-19 round-17 review (Codex P1): "cover the pending-command handoff
/// before CAT starts". Round 16's `HamlibCommandInFlightGuard` only marks
/// `hamlib_command_in_flight` from the CONSUMER side -- when the message
/// loop actually starts the underlying CAT call. That still left a gap
/// one layer earlier: between this function clearing the pending slot and
/// successfully enqueuing the command (producer side, right here) and the
/// message loop actually picking it up and constructing its own guard
/// (consumer side), NEITHER the pending slot NOR the in-flight flag
/// reflected "something is happening" -- a concurrent PTT-on could slip
/// through `tx_hard_mute_reason` in exactly that handoff-to-consumption
/// window. `hamlib_command_in_flight` is set `true` HERE, at hand-off, not
/// just at CAT-call start -- so there is no gap between "no longer
/// pending" and "marked in-flight". The consumer's own guard
/// (`HamlibCommandInFlightGuard`) still owns clearing it once the CAT call
/// resolves (success or failure); setting it again there when the call
/// actually starts is a harmless, redundant re-affirmation of the same
/// `true` this function already set.
///
/// PAN-19 round-18 review (Codex P1): "establish the handoff marker
/// before publishing the command". Round 17's fix marked in-flight AFTER
/// `try_send` succeeded, not before -- on a fast consumer, the full cycle
/// (dequeue -> CAT call completes -> `HamlibCommandInFlightGuard::drop`
/// clears the flag) could finish BEFORE this producer's own delayed
/// `store(true, ..)` executed, letting that stale write resurrect the
/// flag to `true` with nothing left in the pending slot and no guard left
/// to ever clear it -- permanently muting an otherwise healthy
/// generation. Fix: the store now happens BEFORE `try_send`, not after --
/// by the time the consumer could possibly see the message (which can
/// only happen once `try_send` has actually run), the flag is already
/// `true`, so there is no window where the consumer's clear could ever
/// land before this producer's own set. Rolled back (cleared) ONLY on
/// `try_send` failure, when nothing was actually handed off to a
/// consumer -- symmetric with how `HamlibCommandInFlightGuard` clears on
/// the consumption side, so exactly one write establishes `true` for this
/// message's handoff, never two independent writers racing to do it.
/// `true` when the message loop has already applied a command of this kind
/// newer than `message` -- i.e. `message` is stale and must not be
/// (re)delivered or (re)applied. Fails safe toward delivering (returns
/// `false`, i.e. "not known to be stale") on a poisoned tracker lock or if
/// nothing has been applied yet.
///
/// PAN-19 round-12 review (Codex P1): hoisted out of
/// `deliver_pending_hamlib_state` (was a nested fn there) so the message
/// loop's own SetSplit arm can share it as its pre-I/O supersession gate --
/// see that arm's comments, and [`record_applied`], for the post-I/O half
/// of the mechanism (round 15).
///
/// PAN-35: SetFrequency no longer uses this directly -- a single shared
/// `last_applied_id` conflated VFO A and VFO B (changing A wrongly
/// superseded a pending B, or vice versa). Its VFO-keyed sibling,
/// [`is_frequency_superseded`], does the same comparison scoped to one
/// VFO's own tracking. Kept here, unchanged, for SetSplit (which has no
/// VFO dimension).
fn is_superseded(
    message: &ComponentMessage,
    last_applied_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
) -> bool {
    last_applied_id
        .lock()
        .ok()
        .and_then(|last| *last)
        .is_some_and(|last_id| last_id > message.id)
}

/// PAN-19 round-12 review (Codex P1): "discard pending state superseded by
/// queued commands". Round-11's `is_superseded` check ran only inside
/// `deliver_pending_hamlib_state`, at retry-SEND time -- but a newer
/// SetFrequency/SetSplit that had already been sent (via the normal path,
/// not a pending replay) and was sitting in `hamlib_rx` un-consumed at that
/// moment wasn't reflected in `last_applied_*` yet. If the channel had one
/// free slot, the stale pending message got appended BEHIND the newer one
/// already queued; the message loop would then apply the newer command
/// followed by the stale one, reverting good state.
///
/// The message loop's `while` loop is this generation's single
/// serialization point: every SetFrequency/SetSplit, however and whenever
/// it entered `hamlib_rx`, is consumed there one at a time, in true FIFO
/// order. So the loop itself -- not the retry-send site -- is the only
/// place that can see the FINAL order and give a correct, non-racy
/// answer. This is why the message loop's SetFrequency/SetSplit arms call
/// [`is_superseded`] on every message (not just replayed ones) immediately
/// BEFORE attempting to apply it -- skip a superseded one and leave the
/// tracker alone; otherwise attempt the underlying rig I/O.
///
/// PAN-19 round-15 review (Codex P1): "keep TX muted until restored rig
/// state is applied". This function used to ALSO advance the tracker
/// itself, unconditionally, right after the supersession check -- i.e.
/// BEFORE the caller's rig I/O call even ran. That was wrong: if the
/// underlying `set_frequency`/`set_split_freq`/`set_split` call then
/// FAILED (e.g. CAT still recovering mid-restart), the tracker had already
/// advanced past a still-pending, still-correct SetSplit/SetFrequency
/// waiting in the pending slot -- `deliver_pending_hamlib_state`'s own
/// `is_superseded` check would then wrongly judge that pending item stale
/// and drop it, and the PTT gate (`tx_hard_mute_reason`) would see a
/// cleared pending slot and permit TX with the rig still holding its
/// stale, pre-crash state. `record_applied` is now called by the message
/// loop's arms ONLY after the rig I/O has actually succeeded -- never
/// before, and never merely because the message was successfully consumed
/// off the channel.
fn record_applied(
    message: &ComponentMessage,
    last_applied_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
) {
    if let Ok(mut last) = last_applied_id.lock() {
        *last = Some(message.id);
    }
}

/// PAN-19 round-15 review (Codex P1): the shared post-I/O step both the
/// message loop's SetFrequency and SetSplit arms call once they know
/// whether the underlying rig I/O (`set_frequency`/`set_split_freq`/
/// `set_split`) succeeded (`io_ok`). On success, records the message as
/// applied ([`record_applied`]). On failure, (re)populates `pending_slot`
/// with this message so the PTT gate (`tx_hard_mute_reason`'s
/// `has_undelivered_pending_hamlib_state` check, round 14) stays closed
/// and the polling task's round-10 retry gets another real attempt at the
/// actual CAT command -- not just a resend of a message that was already
/// consumed off the channel but never actually accepted by the rig.
///
/// Extracted as its own function (rather than left inline in each arm) so
/// it's directly unit-testable: the message loop's arms live deep inside a
/// giant spawned task with no injectable rig, and `MockRig::set_split`/
/// `set_split_freq` never fail regardless of `failure_rate` (they don't
/// call `simulate_failure` at all), so a genuine CAT-level split failure
/// can't be driven through `start_hamlib_component` end to end -- see
/// `children_publish_race_tests`' doc comment for the same kind of
/// limitation on a different mechanism.
///
/// PAN-19 round-16 review (Codex P1): "preserve the newest failed rig
/// command". On failure, this used to overwrite `pending_slot`
/// unconditionally -- but if a stale (older) message's CAT call fails
/// AFTER a newer message's CAT call already failed and restored ITS OWN
/// (correct, current) state into the slot, the stale failure would
/// clobber it: a later retry would then re-apply the OLD frequency/split
/// instead of the newer desired one, and once THAT retry (wrongly)
/// succeeds, the pending slot clears and PTT is permitted with the wrong
/// state applied. Now only replaces the slot when the failing message's
/// id is NEWER than whatever failed message is already retained there --
/// reusing the same globally-monotonic id ordering [`is_superseded`] and
/// [`record_applied`] already rely on. A failure can still be recorded
/// over an EMPTY slot regardless of id (nothing to preserve), and a
/// failure with an OLDER id than what's retained is simply dropped (not
/// written back) -- the newer failure already correctly represents "what
/// still needs to be corrected".
fn finish_rig_command(
    io_ok: bool,
    message: &ComponentMessage,
    last_applied_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
    pending_slot: &std::sync::Arc<std::sync::Mutex<Option<ComponentMessage>>>,
) {
    if io_ok {
        record_applied(message, last_applied_id);
    } else if let Ok(mut slot) = pending_slot.lock() {
        if should_replace_pending_slot(message, slot.as_ref()) {
            *slot = Some(message.clone());
        }
    }
}

/// PAN-19 round-16 review (Codex P1) finding #2, extracted for round-19
/// review (Codex P1) finding #3: "preserve the newest split in teardown
/// fallback". The single, shared "is `candidate` newer than whatever's
/// already retained" comparison every site that might overwrite a pending
/// slot must use -- `finish_rig_command` (the message loop's own failure
/// path) was the ORIGINAL fix, but `teardown_hamlib`'s SEPARATE replay-
/// fallback path (draining a queued message during teardown, finding the
/// pending slot already occupied) had its own independent, unconditional
/// overwrite that never got the same fix: a newer split could already
/// have failed CAT application and populated the slot, while an OLDER
/// split remained queued behind it when the generation crashed; teardown
/// draining that older message and finding delivery full/disconnected
/// would silently replace the newer desired state with the stale one,
/// and the next generation could then successfully apply the obsolete TX
/// frequency and unmute PTT after the correct state was lost.
///
/// Reusing this ONE comparison everywhere (rather than a second inline
/// copy of `message.id > retained.id`) means a THIRD site that might
/// overwrite a pending slot in the future inherits the correct ordering
/// for free instead of needing to remember to reimplement it.
/// `retained: None` (nothing to preserve) always allows the replace.
fn should_replace_pending_slot(
    candidate: &ComponentMessage,
    retained: Option<&ComponentMessage>,
) -> bool {
    match retained {
        Some(retained) => candidate.id > retained.id,
        None => true,
    }
}

/// PAN-19 round-12 review (Codex P1): "retain the old watchdog until
/// PTT-off is confirmed". `true` only when the new generation's spawned
/// task explicitly confirmed `true` on `ptt_safe_tx` within the bound --
/// i.e. its own startup PTT-off succeeded, or it started with an
/// already-active PTT tracker. Fails SAFE (returns `false`, i.e. "do not
/// abort the retained orphan") on every other outcome: an explicit
/// `false` confirmation, the sender dropping without sending (the spawned
/// task died before reaching that call site), or the bounded wait timing
/// out entirely -- an orphan retained specifically because a prior
/// teardown couldn't confirm PTT-off must never be aborted on anything
/// less than a positive confirmation.
fn orphan_safe_to_abort(
    ptt_safe_outcome: Result<
        Result<bool, tokio::sync::oneshot::error::RecvError>,
        tokio::time::error::Elapsed,
    >,
) -> bool {
    matches!(ptt_safe_outcome, Ok(Ok(true)))
}

/// PAN-19 round-17 review (Codex P1): "recheck watchdog liveness before
/// releasing the orphan". `ptt_safe` (via [`orphan_safe_to_abort`]) can go
/// stale between when it was SENT and when it's actually acted on here --
/// if it vouched for safety only because the REPLACEMENT watchdog
/// inherited an already-active PTT timer (not because startup PTT-off
/// itself succeeded), that vouching is only meaningful while the
/// replacement watchdog is actually still alive to act on it. If that
/// watchdog has since died (e.g. it exited right after sending its
/// confirmation but before this wait was processed), the old orphan is
/// the only thing left that could ever retry the physical unkey -- so it
/// must NOT be released.
///
/// `true` only when BOTH `confirmed_safe` (the buffered `ptt_safe` value)
/// AND `replacement_watchdog_alive` (a FRESH liveness check, taken
/// immediately before this decision is acted on, not the earlier
/// buffered signal) hold. Fails safe (retains the orphan) the same as
/// [`orphan_safe_to_abort`] does on every other uncertain outcome.
fn orphan_release_is_safe(confirmed_safe: bool, replacement_watchdog_alive: bool) -> bool {
    confirmed_safe && replacement_watchdog_alive
}

/// PAN-89: the rig accepted a PTT-off, so clear the coordinator's
/// `ptt_off_unconfirmed` latch (set by `teardown_hamlib` when it had to
/// retain the PTT watchdog, and since PAN-272 by the command loop when a
/// live `SetPtt { state: false }` fails while the watchdog tracker is armed).
/// Returns whether the latch was set. Call it only
/// on a rig-confirmed unkey -- never on orphan release, which only proves a
/// replacement watchdog exists. `real_rig` is whether the PTT-off went to a
/// real CAT link: a MockRig (rig control off / `PANCETTA_MOCK_RIG`)
/// accepting it says nothing about the radio, so the latch stays set.
/// Every rig-confirmed call also bumps `confirms`, which lets
/// [`latch_ptt_off_unconfirmed_unless_confirmed_since`] see a confirmation
/// that raced a failing teardown.
pub(crate) fn confirm_ptt_off(
    flag: &std::sync::atomic::AtomicBool,
    confirms: &std::sync::atomic::AtomicU64,
    real_rig: bool,
) -> bool {
    if !real_rig {
        return false;
    }
    confirms.fetch_add(1, Ordering::SeqCst);
    flag.swap(false, Ordering::SeqCst)
}

/// PAN-686: when the PTT safety watchdog's tracker was armed, on the
/// monotonic clock and on the suspend-aware clock, taken from one
/// [`pancetta_agent::arm::ArmTime`] sample. The monotonic clock stops while
/// Linux or macOS is suspended; the suspend-aware one keeps counting. It holds
/// no wall time, so a wall-clock step cannot age it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeyedSince {
    monotonic: Instant,
    suspend_aware_ms: i64,
}

impl KeyedSince {
    /// A key-down at `now`.
    pub(crate) fn at(now: pancetta_agent::arm::ArmTime) -> Self {
        Self {
            monotonic: now.monotonic,
            suspend_aware_ms: now.suspend_aware_ms,
        }
    }

    /// A key-down `age` before `now` on both clocks (the Hamlib restart seed).
    /// An age the monotonic clock cannot represent falls back to `now` on
    /// both clocks, as the seed did before PAN-686, so the suspend-aware side
    /// cannot make a fresh generation's seed overdue on its own.
    pub(crate) fn aged(now: pancetta_agent::arm::ArmTime, age: Duration) -> Self {
        let Some(monotonic) = now.monotonic.checked_sub(age) else {
            return Self::at(now);
        };
        let age_ms = i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
        Self {
            monotonic,
            suspend_aware_ms: now.suspend_aware_ms.saturating_sub(age_ms),
        }
    }

    /// Keyed milliseconds at `now` on the monotonic clock and on the
    /// suspend-aware clock. A suspend-aware reading behind the stamp counts
    /// as zero, so the monotonic clock still bounds it.
    pub(crate) fn elapsed_ms(&self, now: &pancetta_agent::arm::ArmTime) -> (i64, i64) {
        let monotonic_ms = i64::try_from(
            now.monotonic
                .saturating_duration_since(self.monotonic)
                .as_millis(),
        )
        .unwrap_or(i64::MAX);
        let suspend_aware_ms = now
            .suspend_aware_ms
            .saturating_sub(self.suspend_aware_ms)
            .max(0);
        (monotonic_ms, suspend_aware_ms)
    }

    /// Overdue when either clock has counted strictly more than `limit`
    /// since the key-down.
    pub(crate) fn overdue(&self, now: &pancetta_agent::arm::ArmTime, limit: Duration) -> bool {
        if now.monotonic.saturating_duration_since(self.monotonic) > limit {
            return true;
        }
        let (_, suspend_aware_ms) = self.elapsed_ms(now);
        suspend_aware_ms > i64::try_from(limit.as_millis()).unwrap_or(i64::MAX)
    }
}

/// PAN-635: after the PTT safety watchdog's forced unkey (or its retry of a
/// rejected unkey) is acknowledged, clear the keyed level, bit 1 of
/// `gain_tx_gate`, unless a key-down may still be pending. `epoch_before` is
/// `gain_tx_epoch` read before the watchdog's `set_ptt(Off)`. A key-down
/// enqueued since then bumped the epoch, and one still mid-enqueue holds a
/// count in bits 2+; in either case the bit is left untouched (PR #895 review,
/// Codex P1): an earlier version cleared it first and re-set it after the
/// checks, so a spot-call recheck could read "not keyed" in between and
/// enqueue a retune behind the queued key-down. The checks run inside the
/// compare-and-swap, so an enqueue that starts before the swap fails it. The
/// one gap left is an enqueue that runs from start to finish between the
/// epoch read and the swap; the epoch is read again after the swap and the bit
/// re-set, so the level reads "not keyed" only for that instant. The watchdog
/// holds `ptt_sync_gate` here when it is free, which keeps gated key-downs out
/// of that gap. Keeping the bit set is the safe direction: the command loop
/// re-asserts it on admission anyway, and a later acknowledged PTT-off clears
/// it. PAN-651: the clear is also skipped while a key-down is pending
/// (`key_down_pending`, `GainSafety::key_down_pending` in production). That
/// covers a key-down enqueued before `epoch_before` was read and still waiting
/// on the tracker lock the watchdog holds, which the epoch test misses.
pub(crate) fn clear_keyed_level_after_forced_unkey(
    gain_tx_gate: &std::sync::atomic::AtomicU64,
    gain_tx_epoch: &std::sync::atomic::AtomicU64,
    epoch_before: u64,
    key_down_pending: impl Fn() -> bool,
) {
    let cleared = gain_tx_gate
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            if value & 2 == 0
                || value & !3 != 0
                || key_down_pending()
                || gain_tx_epoch.load(Ordering::Acquire) != epoch_before
            {
                None
            } else {
                Some(value & !2)
            }
        })
        .is_ok();
    if cleared && gain_tx_epoch.load(Ordering::Acquire) != epoch_before {
        gain_tx_gate.fetch_or(2, Ordering::AcqRel);
    }
}

/// PAN-651: after the rig acknowledges a command-loop PTT-off, clear the
/// keyed level, bit 1 of `gain_tx_gate`, unless a key-down is queued
/// behind that PTT-off (`key_down_pending`, `GainSafety::key_down_pending`
/// in production) or still mid-enqueue (bits 2+). A bare `fetch_and(!2)`
/// read "not keyed" with the key-down in Hamlib's queue, so a spot-call
/// recheck could enqueue a retune behind it. The checks run inside the
/// compare-and-swap. An enqueue that runs start to finish between the checks
/// and the swap leaves the gate word unchanged but moves `gain_tx_epoch`,
/// read before the swap, so the bit is re-set at once. Bit 0 and the count
/// bits are never touched.
pub(crate) fn clear_keyed_level_after_acknowledged_unkey(
    gain_tx_gate: &std::sync::atomic::AtomicU64,
    gain_tx_epoch: &std::sync::atomic::AtomicU64,
    key_down_pending: impl Fn() -> bool,
) {
    let epoch_before = gain_tx_epoch.load(Ordering::Acquire);
    let cleared = gain_tx_gate
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            if value & 2 == 0 || value & !3 != 0 || key_down_pending() {
                None
            } else {
                Some(value & !2)
            }
        })
        .is_ok();
    if cleared && gain_tx_epoch.load(Ordering::Acquire) != epoch_before {
        gain_tx_gate.fetch_or(2, Ordering::AcqRel);
    }
}

/// PAN-89: set the `ptt_off_unconfirmed` latch after a teardown failed to
/// force PTT off, or (PAN-272) after the command loop's `set_ptt(Off)` failed
/// while the watchdog tracker was armed, unless a rig-confirmed PTT-off
/// ([`confirm_ptt_off`]) has happened since `confirms_before` was read. The
/// watchdog keeps running during teardown's attempts and during the command
/// loop's CAT call, and may confirm an unkey before this store;
/// without the check the store would re-latch over that confirmation and,
/// since the watchdog then clears its retry timer, nothing would clear it.
/// Latch first, then re-check, so a confirmation on either side of the
/// store leaves the latch clear.
pub(crate) fn latch_ptt_off_unconfirmed_unless_confirmed_since(
    flag: &std::sync::atomic::AtomicBool,
    confirms: &std::sync::atomic::AtomicU64,
    confirms_before: u64,
) {
    flag.store(true, Ordering::SeqCst);
    if confirms.load(Ordering::SeqCst) != confirms_before {
        flag.store(false, Ordering::SeqCst);
    }
}

// `ComponentMessage` (432 bytes) travels by value through `Result::Err` here
// the same way crossbeam's own `TrySendError<ComponentMessage>` already does
// in the `try_send` calls below -- carrying the un-sent message back to the
// caller so it can be requeued, not a new pattern this function introduces.
//
// PAN-19 round-19 review (Codex P1) added the two `producer_marked_*_id`
// params (finding #2, "retire the handoff marker when discarding stale
// state"), pushing this past clippy's default 7-argument threshold. Each
// param plays a distinct, already-documented role (two pending slots, two
// supersession trackers, the channel, the in-flight count, two producer-
// mark trackers) and the two kinds (frequency/split) can't share a single
// bundled struct without losing the "which kind is this" clarity at every
// call site -- allowed rather than forcing an artificial grouping.
#[allow(clippy::result_large_err, clippy::too_many_arguments)]
fn deliver_pending_hamlib_state(
    pending_frequency: &std::sync::Arc<
        std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    >,
    pending_split: &std::sync::Arc<std::sync::Mutex<Option<ComponentMessage>>>,
    last_applied_frequency_id: &std::sync::Arc<
        std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>,
    >,
    last_applied_split_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
    sender: &crossbeam_channel::Sender<ComponentMessage>,
    hamlib_command_in_flight: &std::sync::Arc<std::sync::atomic::AtomicU32>,
    producer_marked_frequency_id: &std::sync::Arc<
        std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>,
    >,
    producer_marked_split_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
) {
    // PAN-35: iterate every VFO with a pending command, not just one shared
    // slot -- a pending VFO-A command and a pending VFO-B command are both
    // delivered here, each judged against (and recorded into) only its own
    // VFO's supersession/in-flight-mark tracking, so neither can supersede
    // or clobber the other's independent retry state.
    if let Ok(mut slots) = pending_frequency.lock() {
        let mut retry = HashMap::new();
        for (vfo, message) in slots.drain() {
            if is_frequency_superseded(&message, vfo, last_applied_frequency_id) {
                info!(
                    target: "rig",
                    "Hamlib restart: dropping a pending SetFrequency command superseded by a \
                     newer command that already went through -- not reverting good state"
                );
            } else if let Err(returned) = mark_frequency_in_flight_then_send(
                message,
                vfo,
                hamlib_command_in_flight,
                producer_marked_frequency_id,
                |m| sender.try_send(m).map_err(|e| e.into_inner()),
            ) {
                warn!(
                    "Hamlib restart: failed to deliver pending SetFrequency command -- \
                     keeping it queued for the next attempt"
                );
                retry.insert(vfo, returned);
            } else {
                info!(
                    target: "rig",
                    "Hamlib restart: delivered pending SetFrequency command carried over from \
                     a prior failed teardown replay"
                );
            }
        }
        *slots = retry;
    }
    if let Ok(mut slot) = pending_split.lock() {
        if let Some(message) = slot.take() {
            if is_superseded(&message, last_applied_split_id) {
                info!(
                    target: "rig",
                    "Hamlib restart: dropping a pending SetSplit command superseded by a \
                     newer command that already went through -- not reverting good state"
                );
            } else if let Err(returned) = mark_in_flight_then_send(
                message,
                hamlib_command_in_flight,
                producer_marked_split_id,
                |m| sender.try_send(m).map_err(|e| e.into_inner()),
            ) {
                warn!(
                    "Hamlib restart: failed to deliver pending SetSplit command -- keeping it \
                     queued for the next attempt"
                );
                *slot = Some(returned);
            } else {
                info!(
                    target: "rig",
                    "Hamlib restart: delivered pending SetSplit command carried over from a \
                     prior failed teardown replay"
                );
            }
        }
    }
}

/// PAN-19 round-18 review (Codex P1): "establish the handoff marker
/// before publishing the command". Round 17's fix marked
/// `hamlib_command_in_flight` AFTER `try_send` succeeded, not before --
/// on a fast consumer, the full cycle (dequeue -> CAT call completes ->
/// `HamlibCommandInFlightGuard::drop` clears the flag) could finish
/// BEFORE this producer's own delayed `store(true, ..)` executed,
/// letting that stale write resurrect the flag to `true` with nothing
/// left in the pending slot and no guard left to ever clear it --
/// permanently muting an otherwise healthy generation.
///
/// Fix: mark in-flight BEFORE attempting the send, not after. By the
/// time a consumer could possibly see the message (which can only happen
/// once `send` has actually run), the flag is already `true` -- there is
/// no window where the consumer's clear could ever land before this
/// producer's own set. Rolled back (cleared) ONLY when `send` itself
/// fails, returning the message back to the caller (as `Err`) so it can
/// be put back in its pending slot -- nothing was actually handed off,
/// so no consumer could ever be racing against this specific rollback.
/// This is symmetric with how `HamlibCommandInFlightGuard` clears on the
/// consumption side: exactly one write establishes `true` for this
/// message's handoff, never two independent writers racing to do it.
///
/// Takes the channel send as an injectable closure (rather than a
/// concrete `crossbeam_channel::Sender`) so the exact ordering claim --
/// "the flag is true BEFORE send is attempted, not just eventually
/// true" -- is directly, deterministically testable: a test closure can
/// run arbitrary code (including a simulated consumer's full lifecycle)
/// at the exact instant "the message left this function", which a real
/// channel's internal timing can't be forced to reproduce reliably.
///
/// PAN-19 round-19 review (Codex P1): "count every pending command
/// handoff" + "retire the handoff marker when discarding stale state".
/// `hamlib_command_in_flight` is now a count, incremented here (not just
/// set `true`) so two simultaneous handoffs (frequency + split) both
/// register. `producer_marked_id` records THIS message's id as "who owns
/// the increment this call just made" -- on send failure it's cleared
/// here (the rollback also retires the mark, symmetric with the count
/// rollback); on send SUCCESS it's left set so whichever consumer-side
/// code path eventually handles this exact message (applies it via
/// `HamlibCommandInFlightGuard::adopt`, or discards it as superseded
/// without ever reaching a guard) can find and retire this SAME
/// increment via `take_producer_mark_if_matching` -- see that function's
/// doc comment.
#[allow(clippy::result_large_err)] // ComponentMessage returned so it can be requeued; see deliver_pending_hamlib_state's own allow.
fn mark_in_flight_then_send(
    message: ComponentMessage,
    hamlib_command_in_flight: &std::sync::Arc<std::sync::atomic::AtomicU32>,
    producer_marked_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
    mut send: impl FnMut(ComponentMessage) -> Result<(), ComponentMessage>,
) -> Result<(), ComponentMessage> {
    hamlib_command_in_flight.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut marked) = producer_marked_id.lock() {
        *marked = Some(message.id);
    }
    match send(message) {
        Ok(()) => Ok(()),
        Err(returned) => {
            hamlib_command_in_flight.fetch_sub(1, Ordering::AcqRel);
            if let Ok(mut marked) = producer_marked_id.lock() {
                *marked = None;
            }
            Err(returned)
        }
    }
}

/// PAN-19 round-19 review (Codex P1): "retire the handoff marker when
/// discarding stale state". The message loop's own consumption-time
/// `is_superseded` check (round 12) can decide to DISCARD a message
/// (`continue`, without ever constructing a `HamlibCommandInFlightGuard`)
/// -- but if that message was the one `mark_in_flight_then_send`
/// (producer side) already incremented `hamlib_command_in_flight` for,
/// nothing else will EVER decrement it: the guard that would normally
/// retire it is never constructed on a discard path. That stranded
/// increment permanently mutes an otherwise healthy generation, the same
/// failure class as round 17/18's fixes, now specifically in the
/// supersession-discard branch.
///
/// If `message`'s id matches the currently-tracked producer-marked
/// handoff for this kind, clears the tracking and returns `true` -- the
/// caller now OWNS retiring the one increment the producer made (either
/// directly, on a discard path, or by adopting it into a
/// `HamlibCommandInFlightGuard::adopt` on an apply path, so it isn't
/// double-counted against a fresh `HamlibCommandInFlightGuard::new`).
/// Returns `false` (tracker untouched) for a message that was never
/// producer-marked (an ordinary fresh send, which the consumer's own
/// guard must count independently) -- and, on a poisoned tracker lock,
/// fails toward `false` (NOT retiring) rather than risk retiring a count
/// contribution that isn't actually this message's to retire: an extra
/// stranded `+1` (still-muted) is the safe-but-annoying failure, while a
/// wrongly-claimed retirement could under-count a GENUINELY outstanding
/// handoff and let PTT through too early.
fn take_producer_mark_if_matching(
    message: &ComponentMessage,
    producer_marked_id: &std::sync::Arc<std::sync::Mutex<Option<u64>>>,
) -> bool {
    let Ok(mut marked) = producer_marked_id.lock() else {
        return false;
    };
    if *marked == Some(message.id) {
        *marked = None;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod take_producer_mark_if_matching_tests {
    use super::*;

    fn msg(id_after: u64) -> ComponentMessage {
        // Construct `id_after` throwaway messages first so this one's own
        // globally-monotonic id is strictly greater than all of them --
        // gives tests a cheap way to get two messages with a known
        // relative ordering without depending on exact absolute ids.
        for _ in 0..id_after {
            let _ = ComponentMessage::new(
                ComponentId::Hamlib,
                ComponentId::Hamlib,
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                    enabled: true,
                    tx_frequency: 14_078_000,
                }),
                Instant::now(),
            );
        }
        ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        )
    }

    #[test]
    fn returns_true_and_clears_the_tracker_when_the_id_matches() {
        let message = msg(0);
        let producer_marked_id = Arc::new(std::sync::Mutex::new(Some(message.id)));

        assert!(take_producer_mark_if_matching(
            &message,
            &producer_marked_id
        ));
        assert!(
            producer_marked_id.lock().unwrap().is_none(),
            "a matching take must clear the tracker so nobody else can also claim it"
        );
    }

    #[test]
    fn returns_false_and_leaves_the_tracker_untouched_when_the_id_does_not_match() {
        let message = msg(0);
        let other_id = msg(1).id;
        let producer_marked_id = Arc::new(std::sync::Mutex::new(Some(other_id)));

        assert!(!take_producer_mark_if_matching(
            &message,
            &producer_marked_id
        ));
        assert_eq!(
            *producer_marked_id.lock().unwrap(),
            Some(other_id),
            "a non-matching message must not disturb whatever IS tracked -- it belongs to a \
             different handoff"
        );
    }

    #[test]
    fn returns_false_when_nothing_is_tracked() {
        let message = msg(0);
        let producer_marked_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));

        assert!(!take_producer_mark_if_matching(
            &message,
            &producer_marked_id
        ));
    }

    /// PAN-19 round-19 review (Codex P1) regression guard: "retire the
    /// handoff marker when discarding stale state". The FULL scenario the
    /// finding describes: the producer marks a handoff (increments the
    /// count, records its id), but by the time the message loop actually
    /// consumes it, a NEWER command has already been applied -- the
    /// message loop's own `is_superseded` check discards it via
    /// `continue`, WITHOUT ever constructing a `HamlibCommandInFlightGuard`.
    /// Without retiring the producer's mark on that discard path, the
    /// count would be stranded at 1 forever. This drives the exact
    /// sequence `mark_in_flight_then_send` -> discard-as-superseded ->
    /// retire, proving the count correctly returns to 0.
    #[test]
    #[allow(clippy::result_large_err)]
    fn a_discarded_producer_marked_message_retires_its_own_increment() {
        let stale_split = msg(0);
        let hamlib_command_in_flight = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let producer_marked_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));

        // Producer side: marks and "sends" successfully.
        let send_result = mark_in_flight_then_send(
            stale_split.clone(),
            &hamlib_command_in_flight,
            &producer_marked_split_id,
            |m| {
                drop(m);
                Ok(())
            },
        );
        assert!(
            send_result.is_ok(),
            "test setup: the simulated send must succeed"
        );
        assert_eq!(
            hamlib_command_in_flight.load(Ordering::Acquire),
            1,
            "test setup: the producer's mark must have incremented the count"
        );

        // Consumer side: the message loop's own `is_superseded` check
        // (simulated here as already true -- a newer command was applied
        // in the meantime) discards it via the SAME retire-on-discard
        // logic the real SetSplit arm now runs.
        if take_producer_mark_if_matching(&stale_split, &producer_marked_split_id) {
            hamlib_command_in_flight.fetch_sub(1, Ordering::AcqRel);
        }

        assert_eq!(
            hamlib_command_in_flight.load(Ordering::Acquire),
            0,
            "discarding a producer-marked message as superseded must retire its own increment \
             -- the count must return to 0, not strand permanently at 1"
        );
        assert!(
            producer_marked_split_id.lock().unwrap().is_none(),
            "the tracker itself must also be cleared once retired"
        );
    }
}

/// Platform-appropriate hamlib install hint (mirrors `pancetta doctor`).
fn hamlib_install_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "brew install hamlib"
    } else if cfg!(target_os = "windows") {
        "install hamlib from https://hamlib.github.io and put rigctld.exe on PATH"
    } else {
        "sudo apt install libhamlib-utils"
    }
}

/// Apply one frequency sample only when the dial fence accepts it.
#[allow(clippy::too_many_arguments)] // Each consumer uses existing station state.
async fn publish_polled_frequency(
    bus: &MessageBus,
    display_feed_enabled: &std::sync::atomic::AtomicBool,
    dial_epoch: u64,
    operating_frequency_hz: &std::sync::atomic::AtomicU64,
    freq: u64,
    real_cat: bool,
    active_mode: &std::sync::atomic::AtomicU8,
    last_freq_command: &std::sync::Mutex<Option<(u64, Instant)>>,
    last_seen_freq: &mut u64,
) {
    // PAN-545: hold delivery from the check through the readback sends, so a
    // retune confirmed meanwhile publishes, and tells the TUI, only after them.
    let delivery = bus.mode_dial.dial_delivery().await;
    if !bus
        .mode_dial
        .publish_poll_dial(dial_epoch, freq, operating_frequency_hz, || {})
    {
        return;
    }
    let message = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::RigControl(crate::message_bus::RigControlMessage::FrequencyResponse {
            vfo: 0,
            frequency: freq,
        }),
        Instant::now(),
    );
    let _ = bus.send_message(message).await;
    super::remote_gateway::relay_to_gateway(
        bus,
        display_feed_enabled,
        ComponentId::Hamlib,
        MessageType::RigControl(crate::message_bus::RigControlMessage::FrequencyResponse {
            vfo: 0,
            frequency: freq,
        }),
    )
    .await;
    // PAN-532: a failed or zero initial read
    // leaves the startup check to the first
    // useful poll, after the dial is shown.
    report_startup_dial(bus, real_cat, freq, active_mode).await;
    drop(delivery);

    // C9 — operator turned the rig's dial. We
    // learn of the new dial freq by polling (not
    // via the TUI), so this is a band change
    // pancetta did not initiate. If it's a real
    // band change (not a tiny fine-tune wobble)
    // AND not attributable to a freq pancetta
    // itself just commanded (the TUI / autonomous
    // site already fired the teardown, and the
    // rig may still be settling), fire the same
    // BandChanged teardown. `last_seen_freq` is
    // only advanced once we've decided, so a
    // single dial move tears down at most once.
    if super::is_band_change(*last_seen_freq, freq) {
        let cmd = last_freq_command.lock().ok().and_then(|g| *g);
        let attributable = super::band_change_attributable_to_command(freq, cmd, Instant::now());
        if attributable {
            // pancetta commanded this (or the rig
            // is still slewing to it) — accept the
            // reading without a second teardown.
            *last_seen_freq = freq;
        } else {
            info!(
                target: "operator.override",
                "Rig dial band change {} Hz -> {} Hz (operator) — tearing down active QSOs",
                *last_seen_freq, freq
            );
            let teardown = ComponentMessage::new(
                ComponentId::Hamlib,
                ComponentId::Qso,
                MessageType::QsoMessage(crate::message_bus::QsoMessage::BandChanged {
                    previous_hz: *last_seen_freq,
                    new_hz: freq,
                }),
                Instant::now(),
            );
            if let Err(e) = bus.send_message(teardown).await {
                warn!("Rig dial band change: failed to send teardown: {}", e);
            }
            *last_seen_freq = freq;
        }
    } else if freq != *last_seen_freq {
        // Same-band fine-tune / wobble: track the
        // new reading but don't tear anything down.
        *last_seen_freq = freq;
    }
}

/// Surface a rig-setup failure to the operator: an ephemeral TUI error line
/// (`MessageType::Error` → error log/status) PLUS a retained
/// `DiagnosticEvent` (target `rig.cat`, Shift+D overlay) so the reason for a
/// RIG ✗ badge survives after the status line scrolls away. Previously these
/// failures were `warn!`-to-file only — invisible under the TUI's alternate
/// screen. Sends are best-effort (`let _ =`): headless runs have no TUI channel.
/// PAN-532: the one startup check of a real dial read. Shows the dial first,
/// then warns when it sits on the other mode's standard frequency. Nothing is
/// sent to the rig.
async fn report_startup_dial(
    bus: &MessageBus,
    real: bool,
    freq: u64,
    active_mode: &std::sync::atomic::AtomicU8,
) {
    if !real {
        return;
    }
    let active = pancetta_config::OperatingMode::from_u8(active_mode.load(Ordering::Acquire));
    let Some(text) = super::mode_dial::startup_check(&bus.mode_dial, freq, active) else {
        return;
    };
    warn!(target: "rig", "{text}");
    let dial = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::RigControl(crate::message_bus::RigControlMessage::FrequencyResponse {
            vfo: 0,
            frequency: freq,
        }),
        Instant::now(),
    );
    let _ = bus.send_message(dial).await;
    let notice = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::RigControl(crate::message_bus::RigControlMessage::ModeDialNotice {
            mode: active,
            generation: bus.mode_dial.current(),
            retuned: None,
            warning: Some(text),
        }),
        Instant::now(),
    );
    let _ = bus.send_message(notice).await;
}

/// How long a retune waits for the PTT gate before treating the rig as busy.
const MODE_RETUNE_GATE_WAIT: Duration = Duration::from_secs(2);

/// PAN-532: execute one mode-switch retune at the serialized CAT owner, under
/// `ptt_sync_gate` so no key-down can start between the checks and the write.
/// The gate is released once the write is acknowledged, before readback.
/// The write is a one-shot `Vfo::Current` set that
/// never enters the pending replay slots; split is left alone. An operator
/// dial command stamped after `requested_at` supersedes the request. The
/// confirmed dial is published only after a matching readback and while the
/// request is still current. Polls that began before publication are fenced
/// out of storing their dial.
#[allow(clippy::too_many_arguments)] // Each fence is a distinct shared station state.
async fn retune_for_mode(
    rig: &dyn pancetta_hamlib::RigControl,
    request: super::mode_dial::RetuneRequest,
    requested_at: Instant,
    bus: &MessageBus,
    ptt_sync_gate: &tokio::sync::Mutex<()>,
    active_mode: &std::sync::atomic::AtomicU8,
    ptt_active: &std::sync::atomic::AtomicBool,
    ptt_on_since: &tokio::sync::RwLock<Option<KeyedSince>>,
    shutdown: &std::sync::atomic::AtomicBool,
    active_tx_qsos: &std::sync::RwLock<std::collections::HashSet<String>>,
    command_in_flight: &Arc<std::sync::atomic::AtomicU32>,
    capture_epoch: &std::sync::atomic::AtomicU64,
    split_tx_hz: &std::sync::atomic::AtomicU64,
    pending_frequency: &std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    last_freq_command: &std::sync::Mutex<Option<(u64, Instant)>>,
    operating_frequency_hz: &std::sync::atomic::AtomicU64,
) -> super::mode_dial::RetuneOutcome {
    use super::mode_dial::RetuneOutcome;
    let Ok(gate) = tokio::time::timeout(MODE_RETUNE_GATE_WAIT, ptt_sync_gate.lock()).await else {
        return RetuneOutcome::Keyed;
    };
    // Held through the one write only; the readback runs without it.
    let mut gate = Some(gate);
    let tracker_keyed = ptt_on_since.read().await.is_some();
    // The shared dial a confirmed retune may replace; any other writer wins.
    let dial_before = operating_frequency_hz.load(Ordering::Acquire);
    let _in_flight = HamlibCommandInFlightGuard::new(command_in_flight.clone());
    capture_epoch.fetch_add(1, Ordering::AcqRel);
    // A poll already reading holds the pre-retune dial.
    bus.mode_dial.bump_dial_epoch();
    let port = super::mode_dial::RigDialPort(rig);
    let mode_is_current = || {
        bus.mode_dial.current() == request.generation
            && active_mode.load(Ordering::Acquire) == request.to.as_u8()
    };
    let outcome = super::mode_dial::execute_retune(
        &port,
        request,
        || mode_is_current() && !dial_commanded_since(last_freq_command, requested_at),
        || tracker_keyed || super::spot_call::rig_is_keyed(ptt_active, bus),
        || {
            shutdown.load(Ordering::Acquire)
                || active_tx_qsos.read().map_or(true, |qsos| !qsos.is_empty())
                // Split keeps TX on the old dial; the plan leaves it alone.
                || split_tx_hz.load(Ordering::Acquire) != 0
                // A failed operator QSY still retrying would move the rig back.
                || pending_frequency.lock().map_or(true, |p| !p.is_empty())
        },
        |_| {
            gate.take();
        },
    )
    .await;
    if let RetuneOutcome::Retuned { from_hz, to_hz } = outcome {
        // PAN-545: a poll that accepted an older sample finishes sending it
        // first, so the confirmation reported below follows that sample.
        let _delivery = bus.mode_dial.dial_delivery().await;
        // The epoch advance and the publish decision are one step against
        // poll stores: a poll admitted earlier finishes first, and a later
        // one finds the epoch moved and drops the outgoing dial it read.
        let published = bus.mode_dial.publish_confirmed_dial(|| {
            mode_is_current()
                && publish_retuned_dial(
                    last_freq_command,
                    requested_at,
                    &bus.mode_dial,
                    operating_frequency_hz,
                    [dial_before, from_hz],
                    to_hz,
                )
        });
        if !published {
            // A newer dial command or mode switch owns the dial: no
            // confirmation, gain band or allocator reset for this retune.
            return RetuneOutcome::Stale;
        }
    }
    outcome
}

/// PAN-532: publish a confirmed retune's dial unless a dial command (band
/// key, Shift+F, spot call, band hop) superseded it during the readback. The
/// stamp is re-checked and the dial swapped under the `last_freq_command`
/// lock, which `qsy_send` holds across its own dial store and stamp. The swap
/// replaces only one of the `replaceable` dials (the shared dial when the
/// retune began, or the rig dial it read before writing) or `to_hz` itself,
/// so a writer that stored another dial before stamping it also wins.
/// Returns whether the retune's dial is published.
fn publish_retuned_dial(
    last_freq_command: &std::sync::Mutex<Option<(u64, Instant)>>,
    requested_at: Instant,
    mode_dial: &super::mode_dial::ModeDialState,
    operating_frequency_hz: &std::sync::atomic::AtomicU64,
    replaceable: [u64; 2],
    to_hz: u64,
) -> bool {
    let Ok(anchor) = last_freq_command.lock() else {
        return false;
    };
    if let Some(stamp) = anchor.filter(|(_, at)| *at > requested_at) {
        mode_dial.defer_confirmed_dial(stamp, to_hz);
        return false;
    }
    operating_frequency_hz
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |dial| {
            (dial == to_hz || replaceable.contains(&dial)).then_some(to_hz)
        })
        .is_ok()
}

/// PAN-532: whether an operator or autonomous dial command (band key, Shift+F,
/// spot call, band hop) was stamped after `since`. A poisoned anchor counts
/// as superseded, so the retune never writes on uncertain state.
fn dial_commanded_since(
    last_freq_command: &std::sync::Mutex<Option<(u64, Instant)>>,
    since: Instant,
) -> bool {
    last_freq_command
        .lock()
        .map_or(true, |anchor| anchor.is_some_and(|(_, at)| at > since))
}

/// PAN-532: log a retune outcome and tell the TUI relay what to show.
async fn report_retune_outcome(
    bus: &MessageBus,
    request: super::mode_dial::RetuneRequest,
    outcome: super::mode_dial::RetuneOutcome,
) {
    use super::mode_dial::RetuneOutcome;
    let mode = super::mode_str(request.to);
    let retuned = match outcome {
        RetuneOutcome::Retuned { from_hz, to_hz } => {
            info!(target: "rig", "Retuned the rig for {mode}: {from_hz} Hz -> {to_hz} Hz");
            Some((from_hz, to_hz))
        }
        RetuneOutcome::NotStandard { dial_hz } => {
            info!(
                target: "rig",
                "Mode switch to {mode}: dial {dial_hz} Hz is not the {} standard dial; left alone",
                super::mode_str(request.from)
            );
            // The fresh read is the confirmed dial: show it, so a same-band
            // front-panel tune or an earlier switch's retune is not left
            // behind a stale title (`from == to` means "left alone").
            (dial_hz != 0).then_some((dial_hz, dial_hz))
        }
        RetuneOutcome::Stale | RetuneOutcome::Blocked => {
            debug!(target: "rig", "Mode retune for {mode} skipped: {outcome:?}");
            None
        }
        _ => None,
    };
    let warning = outcome.warning(request.to);
    if let Some(text) = &warning {
        warn!(target: "rig", "{text} ({outcome:?})");
    }
    if retuned.is_none() && warning.is_none() {
        return;
    }
    if let Some((_, hz)) = retuned.filter(|(from, to)| from != to) {
        let dial = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Tui,
            MessageType::RigControl(crate::message_bus::RigControlMessage::FrequencyResponse {
                vfo: 0,
                frequency: hz,
            }),
            Instant::now(),
        );
        let _ = bus.send_message(dial).await;
    }
    let notice = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::RigControl(crate::message_bus::RigControlMessage::ModeDialNotice {
            mode: request.to,
            generation: request.generation,
            retuned,
            warning,
        }),
        Instant::now(),
    );
    let _ = bus.send_message(notice).await;
}

async fn report_rig_error(message_bus: &MessageBus, text: String) {
    let err = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::Error {
            component_id: ComponentId::Hamlib,
            error_message: text.clone(),
            error_code: None,
        },
        Instant::now(),
    );
    let _ = message_bus.send_message(err).await;
    let diag = ComponentMessage::new(
        ComponentId::Hamlib,
        ComponentId::Tui,
        MessageType::DiagnosticEvent {
            target: "rig.cat",
            level: pancetta_core::DiagnosticLevel::Warn,
            text,
            qso_id: None,
            callsign: None,
        },
        Instant::now(),
    );
    let _ = message_bus.send_message(diag).await;
}

#[cfg(test)]
mod child_task_crashed_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// PAN-19 MEDIUM #1: a child that has already exited (expectedly, once
    /// `shutdown` is observed) must NOT be classified as a crash once
    /// `shutdown` is set -- even though the OUTER loop's own
    /// `!shutdown.load(...)` guard may have already been checked (and
    /// passed) before the child actually exited, this function is the
    /// second, authoritative check and must re-confirm `shutdown` itself.
    #[tokio::test]
    async fn ignores_a_child_that_exited_once_shutdown_is_set() {
        let shutdown = AtomicBool::new(true);
        let handle = tokio::spawn(async {});
        // Let the trivial task actually finish.
        for _ in 0..1000 {
            if handle.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            handle.is_finished(),
            "test setup: child should have finished"
        );

        assert!(
            !child_task_crashed(
                || std::slice::from_ref(&handle)
                    .iter()
                    .any(|h| h.is_finished()),
                || shutdown.load(Ordering::Acquire),
            ),
            "a child observed exiting during shutdown must not be treated as a crash"
        );
    }

    /// The flip side: outside of shutdown, a finished child IS a real crash
    /// and must still be flagged.
    #[tokio::test]
    async fn flags_a_real_crash_when_not_shutting_down() {
        let shutdown = AtomicBool::new(false);
        let handle = tokio::spawn(async {});
        for _ in 0..1000 {
            if handle.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            handle.is_finished(),
            "test setup: child should have finished"
        );

        assert!(
            child_task_crashed(
                || std::slice::from_ref(&handle)
                    .iter()
                    .any(|h| h.is_finished()),
                || shutdown.load(Ordering::Acquire),
            ),
            "a child that exits outside of shutdown must still be flagged as a crash"
        );
    }

    #[tokio::test]
    async fn no_crash_when_all_children_still_running() {
        let shutdown = AtomicBool::new(false);
        let handle = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        assert!(!handle.is_finished());

        assert!(!child_task_crashed(
            || std::slice::from_ref(&handle)
                .iter()
                .any(|h| h.is_finished()),
            || shutdown.load(Ordering::Acquire),
        ));
        handle.abort();
    }

    /// PAN-19 round-1 review (Codex P2): the two tests above don't actually
    /// distinguish CHECK ORDER -- `shutdown` is already fully settled to its
    /// final value before `child_task_crashed` is ever called, so both the
    /// old (`!shutdown.load() && is_finished()`) and new
    /// (`is_finished() && !shutdown.load()`) orderings return the same
    /// answer. The real bug only shows up in the tiny window where
    /// `shutdown` flips (and a child exits because of it) concurrently WITH
    /// the check itself: reading `shutdown` first can observe the stale
    /// `false` moments before the flip, then `is_finished()` (checked
    /// second, further "downstream" of the flip) observes the now-exited
    /// child -- misclassifying an expected shutdown exit as a crash. Reading
    /// `is_finished()` first closes this: a child can only be observed
    /// finished once its exit (and everything causally before it, including
    /// whatever flipped `shutdown`) is visible, so the SECOND read
    /// (`shutdown`, checked only once a finished child is already known)
    /// reliably sees the fresh value.
    ///
    /// PAN-28 (Codex round-2 on PR #254): this used to race a real
    /// background task against 20,000 timing trials, which was
    /// scheduler-dependent -- on a runtime where the two reads always
    /// landed both-pre-flip or both-post-flip, `old_order_misfired` could
    /// stay false forever even though `child_task_crashed` was correct,
    /// and the test's own failure message admitted as much. There's no
    /// timer to pause and no yield point inside `child_task_crashed`'s
    /// synchronous body to synchronize a real thread race on, so instead
    /// this scripts the two reads directly: `FlipTrace::read()` returns
    /// `false` on its first call and `true` on every call after --
    /// modelling "the shutdown flip (and the child exit it causes) lands
    /// in the single gap between whichever two reads the checked ordering
    /// performs" -- with zero dependence on real scheduling.
    ///
    /// PAN-28 round 1 (Codex): drives `child_task_crashed` ITSELF, not a
    /// separately-tested ordering helper it merely delegates to -- see
    /// that function's doc comment for why the two used to be split (and
    /// why splitting them left the wiring at each real call site
    /// untested). Reverting the production order flips this test's first
    /// assertion from pass to fail, no matter where in `child_task_crashed`
    /// that reversion happens.
    #[test]
    fn fixed_order_survives_a_shutdown_flip_the_old_order_misses() {
        struct FlipTrace(std::cell::Cell<u32>);
        impl FlipTrace {
            fn new() -> Self {
                Self(std::cell::Cell::new(0))
            }
            fn read(&self) -> bool {
                self.0.set(self.0.get() + 1);
                self.0.get() >= 2
            }
        }

        let trace = FlipTrace::new();
        assert!(
            !child_task_crashed(|| trace.read(), || trace.read()),
            "fixed order (is_finished first) misclassified a shutdown flip landing \
             between the two reads as a crash"
        );

        let trace = FlipTrace::new();
        let old_order_shutdown_first = !trace.read() && trace.read();
        assert!(
            old_order_shutdown_first,
            "expected the OLD check order (shutdown read before is_finished()) to \
             misclassify a shutdown flip landing between the two reads as a crash -- \
             if this doesn't fire, the trace no longer models the race"
        );
    }
}

#[cfg(test)]
mod children_publish_race_tests {
    //! PAN-19 HIGH regression guard.
    //!
    //! `start_hamlib_component` doesn't accept an injectable rig, so these
    //! tests can't drive a genuinely slow connect through the real function
    //! end to end. Instead this mirrors the exact concurrency SHAPE the fix
    //! establishes -- spawn the child tasks and publish their abort handles
    //! via a oneshot FIRST, then await the (possibly slow) rig connect --
    //! using a real `pancetta_hamlib::MockRig` configured with a multi-second
    //! connect delay, so the "does the children publish depend on connect
    //! completing" property is exercised with genuine async timing, not
    //! just asserted by inspection.
    use super::*;
    use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};

    #[tokio::test]
    async fn children_handles_publish_before_a_slow_rig_connect_completes() {
        let rig = Arc::new(MockRig::new(MockRigConfig {
            // Comfortably past the old hardcoded 1s `children_rx` timeout
            // that used to fire (and bail) under this exact condition, but
            // well under this test's own bound.
            connection_delay_ms: 1_500,
            ..Default::default()
        }));
        let (children_tx, children_rx) = tokio::sync::oneshot::channel::<()>();

        let rig_for_task = rig.clone();
        tokio::spawn(async move {
            // Fixed shape: children published BEFORE the connect sequence,
            // not after.
            let poll_stub = tokio::spawn(async { std::future::pending::<()>().await });
            let watchdog_stub = tokio::spawn(async { std::future::pending::<()>().await });
            let _ = children_tx.send(());
            poll_stub.abort();
            watchdog_stub.abort();

            // The slow part -- must NOT gate the send above.
            let _ = rig_for_task.connect().await;
        });

        tokio::time::timeout(Duration::from_millis(300), children_rx)
            .await
            .expect(
                "children handles must publish promptly, independent of how long \
                     rig.connect() takes",
            )
            .expect("children_tx sender must not have been dropped without sending");
    }

    /// PAN-19 HIGH follow-up (round 3, Codex P1) regression guard.
    ///
    /// The HIGH fix above closed the original bug (children publishing
    /// gated on a slow connect), but that also decoupled "children
    /// published" from "the message loop actually exists to consume a
    /// `SetPtt` command" -- `TxInhibitGuard` (health.rs) releases the
    /// moment `start_hamlib_component` returns, which used to happen
    /// shortly after children published. This pins the GAP between the two
    /// events that `HAMLIB_LOOP_READY_TIMEOUT`'s wait (in the real
    /// `start_hamlib_component`, just above this test module) exists to
    /// respect: children publish immediately, but the separate
    /// "loop ready" signal must NOT fire until AFTER the slow connect
    /// sequence completes -- proving a caller that gates TX un-inhibit on
    /// the LATTER (not just the former) stays correctly blocked for the
    /// whole gap, not just for the ~instant children-publish window.
    #[tokio::test]
    async fn loop_ready_signal_does_not_fire_until_after_a_slow_rig_connect_completes() {
        let rig = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 300,
            ..Default::default()
        }));
        let (children_tx, children_rx) = tokio::sync::oneshot::channel::<()>();
        let (loop_ready_tx, mut loop_ready_rx) = tokio::sync::oneshot::channel::<()>();

        let rig_for_task = rig.clone();
        tokio::spawn(async move {
            let poll_stub = tokio::spawn(async { std::future::pending::<()>().await });
            let watchdog_stub = tokio::spawn(async { std::future::pending::<()>().await });
            let _ = children_tx.send(());
            poll_stub.abort();
            watchdog_stub.abort();

            // The slow part -- mirrors the real connect/PTT-off/frequency
            // -read sequence in `start_hamlib_component`'s spawned task.
            let _ = rig_for_task.connect().await;

            // Fires only after that slow sequence -- mirrors
            // `initial_read_tx`/`loop_ready_tx` firing together right
            // before the real message loop starts.
            let _ = loop_ready_tx.send(());
        });

        // Children publish promptly -- unaffected by this follow-up fix
        // (the HIGH fix's own guarantee still holds).
        tokio::time::timeout(Duration::from_millis(100), children_rx)
            .await
            .expect("children handles must still publish promptly")
            .expect("children_tx sender must not have been dropped without sending");

        // At this point the slow connect (300ms) is still in flight. A
        // caller gating TX un-inhibit on `loop_ready_rx` (rather than on
        // `children_rx`, which already fired) must still see it NOT
        // ready -- this is the exact gap the round-3 fix exists to
        // respect rather than race past.
        assert!(
            matches!(
                loop_ready_rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "loop_ready_rx must not have fired yet -- children publishing must not imply \
             the message loop is ready to consume commands"
        );

        // ...and it DOES eventually fire, once the slow connect finishes --
        // proving the gap closes rather than the signal never arriving.
        tokio::time::timeout(Duration::from_secs(1), loop_ready_rx)
            .await
            .expect("loop_ready_rx must eventually fire once the slow connect finishes")
            .expect("loop_ready_tx sender must not have been dropped without sending");
    }

    /// PAN-19 round-8 review (Codex P1), finding #1: "Set readiness when
    /// the late Hamlib loop starts". An earlier version relied SOLELY on
    /// `start_hamlib_component`'s bounded receive on `loop_ready_rx` to set
    /// `hamlib_command_loop_ready`. If that wait had already elapsed
    /// (dropping the receiver) by the time the spawned task reaches the
    /// readiness point -- e.g. the combined ~23s of upstream waits weren't
    /// enough -- the later `loop_ready_tx.send(())` would have no receiver,
    /// and the atomic would NEVER flip `true`: TX stays muted forever
    /// (until the next restart) even once the rig genuinely recovers, far
    /// worse than the bounded over-caution window being fixed.
    ///
    /// Mirrors that exact scenario: drop `loop_ready_rx` FIRST (simulating
    /// the caller's bounded wait already having timed out), THEN let a
    /// slow-connecting task reach its own readiness point and set a real
    /// `Arc<AtomicBool>` directly -- proving the flag still ends up `true`,
    /// independent of whether anyone was still listening on the oneshot.
    #[tokio::test]
    async fn atomic_flag_is_set_by_the_spawned_task_even_after_the_caller_stopped_listening() {
        let rig = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 200,
            ..Default::default()
        }));
        let hamlib_command_loop_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (loop_ready_tx, loop_ready_rx) = tokio::sync::oneshot::channel::<()>();

        // Simulate `start_hamlib_component`'s bounded wait having ALREADY
        // timed out (and thus dropped its receiver) before the spawned
        // task ever reaches the readiness point.
        drop(loop_ready_rx);

        let rig_for_task = rig.clone();
        let flag_for_task = hamlib_command_loop_ready.clone();
        let handle = tokio::spawn(async move {
            let _ = rig_for_task.connect().await; // the slow part
                                                  // Mirrors the real (fixed) spawned task: set the atomic
                                                  // DIRECTLY, independent of whether `loop_ready_tx` still has a
                                                  // receiver.
            flag_for_task.store(true, Ordering::Release);
            let _ = loop_ready_tx.send(()); // no receiver left -- harmless no-op
        });
        handle.await.expect("task should complete");

        assert!(
            hamlib_command_loop_ready.load(Ordering::Acquire),
            "the atomic flag must be set by the spawned task directly, not stuck false just \
             because the caller's receiver had already gone out of scope"
        );
    }

    /// PAN-19 round-8 review (Codex P1), finding #2: "Verify child
    /// liveness before publishing loop readiness". Reporting readiness
    /// unconditionally ignored that the poll/watchdog children could
    /// already be dead by the time the spawned task reaches the readiness
    /// point (e.g. one panicked during the connect/PTT-off/frequency-read
    /// sequence) -- moments before the message loop's own
    /// `child_task_crashed` check (its very first line) would catch
    /// exactly that and bail the whole generation. That left a window
    /// where TX was reported ready for a generation already about to die
    /// with no command consumer.
    ///
    /// Mirrors the fixed call site directly: a child handle that has
    /// already finished, checked via the real `child_task_crashed` helper
    /// BEFORE reporting readiness -- proving readiness (both the oneshot
    /// send and the atomic flag) is withheld, matching the real
    /// implementation's `if child_task_crashed(...) { /* withhold */ }
    /// else { /* report */ }` shape.
    #[tokio::test]
    async fn readiness_is_withheld_when_a_child_has_already_terminated() {
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hamlib_command_loop_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (loop_ready_tx, loop_ready_rx) = tokio::sync::oneshot::channel::<()>();

        // A poll/watchdog child that already terminated by the time the
        // spawned task reaches the readiness-reporting point.
        let already_dead: tokio::task::JoinHandle<()> = tokio::spawn(async {});
        for _ in 0..1000 {
            if already_dead.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            already_dead.is_finished(),
            "test setup: the child should have finished"
        );
        let still_running = tokio::spawn(async { std::future::pending::<()>().await });
        let spawned_handles = vec![already_dead, still_running];

        // Mirrors the real (fixed) call site exactly: check liveness
        // BEFORE reporting readiness.
        if child_task_crashed(
            || spawned_handles.iter().any(|handle| handle.is_finished()),
            || shutdown.load(Ordering::Acquire),
        ) {
            // Withhold: neither the atomic flag nor the oneshot send.
            // Explicitly drop `loop_ready_tx` without sending, mirroring
            // the real task going on to bail and end.
            drop(loop_ready_tx);
        } else {
            hamlib_command_loop_ready.store(true, Ordering::Release);
            let _ = loop_ready_tx.send(());
        }

        assert!(
            !hamlib_command_loop_ready.load(Ordering::Acquire),
            "the atomic flag must NOT be set when a child has already terminated -- readiness \
             must be withheld, not reported for a generation about to die"
        );
        assert!(
            loop_ready_rx.await.is_err(),
            "loop_ready_rx must resolve as a dropped sender (no readiness reported), not a \
             received value"
        );

        for handle in spawned_handles {
            handle.abort();
        }
    }

    /// PAN-19 round-16 review (Codex P1): "clear readiness as soon as
    /// either Hamlib child exits". `restart_orphan_tests` (below) proves
    /// the real wiring end to end -- aborting a published child's
    /// `AbortHandle` does clear `hamlib_command_loop_ready`. But in that
    /// test the message loop is otherwise idle (its own `while` loop is
    /// cycling a ~10ms `try_recv`-empty sleep), so round 11's PRE-EXISTING
    /// `HamlibLoopReadyGuard` on the message loop itself also notices the
    /// dead child within that same window -- the two mechanisms can't be
    /// timing-distinguished there, and `start_hamlib_component` has no
    /// injection point for a genuinely slow rig I/O call to hold the
    /// message loop busy for a controlled window (same limitation this
    /// module's own doc comment describes for a different mechanism).
    ///
    /// This test instead isolates the SPECIFIC property the finding
    /// describes -- a child's own guard fires independent of whatever the
    /// "message loop" is doing -- using genuine async concurrency: a
    /// simulated "message loop" spawned task sleeps for a controlled
    /// window (standing in for a slow `set_frequency`/`set_split` CAT
    /// await) and does NOT check anything during that window (mirroring
    /// that the real loop's `child_task_crashed` check ONLY runs between
    /// iterations, never during an in-flight I/O await); a separate
    /// simulated "child" task holds the exact real `HamlibLoopReadyGuard`
    /// type this round wires into the poll/watchdog tasks' spawned bodies,
    /// and ends immediately (simulating a crash). Readiness must already
    /// be false well before the simulated slow await completes -- proving
    /// the mechanism does not depend on the busy loop ever getting a
    /// chance to check.
    #[tokio::test]
    async fn a_childs_own_guard_clears_readiness_while_a_simulated_slow_cat_call_is_still_in_flight(
    ) {
        let hamlib_command_loop_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        hamlib_command_loop_ready.store(true, Ordering::Release);
        let current_generation = Arc::new(std::sync::atomic::AtomicU64::new(1));

        // The "message loop": simulates being blocked inside a slow CAT
        // call for 300ms, never checking child liveness during that
        // window (mirrors the real loop, which only calls
        // `child_task_crashed` between `while` iterations -- never while
        // an `.await` on `rig_poll.set_frequency`/`set_split_freq`/
        // `set_split` is in flight). Reports what it observes the instant
        // its simulated I/O "returns".
        let message_loop_flag = hamlib_command_loop_ready.clone();
        let message_loop_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            message_loop_flag.load(Ordering::Acquire)
        });

        // Give the "message loop" task a moment to actually start its
        // sleep before the "child" ends, so this isn't a same-tick race.
        tokio::time::sleep(Duration::from_millis(20)).await;

        // The "child" (poll or watchdog): holds the SAME real
        // `HamlibLoopReadyGuard` type wired into their spawned bodies,
        // still in generation 1 (same as `current_generation`, so its
        // drop must still clear -- this test isn't exercising round 17's
        // cross-generation no-op, just the round-16 mechanism it wraps),
        // and ends immediately -- simulating a crash mid-CAT-await.
        let child_flag = hamlib_command_loop_ready.clone();
        let child_generation = current_generation.clone();
        tokio::spawn(async move {
            let _child_guard = HamlibLoopReadyGuard::new(child_flag, 1, child_generation);
        })
        .await
        .expect("simulated child task must not panic");

        // Readiness must ALREADY be false now -- ~280ms before the
        // simulated slow CAT call even returns, let alone before any
        // "message loop" code could have checked anything.
        assert!(
            !hamlib_command_loop_ready.load(Ordering::Acquire),
            "the child's own guard must clear readiness immediately on its own exit, without \
             waiting for the busy message loop to get back around to a liveness check"
        );

        let seen_once_the_slow_call_finally_returns = message_loop_task.await.unwrap();
        assert!(
            !seen_once_the_slow_call_finally_returns,
            "readiness must still read false once the simulated slow CAT call finishes -- it \
             was never the message loop's own check that cleared it"
        );
    }
}

#[cfg(test)]
mod restart_orphan_tests {
    //! PAN-19 MEDIUM #2: a watchdog orphaned by a teardown whose 3 PTT-off
    //! attempts all failed (see `teardown_hamlib`'s `hamlib_orphans.push`)
    //! must not survive past the NEXT successful restart -- it would carry
    //! a stale `ptt_on_since` from the OLD generation and could still fire
    //! `set_ptt(Off)` on the NEW generation's rig client mid-transmission.
    use super::*;
    use pancetta_config::Config;
    use std::sync::atomic::AtomicBool;

    /// Local copy of the same direct-construction pattern used by
    /// `mod.rs`'s `test_coordinator_creation` / `health.rs`'s
    /// `test_coordinator` -- no shared helper exists yet for this module.
    async fn test_coordinator() -> super::super::ApplicationCoordinator {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    #[tokio::test]
    async fn successful_start_aborts_a_watchdog_orphaned_by_a_prior_failed_teardown() {
        let mut coordinator = test_coordinator().await;

        // Simulate a PRIOR teardown whose 3 PTT-off attempts all failed:
        // `teardown_hamlib` pushed the (still running) watchdog's
        // `AbortHandle` onto `hamlib_orphans` instead of aborting it.
        let orphan_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        coordinator.hamlib_orphans.push(orphan_task.abort_handle());
        assert!(!orphan_task.is_finished());

        // Config::default() has rig control disabled, so this takes the
        // mock-rig path -- no real hardware/rigctld needed, and it
        // completes quickly and deterministically.
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");

        assert!(
            coordinator.hamlib_orphans.is_empty(),
            "orphans must be drained once the new Hamlib generation successfully starts"
        );

        for _ in 0..1000 {
            if orphan_task.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            orphan_task.is_finished(),
            "the watchdog orphaned by a prior failed teardown must be aborted once the new \
             generation starts, not left running with a stale ptt_on_since from the old one"
        );

        // PAN-19 round-8 review: `hamlib_command_loop_ready` is now set by
        // the SPAWNED task itself, asynchronously, rather than
        // synchronously within `start_hamlib_component`'s own return path
        // (which on the mock-rig path returns almost immediately). Poll
        // for it briefly rather than asserting immediately -- proving the
        // real, end-to-end integration point (not just the mirrored-shape
        // tests in `children_publish_race_tests`) actually flips this flag
        // true for a genuinely successful start.
        // `yield_now()` alone doesn't reliably advance real time on a
        // `current_thread` runtime while the spawned task is genuinely
        // asleep inside `MockRig::connect()`'s ~100ms delay -- use a real
        // (short) sleep between polls so this doesn't spuriously fail
        // before the spawned task has had a real chance to run.
        for _ in 0..50 {
            if coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire),
            "hamlib_command_loop_ready must end up true once the real spawned task reaches \
             its message loop on a genuinely successful start"
        );

        coordinator
            .shutdown_signal
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// PAN-19 round-16 review (Codex P1) regression guard: "clear
    /// readiness as soon as either Hamlib child exits". Drives the REAL
    /// `start_hamlib_component` end to end (mock-rig path, same as the
    /// test above) to a genuinely-ready generation, then aborts the
    /// PUBLISHED poll child's `AbortHandle` directly -- exactly what a
    /// crash of that task looks like from the outside (tokio cancels it
    /// at its next await point, dropping its locals, including the
    /// `_poll_ready_guard` this round wired into its spawned body). Before
    /// this fix, only the message loop's OWN `HamlibLoopReadyGuard`
    /// existed, so nothing would clear readiness until the message loop's
    /// own between-message `child_task_crashed` check happened to run --
    /// this test proves the poll child clears it ITSELF, without the
    /// message loop doing anything (it's never even ticked here).
    #[tokio::test]
    async fn aborting_the_poll_child_clears_readiness_without_the_message_loop_doing_anything() {
        let mut coordinator = test_coordinator().await;
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");

        for _ in 0..50 {
            if coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire),
            "test setup invariant: readiness must be true before simulating the child crash"
        );

        // Simulate the poll child crashing/exiting -- abort it directly,
        // exactly as tokio would cancel it on a real panic or task end.
        coordinator
            .hamlib_children
            .as_ref()
            .expect("children must be published by a successful start")
            .poll
            .abort();

        // Readiness must clear promptly -- well within a couple of ticks,
        // NOT waiting for anything resembling the message loop's own
        // ~10ms `try_recv`-empty sleep interval to accumulate over many
        // iterations of an unrelated check.
        let mut cleared = false;
        for _ in 0..50 {
            if !coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire)
            {
                cleared = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            cleared,
            "aborting the poll child must clear hamlib_command_loop_ready itself, directly -- \
             not depend on the message loop's own crash check ever running"
        );

        coordinator
            .shutdown_signal
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Same as above, for the watchdog child -- both children must clear
    /// readiness on their own exit, not just the poll task.
    #[tokio::test]
    async fn aborting_the_watchdog_child_clears_readiness_without_the_message_loop_doing_anything()
    {
        let mut coordinator = test_coordinator().await;
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");

        for _ in 0..50 {
            if coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire),
            "test setup invariant: readiness must be true before simulating the child crash"
        );

        coordinator
            .hamlib_children
            .as_ref()
            .expect("children must be published by a successful start")
            .watchdog
            .abort();

        let mut cleared = false;
        for _ in 0..50 {
            if !coordinator
                .hamlib_command_loop_ready
                .load(std::sync::atomic::Ordering::Acquire)
            {
                cleared = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            cleared,
            "aborting the watchdog child must clear hamlib_command_loop_ready itself, directly \
             -- not depend on the message loop's own crash check ever running"
        );

        coordinator
            .shutdown_signal
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
mod orphan_ptt_confirmation_tests {
    //! PAN-19 round-12 review (Codex P1) regression guard: "retain the old
    //! watchdog until PTT-off is confirmed". `restart_orphan_tests` above
    //! (pre-existing, still green) already proves the POSITIVE case
    //! end-to-end through the real `start_hamlib_component` -- a
    //! successful mock-rig start (PTT-off succeeds by default) drains the
    //! orphan. What round 1's original fix got wrong was aborting the
    //! orphan on nothing stronger than "children published", BEFORE the
    //! new generation's own PTT-off had even been attempted -- which
    //! `start_hamlib_component`'s mock-rig path can't be made to
    //! reproduce directly (it always constructs a default, non-failing
    //! `MockRig`, with no injection point for a failing one -- see
    //! `children_publish_race_tests`' doc comment for the same limitation
    //! on a different mechanism).
    //!
    //! `orphan_safe_to_abort` is unit-tested directly below for the exact
    //! branch logic (real oneshot/timeout primitives, all four outcomes).
    //! The two integration-style tests after it mirror the orphan-drain
    //! call site's exact concurrency SHAPE -- real `AbortHandle`s, a real
    //! oneshot, a real bounded `timeout` -- to prove the retain/drain
    //! wiring itself, not just the branch predicate in isolation.
    use super::*;

    #[tokio::test]
    async fn orphan_safe_to_abort_is_true_only_for_an_explicit_positive_confirmation() {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        let _ = tx.send(true);
        assert!(
            orphan_safe_to_abort(tokio::time::timeout(Duration::from_millis(50), rx).await),
            "an explicit `true` confirmation must be safe to abort on"
        );
    }

    #[tokio::test]
    async fn orphan_safe_to_abort_is_false_for_an_explicit_negative_confirmation() {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        let _ = tx.send(false);
        assert!(
            !orphan_safe_to_abort(tokio::time::timeout(Duration::from_millis(50), rx).await),
            "an explicit `false` confirmation (PTT-off failed AND no active tracker) must \
             never be treated as safe to abort"
        );
    }

    #[tokio::test]
    async fn orphan_safe_to_abort_is_false_when_the_sender_drops_without_sending() {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        drop(tx); // the spawned task died before reaching `ptt_safe_tx.send`
        assert!(
            !orphan_safe_to_abort(tokio::time::timeout(Duration::from_millis(50), rx).await),
            "a dropped confirmation sender must fail safe, not be treated as a green light"
        );
    }

    #[tokio::test]
    async fn orphan_safe_to_abort_is_false_when_the_wait_times_out() {
        let (_tx, rx) = tokio::sync::oneshot::channel::<bool>();
        // `_tx` is held (not sent, not dropped) so `rx` never resolves --
        // the bounded wait itself must elapse.
        assert!(
            !orphan_safe_to_abort(tokio::time::timeout(Duration::from_millis(20), rx).await),
            "a confirmation that never arrives in time must fail safe, not be treated as a \
             green light"
        );
    }

    #[test]
    fn orphan_release_is_safe_requires_both_conditions() {
        assert!(
            orphan_release_is_safe(true, true),
            "release must be safe when both the confirmation and a fresh liveness check agree"
        );
        assert!(
            !orphan_release_is_safe(false, true),
            "a live replacement watchdog alone is not enough without a positive confirmation"
        );
        assert!(
            !orphan_release_is_safe(true, false),
            "a positive (possibly stale) confirmation alone is not enough without a FRESH \
             liveness check confirming the replacement watchdog is still alive"
        );
        assert!(!orphan_release_is_safe(false, false));
    }

    /// Mirrors the real orphan-drain call site's exact shape: an orphan
    /// `AbortHandle`, a `ptt_safe_tx`/`ptt_safe_rx` oneshot that resolves
    /// to `false`, a live replacement watchdog, and the same bounded-
    /// `timeout` + `orphan_safe_to_abort` + `orphan_release_is_safe` +
    /// conditional-drain sequence `start_hamlib_component` runs. The
    /// orphan must survive: it may be the only task still trying to unkey
    /// a physically-keyed radio.
    #[tokio::test]
    async fn the_drain_call_site_retains_the_orphan_when_ptt_safety_is_not_confirmed() {
        let orphan_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let mut hamlib_orphans = vec![orphan_task.abort_handle()];
        let replacement_watchdog = tokio::spawn(async { std::future::pending::<()>().await });

        let (ptt_safe_tx, ptt_safe_rx) = tokio::sync::oneshot::channel::<bool>();
        let _ = ptt_safe_tx.send(false);

        if !hamlib_orphans.is_empty() {
            let confirmed_safe = orphan_safe_to_abort(
                tokio::time::timeout(Duration::from_millis(200), ptt_safe_rx).await,
            );
            let replacement_watchdog_alive = !replacement_watchdog.is_finished();
            if orphan_release_is_safe(confirmed_safe, replacement_watchdog_alive) {
                for orphan in hamlib_orphans.drain(..) {
                    orphan.abort();
                }
            }
        }

        assert!(
            !hamlib_orphans.is_empty(),
            "an orphan must be RETAINED (not drained) when the new generation hasn't \
             confirmed PTT-off is safe"
        );
        assert!(
            !orphan_task.is_finished(),
            "the retained orphan watchdog must still be running, not aborted"
        );

        orphan_task.abort();
        replacement_watchdog.abort();
    }

    /// The flip side, same shape: a `true` confirmation AND a live
    /// replacement watchdog drains (aborts) the orphan.
    #[tokio::test]
    async fn the_drain_call_site_drains_the_orphan_once_ptt_safety_is_confirmed() {
        let orphan_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let mut hamlib_orphans = vec![orphan_task.abort_handle()];
        let replacement_watchdog = tokio::spawn(async { std::future::pending::<()>().await });

        let (ptt_safe_tx, ptt_safe_rx) = tokio::sync::oneshot::channel::<bool>();
        let _ = ptt_safe_tx.send(true);

        if !hamlib_orphans.is_empty() {
            let confirmed_safe = orphan_safe_to_abort(
                tokio::time::timeout(Duration::from_millis(200), ptt_safe_rx).await,
            );
            let replacement_watchdog_alive = !replacement_watchdog.is_finished();
            if orphan_release_is_safe(confirmed_safe, replacement_watchdog_alive) {
                for orphan in hamlib_orphans.drain(..) {
                    orphan.abort();
                }
            }
        }

        assert!(
            hamlib_orphans.is_empty(),
            "the orphan must be drained once the new generation confirms PTT-off is safe"
        );
        for _ in 0..1000 {
            if orphan_task.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            orphan_task.is_finished(),
            "the drained orphan must actually be aborted"
        );

        replacement_watchdog.abort();
    }

    /// PAN-19 round-17 review (Codex P1) regression guard: "recheck
    /// watchdog liveness before releasing the orphan". The exact scenario
    /// the finding describes: `ptt_safe` confirmed `true` (buffered,
    /// e.g. because the replacement watchdog inherited an active PTT
    /// timer), but the replacement watchdog has since DIED -- by the time
    /// the drain site actually acts on that buffered confirmation, there
    /// is no longer anything alive to vouch for. The orphan must be
    /// RETAINED, not released: it may be the only thing left that could
    /// ever retry the physical unkey.
    #[tokio::test]
    async fn the_drain_call_site_retains_the_orphan_when_the_replacement_watchdog_has_died() {
        let orphan_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let mut hamlib_orphans = vec![orphan_task.abort_handle()];

        // The replacement watchdog already dead by the time the drain
        // site checks it -- simulates it having sent its `ptt_safe`
        // confirmation and then crashed/exited before this ran.
        let replacement_watchdog = tokio::spawn(async {});
        for _ in 0..1000 {
            if replacement_watchdog.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            replacement_watchdog.is_finished(),
            "test setup: the replacement watchdog should have finished"
        );

        let (ptt_safe_tx, ptt_safe_rx) = tokio::sync::oneshot::channel::<bool>();
        let _ = ptt_safe_tx.send(true);

        if !hamlib_orphans.is_empty() {
            let confirmed_safe = orphan_safe_to_abort(
                tokio::time::timeout(Duration::from_millis(200), ptt_safe_rx).await,
            );
            assert!(
                confirmed_safe,
                "test setup: the buffered ptt_safe confirmation must be positive"
            );
            let replacement_watchdog_alive = !replacement_watchdog.is_finished();
            if orphan_release_is_safe(confirmed_safe, replacement_watchdog_alive) {
                for orphan in hamlib_orphans.drain(..) {
                    orphan.abort();
                }
            }
        }

        assert!(
            !hamlib_orphans.is_empty(),
            "the orphan must be RETAINED when the replacement watchdog it was vouched by has \
             since died, even though the buffered ptt_safe confirmation was positive"
        );
        assert!(
            !orphan_task.is_finished(),
            "the retained orphan watchdog must still be running, not aborted"
        );

        orphan_task.abort();
    }
}

#[cfg(test)]
mod teardown_stall_tests {
    //! PAN-19 LOW / round-2 review (Codex P1): `teardown_hamlib`'s PTT-off
    //! retry loop runs on the coordinator's main supervision task, so its
    //! up-to-~10s worst case (3 attempts x up to 3s send + a 500ms
    //! inter-attempt sleep) stalls `check_task_handles`'s own re-entry -- a
    //! second concurrent component failure sits undiscovered in
    //! `named_task_handles` until teardown returns.
    //!
    //! An earlier version of this fix skipped the inter-attempt sleep
    //! whenever another component's task had already finished, to shorten
    //! that stall. Codex's round-2 review correctly flagged that as a
    //! regression: it let an unrelated failure elsewhere burn through all 3
    //! PTT-off attempts back-to-back, with no pause for a
    //! transiently-unavailable rig link to recover between tries --
    //! weakening the confirmed-unkey guarantee. These tests now cover the
    //! reverted (correct) behavior: the retry loop's own pacing stays fully
    //! intact and uninterrupted regardless of what else is happening
    //! elsewhere in the coordinator -- the fix only adds a read-only
    //! diagnostic log, it never shortens or skips a wait.
    use super::*;
    use pancetta_config::Config;
    use pancetta_hamlib::{MockRig, RigControl};
    use std::sync::atomic::AtomicBool;

    async fn test_coordinator() -> super::super::ApplicationCoordinator {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// An UNconnected `MockRig`'s `set_ptt` deterministically fails every
    /// time ("Mock rig not connected"), so this exercises all 3 retry
    /// attempts (and both inter-attempt sleeps) every run.
    fn disconnected_mock_rig() -> Arc<MockRig> {
        Arc::new(MockRig::default())
    }

    /// The regression guard: a concurrent, unrelated component failure
    /// (already sitting finished in `named_task_handles` before teardown
    /// even starts -- the most favorable case for the reverted
    /// "skip the sleep" optimization to have kicked in) must NOT shorten or
    /// skip the PTT-off retry pacing at all.
    #[tokio::test]
    async fn concurrent_unrelated_failure_does_not_shorten_ptt_off_retry_pacing() {
        let mut coordinator = test_coordinator().await;
        coordinator.rig_handle = Some(disconnected_mock_rig());

        let finished: tokio::task::JoinHandle<anyhow::Result<()>> = tokio::spawn(async { Ok(()) });
        for _ in 0..1000 {
            if finished.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(finished.is_finished(), "test setup: should have finished");
        coordinator
            .named_task_handles
            .push((ComponentId::DxCluster, finished));

        let start = std::time::Instant::now();
        coordinator.teardown_hamlib().await;
        let elapsed = start.elapsed();

        // 2 inter-attempt sleeps x 500ms between the 3 (always-failing)
        // attempts -- this must hold even with another component's
        // finished task already sitting in `named_task_handles`.
        assert!(
            elapsed >= Duration::from_millis(900),
            "a concurrent unrelated-component failure must not shorten or skip the PTT-off \
             retry loop's own pacing -- took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn still_sleeps_between_attempts_when_nothing_else_is_pending() {
        let mut coordinator = test_coordinator().await;
        coordinator.rig_handle = Some(disconnected_mock_rig());

        let start = std::time::Instant::now();
        coordinator.teardown_hamlib().await;
        let elapsed = start.elapsed();

        assert!(
            elapsed >= Duration::from_millis(900),
            "teardown_hamlib should sleep between PTT-off retry attempts -- took {elapsed:?}"
        );
    }
}

#[cfg(test)]
mod ptt_off_unconfirmed_tests {
    //! PAN-89: `ptt_off_unconfirmed` latches exactly where teardown retains
    //! the PTT watchdog ("watchdog retained") and clears only on a
    //! rig-confirmed PTT-off.
    use super::*;
    use pancetta_config::Config;
    use pancetta_hamlib::{MockRig, RigControl};
    use std::sync::atomic::{AtomicBool, AtomicU64};

    /// Same direct-construction shape as `restart_orphan_tests::test_coordinator`.
    async fn test_coordinator() -> super::super::ApplicationCoordinator {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// A child task that stays alive for the whole test.
    fn long_running_child() -> tokio::task::AbortHandle {
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        })
        .abort_handle()
    }

    #[tokio::test]
    async fn teardown_that_cannot_force_ptt_off_latches_ptt_off_unconfirmed() {
        let mut coordinator = test_coordinator().await;
        // An unconnected MockRig's `set_ptt` always fails, so all 3 PTT-off
        // attempts fail and teardown keeps the watchdog.
        coordinator.rig_handle = Some(Arc::new(MockRig::default()));
        coordinator.hamlib_children = Some(HamlibChildren {
            poll: long_running_child(),
            watchdog: long_running_child(),
        });
        assert!(!coordinator.ptt_off_unconfirmed.load(Ordering::Acquire));

        coordinator.teardown_hamlib().await;

        assert!(
            coordinator.ptt_off_unconfirmed.load(Ordering::Acquire),
            "a teardown that could not force PTT off must latch ptt_off_unconfirmed"
        );
        assert_eq!(coordinator.hamlib_orphans.len(), 1);
        for orphan in coordinator.hamlib_orphans.drain(..) {
            orphan.abort();
        }
    }

    #[tokio::test]
    async fn teardown_that_forces_ptt_off_clears_ptt_off_unconfirmed() {
        let mut coordinator = test_coordinator().await;
        let rig = Arc::new(MockRig::default());
        rig.connect().await.expect("mock rig connects");
        coordinator.rig_handle = Some(rig);
        // Stands in for a real CAT link: the MockRig answers like one.
        coordinator.rig_handle_is_real = true;
        coordinator
            .ptt_off_unconfirmed
            .store(true, Ordering::Release);

        coordinator.teardown_hamlib().await;

        assert!(
            !coordinator.ptt_off_unconfirmed.load(Ordering::Acquire),
            "a rig-confirmed teardown PTT-off must clear ptt_off_unconfirmed"
        );
        assert!(coordinator.hamlib_orphans.is_empty());
    }

    #[tokio::test]
    async fn mock_rig_teardown_ptt_off_does_not_clear_ptt_off_unconfirmed() {
        let mut coordinator = test_coordinator().await;
        let rig = Arc::new(MockRig::default());
        rig.connect().await.expect("mock rig connects");
        coordinator.rig_handle = Some(rig);
        coordinator.rig_handle_is_real = false;
        coordinator
            .ptt_off_unconfirmed
            .store(true, Ordering::Release);

        coordinator.teardown_hamlib().await;

        assert!(
            coordinator.ptt_off_unconfirmed.load(Ordering::Acquire),
            "a MockRig accepting PTT-off is not the radio confirming it"
        );
    }

    #[tokio::test]
    async fn mock_rig_start_keeps_ptt_off_unconfirmed() {
        let mut coordinator = test_coordinator().await;
        coordinator
            .ptt_off_unconfirmed
            .store(true, Ordering::Release);

        // Config::default() has rig control disabled: the mock-rig path,
        // whose startup `set_ptt(Off)` succeeds against the MockRig. That
        // says nothing about the radio, so the latch must stay set.
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");
        assert!(!coordinator.rig_handle_is_real);

        for _ in 0..100 {
            if coordinator
                .hamlib_command_loop_ready
                .load(Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(coordinator
            .hamlib_command_loop_ready
            .load(Ordering::Acquire));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            coordinator.ptt_off_unconfirmed.load(Ordering::Acquire),
            "a mock-rig start must not claim the radio confirmed PTT off"
        );

        coordinator.shutdown_signal.store(true, Ordering::Release);
    }

    #[test]
    fn confirm_ptt_off_reports_whether_it_was_latched() {
        let flag = AtomicBool::new(true);
        let confirms = AtomicU64::new(0);
        assert!(
            !confirm_ptt_off(&flag, &confirms, false),
            "a mock rig's PTT-off confirms nothing"
        );
        assert!(flag.load(Ordering::Acquire), "and leaves the latch set");
        assert_eq!(confirms.load(Ordering::Acquire), 0, "nor counts");
        assert!(
            confirm_ptt_off(&flag, &confirms, true),
            "a latched flag reports true"
        );
        assert!(!flag.load(Ordering::Acquire), "and is cleared");
        assert!(
            !confirm_ptt_off(&flag, &confirms, true),
            "an unlatched flag reports false"
        );
        assert!(!flag.load(Ordering::Acquire));
        assert_eq!(confirms.load(Ordering::Acquire), 2);
    }

    /// Review (PR #420): the watchdog confirming PTT off while teardown's
    /// attempts fail must not be overwritten by teardown's failure latch.
    #[test]
    fn a_confirmation_during_failed_teardown_attempts_keeps_the_latch_clear() {
        let flag = AtomicBool::new(false);
        let confirms = AtomicU64::new(0);
        let before = confirms.load(Ordering::SeqCst);
        // The watchdog forces PTT off while teardown's attempts are failing.
        assert!(!confirm_ptt_off(&flag, &confirms, true));
        latch_ptt_off_unconfirmed_unless_confirmed_since(&flag, &confirms, before);
        assert!(
            !flag.load(Ordering::Acquire),
            "the watchdog's confirmed unkey must win over the failure latch"
        );
    }

    #[test]
    fn a_failed_teardown_with_no_confirmation_latches() {
        let flag = AtomicBool::new(false);
        let confirms = AtomicU64::new(0);
        let before = confirms.load(Ordering::SeqCst);
        // A mock rig's success is not a confirmation either.
        assert!(!confirm_ptt_off(&flag, &confirms, false));
        latch_ptt_off_unconfirmed_unless_confirmed_since(&flag, &confirms, before);
        assert!(flag.load(Ordering::Acquire));
        // A later rig-confirmed PTT-off clears it.
        assert!(confirm_ptt_off(&flag, &confirms, true));
        assert!(!flag.load(Ordering::Acquire));
    }
}

#[cfg(test)]
mod teardown_replay_tests {
    //! PAN-19 LOW / round-2 review (Codex P1): the message re-injection
    //! loop at the end of `teardown_hamlib` originally used a *blocking*
    //! `crossbeam_channel::Sender::send` inside an async fn. Normally
    //! harmless -- `teardown_hamlib`'s drain immediately before it just
    //! freed exactly as many slots as it collected messages to replay, so
    //! a fresh `teardown_hamlib` call can never itself construct a full
    //! channel at replay time (replay count is provably <= drain count <=
    //! channel capacity, with no `.await` between the two loops for
    //! anything else to interleave through). The real risk is a genuinely
    //! concurrent producer on another OS thread racing into that gap --
    //! which, being a true multi-thread race on a single-instruction-wide
    //! window, isn't reliably reproducible by a test driving real
    //! wall-clock timing (confirmed: an earlier version of this test tried
    //! exactly that with a sustained background "saturator" task and did
    //! not manage to trigger the blocking path even once).
    //!
    //! The fix (round 1) replaced the blocking `send` with a single
    //! `try_send`, dropping the message on `Full`. Round-2 review correctly
    //! flagged unconditional dropping as unsafe for a preserved `SetPtt {
    //! state: false }` unkey, so the replay step is now its own method,
    //! `replay_or_fallback` (bounded retry, plus a direct-rig fallback
    //! specifically for PTT-off) -- see its own doc comment for the full
    //! reasoning. Extracting it as a standalone method also makes the
    //! "channel stays full for the whole retry window" scenario
    //! deterministically testable in isolation from `teardown_hamlib`'s own
    //! drain (which otherwise structurally guarantees room, as above): a
    //! channel pre-filled by the TEST, then handed directly to
    //! `replay_or_fallback`, stays full for that entire isolated call since
    //! nothing else ever touches it -- no race needed. See
    //! `replay_or_fallback_commands_ptt_off_directly_when_channel_stays_full`
    //! and its sibling below.
    use super::*;
    use pancetta_config::Config;

    async fn test_coordinator() -> super::super::ApplicationCoordinator {
        let config = Config::default();
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    fn set_freq_msg() -> ComponentMessage {
        ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14_074_000,
            }),
            Instant::now(),
        )
    }

    /// PAN-19 round-11 review (Codex P1): a fresh "nothing applied yet"
    /// supersession tracker for `deliver_pending_hamlib_state` -- tests
    /// that aren't specifically exercising the supersession check use
    /// this so delivery behaves exactly as it did before that check
    /// existed (never treats anything as stale).
    fn no_supersession() -> std::sync::Arc<std::sync::Mutex<Option<u64>>> {
        std::sync::Arc::new(std::sync::Mutex::new(None))
    }

    /// The frequency sibling of `no_supersession()` -- PAN-35 keyed
    /// `last_applied_frequency_id` by VFO, so its "nothing applied yet"
    /// state is an empty map rather than `None`.
    fn no_frequency_supersession(
    ) -> std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>> {
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()))
    }

    /// PAN-19 round-17 review (Codex P1), updated round-19 (now a count,
    /// not a boolean): a fresh, not-in-flight tracker for
    /// `deliver_pending_hamlib_state`'s `hamlib_command_in_flight` param --
    /// tests not specifically exercising that count use this.
    fn not_in_flight() -> std::sync::Arc<std::sync::atomic::AtomicU32> {
        std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0))
    }

    /// PAN-19 round-19 review (Codex P1): a fresh "nothing producer-marked"
    /// tracker for `deliver_pending_hamlib_state`'s
    /// `producer_marked_frequency_id`/`producer_marked_split_id` params --
    /// tests not specifically exercising that retirement mechanism use
    /// this.
    fn no_producer_mark() -> std::sync::Arc<std::sync::Mutex<Option<u64>>> {
        std::sync::Arc::new(std::sync::Mutex::new(None))
    }

    /// The frequency sibling of `no_producer_mark()` -- PAN-35 keyed
    /// `producer_marked_frequency_id` by VFO.
    fn no_frequency_producer_mark(
    ) -> std::sync::Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, u64>>> {
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()))
    }

    /// The exact mechanism: `try_send` on a full bounded channel returns
    /// `Err(Full)` immediately rather than blocking the calling thread.
    #[test]
    fn try_send_on_a_full_channel_returns_immediately_instead_of_blocking() {
        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("first send fills the one slot");

        let start = std::time::Instant::now();
        let result = sender.try_send(set_freq_msg());
        let elapsed = start.elapsed();

        assert!(
            matches!(result, Err(crossbeam_channel::TrySendError::Full(_))),
            "try_send on a full channel must return Err(Full), not succeed or panic"
        );
        assert!(
            elapsed < Duration::from_millis(50),
            "try_send must return immediately rather than blocking -- took {elapsed:?}"
        );
    }

    /// Normal-path integration coverage: `teardown_hamlib`'s replay of a
    /// drained "safe" message back onto a freshly-emptied channel must
    /// still work and complete quickly (the drain-then-replay sequence can
    /// never itself overflow the channel it just emptied -- see the module
    /// doc comment above).
    #[tokio::test]
    async fn teardown_retires_queued_key_intents_before_confirming_receive() {
        use pancetta_hamlib::RigControl;
        let mut coordinator = test_coordinator().await;
        let rig = Arc::new(pancetta_hamlib::MockRig::default());
        rig.connect().await.unwrap();
        coordinator.rig_handle = Some(rig);
        coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Hamlib)
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                super::super::tx::send_ptt_command(
                    &coordinator.message_bus,
                    ComponentId::Ft8Transmitter,
                    true,
                    || true
                ),
                crate::message_bus::SendIfOutcome::Enqueued
            );
        }
        assert!(!coordinator.message_bus.receive_gain.receiving());
        coordinator.teardown_hamlib().await;
        assert!(coordinator.message_bus.receive_gain.receiving());
        assert!(coordinator.message_bus.receive_gain.reserve());
    }

    #[tokio::test]
    async fn teardown_replays_a_safe_message_and_completes_quickly() {
        let mut coordinator = test_coordinator().await;
        coordinator.rig_handle = None; // skip the PTT-off retry loop entirely

        let (sender, receiver) = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Hamlib)
            .await
            .unwrap();
        sender.try_send(set_freq_msg()).unwrap();

        let start = std::time::Instant::now();
        let result =
            tokio::time::timeout(Duration::from_secs(2), coordinator.teardown_hamlib()).await;
        let elapsed = start.elapsed();

        assert!(
            result.is_ok(),
            "teardown_hamlib should not hang on the normal path"
        );
        assert!(elapsed < Duration::from_millis(500), "took {elapsed:?}");
        assert!(
            receiver.try_recv().is_ok(),
            "the safe SetFrequency message should have been replayed back onto the channel"
        );
    }

    /// PAN-19 round-2 review (Codex P1) regression guard: a preserved
    /// `SetPtt { state: false }` unkey must NOT be silently dropped when
    /// the replay channel stays full -- it must reach the rig via the
    /// direct fallback.
    ///
    /// Tests `replay_or_fallback` directly rather than through the full
    /// `teardown_hamlib` drain+replay sequence: as established in the
    /// module doc comment above, a channel's own capacity is a hard,
    /// single limit -- draining it and replaying the SAME count back in
    /// can never itself overflow the channel it just emptied, so
    /// constructing "channel stays full for the entire replay window"
    /// deterministically requires isolating the replay call from the drain
    /// that would otherwise guarantee room. Pre-filling a fresh channel
    /// with an unrelated message BEFORE calling `replay_or_fallback`
    /// directly does exactly that: nothing else touches this channel
    /// during the isolated call, so it's provably full for the entire
    /// ~100ms bounded retry window -- no race required.
    #[tokio::test]
    async fn replay_or_fallback_commands_ptt_off_directly_when_channel_stays_full() {
        use pancetta_hamlib::{PttState, RigControl, Vfo};

        let mut coordinator = test_coordinator().await;
        let mock = Arc::new(pancetta_hamlib::MockRig::default());
        mock.connect().await.expect("test rig should connect");
        // Start keyed, so "ends up Off" is a meaningful assertion below,
        // not just an already-Off default.
        mock.set_ptt(Vfo::Current, PttState::On)
            .await
            .expect("test rig should key");
        mock.reset_operation_count();
        coordinator.rig_handle = Some(mock.clone());

        // Capacity 1, pre-filled -- stays full for the whole isolated call
        // below since nothing else ever drains it.
        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        let ptt_off_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetPtt { state: false }),
            Instant::now(),
        );

        let start = std::time::Instant::now();
        coordinator.replay_or_fallback(&sender, ptt_off_msg).await;
        let elapsed = start.elapsed();

        // 5 attempts x 20ms between them -- a bounded retry window, not an
        // unbounded block.
        assert!(
            elapsed < Duration::from_secs(1),
            "replay_or_fallback must not block indefinitely -- took {elapsed:?}"
        );
        assert_eq!(
            mock.get_operation_count(),
            1,
            "the direct PTT-off fallback must have fired exactly once when the channel \
             stayed full for the entire retry window"
        );
        assert_eq!(
            mock.get_ptt(Vfo::Current).await.expect("PTT state"),
            PttState::Off,
            "the rig must end up unkeyed via the fallback rather than silently left keyed"
        );
        assert!(
            !coordinator.ptt_active.load(Ordering::Acquire),
            "ptt_active must reflect the fallback's successful unkey"
        );
    }

    /// The flip side: a non-safety-critical message (frequency/split/mode)
    /// still logs-and-drops as a last resort when the channel stays full
    /// for the entire retry window -- it must not block indefinitely
    /// either, and it must not spuriously touch the rig (no PTT-off
    /// fallback for a non-PTT message).
    #[tokio::test]
    async fn replay_or_fallback_drops_non_ptt_messages_after_exhausting_retries() {
        let mut coordinator = test_coordinator().await;
        let mock = Arc::new(pancetta_hamlib::MockRig::default());
        coordinator.rig_handle = Some(mock.clone());
        // Deliberately NOT connected -- if this path incorrectly tried to
        // touch the rig, `get_operation_count()` would still read 0
        // (set_ptt on a disconnected mock fails without incrementing the
        // counter), so this alone doesn't prove non-interference, but a
        // disconnected rig at least ensures nothing here could succeed
        // silently.

        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        let start = std::time::Instant::now();
        coordinator
            .replay_or_fallback(&sender, set_freq_msg())
            .await;
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_secs(1),
            "replay_or_fallback must not block indefinitely on a non-PTT message either -- \
             took {elapsed:?}"
        );
        assert_eq!(
            mock.get_operation_count(),
            0,
            "a non-PTT message must never trigger the PTT-off rig fallback"
        );
    }

    /// PAN-19 round-5 review (Codex P1): a `SetFrequency` that exhausts its
    /// bounded retry (channel stayed full) must NOT be silently dropped --
    /// it must be queued in `self.hamlib_pending_frequency` for delivery
    /// to the next Hamlib generation (see `deliver_pending_hamlib_state`
    /// below).
    #[tokio::test]
    async fn replay_or_fallback_queues_a_stuck_set_frequency_instead_of_dropping_it() {
        let mut coordinator = test_coordinator().await;
        assert!(coordinator
            .hamlib_pending_frequency
            .lock()
            .unwrap()
            .is_empty());

        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        coordinator
            .replay_or_fallback(&sender, set_freq_msg())
            .await;

        assert!(
            !coordinator
                .hamlib_pending_frequency
                .lock()
                .unwrap()
                .is_empty(),
            "a SetFrequency that couldn't be replayed must be queued, not dropped"
        );
    }

    /// The `SetSplit` sibling of the test above -- the non-self-healing
    /// case Codex specifically flagged: nothing else in this codebase
    /// re-asserts split state, so a dropped `SetSplit` could leave the rig
    /// silently holding stale split config.
    #[tokio::test]
    async fn replay_or_fallback_queues_a_stuck_set_split_instead_of_dropping_it() {
        let mut coordinator = test_coordinator().await;
        assert!(coordinator.hamlib_pending_split.lock().unwrap().is_none());

        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );

        coordinator.replay_or_fallback(&sender, split_msg).await;

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_some(),
            "a SetSplit that couldn't be replayed must be queued, not dropped -- it isn't \
             self-healing like SetFrequency"
        );
    }

    /// PAN-19 round-19 review (Codex P1) regression guard: "preserve the
    /// newest split in teardown fallback". The exact scenario the finding
    /// describes: a NEWER split has already failed CAT application and
    /// populated `hamlib_pending_split` (e.g. via `finish_rig_command`),
    /// while an OLDER split remains queued behind it when the generation
    /// crashes; teardown drains that older message via `replay_or_fallback`,
    /// replay is full/disconnected, and this fallback path used to
    /// unconditionally overwrite the slot -- replacing the newer desired
    /// state with the stale one. The next generation could then
    /// successfully apply the obsolete TX frequency and unmute PTT after
    /// the correct state was lost. This proves the fallback now reuses
    /// the SAME newest-wins comparison `finish_rig_command` uses: the
    /// pending slot must still hold the NEWER split afterward, untouched.
    #[tokio::test]
    async fn replay_or_fallback_never_lets_an_older_split_clobber_a_newer_retained_one() {
        let mut coordinator = test_coordinator().await;

        // Constructed FIRST, so its globally-monotonic id is strictly
        // smaller -- genuinely the older message.
        let older_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000, // stale, wrong TX frequency
            }),
            Instant::now(),
        );
        // Constructed SECOND, so its id is strictly larger.
        let newer_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000, // the CORRECT, current TX frequency
            }),
            Instant::now(),
        );
        let newer_id = newer_split.id;
        assert!(newer_id > older_split.id, "test setup invariant");

        // Already retained -- simulates a newer split's CAT application
        // having already failed and populated the slot (finish_rig_command),
        // BEFORE the older message (queued behind it) drains through
        // teardown.
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(newer_split);

        // Force the fallback path (replay never succeeds).
        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        coordinator.replay_or_fallback(&sender, older_split).await;

        let retained = coordinator.hamlib_pending_split.lock().unwrap();
        assert_eq!(
            retained.as_ref().map(|m| m.id),
            Some(newer_id),
            "an older split draining through teardown's fallback must never clobber an \
             already-retained NEWER split -- doing so would lose the newer desired TX \
             frequency and let a later retry re-apply the old, wrong one"
        );
        assert!(
            matches!(
                retained.as_ref().map(|m| &m.message_type),
                Some(MessageType::RigControl(
                    crate::message_bus::RigControlMessage::SetSplit {
                        enabled: true,
                        tx_frequency: 14_074_000,
                    }
                ))
            ),
            "the retained pending command must still carry the NEWER, correct TX frequency"
        );
    }

    /// The flip side: when the fallback message genuinely IS newer than
    /// whatever's retained (or nothing is retained), it must still
    /// replace it -- the fix must not become a one-way ratchet that stops
    /// updating the slot.
    #[tokio::test]
    async fn replay_or_fallback_still_replaces_an_older_retained_split_with_a_newer_one() {
        let mut coordinator = test_coordinator().await;

        let older_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(older_split);

        let newer_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000,
            }),
            Instant::now(),
        );
        let newer_id = newer_split.id;

        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        coordinator.replay_or_fallback(&sender, newer_split).await;

        assert_eq!(
            coordinator
                .hamlib_pending_split
                .lock()
                .unwrap()
                .as_ref()
                .map(|m| m.id),
            Some(newer_id),
            "a newer fallback message must still replace an older retained one"
        );
    }

    /// PAN-19 round-5 review (Codex P1): a queued pending command must
    /// actually be DELIVERED once the next generation's message loop is
    /// ready -- not just held forever. Covers both `SetFrequency` and
    /// `SetSplit`, and confirms the pending slots are cleared (drained,
    /// not duplicated on a later call) once delivered.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_sends_queued_commands_to_the_new_generation() {
        let coordinator = test_coordinator().await;

        coordinator
            .hamlib_pending_frequency
            .lock()
            .unwrap()
            .insert(pancetta_hamlib::Vfo::A, set_freq_msg());
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(split_msg);

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator
                .hamlib_pending_frequency
                .lock()
                .unwrap()
                .is_empty(),
            "the pending frequency slot must be drained once delivered"
        );
        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "the pending split slot must be drained once delivered"
        );

        let mut delivered_types: Vec<bool> = Vec::new(); // true = SetFrequency, false = SetSplit
        while let Ok(msg) = receiver.try_recv() {
            match msg.message_type {
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                    ..
                }) => delivered_types.push(true),
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                    ..
                }) => delivered_types.push(false),
                other => panic!("unexpected message delivered: {other:?}"),
            }
        }
        assert_eq!(
            delivered_types.len(),
            2,
            "both the pending SetFrequency and SetSplit must have been delivered onto the \
             new generation's channel"
        );
        assert!(
            delivered_types.contains(&true),
            "SetFrequency must be delivered"
        );
        assert!(
            delivered_types.contains(&false),
            "SetSplit must be delivered"
        );
    }

    /// PAN-19 round-17 review (Codex P1) regression guard: "cover the
    /// pending-command handoff before CAT starts". A successful hand-off
    /// (the pending slot clears AND the message lands on the channel)
    /// must mark `hamlib_command_in_flight` `true` immediately -- BEFORE
    /// the message loop ever picks it up and constructs its own
    /// `HamlibCommandInFlightGuard` -- so there is no gap between "no
    /// longer pending" and "marked in-flight" for a concurrent PTT-on's
    /// gate-check to slip through.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_marks_in_flight_on_successful_handoff() {
        let coordinator = test_coordinator().await;
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(set_freq_msg());

        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        let in_flight = not_in_flight();
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &in_flight,
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert_eq!(
            in_flight.load(Ordering::Acquire),
            1,
            "a successful hand-off to the channel must mark hamlib_command_in_flight true \
             immediately, at producer time -- not wait for the message loop to pick the \
             message up and construct its own guard"
        );
    }

    /// The flip side: a FAILED hand-off (channel full) must NOT mark
    /// in-flight -- nothing was actually enqueued, so there is nothing in
    /// flight; the pending slot itself (already correctly repopulated)
    /// remains the source of truth for "still needs delivery".
    #[tokio::test]
    async fn deliver_pending_hamlib_state_does_not_mark_in_flight_on_failed_handoff() {
        let coordinator = test_coordinator().await;
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(set_freq_msg());

        // A full channel at delivery time.
        let (sender, _receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        let in_flight = not_in_flight();
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &in_flight,
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_some(),
            "test setup: the hand-off must have failed (channel full)"
        );
        assert_eq!(
            in_flight.load(Ordering::Acquire),
            0,
            "a FAILED hand-off must not mark hamlib_command_in_flight -- nothing was actually \
             enqueued, so nothing is in flight"
        );
    }

    /// PAN-19 round-18 review (Codex P1) regression guard: "establish the
    /// handoff marker before publishing the command". A fast consumer --
    /// receives the message and runs its own full lifecycle (constructs
    /// `HamlibCommandInFlightGuard`, mirroring the message loop's own
    /// wrapping of the CAT call, then drops it immediately, mirroring an
    /// instant CAT call) concurrently with the producer's own call to
    /// `deliver_pending_hamlib_state`. With the pre-round-18 ordering
    /// (mark the flag AFTER `try_send` succeeds), a fast-enough consumer's
    /// clear could land BEFORE the producer's own delayed store, letting
    /// that stale write resurrect the flag to `true` with nothing left to
    /// ever clear it -- permanently muting an otherwise healthy
    /// generation. With the fix (mark BEFORE `try_send`), the flag must
    /// reliably end up `false` regardless of how fast the consumer is.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_does_not_strand_in_flight_true_for_a_fast_consumer() {
        let coordinator = test_coordinator().await;
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(set_freq_msg());

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        let in_flight = not_in_flight();
        let producer_marked_split_id = no_producer_mark();

        // Spawn the "consumer" first so it's already blocked on `recv()`
        // -- ready to run its full lifecycle to completion the instant
        // the message arrives, maximizing the chance of the exact
        // interleaving the finding describes. Mirrors the REAL consumer
        // arm's round-19 logic exactly: adopt the producer's existing
        // increment for a producer-marked message rather than adding a
        // second one.
        let in_flight_for_consumer = in_flight.clone();
        let producer_marked_split_id_for_consumer = producer_marked_split_id.clone();
        let consumer = tokio::task::spawn_blocking(move || {
            let message = receiver.recv().expect("the message must be delivered");
            let guard =
                if take_producer_mark_if_matching(&message, &producer_marked_split_id_for_consumer)
                {
                    HamlibCommandInFlightGuard::adopt(in_flight_for_consumer)
                } else {
                    HamlibCommandInFlightGuard::new(in_flight_for_consumer)
                };
            drop(guard);
        });

        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &in_flight,
            &no_frequency_producer_mark(),
            &producer_marked_split_id,
        );

        consumer.await.expect("consumer task must not panic");

        assert_eq!(
            in_flight.load(Ordering::Acquire),
            0,
            "a fast consumer that completes its full lifecycle concurrently with the \
             producer's own call must not leave hamlib_command_in_flight stranded true -- it \
             must end up false, not permanently mute an otherwise healthy generation"
        );
    }

    /// PAN-19 round-18 review (Codex P1) regression guard: proves the
    /// ORDER directly, not just the eventual value -- the marker must be
    /// set BEFORE the channel send is attempted. This is deterministic
    /// (not a timing-luck race): crossbeam channels establish a
    /// happens-before relationship between what the sender did before
    /// `try_send` and what the receiver observes once `recv()` returns,
    /// so with the fix, ANY receiver that successfully receives the
    /// message is GUARANTEED to see `hamlib_command_in_flight == true`
    /// the instant it checks -- regardless of real-time scheduling.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_marks_in_flight_before_the_channel_send_not_after() {
        let coordinator = test_coordinator().await;
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(set_freq_msg());

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        let in_flight = not_in_flight();

        let in_flight_for_consumer = in_flight.clone();
        let consumer = tokio::task::spawn_blocking(move || {
            let _message = receiver.recv().expect("the message must be delivered");
            // Checked THE INSTANT the message is received -- proves the
            // producer's store happened BEFORE the send, not just
            // eventually before this check.
            in_flight_for_consumer.load(Ordering::Acquire)
        });

        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &in_flight,
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        let observed_by_consumer = consumer.await.expect("consumer task must not panic");
        assert!(
            observed_by_consumer > 0,
            "the in-flight marker must be set BEFORE the channel send is attempted -- any \
             consumer that successfully receives the message must already observe it nonzero, \
             not race against a delayed post-send store"
        );
    }

    /// PAN-19 round-18 review (Codex P1) regression guard: a fully
    /// DETERMINISTIC version of the ordering claim above, exercising
    /// `mark_in_flight_then_send` directly. The two tests above rely on
    /// real thread scheduling to (maybe) reproduce the exact race -- a
    /// real crossbeam channel's send-to-receive latency turns out fast
    /// enough in practice that even the PRE-fix (mark-after-send)
    /// ordering usually "wins" the race by luck, so those tests can't be
    /// trusted to fail reliably against a regression (confirmed by
    /// hand: reverting the fix and running them repeatedly still mostly
    /// passes). This test instead injects a `send` closure that runs a
    /// simulated consumer's FULL lifecycle -- checking the flag, then
    /// running `HamlibCommandInFlightGuard`'s construct+drop -- synchronously,
    /// INSIDE the closure, at the exact instant the real function would
    /// call `sender.try_send`. This deterministically reproduces "the
    /// consumer runs to completion during the send call" on every single
    /// run, no scheduling luck required, and is what actually caught the
    /// round-17 -> round-18 regression class this finding describes.
    #[test]
    #[allow(clippy::result_large_err)]
    fn mark_in_flight_then_send_observes_true_synchronously_during_the_send_call() {
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        let in_flight: Arc<std::sync::atomic::AtomicU32> =
            Arc::new(std::sync::atomic::AtomicU32::new(0));
        let producer_marked_id = no_producer_mark();

        let observed_during_send = std::cell::Cell::new(None);
        let result =
            mark_in_flight_then_send(split_msg, &in_flight, &producer_marked_id, |message| {
                // Simulate the consumer's FULL lifecycle happening
                // synchronously "during" the send -- the tightest possible
                // interleaving, worse than any real scheduling could ever
                // produce, so a fix that's only correct "most of the time"
                // fails this every run. `adopt` (not `new`) mirrors the real
                // consumer arm's behavior for a producer-marked message.
                observed_during_send.set(Some(in_flight.load(Ordering::Acquire)));
                let guard = HamlibCommandInFlightGuard::adopt(in_flight.clone());
                drop(guard);
                // Standing in for successful delivery -- there's no real
                // channel in this test.
                drop(message);
                Ok(())
            });

        assert!(result.is_ok(), "the simulated send must succeed");
        assert_eq!(
            observed_during_send.get(),
            Some(1),
            "the in-flight count must already be nonzero the instant the send is attempted -- a \
             consumer running synchronously inside the send call must never observe zero"
        );
        assert_eq!(
            in_flight.load(Ordering::Acquire),
            0,
            "after the consumer's full lifecycle (adopt + drop) completes during the send, the \
             count must end up 0, not resurrected by a delayed producer-side write -- \
             mark_in_flight_then_send must not write anything AFTER the send call on success"
        );
    }

    /// The failure path: `send` returning `Err` must roll the marker
    /// back, and the message must come back out so it can be re-queued.
    #[test]
    #[allow(clippy::result_large_err)]
    fn mark_in_flight_then_send_rolls_back_on_failure() {
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        let sent_id = split_msg.id;
        let in_flight: Arc<std::sync::atomic::AtomicU32> =
            Arc::new(std::sync::atomic::AtomicU32::new(0));
        let producer_marked_id = no_producer_mark();

        let result = mark_in_flight_then_send(split_msg, &in_flight, &producer_marked_id, Err);

        let returned = result.expect_err("the simulated send must fail");
        assert_eq!(
            returned.id, sent_id,
            "the original message must be returned on failure so it can be re-queued"
        );
        assert_eq!(
            in_flight.load(Ordering::Acquire),
            0,
            "a failed send must roll the in-flight count back to 0 -- nothing was \
             actually handed off"
        );
        assert!(
            producer_marked_id.lock().unwrap().is_none(),
            "a failed send must also clear the producer-marked tracker -- nothing is \
             outstanding to retire later"
        );
    }

    /// PAN-19 round-19 review (Codex P1) regression guard: on a
    /// SUCCESSFUL send, the producer-marked tracker must be left SET
    /// (with this message's id) -- retiring it is the consumer's job
    /// (`take_producer_mark_if_matching`), not this function's. Leaving
    /// it set is what lets a later consumer-side discard (superseded) or
    /// apply (adopt) find and retire the SAME increment this call made.
    #[test]
    #[allow(clippy::result_large_err)]
    fn mark_in_flight_then_send_leaves_the_producer_mark_set_on_success() {
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        let sent_id = split_msg.id;
        let in_flight: Arc<std::sync::atomic::AtomicU32> =
            Arc::new(std::sync::atomic::AtomicU32::new(0));
        let producer_marked_id = no_producer_mark();

        let result = mark_in_flight_then_send(split_msg, &in_flight, &producer_marked_id, |m| {
            drop(m);
            Ok(())
        });

        assert!(result.is_ok(), "the simulated send must succeed");
        assert_eq!(
            *producer_marked_id.lock().unwrap(),
            Some(sent_id),
            "a successful send must leave the producer-marked tracker set to THIS message's \
             id -- it's the consumer's responsibility to retire it later, not this function's"
        );
    }

    /// PAN-19 round-7 review (Codex P1): an earlier version of
    /// `deliver_pending_hamlib_state` `take()`'d the pending slot, tried
    /// `try_send`, and on failure only logged -- discarding the
    /// `TrySendError`'s carried-back message entirely, so a command that
    /// arrived here right as another producer happened to fill the
    /// brand-new channel was permanently lost. This pins the fix: a full
    /// channel at delivery time must leave the pending command still
    /// queued afterward (not silently gone), and it must succeed once
    /// delivered again with room in the channel.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_requeues_on_a_full_channel_and_delivers_later() {
        let coordinator = test_coordinator().await;
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(split_msg);

        // A full channel at delivery time.
        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");

        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_some(),
            "a failed delivery (channel full) must leave the pending command still queued, \
             not silently dropped"
        );

        // Drain the blocker, then retry delivery with room -- must succeed.
        receiver.try_recv().expect("drain the blocker");
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "the pending slot must be cleared once delivery succeeds"
        );
        let delivered = receiver
            .try_recv()
            .expect("the queued SetSplit must have been delivered once the channel had room");
        assert!(
            matches!(
                delivered.message_type,
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                    enabled: true,
                    tx_frequency: 14_078_000
                })
            ),
            "the delivered message must be the SAME SetSplit that failed to deliver earlier"
        );
    }

    /// PAN-19 round-11 review (Codex P1) regression guard: "do not deliver
    /// stale split state after newer commands". A pending `SetSplit` is
    /// queued (simulating a prior generation's failed teardown replay),
    /// then a NEWER `SetSplit` is sent through the normal path BEFORE the
    /// pending retry fires -- mirrored here by recording the newer
    /// message's globally-monotonic `id` as "last applied", exactly what
    /// the real message loop's own `SetSplit` arm does when it actually
    /// processes a normal command. The stale pending command must NEVER
    /// be delivered afterward: it must be dropped, so the rig ends up in
    /// the newer, correct state (not reverted to a stale TX frequency).
    #[tokio::test]
    async fn deliver_pending_hamlib_state_drops_a_stale_split_superseded_by_a_newer_one() {
        let coordinator = test_coordinator().await;

        // The STALE pending command, captured from a prior failed replay.
        let stale_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000, // stale, wrong TX frequency
            }),
            Instant::now(),
        );
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(stale_split);

        // A NEWER SetSplit "sent through the normal path" -- constructed
        // AFTER the stale one above, so its globally-monotonic `id` is
        // larger (see `generate_message_id` in message_bus.rs). Recording
        // its id as "last applied" mirrors exactly what the real message
        // loop's SetSplit arm does when it actually processes a normal
        // command.
        let newer_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000, // the CORRECT, current TX frequency
            }),
            Instant::now(),
        );
        let last_applied_split_id = Arc::new(std::sync::Mutex::new(Some(newer_split.id)));

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &last_applied_split_id,
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "the stale pending SetSplit must be dropped (cleared), not left queued to retry \
             again"
        );
        assert!(
            receiver.try_recv().is_err(),
            "the stale pending SetSplit must never be delivered onto the channel once a newer \
             command has already gone through -- delivering it would revert the rig's split \
             state to the old, wrong TX frequency"
        );
    }

    /// The flip side: a pending command that is NOT superseded (nothing
    /// newer has been applied) must still deliver normally -- the
    /// supersession check must not become overly conservative and start
    /// dropping legitimate, still-current pending commands.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_still_delivers_when_not_superseded() {
        let coordinator = test_coordinator().await;

        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        let pending_id = split_msg.id;
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(split_msg);

        // "Last applied" reflects an OLDER id than the pending command
        // itself -- i.e. nothing newer has superseded it.
        let last_applied_split_id =
            Arc::new(std::sync::Mutex::new(Some(pending_id.saturating_sub(1))));

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &last_applied_split_id,
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "a non-superseded pending command must still be delivered (slot drained)"
        );
        assert!(
            receiver.try_recv().is_ok(),
            "a non-superseded pending command must land on the channel"
        );
    }

    /// PAN-35 regression guard: `hamlib_pending_frequency` and
    /// `last_applied_frequency_id` are keyed by VFO -- a pending VFO-B
    /// command must survive a NEWER VFO-A command already having been
    /// applied (changing A does not supersede B). Before this fix, a
    /// single shared slot/tracker conflated the two VFOs, so this exact
    /// scenario would have wrongly dropped the still-correct pending
    /// VFO-B command as "superseded".
    #[tokio::test]
    async fn deliver_pending_hamlib_state_does_not_let_vfo_a_supersede_a_pending_vfo_b_command() {
        let coordinator = test_coordinator().await;

        // A pending VFO-B command, carried over from a prior failed replay.
        let pending_b = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 1,
                frequency: 7_074_000,
            }),
            Instant::now(),
        );
        let pending_b_id = pending_b.id;
        coordinator
            .hamlib_pending_frequency
            .lock()
            .unwrap()
            .insert(pancetta_hamlib::Vfo::B, pending_b);

        // A NEWER VFO-A command has already been applied through the
        // normal path -- recorded ONLY under VFO-A's own key, exactly what
        // the real message loop's SetFrequency arm does.
        let applied_a = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14_074_000,
            }),
            Instant::now(),
        );
        assert!(
            applied_a.id > pending_b_id,
            "test setup invariant: the applied VFO-A command must be genuinely newer"
        );
        let last_applied_frequency_id = Arc::new(std::sync::Mutex::new(HashMap::from([(
            pancetta_hamlib::Vfo::A,
            applied_a.id,
        )])));

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &last_applied_frequency_id,
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator
                .hamlib_pending_frequency
                .lock()
                .unwrap()
                .is_empty(),
            "the pending VFO-B command must still be delivered (slot drained) -- a newer \
             VFO-A command must never supersede it"
        );
        let delivered = receiver
            .try_recv()
            .expect("the pending VFO-B command must have been delivered onto the channel");
        assert_eq!(
            delivered.id, pending_b_id,
            "the delivered message must be the SAME pending VFO-B command"
        );
    }

    /// The mirror image of the test above: a pending VFO-A command must
    /// survive a newer VFO-B command already having been applied.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_does_not_let_vfo_b_supersede_a_pending_vfo_a_command() {
        let coordinator = test_coordinator().await;

        let pending_a = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14_074_000,
            }),
            Instant::now(),
        );
        let pending_a_id = pending_a.id;
        coordinator
            .hamlib_pending_frequency
            .lock()
            .unwrap()
            .insert(pancetta_hamlib::Vfo::A, pending_a);

        let applied_b = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 1,
                frequency: 7_074_000,
            }),
            Instant::now(),
        );
        assert!(
            applied_b.id > pending_a_id,
            "test setup invariant: the applied VFO-B command must be genuinely newer"
        );
        let last_applied_frequency_id = Arc::new(std::sync::Mutex::new(HashMap::from([(
            pancetta_hamlib::Vfo::B,
            applied_b.id,
        )])));

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &last_applied_frequency_id,
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator
                .hamlib_pending_frequency
                .lock()
                .unwrap()
                .is_empty(),
            "the pending VFO-A command must still be delivered (slot drained) -- a newer \
             VFO-B command must never supersede it"
        );
        let delivered = receiver
            .try_recv()
            .expect("the pending VFO-A command must have been delivered onto the channel");
        assert_eq!(
            delivered.id, pending_a_id,
            "the delivered message must be the SAME pending VFO-A command"
        );
    }

    /// The flip side of the two tests above: genuine SAME-VFO supersession
    /// must still work -- the VFO-keying fix must not accidentally disable
    /// the original round-11/12 supersession protection. A pending VFO-A
    /// command must still be dropped once a NEWER command for that SAME
    /// VFO-A has already been applied.
    #[tokio::test]
    async fn deliver_pending_hamlib_state_still_drops_a_stale_same_vfo_frequency_command() {
        let coordinator = test_coordinator().await;

        let stale_a = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14_078_000, // stale, wrong frequency
            }),
            Instant::now(),
        );
        coordinator
            .hamlib_pending_frequency
            .lock()
            .unwrap()
            .insert(pancetta_hamlib::Vfo::A, stale_a);

        let newer_a = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14_074_000, // the correct, current frequency
            }),
            Instant::now(),
        );
        let last_applied_frequency_id = Arc::new(std::sync::Mutex::new(HashMap::from([(
            pancetta_hamlib::Vfo::A,
            newer_a.id,
        )])));

        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &last_applied_frequency_id,
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator
                .hamlib_pending_frequency
                .lock()
                .unwrap()
                .is_empty(),
            "the stale same-VFO pending command must be dropped (cleared), not left queued"
        );
        assert!(
            receiver.try_recv().is_err(),
            "the stale same-VFO pending command must never be delivered onto the channel once \
             a newer command for that SAME VFO has already been applied"
        );
    }

    /// PAN-19 round-12 review (Codex P1): "discard pending state superseded
    /// by queued commands". Round-11's `is_superseded` check only ran at
    /// `deliver_pending_hamlib_state`'s retry-SEND time -- it couldn't see a
    /// newer command that had already been sent (normal path) but not yet
    /// CONSUMED by the message loop, so a stale pending message that got
    /// queued BEHIND an already-queued newer one would still be applied
    /// after it once both reached the loop.
    ///
    /// This drives `is_superseded` + `record_applied` -- the pre-I/O gate
    /// and post-I/O-success recorder the message loop's own SetFrequency/
    /// SetSplit arms now call around every rig I/O attempt (round 15 split
    /// what used to be a single `should_apply_and_record` call into these
    /// two steps, straddling the I/O call itself) -- through exactly that
    /// race, at the level the loop actually sees it: two SetSplit messages
    /// consumed in FIFO order, newer first (mirroring "already queued
    /// ahead of the stale replay"), stale second. The newer one must pass
    /// the gate and (once its simulated I/O succeeds) advance the tracker;
    /// the stale one, consumed after, must be rejected by the gate
    /// regardless of whatever the tracker looked like at the moment the
    /// stale one was ENQUEUED -- only the tracker's state at CONSUME time
    /// matters.
    #[test]
    fn stale_message_consumed_after_a_newer_one_is_rejected_by_the_gate() {
        let stale_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000, // stale, wrong TX frequency
            }),
            Instant::now(),
        );
        // Constructed after `stale_split`, so its id is strictly greater
        // (globally monotonic, see `generate_message_id`).
        let newer_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000, // the CORRECT, current TX frequency
            }),
            Instant::now(),
        );
        assert!(
            newer_split.id > stale_split.id,
            "test setup invariant: newer_split must have a strictly larger id"
        );

        let last_applied_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));

        // The loop consumes the ALREADY-QUEUED newer command first (the
        // race in the finding: it was sent, and queued, before the stale
        // pending retry ever ran) -- passes the pre-I/O gate, its
        // (simulated, successful) I/O completes, so it's recorded applied.
        assert!(
            !is_superseded(&newer_split, &last_applied_split_id),
            "the newer command must pass the gate"
        );
        record_applied(&newer_split, &last_applied_split_id);
        assert_eq!(
            *last_applied_split_id.lock().unwrap(),
            Some(newer_split.id),
            "the tracker must advance to the newer command's id"
        );

        // The loop then consumes the stale pending replay, which landed in
        // the channel BEHIND the newer one. Even though the send-time
        // `is_superseded` check in `deliver_pending_hamlib_state` may have
        // seen a stale (or empty) tracker before the newer command was
        // applied, the consumption-time gate must still reject it here,
        // using the tracker's CURRENT state -- so its I/O is never even
        // attempted, and the tracker is never touched for it.
        assert!(
            is_superseded(&stale_split, &last_applied_split_id),
            "a stale command consumed after a newer one must be rejected, not applied"
        );
        assert_eq!(
            *last_applied_split_id.lock().unwrap(),
            Some(newer_split.id),
            "rejecting the stale command must not move the tracker backward"
        );
    }

    /// PAN-19 round-15 review (Codex P1) regression guard: "keep TX muted
    /// until restored rig state is applied". The exact scenario the
    /// finding describes -- a `SetSplit` is consumed by the message loop
    /// (passes the pre-I/O `is_superseded` gate), but the underlying
    /// `set_split`/`set_split_freq` CAT call FAILS (e.g. CAT still
    /// recovering mid-restart). `finish_rig_command` must NOT record the
    /// message as applied, and must (re)populate the pending slot -- not
    /// silently swallow the failure with the tracker advanced and the slot
    /// left clear, which would let `tx_hard_mute_reason`'s pending-state
    /// check (round 14) wrongly report "clear, PTT is safe".
    #[test]
    fn finish_rig_command_repopulates_the_pending_slot_on_io_failure() {
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000,
            }),
            Instant::now(),
        );
        let last_applied_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));
        let pending_split: Arc<std::sync::Mutex<Option<ComponentMessage>>> =
            Arc::new(std::sync::Mutex::new(None));

        // Simulate the CAT command FAILING (`io_ok = false`) -- e.g.
        // `set_split_freq`/`set_split` returned `Err` while the rig is
        // still recovering.
        finish_rig_command(false, &split_msg, &last_applied_split_id, &pending_split);

        assert_eq!(
            *last_applied_split_id.lock().unwrap(),
            None,
            "a failed CAT command must NOT be recorded as applied"
        );
        assert_eq!(
            pending_split.lock().unwrap().as_ref().map(|m| m.id),
            Some(split_msg.id),
            "a failed CAT command must (re)populate the pending slot so the round-10 retry \
             gets another real attempt, and so tx_hard_mute_reason's pending-state check keeps \
             PTT refused"
        );

        // Directly exercise the same PTT gate `tx_hard_mute_reason` (and
        // `tui_relay`'s `ptt_on_refusal`) route through, proving the
        // consequence the finding cares about: PTT actually stays refused
        // as a result of this pending slot being populated, not just that
        // the slot happens to be non-empty in isolation.
        let tx_policy = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_core::TxPolicy::Full.as_u8(),
        ));
        let tx_restart_inhibit = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let hamlib_loop_ready = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let no_pending_frequency: Arc<
            std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
        > = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let not_in_flight = Arc::new(std::sync::atomic::AtomicU32::new(0));
        assert!(
            super::super::tx::tx_hard_mute_reason(
                &tx_policy,
                &tx_restart_inhibit,
                &hamlib_loop_ready,
                &no_pending_frequency,
                &pending_split,
                &not_in_flight,
                &Arc::new(std::sync::atomic::AtomicU8::new(
                    RigConnState::Connected.as_u8()
                )),
                &Arc::new(std::sync::atomic::AtomicBool::new(true)),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &{
                    let m = crate::coordinator::rig_control_off::RigControlOffMute::new();
                    m.configure(false);
                    m
                },
            )
            .is_some(),
            "PTT must stay refused while the pending slot a failed CAT command repopulated is \
             still unresolved"
        );
    }

    /// The flip side: a successful CAT command records the message as
    /// applied and does NOT touch the pending slot (it was already cleared
    /// by `deliver_pending_hamlib_state` at delivery time, if this was a
    /// redelivery, or never populated at all for a fresh send).
    #[test]
    fn finish_rig_command_records_applied_on_io_success() {
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000,
            }),
            Instant::now(),
        );
        let last_applied_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));
        let pending_split: Arc<std::sync::Mutex<Option<ComponentMessage>>> =
            Arc::new(std::sync::Mutex::new(None));

        finish_rig_command(true, &split_msg, &last_applied_split_id, &pending_split);

        assert_eq!(
            *last_applied_split_id.lock().unwrap(),
            Some(split_msg.id),
            "a successful CAT command must be recorded as applied"
        );
        assert!(
            pending_split.lock().unwrap().is_none(),
            "a successful CAT command must not populate the pending slot"
        );
    }

    /// PAN-19 round-16 review (Codex P1) regression guard: "preserve the
    /// newest failed rig command". The exact scenario the finding
    /// describes: a stale command has been appended behind a newer normal
    /// command (the round-12 race), and BOTH of their CAT calls fail. The
    /// newer command's failure is processed FIRST (occupies the slot);
    /// the stale command's failure is processed SECOND. Before this fix,
    /// the stale (older) failure would unconditionally overwrite the slot,
    /// losing the newer command's restored state -- a later retry would
    /// then re-apply the OLD frequency/split, clear the slot, and permit
    /// TX while the newer desired state was never actually restored.
    #[test]
    fn finish_rig_command_never_lets_an_older_failure_clobber_a_newer_ones_restored_state() {
        let stale_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000, // stale, wrong TX frequency
            }),
            Instant::now(),
        );
        // Constructed after `stale_split`, so its id is strictly greater.
        let newer_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000, // the CORRECT, current desired TX frequency
            }),
            Instant::now(),
        );
        assert!(newer_split.id > stale_split.id);

        let last_applied_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));
        let pending_split: Arc<std::sync::Mutex<Option<ComponentMessage>>> =
            Arc::new(std::sync::Mutex::new(None));

        // The newer command's CAT call fails FIRST -- restores it into
        // the (currently empty) slot.
        finish_rig_command(false, &newer_split, &last_applied_split_id, &pending_split);
        assert_eq!(
            pending_split.lock().unwrap().as_ref().map(|m| m.id),
            Some(newer_split.id),
            "test setup: the newer command's failure must occupy the empty slot"
        );

        // The stale command's CAT call ALSO fails, processed SECOND --
        // must NOT clobber the newer command's already-restored state.
        finish_rig_command(false, &stale_split, &last_applied_split_id, &pending_split);

        assert_eq!(
            pending_split.lock().unwrap().as_ref().map(|m| m.id),
            Some(newer_split.id),
            "a stale (older) command's failure must never overwrite a newer command's already-\
             restored pending state -- doing so would lose the newer desired frequency/split \
             and let a later retry re-apply the old one instead"
        );
        let retained = pending_split.lock().unwrap();
        assert!(
            matches!(
                retained.as_ref().map(|m| &m.message_type),
                Some(MessageType::RigControl(
                    crate::message_bus::RigControlMessage::SetSplit {
                        enabled: true,
                        tx_frequency: 14_074_000,
                    }
                ))
            ),
            "the retained pending command must still carry the NEWER, correct TX frequency"
        );
    }

    /// The flip side: a failure with a NEWER id than what's already
    /// retained must still replace it -- the fix must not become so
    /// conservative that it stops ever updating the slot.
    #[test]
    fn finish_rig_command_still_replaces_an_older_retained_failure_with_a_newer_one() {
        let older_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        let newer_split = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_074_000,
            }),
            Instant::now(),
        );
        assert!(newer_split.id > older_split.id);

        let last_applied_split_id: Arc<std::sync::Mutex<Option<u64>>> =
            Arc::new(std::sync::Mutex::new(None));
        let pending_split: Arc<std::sync::Mutex<Option<ComponentMessage>>> =
            Arc::new(std::sync::Mutex::new(None));

        finish_rig_command(false, &older_split, &last_applied_split_id, &pending_split);
        finish_rig_command(false, &newer_split, &last_applied_split_id, &pending_split);

        assert_eq!(
            pending_split.lock().unwrap().as_ref().map(|m| m.id),
            Some(newer_split.id),
            "a newer failure must still replace an older retained one -- ordering must not \
             become a one-way ratchet that stops updating the slot"
        );
    }

    /// End-to-end shape of the fix: a `SetSplit` that fails to replay
    /// during one generation's teardown is later delivered once the NEXT
    /// generation's channel is available -- not lost in between.
    #[tokio::test]
    async fn a_stuck_set_split_survives_to_be_delivered_to_the_next_generation() {
        let mut coordinator = test_coordinator().await;

        // Simulate a failed teardown replay: the OLD generation's channel
        // stays full for the whole bounded retry.
        let (old_sender, _old_receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        old_sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot");
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        coordinator.replay_or_fallback(&old_sender, split_msg).await;
        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_some(),
            "test setup: the SetSplit must have been queued, not delivered"
        );

        // The NEXT generation's (fresh, empty) channel -- delivery must
        // land here once it's confirmed ready.
        let (new_sender, new_receiver) = crossbeam_channel::bounded::<ComponentMessage>(4);
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &new_sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        let delivered = new_receiver
            .try_recv()
            .expect("the queued SetSplit must have been delivered to the new generation");
        assert!(
            matches!(
                delivered.message_type,
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                    enabled: true,
                    tx_frequency: 14_078_000
                })
            ),
            "the delivered message must be the SAME SetSplit that failed to replay earlier"
        );
        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "the pending slot must be cleared once delivered"
        );
    }

    /// PAN-19 round-10 review (Codex P1) regression guard: a pending
    /// command must get MORE THAN ONE delivery attempt per generation --
    /// not be stranded until the next full Hamlib restart. `deliver_pending_hamlib_state`
    /// itself already retries correctly when called again (proven above);
    /// this specifically proves the retry is driven automatically WITHIN
    /// the current generation (the polling task's ~500ms tick, mirrored
    /// here) rather than requiring a brand new `start_hamlib_component`
    /// call.
    #[tokio::test]
    async fn a_pending_command_gets_more_than_one_delivery_attempt_within_one_generation() {
        let coordinator = test_coordinator().await;
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(split_msg);

        // The channel is full for the FIRST attempt (mirrors the exact
        // scenario the finding describes: "a producer fills the bounded
        // channel at this instant").
        let (sender, receiver) = crossbeam_channel::bounded::<ComponentMessage>(1);
        let blocker = set_freq_msg();
        sender.try_send(blocker).expect("pre-fill the one slot");

        // Attempt #1 (mirrors the ORIGINAL call in start_hamlib_component):
        // fails, channel still full.
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );
        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_some(),
            "test setup: the first attempt must fail (channel full)"
        );

        // The channel drains on its own between attempts (the new
        // generation's message loop consuming the blocker) -- NO new
        // start_hamlib_component / restart call happens here.
        receiver.try_recv().expect("drain the blocker");

        // Attempt #2 (mirrors the polling task's next ~500ms tick, within
        // the SAME generation): must now succeed.
        deliver_pending_hamlib_state(
            &coordinator.hamlib_pending_frequency,
            &coordinator.hamlib_pending_split,
            &no_frequency_supersession(),
            &no_supersession(),
            &sender,
            &not_in_flight(),
            &no_frequency_producer_mark(),
            &no_producer_mark(),
        );

        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "a pending command must not be stranded after only one failed attempt -- it must \
             be retried and delivered within the SAME generation"
        );
        let delivered = receiver
            .try_recv()
            .expect("the SetSplit must have been delivered on the second, later attempt");
        assert!(matches!(
            delivered.message_type,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000
            })
        ));
    }

    /// PAN-19 round-10 review (Codex P1) regression guard, end to end: the
    /// REAL Hamlib polling task (spawned by the REAL `start_hamlib_component`,
    /// not a mirrored/manual double-call) must automatically retry and
    /// eventually deliver a pending command that failed its FIRST attempt
    /// -- without any second `start_hamlib_component`/restart call.
    ///
    /// Pre-fills the (small-capacity) Hamlib channel with a blocker BEFORE
    /// calling `start_hamlib_component`, so its OWN internal
    /// `deliver_pending_hamlib_state` call (the only attempt that existed
    /// before this fix) finds the channel full and re-queues. Then drains
    /// the blocker via a receiver held by the test -- simulating "the
    /// channel likely has room again a moment later" from the finding --
    /// and polls for the real polling task's own ~500ms tick to pick it up
    /// on its own.
    #[tokio::test]
    async fn poll_loop_automatically_retries_a_pending_command_within_the_same_generation() {
        let mut coordinator = test_coordinator().await;
        // Small capacity -- trivial to keep full for the first attempt.
        coordinator.message_bus = crate::message_bus::MessageBus::new(1).unwrap();

        let (sender, receiver) = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Hamlib)
            .await
            .unwrap();
        sender
            .try_send(set_freq_msg())
            .expect("pre-fill the one slot BEFORE start_hamlib_component runs");

        // Simulate a prior generation's failed teardown replay: a SetSplit
        // already queued before this (new) generation even starts.
        let split_msg = ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            Instant::now(),
        );
        *coordinator.hamlib_pending_split.lock().unwrap() = Some(split_msg);

        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");

        // The FIRST attempt (inside start_hamlib_component itself, before
        // it even returned) must have found the channel full and left the
        // command queued.
        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_some(),
            "test setup: the first delivery attempt (inside start_hamlib_component) must have \
             failed -- channel full"
        );

        // Drain the blocker -- the channel has room again, exactly the
        // scenario the finding describes. NO new start_hamlib_component /
        // restart call happens from here on -- only the REAL, already
        // -running polling task for this SAME generation.
        receiver.try_recv().expect("drain the blocker");

        let mut delivered = None;
        for _ in 0..40 {
            if let Ok(msg) = receiver.try_recv() {
                delivered = Some(msg);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let delivered = delivered.expect(
            "the REAL polling task must automatically retry and deliver the pending SetSplit \
             within the current generation, without requiring another \
             start_hamlib_component/restart call",
        );
        assert!(matches!(
            delivered.message_type,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000
            })
        ));
        assert!(
            coordinator.hamlib_pending_split.lock().unwrap().is_none(),
            "the pending slot must be cleared once the polling task delivers it"
        );

        coordinator
            .shutdown_signal
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
mod device_path_tests {
    use super::*;

    #[test]
    fn accepts_real_serial_and_network_shapes() {
        let ok = [
            // Linux serial
            "/dev/ttyUSB0",
            "/dev/ttyUSB10",
            "/dev/ttyACM0",
            "/dev/ttyS0",
            // macOS (dev machine: /dev/cu.usbserial-*)
            "/dev/cu.usbserial-1410",
            "/dev/tty.usbserial-1410",
            // Windows
            "COM3",
            "COM12",
            // network rig
            "127.0.0.1:4532",
            "192.168.1.50:4532",
            "myrig.local:65535",
            "myrig.local:1",
        ];
        for p in ok {
            assert!(
                super::super::ApplicationCoordinator::device_path_looks_safe(p),
                "expected {p:?} to be accepted"
            );
        }
    }

    #[test]
    fn rejects_bogus_paths_and_bad_ports() {
        let bad = [
            // bare/loose serial roots that the old starts_with("/dev/tty") let through
            "/dev/tty",
            "/dev/ttyZZZ",
            "/dev/null",
            "/dev/cu.",
            "/dev/tty.",
            "/etc/passwd",
            "COM",
            "COMx",
            // network: bad / out-of-range / missing ports
            "myrig.local:0",
            "myrig.local:70000",
            "myrig.local:abc",
            "myrig.local:",
            ":4532",
            // arbitrary
            "rm -rf /",
            "hello",
        ];
        for p in bad {
            assert!(
                !super::super::ApplicationCoordinator::device_path_looks_safe(p),
                "expected {p:?} to be rejected"
            );
        }
    }
}

/// I-1a fix (PAN-59 final review): `model_recognized` is the gate
/// `tui_relay.rs`'s `TuiCommand::SelectRig` handler calls before
/// persisting/reconnecting anything -- it must agree exactly with
/// `hamlib_model_id`'s recognized-model table (the one
/// `start_hamlib_component` itself uses), since the whole point is to
/// catch a bad model BEFORE the live-switch attempt.
#[cfg(test)]
mod model_recognized_tests {
    use super::*;

    #[test]
    fn recognizes_every_model_in_the_hamlib_id_table() {
        for rig in pancetta_hamlib::SUPPORTED_RIGS {
            for name in rig.config_names {
                assert_eq!(
                    super::super::ApplicationCoordinator::hamlib_model_id(name),
                    Some(rig.hamlib_id),
                    "{name:?} must map to {}'s Hamlib model",
                    rig.model
                );
                assert!(
                    model_recognized(name),
                    "expected {name:?} to be recognized (it's in SUPPORTED_RIGS)"
                );
            }
        }
    }

    #[test]
    fn rejects_an_unrecognized_model() {
        assert!(!model_recognized("totally-bogus-unrecognized-model"));
        assert!(!model_recognized(""));
    }

    /// PAN-340: recognition follows the shared resolver, so numeric IDs,
    /// catalog names beyond the curated sixteen (KX3), manufacturer-qualified
    /// names and curated aliases are all recognized — and malformed or
    /// ambiguous values are not.
    #[test]
    fn numeric_and_catalog_models_are_recognized() {
        for model in [
            "1045",
            " 1045 ",
            "2147483647", // in range, newer than the bundled catalog
            "KX3",
            "K3S",
            "ic 7300",
            "Barrett 950",
            "mcHF QRP",
        ] {
            assert!(model_recognized(model), "{model:?} must be recognized");
            assert!(
                super::super::ApplicationCoordinator::hamlib_model_id(model).is_some(),
                "{model:?} must resolve through the same wrapper"
            );
        }
        for model in [
            "FT-9999",
            "totally-bogus-unrecognized-model",
            "0",
            "-7",
            "1045 -t 4532",
            "SW/FM radio", // ambiguous
            "Generic",
            "",
        ] {
            assert!(!model_recognized(model), "{model:?} must not be recognized");
        }
        assert_eq!(
            super::super::ApplicationCoordinator::hamlib_model_id("1045"),
            Some(1045)
        );
        assert_eq!(
            super::super::ApplicationCoordinator::hamlib_model_id("IC-7300"),
            Some(3073)
        );
        assert_eq!(
            super::super::ApplicationCoordinator::hamlib_model_id("KX3"),
            Some(2045)
        );
    }
}

/// PAN-340 AC1: the managed rigctld launch is built from the resolved model
/// ID through [`ApplicationCoordinator::rigctld_command`], the same helper
/// `start_hamlib_component`'s `.spawn()` call uses.
#[cfg(test)]
mod tests {
    use super::super::ApplicationCoordinator;

    #[test]
    fn managed_rigctld_argv_uses_resolved_model() {
        // A numeric model absent from the catalog, a catalog name, and a
        // curated alias all resolve to their ID first.
        for (model, model_id) in [
            ("1045", 1045_u32),
            ("IC-7300", 3073),
            ("KX3", 2045),
            ("123456", 123456), // not in the bundled catalog at all
        ] {
            let resolved = ApplicationCoordinator::hamlib_model_id(model)
                .unwrap_or_else(|| panic!("{model} must resolve"));
            assert_eq!(resolved, model_id);
            let command = ApplicationCoordinator::rigctld_command(
                resolved,
                "/dev/ttyUSB0",
                38400,
                "127.0.0.1",
                4532,
                None,
            );
            assert_eq!(command.get_program(), "rigctld");
            let args: Vec<String> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            // `-m` and the ID are separate argv elements — the ID is its own
            // argument, never concatenated into a shell string.
            assert_eq!(args[0], "-m");
            assert_eq!(args[1], model_id.to_string(), "for model {model:?}");
            assert_eq!(
                args,
                vec![
                    "-m",
                    &model_id.to_string(),
                    "-r",
                    "/dev/ttyUSB0",
                    "-s",
                    "38400",
                    "-t",
                    "4532",
                    "-T",
                    "127.0.0.1",
                ],
                "for model {model:?}"
            );
        }
    }
}

#[cfg(test)]
mod pan_59_reconnect_tests {
    //! PAN-59: `handle_hamlib_reconnect_request` is the coordinator-side
    //! handler for a live rig-config switch. Two things must hold: it must
    //! refuse to tear down Hamlib while PTT is active (that would yank
    //! CAT/PTT control out from under an active transmission), and it must
    //! otherwise reconnect successfully via the same teardown/restart pair
    //! the crash-restart path already uses.
    use super::*;
    use pancetta_config::Config;
    use std::sync::atomic::AtomicBool;

    async fn test_coordinator() -> super::super::ApplicationCoordinator {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    async fn check_remote_frequency_while_keyed(bus_key: bool, worker_key: bool) {
        use pancetta_hamlib::{PttState, RigControl, Vfo};
        let mut coordinator = test_coordinator().await;
        coordinator.start_hamlib_component().await.unwrap();
        let rig = coordinator.rig_handle.clone().unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !coordinator
                .hamlib_command_loop_ready
                .load(Ordering::Acquire)
                || rig.get_frequency(Vfo::Current).await.unwrap_or(0) == 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("mock rig and command loop ready");
        let before = rig.get_frequency(Vfo::Current).await.unwrap();
        let send = |message| {
            ComponentMessage::new(
                ComponentId::StationAgent,
                ComponentId::Hamlib,
                MessageType::RigControl(message),
                Instant::now(),
            )
        };
        if bus_key {
            coordinator
                .message_bus
                .send_message(send(crate::message_bus::RigControlMessage::SetPtt {
                    state: true,
                }))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while rig.get_ptt(Vfo::Current).await.unwrap() != PttState::On {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("bus PTT keyed");
        }
        coordinator.ptt_active.store(worker_key, Ordering::Release);
        coordinator
            .message_bus
            .send_message(send(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: before + 6_000,
            }))
            .await
            .unwrap();
        // A following split command provides a FIFO fence. Its applied state
        // proves that the command loop handled the preceding QSY.
        coordinator
            .message_bus
            .send_message(send(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: before + 10_000,
            }))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !rig.get_split().await.unwrap().0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("following split command consumed");
        assert_eq!(
            rig.get_frequency(Vfo::Current).await.unwrap(),
            if bus_key || worker_key {
                before
            } else {
                before + 6_000
            }
        );
        coordinator.ptt_active.store(false, Ordering::Release);
        coordinator.teardown_hamlib().await;
    }

    #[tokio::test]
    async fn station_agent_set_frequency_dropped_while_keyed() {
        check_remote_frequency_while_keyed(true, false).await;
    }

    #[tokio::test]
    async fn station_agent_set_frequency_dropped_while_tx_worker_holds_ptt_active() {
        check_remote_frequency_while_keyed(false, true).await;
    }

    #[tokio::test]
    async fn station_agent_set_frequency_applies_when_unkeyed() {
        check_remote_frequency_while_keyed(false, false).await;
    }

    #[tokio::test]
    async fn refuses_reconnect_while_ptt_is_active() {
        let mut coordinator = test_coordinator().await;
        coordinator.ptt_active.store(true, Ordering::Release);
        // M10 (PAN-59 final review): capture the generation counter BEFORE
        // the call -- only `start_hamlib_component()` bumps it (see its
        // `this_generation` fetch_add near its top); `teardown_hamlib()`
        // never touches `hamlib_generation` at all. A refused reconnect
        // calls neither function (both live further down in
        // `handle_hamlib_reconnect_request`, unconditionally back-to-back,
        // whenever a reconnect is actually attempted), so an unchanged
        // value after the refusal is still direct proof that this call
        // short-circuited before reaching either of them, not just that it
        // returned an error for some other reason.
        let generation_before = coordinator.hamlib_generation.load(Ordering::Acquire);

        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;

        let result = rx.await.expect("handler must always respond");
        assert!(
            result.is_err(),
            "must refuse a live rig reconnect while PTT is active -- tearing down Hamlib \
             mid-key-down would yank CAT/PTT control out from under an active transmission"
        );
        assert_eq!(
            coordinator.hamlib_generation.load(Ordering::Acquire),
            generation_before,
            "a refused reconnect must never bump hamlib_generation -- proving \
             teardown_hamlib()/start_hamlib_component() genuinely never ran, not just that \
             the call returned an error"
        );
    }

    #[tokio::test]
    async fn reconnects_successfully_when_ptt_is_idle() {
        let mut coordinator = test_coordinator().await;
        assert!(!coordinator.ptt_active.load(Ordering::Acquire));

        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;

        let result = rx.await.expect("handler must always respond");
        assert!(
            result.is_ok(),
            "must succeed reconnecting via the mock rig path when PTT is idle: {:?}",
            result.err()
        );
    }

    /// I-1 fix (PAN-59 final review), failure class 2 (the "worse" one
    /// flagged by the review): before the fix, `start_hamlib_component`'s
    /// `device_path_looks_safe` gate returned `Ok(())` EARLY -- before ever
    /// spawning the message loop or restoring `hamlib_command_loop_ready`
    /// to `true` (it's forced `false` at the very top of every call) --
    /// so a bad-port config reported success to the operator while leaving
    /// TX permanently hard-muted with no Hamlib task even registered to
    /// notice/restart it. `handle_hamlib_reconnect_request` must now
    /// convert that into a real `Err` instead of relaying the false `Ok`.
    #[tokio::test]
    async fn refuses_reconnect_when_configured_port_fails_the_safety_check() {
        let mut coordinator = test_coordinator().await;
        {
            let mut config = coordinator.config.write().await;
            config.rig.interface.enabled = true;
            // Fails `device_path_looks_safe`: not a recognized
            // serial/network device shape.
            config.rig.interface.port = "/dev/not-a-real-serial-device".to_string();
        }

        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;

        let result = rx.await.expect("handler must always respond");
        assert!(
            result.is_err(),
            "a rig-enabled reconnect with a port that fails device_path_looks_safe must \
             report failure, not silently succeed with no real CAT/PTT control: {:?}",
            result
        );
        assert!(
            !coordinator
                .hamlib_command_loop_ready
                .load(Ordering::Acquire),
            "the early-return path never restores hamlib_command_loop_ready to true -- TX \
             must stay muted after this refusal"
        );
    }

    /// I-1 fix (PAN-59 final review), failure class 1: an unrecognized
    /// `rig.model` string makes `hamlib_model_id` return `None`.
    /// `start_hamlib_component` logs a warning and reports a rig error, but
    /// (before this fix) fell through to build a `RigctldClient` pointing
    /// at a port nothing is listening on and returned `Ok(())` anyway.
    /// Uses a genuinely free TCP port (bound then immediately released) for
    /// `RIGCTLD_PORT`/`RIGCTLD_HOST` so the resulting real connect attempt
    /// fails fast and deterministically, instead of risking collision with
    /// the default 4532 (which a developer's own rig session could have
    /// bound) or a slow connect() against an unrelated live service.
    #[tokio::test]
    async fn refuses_reconnect_when_rig_model_is_unrecognized() {
        let _environment_lock = super::RIGCTLD_TEST_ENV.lock().await;
        // SAFETY: this test mutates process-wide env vars (RIGCTLD_PORT/
        // RIGCTLD_HOST). No other test in this module reads them (the mock
        // -rig path used elsewhere never reaches the code that does), and
        // `cargo test` runs each `#[tokio::test]` on its own task, but env
        // vars are still process-global -- restore them unconditionally
        // below so another test elsewhere in the binary is never left
        // seeing a stale value.
        let free_port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")
                .expect("failed to bind an ephemeral port for the test");
            listener
                .local_addr()
                .expect("local_addr should succeed")
                .port()
            // listener drops here, releasing the port back to the OS.
        };
        let prev_port = std::env::var("RIGCTLD_PORT").ok();
        let prev_host = std::env::var("RIGCTLD_HOST").ok();
        std::env::set_var("RIGCTLD_PORT", free_port.to_string());
        std::env::set_var("RIGCTLD_HOST", "127.0.0.1");

        let mut coordinator = test_coordinator().await;
        {
            let mut config = coordinator.config.write().await;
            config.rig.interface.enabled = true;
            config.rig.interface.port = "/dev/ttyUSB0".to_string();
            config.rig.model = "totally-bogus-unrecognized-model".to_string();
        }

        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;
        let result = rx.await.expect("handler must always respond");

        match prev_port {
            Some(v) => std::env::set_var("RIGCTLD_PORT", v),
            None => std::env::remove_var("RIGCTLD_PORT"),
        }
        match prev_host {
            Some(v) => std::env::set_var("RIGCTLD_HOST", v),
            None => std::env::remove_var("RIGCTLD_HOST"),
        }

        assert!(
            result.is_err(),
            "a rig-enabled reconnect with an unrecognized model must report failure, not \
             silently succeed while connected to nothing: {:?}",
            result
        );
    }

    /// I5 fix (PAN-59 review): the two tests above call
    /// `handle_hamlib_reconnect_request` against a brand-new coordinator
    /// that has never started Hamlib, so `named_task_handles` has no PRIOR
    /// live entry and `rigctld_process` has no prior managed child --
    /// neither the C2 (stale task-handle) nor the C1 (stale managed
    /// rigctld) bug can manifest without a real, still-alive PRIOR
    /// generation. This test creates one for real (a genuine first
    /// `start_hamlib_component()` call, still via the mock-rig path so it
    /// stays fast/hermetic -- exercising the real rigctld *spawn* path
    /// would need the `rigctld` binary installed and a real serial device,
    /// neither available/hermetic here), seeds a real stand-in OS process
    /// into `rigctld_process` (the field is only ever `Some` when pancetta
    /// itself spawned a managed rigctld -- this stands in for that spawn
    /// without needing the real binary, exercising exactly the code this
    /// fix added: killing whatever is currently tracked there), then
    /// reconnects and asserts both fixes actually fired.
    #[tokio::test]
    async fn reconnect_replaces_stale_task_handle_and_kills_managed_rigctld() {
        fn live_hamlib_entries(c: &super::super::ApplicationCoordinator) -> usize {
            c.named_task_handles
                .iter()
                .filter(|(id, h)| *id == ComponentId::Hamlib && !h.is_finished())
                .count()
        }
        fn total_hamlib_entries(c: &super::super::ApplicationCoordinator) -> usize {
            c.named_task_handles
                .iter()
                .filter(|(id, _)| *id == ComponentId::Hamlib)
                .count()
        }

        let mut coordinator = test_coordinator().await;
        coordinator
            .start_hamlib_component()
            .await
            .expect("initial Hamlib start should succeed via the mock rig path");
        assert_eq!(
            live_hamlib_entries(&coordinator),
            1,
            "setup: exactly one live Hamlib task handle expected after the first start"
        );

        // Seed a stand-in "previously spawned managed rigctld": a real,
        // long-lived OS process, exactly the shape `rigctld_process` holds
        // when `start_hamlib_component`'s real spawn path populated it.
        let stand_in = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("failed to spawn stand-in process for the test");
        let stand_in_pid = stand_in.id();
        coordinator.rigctld_process = Some(Arc::new(std::sync::Mutex::new(stand_in)));

        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;
        let result = rx.await.expect("handler must always respond");
        assert!(
            result.is_ok(),
            "reconnect should succeed: {:?}",
            result.err()
        );

        // C2: exactly ONE live Hamlib entry after reconnect, and no stale
        // finished entry left alongside it either -- two entries (one
        // stale-finished, one live) is exactly the state that fed the
        // PAN-59 restart cascade (check_task_handles rediscovers the stale
        // one as a fresh "crash" and tears down/restarts the brand-new
        // generation too).
        assert_eq!(
            live_hamlib_entries(&coordinator),
            1,
            "reconnect must leave exactly one live Hamlib task handle"
        );
        assert_eq!(
            total_hamlib_entries(&coordinator),
            1,
            "reconnect must remove the old generation's handle entirely, not merely leave it \
             alongside the new one"
        );

        // C1: the stand-in must actually have been killed -- proving the
        // reconnect path terminates whatever was tracked in
        // `rigctld_process` rather than leaking it (an un-killed OLD
        // rigctld is exactly what let `already_running` find it and skip
        // spawning a fresh one with the operator's new model/port/baud).
        let still_alive = std::process::Command::new("kill")
            .args(["-0", &stand_in_pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("failed to run `kill -0` to check stand-in liveness")
            .success();
        assert!(
            !still_alive,
            "the old managed rigctld stand-in (PID {stand_in_pid}) must be killed during \
             reconnect, not left running for a fresh RigctldClient to (re)find"
        );
        assert!(
            coordinator.rigctld_process.is_none(),
            "rigctld_process must not still reference the killed stand-in after reconnect \
             (the mock-rig path on the new generation doesn't spawn a replacement)"
        );
    }

    /// Bug fix (PAN-59 post-review): a failed live-switch (e.g. a dead/wrong
    /// port) leaks a `TxInhibitGuard` increment into
    /// `hamlib_leaked_tx_inhibits` (mirroring `handle_finished_task`'s
    /// crash-restart failure path) so TX stays hard-muted rather than
    /// un-muting with no confirmed CAT/PTT control. The crash-restart path's
    /// own `Ok(())` arm (`health.rs::handle_finished_task`) pays that debt
    /// back on a later successful restart -- but before this fix,
    /// `handle_hamlib_reconnect_request`'s own success arm never checked
    /// for it. That left an operator who tried a bad port, then fixed it
    /// and retried, with TX permanently hard-muted even after a genuinely
    /// successful reconnect (only a full pancetta restart cleared the
    /// in-memory counter). This proves a failed reconnect followed by a
    /// successful one fully repays the debt: `tx_restart_inhibit` returns to
    /// 0 and `hamlib_leaked_tx_inhibits` is cleared.
    #[tokio::test]
    async fn successful_reconnect_repays_a_leaked_inhibit_from_an_earlier_failed_one() {
        let mut coordinator = test_coordinator().await;

        // First: a reconnect that fails the `device_path_looks_safe` gate
        // (same setup as `refuses_reconnect_when_configured_port_fails_the_
        // safety_check`), leaking a TxInhibitGuard increment.
        {
            let mut config = coordinator.config.write().await;
            config.rig.interface.enabled = true;
            config.rig.interface.port = "/dev/not-a-real-serial-device".to_string();
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;
        let result = rx.await.expect("handler must always respond");
        assert!(
            result.is_err(),
            "setup: the bad-port reconnect must fail: {:?}",
            result
        );
        assert_eq!(
            coordinator.tx_restart_inhibit.load(Ordering::Acquire),
            1,
            "setup: the failed reconnect must leak a TxInhibitGuard increment"
        );
        assert_eq!(
            coordinator.hamlib_leaked_tx_inhibits, 1,
            "setup: the failed reconnect must record the leaked increment for later repayment"
        );

        // Second: the operator fixes the config (disabling rig control
        // takes the trivial success path, same as
        // `reconnects_successfully_when_ptt_is_idle`) and retries.
        {
            let mut config = coordinator.config.write().await;
            config.rig.interface.enabled = false;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        coordinator
            .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond: tx })
            .await;
        let result = rx.await.expect("handler must always respond");
        assert!(
            result.is_ok(),
            "the follow-up reconnect must succeed: {:?}",
            result.err()
        );

        assert_eq!(
            coordinator.tx_restart_inhibit.load(Ordering::Acquire),
            0,
            "a successful reconnect must repay any inhibit leaked by an earlier failed one -- \
             otherwise TX stays permanently hard-muted despite a confirmed-good rig connection"
        );
        assert_eq!(
            coordinator.hamlib_leaked_tx_inhibits, 0,
            "the leaked-inhibit debt must be cleared once repaid"
        );
    }
}

#[cfg(test)]
mod pan206_split_poll_tests {
    use super::*;
    use crate::message_bus::SplitObservationFence;
    use anyhow::Result;
    use pancetta_hamlib::{MockRig, MockRigConfig, Mode, PttState, RigControl, RigStatus, Vfo};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

    // These commands change only the mock radio. They deliberately bypass
    // forward_split_change and the coordinator's atomic, like front-panel CAT.
    async fn rig_side_split(rig: &MockRig, enabled: bool, frequency: u64) {
        rig.set_split_freq(frequency).await.unwrap();
        rig.set_split(enabled, Vfo::B).await.unwrap();
    }

    fn gate(split: &Arc<AtomicU64>) -> Option<String> {
        let rx = Arc::new(AtomicU64::new(14_074_000));
        let rf = super::super::tx::tx_rf_for_gate(&rx, split, 0.0).unwrap();
        super::super::tx::tx_band_plan_mute_reason(
            rf,
            0.0,
            &pancetta_config::BandPlanConfig::default(),
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn front_panel_split_enable_reaches_the_atomic_and_the_gate_refuses() {
        let rig = MockRig::default();
        let split = Arc::new(AtomicU64::new(0));
        rig_side_split(&rig, true, 15_000_000).await;
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Changed(15_000_000)
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        assert_eq!(
            gate(&split).as_deref(),
            Some("TX frequency 15000000 Hz is outside the configured amateur band plan")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn front_panel_split_clear_zeroes_the_atomic() {
        let rig = MockRig::default();
        let split = Arc::new(AtomicU64::new(15_000_000));
        rig_side_split(&rig, false, 0).await;
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Changed(0)
        );
        assert_eq!(split.load(Ordering::Relaxed), 0);
        assert_eq!(gate(&split), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn in_band_rig_split_is_not_refused() {
        let rig = MockRig::default();
        let split = Arc::new(AtomicU64::new(0));
        rig_side_split(&rig, true, 14_078_000).await;
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Changed(14_078_000)
        );
        assert_eq!(gate(&split), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unobservable_rig_leaves_atomic_and_logs_once() {
        let mut rig = MockRig::new(MockRigConfig {
            split_read_supported: false,
            ..Default::default()
        });
        // Callers reconcile only while the link reports Connected.
        rig.connect().await.unwrap();
        let split = AtomicU64::new(15_000_000);
        let mut health = SplitReadHealth::default();
        for should_log in [true, false, false] {
            let outcome = reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default(),
            )
            .await;
            assert_eq!(outcome, SplitPollOutcome::Unobservable);
            assert_eq!(health.note_outcome(outcome), should_log);
            assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        }
        assert!(!health.note_outcome(SplitPollOutcome::Skipped));
        assert!(!health.note_outcome(SplitPollOutcome::Unobservable));
        rig.update_config(MockRigConfig::default());
        rig_side_split(&rig, true, 14_078_000).await;
        let outcome = reconcile_polled_split(
            &rig,
            &split,
            &AtomicU32::new(0),
            &SplitObservationFence::default(),
        )
        .await;
        assert_eq!(outcome, SplitPollOutcome::Changed(14_078_000));
        assert!(!health.note_outcome(outcome));
        assert!(health.note_outcome(SplitPollOutcome::Unobservable));
        assert!(!health.note_outcome(SplitPollOutcome::Unobservable));
        assert!(!health.note_outcome(SplitPollOutcome::Unchanged));
        assert!(health.note_outcome(SplitPollOutcome::Unobservable));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn in_flight_command_skips_reconcile() {
        let split = AtomicU64::new(15_000_000);
        assert_eq!(
            reconcile_polled_split(
                &MockRig::default(),
                &split,
                &AtomicU32::new(1),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Skipped
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn agreeing_rig_reports_unchanged() {
        let rig = MockRig::default();
        rig_side_split(&rig, true, 15_000_000).await;
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &AtomicU64::new(15_000_000),
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Unchanged
        );
        rig_side_split(&rig, false, 0).await;
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &AtomicU64::new(0),
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Unchanged
        );
    }

    struct SplitReadRig {
        during_read: Box<dyn Fn() + Send + Sync>,
        enabled: bool,
        frequency: Option<u64>,
        /// Reported by get_status; a failed split-frequency read clears it
        /// when `drop_link_on_failure` is set (rigctld timeout/EOF behavior).
        link_up: AtomicBool,
        drop_link_on_failure: bool,
    }

    #[async_trait::async_trait]
    impl RigControl for SplitReadRig {
        async fn connect(&self) -> Result<()> {
            unimplemented!()
        }
        async fn disconnect(&self) -> Result<()> {
            unimplemented!()
        }
        async fn get_status(&self) -> Result<RigStatus> {
            Ok(RigStatus {
                connection_state: if self.link_up.load(Ordering::Acquire) {
                    pancetta_hamlib::ConnectionState::Connected
                } else {
                    pancetta_hamlib::ConnectionState::Disconnected
                },
                ..RigStatus::default()
            })
        }
        async fn set_frequency(&self, _vfo: Vfo, _freq: u64) -> Result<()> {
            unimplemented!()
        }
        async fn get_frequency(&self, _vfo: Vfo) -> Result<u64> {
            unimplemented!()
        }
        async fn set_mode(&self, _vfo: Vfo, _mode: Mode, _width: Option<i32>) -> Result<()> {
            unimplemented!()
        }
        async fn get_mode(&self, _vfo: Vfo) -> Result<(Mode, i32)> {
            unimplemented!()
        }
        async fn set_vfo(&self, _vfo: Vfo) -> Result<()> {
            unimplemented!()
        }
        async fn get_vfo(&self) -> Result<Vfo> {
            unimplemented!()
        }
        async fn set_ptt(&self, _vfo: Vfo, _ptt: PttState) -> Result<()> {
            unimplemented!()
        }
        async fn get_ptt(&self, _vfo: Vfo) -> Result<PttState> {
            unimplemented!()
        }
        async fn set_power_level(&self, _level: f32) -> Result<()> {
            unimplemented!()
        }
        async fn get_power_level(&self) -> Result<f32> {
            unimplemented!()
        }
        async fn get_s_meter(&self) -> Result<i32> {
            unimplemented!()
        }
        async fn get_swr(&self) -> Result<f32> {
            unimplemented!()
        }
        async fn set_memory_channel(&self, _vfo: Vfo, _channel: i32) -> Result<()> {
            unimplemented!()
        }
        async fn get_memory_channel(&self, _vfo: Vfo) -> Result<i32> {
            unimplemented!()
        }
        async fn set_scan(&self, _vfo: Vfo, _enable: bool) -> Result<()> {
            unimplemented!()
        }
        async fn get_info(&self) -> Result<String> {
            unimplemented!()
        }
        async fn get_split(&self) -> Result<(bool, Vfo)> {
            (self.during_read)();
            Ok((self.enabled, Vfo::B))
        }
        async fn get_split_freq(&self) -> Result<u64> {
            if self.frequency.is_none() && self.drop_link_on_failure {
                self.link_up.store(false, Ordering::Release);
            }
            self.frequency
                .ok_or_else(|| anyhow::anyhow!("split frequency unsupported"))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn split_on_but_freq_read_fails_is_unobservable() {
        let rig = SplitReadRig {
            link_up: AtomicBool::new(true),
            drop_link_on_failure: false,
            during_read: Box::new(|| {}),
            enabled: true,
            frequency: None,
        };
        let split = AtomicU64::new(15_000_000);
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Unobservable
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    /// Codex P1 (PR #506): a split read that drops the CAT link (timeout,
    /// EOF, incomplete `s` reply) is a link failure, not unsupported readback.
    #[tokio::test(flavor = "current_thread")]
    async fn pan206_split_read_that_drops_the_link_is_link_lost() {
        let rig = SplitReadRig {
            link_up: AtomicBool::new(true),
            drop_link_on_failure: true,
            during_read: Box::new(|| {}),
            enabled: true,
            frequency: None,
        };
        let split = AtomicU64::new(15_000_000);
        let outcome = reconcile_polled_split(
            &rig,
            &split,
            &AtomicU32::new(0),
            &SplitObservationFence::default(),
        )
        .await;
        assert_eq!(outcome, SplitPollOutcome::LinkLost);
        assert!(!outcome.keeps_poll_ok());
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        // Not an unsupported-readback episode: no "cannot report split" log.
        assert!(!SplitReadHealth::default().note_outcome(outcome));
    }

    /// Codex P1 (PR #506, round 2): startup marks the link failed on
    /// LinkLost; the poll loop must clear that on its first good poll even
    /// though its own failure counter never reached the threshold.
    #[test]
    fn pan206_startup_link_failure_recovers_on_first_good_poll() {
        assert_eq!(
            startup_aware_transition(RigPollTransition::Steady, true, true),
            RigPollTransition::Recovered {
                from_polling_failed: true
            }
        );
        assert_eq!(
            startup_aware_transition(
                RigPollTransition::Recovered {
                    from_polling_failed: false
                },
                true,
                true
            ),
            RigPollTransition::Recovered {
                from_polling_failed: true
            }
        );
        // Still failing, or never marked: unchanged.
        assert_eq!(
            startup_aware_transition(RigPollTransition::Steady, false, true),
            RigPollTransition::Steady
        );
        assert_eq!(
            startup_aware_transition(RigPollTransition::Steady, true, false),
            RigPollTransition::Steady
        );
        assert_eq!(
            startup_aware_transition(RigPollTransition::PollingFailed, false, true),
            RigPollTransition::PollingFailed
        );
    }

    #[test]
    fn pan206_only_link_lost_fails_the_poll() {
        assert!(SplitPollOutcome::Changed(15_000_000).keeps_poll_ok());
        assert!(SplitPollOutcome::Unchanged.keeps_poll_ok());
        assert!(SplitPollOutcome::Unobservable.keeps_poll_ok());
        assert!(SplitPollOutcome::Skipped.keeps_poll_ok());
        assert!(!SplitPollOutcome::LinkLost.keeps_poll_ok());
    }

    /// The finding's scenario: each tick the redialled link answers the
    /// frequency read, then the split read drops it again. Counting the
    /// split outcome into poll_ok must still reach PollingFailed (TX mute);
    /// before the fix every such tick reset RigPollHealth.
    #[test]
    fn pan206_persistent_split_read_disconnects_reach_polling_failed() {
        let mut health = RigPollHealth::new();
        let mut transitions = Vec::new();
        for _ in 0..RIG_POLL_FAILED_THRESHOLD {
            let frequency_read_ok = true;
            let poll_ok = frequency_read_ok && SplitPollOutcome::LinkLost.keeps_poll_ok();
            transitions.push(health.on_poll(poll_ok));
        }
        assert_eq!(transitions.last(), Some(&RigPollTransition::PollingFailed));
        assert_eq!(health.consecutive_failures(), RIG_POLL_FAILED_THRESHOLD);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn split_on_with_zero_frequency_never_clears_the_gate() {
        let rig = SplitReadRig {
            link_up: AtomicBool::new(true),
            drop_link_on_failure: false,
            during_read: Box::new(|| {}),
            enabled: true,
            frequency: Some(0),
        };
        let split = AtomicU64::new(15_000_000);
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Unobservable
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn command_started_during_read_skips_reconcile() {
        let in_flight = Arc::new(AtomicU32::new(0));
        let count = in_flight.clone();
        let rig = SplitReadRig {
            link_up: AtomicBool::new(true),
            drop_link_on_failure: false,
            during_read: Box::new(move || {
                count.store(1, Ordering::Release);
            }),
            enabled: false,
            frequency: None,
        };
        let split = AtomicU64::new(15_000_000);
        assert_eq!(
            reconcile_polled_split(&rig, &split, &in_flight, &SplitObservationFence::default())
                .await,
            SplitPollOutcome::Skipped
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn commanded_split_changed_during_read_is_not_overwritten() {
        let split = Arc::new(AtomicU64::new(14_078_000));
        let commanded = split.clone();
        let rig = SplitReadRig {
            link_up: AtomicBool::new(true),
            drop_link_on_failure: false,
            during_read: Box::new(move || {
                commanded.store(15_000_000, Ordering::Relaxed);
            }),
            enabled: false,
            frequency: None,
        };
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &SplitObservationFence::default()
            )
            .await,
            SplitPollOutcome::Skipped
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pan206_queued_split_cannot_be_erased_before_cat_application() {
        let bus = MessageBus::new(8).unwrap();
        let (_, commands) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        let split = Arc::new(AtomicU64::new(0));
        let rig = MockRig::default();
        super::super::forward_split_change(&bus, ComponentId::Tui, &split, true, 15_000_000).await;
        // The CAT consumer has not dequeued anything, so its in-flight count
        // is still zero and the rig still reports simplex.
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &bus.split_observation_fence
            )
            .await,
            SplitPollOutcome::Skipped
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        let command = commands.try_recv().unwrap();
        rig_side_split(&rig, true, 15_000_000).await;
        drop(command);
        assert!(gate(&split).is_some());
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &bus.split_observation_fence
            )
            .await,
            SplitPollOutcome::Unchanged
        );
        // Once the command is gone, genuine front-panel changes reconcile.
        rig_side_split(&rig, false, 0).await;
        assert_eq!(
            reconcile_polled_split(
                &rig,
                &split,
                &AtomicU32::new(0),
                &bus.split_observation_fence
            )
            .await,
            SplitPollOutcome::Changed(0)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pan206_command_completed_during_read_invalidates_even_the_same_frequency() {
        let fence = Arc::new(SplitObservationFence::default());
        let command_fence = fence.clone();
        let rig = SplitReadRig {
            link_up: AtomicBool::new(true),
            drop_link_on_failure: false,
            during_read: Box::new(move || {
                drop(command_fence.begin_command());
            }),
            enabled: false,
            frequency: None,
        };
        let split = AtomicU64::new(15_000_000);
        assert_eq!(
            reconcile_polled_split(&rig, &split, &AtomicU32::new(0), &fence).await,
            SplitPollOutcome::Skipped
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pan206_pending_message_clone_keeps_split_polling_fenced() {
        let bus = MessageBus::new(8).unwrap();
        let (_, commands) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        let split = AtomicU64::new(0);
        super::super::forward_split_change(&bus, ComponentId::Tui, &split, true, 15_000_000).await;
        let command = commands.try_recv().unwrap();
        let pending_retry = command.clone();
        drop(command);
        assert_eq!(
            reconcile_polled_split(
                &MockRig::default(),
                &split,
                &AtomicU32::new(0),
                &bus.split_observation_fence
            )
            .await,
            SplitPollOutcome::Skipped
        );
        drop(pending_retry);
        assert!(bus.split_observation_fence.snapshot().is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pan206_dropped_split_releases_the_observation_fence() {
        let bus = MessageBus::new(1).unwrap();
        let (_, _commands) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        bus.send_message(ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Hamlib,
            MessageType::AudioData(Vec::new()),
            Instant::now(),
        ))
        .await
        .unwrap();
        let split = AtomicU64::new(15_000_000);
        super::super::forward_split_change(&bus, ComponentId::Tui, &split, false, 0).await;
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        assert!(bus.split_observation_fence.snapshot().is_some());
        assert_eq!(
            reconcile_polled_split(
                &MockRig::default(),
                &split,
                &AtomicU32::new(0),
                &bus.split_observation_fence
            )
            .await,
            SplitPollOutcome::Changed(0)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn emit_split_status_reaches_tui_and_gateway() {
        let bus = crate::message_bus::MessageBus::new(8).unwrap();
        let (_, tui) = bus.create_channel(ComponentId::Tui).await.unwrap();
        let (_, gateway) = bus
            .create_channel(ComponentId::RemoteGateway)
            .await
            .unwrap();
        for tx_hz in [15_000_000, 0] {
            emit_split_status(&bus, &AtomicBool::new(true), tx_hz).await;
            for rx in [&tui, &gateway] {
                let message = rx.try_recv().unwrap();
                assert!(
                    matches!(message.message_type, MessageType::SplitStatus { tx_hz: actual } if actual == tx_hz)
                );
                assert!(
                    matches!(super::super::remote_gateway::translate::server_event_from_bus(&message.message_type),
                    Some(pancetta_protocol::ServerEvent::Split { tx_hz: actual }) if actual == tx_hz)
                );
            }
        }
    }

    /// Readiness is published right after the startup frequency read, while
    /// the first connected poll tick can still be up to 500 ms away. The gate
    /// must already see the rig's split by then. The disabled-rig path starts
    /// a fresh simplex MockRig, so a split value left in the atomic stands in
    /// for one the radio no longer has.
    #[tokio::test(flavor = "current_thread")]
    async fn pan206_startup_reconciles_split_before_publishing_readiness() {
        let mut coordinator = super::super::ApplicationCoordinator::new(
            pancetta_config::Config::default(),
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            Arc::new(AtomicBool::new(false)),
            Vec::new(),
            std::env::temp_dir().join("pancetta-test-config.toml"),
            true,
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed");
        let split = coordinator.split_tx_frequency_hz();
        split.store(15_000_000, Ordering::Relaxed);

        coordinator.start_hamlib_component().await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !coordinator
            .hamlib_command_loop_ready
            .load(Ordering::Acquire)
        {
            assert!(
                Instant::now() < deadline,
                "Hamlib readiness was never published"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            split.load(Ordering::Relaxed),
            0,
            "readiness must not be published before the rig's split is observed"
        );
    }
}

#[cfg(test)]
mod receive_overload_notice_tests {
    use super::{overload_notice, ReceiveOverloadRuntime};
    use crate::message_bus::{ComponentId, MessageBus, MessageType};
    use pancetta_core::DiagnosticLevel;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8};
    use std::sync::{Arc, Mutex};

    #[tokio::test(flavor = "current_thread")]
    async fn slow_discovery_does_not_delay_command_owner_on_start_or_reconnect() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};
        let rig: Arc<dyn RigControl + Send + Sync> = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 200,
            ..Default::default()
        }));
        let bus = MessageBus::new(8).unwrap();
        let (_sender, measurements) = crossbeam_channel::bounded(2);
        let mut runtime = ReceiveOverloadRuntime::default();
        // MockRig has a fixed generation. Seed a stale cached generation to
        // exercise the same invalidation path as a real reconnect.
        for previous_generation in [None, Some(u64::MAX)] {
            runtime.generation = previous_generation;
            rig.connect().await.unwrap();
            bus.receive_gain
                .confirmed_off(pancetta_core::time::UtcTimestamp::now().as_millisecond());
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                runtime.tick(
                    &rig,
                    &bus,
                    &measurements,
                    &AtomicU64::new(0),
                    &AtomicU64::new(0),
                    &AtomicU64::new(7_074_000),
                    &AtomicU8::new(pancetta_config::OperatingMode::Ft8.as_u8()),
                    &AtomicBool::new(false),
                    &tokio::sync::Mutex::new(()),
                    &AtomicU32::new(0),
                    &AtomicU8::new(pancetta_core::TxPolicy::Disabled as u8),
                    pancetta_config::station::TxSelfParity::Auto,
                    500,
                    &AtomicBool::new(false),
                ),
            )
            .await
            .expect("slow discovery must leave the command owner available");
            assert!(runtime.steps.is_none(), "discovery is still pending");
            rig.disconnect().await.unwrap();
        }
    }

    /// PTT-on cannot be admitted while recovery holds the command owner: the
    /// queued key would run late, behind the probe.
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_probe_inhibits_key_down_until_it_finishes() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};
        let rig: Arc<dyn RigControl + Send + Sync> = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 40,
            ..Default::default()
        }));
        rig.connect().await.unwrap();
        let bus = MessageBus::new(8).unwrap();
        assert!(!bus.receive_gain.receiving() && !bus.receive_gain.blocked());
        let (_sender, measurements) = crossbeam_channel::bounded(2);
        let mut runtime = ReceiveOverloadRuntime::default();
        // Stay out of discovery: only the recovery probe is under test.
        runtime.generation = Some(rig.connection_generation());
        let gate = tokio::sync::Mutex::new(());
        let (connection, capture) = (AtomicU64::new(0), AtomicU64::new(0));
        let dial = AtomicU64::new(7_074_000);
        let mode = AtomicU8::new(pancetta_config::OperatingMode::Ft8.as_u8());
        let (ptt, shutdown) = (AtomicBool::new(false), AtomicBool::new(false));
        let in_flight = AtomicU32::new(0);
        let tx_policy = AtomicU8::new(pancetta_core::TxPolicy::Disabled as u8);
        let admit_during_probe = async {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            bus.receive_gain.admit_ptt(0)
        };
        let (_, admitted) = tokio::join!(
            runtime.tick(
                &rig,
                &bus,
                &measurements,
                &connection,
                &capture,
                &dial,
                &mode,
                &ptt,
                &gate,
                &in_flight,
                &tx_policy,
                pancetta_config::station::TxSelfParity::Auto,
                500,
                &shutdown,
            ),
            admit_during_probe,
        );
        assert!(!admitted, "key-down must wait for recovery to finish");
        assert!(bus.receive_gain.receiving(), "confirmed Off ends recovery");
        assert!(bus.receive_gain.admit_ptt(0));
    }

    /// A failed recovery returns to unknown state rather than stranding TX.
    #[tokio::test(flavor = "current_thread")]
    async fn keyed_recovery_probe_releases_its_inhibition() {
        use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
        let rig: Arc<dyn RigControl + Send + Sync> = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        }));
        rig.connect().await.unwrap();
        rig.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        let bus = MessageBus::new(8).unwrap();
        let (_sender, measurements) = crossbeam_channel::bounded(2);
        let mut runtime = ReceiveOverloadRuntime::default();
        runtime.generation = Some(rig.connection_generation());
        runtime
            .tick(
                &rig,
                &bus,
                &measurements,
                &AtomicU64::new(0),
                &AtomicU64::new(0),
                &AtomicU64::new(7_074_000),
                &AtomicU8::new(pancetta_config::OperatingMode::Ft8.as_u8()),
                &AtomicBool::new(false),
                &tokio::sync::Mutex::new(()),
                &AtomicU32::new(0),
                &AtomicU8::new(pancetta_core::TxPolicy::Disabled as u8),
                pancetta_config::station::TxSelfParity::Auto,
                500,
                &AtomicBool::new(false),
            )
            .await;
        assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::On);
        assert!(!bus.receive_gain.blocked() && !bus.receive_gain.receiving());
        assert!(bus.receive_gain.admit_ptt(0));
    }

    /// An operator who leaves FT8 after a failed ATT transaction must not stay
    /// TX-muted, and the other modes must run no measurement or discovery.
    #[tokio::test(flavor = "current_thread")]
    async fn gain_failure_recovers_outside_ft8_without_guard_work() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};
        let rig: Arc<dyn RigControl + Send + Sync> = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        }));
        rig.connect().await.unwrap();
        let bus = MessageBus::new(8).unwrap();
        bus.receive_gain.fail_gain();
        let (_sender, measurements) = crossbeam_channel::bounded(2);
        let mut runtime = ReceiveOverloadRuntime::default();
        runtime
            .tick(
                &rig,
                &bus,
                &measurements,
                &AtomicU64::new(0),
                &AtomicU64::new(0),
                &AtomicU64::new(7_074_000),
                &AtomicU8::new(pancetta_config::OperatingMode::Ft4.as_u8()),
                &AtomicBool::new(false),
                &tokio::sync::Mutex::new(()),
                &AtomicU32::new(0),
                &AtomicU8::new(pancetta_core::TxPolicy::Disabled as u8),
                pancetta_config::station::TxSelfParity::Auto,
                500,
                &AtomicBool::new(false),
            )
            .await;
        assert!(!bus.receive_gain.blocked(), "FT4 must clear the inhibit");
        assert!(runtime.discovery.is_none() && runtime.generation.is_none());
    }

    #[tokio::test]
    async fn configured_sweep_excludes_overload_guard_through_restoration() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};
        let rig: Arc<dyn RigControl + Send + Sync> = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 200,
            ..Default::default()
        }));
        rig.connect().await.unwrap();
        let bus = MessageBus::new(8).unwrap();
        bus.receive_gain
            .confirmed_off(pancetta_core::time::UtcTimestamp::now().as_millisecond());
        let (_sender, measurements) = crossbeam_channel::bounded(2);
        let mut runtime = ReceiveOverloadRuntime::default();
        runtime.sweep_configured = true;
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            runtime.tick(
                &rig,
                &bus,
                &measurements,
                &AtomicU64::new(0),
                &AtomicU64::new(0),
                &AtomicU64::new(7_074_000),
                &AtomicU8::new(pancetta_config::OperatingMode::Ft8.as_u8()),
                &AtomicBool::new(false),
                &tokio::sync::Mutex::new(()),
                &AtomicU32::new(0),
                &AtomicU8::new(pancetta_core::TxPolicy::Disabled as u8),
                pancetta_config::station::TxSelfParity::Auto,
                500,
                &AtomicBool::new(false),
            ),
        )
        .await
        .expect("sweep must exclude all automatic gain CAT work");
        assert!(runtime.discovery.is_none());
        assert!(runtime.generation.is_none());
        assert!(!bus.receive_gain.gain_reserved());
    }

    const SUCCESS: &str =
        "Receive overload on 40m: peak -0.5 dBFS; attenuator increased from 0 dB to 10 dB.";
    const UNAVAILABLE: &str = "Receive overload guard unavailable: supported attenuator steps could not be read; no automatic attenuation will be applied.";
    const MAXIMUM: &str =
        "Receive overload on 40m: peak -0.5 dBFS; attenuator is already at its maximum of 20 dB.";
    const FAILURE: &str = "Receive overload guard stopped on 40m: attenuator command failed; rig gain must be checked before automatic changes resume.";

    #[tokio::test(flavor = "current_thread")]
    async fn receive_overload_notice_forwards_severity_target_and_exact_text() {
        let bus = MessageBus::new(8).unwrap();
        let (_, receiver) = bus.create_channel(ComponentId::Tui).await.unwrap();
        for (warning, expected_level, expected_text) in [
            (false, DiagnosticLevel::Info, SUCCESS),
            (true, DiagnosticLevel::Warn, UNAVAILABLE),
            (true, DiagnosticLevel::Warn, MAXIMUM),
            (true, DiagnosticLevel::Warn, FAILURE),
        ] {
            overload_notice(&bus, warning, expected_text.into()).await;
            let message = receiver.try_recv().unwrap();
            match message.message_type {
                MessageType::DiagnosticEvent {
                    target,
                    level,
                    text,
                    qso_id,
                    callsign,
                } => {
                    assert_eq!(target, "rig.rx_overload");
                    assert_eq!(level, expected_level);
                    assert_eq!(text, expected_text);
                    assert!(qso_id.is_none());
                    assert!(callsign.is_none());
                }
                other => panic!("expected retained diagnostic, got {other:?}"),
            }
            assert!(receiver.try_recv().is_err());
        }
    }

    #[derive(Clone)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn receive_overload_notice_logs_in_headless_mode_without_tui_receiver() {
        // Tracing callsite interest is process-global. Isolate the subscriber
        // from parallel tests that emit through the same callsites without it.
        const CHILD: &str = "PAN246_HEADLESS_NOTICE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "coordinator::hamlib::receive_overload_notice_tests::receive_overload_notice_logs_in_headless_mode_without_tui_receiver", "--nocapture"])
                .env(CHILD, "1")
                .output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let bus = MessageBus::new(8).unwrap();
        let output = LogBuffer(Arc::new(Mutex::new(Vec::new())));
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_target(true)
            .with_writer(move || writer.clone())
            .finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        overload_notice(&bus, false, SUCCESS.into()).await;
        overload_notice(&bus, true, FAILURE.into()).await;
        let logs = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains(&format!("INFO rig.rx_overload: {SUCCESS}")),
            "{logs}"
        );
        assert!(
            logs.contains(&format!("WARN rig.rx_overload: {FAILURE}")),
            "{logs}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn receive_overload_unavailable_is_warned_once_per_connection_generation() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};
        let rig: Arc<dyn RigControl + Send + Sync> = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            attenuator_steps: Vec::new(),
            ..Default::default()
        }));
        rig.connect().await.unwrap();
        let bus = MessageBus::new(8).unwrap();
        let (_, receiver) = bus.create_channel(ComponentId::Tui).await.unwrap();
        let (_measurements_tx, measurements) = crossbeam_channel::bounded(2);
        let mut runtime = ReceiveOverloadRuntime::default();
        let connection = AtomicU64::new(0);
        let capture = AtomicU64::new(0);
        let dial = AtomicU64::new(7_074_000);
        let mode = AtomicU8::new(pancetta_config::OperatingMode::Ft8.as_u8());
        let ptt = AtomicBool::new(false);
        let gate = tokio::sync::Mutex::new(());
        let in_flight = AtomicU32::new(0);
        let tx_policy = AtomicU8::new(pancetta_core::TxPolicy::Disabled as u8);
        let shutdown = AtomicBool::new(false);
        for attempt in 0..3 {
            runtime
                .tick(
                    &rig,
                    &bus,
                    &measurements,
                    &connection,
                    &capture,
                    &dial,
                    &mode,
                    &ptt,
                    &gate,
                    &in_flight,
                    &tx_policy,
                    pancetta_config::station::TxSelfParity::Auto,
                    500,
                    &shutdown,
                )
                .await;
            if attempt == 0 {
                match receiver.try_recv().unwrap().message_type {
                    MessageType::DiagnosticEvent {
                        target,
                        level,
                        text,
                        ..
                    } => {
                        assert_eq!(target, "rig.rx_overload");
                        assert_eq!(level, DiagnosticLevel::Warn);
                        assert_eq!(text, UNAVAILABLE);
                    }
                    other => panic!("expected unavailable diagnostic, got {other:?}"),
                }
            }
            assert!(
                receiver.try_recv().is_err(),
                "no duplicate unavailable or success notice"
            );
            assert!(runtime.steps.is_none());
            assert!(runtime.policy.pending().is_none());
        }
        assert_eq!(rig.get_attenuator().await.unwrap(), 0);
        assert!(
            bus.receive_gain.receiving(),
            "unknown startup PTT recovers after confirmed unkey"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn poll_observes_external_ptt_and_discards_earlier_overload_work() {
        use crate::coordinator::receive_overload::{GainSafety, WindowValidity};
        use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
        let rig = MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        });
        rig.connect().await.unwrap();
        let safety = GainSafety::default();
        safety.confirmed_off(pancetta_core::time::UtcTimestamp::now().as_millisecond());
        super::observe_hardware_ptt(&rig, &safety).await.unwrap();
        assert!(safety.receiving());
        let epoch = safety.epoch();
        // Front-panel MOX or another CAT client, not a Pancetta command.
        rig.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        super::observe_hardware_ptt(&rig, &safety).await.unwrap();
        assert!(!safety.receiving());
        assert_ne!(
            safety.epoch(),
            epoch,
            "queued windows from before the key are stale"
        );
        let now = pancetta_core::time::UtcTimestamp::now().as_millisecond();
        assert_eq!(
            safety.window_validity(now + 1, now + 1),
            WindowValidity::KnownTx
        );
        rig.disconnect().await.unwrap();
        assert!(super::observe_hardware_ptt(&rig, &safety).await.is_err());
    }
}

#[cfg(test)]
mod receive_gain_tests {
    use super::*;
    use pancetta_core::Band;

    #[tokio::test]
    async fn front_panel_band_is_the_old_band_for_next_command() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl, Vfo};
        let rig = MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        });
        rig.connect().await.unwrap();
        rig.set_frequency(Vfo::Current, 28_074_000).await.unwrap();
        let observed = gain_band_before_retune(&rig, Vfo::Current, Some(Band::Band20m)).await;
        assert_eq!(observed, Some(Band::Band10m));
        assert!(!gain_band_crossing(observed, Some(Band::Band10m)));
        assert!(gain_band_crossing(observed, Some(Band::Band20m)));
        rig.disconnect().await.unwrap();
        assert_eq!(
            gain_band_before_retune(&rig, Vfo::Current, observed).await,
            observed
        );
    }

    #[tokio::test]
    async fn read_gain_rejects_disconnected_or_changed_dial() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl, Vfo};
        let rig = MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        });
        assert!(read_receive_gain(&rig, 21_074_000).await.is_err());
        rig.connect().await.unwrap();
        rig.set_frequency(Vfo::Current, 21_074_000).await.unwrap();
        rig.set_preamp(20).await.unwrap();
        assert_eq!(read_receive_gain(&rig, 21_074_000).await.unwrap(), (20, 0));
        assert!(read_receive_gain(&rig, 28_074_000).await.is_err());
    }

    #[test]
    fn capture_epoch_discards_inflight_and_between_batch_retunes() {
        let epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut seen = 0;
        assert!(!gain_capture_changed(0, &mut seen));
        let guard = ReceiveGainCaptureGuard::new(epoch.clone());
        assert!(gain_capture_changed(
            epoch.load(Ordering::Acquire),
            &mut seen
        ));
        drop(guard);
        assert!(gain_capture_changed(
            epoch.load(Ordering::Acquire),
            &mut seen
        ));
        assert!(!gain_capture_changed(
            epoch.load(Ordering::Acquire),
            &mut seen
        ));
        drop(ReceiveGainCaptureGuard::new(epoch.clone()));
        assert!(gain_capture_changed(
            epoch.load(Ordering::Acquire),
            &mut seen
        ));
    }

    #[tokio::test]
    async fn pan302_reloaded_presets_apply_on_band_crossing() {
        use pancetta_hamlib::{MockRig, MockRigConfig, RigControl};
        let mut h = super::super::tx::worker_gate_tests::worker_harness().await;
        let rig = MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        });
        rig.connect().await.unwrap();
        let mut saved = h.coordinator.config.read().await.clone();
        let mut band = Some(Band::Band10m);
        for (preamp_db, attenuator_db) in [(10, 6), (20, 12)] {
            saved.rig.receive_gain_presets = Some(std::collections::HashMap::from([(
                "20m".into(),
                pancetta_config::rig::ReceiveGainPreset {
                    preamp_db,
                    attenuator_db,
                },
            )]));
            let previous = (
                rig.get_preamp().await.unwrap(),
                rig.get_attenuator().await.unwrap(),
            );
            h.coordinator
                .handle_config_reload(Ok((saved.clone(), vec![])))
                .await;
            assert_eq!(
                (
                    rig.get_preamp().await.unwrap(),
                    rig.get_attenuator().await.unwrap()
                ),
                previous,
                "save sends no CAT commands"
            );
            apply_receive_gain_preset(&rig, &h.coordinator.config, &mut band, 14_074_000).await;
            assert_eq!(
                (
                    rig.get_preamp().await.unwrap(),
                    rig.get_attenuator().await.unwrap()
                ),
                (preamp_db, attenuator_db)
            );
            apply_receive_gain_preset(&rig, &h.coordinator.config, &mut band, 28_074_000).await;
        }
        for empty in [Some(std::collections::HashMap::new()), None] {
            saved.rig.receive_gain_presets = empty;
            h.coordinator
                .handle_config_reload(Ok((saved.clone(), vec![])))
                .await;
            apply_receive_gain_preset(&rig, &h.coordinator.config, &mut band, 14_074_000).await;
            assert_eq!(
                (
                    rig.get_preamp().await.unwrap(),
                    rig.get_attenuator().await.unwrap()
                ),
                (20, 12)
            );
            apply_receive_gain_preset(&rig, &h.coordinator.config, &mut band, 28_074_000).await;
        }
    }

    #[test]
    fn crossing_and_labels() {
        assert!(gain_band_crossing(Some(Band::Band20m), Some(Band::Band10m)));
        assert!(!gain_band_crossing(None, Some(Band::Band10m)));
        assert!(!gain_band_crossing(Some(Band::Band20m), None));
        assert!(!gain_band_crossing(
            Some(Band::Band20m),
            Some(Band::Band20m)
        ));
        assert_eq!(preamp_label(0), "IPO");
        assert_eq!(preamp_label(10), "AMP1");
        assert_eq!(preamp_label(20), "AMP2");
        assert_eq!(preamp_label(7), "7 dB");
    }
}

/// FTdx10 labels for hamlib PREAMP levels.
pub(crate) fn preamp_label(db: i32) -> String {
    match db {
        0 => "IPO".into(),
        10 => "AMP1".into(),
        20 => "AMP2".into(),
        n => format!("{n} dB"),
    }
}

fn gain_band_crossing(old: Option<pancetta_core::Band>, new: Option<pancetta_core::Band>) -> bool {
    matches!((old, new), (Some(a), Some(b)) if a != b)
}

/// Apply once per successful receive-band crossing, before releasing the
/// retune's in-flight guard. Missing presets leave both controls untouched.
pub async fn apply_receive_gain_preset(
    rig: &dyn pancetta_hamlib::RigControl,
    config: &Arc<RwLock<pancetta_config::Config>>,
    last_band: &mut Option<pancetta_core::Band>,
    frequency: u64,
) {
    let new_band = pancetta_core::Band::from_frequency(frequency);
    let crossing = gain_band_crossing(*last_band, new_band);
    *last_band = new_band;
    if !crossing {
        return;
    }
    let band = new_band.expect("crossing requires known bands");
    let preset = config
        .read()
        .await
        .rig
        .receive_gain_presets
        .as_ref()
        .and_then(|presets| presets.get(&band.to_string()))
        .cloned();
    let Some(preset) = preset else {
        debug!(target: "rig", "No saved receive-gain preset for {band} — rig gain untouched");
        return;
    };
    let preamp = rig.set_preamp(preset.preamp_db).await;
    let attenuator = rig.set_attenuator(preset.attenuator_db).await;
    match (preamp, attenuator) {
        (Ok(()), Ok(())) => info!(target: "rig",
            "Band change to {band}: applied receive-gain preset (preamp {}/{} dB, attenuator {} dB)",
            preamp_label(preset.preamp_db), preset.preamp_db, preset.attenuator_db),
        (preamp, attenuator) => {
            warn!(target: "rig", "Band change to {band}: receive-gain preset failed (preamp: {preamp:?}, attenuator: {attenuator:?})")
        }
    }
}

async fn read_receive_gain(
    rig: &dyn pancetta_hamlib::RigControl,
    frequency: u64,
) -> Result<(i32, i32)> {
    anyhow::ensure!(
        rig.get_frequency(pancetta_hamlib::Vfo::Current).await? == frequency,
        "Rig dial changed before gain read"
    );
    let preamp = rig.get_preamp().await?;
    let att = rig.get_attenuator().await?;
    anyhow::ensure!(
        rig.get_frequency(pancetta_hamlib::Vfo::Current).await? == frequency,
        "Rig dial changed during gain read"
    );
    anyhow::ensure!(
        preamp >= 0 && att >= 0,
        "Rig returned negative receive gain"
    );
    Ok((preamp, att))
}

/// A separate capture epoch lets DSP discard audio even when the entire CAT
/// transaction finishes between two audio batches. Drop also covers failure.
struct ReceiveGainCaptureGuard(Arc<std::sync::atomic::AtomicU64>);
impl ReceiveGainCaptureGuard {
    fn new(epoch: Arc<std::sync::atomic::AtomicU64>) -> Self {
        epoch.fetch_add(1, Ordering::AcqRel);
        Self(epoch)
    }
}
impl Drop for ReceiveGainCaptureGuard {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}

pub(super) fn gain_capture_changed(epoch: u64, previous: &mut u64) -> bool {
    let discard = !epoch.is_multiple_of(2) || epoch != *previous;
    *previous = epoch;
    discard
}

async fn gain_band_before_retune(
    rig: &dyn pancetta_hamlib::RigControl,
    vfo: pancetta_hamlib::Vfo,
    fallback: Option<pancetta_core::Band>,
) -> Option<pancetta_core::Band> {
    match rig.get_frequency(vfo).await {
        Ok(hz) => pancetta_core::Band::from_frequency(hz),
        Err(_) => fallback,
    }
}

#[cfg(test)]
mod pan291_tx_meter_tests {
    //! PAN-291: TX power and ALC readback end to end through the real
    //! `start_hamlib_component` poll loop, with an injected mock rig that
    //! reports 48 W and ALC 0.8 (above the default 0.5 limit).
    use super::*;
    use crate::message_bus::{RigControlMessage, SendIfOutcome};
    use pancetta_config::Config;
    use pancetta_core::tx_meter::{ForwardPower, TxMeterReading};
    use pancetta_hamlib::{MockRig, MockRigConfig, MockTxMeters, PttState, RigControl, Vfo};
    use std::sync::atomic::AtomicBool;

    async fn test_coordinator(config: Config) -> super::super::ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    fn metered_rig() -> Arc<MockRig> {
        Arc::new(MockRig::new(MockRigConfig {
            tx_meters: Some(MockTxMeters {
                alc: Some(0.8),
                forward_power_watts: Some(48.0),
                forward_power_fraction: None,
            }),
            swr_override: Some(1.2),
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        }))
    }

    struct Started {
        coordinator: super::super::ApplicationCoordinator,
        rig: Arc<MockRig>,
        tui: crossbeam_channel::Receiver<ComponentMessage>,
    }

    async fn start() -> Started {
        let mut coordinator = test_coordinator(Config::default()).await;
        let rig = metered_rig();
        coordinator.test_mock_rig = Some(rig.clone());
        let (_, tui) = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Tui)
            .await
            .unwrap();
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");
        for _ in 0..250 {
            if coordinator
                .hamlib_command_loop_ready
                .load(Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(coordinator
            .hamlib_command_loop_ready
            .load(Ordering::Acquire));
        Started {
            coordinator,
            rig,
            tui,
        }
    }

    fn is_overdrive(m: &MessageType) -> bool {
        matches!(
            m,
            MessageType::Error { error_message, .. }
                if *error_message == super::super::tx_meter::overdrive_alert(0.5)
        )
    }

    #[tokio::test]
    async fn keyed_rig_streams_tx_meter_readings_at_least_once_per_second() {
        let s = start().await;
        let c = &s.coordinator;
        assert_eq!(
            super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, true, || true),
            SendIfOutcome::Enqueued
        );
        let mut collected: Vec<ComponentMessage> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            collected.extend(s.tui.try_iter());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        collected.extend(s.tui.try_iter());

        let capabilities: Vec<_> = collected
            .iter()
            .filter_map(|m| match &m.message_type {
                MessageType::RigControl(RigControlMessage::TxMeterCapability(cap)) => Some(*cap),
                _ => None,
            })
            .collect();
        assert_eq!(capabilities.len(), 1, "{capabilities:?}");
        assert!(capabilities[0].forward_power);
        assert!(capabilities[0].alc);
        assert_eq!(capabilities[0].alc_limit, Some(0.5));

        let readings: Vec<(Instant, TxMeterReading)> = collected
            .iter()
            .filter_map(|m| match &m.message_type {
                MessageType::RigControl(RigControlMessage::TxMeterResponse(r)) => {
                    Some((m.timestamp, *r))
                }
                _ => None,
            })
            .collect();
        assert!(!readings.is_empty(), "no TX meter readings while keyed");
        for (_, r) in &readings {
            assert_eq!(
                *r,
                TxMeterReading {
                    forward_power: Some(ForwardPower::Watts(48.0)),
                    alc: Some(0.8),
                }
            );
        }
        let first = readings[0].0;
        let within = readings
            .iter()
            .filter(|(at, _)| at.duration_since(first) <= Duration::from_millis(2_500))
            .count();
        assert!(within >= 3, "only {within} readings within 2.5 s");
        for pair in readings.windows(2) {
            let gap = pair[1].0.duration_since(pair[0].0);
            assert!(
                gap <= Duration::from_secs(1),
                "gap {gap:?} between readings"
            );
        }

        let overdrive = collected
            .iter()
            .filter(|m| is_overdrive(&m.message_type))
            .count();
        assert_eq!(overdrive, 1, "exactly one sticky overdrive alert");

        // Warn-only: TX policy untouched and the rig still keyed.
        assert_eq!(
            pancetta_core::TxPolicy::from_u8(c.tx_policy.load(Ordering::Acquire)),
            pancetta_core::TxPolicy::Full
        );
        assert_eq!(s.rig.get_ptt(Vfo::Current).await.unwrap(), PttState::On);
    }

    #[test]
    fn disabled_auto_keeps_warn_only_and_gain() {
        let mut config = Config::default();
        config.audio.auto_drive.enabled = false;
        config.audio.levels.output_gain_db = -4.0;
        let drive = super::super::tx_drive::TxDrive::from_config(&config);
        let mut guard = super::super::tx_meter::AlcGuard::new(&config.rig.power_control.protection);
        assert_eq!(
            guard.observe(true, Some(0.8)),
            super::super::tx_meter::AlcAction::None
        );
        assert!(matches!(
            guard.observe(true, Some(0.9)),
            super::super::tx_meter::AlcAction::ReportOverdrive { .. }
        ));
        assert_eq!(drive.get(), -4.0);
        assert_eq!(
            drive
                .snapshot_for_band(pancetta_core::Band::from_frequency(14_074_000))
                .db,
            -4.0
        );
    }

    #[tokio::test]
    async fn unkeyed_rig_sends_no_tx_meter_readings() {
        let s = start().await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let tui: Vec<_> = s.tui.try_iter().map(|m| m.message_type).collect();
        assert!(
            !tui.iter().any(|m| matches!(
                m,
                MessageType::RigControl(RigControlMessage::TxMeterResponse(_))
            )),
            "{tui:?}"
        );
        assert!(!tui.iter().any(is_overdrive), "{tui:?}");
    }
}

#[cfg(test)]
mod pan251_swr_protection_tests {
    //! PAN-251: SWR protection end to end through the real
    //! `start_hamlib_component` poll loop, with an injected mock rig that
    //! reports SWR above the default 3.0 limit.
    use super::*;
    use crate::message_bus::{QsoMessage, SendIfOutcome};
    use pancetta_config::Config;
    use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
    use std::sync::atomic::AtomicBool;

    async fn test_coordinator(config: Config) -> super::super::ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    fn high_swr_rig() -> Arc<MockRig> {
        Arc::new(MockRig::new(MockRigConfig {
            swr_override: Some(4.2),
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        }))
    }

    struct Started {
        coordinator: super::super::ApplicationCoordinator,
        rig: Arc<MockRig>,
        qso: crossbeam_channel::Receiver<ComponentMessage>,
        tui: crossbeam_channel::Receiver<ComponentMessage>,
    }

    async fn start(mut config: Config) -> Started {
        // PAN-262: these tests check the halt path, not the tuner-settle delay
        // (covered in swr_guard's unit tests), so trip on the first reading.
        config.rig.power_control.protection.swr_trip_delay_ms = 0;
        let mut coordinator = test_coordinator(config).await;
        let rig = high_swr_rig();
        coordinator.test_mock_rig = Some(rig.clone());
        // PAN-617: rig control is off in this config; transmit on the mock
        // rig through the explicit test opt-in.
        coordinator
            .message_bus
            .rig_control_off
            .test_mock_rig_tx
            .store(true, Ordering::Release);
        let (_, qso) = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Qso)
            .await
            .unwrap();
        let (_, tui) = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Tui)
            .await
            .unwrap();
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");
        for _ in 0..250 {
            if coordinator
                .hamlib_command_loop_ready
                .load(Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(coordinator
            .hamlib_command_loop_ready
            .load(Ordering::Acquire));
        Started {
            coordinator,
            rig,
            qso,
            tui,
        }
    }

    fn policy(coordinator: &super::super::ApplicationCoordinator) -> pancetta_core::TxPolicy {
        pancetta_core::TxPolicy::from_u8(coordinator.tx_policy.load(Ordering::Acquire))
    }

    async fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..150 {
            if done() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        done()
    }

    fn hard_mute_reason(c: &super::super::ApplicationCoordinator) -> Option<&'static str> {
        super::super::tx::tx_hard_mute_reason(
            &c.tx_policy,
            &c.tx_restart_inhibit,
            &c.hamlib_command_loop_ready,
            &c.hamlib_pending_frequency,
            &c.hamlib_pending_split,
            &c.hamlib_command_in_flight,
            &c.rig_conn_state,
            &c.audio_output_alive,
            &c.message_bus.receive_gain,
            &c.message_bus.data_mode,
            &c.message_bus.rig_control_off,
        )
    }

    #[tokio::test]
    async fn high_swr_on_a_manually_keyed_rig_halts_the_station() {
        let s = start(Config::default()).await;
        let c = &s.coordinator;
        assert_eq!(policy(c), pancetta_core::TxPolicy::Full);
        assert!(c.autonomous_enabled_runtime.load(Ordering::Acquire));

        // Manual PTT: a bus key only, `ptt_active` stays false.
        assert_eq!(
            super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, true, || true),
            SendIfOutcome::Enqueued
        );
        assert!(!c.ptt_active.load(Ordering::Acquire));

        assert!(
            wait_for(|| policy(c) == pancetta_core::TxPolicy::Disabled).await,
            "a 4.2:1 reading above max_swr 3.0 must set the policy to Disabled"
        );
        assert!(c.abort_current_tx.load(Ordering::Acquire));
        assert!(!c.autonomous_enabled_runtime.load(Ordering::Acquire));
        let mut unkeyed = false;
        for _ in 0..150 {
            if s.rig.get_ptt(Vfo::Current).await.unwrap() == PttState::Off {
                unkeyed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(unkeyed, "the trip must unkey the rig");

        let qso: Vec<_> = s.qso.try_iter().map(|m| m.message_type).collect();
        assert!(
            qso.iter()
                .any(|m| matches!(m, MessageType::QsoMessage(QsoMessage::CancelAllQsos))),
            "{qso:?}"
        );
        let tui: Vec<_> = s.tui.try_iter().map(|m| m.message_type).collect();
        let trip = super::super::swr_guard::trip_alert(4.2, 3.0);
        assert!(
            tui.iter().any(
                |m| matches!(m, MessageType::Error { error_message, .. } if *error_message == trip)
            ),
            "{tui:?}"
        );

        // The next key-down is refused by the hard mute.
        c.audio_output_alive.store(true, Ordering::Release);
        assert_eq!(hard_mute_reason(c), Some("TX policy is Disabled"));
        assert_eq!(
            super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, true, || {
                hard_mute_reason(c).is_none()
            }),
            SendIfOutcome::Denied
        );

        c.shutdown_signal.store(true, Ordering::Release);
    }

    #[tokio::test]
    async fn high_swr_with_protection_off_keeps_transmitting() {
        let mut config = Config::default();
        config.rig.power_control.protection.swr_protection = false;
        let s = start(config).await;
        let c = &s.coordinator;

        assert_eq!(
            super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, true, || true),
            SendIfOutcome::Enqueued
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(policy(c), pancetta_core::TxPolicy::Full);
        assert!(!c.abort_current_tx.load(Ordering::Acquire));
        assert_eq!(s.rig.get_ptt(Vfo::Current).await.unwrap(), PttState::On);

        let _ =
            super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, false, || true);
        c.shutdown_signal.store(true, Ordering::Release);
    }

    #[tokio::test]
    async fn tx_worker_keying_is_sampled_too() {
        let s = start(Config::default()).await;
        let c = &s.coordinator;
        // The TX worker's PttGuard, without a bus key.
        c.ptt_active.store(true, Ordering::Release);
        assert!(
            wait_for(|| policy(c) == pancetta_core::TxPolicy::Disabled).await,
            "a keyed TX worker must be sampled and tripped"
        );
        c.ptt_active.store(false, Ordering::Release);
        c.shutdown_signal.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod pan276_data_mode_tests {
    use super::*;
    use crate::message_bus::{RigControlMessage, SendIfOutcome};
    use pancetta_config::Config;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    // This test shares PAN-59's serialized external-rigctld environment seam.
    struct RigEnvironment(Option<String>, Option<String>, Option<String>);
    impl RigEnvironment {
        fn set(port: u16) -> Self {
            let previous = Self(
                std::env::var("RIGCTLD_PORT").ok(),
                std::env::var("PANCETTA_MOCK_RIG").ok(),
                std::env::var("RIGCTLD_HOST").ok(),
            );
            std::env::set_var("RIGCTLD_PORT", port.to_string());
            std::env::set_var("RIGCTLD_HOST", "127.0.0.1");
            std::env::remove_var("PANCETTA_MOCK_RIG");
            previous
        }
    }
    impl Drop for RigEnvironment {
        fn drop(&mut self) {
            for (key, value) in [
                ("RIGCTLD_PORT", &self.0),
                ("PANCETTA_MOCK_RIG", &self.1),
                ("RIGCTLD_HOST", &self.2),
            ] {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    async fn coordinator(config: Config) -> super::super::ApplicationCoordinator {
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true,
            true,
            None,
            None,
            None,
            1500.0,
            Arc::new(AtomicBool::new(false)),
            Vec::new(),
            std::env::temp_dir().join(format!("pan276-{}.toml", uuid::Uuid::new_v4())),
            true,
            None,
        )
        .await
        .unwrap()
    }

    async fn eventually(done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("condition did not become true");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn managed_startup_and_bus_qsy_gate_ptt_and_retry_mode_failures() {
        let _environment_lock = RIGCTLD_TEST_ENV.lock().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _environment = RigEnvironment::set(listener.local_addr().unwrap().port());
        let transcript = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let reject_mode = Arc::new(AtomicBool::new(false));
        let hold_startup = Arc::new(AtomicBool::new(true));
        let mode_entered = Arc::new(tokio::sync::Notify::new());
        let release_mode = Arc::new(tokio::sync::Notify::new());
        let peer = tokio::spawn({
            let transcript = transcript.clone();
            let reject_mode = reject_mode.clone();
            let hold_startup = hold_startup.clone();
            let mode_entered = mode_entered.clone();
            let release_mode = release_mode.clone();
            async move {
                // First connection is the coordinator's daemon-presence probe.
                let (probe, _) = listener.accept().await.unwrap();
                drop(probe);
                let mut dial = 14_074_000u64;
                let mut ptt = false;
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let (reader, mut writer) = stream.into_split();
                    let mut lines = BufReader::new(reader).lines();
                    while let Ok(Some(command)) = lines.next_line().await {
                        transcript.lock().unwrap().push(command.clone());
                        let response = match command.as_str() {
                            "f" => format!("{dial}\n"),
                            "t" => format!("{}\n", u8::from(ptt)),
                            "s" => "0\nVFOB\n".to_string(),
                            "i" => format!("{dial}\n"),
                            "m" | "\\get_mode" => "PKTUSB\n3000\n".to_string(),
                            "v" | "\\get_vfo" => "VFOA\n".to_string(),
                            "\\get_level STRENGTH" | "l STRENGTH" => "-20\n".to_string(),
                            "+\\dump_caps" => {
                                "dump_caps:\nGet level: STRENGTH(-54..50/1)\nRPRT 0\n".to_string()
                            }
                            "\\set_mode PKTUSB 3000" => {
                                if hold_startup.swap(false, Ordering::AcqRel) {
                                    mode_entered.notify_one();
                                    release_mode.notified().await;
                                }
                                if reject_mode.load(Ordering::Acquire) {
                                    "RPRT -1\n".to_string()
                                } else {
                                    "RPRT 0\n".to_string()
                                }
                            }
                            "T 0" => {
                                ptt = false;
                                "RPRT 0\n".to_string()
                            }
                            "T 1" => {
                                ptt = true;
                                "RPRT 0\n".to_string()
                            }
                            _ if command.starts_with("F ") => {
                                dial = command[2..].parse().unwrap();
                                "RPRT 0\n".to_string()
                            }
                            _ if command.starts_with("V ") || command.starts_with("S ") => {
                                "RPRT 0\n".to_string()
                            }
                            _ => "RPRT -11\n".to_string(),
                        };
                        if writer.write_all(response.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let mut config = Config::default();
        config.rig.interface.enabled = true;
        config.rig.interface.port.clear();
        config.rig.data_mode = Some("PKTUSB".to_string());
        config.rig.data_passband_hz = Some(3000);
        let mut c = coordinator(config).await;
        let bus = c.message_bus.clone();
        assert!(
            !bus.data_mode.is_ready(),
            "configured station starts blocked"
        );
        let start = tokio::spawn(async move {
            c.start_hamlib_component().await.unwrap();
            c
        });
        tokio::time::timeout(Duration::from_secs(10), mode_entered.notified())
            .await
            .unwrap();
        for source in [
            ComponentId::Ft8Transmitter,
            ComponentId::Tui,
            ComponentId::StationAgent,
        ] {
            // Frames, bundles and tune share the transmitter's final enqueue gate.
            assert_eq!(
                super::super::tx::send_ptt_command(&bus, source, true, || true),
                SendIfOutcome::Denied
            );
        }
        assert!(!transcript
            .lock()
            .unwrap()
            .iter()
            .any(|command| command == "T 1"));
        release_mode.notify_one();
        let mut c = start.await.unwrap();
        eventually(|| bus.data_mode.is_ready()).await;
        let policy_before = c.tx_policy.load(Ordering::Acquire);
        // Every frequency producer reaches the same owner and managed client.
        for (source, hz) in [
            (ComponentId::Tui, 7_074_000),
            (ComponentId::Autonomous, 14_074_000),
            (ComponentId::StationAgent, 7_074_000),
        ] {
            let start_index = transcript.lock().unwrap().len();
            reject_mode.store(true, Ordering::Release);
            bus.send_message(ComponentMessage::new(
                source,
                ComponentId::Hamlib,
                MessageType::RigControl(RigControlMessage::SetFrequency {
                    frequency: hz,
                    vfo: 0,
                }),
                Instant::now(),
            ))
            .await
            .unwrap();
            eventually(|| {
                !bus.data_mode.is_ready() && !c.hamlib_pending_frequency.lock().unwrap().is_empty()
            })
            .await;
            // Bypass producer admission to simulate a key-down already queued.
            bus.send_message(ComponentMessage::new(
                ComponentId::Tui,
                ComponentId::Hamlib,
                MessageType::RigControl(RigControlMessage::SetPtt { state: true }),
                Instant::now(),
            ))
            .await
            .unwrap();
            // A following unkey is a FIFO barrier for the refused key-down.
            let old_unkeys = transcript
                .lock()
                .unwrap()
                .iter()
                .filter(|s| *s == "T 0")
                .count();
            bus.send_message(ComponentMessage::new(
                ComponentId::Tui,
                ComponentId::Hamlib,
                MessageType::RigControl(RigControlMessage::SetPtt { state: false }),
                Instant::now(),
            ))
            .await
            .unwrap();
            eventually(|| {
                transcript
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|s| *s == "T 0")
                    .count()
                    > old_unkeys
            })
            .await;
            assert!(!transcript.lock().unwrap()[start_index..]
                .iter()
                .any(|s| s == "T 1"));
            c.tx_policy
                .store(pancetta_core::TxPolicy::Disabled.as_u8(), Ordering::Release);
            reject_mode.store(false, Ordering::Release);
            eventually(|| {
                bus.data_mode.is_ready() && c.hamlib_pending_frequency.lock().unwrap().is_empty()
            })
            .await;
            let causes = super::super::readiness::ReadinessSources::from_coordinator(&c)
                .snapshot(false, false)
                .tx_mute_causes;
            assert!(causes.contains(&pancetta_tui::readiness::TxMuteCause::PolicyDisabled));
            assert!(!causes.contains(&pancetta_tui::readiness::TxMuteCause::RigDataModeNotReady));
            c.tx_policy.store(policy_before, Ordering::Release);
            let commands = transcript.lock().unwrap();
            let commands = &commands[start_index..];
            let frequency = commands
                .iter()
                .position(|s| s == &format!("F {hz}"))
                .unwrap();
            let mode = commands
                .iter()
                .position(|s| s == "\\set_mode PKTUSB 3000")
                .unwrap();
            assert!(frequency < mode);
        }
        assert_eq!(c.tx_policy.load(Ordering::Acquire), policy_before);
        c.teardown_hamlib().await;
        assert!(
            !bus.data_mode.is_ready(),
            "teardown revokes the old client confirmation"
        );
        hold_startup.store(true, Ordering::Release);
        let restart = tokio::spawn(async move {
            c.start_hamlib_component().await.unwrap();
            c
        });
        tokio::time::timeout(Duration::from_secs(10), mode_entered.notified())
            .await
            .unwrap();
        assert!(
            !bus.data_mode.is_ready(),
            "restart waits for the new client's mode acknowledgement"
        );
        assert_eq!(
            super::super::tx::send_ptt_command(&bus, ComponentId::Tui, true, || true),
            SendIfOutcome::Denied
        );
        release_mode.notify_one();
        let mut c = restart.await.unwrap();
        assert!(bus.data_mode.is_ready());
        assert_eq!(c.tx_policy.load(Ordering::Acquire), policy_before);
        c.shutdown_signal.store(true, Ordering::Release);
        c.teardown_hamlib().await;
        peer.abort();
        let _ = peer.await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn configured_data_mode_does_not_block_cat_disabled_simulation() {
        let mut config = Config::default();
        config.rig.interface.enabled = false;
        config.rig.data_mode = Some("PKTUSB".to_string());
        let mut c = coordinator(config).await;
        assert!(c.message_bus.data_mode.is_ready());
        c.start_hamlib_component().await.unwrap();
        assert!(c.message_bus.data_mode.is_ready());
        c.shutdown_signal.store(true, Ordering::Release);
        c.teardown_hamlib().await;
    }
}

#[cfg(test)]
mod pan277_shutdown_drain_tests {
    use super::*;
    use crate::message_bus::{RigControlMessage, TxOrigin};
    use pancetta_config::Config;
    use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
    use std::sync::atomic::AtomicBool;
    fn set_ptt(state: bool) -> MessageType {
        MessageType::RigControl(RigControlMessage::SetPtt { state })
    }
    fn set_ptt_message(state: bool) -> ComponentMessage {
        ComponentMessage::new(
            ComponentId::Ft8Transmitter,
            ComponentId::Hamlib,
            set_ptt(state),
            Instant::now(),
        )
    }
    #[test]
    fn pan277_drain_executes_only_unkeys_until_one_is_confirmed() {
        let mut drain = ShutdownDrain::new(Instant::now());
        assert_eq!(drain.admit(&set_ptt(false)), DrainAdmit::Execute);
        assert_eq!(drain.admit(&set_ptt(true)), DrainAdmit::DiscardKeyDown);
        for command in [
            RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14074000,
            },
            RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14075000,
            },
            RigControlMessage::GetReceiveGain {
                frequency: 14074000,
                request_id: 1,
            },
        ] {
            assert_eq!(
                drain.admit(&MessageType::RigControl(command)),
                DrainAdmit::Discard
            );
        }
        drain.unkey_confirmed = true;
        assert_eq!(
            drain.admit(&set_ptt(false)),
            DrainAdmit::DiscardRedundantUnkey
        );
        assert_eq!(drain.admit(&set_ptt(true)), DrainAdmit::DiscardKeyDown);
    }
    #[test]
    fn pan277_drain_ceiling_is_thirty_seconds_from_entry() {
        let start = Instant::now();
        let drain = ShutdownDrain::new(start);
        assert!(!drain.ceiling_passed(start + Duration::from_millis(29_999)));
        assert!(drain.ceiling_passed(start + HAMLIB_SHUTDOWN_DRAIN_CEILING));
    }
    async fn coordinator() -> (
        super::super::ApplicationCoordinator,
        Arc<MockRig>,
        tempfile::TempDir,
    ) {
        let scratch = tempfile::tempdir().unwrap();
        let mut c = super::super::ApplicationCoordinator::new(
            Config::default(),
            None,
            true,
            true,
            None,
            None,
            None,
            1500.0,
            Arc::new(AtomicBool::new(false)),
            Vec::new(),
            scratch.path().join("config.toml"),
            true,
            Some(scratch.path().to_path_buf()),
        )
        .await
        .unwrap();
        let rig = Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        }));
        c.test_mock_rig = Some(rig.clone());
        c.start_hamlib_component().await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !c.hamlib_command_loop_ready.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "loop ready");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (c, rig, scratch)
    }
    async fn wait_ptt(rig: &MockRig, state: PttState, budget: Duration) {
        let deadline = Instant::now() + budget;
        loop {
            if rig.get_ptt(Vfo::Current).await.unwrap() == state {
                return;
            }
            assert!(Instant::now() < deadline, "PTT must become {state:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn keyed_coordinator() -> (
        super::super::ApplicationCoordinator,
        Arc<MockRig>,
        tempfile::TempDir,
    ) {
        let (c, rig, scratch) = coordinator().await;
        c.message_bus
            .send_message(set_ptt_message(true))
            .await
            .unwrap();
        wait_ptt(&rig, PttState::On, Duration::from_secs(5)).await;
        (c, rig, scratch)
    }
    #[tokio::test]
    async fn pan277_loop_keeps_running_after_the_flag_until_the_drain_stop() {
        let (mut c, _rig, _scratch) = keyed_coordinator().await;
        let index = c
            .named_task_handles
            .iter()
            .position(|(id, _)| *id == ComponentId::Hamlib)
            .unwrap();
        let (_, handle) = c.named_task_handles.remove(index);
        c.shutdown_signal.store(true, Ordering::Release);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!handle.is_finished(), "must drain after flag");
        c.hamlib_drain_stop.store(true, Ordering::Release);
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn pan277_shutdown_after_the_signal_flag_unkeys_through_the_hamlib_loop() {
        let (c, rig, _scratch) = keyed_coordinator().await;
        c.shutdown_signal.store(true, Ordering::Release);
        tokio::time::sleep(Duration::from_millis(100)).await;
        c.shutdown().await.unwrap();
        assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
    }
    #[tokio::test]
    async fn pan277_shutdown_as_first_flag_writer_unkeys_through_the_hamlib_loop() {
        for _ in 0..5 {
            let (c, rig, _scratch) = keyed_coordinator().await;
            c.shutdown().await.unwrap();
            assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
        }
    }
    #[tokio::test]
    async fn pan277_keydown_queued_after_the_flag_is_never_executed() {
        let (c, rig, _scratch) = coordinator().await;
        c.shutdown_signal.store(true, Ordering::Release);
        tokio::time::sleep(Duration::from_millis(100)).await;
        c.message_bus
            .send_message(set_ptt_message(true))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
        c.shutdown().await.unwrap();
        assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
    }
    #[tokio::test]
    async fn pan277_sigterm_while_the_tx_worker_airs_a_frame_unkeys_before_shutdown_runs() {
        let (mut c, rig, _scratch) = coordinator().await;
        // PAN-617: rig control is off in this config; the worker airs the
        // frame on the mock rig through the explicit test opt-in.
        c.message_bus
            .rig_control_off
            .test_mock_rig_tx
            .store(true, Ordering::Release);
        for component in [
            ComponentId::Autonomous,
            ComponentId::Qso,
            ComponentId::Tui,
            ComponentId::Audio,
        ] {
            c.message_bus
                .get_or_create_channel(component)
                .await
                .unwrap();
        }
        c.start_transmitter_component().await.unwrap();
        c.message_bus
            .send_message(ComponentMessage::new(
                ComponentId::Autonomous,
                ComponentId::Ft8Transmitter,
                MessageType::TransmitRequest {
                    attempt_id: None,
                    message_text: "CQ N0CALL FN20".into(),
                    frequency_offset: 1500.0,
                    qso_id: None,
                    tx_parity: None,
                    origin: TxOrigin::Local,
                    remote_client_key_id: None,
                },
                Instant::now(),
            ))
            .await
            .unwrap();
        wait_ptt(&rig, PttState::On, Duration::from_secs(40)).await;
        assert!(c.ptt_active.load(Ordering::Acquire));
        tokio::time::sleep(Duration::from_millis(500)).await;
        c.shutdown_signal.store(true, Ordering::Release);
        wait_ptt(&rig, PttState::Off, Duration::from_millis(500)).await;
        c.shutdown().await.unwrap();
        assert_eq!(rig.get_ptt(Vfo::Current).await.unwrap(), PttState::Off);
    }
}

#[cfg(test)]
mod pan272_ptt_off_watchdog_tests {
    //! PAN-272: the Hamlib command loop keeps the PTT watchdog armed until
    //! the rig confirms a PTT-off. End to end through the real
    //! `start_hamlib_component` command loop and watchdog, with an injected
    //! mock rig whose `disconnect()` makes `set_ptt` fail.
    use super::*;
    use crate::message_bus::SendIfOutcome;
    use pancetta_config::Config;
    use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
    use std::sync::atomic::AtomicBool;

    async fn test_coordinator(config: Config) -> super::super::ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        super::super::ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    pub(super) struct Started {
        pub(super) coordinator: super::super::ApplicationCoordinator,
        pub(super) rig: Arc<MockRig>,
    }

    pub(super) fn mock_rig() -> Arc<MockRig> {
        Arc::new(MockRig::new(MockRigConfig {
            connection_delay_ms: 0,
            operation_delay_ms: 0,
            ..Default::default()
        }))
    }

    pub(super) async fn start() -> Started {
        let rig = mock_rig();
        let coordinator = start_with(rig.clone()).await;
        Started { coordinator, rig }
    }

    pub(super) async fn start_with(
        rig: Arc<dyn RigControl + Send + Sync>,
    ) -> super::super::ApplicationCoordinator {
        start_with_config(rig, Config::default()).await
    }

    pub(super) async fn start_with_config(
        rig: Arc<dyn RigControl + Send + Sync>,
        config: Config,
    ) -> super::super::ApplicationCoordinator {
        start_with_config_and_clock(rig, config, None).await
    }

    /// PAN-686: `start_with`, with the watchdog reading `arm_clock` (the
    /// `test_arm_clock` seam) instead of `ArmTime::now`.
    pub(super) async fn start_with_clock(
        rig: Arc<dyn RigControl + Send + Sync>,
        arm_clock: Arc<dyn Fn() -> pancetta_agent::arm::ArmTime + Send + Sync>,
    ) -> super::super::ApplicationCoordinator {
        start_with_config_and_clock(rig, Config::default(), Some(arm_clock)).await
    }

    async fn start_with_config_and_clock(
        rig: Arc<dyn RigControl + Send + Sync>,
        config: Config,
        arm_clock: Option<Arc<dyn Fn() -> pancetta_agent::arm::ArmTime + Send + Sync>>,
    ) -> super::super::ApplicationCoordinator {
        let mut coordinator = test_coordinator(config).await;
        coordinator.test_mock_rig = Some(rig);
        coordinator.test_arm_clock = arm_clock;
        coordinator
            .start_hamlib_component()
            .await
            .expect("mock-rig hamlib start should succeed");
        for _ in 0..250 {
            if coordinator
                .hamlib_command_loop_ready
                .load(Ordering::Acquire)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(coordinator
            .hamlib_command_loop_ready
            .load(Ordering::Acquire));
        coordinator
    }

    pub(super) fn ptt(c: &super::super::ApplicationCoordinator, on: bool) -> SendIfOutcome {
        super::super::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, on, || true)
    }

    /// Polls the mock until it reports `want`, for at most `within`. A
    /// disconnected mock's `get_ptt` fails, which counts as "not yet".
    pub(super) async fn rig_reports(rig: &MockRig, want: PttState, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if rig.get_ptt(Vfo::Current).await.ok() == Some(want) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn unconfirmed(c: &super::super::ApplicationCoordinator) -> bool {
        c.ptt_off_unconfirmed.load(Ordering::Acquire)
    }

    #[tokio::test]
    async fn failed_ptt_off_keeps_watchdog_armed_and_retries() {
        let s = start().await;
        let c = &s.coordinator;
        assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
        assert!(
            rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await,
            "the key-down must reach the rig"
        );
        let keyed_at = Instant::now();

        s.rig.disconnect().await.unwrap();
        assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            unconfirmed(c),
            "a failed PTT-off with the watchdog armed must latch ptt_off_unconfirmed"
        );

        s.rig.connect().await.unwrap();
        assert!(
            rig_reports(&s.rig, PttState::Off, Duration::from_millis(1500)).await,
            "the watchdog must retry the unkey within one tick of the link returning"
        );
        // The 14 s ceiling cannot explain that unkey.
        assert!(keyed_at.elapsed() < Duration::from_secs(14));
        c.shutdown_signal.store(true, Ordering::Release);
    }

    #[tokio::test]
    async fn key_down_after_failed_ptt_off_gets_a_fresh_timer() {
        let s = start().await;
        let c = &s.coordinator;
        assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
        assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);

        s.rig.disconnect().await.unwrap();
        assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(unconfirmed(c));
        // A new transmission supersedes the failed unkey.
        assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
        tokio::time::sleep(Duration::from_millis(200)).await;

        s.rig.connect().await.unwrap();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(
            s.rig.get_ptt(Vfo::Current).await.unwrap(),
            PttState::On,
            "the new key-down must get a fresh 14 s timer, not the failed unkey's retry"
        );

        let _ = ptt(c, false);
        c.shutdown_signal.store(true, Ordering::Release);
    }

    /// Delegates to `MockRig`. Once `hold_next_off` is set, the next
    /// `set_ptt(Off)` signals `off_held` and waits for `release_off`, so a
    /// test can land a key-down while that PTT-off is in flight.
    pub(super) struct GatedOffRig {
        pub(super) inner: Arc<MockRig>,
        pub(super) hold_next_off: AtomicBool,
        pub(super) off_held: tokio::sync::Notify,
        pub(super) release_off: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl RigControl for GatedOffRig {
        async fn connect(&self) -> anyhow::Result<()> {
            self.inner.connect().await
        }
        async fn disconnect(&self) -> anyhow::Result<()> {
            self.inner.disconnect().await
        }
        async fn get_status(&self) -> anyhow::Result<pancetta_hamlib::RigStatus> {
            self.inner.get_status().await
        }
        async fn set_frequency(&self, vfo: Vfo, freq: u64) -> anyhow::Result<()> {
            self.inner.set_frequency(vfo, freq).await
        }
        async fn get_frequency(&self, vfo: Vfo) -> anyhow::Result<u64> {
            self.inner.get_frequency(vfo).await
        }
        async fn set_mode(
            &self,
            vfo: Vfo,
            mode: pancetta_hamlib::Mode,
            width: Option<i32>,
        ) -> anyhow::Result<()> {
            self.inner.set_mode(vfo, mode, width).await
        }
        async fn get_mode(&self, vfo: Vfo) -> anyhow::Result<(pancetta_hamlib::Mode, i32)> {
            self.inner.get_mode(vfo).await
        }
        async fn set_vfo(&self, vfo: Vfo) -> anyhow::Result<()> {
            self.inner.set_vfo(vfo).await
        }
        async fn get_vfo(&self) -> anyhow::Result<Vfo> {
            self.inner.get_vfo().await
        }
        async fn set_ptt(&self, vfo: Vfo, ptt: PttState) -> anyhow::Result<()> {
            if ptt == PttState::Off && self.hold_next_off.swap(false, Ordering::SeqCst) {
                self.off_held.notify_one();
                self.release_off.notified().await;
            }
            self.inner.set_ptt(vfo, ptt).await
        }
        async fn get_ptt(&self, vfo: Vfo) -> anyhow::Result<PttState> {
            self.inner.get_ptt(vfo).await
        }
        async fn set_power_level(&self, level: f32) -> anyhow::Result<()> {
            self.inner.set_power_level(level).await
        }
        async fn get_power_level(&self) -> anyhow::Result<f32> {
            self.inner.get_power_level().await
        }
        async fn get_s_meter(&self) -> anyhow::Result<i32> {
            self.inner.get_s_meter().await
        }
        async fn get_swr(&self) -> anyhow::Result<f32> {
            self.inner.get_swr().await
        }
        async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> anyhow::Result<()> {
            self.inner.set_memory_channel(vfo, channel).await
        }
        async fn get_memory_channel(&self, vfo: Vfo) -> anyhow::Result<i32> {
            self.inner.get_memory_channel(vfo).await
        }
        async fn set_scan(&self, vfo: Vfo, enable: bool) -> anyhow::Result<()> {
            self.inner.set_scan(vfo, enable).await
        }
        async fn get_info(&self) -> anyhow::Result<String> {
            self.inner.get_info().await
        }
    }

    /// PR #612 review (Codex P1): a watchdog retry of a failed unkey that is
    /// still in flight when a new transmission keys must not land after the
    /// new key-down and cut it off.
    #[tokio::test]
    async fn watchdog_retry_in_flight_cannot_unkey_a_superseding_key_down() {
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
        assert!(unconfirmed(c));

        // Hold the watchdog's next retry in flight, then restore the link.
        rig.hold_next_off.store(true, Ordering::SeqCst);
        inner.connect().await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), rig.off_held.notified())
            .await
            .expect("the watchdog must retry the failed unkey");

        // A new transmission keys while that retry is in flight. Its TX
        // worker `PttGuard` sets `ptt_active` before it enqueues the key-down.
        c.ptt_active.store(true, Ordering::Release);
        assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
        tokio::time::sleep(Duration::from_millis(300)).await;
        rig.release_off.notify_one();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            inner.get_ptt(Vfo::Current).await.unwrap(),
            PttState::On,
            "a stale watchdog retry must not unkey the superseding transmission"
        );
        assert!(
            c.ptt_active.load(Ordering::Acquire),
            "a retry of a failed unkey must not clear the next transmission's ptt_active"
        );

        let _ = ptt(c, false);
        c.shutdown_signal.store(true, Ordering::Release);
    }

    #[tokio::test]
    async fn failed_ptt_off_without_recorded_key_down_does_not_latch() {
        let s = start().await;
        let c = &s.coordinator;
        s.rig.disconnect().await.unwrap();
        assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !unconfirmed(c),
            "with no key-down recorded there is no evidence the rig is keyed"
        );
        c.shutdown_signal.store(true, Ordering::Release);
    }

    #[tokio::test]
    async fn confirmed_ptt_off_clears_watchdog() {
        let s = start().await;
        let c = &s.coordinator;
        assert_eq!(ptt(c, true), SendIfOutcome::Enqueued);
        assert!(rig_reports(&s.rig, PttState::On, Duration::from_secs(3)).await);
        assert_eq!(ptt(c, false), SendIfOutcome::Enqueued);
        assert!(rig_reports(&s.rig, PttState::Off, Duration::from_secs(3)).await);
        assert!(!unconfirmed(c));

        // Key the rig behind the command loop's back. A watchdog timer left
        // armed by the confirmed unkey would force it off at 14 s from the
        // first key-down. Real time: the tracker is a `std::time::Instant`.
        s.rig.set_ptt(Vfo::Current, PttState::On).await.unwrap();
        tokio::time::sleep(Duration::from_secs(16)).await;
        assert_eq!(
            s.rig.get_ptt(Vfo::Current).await.unwrap(),
            PttState::On,
            "a confirmed PTT-off must clear the watchdog timer"
        );
        assert!(!unconfirmed(c));

        s.rig.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
        c.shutdown_signal.store(true, Ordering::Release);
    }
}

#[cfg(all(test, unix))]
mod rigctld_stderr_tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl Write for LogBuffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl LogBuffer {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
        fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
            let writer = self.clone();
            tracing_subscriber::fmt()
                .with_ansi(false)
                .without_time()
                .with_target(true)
                .with_writer(move || writer.clone())
                .finish()
        }
    }

    fn capture(script: &str) -> String {
        let output = LogBuffer::default();
        let _subscriber = tracing::subscriber::set_default(output.subscriber());
        let mut child = Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drain_child_stderr_to_warn(child.stderr.take().unwrap());
        assert!(child.wait().unwrap().success());
        output.text()
    }

    #[test]
    fn stderr_lines_are_logged_at_warn_with_rigctld_prefix() {
        let logs = capture("printf 'first\\r\\n\\nsecond\\n' >&2");
        assert_eq!(logs, " WARN rigctld: first\n WARN rigctld: second\n");
    }

    #[test]
    fn oversized_lines_are_truncated_and_draining_continues() {
        let logs = capture("head -c 65536 /dev/zero | tr '\\000' x >&2; printf '\\nnext\\n' >&2");
        let retained = "x".repeat(RIGCTLD_STDERR_MAX_LINE_BYTES);
        assert_eq!(
            logs,
            format!(" WARN rigctld: {retained} [+57344 bytes]\n WARN rigctld: next\n")
        );
    }

    #[test]
    fn unterminated_final_line_and_invalid_utf8_are_logged() {
        let logs = capture("printf '\\377\\376\\ntail without newline' >&2");
        assert_eq!(
            logs,
            " WARN rigctld: \u{fffd}\u{fffd}\n WARN rigctld: tail without newline\n"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn managed_spawn_pipes_rigctld_stderr_into_the_log() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "PAN332_MANAGED_STDERR_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "coordinator::hamlib::rigctld_stderr_tests::managed_spawn_pipes_rigctld_stderr_into_the_log", "--nocapture"])
                .env(CHILD, "1")
                .output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let output = LogBuffer::default();
        tracing::subscriber::set_global_default(output.subscriber()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("rigctld");
        let pid_file = dir.path().join("pid");
        std::fs::write(&shim, "#!/bin/sh\necho $$ > \"$PAN332_PID_FILE\"\necho 'stdout is discarded'\necho 'open of /dev/ttyUSB0 failed' >&2\nexec sleep 120\n").unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut paths = vec![dir.path().to_path_buf()];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        std::env::set_var("PAN332_PID_FILE", &pid_file);
        std::env::remove_var("PANCETTA_MOCK_RIG");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::env::set_var(
            "RIGCTLD_PORT",
            listener.local_addr().unwrap().port().to_string(),
        );
        std::env::set_var("RIGCTLD_HOST", "127.0.0.1");
        drop(listener);
        let mut config = pancetta_config::Config::default();
        config.rig.interface.enabled = true;
        config.rig.model = "IC-7300".into();
        config.rig.interface.port = "/dev/ttyUSB0".into();
        let mut coordinator = super::super::ApplicationCoordinator::new(
            config,
            None,
            true,
            true,
            None,
            None,
            None,
            1500.0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Vec::new(),
            dir.path().join("config.toml"),
            true,
            None,
        )
        .await
        .unwrap();
        coordinator.start_hamlib_component().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !output
                .text()
                .contains("WARN rigctld: open of /dev/ttyUSB0 failed")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(!output.text().contains("stdout is discarded"));
        let pid: i32 = std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        drop(coordinator);
        tokio::time::timeout(Duration::from_secs(5), async {
            // SAFETY: signal 0 only probes whether this shim PID still exists.
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[cfg(test)]
#[path = "hamlib/tests/key_down_confirmation_tests.rs"]
mod key_down_confirmation_tests;
#[cfg(test)]
#[path = "hamlib/tests/mode_dial_tests.rs"]
mod mode_dial_tests;

#[cfg(test)]
#[path = "hamlib/tests/manual_ptt_level_tests.rs"]
mod manual_ptt_level_tests;

#[cfg(test)]
#[path = "hamlib/tests/watchdog_unkey_gate_tests.rs"]
mod watchdog_unkey_gate_tests;

#[cfg(test)]
#[path = "hamlib/tests/suspend_watchdog_tests.rs"]
mod suspend_watchdog_tests;

#[cfg(test)]
#[path = "hamlib/tests/queued_key_down_clear_tests.rs"]
mod queued_key_down_clear_tests;
