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
use std::time::Duration;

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
}

impl ModeDialState {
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
        switch()?;
        *generation = Some(state.advance());
        Ok(())
    }
}

/// Ask the Hamlib CAT owner to retune after an accepted FT8/FT4 switch.
/// Local-only: never relayed to the remote gateway. `generation` is `None`
/// for a refused switch, which sends nothing; FT2 has no standard dial.
pub(crate) async fn request_retune(
    bus: &crate::message_bus::MessageBus,
    from: OperatingMode,
    to: OperatingMode,
    generation: Option<u64>,
) {
    use crate::message_bus::{ComponentId, ComponentMessage, MessageType, RigControlMessage};
    let Some(generation) = generation else {
        return;
    };
    if other_mode(from) != Some(to) {
        return;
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
    if let Err(e) = bus.send_message(msg).await {
        tracing::warn!(
            target: "rig",
            "Could not ask the rig to retune for {}: {e}",
            super::mode_str(to)
        );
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
        self.0
            .set_frequency(pancetta_hamlib::Vfo::Current, hz)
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

/// What a retune request did. Only `Retuned` changed the rig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetuneOutcome {
    /// A newer mode switch superseded the request, or the mode changed again.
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
/// and has checked `keyed` there; `still_current` re-reads the generation and
/// active mode, `blocked` re-checks shutdown, active QSOs, split and pending
/// operator frequency commands. The write is issued at most once and never
/// enters the pending-frequency replay slots. `on_written` runs right after an
/// acknowledged write, before the readback, so the caller can publish the new
/// dial and release the PTT gate.
pub(crate) async fn execute_retune(
    port: &(dyn DialPort + '_),
    request: RetuneRequest,
    still_current: impl Fn() -> bool,
    keyed: impl Fn() -> bool,
    blocked: impl Fn() -> bool,
    on_written: impl FnOnce(u64),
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
    let Some(target_hz) = retune_target(dial_hz, request.from, request.to) else {
        return RetuneOutcome::NotStandard { dial_hz };
    };
    // The read awaited CAT; recheck before the one write.
    if !still_current() {
        return RetuneOutcome::Stale;
    }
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
    on_written(target_hz);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(FREQ_COMMAND_SETTLE_MS);
    loop {
        if let Ok(readback) = port.read_dial().await {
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
