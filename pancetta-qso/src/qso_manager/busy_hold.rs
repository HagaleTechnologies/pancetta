//! PAN-572: hold a manual call's repeats while the DX works someone else.
//!
//! The QSO engine watches every live decode (before third-party frames are
//! dropped by `find_qsos_for_message`) and keeps a small book of which
//! stations are in a report exchange with another station ("busy") and
//! which just closed one or called CQ ("free"). `rearm_manual_calls_at`
//! skips the repeat call of a qualifying manual call while its DX reads
//! busy in that book. The skip sits before any bookkeeping, so a held pass
//! spends nothing: it never raises the call count, never moves the
//! watchdog, and the release falls through to the unchanged arming path.
//!
//! The participant rule is the shared one
//! ([`crate::autonomous::third_party_exchange_callsigns`], built on
//! [`pancetta_core::ft8_tokens::is_exchange_payload`]); the direction comes
//! from [`pancetta_core::ft8_tokens::is_closing_payload`], so a DX sending
//! RR73, RRR, 73 or RR frees itself while a report keeps both parties busy.

use super::{CallInitiation, MessageType, QsoId, QsoProgress, QsoState};
use pancetta_core::time::SignedDurationExt as _;
use pancetta_core::time::UtcTimestamp;
use std::collections::{HashMap, HashSet};

/// How long one busy decode keeps a DX busy with no newer evidence
/// (seconds). Equal to the autonomous operator's `dx_busy_window_secs`
/// default (pinned by a test), so a missed RR73 never blocks a call for
/// longer than the other busy detectors would.
pub(crate) const BUSY_HOLD_WINDOW_SECS: i64 = 90;

/// What one decode says about one station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DxActivity {
    /// In a report exchange with someone other than us.
    Busy,
    /// Just closed an exchange (RR73, RRR, 73, RR) or called CQ.
    Free,
}

/// Classify a decode for the busy hold: which stations it shows busy or
/// free. Everything not listed is neutral.
///
/// - A `MessageType::Cq` from anyone but us marks the CQer free.
/// - A three-token third-party exchange (the shared
///   `third_party_exchange_callsigns` rule) with a closing payload marks
///   only its sender (the second token) free.
/// - Any other third-party exchange (a report) marks every party busy.
pub(crate) fn classify_for_busy_hold(
    message: &MessageType,
    raw_text: &str,
    our_callsign: &str,
) -> Vec<(String, DxActivity)> {
    if let MessageType::Cq { callsign, .. } = message {
        if callsign.is_empty() || pancetta_core::callsign::callsigns_match(callsign, our_callsign) {
            return Vec::new();
        }
        return vec![(callsign.to_uppercase(), DxActivity::Free)];
    }
    let parties = crate::autonomous::third_party_exchange_callsigns(raw_text, our_callsign);
    if parties.is_empty() {
        return Vec::new();
    }
    let tokens: Vec<&str> = raw_text.split_whitespace().collect();
    let (Some(from), Some(payload)) = (tokens.get(1), tokens.get(2)) else {
        return Vec::new();
    };
    if pancetta_core::ft8_tokens::is_closing_payload(payload) {
        let from = from.to_uppercase();
        return parties
            .into_iter()
            .filter(|call| *call == from)
            .map(|call| (call, DxActivity::Free))
            .collect();
    }
    parties
        .into_iter()
        .map(|call| (call, DxActivity::Busy))
        .collect()
}

/// The newest busy and free evidence for one station on one band.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DxActivityMark {
    pub(crate) band: String,
    pub(crate) last_busy_at: Option<UtcTimestamp>,
    pub(crate) last_free_at: Option<UtcTimestamp>,
}

impl DxActivityMark {
    fn newest(&self) -> Option<UtcTimestamp> {
        self.last_busy_at.max(self.last_free_at)
    }
}

/// The busy-hold book: DX activity marks plus the QSOs currently held.
///
/// Shared through `QsoManager::busy_hold`. Lock order: `qsos`, then
/// `keep_call_ledger`, then this; never held across an await and never held
/// while acquiring the ledger.
#[derive(Debug, Default)]
pub(crate) struct BusyHoldState {
    pub(crate) marks: HashMap<String, DxActivityMark>,
    pub(crate) held: HashSet<QsoId>,
}

fn window_millis() -> i64 {
    BUSY_HOLD_WINDOW_SECS * 1000
}

impl BusyHoldState {
    /// Record one decode's evidence about `call` on `band` at `at`. A mark
    /// from another band is replaced, then old marks are pruned.
    pub(crate) fn record(
        &mut self,
        call: &str,
        band: &str,
        activity: DxActivity,
        at: UtcTimestamp,
    ) {
        let key = call.to_uppercase();
        let mark = self.marks.entry(key).or_insert_with(|| DxActivityMark {
            band: band.to_string(),
            last_busy_at: None,
            last_free_at: None,
        });
        if mark.band != band {
            *mark = DxActivityMark {
                band: band.to_string(),
                last_busy_at: None,
                last_free_at: None,
            };
        }
        let slot = match activity {
            DxActivity::Busy => &mut mark.last_busy_at,
            DxActivity::Free => &mut mark.last_free_at,
        };
        *slot = (*slot).max(Some(at));
        self.prune(at);
    }

    /// Drop every mark whose newest evidence is a full window old.
    pub(crate) fn prune(&mut self, now: UtcTimestamp) {
        self.marks.retain(|_, mark| {
            mark.newest()
                .is_some_and(|t| (now - t).as_millis_i64() < window_millis())
        });
    }

    /// Is `target` busy on `band` at `now`? Busy when its newest busy mark
    /// is inside the window and no strictly newer free mark exists; a
    /// same-instant tie holds. Compound forms (`ZL1ABC/P`) match their base
    /// call through `callsigns_match`.
    pub(crate) fn is_busy(&self, target: &str, band: &str, now: UtcTimestamp) -> bool {
        let mut newest_busy: Option<UtcTimestamp> = None;
        let mut newest_free: Option<UtcTimestamp> = None;
        for (call, mark) in &self.marks {
            if mark.band != band || !pancetta_core::callsign::callsigns_match(call, target) {
                continue;
            }
            newest_busy = newest_busy.max(mark.last_busy_at);
            newest_free = newest_free.max(mark.last_free_at);
        }
        let Some(busy_at) = newest_busy else {
            return false;
        };
        if (now - busy_at).as_millis_i64() >= window_millis() {
            return false;
        }
        !newest_free.is_some_and(|free_at| free_at > busy_at)
    }

    /// Forget every mark matching `target` (an operator press overrides the
    /// evidence for that DX).
    pub(crate) fn forget(&mut self, target: &str) {
        self.marks
            .retain(|call, _| !pancetta_core::callsign::callsigns_match(call, target));
    }
}

/// Does the busy hold apply to this QSO at all? Only a manual call still
/// waiting for the DX's first answer (`RespondingToCq`), and never a Hound
/// call (a Fox is always busy) or a Fox-role stream. Auto calls already skip
/// busy DX when they are picked.
pub(crate) fn busy_hold_applies(progress: &QsoProgress) -> bool {
    progress.metadata.initiated_by == CallInitiation::Manual
        && matches!(progress.state, QsoState::RespondingToCq { .. })
        && !progress.metadata.hound
        && !progress.metadata.fox
}

/// The DX a qualifying QSO is calling, if any.
pub(crate) fn busy_hold_target(progress: &QsoProgress) -> Option<&str> {
    match &progress.state {
        QsoState::RespondingToCq {
            target_callsign, ..
        } => Some(target_callsign.as_str()),
        _ => None,
    }
}
