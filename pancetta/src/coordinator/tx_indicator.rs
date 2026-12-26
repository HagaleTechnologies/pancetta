//! PAN-635: the title-bar ` TX ` badge (and the `--plain` "transmit
//! started/ended" lines) follows whether the rig is keyed.
//!
//! The TX worker's `TxStatus` edges, and the manual PTT toggle's own edge,
//! stay the fast path: [`TxIndicator::forward_edge`] passes each one to the
//! TUI unchanged. Those edges are best-effort bus sends, so the relay's 2 s
//! health tick also calls [`TxIndicator::publish_tick`], which reads the
//! keyed level ([`super::spot_call::keyed_level`]) and sends it when it
//! differs from what the TUI was last told. A lost "started" edge lights the
//! badge, and a lost "stopped" edge clears it, within one refresh. A manual
//! key-down that sent no worker edge lights it the same way.
//!
//! The grace: the level lags a PTT-off enqueue by the Hamlib round trip
//! (bit 1 of `gain_tx_gate` clears only once the rig acknowledges), and the
//! worker sends its stop edge right after that enqueue. A tick in between
//! would relight the badge for one refresh. So the tick leaves an edge
//! younger than [`TX_EDGE_GRACE`] alone. The grace is below the 2 s tick
//! period, so a tick it skips is always followed by one it does not, and an
//! unkey the rig never acknowledges relights the badge at that next tick.

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pancetta_tui::tui_runner::TuiMessage;

/// How long the tick defers to an edge before it reconciles against the
/// level. Below the relay's 2 s health period, so a skipped tick is always
/// followed by one that reconciles.
pub(crate) const TX_EDGE_GRACE: Duration = Duration::from_millis(1500);

/// The TUI's view of "keyed": the last value sent, the time of the last
/// edge, and the two atomics that define the level.
pub(crate) struct TxIndicator {
    ptt_active: Arc<AtomicBool>,
    gain_tx_gate: Arc<AtomicU64>,
    /// The last value sent to the TUI. `None` until the first send, so the
    /// first tick always publishes the level.
    told: Option<bool>,
    /// When the last edge was forwarded.
    edge_at: Option<Instant>,
}

impl TxIndicator {
    pub(crate) fn new(ptt_active: Arc<AtomicBool>, gain_tx_gate: Arc<AtomicU64>) -> Self {
        Self {
            ptt_active,
            gain_tx_gate,
            told: None,
            edge_at: None,
        }
    }

    /// Forwards one `TxStatus` edge (from the TX worker or the manual
    /// toggle) unchanged, and records it as what the TUI was told.
    pub(crate) fn forward_edge(
        &mut self,
        out: &crossbeam_channel::Sender<TuiMessage>,
        active: bool,
        now: Instant,
    ) {
        self.told = Some(active);
        self.edge_at = Some(now);
        let _ = out.send(TuiMessage::TxStatus { active });
    }

    /// The level to publish, if the TUI must be corrected: `None` when the
    /// level equals what it was last told, or while the last edge is younger
    /// than [`TX_EDGE_GRACE`].
    pub(crate) fn reconcile(&mut self, now: Instant) -> Option<bool> {
        let level = super::spot_call::keyed_level(&self.ptt_active, &self.gain_tx_gate);
        if self.told == Some(level) {
            return None;
        }
        if let Some(edge_at) = self.edge_at {
            if now.saturating_duration_since(edge_at) < TX_EDGE_GRACE {
                return None;
            }
        }
        self.told = Some(level);
        Some(level)
    }

    /// The health tick's reconcile: sends `TxStatus` with the level when
    /// [`Self::reconcile`] says the TUI is wrong.
    pub(crate) fn publish_tick(
        &mut self,
        out: &crossbeam_channel::Sender<TuiMessage>,
        now: Instant,
    ) {
        if let Some(active) = self.reconcile(now) {
            let _ = out.send(TuiMessage::TxStatus { active });
        }
    }
}

#[cfg(test)]
#[path = "tx_indicator/tests/tx_indicator_tests.rs"]
mod tx_indicator_tests;
