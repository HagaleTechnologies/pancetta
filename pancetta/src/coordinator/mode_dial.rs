//! PAN-532: keep the rig dial on the active mode's standard frequency.
//!
//! An FT4/FT8 switch retunes the receive dial only when a fresh CAT read shows
//! it on the outgoing mode's standard entry for that band (the band-plan entry
//! the band keys use, within `same_dial`'s 10 Hz). A dial on neither entry is
//! hand-tuned and stays put. At startup a dial on the other mode's entry only
//! warns; nothing is sent to the rig.

use pancetta_config::OperatingMode;
use pancetta_core::types::band::{same_dial, FREQ_COMMAND_SETTLE_MS};
use pancetta_core::Band;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Station-wide mode-dial state, shared by the TUI relay (which advances the
/// switch generation) and the Hamlib component (which owns CAT). It lives on
/// the message bus, so it survives Hamlib restarts.
#[derive(Debug, Default)]
pub(crate) struct ModeDialState {
    /// Advanced by every successful operating-mode switch, FT2 included. A
    /// retune request carrying an older value is stale and never writes.
    generation: AtomicU64,
    /// Set once the startup check has run on a real, nonzero dial read, or
    /// once an operator mode switch has superseded it.
    startup_done: AtomicBool,
    /// Set by the Hamlib component when it drives real CAT (not mock or
    /// replay). Without it a mode switch has no retune to request or report.
    real_cat: AtomicBool,
    /// Advanced right before a retune's write and again when its confirmed
    /// dial is published. A Hamlib poll whose read began under an older value
    /// may hold the pre-retune dial and must not publish it.
    dial_epoch: AtomicU64,
    /// Serializes poll admission and mode switches with confirmed publication.
    dial_publication: Mutex<()>,
<<<<<<< HEAD
    /// PAN-545: held by a poll from its check through its readback sends,
    /// and by a retune around its confirmed publication. An accepted older
    /// sample therefore reaches the bus before the confirmation is published.
    /// Taken before `dial_publication`, never while holding it.
    dial_delivery: tokio::sync::Mutex<()>,
=======
    /// Only a QSY still awaiting enqueue may inherit a skipped CAT readback.
    pending_qsy: std::sync::Mutex<Option<PendingQsy>>,
}

#[derive(Debug, Clone, Copy)]
struct PendingQsy {
    stamp: (u64, Instant),
    confirmed_dial: Option<u64>,
>>>>>>> dd8ab6d1ec40c8113d089e00c8e85f486c4aec44
}

impl ModeDialState {
    /// Claim a speculative dial and its command stamp in one anchor critical section.
    pub(crate) fn begin_qsy(
        &self,
        anchor: &std::sync::Mutex<Option<(u64, Instant)>>,
        dial: &AtomicU64,
        frequency: u64,
    ) -> Option<(u64, Option<(u64, Instant)>, (u64, Instant))> {
        let mut anchor = anchor.lock().ok()?;
        let mut pending = self.pending_qsy.lock().ok()?;
        let old = dial.load(Ordering::Relaxed);
        let stamp = (frequency, Instant::now());
        dial.store(frequency, Ordering::Relaxed);
        let previous = anchor.replace(stamp);
        *pending = Some(PendingQsy {
            stamp,
            confirmed_dial: None,
        });
        Some((old, previous, stamp))
    }

    /// Called under the command anchor after a real CAT readback was blocked
    /// by this pending QSY. A delivered QSY will discard the confirmation.
    pub(crate) fn defer_confirmed_dial(&self, stamp: (u64, Instant), hz: u64) {
        if let Ok(mut pending) = self.pending_qsy.lock() {
            if let Some(entry) = pending.as_mut().filter(|entry| entry.stamp == stamp) {
                entry.confirmed_dial = Some(hz);
            }
        }
    }

    /// Settle only this QSY. A later command or a poll publication wins over
    /// rollback; the confirmed readback replaces only our speculative dial.
    pub(crate) fn settle_qsy(
        &self,
        anchor: &std::sync::Mutex<Option<(u64, Instant)>>,
        dial: &AtomicU64,
        stamp: (u64, Instant),
        previous: Option<(u64, Instant)>,
        captured: u64,
        restore: bool,
    ) {
        let Ok(mut anchor) = anchor.lock() else {
            return;
        };
        let confirmed = self.pending_qsy.lock().ok().and_then(|mut pending| {
            if pending.as_ref().is_some_and(|entry| entry.stamp == stamp) {
                pending.take().and_then(|entry| entry.confirmed_dial)
            } else {
                None
            }
        });
        if restore && *anchor == Some(stamp) {
            *anchor = previous;
            let _ = dial.compare_exchange(
                stamp.0,
                confirmed.unwrap_or(captured),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// Record a successful mode switch and return its generation.
    pub(crate) fn advance(&self) -> u64 {
        // An operator switch before the first real read supersedes the
        // startup check: the operator already chose the mode for this dial.
        self.startup_done.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// The generation of the most recent successful mode switch.
    pub(crate) fn current(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Record whether the Hamlib component drives real CAT.
    pub(crate) fn set_real_cat(&self, real: bool) {
        self.real_cat.store(real, Ordering::Release);
    }

    /// Whether a mode switch should ask the CAT owner to retune.
    pub(crate) fn real_cat(&self) -> bool {
        self.real_cat.load(Ordering::Acquire)
    }

    /// The dial-publication fence a poll reads before its frequency read.
    pub(crate) fn dial_epoch(&self) -> u64 {
        self.dial_epoch.load(Ordering::Acquire)
    }

    /// Fence out polls that began before a retune write or publication.
    pub(crate) fn bump_dial_epoch(&self) {
        let _guard = self.dial_publication.lock().unwrap();
        self.dial_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Publish a CAT sample only if no retune invalidated its read. The epoch
    /// check, `admitted` and the store run under the lock confirmed
    /// publication and mode switches take. Returns whether it published.
    pub(crate) fn publish_poll_dial(
        &self,
        epoch: u64,
        hz: u64,
        frequency: &AtomicU64,
        admitted: impl FnOnce(),
    ) -> bool {
        let _guard = self.dial_publication.lock().unwrap();
        if self.dial_epoch.load(Ordering::Acquire) != epoch {
            return false;
        }
        admitted();
        frequency.store(hz, Ordering::Relaxed);
        true
    }

    /// PAN-545: orders a poll's readback sends before a later confirmed
    /// publication. Never held across CAT I/O or the PTT gate.
    pub(crate) async fn dial_delivery(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.dial_delivery.lock().await
    }

    /// Advance the epoch and run `publish`, the confirmed retune's store
    /// decision, under the lock poll stores take. Returns what `publish`
    /// returned.
    pub(crate) fn publish_confirmed_dial(&self, publish: impl FnOnce() -> bool) -> bool {
        let _guard = self.dial_publication.lock().unwrap();
        self.dial_epoch.fetch_add(1, Ordering::AcqRel);
        publish()
    }

    /// Claim the one startup check. `true` exactly once per station.
    fn claim_startup(&self) -> bool {
        !self.startup_done.swap(true, Ordering::AcqRel)
    }
}

/// Wrap the serialized mode switch so a success advances the switch
/// generation and records it in `generation`; a refusal records nothing.
pub(crate) fn advancing<'a, E>(
    state: &'a ModeDialState,
    generation: &'a mut Option<u64>,
    switch: impl FnOnce() -> Result<(), E> + 'a,
) -> impl FnOnce() -> Result<(), E> + 'a {
    move || {
        let _guard = state.dial_publication.lock().unwrap();
        switch()?;
        *generation = Some(state.advance());
        Ok(())
    }
}

/// Ask the Hamlib CAT owner to retune after an accepted FT8/FT4 switch.
/// Local-only: never relayed to the remote gateway. `generation` is `None`
/// for a refused switch, which sends nothing; FT2 has no standard dial, and a
/// station without real CAT has nothing to retune. Returns the operator
/// warning when the request could not be delivered (no Hamlib route, a full
/// channel, an expired message): the rig was not retuned.
pub(crate) async fn request_retune(
    bus: &crate::message_bus::MessageBus,
    from: OperatingMode,
    to: OperatingMode,
    generation: Option<u64>,
) -> Option<String> {
    use crate::message_bus::{ComponentId, ComponentMessage, MessageType, RigControlMessage};
    let generation = generation?;
    if other_mode(from) != Some(to) || !bus.mode_dial.real_cat() {
        return None;
    }
    let msg = ComponentMessage::new(
        ComponentId::Tui,
        ComponentId::Hamlib,
        MessageType::RigControl(RigControlMessage::RetuneForMode {
            from,
            to,
            generation,
        }),
        std::time::Instant::now(),
    );
    match bus.send_message_checked(msg).await {
        Ok(true) => None,
        Ok(false) => {
            tracing::warn!(
                target: "rig",
                "Mode retune request for {} was not delivered to Hamlib",
                super::mode_str(to)
            );
            RetuneOutcome::ReadFailed.warning(to)
        }
        Err(e) => {
            tracing::warn!(
                target: "rig",
                "Could not ask the rig to retune for {}: {e}",
                super::mode_str(to)
            );
            RetuneOutcome::ReadFailed.warning(to)
        }
    }
}

/// The standard dial (Hz) for `mode` on `band`, from the same band-plan table
/// the band keys use. FT2 has no standard dial; it never inherits FT8's.
pub(crate) fn standard_dial(mode: OperatingMode, band: Band) -> Option<u64> {
    let dial = match mode {
        OperatingMode::Ft8 => band.dial_for(false),
        OperatingMode::Ft4 => band.dial_for(true),
        OperatingMode::Ft2 => None,
    }?;
    (dial != 0).then_some(dial)
}

/// The band and the `(from, to)` standard dials when `dial_hz` sits on
/// `from`'s standard dial and the band has a distinct entry for `to`.
fn paired_dials(dial_hz: u64, from: OperatingMode, to: OperatingMode) -> Option<(Band, u64, u64)> {
    if from == to {
        return None;
    }
    let band = Band::from_frequency(dial_hz)?;
    let from_dial = standard_dial(from, band)?;
    let to_dial = standard_dial(to, band)?;
    // Overlapping entries would make the dial ambiguous.
    if same_dial(from_dial, to_dial) {
        return None;
    }
    same_dial(dial_hz, from_dial).then_some((band, from_dial, to_dial))
}

/// The dial a `from` → `to` switch moves a rig at `dial_hz` to, if any.
/// `None` for unknown or out-of-band dials, hand-tuned dials, a dial already
/// on `to`'s entry, bands lacking either entry, and any FT2 side.
pub(crate) fn retune_target(dial_hz: u64, from: OperatingMode, to: OperatingMode) -> Option<u64> {
    paired_dials(dial_hz, from, to).map(|(_, _, to_dial)| to_dial)
}

/// The other paired mode for a startup check, if `active` has one.
fn other_mode(active: OperatingMode) -> Option<OperatingMode> {
    match active {
        OperatingMode::Ft8 => Some(OperatingMode::Ft4),
        OperatingMode::Ft4 => Some(OperatingMode::Ft8),
        OperatingMode::Ft2 => None,
    }
}

/// Format integer Hz as MHz with at least three decimals, keeping meaningful
/// extra digits (7,047,500 Hz is `7.0475`).
pub(crate) fn format_mhz(hz: u64) -> String {
    let whole = hz / 1_000_000;
    let frac = format!("{:06}", hz % 1_000_000);
    let trimmed = frac.trim_end_matches('0');
    let digits = if trimmed.len() < 3 {
        &frac[..3]
    } else {
        trimmed
    };
    format!("{whole}.{digits}")
}

/// Startup warning text when the dial sits on the other mode's standard
/// dial, e.g. `FT4 dial 14.080 MHz. FT8 uses 14.074 MHz on 20m.`
pub(crate) fn startup_mismatch(dial_hz: u64, active: OperatingMode) -> Option<String> {
    let other = other_mode(active)?;
    let (band, _, active_dial) = paired_dials(dial_hz, other, active)?;
    Some(format!(
        "{} dial {} MHz. {} uses {} MHz on {}.",
        super::mode_str(other),
        format_mhz(dial_hz),
        super::mode_str(active),
        format_mhz(active_dial),
        band.name()
    ))
}

/// Run the startup check on a real, successful, nonzero dial read. Returns the
/// warning the first time it applies; later reads, zero reads and a check an
/// operator mode switch superseded return `None`.
pub(crate) fn startup_check(
    state: &ModeDialState,
    dial_hz: u64,
    active: OperatingMode,
) -> Option<String> {
    if dial_hz == 0 || !state.claim_startup() {
        return None;
    }
    startup_mismatch(dial_hz, active)
}

/// The CAT side of a retune, so the executor can be tested without a rig.
#[async_trait::async_trait]
pub(crate) trait DialPort: Send + Sync {
    async fn read_dial(&self) -> anyhow::Result<u64>;
    async fn write_dial(&self, hz: u64) -> anyhow::Result<()>;
}

/// The receive dial (`Vfo::Current`) of a real rig. Split is left alone.
pub(crate) struct RigDialPort<'a>(pub &'a dyn pancetta_hamlib::RigControl);

#[async_trait::async_trait]
impl DialPort for RigDialPort<'_> {
    async fn read_dial(&self) -> anyhow::Result<u64> {
        self.0.get_frequency(pancetta_hamlib::Vfo::Current).await
    }
    async fn write_dial(&self, hz: u64) -> anyhow::Result<()> {
        // One write on the wire: a rejected `F` is never retried (PAN-532).
        self.0
            .set_frequency_once(pancetta_hamlib::Vfo::Current, hz)
            .await
    }
}

/// One FT8/FT4 retune request, as the Hamlib loop receives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetuneRequest {
    pub from: OperatingMode,
    pub to: OperatingMode,
    pub generation: u64,
}

/// What a retune request did. Only `Retuned`, and a `Stale` superseded
/// during its readback, changed the rig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetuneOutcome {
    /// A newer mode switch superseded the request, or the mode changed again,
    /// or an operator or autonomous dial command superseded it (also after
    /// its write, when that newer command owns the dial).
    Stale,
    /// The rig was keyed, or the PTT gate stayed busy; nothing was written.
    Keyed,
    /// Shutdown, an active QSO, split or a pending operator frequency
    /// command stopped the write.
    Blocked,
    /// The dial is not on the outgoing mode's standard entry (hand-tuned,
    /// already correct, out of band, or no paired entry).
    NotStandard { dial_hz: u64 },
    /// The dial read before the write failed.
    ReadFailed,
    /// The rig rejected the write.
    WriteFailed { target_hz: u64 },
    /// The rig acknowledged the write but its readback never reached the
    /// target within the settle interval.
    Unconfirmed { target_hz: u64 },
    /// The rig confirmed the new dial.
    Retuned { from_hz: u64, to_hz: u64 },
}

impl RetuneOutcome {
    /// Operator-facing warning for an outcome that leaves the dial unconfirmed.
    pub(crate) fn warning(&self, to: OperatingMode) -> Option<String> {
        let mode = super::mode_str(to);
        match self {
            RetuneOutcome::Keyed => {
                Some(format!("Rig is transmitting. Check the dial for {mode}."))
            }
            RetuneOutcome::ReadFailed
            | RetuneOutcome::WriteFailed { .. }
            | RetuneOutcome::Unconfirmed { .. } => Some(format!(
                "Could not retune the rig for {mode}. Check the dial."
            )),
            _ => None,
        }
    }
}

/// Interval between readback checks after the write.
const READBACK_POLL: Duration = Duration::from_millis(100);

/// Execute one retune request at the CAT owner. The caller holds the PTT gate
/// and has checked `keyed` there; `still_current` re-reads the generation,
/// the active mode and whether a newer operator dial command superseded the
/// request; `blocked` re-checks shutdown, active QSOs, split and pending
/// operator frequency commands. The write is issued at most once and never
/// enters the pending-frequency replay slots. `after_write` runs right after
/// an acknowledged write so the caller can release the PTT gate; it publishes
/// nothing. A readback that completes after the settle deadline never
/// confirms, even when it matches. Each readback is bounded by the settle
/// deadline (`FREQ_COMMAND_SETTLE_MS`). A read still in flight there is
/// cancelled, which drops the CAT socket the same way the client's own
/// command timeout does, so the next CAT command redials.
pub(crate) async fn execute_retune(
    port: &(dyn DialPort + '_),
    request: RetuneRequest,
    still_current: impl Fn() -> bool,
    keyed: impl Fn() -> bool,
    blocked: impl Fn() -> bool,
    after_write: impl FnOnce(u64),
) -> RetuneOutcome {
    if !still_current() {
        return RetuneOutcome::Stale;
    }
    if keyed() {
        return RetuneOutcome::Keyed;
    }
    if blocked() {
        return RetuneOutcome::Blocked;
    }
    let dial_hz = match port.read_dial().await {
        Ok(hz) => hz,
        Err(e) => {
            tracing::warn!(target: "rig", "Mode retune: dial read failed: {e}");
            return RetuneOutcome::ReadFailed;
        }
    };
    // The read awaited CAT; a newer switch or operator QSY may have arrived.
    if !still_current() {
        return RetuneOutcome::Stale;
    }
    let Some(target_hz) = retune_target(dial_hz, request.from, request.to) else {
        return RetuneOutcome::NotStandard { dial_hz };
    };
    if keyed() {
        return RetuneOutcome::Keyed;
    }
    if blocked() {
        return RetuneOutcome::Blocked;
    }
    if let Err(e) = port.write_dial(target_hz).await {
        tracing::warn!(target: "rig", "Mode retune: dial write to {target_hz} Hz failed: {e}");
        return RetuneOutcome::WriteFailed { target_hz };
    }
    after_write(target_hz);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(FREQ_COMMAND_SETTLE_MS);
    loop {
        let readback = match tokio::time::timeout_at(deadline, port.read_dial()).await {
            Ok(readback) => readback,
            Err(_elapsed) => return RetuneOutcome::Unconfirmed { target_hz },
        };
        if tokio::time::Instant::now() > deadline {
            return RetuneOutcome::Unconfirmed { target_hz };
        }
        if let Ok(readback) = readback {
            if same_dial(readback, target_hz) {
                return RetuneOutcome::Retuned {
                    from_hz: dial_hz,
                    to_hz: readback,
                };
            }
        }
        if tokio::time::Instant::now() + READBACK_POLL >= deadline {
            return RetuneOutcome::Unconfirmed { target_hz };
        }
        tokio::time::sleep(READBACK_POLL).await;
    }
}

#[cfg(test)]
#[path = "tests/mode_dial_tests.rs"]
mod mode_dial_tests;
