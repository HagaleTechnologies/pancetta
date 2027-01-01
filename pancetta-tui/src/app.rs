use anyhow::Result;
use crossterm::event::MouseEvent;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::config::Config;
use crate::theme::Theme;
use pancetta_qso::priority::PriorityFactors;

/// PAN-571: `App::apply_message`, the coordinator-message handler shared by
/// the full-screen TUI and the plain front end.
mod apply_message;

/// PAN-291: a TX meter reading counts as live this many seconds after it
/// arrives. Readings arrive every 500 ms while keyed.
pub const TX_METER_LIVE_SECS: i64 = 2;

/// Bounds for a real, in-band FT8 audio-offset decode — used to guard against
/// genuinely out-of-range decoder output (split-VFO artifacts, reference
/// markers), NOT to bound where we choose to transmit (that's a separate,
/// narrower concern already handled downstream by the coordinator's TX
/// de-conflict logic). Matches the audio passband bound already established
/// elsewhere in this project (`pancetta-config`'s `hound.rs` validation
/// range) — NOT the previous (200, 2500)
/// clamp here, which was narrower than the real passband and silently
/// truncated genuine high-frequency decodes (e.g. a station consistently
/// operating at 2846.9 Hz got truncated to exactly 2500 Hz), corrupting the
/// frequency used to track/match that station's QSO.
pub const AUDIO_PASSBAND_MIN_HZ: u64 = 200;
pub const AUDIO_PASSBAND_MAX_HZ: u64 = 3000;

// Test-only thread-local backing `App::set_test_tui_state_path` /
// `App::tui_state_path`. See those for why this is a thread-local rather
// than a process-global env var. Unset (`None`) means "no state file" in
// test builds — never the real `~/.pancetta/tui_state.json` (PAN-194).
// Never compiled into production builds.
#[cfg(test)]
thread_local! {
    static TEST_TUI_STATE_PATH_OVERRIDE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

// Test-only thread-local backing `App::set_test_session_state_path` /
// `App::session_state_path` (PAN-270) — same shape and reasoning as
// TEST_TUI_STATE_PATH_OVERRIDE above: unset (`None`) means "no session
// file" in test builds, so a first-frame label read falls back to the
// defaults and never touches the operator's real
// `~/.pancetta/session_state.json`. Never compiled into production builds.
#[cfg(test)]
thread_local! {
    static TEST_SESSION_STATE_PATH_OVERRIDE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Terminal color support level, detected at startup
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorCapability {
    /// 256-color (xterm-256color, COLORTERM=256color, etc.)
    TwoFiftySix,
    /// Basic 16-color (most terminals, including SSH defaults)
    Basic,
}

impl ColorCapability {
    pub fn detect() -> Self {
        // COLORTERM=truecolor or 24bit implies 256-color support too
        if let Ok(ct) = std::env::var("COLORTERM") {
            let ct = ct.to_lowercase();
            if ct == "truecolor" || ct == "24bit" || ct == "256color" {
                return Self::TwoFiftySix;
            }
        }
        // Check TERM for 256color suffix
        if let Ok(term) = std::env::var("TERM") {
            if term.contains("256color") {
                return Self::TwoFiftySix;
            }
        }
        Self::Basic
    }
}

/// Adapts a `DxStation`'s already-known fields into a `WorkedStationLookup`
/// so the TUI can score local-decode-fallback and network-only rows through
/// the SAME tiered `PriorityScorer` the coordinator's `tui_relay` uses for
/// live decodes (#164 unification). The TUI has no access to the
/// coordinator's `CachedStationLookup`: failure history comes only from the
/// relay's local rank (PAN-94), and per-band grid history is always `false`
/// here. Network reports and age come from the row's own cqdx spot fields
/// (PAN-227).
struct DxStationLookupAdapter {
    needed: bool,
    atno: bool,
    need_source: pancetta_qso::priority::NeedSource,
    band_needed: bool,
    worked_before: bool,
    /// Session failure history the relay's local rescore found (PAN-94).
    recent_failure: bool,
    rarity_tier: Option<String>,
    is_notable: bool,
    /// Latest cqdx spot's (reporter count, best SNR); `None` unless both are known (PAN-227).
    network_reports: Option<(u32, i32)>,
    /// Latest cqdx spot's last-heard time, unix seconds (PAN-227).
    network_last_seen: Option<i64>,
}

impl pancetta_qso::priority::WorkedStationLookup for DxStationLookupAdapter {
    fn is_duplicate(&self, _callsign: &str, _freq_hz: f64) -> bool {
        self.worked_before
    }
    fn is_recent_failure(&self, _callsign: &str) -> bool {
        self.recent_failure
    }
    fn is_needed_dxcc(&self, _callsign: &str) -> bool {
        self.needed
    }
    fn is_atno(&self, _callsign: &str) -> bool {
        self.atno
    }
    fn need_source(&self, _callsign: &str) -> pancetta_qso::priority::NeedSource {
        self.need_source
    }
    fn is_dxcc_needed_on_band(&self, _callsign: &str, _freq_hz: f64) -> bool {
        self.band_needed
    }
    fn is_needed_grid(&self, _grid: &str) -> bool {
        false
    }
    fn rarity(&self, _callsign: &str) -> f64 {
        rarity_tier_to_f64(self.rarity_tier.as_deref())
    }
    fn is_notable(&self, _callsign: &str) -> bool {
        self.is_notable
    }
    fn network_snr(&self, _callsign: &str) -> Option<(u32, i32)> {
        self.network_reports
    }
    fn network_last_seen(&self, _callsign: &str) -> Option<i64> {
        self.network_last_seen
    }
}

/// Map cqdx's string rarity tier to the `[0,1]` numeric scale
/// `WorkedStationLookup::rarity` expects. `None`/unrecognized -> neutral
/// 0.5, matching the trait's own default.
fn rarity_tier_to_f64(tier: Option<&str>) -> f64 {
    match tier {
        Some("legendary") => 0.98,
        Some("very_rare") => 0.85,
        Some("rare") => 0.65,
        Some("uncommon") => 0.4,
        _ => 0.5,
    }
}

/// View model for decoded messages in the TUI.
/// This is NOT the domain type from pancetta-ft8; it is a display-oriented
/// struct tailored for the UI layer.  If pancetta-ft8 is added as a dependency
/// in the future, add a `From<pancetta_ft8::message::DecodedMessage>` impl
/// instead of duplicating fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecodedMessageView {
    pub timestamp: UtcTimestamp,
    pub frequency: f64,
    pub mode: String,
    pub snr: i32,
    pub delta_time: f32,
    pub delta_freq: f32,
    pub call_sign: Option<String>,
    pub grid_square: Option<String>,
    pub message: String,
    pub distance: Option<f64>,
    pub bearing: Option<f64>,
    /// Which 15-second FT8 slot the message was decoded from.
    /// `None` if the source did not tag the message with slot parity (e.g.
    /// test fixtures or legacy code paths).  Used by the TUI Space-press
    /// handler to tell the QSO layer which parity the remote station is
    /// transmitting on so we can reply on the opposite parity.
    pub slot_parity: Option<pancetta_core::slot::SlotParity>,
    /// `true` if this decode's `to_callsign` matches our station callsign
    /// (case-insensitive, stripping /R or /P suffixes). Computed at the
    /// tui_relay layer where we have access to station config. The Band
    /// Activity panel pins these to the top of the list and styles them
    /// in bold + accent color so the operator can't miss someone calling
    /// them. Defaults to `false` in test fixtures.
    pub is_directed_at_us: bool,
    /// `true` if this station has already been worked **on the current
    /// band**. Computed at the tui_relay layer from the coordinator's
    /// `CachedStationLookup::is_duplicate` — the exact same instance and
    /// method the autonomous priority scorer uses for its duplicate
    /// penalty, so the TUI and the scorer can never disagree. Matching
    /// is uppercase-exact on the full logged callsign (no /P-style
    /// suffix stripping), again because that is what the scorer does.
    /// Defaults to `false` in test fixtures and legacy paths.
    #[serde(default)]
    pub worked_before: bool,
    /// `true` only when the station's cqdx.io needed list has loaded and
    /// names this entity (via the same `CachedStationLookup` the scorer
    /// uses); false when not needed or unknown, including when cqdx is
    /// unconfigured (PAN-93). Test-default false.
    #[serde(default)]
    pub needed: bool,
    /// `true` if the entity is an ATNO (all-time new one — never worked on
    /// any band). A strict subset of `needed`. Test-default false.
    #[serde(default)]
    pub atno: bool,
    /// `true` if this station's DXCC entity has never been worked on THIS
    /// SPECIFIC band before, per the local QSO database — independent of
    /// `needed`/`atno` (which reflect cqdx's needed set for the operator's
    /// currently-tuned band, not necessarily this row's own band). A
    /// local, cqdx-independent signal (2026-07-18, DX Hunter
    /// per-band-needed gap). Test-default false.
    #[serde(default)]
    pub band_needed: bool,
    /// Pre-computed display priority score from the coordinator's real
    /// `PriorityScorer` (continuous f64 mapped to [0, 1000]). Set by the
    /// tui-relay thread which has access to `CachedStationLookup` and the
    /// operator's configured `PriorityWeights`. When `Some`, the TUI uses
    /// this directly instead of the coarse bucket function. `None` in test
    /// fixtures and legacy paths.
    #[serde(default)]
    pub priority_score: Option<u32>,
    /// Inputs from the same scoring call as priority_score (PAN-94).
    #[serde(default)]
    pub priority_factors: Option<PriorityFactors>,
    /// `true` when this row is a frame WE transmitted, not a decoded RX
    /// message (#172). `call_sign` is always `None` for these rows — the
    /// full exchange text is already in `message`. Test-default false.
    #[serde(default)]
    pub is_own_tx: bool,
    /// `true` when this decode came from a same-host WSJT-X over UDP
    /// (PAN-381), not pancetta's receiver. Display only. Test-default false.
    #[serde(default)]
    pub external: bool,
}

/// One entry in the last-10-QSOs history panel (#165).
#[derive(Debug, Clone)]
pub struct QsoHistoryItem {
    pub call_sign: String,
    pub success: bool,
    pub completed_at: UtcTimestamp,
}

/// One in-progress QSO surfaced to the operator. Coordinator-side QSO
/// state machine is the source of truth; this struct is a flattened
/// snapshot pushed to the TUI whenever the state changes (QsoEvent
/// subscription). The banner widget above Band Activity renders all
/// entries compactly so the operator sees who's mid-conversation
/// without leaving the main view.
#[derive(Debug, Clone)]
pub struct ActiveQsoBanner {
    /// Other station's callsign.
    pub their_callsign: String,
    /// Human-readable state ("CqResponse", "Waiting Report", "Sending RR73", etc.).
    pub state: String,
    /// When this QSO started (used to render an elapsed timer).
    pub started_at: UtcTimestamp,
    /// Audio frequency in Hz (`AUDIO_PASSBAND_MIN_HZ`-`AUDIO_PASSBAND_MAX_HZ`
    /// range, where the contra station was heard / where we're transmitting
    /// back).
    pub frequency_hz: f64,
    /// Parity our station transmits in for this QSO. None when unknown.
    pub tx_parity: Option<pancetta_core::slot::SlotParity>,
    /// Raw text of the last message we transmitted in this QSO (Batch 94:
    /// QSO-detail panel TX line).
    pub last_tx_text: Option<String>,
    /// When the last TX message was recorded.
    pub last_tx_at: Option<UtcTimestamp>,
    /// Raw text of the last message we received from the contra station.
    pub last_rx_text: Option<String>,
    /// When the last RX message was recorded.
    pub last_rx_at: Option<UtcTimestamp>,
    /// Measured SNR (dB) of the last message received from them.
    pub snr_rx: Option<i32>,
    /// Signal report we sent them (their signal at our end).
    pub report_sent: Option<i32>,
    /// Signal report we received from them (our signal at their end).
    pub report_received: Option<i32>,
    /// Total messages exchanged (both directions) so far in this QSO.
    pub exchange_count: u32,
    /// Stable id of this QSO (UUID string) — target for abort/re-send.
    pub qso_id: String,
    /// How the QSO was initiated: "Manual" or "Auto".
    pub initiated_by: String,
    /// Display-ladder rung labels, left-to-right. Empty when no ladder.
    pub ladder_labels: Vec<String>,
    /// Per-rung flag: `true` if the rung's message is one WE transmit.
    pub ladder_ours: Vec<bool>,
    /// Index of the current rung in `ladder_labels`.
    pub ladder_index: usize,
    /// Human-readable "now" line (what we're doing this moment).
    pub now_line: String,
    /// Human-readable "next" line (what we expect next).
    pub next_line: String,
    /// Manual keep-calling watchdog: calls transmitted so far. `0` when not
    /// keep-calling. Rendered as "Call N/M" so keep-calling reads as bounded.
    pub call_count: u32,
    /// Manual keep-calling watchdog: the call cap. `0` when not keep-calling.
    pub max_calls: u32,
    /// Manual keep-calling watchdog: when keep-calling stops (elapsed-time
    /// bound). `None` when not keep-calling. Rendered as a live countdown.
    pub watchdog_deadline: Option<UtcTimestamp>,
    /// #41: short summary of what the DX is doing on the band (their latest
    /// decoded frame): "CQ", "→ W1XYZ R-12", "→ us -09". `None` when silent.
    pub dx_last_activity: Option<String>,
    /// `true` when this QSO is using the FT8 DXpedition Hound procedure.
    /// Drives a "HOUND" badge in the QSO-status panel. `false` for all
    /// non-Hound QSOs (additive, no change to existing rendering).
    pub hound: bool,
    /// PAN-142: candidate frequency (Hz) of a pending, not-yet-confirmed
    /// DX-frequency-drift relatch. `Some` while the QSO engine has seen the
    /// DX once at a new frequency but is waiting on a second confirming
    /// sighting before trusting it (see
    /// `ActiveQsoSnapshotItem::pending_freq_drift_hz`).
    pub pending_freq_drift_hz: Option<f64>,
    /// When the pending drift candidate above was first noted.
    pub pending_freq_drift_since: Option<UtcTimestamp>,
}

/// One entry in the cross-parity manual-call queue, pushed to the TUI as
/// part of every `ActiveQsosUpdate` so the operator sees calls that are
/// waiting — not silently dropped — while the active TX window is committed
/// to the opposite parity (#40).
#[derive(Debug, Clone)]
pub struct PendingCallBanner {
    /// DX callsign the operator chose to work.
    pub callsign: String,
    /// The DX's slot parity. We'd transmit on the opposite. `None` is
    /// theoretically possible but in practice always `Some` for queued calls.
    pub dx_parity: Option<pancetta_core::slot::SlotParity>,
    /// Seconds since the call was parked in the queue.
    pub waited_secs: u64,
}

/// Pipeline component health snapshot, forwarded from coordinator
#[derive(Debug, Clone)]
pub struct PipelineHealth {
    /// Audio thread alive and producing samples
    pub audio_alive: bool,
    /// Number of DSP windows sent to decoder
    pub dsp_windows: u64,
    /// Audio RMS of last DSP window (0.0 = silence)
    pub last_rms: f32,
    /// Whether ft8_lib C decoder is compiled (vs stub)
    pub ft8lib_available: bool,
    /// Total messages decoded this session
    pub total_decodes: u64,
    /// Wall-clock time (ms) the most recently completed decode window spent
    /// in the budgeted decode call(s) (decoder-speed-overhaul Task 12).
    /// `0` until the first window completes.
    pub last_decode_elapsed_ms: u64,
    /// Whether the most recently completed decode window ran out of its
    /// decode budget before all optional work finished (decoder-speed-
    /// overhaul Task 12). Always `false` while the operator/preset effort
    /// budget is unlimited (the only value set today).
    pub last_decode_budget_exhausted: bool,
    /// Total TX attempts this session (single-TX + tune + each multi-TX
    /// item), before any policy gating (docs/observability-diagnostics-
    /// plan.md Layer 3 health panel).
    pub tx_attempts: u64,
    /// Total single-TX requests deferred to a later slot this session.
    pub tx_defers: u64,
    /// Total FT8 decode-thread panics caught this session (already existed
    /// as `DECODE_PANIC_COUNT` in `coordinator/ft8.rs`; not previously
    /// surfaced to the TUI).
    pub decode_panic_count: u64,
    /// Total top-level process panics caught this session (already existed
    /// as `PANIC_COUNT` in `main.rs`; not previously surfaced to the TUI).
    pub wdt_panic_count: u64,
    /// PAN-114: `Some(offset_s)` only while the coordinator's clock-skew
    /// monitor is warning (|offset| ≥ 0.3 s vs pool.ntp.org); `None` while
    /// the first probe is pending, the server is unreachable, or the clock
    /// is in spec. Positive = local clock behind UTC (SLOW).
    pub clock_skew_warning_s: Option<f64>,
    /// PAN-588: the station binary was built with the development profile,
    /// so the decoder completes fewer trials within its wall-clock budget.
    pub development_build: bool,
}

/// Per-QSO entry for the QSO-detail panel. Batch 94: populated live
/// from `ActiveQsosUpdate` snapshots (see `App::apply_active_qsos`) —
/// the coordinator's QSO state machine is the source of truth and this
/// is a passive view of it.
#[derive(Debug, Clone, Default)]
pub struct QsoStatus {
    pub active: bool,
    pub call_sign: Option<String>,
    /// Audio frequency in Hz where this QSO is being worked.
    pub frequency: Option<f64>,
    pub mode: Option<String>,
    /// QSO state-machine phase ("wait rpt", "sending RR73", ...).
    pub state: Option<String>,
    /// Their report of our signal (how they hear us) — drives the TX SNR gauge.
    pub snr_tx: Option<i32>,
    /// Measured SNR of their last received message — drives the RX SNR gauge.
    pub snr_rx: Option<i32>,
    pub started_at: Option<UtcTimestamp>,
    pub last_tx: Option<UtcTimestamp>,
    pub last_rx: Option<UtcTimestamp>,
    /// Raw text of the last message we sent in this QSO.
    pub last_tx_text: Option<String>,
    /// Raw text of the last message we received in this QSO.
    pub last_rx_text: Option<String>,
    /// Signal report we sent them.
    pub report_sent: Option<i32>,
    /// Signal report we received from them.
    pub report_received: Option<i32>,
    pub exchange_count: u32,
    /// Stable id of this QSO (UUID string) — target for abort/re-send.
    pub qso_id: Option<String>,
    /// How the QSO was initiated: "Manual" or "Auto".
    pub initiated_by: Option<String>,
    /// Display-ladder rung labels, left-to-right. Empty when no ladder.
    pub ladder_labels: Vec<String>,
    /// Per-rung flag: `true` if the rung's message is one WE transmit.
    pub ladder_ours: Vec<bool>,
    /// Index of the current rung in `ladder_labels`.
    pub ladder_index: usize,
    /// Human-readable "now" line (what we're doing this moment).
    pub now_line: String,
    /// Human-readable "next" line (what we expect next).
    pub next_line: String,
    /// Manual keep-calling watchdog: calls transmitted so far. `0` when not
    /// keep-calling.
    pub call_count: u32,
    /// Manual keep-calling watchdog: the call cap. `0` when not keep-calling.
    pub max_calls: u32,
    /// Manual keep-calling watchdog deadline (elapsed-time bound). `None`
    /// when not keep-calling.
    pub watchdog_deadline: Option<UtcTimestamp>,
    /// #41: short summary of what the DX is doing on the band (their latest
    /// decoded frame): "CQ", "→ W1XYZ R-12", "→ us -09". `None` when silent.
    pub dx_last_activity: Option<String>,
    /// `true` when this QSO is using the FT8 DXpedition Hound procedure.
    /// Drives the "HOUND" badge in the QSO-status detail panel.
    pub hound: bool,
    /// PAN-142: candidate frequency (Hz) of a pending, unconfirmed
    /// DX-frequency-drift relatch. `None` when no drift candidate pending.
    pub pending_freq_drift_hz: Option<f64>,
    /// When the pending drift candidate above was first noted.
    pub pending_freq_drift_since: Option<UtcTimestamp>,
}

#[derive(Debug, Clone)]
pub struct StationInfo {
    pub call_sign: String,
    pub grid_square: String,
    pub power: u32,
    pub antenna: String,
    pub rig: String,
    pub operating_frequency: f64,
    pub mode: String,
    /// Our own station's DXCC entity name (e.g. "United States"), resolved
    /// once from `call_sign` at construction — the home callsign is fixed
    /// for the process lifetime, unlike a QSO partner's. `None` if the
    /// callsign doesn't match any known prefix.
    pub entity_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpotSource {
    /// Decoded by our receiver
    Local,
    /// From cqdx.io live spots
    Network,
    /// Seen locally AND in network
    Both,
    /// Heard only through a same-host WSJT-X's UDP decodes (PAN-381)
    External,
    /// Heard through WSJT-X's UDP decodes AND in network (PAN-381)
    ExternalNetwork,
}

/// Where the grid currently held by a DX Hunter row came from. A native
/// grid-less decode may retain its own or a network grid, but not a grid
/// heard only by WSJT-X.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridOrigin {
    Native,
    External,
    Network,
}

impl SpotSource {
    /// The source a row takes after a decode of its station arrives
    /// (PAN-381). A native decode upgrades an external row to `Local` or
    /// `Both`; an external decode never downgrades `Local` or `Both`.
    pub fn after_decode(self, external: bool) -> SpotSource {
        match (self, external) {
            (SpotSource::Local, _) => SpotSource::Local,
            (SpotSource::Both, _) => SpotSource::Both,
            (SpotSource::External, false) => SpotSource::Local,
            (SpotSource::External, true) => SpotSource::External,
            (SpotSource::Network, false) => SpotSource::Both,
            (SpotSource::Network, true) => SpotSource::ExternalNetwork,
            (SpotSource::ExternalNetwork, false) => SpotSource::Both,
            (SpotSource::ExternalNetwork, true) => SpotSource::ExternalNetwork,
        }
    }

    /// The source a row takes after a network spot of its station merges
    /// in (PAN-381): a locally heard row becomes `Both`, an externally
    /// heard row `ExternalNetwork`.
    pub fn after_network_spot(self) -> SpotSource {
        match self {
            SpotSource::Local | SpotSource::Both => SpotSource::Both,
            SpotSource::External | SpotSource::ExternalNetwork => SpotSource::ExternalNetwork,
            SpotSource::Network => SpotSource::Network,
        }
    }
}

impl std::fmt::Display for SpotSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpotSource::Local => write!(f, "RX"),
            SpotSource::Network => write!(f, "NET"),
            SpotSource::Both => write!(f, "RX+N"),
            SpotSource::External => write!(f, "EXT"),
            SpotSource::ExternalNetwork => write!(f, "EX+N"),
        }
    }
}

/// A score and the exact inputs that produced it, captured together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankedBy {
    pub score: u32,
    pub factors: Option<PriorityFactors>,
    pub at: UtcTimestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RankOrigin {
    LocalDecode,
    NetworkSpot,
}

#[derive(Debug, Clone)]
pub struct DxStation {
    pub call_sign: String,
    pub grid_square: Option<String>,
    /// Provenance of `grid_square`; `None` also covers unknown legacy origin.
    pub grid_origin: Option<GridOrigin>,
    /// Source-dependent unit: MHz for local decodes and cqdx spots, Hz for
    /// DX-cluster spots. Read [`DxStation::band`] for the band instead of
    /// guessing it from this value's magnitude (PAN-345).
    pub frequency: f64,
    /// Band of `frequency`, derived at each source boundary from that
    /// source's own unit through `pancetta_core::Band::from_frequency`:
    /// cluster Hz, cqdx `frequency_hz`, local decode MHz × 1,000,000. `None`
    /// when the frequency is outside every band. Refreshed whenever
    /// `frequency` changes (PAN-345).
    pub band: Option<pancetta_core::Band>,
    pub mode: String,
    pub last_seen: UtcTimestamp,
    pub snr: i32,
    pub distance: Option<f64>,
    pub bearing: Option<f64>,
    pub worked_before: bool,
    /// True only when the station's cqdx.io needed list has loaded and
    /// names this entity; false when not needed or unknown (PAN-93). Drives
    /// the `+` marker and station card flag, and also feeds the TUI's
    /// network-spot rescoring, which only runs while the list is loaded
    /// (cqdx spots wait for it).
    pub needed: bool,
    /// Last writer's ATNO verdict: policy-selected for a decode, cqdx-only
    /// for a spot. Feeds network-spot scoring; DX Hunter's marker reads
    /// `ranked_atno` instead (PAN-399).
    pub atno: bool,
    /// Entity never worked on THIS specific band before, per the local QSO
    /// database — independent of `needed`/`atno` (cqdx's needed set for
    /// the operator's currently-tuned band, not necessarily this row's own
    /// band). 2026-07-18, DX Hunter per-band-needed gap.
    pub band_needed: bool,
    pub priority_score: u32,
    pub local_rank: Option<RankedBy>,
    pub network_rank: Option<RankedBy>,
    // CQDX network metadata
    pub source: SpotSource,
    /// DXCC entity / country name (e.g. "Japan"), from the cqdx live-spot
    /// `dxEntityName`. `Some` for network/Both spots; `None` for local-only
    /// decodes and DX-cluster spots — but `dx_hunter::draw`'s row renderer
    /// falls back to [`DxStation::offline_entity`] in that case (through
    /// [`DxStation::display_entity`]), so the DX Hunter column is not blank
    /// ("---") for local-only stations (fixed 2026-06-26; this field itself
    /// stays `None`, only the rendered column is filled in).
    pub entity_name: Option<String>,
    /// The offline cty.dat entity for `call_sign` (`pancetta_core::dxcc`),
    /// resolved once when the row is created. `call_sign` never changes after
    /// that, so this cannot go stale. `None` for an unknown prefix. Frames read
    /// this through [`DxStation::display_entity`] and never resolve again (PAN-284).
    pub offline_entity: Option<&'static str>,
    pub rarity_tier: Option<String>,
    pub reporter_count: Option<u32>,
    pub is_notable: bool,
    pub notable_type: Option<String>,
    pub confidence: Option<f64>,
    pub best_snr_network: Option<i32>,
    pub last_seen_network: Option<i64>,
    /// Audio offset (Hz, within the FT8 passband) where a LOCAL decode
    /// placed this station. `Some` only for stations seen via a local
    /// decode (`add_decoded_message`); `None` for network-only DX-cluster
    /// spots, which carry only the dial frequency. The Space call-target
    /// uses this so we reply on the operator's-heard offset for local
    /// decodes instead of hard-coding 1500 Hz.
    pub audio_offset_hz: Option<u64>,
    /// Which 15-second slot a LOCAL decode placed this station on. `None`
    /// for network spots (no slot information). Threaded into the
    /// `CallStation` command so the QSO layer can reply on the opposite
    /// parity.
    pub slot_parity: Option<pancetta_core::slot::SlotParity>,
    /// PAN-287: the spot's radio frequency in Hz (dial + audio offset), from the
    /// DX cluster or cqdx. `None` for rows only ever decoded locally. The Space
    /// spot-call path reads this — never `frequency`, whose unit differs by source.
    pub spot_rf_hz: Option<u64>,
    /// DX watchlist (#197): true while this callsign is currently
    /// remembered as a heard-but-not-pounced-on PerBandDxccNew+/Atno CQ.
    /// Bulk-resynced each autonomous tick via `apply_dx_watchlist` — never
    /// diffed, so a stale `true` can't linger past the next tick.
    pub watchlisted: bool,
    /// Operator pin, surviving automatic watchlist expiry.
    pub pinned: bool,
}

impl DxStation {
    /// cqdx's authoritative `entity_name` first, then the offline entity
    /// resolved at row creation. Runs no lookup (PAN-284).
    pub fn display_entity(&self) -> Option<&str> {
        self.entity_name.as_deref().or(self.offline_entity)
    }

    /// PAN-590: pancetta or its WSJT-X decoded this row after `cutoff`.
    /// `last_seen` alone is no proof, because a cqdx.io spot moves it forward
    /// (`merge_spot_groups`). Every decode stamps the local rank's `at` with
    /// its own time, so a row whose last decode is older than `cutoff` is not
    /// heard however fresh its network spots are. A row with an offset but no
    /// local rank (no decode path builds one) falls back to `last_seen`.
    pub fn heard_since(&self, cutoff: UtcTimestamp) -> bool {
        self.audio_offset_hz.is_some()
            && self.last_seen > cutoff
            && self.local_rank.is_none_or(|rank| rank.at > cutoff)
    }

    /// Explain the displayed score. Local history wins equal scores.
    pub fn rank_basis(&self) -> Option<(RankOrigin, &RankedBy)> {
        match (&self.local_rank, &self.network_rank) {
            (Some(local), Some(network)) if network.score > local.score => {
                Some((RankOrigin::NetworkSpot, network))
            }
            (Some(local), _) => Some((RankOrigin::LocalDecode, local)),
            (None, Some(network)) => Some((RankOrigin::NetworkSpot, network)),
            (None, None) => None,
        }
    }

    /// ATNO as the displayed score saw it: the `atno` factor of the rank
    /// `rank_basis` picks, so DX Hunter's `!`, Pri and Why come from one scoring
    /// call. The stored `atno` is whichever source wrote last (a decode's
    /// policy-selected verdict or a cqdx spot's cqdx-only one) and is used only
    /// for an unscored row or a rank without factors (PAN-399).
    pub fn ranked_atno(&self) -> bool {
        self.rank_basis()
            .and_then(|(_, rank)| rank.factors)
            .map_or(self.atno, |factors| factors.atno)
    }

    fn refresh_priority_score(&mut self) {
        self.priority_score = self.rank_basis().map_or(0, |(_, rank)| rank.score);
    }

    /// Score this row's latest cqdx spot. Worked and failure history from the
    /// relay's local rank applies too, so a QSO outcome lowers both sources
    /// (PAN-94).
    fn score_network_spot(&self, at: UtcTimestamp) -> RankedBy {
        self.score_network_spot_with_need(
            self.needed,
            self.atno,
            pancetta_qso::priority::NeedSource::Cqdx,
            at,
        )
    }

    fn score_network_spot_with_need(
        &self,
        needed: bool,
        atno: bool,
        need_source: pancetta_qso::priority::NeedSource,
        at: UtcTimestamp,
    ) -> RankedBy {
        let local = self.local_rank.and_then(|rank| rank.factors);
        let adapter = DxStationLookupAdapter {
            needed,
            atno,
            need_source,
            band_needed: self.band_needed,
            worked_before: self.worked_before || local.is_some_and(|f| f.worked_on_band),
            recent_failure: local.is_some_and(|f| f.recent_failure),
            rarity_tier: self.rarity_tier.clone(),
            is_notable: self.is_notable,
            network_reports: self.reporter_count.zip(self.best_snr_network),
            network_last_seen: self.last_seen_network,
        };
        tui_rank(
            adapter,
            &self.call_sign,
            self.grid_square.as_deref(),
            self.best_snr_network.unwrap_or(0),
            self.frequency,
            at,
        )
    }
}

/// A dial frequency in MHz, as the decoded view and the station state carry
/// it, rounded to whole Hz (PAN-443). A nonfinite or non-positive value is an
/// unknown dial.
fn hz_from_mhz(mhz: f64) -> Option<u64> {
    let hz = (mhz * 1_000_000.0).round();
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    Some(hz as u64)
}

/// A dial frequency in MHz as whole Hz, `None` for an unknown dial
/// (PAN-569: the heard-by band filter, through [`hz_from_mhz`]).
pub(crate) fn dial_hz_from_mhz(mhz: f64) -> Option<u64> {
    hz_from_mhz(mhz)
}

/// Band of a local decode's dial frequency, which the decoded view carries
/// in MHz, through the shared Hz band table (PAN-345). A nonfinite or
/// out-of-band value has no band.
fn band_from_mhz(mhz: f64) -> Option<pancetta_core::Band> {
    hz_from_mhz(mhz).and_then(pancetta_core::Band::from_frequency)
}

/// `true` unless both dials (MHz) are known and on different bands by
/// `pancetta_core::types::band::is_band_change` (PAN-434). An unknown dial
/// fails open, as every band-scoped decode check does (PAN-69).
fn same_band_dial(a_mhz: f64, b_mhz: f64) -> bool {
    match (hz_from_mhz(a_mhz), hz_from_mhz(b_mhz)) {
        (Some(a), Some(b)) => !pancetta_core::types::band::is_band_change(a, b),
        _ => true,
    }
}

/// A dial in Hz as exact MHz text for a status line (PAN-443): every Hz is
/// kept, trailing zeros are trimmed down to three decimals, so two different
/// dials never print alike (`14.074 MHz`, `14.0745 MHz`, `0.4742 MHz`).
/// Integer arithmetic only.
pub(crate) fn dial_label(hz: u64) -> String {
    let mut text = format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000);
    let three_decimals = text.len() - 3;
    while text.len() > three_decimals && text.ends_with('0') {
        text.pop();
    }
    text.push_str(" MHz");
    text
}

/// Exact station identity for worked status: a resolved hash render matches
/// its plain call, but a portable variant is a different station, matching
/// the scorer's exact-call duplicate check (PAN-94, PAN-228).
pub(crate) fn same_station(a: &str, b: &str) -> bool {
    let a = a.trim().to_uppercase();
    let b = b.trim().to_uppercase();
    matches!(
        (
            pancetta_core::callsign::resolve_hash_render(&a),
            pancetta_core::callsign::resolve_hash_render(&b),
        ),
        (Some(a), Some(b)) if a == b
    )
}

fn tui_rank(
    adapter: DxStationLookupAdapter,
    call: &str,
    grid: Option<&str>,
    snr: i32,
    freq_mhz: f64,
    at: UtcTimestamp,
) -> RankedBy {
    let scorer = pancetta_qso::PriorityScorer::new(
        pancetta_qso::priority::PriorityWeights::default(),
        Box::new(adapter),
    );
    let explained = scorer.score_tiered_explained(
        call,
        grid,
        snr.clamp(-128, 127) as i8,
        freq_mhz * 1_000_000.0,
    );
    RankedBy {
        score: explained.score.as_display_u32(),
        factors: Some(explained.factors),
        at,
    }
}

/// Status data received from the autonomous operator.
#[derive(Debug, Clone, Default)]
pub struct AutonomousStatus {
    pub enabled: bool,
    pub state: String,
    pub slot_parity: Option<String>,
    pub listen_counter: String,
    pub active_qsos: u32,
    pub max_qsos: u32,
    pub idle_cycles: u32,
    pub band_name: String,
    pub tx_offset_hz: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DevicePanel {
    Input,
    Output,
}

/// One retained diagnostic event (docs/observability-diagnostics-plan.md
/// Layer 1) — relayed from `MessageType::DiagnosticEvent`. `target` reuses
/// the project's existing `tracing` target vocabulary so the overlay reads
/// like a curated slice of the log, not a new ad-hoc taxonomy.
#[derive(Debug, Clone)]
pub struct DiagnosticEventRecord {
    pub ts: UtcTimestamp,
    pub target: &'static str,
    pub level: pancetta_core::DiagnosticLevel,
    pub text: String,
    pub qso_id: Option<String>,
    pub callsign: Option<String>,
}

/// Terminal outcome of a QSO, mirroring
/// `pancetta::message_bus::QsoOutcome`. Deliberately a TUI-local type (see
/// `PlacementSlice` below) — `pancetta-tui` must not depend on the
/// `pancetta` binary crate; the coordinator's relay layer (`tui_relay.rs`)
/// converts. `Failed`'s payload reuses `pancetta_qso::QsoFailureReason`
/// directly since `pancetta-tui` already depends on `pancetta-qso`.
#[derive(Debug, Clone)]
pub enum QsoOutcome {
    /// The QSO reached `QsoState::Completed`.
    Completed,
    /// The QSO reached `QsoState::Failed` — carries WHY.
    Failed(pancetta_qso::QsoFailureReason),
}

/// One retained terminal-QSO outcome (docs/observability-diagnostics-
/// plan.md Layer 2 — the Recent-QSOs panel), mirroring
/// `pancetta::message_bus::RecentQsoOutcome` field-for-field. TUI-local
/// type (see `QsoOutcome`); relayed from `MessageType::RecentQsoOutcome`
/// via `TuiMessage::RecentQsoOutcome` into `App::recent_qsos`.
#[derive(Debug, Clone)]
pub struct RecentQsoOutcome {
    /// The DX station's callsign.
    pub callsign: String,
    /// The QSO's UUID — the only safe correlation key for upload state
    /// (PAN-344); repeated callsigns stay independent.
    pub qso_uuid: String,
    /// How the QSO ended.
    pub outcome: QsoOutcome,
    /// Short terminal-state label ("Completed" / "Failed").
    pub last_state: String,
    /// Operating frequency in Hz at the time of the outcome.
    pub freq_hz: u32,
    /// When the outcome was recorded.
    pub ts: UtcTimestamp,
    /// Short human-readable summary lines built from the QSO's metadata.
    pub brief_timeline: Vec<String>,
}

/// One scored candidate slice in the TX-placement instrument, mirroring
/// `pancetta_qso::frequency::FrequencyCandidate` field-for-field (minus
/// `clear_both_slots`/`noise_floor`, which the instrument doesn't need).
/// The coordinator's relay layer (`tui_relay.rs`) converts to this display type.
#[derive(Debug, Clone)]
pub struct PlacementSlice {
    pub offset_hz: f64,
    pub score: f64,
    pub clear_first: bool,
    pub clear_second: bool,
}

/// A ranked snapshot of band openness for the TX-placement instrument,
/// mirroring `pancetta_qso::frequency::PlacementSnapshot`. TUI-local type
/// (see `PlacementSlice`); relayed from `MessageType::TxPlacementUpdate` via
/// `TuiMessage::TxPlacementUpdate`.
#[derive(Debug, Clone)]
pub struct PlacementView {
    /// Top-N ranked candidates, sorted by score descending.
    pub slices: Vec<PlacementSlice>,
    /// Per-bin openness code across the full allocation range:
    /// 0=busy-both, 1=second-only-clear, 2=first-only-clear, 3=clear-both.
    pub openness: Vec<u8>,
    /// Bin width in Hz (matches the allocator's `step_hz`).
    pub bin_hz: f64,
    /// Allocation range (min, max) in Hz.
    pub range: (f64, f64),
    /// When this snapshot was received by the TUI.
    pub received_at: UtcTimestamp,
}

/// Which field of the frequency-entry modal is focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FreqModalField {
    /// RX dial input field.
    #[default]
    RxDial,
    /// TX split input field (blank = simplex).
    TxSplit,
}

/// State for the Shift+F frequency-entry modal: two MHz text fields.
#[derive(Debug, Clone, Default)]
pub struct FreqModalState {
    /// Modal visible.
    pub visible: bool,
    /// RX dial input buffer (MHz string).
    pub rx_buffer: String,
    /// TX split input buffer (MHz string); empty = simplex.
    pub tx_buffer: String,
    /// Focused field.
    pub field: FreqModalField,
}

/// State for the `o`-key TX-audio-offset modal: a single integer Hz field.
///
/// Valid range: 200–2800 Hz (the allocator default range).
/// Blank entry on Enter clears the held offset (→ Auto). Out-of-range input is
/// rejected with a status message.
#[derive(Debug, Clone, Default)]
pub struct OffsetModalState {
    /// Modal visible.
    pub visible: bool,
    /// Hz input buffer (decimal digits only).
    pub buffer: String,
}

/// PAN-589: what Enter would do with the never-call modal's buffer. The
/// modal's third line and the submit status both read it, so the hint the
/// operator sees is always what Enter does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeverCallModalHint {
    /// Nothing typed: Enter keeps the modal open.
    Empty,
    /// Not a callsign or `PREFIX*`: Enter keeps the modal open.
    Invalid,
    /// Already covered by `entry` (`exact` when it is the typed entry
    /// itself): Enter closes the modal and sends nothing.
    Covered { entry: String, exact: bool },
    /// Enter adds this normalized entry.
    Adds { entry: String },
}

impl NeverCallModalHint {
    /// The modal's third line for this buffer state.
    pub fn line(&self) -> String {
        match self {
            Self::Empty => "Type a callsign or prefix*, Esc cancels".to_string(),
            Self::Invalid => "Not a callsign or prefix* (a * may only end it)".to_string(),
            Self::Covered { exact: true, .. } => {
                "Already on the never-call list, Esc cancels".to_string()
            }
            Self::Covered { entry, .. } => format!("Already covered by {entry}, Esc cancels"),
            Self::Adds { entry } => format!("Enter adds {entry}, Esc cancels"),
        }
    }
}

/// Parse an integer Hz value from a decimal string. Returns `None` for empty,
/// non-numeric, or negative input.
pub fn parse_hz(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Operator TX audio offset floor, in Hz. Kept public for compatibility.
/// Parity-tested against the allocator default range used by the UI.
pub const TX_OFFSET_MIN_HZ: u64 = 200;
/// Operator TX audio offset ceiling, in Hz.
pub const TX_OFFSET_MAX_HZ: u64 = 2800;

/// Effective operator bounds share the allocator's default candidate range.
pub(crate) fn operator_tx_offset_range() -> (u64, u64) {
    let (lo, hi) = pancetta_qso::frequency::FrequencyAllocatorConfig::default().range;
    (lo as u64, hi as u64)
}

#[derive(Debug, Clone)]
pub struct DeviceSelectionState {
    pub input_devices: Vec<(String, bool)>, // (name, is_default)
    pub output_devices: Vec<(String, bool)>,
    pub selected_input_idx: usize,
    pub selected_output_idx: usize,
    pub active_panel: DevicePanel,
    pub visible: bool,
}

impl Default for DeviceSelectionState {
    fn default() -> Self {
        Self {
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            selected_input_idx: 0,
            selected_output_idx: 0,
            active_panel: DevicePanel::Input,
            visible: false,
        }
    }
}

impl DeviceSelectionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the currently selected index for the active panel.
    pub fn selected_idx(&self) -> usize {
        match self.active_panel {
            DevicePanel::Input => self.selected_input_idx,
            DevicePanel::Output => self.selected_output_idx,
        }
    }

    /// Move selection up in the active panel.
    pub fn move_up(&mut self) {
        match self.active_panel {
            DevicePanel::Input => {
                if self.selected_input_idx > 0 {
                    self.selected_input_idx -= 1;
                }
            }
            DevicePanel::Output => {
                if self.selected_output_idx > 0 {
                    self.selected_output_idx -= 1;
                }
            }
        }
    }

    /// Move selection down in the active panel.
    pub fn move_down(&mut self) {
        match self.active_panel {
            DevicePanel::Input => {
                let max = self.input_devices.len().saturating_sub(1);
                if self.selected_input_idx < max {
                    self.selected_input_idx += 1;
                }
            }
            DevicePanel::Output => {
                let max = self.output_devices.len().saturating_sub(1);
                if self.selected_output_idx < max {
                    self.selected_output_idx += 1;
                }
            }
        }
    }

    /// Toggle between Input and Output panels.
    pub fn toggle_panel(&mut self) {
        self.active_panel = match self.active_panel {
            DevicePanel::Input => DevicePanel::Output,
            DevicePanel::Output => DevicePanel::Input,
        };
    }

    /// Get the selected input device name.
    pub fn selected_input_name(&self) -> Option<String> {
        self.input_devices
            .get(self.selected_input_idx)
            .map(|(name, _)| name.clone())
    }

    /// Get the selected output device name.
    pub fn selected_output_name(&self) -> Option<String> {
        self.output_devices
            .get(self.selected_output_idx)
            .map(|(name, _)| name.clone())
    }
}

/// Which field of the rig-config picker (`i` key, PAN-59) currently has
/// keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RigField {
    Model,
    Port,
    Baud,
    Ptt,
}

/// Fixed baud-rate choices, identical to `setup_rig`'s wizard list
/// (`pancetta/src/main.rs:1385`).
pub const RIG_BAUD_RATES: [u32; 6] = [4800, 9600, 19200, 38400, 57600, 115200];

/// Sentinel for `RigSelectionState::selected_baud_idx`/`selected_ptt_idx`
/// meaning "the live value isn't one of the picker's fixed enumerated
/// choices" (PAN-64) -- `selected_baud()`/`selected_ptt()` fall back to
/// `live_baud_rate`/`live_ptt_method` instead of indexing into the array.
const NOT_ENUMERATED: usize = usize::MAX;

/// The PTT methods the picker offers: the ones that have a keying path
/// (PAN-357, PAN-476, PAN-618), the same six the setup wizard offers
/// (`setup_ptt` in `pancetta/src/main.rs`). `None` and `Cat` key through
/// rigctld, `SerialRts` keys the RTS line of a separate serial port (or, on
/// the CAT port, through managed rigctld), `SerialDtr` and `Cm108` key
/// through managed rigctld's `-P`, and `Vox` sends no PTT at all (the
/// interface keys on transmit audio); every other method is refused by
/// validation while rig control is on. New entries are appended so existing indexes keep
/// their meaning. A live method outside this list still shows and is kept on
/// apply ([`NOT_ENUMERATED`]); a bookmark that stores one is refused on load.
/// Deliberately a function, not a `const` array: `PttMethod` doesn't derive
/// `Copy`.
pub fn rig_ptt_methods() -> [pancetta_config::rig::PttMethod; 6] {
    use pancetta_config::rig::PttMethod;
    [
        PttMethod::None,
        PttMethod::Cat,
        PttMethod::SerialRts,
        PttMethod::SerialDtr,
        PttMethod::Cm108,
        PttMethod::Vox,
    ]
}

/// State for the live rig-config picker modal (`i` key, PAN-59). Mirrors
/// `DeviceSelectionState` above but as a 4-field form (model/port/baud/PTT)
/// rather than a 2-panel list.
#[derive(Debug, Clone)]
pub struct RigSelectionState {
    pub visible: bool,
    pub available_ports: Vec<String>,
    pub model: String,
    pub selected_port_idx: usize,
    pub selected_baud_idx: usize,
    pub selected_ptt_idx: usize,
    /// The live rig's true baud rate/PTT method (PAN-64), always kept in
    /// sync by `apply_rig_config_update`. Read only as the fallback when
    /// `selected_baud_idx`/`selected_ptt_idx` is [`NOT_ENUMERATED`] -- the
    /// live value isn't one of the picker's fixed choices, so there is no
    /// index that could represent it without losing it.
    pub live_baud_rate: u32,
    pub live_ptt_method: pancetta_config::rig::PttMethod,
    pub active_field: RigField,
    /// I-3 fix (PAN-59 final review): a snapshot of the four live fields
    /// taken when the modal opens (and refreshed on a successful apply).
    /// Esc restores the live fields FROM this snapshot rather than just
    /// hiding the modal -- without it, an abandoned edit (garbage typed
    /// into Model, then Esc) left the garbage sitting in the live fields,
    /// silently ready to be applied by a LATER, unrelated Enter press the
    /// next time the modal opened.
    pub committed_model: String,
    pub committed_port_idx: usize,
    pub committed_baud_idx: usize,
    pub committed_ptt_idx: usize,
    /// Saved rig-config bookmarks (PAN-61), seeded from the coordinator's
    /// `RigConfigUpdate`/`RigBookmarksUpdate` pushes.
    pub bookmarks: Vec<pancetta_config::rig::RigBookmark>,
    /// Whether the `F2`-opened "load bookmark" overlay is showing.
    pub bookmark_overlay_visible: bool,
    /// Index into `bookmarks` currently highlighted in the overlay.
    pub selected_bookmark_idx: usize,
    /// Whether the `F3`-opened "name this bookmark" input is showing.
    pub naming_bookmark: bool,
    /// Text typed into the bookmark-name input.
    pub bookmark_name_input: String,
    /// How many `SelectRig` commands Enter has sent (PAN-60 review). A
    /// `RigConfigUpdate` whose `select_seq` is lower was read before the
    /// coordinator handled the latest one, so it only refreshes the port
    /// and bookmark lists.
    pub submits_sent: u64,
}

impl Default for RigSelectionState {
    fn default() -> Self {
        Self {
            visible: false,
            available_ports: Vec::new(),
            model: String::new(),
            selected_port_idx: 0,
            selected_baud_idx: 1, // 9600, RigConfig's own default (rig.rs:807)
            selected_ptt_idx: 0,  // PttMethod::None
            live_baud_rate: 9600,
            live_ptt_method: pancetta_config::rig::PttMethod::None,
            active_field: RigField::Model,
            committed_model: String::new(),
            committed_port_idx: 0,
            committed_baud_idx: 1,
            committed_ptt_idx: 0,
            bookmarks: Vec::new(),
            bookmark_overlay_visible: false,
            selected_bookmark_idx: 0,
            naming_bookmark: false,
            bookmark_name_input: String::new(),
            submits_sent: 0,
        }
    }
}

impl RigSelectionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cycle focus forward through the 4 fields (Tab).
    pub fn next_field(&mut self) {
        self.active_field = match self.active_field {
            RigField::Model => RigField::Port,
            RigField::Port => RigField::Baud,
            RigField::Baud => RigField::Ptt,
            RigField::Ptt => RigField::Model,
        };
    }

    /// Move the active list-field's selection up (Up arrow). No-op on the
    /// `Model` field (text entry, not a list) and clamps at 0 — mirrors
    /// `DeviceSelectionState::move_up`'s clamp-at-bounds style, not wrap.
    pub fn move_up(&mut self) {
        match self.active_field {
            RigField::Model => {}
            RigField::Port => {
                if self.selected_port_idx > 0 {
                    self.selected_port_idx -= 1;
                }
            }
            // PAN-64: from the sentinel (the live value has no
            // enumerated index), Up enters the list at its first choice
            // rather than underflowing or staying stuck.
            RigField::Baud => {
                if self.selected_baud_idx == NOT_ENUMERATED {
                    self.selected_baud_idx = 0;
                } else if self.selected_baud_idx > 0 {
                    self.selected_baud_idx -= 1;
                }
            }
            RigField::Ptt => {
                if self.selected_ptt_idx == NOT_ENUMERATED {
                    self.selected_ptt_idx = 0;
                } else if self.selected_ptt_idx > 0 {
                    self.selected_ptt_idx -= 1;
                }
            }
        }
    }

    /// Move the active list-field's selection down (Down arrow). Clamps at
    /// each list's last index.
    pub fn move_down(&mut self) {
        match self.active_field {
            RigField::Model => {}
            RigField::Port => {
                if !self.available_ports.is_empty()
                    && self.selected_port_idx + 1 < self.available_ports.len()
                {
                    self.selected_port_idx += 1;
                }
            }
            // PAN-64: from the sentinel, Down also enters the list at its
            // first choice -- see the `move_up` comment above.
            RigField::Baud => {
                if self.selected_baud_idx == NOT_ENUMERATED {
                    self.selected_baud_idx = 0;
                } else if self.selected_baud_idx + 1 < RIG_BAUD_RATES.len() {
                    self.selected_baud_idx += 1;
                }
            }
            RigField::Ptt => {
                if self.selected_ptt_idx == NOT_ENUMERATED {
                    self.selected_ptt_idx = 0;
                } else if self.selected_ptt_idx + 1 < rig_ptt_methods().len() {
                    self.selected_ptt_idx += 1;
                }
            }
        }
    }

    /// Append a character to the model text field (only meaningful while
    /// `active_field == RigField::Model`; callers gate on that).
    pub fn push_model_char(&mut self, c: char) {
        self.model.push(c);
    }

    /// Backspace the model text field.
    pub fn pop_model_char(&mut self) {
        self.model.pop();
    }

    /// Append a character to the bookmark-name input (PAN-61), meaningful
    /// only while `naming_bookmark` is true.
    pub fn push_bookmark_name_char(&mut self, c: char) {
        self.bookmark_name_input.push(c);
    }

    /// Backspace the bookmark-name input.
    pub fn pop_bookmark_name_char(&mut self) {
        self.bookmark_name_input.pop();
    }

    /// Move the bookmark-overlay selection up (Up arrow). Clamps at 0.
    pub fn move_bookmark_selection_up(&mut self) {
        if self.selected_bookmark_idx > 0 {
            self.selected_bookmark_idx -= 1;
        }
    }

    /// Move the bookmark-overlay selection down (Down arrow). Clamps at the
    /// last index.
    pub fn move_bookmark_selection_down(&mut self) {
        if self.selected_bookmark_idx + 1 < self.bookmarks.len() {
            self.selected_bookmark_idx += 1;
        }
    }

    /// Load the bookmark at `idx` into the 4 form fields (PAN-61). Does
    /// **not** apply anything live — only the form's own Enter does that.
    /// Out-of-range `idx` is a no-op (`Ok(())`, nothing to load).
    ///
    /// I-12 fix (PAN-61 review round 5): a bookmarked baud rate or PTT
    /// method outside the picker's fixed enumerated choices (reachable via
    /// a hand-edited config, even though the TUI's own save path only ever
    /// offers these enumerated values) has NO value this method could
    /// substitute that would be correct — round 4's "leave the field
    /// unchanged" fallback just replaced one wrong value (a hardcoded
    /// default) with a different wrong value (whatever the form happened
    /// to be showing), silently presenting a hybrid of the bookmark and
    /// the prior form state as if it were the bookmark. The whole load is
    /// atomic: every field is validated as representable BEFORE any field
    /// is mutated, and the load is rejected outright (returning an
    /// operator-facing reason, no fields touched) if any isn't.
    ///
    /// I-15 fix (PAN-61 review round 10, superseding round 3's "leave
    /// unchanged" for port): an empty bookmarked port is the same class of
    /// bug as an unsupported baud/PTT — round 3's "leave the port field at
    /// its current value" fallback still let the load return `Ok` and
    /// silently combine the bookmark's model/baud/PTT with whatever port
    /// the form happened to be showing, presenting that hybrid as "the
    /// bookmark". An empty port is now part of the same all-or-nothing
    /// check as baud/PTT.
    pub fn load_bookmark(&mut self, idx: usize) -> Result<(), String> {
        let Some(bookmark) = self.bookmarks.get(idx).cloned() else {
            return Ok(());
        };
        let baud_idx = RIG_BAUD_RATES.iter().position(|b| *b == bookmark.baud_rate);
        let ptt_idx = rig_ptt_methods()
            .iter()
            .position(|m| *m == bookmark.ptt_method);
        let (Some(baud_idx), Some(ptt_idx)) = (baud_idx, ptt_idx) else {
            return Err(format!(
                "Bookmark '{}' has a baud rate or PTT method the picker doesn't support \
                 (edit it in pancetta.toml or re-save it from the form) — not loaded",
                bookmark.name
            ));
        };
        if bookmark.port.is_empty() {
            return Err(format!(
                "Bookmark '{}' has no saved port (edit it in pancetta.toml or re-save it \
                 from the form) — not loaded",
                bookmark.name
            ));
        }

        self.model = bookmark.model;
        self.selected_port_idx = match self
            .available_ports
            .iter()
            .position(|p| *p == bookmark.port)
        {
            Some(pos) => pos,
            None => {
                // I-4 fix (PAN-61 review round 1): prepending shifts
                // every existing index in `available_ports` up by one.
                // `committed_port_idx` is a snapshot into that same
                // list (used by `restore_committed()` on Esc) and must
                // shift with it, or Esc after loading a bookmark with
                // an unenumerated port restores an index that now
                // names a DIFFERENT device than the one committed at
                // modal-open time -- a later bare Enter would silently
                // persist and connect to the wrong port.
                self.available_ports.insert(0, bookmark.port.clone());
                self.committed_port_idx += 1;
                0
            }
        };
        self.selected_baud_idx = baud_idx;
        self.selected_ptt_idx = ptt_idx;
        Ok(())
    }

    /// The port value to submit — empty string if no ports were enumerated.
    pub fn selected_port(&self) -> String {
        self.available_ports
            .get(self.selected_port_idx)
            .cloned()
            .unwrap_or_default()
    }

    /// PAN-64: `NOT_ENUMERATED` means the live baud rate isn't one of
    /// `RIG_BAUD_RATES` -- return the true live value instead of indexing.
    pub fn selected_baud(&self) -> u32 {
        if self.selected_baud_idx == NOT_ENUMERATED {
            return self.live_baud_rate;
        }
        RIG_BAUD_RATES[self.selected_baud_idx.min(RIG_BAUD_RATES.len() - 1)]
    }

    /// PAN-64: `NOT_ENUMERATED` means the live PTT method isn't one of
    /// `rig_ptt_methods()` -- return the true live value instead of
    /// indexing.
    pub fn selected_ptt(&self) -> pancetta_config::rig::PttMethod {
        if self.selected_ptt_idx == NOT_ENUMERATED {
            return self.live_ptt_method.clone();
        }
        let methods = rig_ptt_methods();
        methods[self.selected_ptt_idx.min(methods.len() - 1)].clone()
    }

    /// I-3 fix (PAN-59 final review): snapshot the four live field values
    /// into the "committed" baseline. Called when the modal opens (so Esc
    /// has something correct to restore to) and again right after a
    /// successful Enter/apply (so the snapshot stays in sync for the NEXT
    /// open/cancel cycle, rather than reverting past values the operator
    /// just successfully applied).
    pub fn snapshot_committed(&mut self) {
        self.committed_model = self.model.clone();
        self.committed_port_idx = self.selected_port_idx;
        self.committed_baud_idx = self.selected_baud_idx;
        self.committed_ptt_idx = self.selected_ptt_idx;
    }

    /// I-3 fix (PAN-59 final review): restore the four live field values
    /// from the last committed snapshot. Called on Esc so an abandoned
    /// edit doesn't linger in the live fields to be picked up by a LATER,
    /// unrelated Enter press the next time the modal opens.
    pub fn restore_committed(&mut self) {
        self.model = self.committed_model.clone();
        self.selected_port_idx = self.committed_port_idx;
        self.selected_baud_idx = self.committed_baud_idx;
        self.selected_ptt_idx = self.committed_ptt_idx;
    }

    /// Whether the operator has done anything in the open picker that a
    /// refresh must not undo (PAN-60): any field differs from the snapshot
    /// taken when the picker opened, or a bookmark sub-overlay is open.
    pub fn has_operator_edits(&self) -> bool {
        self.naming_bookmark
            || self.bookmark_overlay_visible
            || self.model != self.committed_model
            || self.selected_port_idx != self.committed_port_idx
            || self.selected_baud_idx != self.committed_baud_idx
            || self.selected_ptt_idx != self.committed_ptt_idx
    }

    /// Take a refreshed port list and bookmark list without touching what
    /// the operator chose (PAN-60). The selected and committed ports are
    /// re-found by name; one that vanished from the new enumeration is
    /// prepended so it stays selectable, as `apply_rig_config_update`'s
    /// I-2a prepend and `load_bookmark`'s I-4 shift do. Model, baud, PTT and
    /// their committed values are left alone.
    pub fn merge_refreshed_ports(
        &mut self,
        mut ports: Vec<String>,
        bookmarks: Vec<pancetta_config::rig::RigBookmark>,
    ) {
        let selected = self.selected_port();
        let committed = self
            .available_ports
            .get(self.committed_port_idx)
            .cloned()
            .unwrap_or_default();
        for name in [&committed, &selected] {
            if !name.is_empty() && !ports.contains(name) {
                ports.insert(0, name.clone());
            }
        }
        self.selected_port_idx = ports.iter().position(|p| *p == selected).unwrap_or(0);
        self.committed_port_idx = ports.iter().position(|p| *p == committed).unwrap_or(0);
        self.available_ports = ports;
        if self.selected_bookmark_idx >= bookmarks.len() {
            self.selected_bookmark_idx = bookmarks.len().saturating_sub(1);
        }
        self.bookmarks = bookmarks;
    }
}

/// One press of `{`/`}` steps the waterfall display gain by this many dB
/// (PAN-389).
pub const WATERFALL_GAIN_STEP_DB: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ActivePanel {
    BandActivity,
    QsoStatus,
    /// Stations currently calling US (directed-at-us decodes). Operator picks
    /// one and replies at the correct sequence step (smart default + override).
    Callers,
    DxHunter,
    /// The TX-placement instrument. Reachable via `5` (Task 18 renumbered the
    /// panel-jump keys after Station Info was demoted) as well as
    /// `Tab`/`Shift+Tab`. Has no "focused callsign" concept (see
    /// `focused_callsign`).
    TxPlacement,
    /// The Monitor-view waterfall (PAN-389). Monitor-only, with no row cursor
    /// and no "focused callsign"; focusing it enables the gain (`{`/`}`) and
    /// palette (`b`/`B`) keys.
    Waterfall,
}

impl ActivePanel {
    /// Panels reachable via Tab/Shift+Tab in a given activity view, in
    /// on-screen visual order (top-to-bottom; left column before right
    /// column where a view has two columns) — so Tab always moves focus to
    /// the next panel actually drawn on screen, and never lands on a panel
    /// the current view doesn't render (Hunt has no Callers row; Run has
    /// neither Band Activity nor DX Hunter; Monitor has the waterfall and
    /// Band Activity).
    /// `StationInfo` has no variant here — it was demoted to a non-navigable
    /// station card + status-bar spans in Task 18.
    ///
    /// Kept as one match per view (rather than sharing `ui::view_rects`'s
    /// list) because that list's order is irrelevant to its own job — it
    /// pairs each panel with its rect for rect-containment hit-testing — and
    /// its Operate order doesn't reflect the screen: Operate's two-column
    /// region puts DX Hunter above Callers on the right, but full-width
    /// TxPlacement sits above the whole region, topmost of all.
    pub fn tab_order(view: crate::view::ActiveView) -> &'static [ActivePanel] {
        use crate::view::ActiveView;
        match view {
            ActiveView::Operate => &[
                ActivePanel::TxPlacement,
                ActivePanel::BandActivity,
                ActivePanel::QsoStatus,
                ActivePanel::DxHunter,
                ActivePanel::Callers,
            ],
            ActiveView::Hunt => &[
                ActivePanel::TxPlacement,
                ActivePanel::DxHunter,
                ActivePanel::BandActivity,
                ActivePanel::QsoStatus,
            ],
            ActiveView::Run => &[
                ActivePanel::TxPlacement,
                ActivePanel::Callers,
                ActivePanel::QsoStatus,
            ],
            ActiveView::Monitor => &[ActivePanel::Waterfall, ActivePanel::BandActivity],
        }
    }
}

/// PAN-571: what Space does for the current focus, as one value: the
/// command to send (if any) and the status line to show. Built by
/// [`App::space_outcome`]; the TUI's Space key and the plain front end's
/// `call N` both use it, so the decision and its words cannot drift.
#[derive(Debug, Clone)]
pub struct SpaceOutcome {
    /// The command Space sends, or `None` when it refuses.
    pub command: Option<crate::tui_runner::TuiCommand>,
    /// The status line Space shows.
    pub status: String,
    /// The status line's level.
    pub level: pancetta_core::DiagnosticLevel,
}

/// What the Space key should DO for the currently-selected station — resolved
/// by [`App::resolve_space_action`]. Space means "do the right next thing":
///
/// - [`SpaceAction::Reply`] when the selected callsign most-recently sent us a
///   message directed at us (a grid/report/R-report/RR73/73). We reply at the
///   smart-default sequence step (same `classify_caller_reply` logic the
///   Callers panel uses), e.g. their `K5ARH VB7F RR73` → we send `VB7F K5ARH
///   73`. This is what fixes "I clicked to send 73 but it sent my grid".
/// - [`SpaceAction::Call`] when nothing directed-at-us is on record for the
///   callsign (a pure CQer, or a DX-cluster spot we've never heard call us).
///   This is the historical Space behavior — answer their CQ with our grid.
/// - [`SpaceAction::CallSpot`] (PAN-287) when the focused row is a DX Hunter
///   network spot (cluster/cqdx, never heard locally): the coordinator QSYs
///   the rig to the spot's standard dial first, then calls at its offset.
/// - [`SpaceAction::Refused`] (PAN-287) when that spot cannot be called in
///   the active mode; the message is the status line.
#[derive(Debug, Clone, PartialEq)]
pub enum SpaceAction {
    /// Answer a CQ / start a fresh contact at the grid step. Carries the
    /// fields the coordinator's `CallStation` command needs.
    Call {
        callsign: String,
        frequency: u64,
        dx_parity: Option<pancetta_core::slot::SlotParity>,
    },
    /// Reply to a station that last sent us something directed at us, at the
    /// smart-default sequence step. Carries the fields the coordinator's
    /// `RespondToCaller` command needs.
    Reply {
        callsign: String,
        frequency: u64,
        dx_parity: Option<pancetta_core::slot::SlotParity>,
        step: pancetta_core::ResponseStep,
        snr: Option<f32>,
    },
    /// PAN-287: call a network spot (cluster/cqdx row never heard locally) at its
    /// standard dial; the coordinator QSYs first when the dial differs.
    CallSpot {
        callsign: String,
        /// Band name from the operator's band list (status lines).
        band: String,
        /// Standard FT8/FT4 dial for the spot, in Hz.
        dial_hz: u64,
        /// `spot RF − dial` when it lies in 200-2900 Hz; `None` = the
        /// frequency allocator picks.
        audio_offset_hz: Option<u64>,
    },
    /// PAN-287: Space did nothing; `message` is the status line explaining why.
    Refused { message: String },
}

/// A per-band snapshot stashed on band switch and restored when the operator
/// returns to that band within the cache TTL. Holds the decoded-message list
/// (the source of both the Band Activity and Callers panels) and the DX-Hunter
/// station map, plus when it was captured.
#[derive(Debug, Clone)]
struct BandSnapshot {
    decoded_messages: VecDeque<DecodedMessageView>,
    dx_stations: HashMap<String, DxStation>,
    captured_at: UtcTimestamp,
}

/// A compact, display-oriented TX item for the NOW-SENDING / QUEUED view.
/// Mirrors the coordinator's `message_bus::TxItem` but lives in the TUI so
/// the TUI doesn't depend on the main `pancetta` crate.
#[derive(Debug, Clone)]
pub struct TxQueueItem {
    /// FT8 message text being / to-be transmitted.
    pub text: String,
    /// Absolute audio frequency (Hz).
    pub freq_hz: f64,
    /// QSO id this item belongs to, if any.
    pub qso_id: Option<String>,
    /// When `true`, this item could not be sent in the current slot and was
    /// deferred to a later slot (the WSJT-X-style late-TX 30s defer). The
    /// strip renders it as "deferred" instead of looking dead.
    pub deferred: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveTxAssignment {
    pub callsign: String,
    pub offset_hz: f64,
    pub keyed: bool,
}

/// Rig connection state shown as a station-panel badge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RigConnDisplay {
    /// No CAT link (mock rig / rig control disabled / connect failed).
    #[default]
    NotConnected,
    /// Connected to the rig and polling normally.
    Connected,
    /// Was connected but polls are now failing.
    PollingFailed,
}

#[derive(Debug, Clone, Default)]
pub struct QrzStationInfo {
    pub name: Option<String>,
    pub qth: Option<String>,
    pub grid: Option<String>,
    pub country: Option<String>,
    pub state: Option<String>,
}

/// PAN-575: answers "did this callsign upload to LoTW recently" for one
/// row render. Built by the coordinator over its shared activity table;
/// the App calls it per visible row and never stores its answer.
pub type LotwRecentLookup = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// PAN-589: answers "is this callsign on the never-call list" for one row
/// render, with the entry that covers it. Built by the coordinator as
/// `move |call| shared_check(&list, call)` over its one shared list, so a
/// file reload or a `Shift+E` add shows on the next render. A poisoned list
/// answers every call with a hit, as the engine refuses every call then.
/// Read only: the TUI can never write the transmit-safety list through it.
pub type NeverCallLookup =
    Arc<dyn Fn(&str) -> Option<pancetta_core::never_call::NeverCallHit> + Send + Sync>;

pub struct App {
    pub config: Config,
    pub should_quit: bool,
    pub active_panel: ActivePanel,

    // UI State
    pub terminal_size: (u16, u16),
    pub qrz_stations: HashMap<String, QrzStationInfo>,
    statuses: crate::status::StatusMessages,
    pub theme: Theme,
    /// Retained diagnostic-event history (docs/observability-diagnostics-
    /// plan.md Layer 1) — unlike the expiring transient status ring, this is a bounded scrollback of WHY things happened:
    /// QSO outcomes, drops, rejects. Toggled into view alongside the
    /// existing panels; see `ActivePanel`.
    pub diagnostic_events: VecDeque<DiagnosticEventRecord>,
    /// Retained terminal-QSO outcome history (docs/observability-
    /// diagnostics-plan.md Layer 2 — the Recent-QSOs panel). Sibling ring
    /// to `diagnostic_events`, same push-back/evict-oldest ordering, but a
    /// tighter 50-entry cap (Task 3 renders this; this field is just the
    /// bounded ring + relay wiring).
    pub recent_qsos: VecDeque<RecentQsoOutcome>,
    /// Shift+D overlay visibility for `diagnostic_events`.
    pub show_diagnostics: bool,
    /// Shift+S overlay visibility for the consolidated station-health panel
    /// (docs/observability-diagnostics-plan.md Layer 3). A snapshot view,
    /// not a scrollback like `show_diagnostics`.
    pub show_health: bool,
    /// PAN-89: first visible line of the Shift+S panel (rendered lines,
    /// after wrapping) — its readiness section can outgrow the panel at
    /// 80×24. Reset to 0 on open; clamped by the key handler and again by
    /// the renderer.
    pub health_scroll: u16,
    /// Shift+R overlay visibility for `recent_qsos` (docs/observability-
    /// diagnostics-plan.md Layer 2 — the Recent-QSOs panel). Sibling toggle
    /// to `show_diagnostics`; lowercase `r` is taken (Re-send last TX), so
    /// this uses R.
    pub show_recent_qsos: bool,
    pub show_why: bool,
    pub why_scroll: u16,
    /// Scroll cursor into `diagnostic_events` while the overlay is open.
    pub diagnostics_scroll: usize,
    /// Scroll cursor into `recent_qsos` while the overlay is open. Same
    /// semantics as `diagnostics_scroll`.
    pub recent_qsos_scroll: usize,
    /// PAN-569: the last heard-by snapshot the coordinator relayed. `None`
    /// while heard-by is off (no snapshot is ever sent then). Display only.
    pub heard_by: Option<crate::heard_by::HeardBySnapshot>,
    /// PAN-575: read-only LoTW recent-upload verdict for one callsign,
    /// cloned from the coordinator's shared activity table. `None` while
    /// the feature is off, so no marker renders. Display only: it never
    /// changes a score, a gate or a stored field.
    pub lotw_lookup: Option<LotwRecentLookup>,
    /// PAN-589: read-only never-call verdict for one callsign, read from
    /// the coordinator's shared list at render time. `None` in `--plain`
    /// and in tests that install none, so no marker renders. Display only:
    /// it never changes a score, a gate or a stored field.
    pub never_call_lookup: Option<NeverCallLookup>,
    /// PAN-569: heard-by overlay visibility.
    pub show_heard_by: bool,
    /// PAN-569: scroll cursor into the heard-by rows while the overlay is open.
    pub heard_by_scroll: usize,
    /// PAN-344: latest per-QSO upload statuses, merged by UUID and revision
    /// from the relay's full bounded snapshots (2 s health tick). Bounded to
    /// 100 entries; rows look their UUID up here.
    pub qso_uploads: Vec<crate::upload_status::QsoUploadStatus>,
    /// PAN-344: the typed completion toast, owned by a QSO UUID. Rendered
    /// through the status-text slot (after compose precedence) so periodic
    /// component status updates cannot erase it.
    pub completion_toast: Option<crate::upload_status::CompletionToast>,
    /// Count of QSOs completed this session (Task 20d). Counted TUI-side
    /// from the diagnostic-event stream that already flows — no new bus
    /// message — by matching the exact completion text the coordinator
    /// emits (`"QSO with {call} logged (RST …/…)"`, target "qso", Info
    /// level). Rendered as "QSOs: {n}" in the title bar once n > 0.
    pub session_completed: u32,
    /// Count of QSOs failed this session (Layer 3 health panel sibling to
    /// `session_completed`). Counted TUI-side from the same DiagnosticEvent
    /// stream, matching the coordinator's exact failure text ("QSO failed:
    /// {reason}", target "qso", Warn) from `coordinator/qso.rs`'s
    /// `QsoFailed` handler.
    pub session_failed: u32,
    /// Count of TX drops this session (stale-TX-for-ended-QSO, multi-TX
    /// per-item/whole-bundle stale drops) — matches the "tx.policy"-target
    /// "dropping stale ..." diagnostic texts added in the 2026-07-12
    /// tx.policy observability-wiring pass (docs/DECISIONS/tui.md).
    /// Deliberately does NOT count TxPolicy-Disabled blocks (an intentional
    /// operator action, not a drop), the non-TX-message re-enqueue-failure
    /// diagnostic (an internal error, not a drop), or the backlog-coalesce
    /// summary line ("TX backlog coalesced: ... dropped N for ended QSOs
    /// ...") — that summary's text doesn't start with "dropping stale" and,
    /// even if matched, embeds its own drop count rather than always being
    /// exactly one drop, so a simple +1-per-event tally can't represent it
    /// correctly; not worth parsing out for a diagnostics counter.
    pub session_tx_drops: u32,
    /// Set by the first `x` press (Task 20f — confirm-on-`x`); a second
    /// press within `CLEAR_CONFIRM_WINDOW` actually clears decodes. `None`
    /// = not armed.
    pub clear_armed_at: Option<std::time::Instant>,

    // Data
    pub decoded_messages: VecDeque<DecodedMessageView>,
    /// Last 10 QSO outcomes, most recent first (#165). Capped in
    /// `push_qso_history`.
    pub qso_history: VecDeque<QsoHistoryItem>,
    /// Active QSOs (supports multiple concurrent QSOs).
    pub qso_statuses: Vec<QsoStatus>,
    /// Snapshot of in-progress QSOs pushed by the coordinator on every
    /// QSO state change. Rendered in a 1-row banner above Band Activity
    /// so operators see who they're mid-conversation with at all times.
    pub active_qsos: Vec<ActiveQsoBanner>,
    /// Cross-parity manual calls waiting in the queue (#40). Pushed alongside
    /// `active_qsos` in every `ActiveQsosUpdate`. The QSO Status panel renders
    /// these as a "Queued" section so the operator knows a call is waiting
    /// rather than silently dropped.
    pub pending_calls: Vec<PendingCallBanner>,
    /// Selection cursor into the active-QSO set (and the QSO Status panel),
    /// driving which QSO the abort/re-send management keys target. Clamped
    /// to the active set whenever it changes.
    pub qso_cursor: usize,
    /// The `qso_id` the QSO cursor is pinned to (Batch 2 #5). The active-QSO
    /// list grows/shrinks and (pre-Batch-2) re-ordered between snapshots, so a
    /// bare positional cursor silently retargeted `k`/`r` onto a different QSO.
    /// We pin the SELECTED QSO's id and re-derive `qso_cursor` from it on every
    /// snapshot (`clamp_qso_selection`); cursor moves re-pin. `None` = not yet
    /// pinned (track whatever is at `qso_cursor`).
    qso_pinned_id: Option<String>,
    pub station_info: StationInfo,
    pub dx_stations: HashMap<String, DxStation>,
    /// Per-callsign US state/territory (UPPERCASE callsign → canonical
    /// 2-letter code), fed by `TuiMessage::StationState`. Kept OUT of
    /// `DxStation` because it is a stable per-callsign attribute rather than
    /// a per-spot observation, and because it must survive a station
    /// re-appearing from a different source (PAN-85 / D5).
    pub dx_states: HashMap<String, String>,
    /// Rebuilt before each frame; deliberately absent from band snapshots.
    dx_need: HashMap<String, crate::dx_need::DxNeedStatus>,
    pub band_activity_scroll: usize,
    /// The callsign the Band Activity cursor is pinned to. The list reorders
    /// on EVERY decode window (directed-at-us pinned first, then newest-first),
    /// so a bare positional index silently retargets Space onto a different
    /// station. Same pattern as `dx_hunter_pinned_call` / `qso_pinned_id`.
    /// `None` = not yet pinned (track whatever is at `band_activity_scroll`).
    band_activity_pinned_call: Option<String>,
    /// PAN-566: the Band Activity display filter (preset plus text). Applied
    /// only inside `displayed_messages()`; never saved, never leaves the TUI.
    pub band_filter: crate::band_filter::BandFilter,
    /// PAN-566: the open filter-text prompt and what its Esc restores.
    pub band_filter_prompt: crate::band_filter::BandFilterPrompt,
    /// PAN-573: the CQ modifier the CQ key sends (`CQ POTA <call> <grid>`),
    /// already normalised by the shared validator. Session only: no config
    /// key, nothing written to disk, `None` in a fresh App.
    pub cq_modifier: Option<String>,
    /// PAN-573: the open `Shift+J` CQ modifier prompt.
    pub cq_modifier_prompt: crate::cq_modifier::CqModifierPrompt,
    /// PAN-590: whether DX Hunter lists rows for stations only the network
    /// (cqdx.io or the DX cluster) reported, which neither pancetta nor its
    /// same-host WSJT-X heard. Seeded from `[ui.dx_hunter]
    /// show_network_spots` (default off) and flipped for the session by `n`
    /// in DX Hunter. Display only: applied inside `displayed_dx_stations()`;
    /// hidden rows stay in `dx_stations` and keep receiving network data.
    pub show_network_spots: bool,
    pub dx_hunter_scroll: usize,
    /// The callsign the DX-Hunter cursor is pinned to. The DX-Hunter list
    /// re-sorts and grows under the cursor (needed-first / priority-desc),
    /// so a bare positional index silently retargets Space/Enter onto a
    /// different station when a higher-priority spot arrives. We pin the
    /// SELECTED callsign and re-derive `dx_hunter_scroll` from it after
    /// every list mutation (`clamp_dx_hunter_selection`), falling back to a
    /// clamp if the pinned call left the list. `None` means "not yet pinned"
    /// (track whatever is at `dx_hunter_scroll`).
    dx_hunter_pinned_call: Option<String>,
    /// Selection cursor into the Callers panel (the list of stations calling
    /// us). Indexes `App::displayed_callers()`; clamped when that list changes.
    pub callers_scroll: usize,
    /// The callsign the Callers cursor is pinned to. The Callers list is
    /// newest-first and grows as new callers arrive at row 0, which would
    /// otherwise shift the operator's selection (and the Enter reply-target)
    /// onto whoever just called. We pin the SELECTED caller's callsign and
    /// re-derive `callers_scroll` from it on every list change
    /// (`clamp_callers_selection`). `None` means "not yet pinned".
    callers_pinned_call: Option<String>,
    /// Operator override for the reply sequence step in the Callers panel.
    /// `None` means "use the smart default classified from the selected
    /// caller's last message". Reset to `None` whenever the selected caller
    /// changes, so each freshly-selected caller starts at its own smart
    /// default. Left/Right (when the Callers panel is focused) cycle this.
    pub caller_reply_override: Option<pancetta_core::ResponseStep>,
    /// The callsign the `caller_reply_override` applies to. Used to detect a
    /// selection change and reset the override.
    caller_override_for: Option<String>,

    // Audio processing
    pub audio_device: Option<String>,
    pub is_monitoring: bool,
    pub audio_level: f32,
    /// Last rig S-meter reading, in hamlib STRENGTH convention: dB
    /// relative to S9 (0 = S9, -54 ≈ S0, +20 = S9+20). `None` until the
    /// first reading arrives (no rig, or rig doesn't report STRENGTH).
    pub signal_strength_db: Option<i32>,
    /// Last SWR reading (e.g. 1.3) from the rig while keyed, and when it
    /// arrived. Shown in the status bar only during TX; goes stale after 5s.
    pub swr: Option<f32>,
    pub swr_at: Option<UtcTimestamp>,
    /// PAN-291: last keyed forward-power/ALC reading and when it arrived.
    /// Live for [`TX_METER_LIVE_SECS`] after it arrives.
    pub tx_meter: Option<pancetta_core::tx_meter::TxMeterReading>,
    pub tx_meter_at: Option<UtcTimestamp>,
    /// PAN-291: which TX meters this Hamlib session reads, and the ALC
    /// warning limit when the warning is on. `None` until announced.
    pub tx_meter_capability: Option<pancetta_core::tx_meter::TxMeterCapability>,
    /// Station-confirmed TX audio drive and its configured ceiling, in dB.
    pub tx_drive: Option<(f32, f32)>,
    /// Selected band drive mode, supplied by the coordinator.
    pub tx_drive_mode: Option<pancetta_core::tx_drive_mode::TxDriveMode>,
    /// Whether the rig currently reports usable ALC for Auto drive.
    pub tx_drive_available: bool,
    /// When `signal_strength_db` was last updated. Used to render the
    /// S-meter as stale ("---") if the rig stops reporting.
    pub signal_strength_at: Option<UtcTimestamp>,
    pub pipeline_health: Option<PipelineHealth>,
    /// `true` when autonomous mode is enabled but the operator has gone idle
    /// past the presence window, so the coordinator is suppressing autonomous
    /// *initiation* (FCC §97.221). Set each frame by the TUI run loop; drives a
    /// title-bar prompt telling the operator to press a key to resume CQ/pounce.
    pub autonomous_init_paused: bool,
    pub color_capability: ColorCapability,
    pub waterfall_data: Vec<Vec<f32>>,
    /// Waterfall colour palette (PAN-389), seeded from `config.ui.waterfall`
    /// and changed live by `b`/`B` with the waterfall focused. Display only.
    pub waterfall_palette: pancetta_config::ui::WaterfallPalette,
    /// Waterfall display gain in dB (PAN-389), seeded from
    /// `config.ui.waterfall` and stepped live by `{`/`}`. Applied at render
    /// time only: it never changes `waterfall_data`, which the TX allocator
    /// and `t` key read.
    pub waterfall_gain_db: f32,

    // Autonomous operator
    pub autonomous_status: Option<AutonomousStatus>,

    // Device selection modal
    pub device_selection: DeviceSelectionState,

    // Rig config picker modal (PAN-59)
    pub rig_selection: RigSelectionState,

    // Help overlay
    pub help_visible: bool,
    /// PAN-88: first visible body line of the `?` overlay (rendered lines,
    /// after wrapping). Reset to 0 every time the overlay opens; clamped by
    /// the key handler and again by the renderer.
    pub help_scroll: u16,

    /// True while the operator-confirm-quit modal is visible. `q` opens
    /// it; `y`/`Enter` confirms (sends `TuiCommand::Quit`); `n`/`Esc`/`q`
    /// dismisses. Modal blocks all other keys while visible.
    pub quit_confirm_visible: bool,

    /// Frequency-entry modal (Shift+F). See `FreqModalState`.
    pub freq_modal: FreqModalState,
    /// TX-audio-offset modal (`o` key). See `OffsetModalState`.
    pub offset_modal: OffsetModalState,
    pub watchlist_modal: OffsetModalState,
    /// PAN-589: the `Shift+E` never-call entry modal (callsign or `PREFIX*`).
    pub never_call_modal: OffsetModalState,
    pub pinned_callsigns: std::collections::HashSet<String>,
    /// Held TX audio offset in Hz, or `None` when in Auto mode. Set
    /// optimistically on the TUI side when the operator applies the offset
    /// modal; the coordinator echo is authoritative.
    pub tx_offset_hold_hz: Option<u64>,
    /// Active split TX dial in Hz for display (0 = simplex). Set optimistically
    /// when the operator applies split; the authoritative atomic lives in the
    /// coordinator.
    pub split_tx_hz: u64,
    /// True once this session has shown the out-of-band acknowledgment modal,
    /// so it is shown at most once per session.
    pub out_of_band_warned: bool,
    /// True while the required out-of-band acknowledgment modal is visible.
    pub out_of_band_ack_visible: bool,
    /// The TX RF (Hz) that triggered the out-of-band modal (for its message).
    pub out_of_band_rf_hz: u64,

    /// hb-161 — Phase 5 emergency-stop banner state. Flipped to `true`
    /// the moment the operator presses Shift+Q; the UI renders a red
    /// "STOPPED BY OPERATOR" banner over the main view. Cleared by Esc.
    /// The actual side effects (TX abort, autonomous-off, CQ-stop) are
    /// driven by the `TuiCommand::OperatorEmergencyStop` event the
    /// coordinator handles — this field is just the visual signal so
    /// the operator sees the keypress was received even if the
    /// command-forwarding loop is briefly stalled.
    pub stopped_by_operator: bool,

    /// Fox (DXpedition operator) mode. Flipped optimistically on `Shift+X`
    /// for immediate chip feedback; the coordinator's `SetFoxMode` handler
    /// is the authoritative state machine (starts repeating CQ, raises the
    /// concurrent caller-answer cap to `fox_max_streams`). Defaults to
    /// `false` (Fox mode off).
    pub fox_mode: bool,

    // TX input
    pub tx_input_buffer: String,
    pub tx_input_cursor: usize,
    /// `true` while the operator is composing a free-text TX message (entered
    /// with `/`). In compose mode every `Char`/`Backspace` edits
    /// `tx_input_buffer` instead of triggering a command, Enter sends + exits,
    /// and Esc cancels + exits. Outside compose mode, letters are commands
    /// only — stray keystrokes never feed the TX buffer (the historic bug:
    /// command keys and free-text input shared the same flat keymap).
    pub compose_mode: bool,
    pub is_transmitting: bool,
    pub tx_frequency_offset: f64,

    /// Global tri-state TX policy, mirrored from the coordinator's
    /// `TxPolicyUpdate` echo (and flipped optimistically on the `g` /
    /// Shift+Q keys for instant feedback). Drives the bold, color-coded
    /// TX-policy banner. Defaults to `Full`.
    pub tx_policy: pancetta_core::TxPolicy,
    /// Operator TX-frequency mode (Hold/Auto), flipped optimistically on `f`
    /// for instant chip feedback; the coordinator flips the authoritative
    /// shared atomic. Hold (default) keeps the operator's picked offset sticky.
    pub tx_freq_mode: pancetta_core::TxFreqMode,
    /// Live decode-effort preset label ("ECO"/"STANDARD"/"DEEP"/"MAX"/"AUTO",
    /// decoder-speed-overhaul Task 15), mirrored from the coordinator's
    /// `DecodeEffortUpdate` echo (`e` keybinding). No optimistic local flip —
    /// only the coordinator knows the resolved hardware tier `Auto` needs to
    /// pick the right budget. Loaded from `~/.pancetta/tui_state.json` at
    /// startup and persisted alongside `active_view` on every change; the
    /// coordinator's startup echo corrects a stale persisted guess within
    /// the first health tick regardless. Drives the "DECODE: <PRESET>"
    /// title-bar chip. Decode timing and budget exhaustion appear in Shift+S health.
    pub decode_effort: String,
    /// The message currently being transmitted (NOW-SENDING), if any.
    /// Updated from the coordinator's `TxQueueUpdate`.
    pub tx_now_sending: Option<TxQueueItem>,
    /// Items queued for an upcoming slot but not yet on the air.
    pub tx_queued: Vec<TxQueueItem>,

    /// Rig connection state for the station-panel badge, mirrored from the
    /// coordinator's `RigStatusUpdate`. Defaults to `NotConnected`.
    pub rig_connected: RigConnDisplay,
    /// `true` when TX audio is routed to the system default output rather than
    /// an explicit rig CODEC (the "PTT keys, audio on speakers" misconfig).
    /// Drives a persistent station-panel warning badge. Mirrored from the
    /// coordinator's `AudioOutputDefault` message.
    pub tx_output_default: bool,
    /// RX capture fell back to a device other than the configured one.
    pub input_fallback: bool,
    /// PAN-89: latest coordinator readiness snapshot (`None` until the
    /// relay's first push, which the strip shows as `… CHECKING`).
    pub station_readiness: Option<crate::readiness::StationReadiness>,
    pub contest_score: Option<pancetta_qso::contest::ledger::ContestScoreUpdate>,
    /// PAN-89: sticky error alerts from `TuiMessage::Error`, oldest first,
    /// capped at `readiness::ALERT_CAP`. They stay on the readiness strip
    /// until acknowledged with `!` or resolved by `TuiMessage::ErrorResolved`;
    /// decodes can't erase them.
    pub alerts: VecDeque<crate::readiness::Alert>,
    /// PAN-89: warnings the operator acknowledged with `!`. Pruned to the
    /// still-active conditions whenever readiness inputs update, so an ack
    /// covers one episode and a recurrence shows again.
    pub acknowledged_readiness: HashSet<crate::readiness::ReadinessKey>,
    next_alert_id: u64,

    // Band/frequency tracking
    pub current_band_index: usize,
    /// Frequency reported by the radio (via hamlib), if known. In MHz.
    pub radio_frequency: Option<f64>,
    /// PAN-496: whether the band selection reflects the rig. False at launch,
    /// when `current_band_index` is only the configured starting frequency;
    /// the first rig report adopts the rig's band, and any band change the
    /// operator or coordinator makes first sets it so that report can't undo it.
    rig_band_synced: bool,
    /// PAN-475: last dial commanded by a band key, Shift+F or spot QSY.
    commanded_dial: Option<(u64, std::time::Instant)>,
    /// PAN-532: counts dial commands, so a mode-switch retune confirmation can
    /// tell whether the operator commanded a dial after the switch.
    dial_command_seq: u64,
    /// PAN-532: `dial_command_seq` when the displayed mode last changed.
    mode_change_dial_seq: u64,
    /// Per-band snapshot cache. On every band switch we stash the band we are
    /// leaving (its decoded messages — the source of BOTH the Band Activity and
    /// Callers lists — and its DX-Hunter stations) keyed by band name with a
    /// timestamp, then clear the live lists. Switching BACK to a band within
    /// [`Self::BAND_CACHE_TTL_SECS`] restores that snapshot so the operator does
    /// not lose who was calling them; an older snapshot is dropped (start
    /// fresh). Bounded to [`Self::BAND_CACHE_MAX`] bands and pruned of stale
    /// entries on each switch so it can't grow without bound.
    band_cache: HashMap<String, BandSnapshot>,

    /// The operator's selected activity view (Phase 2 TUI redesign). `v`/`V`
    /// cycle it; persisted to `~/.pancetta/tui_state.json` so it survives a
    /// restart. `Operate` (the default) renders today's layout unchanged;
    /// later tasks (5-7) make Hunt/Run/Monitor render differently.
    pub active_view: crate::view::ActiveView,

    /// When `true`, `z` has zoomed the focused panel (`active_panel`) to
    /// fill the whole content area, bypassing the active view's grid
    /// layout entirely. Orthogonal to `active_view` — zoom works the same
    /// regardless of which of the 4 views is selected. `z` toggles it;
    /// Esc or Tab also clear it. Never persisted (session-only, like
    /// `help_visible`).
    pub zoomed: bool,

    /// Latest TX-placement instrument snapshot (relayed from
    /// `MessageType::TxPlacementUpdate` via `apply_placement`). `None` until
    /// the first snapshot arrives. Tasks 11-16 render/interact with this.
    pub placement: Option<PlacementView>,
    /// Selection cursor into `placement.slices`. Clamped to
    /// `slices.len().saturating_sub(1)` on every `apply_placement` call so a
    /// shorter new snapshot never leaves the cursor pointing past the end.
    pub placement_cursor: usize,
    /// When the operator "parked" a TX-placement pick, if any. `None` = not
    /// parked. Set/cleared by later tasks (12).
    pub parked_since: Option<UtcTimestamp>,
    /// `(parked frequency Hz, openness code 0-3 at that frequency's bin)`
    /// as of the LAST `apply_placement` call — the edge-detect baseline for
    /// the one-shot parked-slice degradation warning (Task 14). The
    /// frequency and code are bundled in one tuple so they can never drift
    /// apart: `apply_placement` always updates/resets BOTH together, never
    /// just the code. This matters because the operator can re-park to a
    /// DIFFERENT frequency (Enter-park or the `o` modal, both in
    /// `tui_runner.rs`) faster than a `PlacementView` snapshot arrives
    /// (~every 15s FT8 window) — without the frequency half, the next
    /// `apply_placement` call would compare the NEW frequency's fresh code
    /// against the OLD frequency's stale code and could fire a spurious (or
    /// miss a real) warning. `None` whenever no park is active
    /// (`tx_offset_hold_hz.is_none()`), so unparking/re-parking always
    /// starts a fresh baseline (no stale comparison against a frequency
    /// that's no longer held). Updated on every `apply_placement` call
    /// regardless of whether the warning fired.
    pub park_coverage_last: Option<(u64, u8)>,
}

/// The key `dx_states` is stored under (PAN-85): trimmed, uppercased, and with
/// an FT8 i3=4 hash-render resolved to the plain callsign it stands for, so a
/// decode heard as `"<W5ABC>"` shares one entry with `"W5ABC"` — the same
/// normalization the coordinator's `CachedStationLookup` applies on its side
/// of the wire (`pancetta::priority_evaluator::resolved_identity`). Returns
/// `None` for the unresolved hash-miss placeholder `"<...>"`, which carries no
/// station identity and must never key a state.
fn station_state_key(callsign: &str) -> Option<String> {
    let upper = callsign.trim().to_uppercase();
    pancetta_core::callsign::resolve_hash_render(&upper).map(str::to_string)
}

/// The key (and displayed callsign) of a `dx_stations` row: the decoded
/// callsign with a resolved FT8 hash-render unwrapped, so a station heard both
/// as `"6W/IK2HKT"` and as `"<6W/IK2HKT>"` is one DX Hunter row instead of two
/// that split its decodes (and lose the entity on the bracketed one). Case is
/// left as received; the unresolved placeholder `"<...>"` passes through
/// unchanged for callers to filter.
fn dx_row_call(callsign: &str) -> &str {
    pancetta_core::callsign::resolve_hash_render(callsign).unwrap_or(callsign)
}

/// Peak intensity in the latest waterfall row within ±radius_hz of center_hz.
fn spectral_peak(row: &[f32], center_hz: f64, radius_hz: f64, range: (f64, f64)) -> f32 {
    if row.is_empty() {
        return 0.0;
    }
    let (lo, hi) = range;
    let width = row.len() as f64;
    let bin_hz = (hi - lo) / width;
    if bin_hz <= 0.0 {
        return 0.0;
    }
    let center_bin = ((center_hz - lo) / bin_hz) as isize;
    let radius_bins = (radius_hz / bin_hz).ceil() as isize;
    let lo_bin = center_bin.saturating_sub(radius_bins).max(0) as usize;
    let hi_bin = (center_bin + radius_bins).max(0) as usize;
    let hi_bin = hi_bin.min(row.len() - 1);
    if lo_bin > hi_bin {
        return 0.0;
    }
    row[lo_bin..=hi_bin].iter().copied().fold(0.0f32, f32::max)
}

impl App {
    pub async fn new(config: Config, audio_device: Option<String>) -> Result<Self> {
        let station_info = StationInfo {
            call_sign: config.station.call_sign.clone(),
            grid_square: config.station.grid_square.clone(),
            power: config.station.power,
            antenna: config.station.antenna.clone(),
            rig: config.station.rig.clone(),
            operating_frequency: config.station.default_frequency,
            // Station-wide active operating mode (FT8/FT4/FT2) from [rig].mode
            // (carried on StationConfig); backs the title-bar mode chip
            // (rendered only when != FT8).
            mode: config.station.mode.clone(),
            entity_name: pancetta_core::dxcc::entity_for_callsign(&config.station.call_sign)
                .map(str::to_string),
        };

        // Find the band index matching the default frequency
        let default_band_index = config
            .bands
            .bands
            .iter()
            .position(|b| {
                station_info.operating_frequency >= b.frequency_range.0
                    && station_info.operating_frequency <= b.frequency_range.1
            })
            .unwrap_or(5); // fallback to 20m

        // PAN-270: best-effort first-frame labels from the coordinator-owned
        // session file (see the struct-literal fields below).
        let (session_tx_freq_mode, session_decode_effort_label) = Self::load_session_labels();

        let mut app = Self {
            config: config.clone(),
            should_quit: false,
            active_panel: ActivePanel::BandActivity,
            terminal_size: (80, 24),
            qrz_stations: HashMap::new(),
            statuses: {
                let mut statuses = crate::status::StatusMessages::default();
                statuses.push(
                    "Pancetta TUI Ready".into(),
                    pancetta_core::DiagnosticLevel::Info,
                    crate::status::Origin::Local,
                    None,
                    None,
                    std::time::Instant::now(),
                );
                statuses
            },
            theme: Theme::for_name(config.ui.theme),
            diagnostic_events: VecDeque::with_capacity(500),
            recent_qsos: VecDeque::with_capacity(50),
            show_diagnostics: false,
            show_health: false,
            health_scroll: 0,
            show_recent_qsos: false,
            show_why: false,
            why_scroll: 0,
            diagnostics_scroll: 0,
            recent_qsos_scroll: 0,
            heard_by: None,
            show_heard_by: false,
            heard_by_scroll: 0,
            lotw_lookup: None,
            never_call_lookup: None,
            qso_uploads: Vec::new(),
            completion_toast: None,
            session_completed: 0,
            session_failed: 0,
            session_tx_drops: 0,
            clear_armed_at: None,
            decoded_messages: VecDeque::with_capacity(1000),
            qso_history: VecDeque::with_capacity(10),
            qso_statuses: Vec::new(),
            active_qsos: Vec::new(),
            pending_calls: Vec::new(),
            qso_cursor: 0,
            qso_pinned_id: None,
            station_info,
            dx_stations: HashMap::new(),
            dx_states: HashMap::new(),
            dx_need: HashMap::new(),
            band_activity_scroll: 0,
            band_activity_pinned_call: None,
            band_filter: crate::band_filter::BandFilter::default(),
            band_filter_prompt: crate::band_filter::BandFilterPrompt::default(),
            cq_modifier: None,
            cq_modifier_prompt: crate::cq_modifier::CqModifierPrompt::default(),
            show_network_spots: config.ui.dx_hunter.show_network_spots,
            dx_hunter_scroll: 0,
            dx_hunter_pinned_call: None,
            callers_scroll: 0,
            callers_pinned_call: None,
            caller_reply_override: None,
            caller_override_for: None,
            audio_device,
            is_monitoring: false,
            audio_level: 0.0,
            signal_strength_db: None,
            signal_strength_at: None,
            swr: None,
            swr_at: None,
            tx_meter: None,
            tx_meter_at: None,
            tx_meter_capability: None,
            tx_drive: None,
            tx_drive_mode: None,
            tx_drive_available: false,
            pipeline_health: None,
            autonomous_init_paused: false,
            color_capability: ColorCapability::detect(),
            waterfall_data: Vec::new(),
            waterfall_palette: config.ui.waterfall.palette,
            waterfall_gain_db: config.ui.waterfall.gain_db,
            autonomous_status: None,
            device_selection: DeviceSelectionState::new(),
            rig_selection: RigSelectionState::new(),
            help_visible: false,
            help_scroll: 0,
            quit_confirm_visible: false,
            freq_modal: FreqModalState::default(),
            offset_modal: OffsetModalState::default(),
            watchlist_modal: OffsetModalState::default(),
            never_call_modal: OffsetModalState::default(),
            pinned_callsigns: Default::default(),
            tx_offset_hold_hz: None,
            split_tx_hz: 0,
            out_of_band_warned: false,
            out_of_band_ack_visible: false,
            out_of_band_rf_hz: 0,
            stopped_by_operator: false,
            fox_mode: false,
            tx_input_buffer: String::new(),
            tx_input_cursor: 0,
            compose_mode: false,
            is_transmitting: false,
            tx_frequency_offset: 1500.0,
            tx_policy: pancetta_core::TxPolicy::default(),
            // PAN-270: first-frame chip labels seeded best-effort from the
            // coordinator-owned session file (same file the coordinator
            // restores its atomics from), so a restored AUTO/MAX session
            // shows correctly from frame 1 with no flash of HOLD/AUTO. The
            // coordinator's startup seeds remain authoritative.
            tx_freq_mode: session_tx_freq_mode,
            decode_effort: session_decode_effort_label,
            tx_now_sending: None,
            tx_queued: Vec::new(),
            rig_connected: RigConnDisplay::default(),
            tx_output_default: false,
            input_fallback: false,
            station_readiness: None,
            contest_score: None,
            alerts: VecDeque::new(),
            acknowledged_readiness: HashSet::new(),
            next_alert_id: 0,
            current_band_index: default_band_index,
            radio_frequency: None,
            rig_band_synced: false,
            commanded_dial: None,
            dial_command_seq: 0,
            mode_change_dial_seq: 0,
            band_cache: HashMap::new(),
            active_view: Self::load_persisted_view(),
            zoomed: false,
            placement: None,
            placement_cursor: 0,
            parked_since: None,
            park_coverage_last: None,
        };
        // PAN-419: focus starts on Band Activity, which a saved Run view
        // does not draw.
        app.focus_a_drawn_panel();

        // Initialize audio monitoring if device specified
        if let Some(device) = app.audio_device.clone() {
            app.start_audio_monitoring(&device).await?;
        }

        info!("Terminal color capability: {:?}", app.color_capability);
        info!(
            "App initialized with station {}",
            app.station_info.call_sign
        );
        Ok(app)
    }

    /// Path to the persisted TUI state file (`~/.pancetta/tui_state.json`).
    /// `None` if the home directory can't be resolved.
    ///
    /// Test builds (`#[cfg(test)]`) never resolve the real file: they return
    /// only the thread-local override (see [`Self::set_test_tui_state_path`]),
    /// and an unset override means `None` — no state file, so loads fall back
    /// to their defaults and `persist_tui_state` skips the write (PAN-194). A
    /// test that needs persistence opts in with `set_test_tui_state_path`.
    /// Production builds always use [`Self::home_tui_state_path`].
    fn tui_state_path() -> Option<std::path::PathBuf> {
        #[cfg(test)]
        {
            TEST_TUI_STATE_PATH_OVERRIDE.with(|cell| cell.borrow().clone())
        }
        #[cfg(not(test))]
        {
            Self::home_tui_state_path()
        }
    }

    /// The real `<data-dir>/tui_state.json` (PAN-376: `--data-dir`, else
    /// `~/.pancetta`); `None` if no data directory can be resolved.
    fn home_tui_state_path() -> Option<std::path::PathBuf> {
        pancetta_core::data_dir::try_current().map(|d| d.join("tui_state.json"))
    }

    /// Test-only: point [`Self::tui_state_path`] at `path` for the calling
    /// thread only. Leaving it unset means "no state file" in test builds
    /// (defaults load, writes are skipped) — never the real
    /// `~/.pancetta/tui_state.json`, so only a test that needs persistence
    /// calls this.
    /// `#[tokio::test]` defaults to a current-thread runtime, so a value set
    /// here is visible for the rest of the test body (including any tasks
    /// it spawns) — unlike a process-global env var, a thread-local can't
    /// leak into (or race with) a *different* test running concurrently on
    /// another thread. Call this before constructing `App` or calling
    /// `cycle_view`, at the top of the test.
    #[cfg(test)]
    pub(crate) fn set_test_tui_state_path(path: std::path::PathBuf) {
        TEST_TUI_STATE_PATH_OVERRIDE.with(|cell| *cell.borrow_mut() = Some(path));
    }

    /// Load the operator's last-selected activity view from disk. Best-effort:
    /// a missing file, unreadable file, malformed JSON, or garbage value all
    /// fall back to `ActiveView::Operate` — never fails App construction.
    pub fn load_persisted_view() -> crate::view::ActiveView {
        Self::tui_state_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| {
                v.get("active_view")
                    .and_then(|x| x.as_str())
                    .map(String::from)
            })
            .map(|s| crate::view::ActiveView::from_str_or_default(&s))
            .unwrap_or(crate::view::ActiveView::Operate)
    }

    /// Read the coordinator-owned `~/.pancetta/session_state.json` for the
    /// TUI's FIRST-FRAME chip labels: `(tx_freq_mode, decode_effort_label)`
    /// (PAN-270). Best-effort and cosmetic — the coordinator's startup
    /// `TxFreqModeUpdate`/`DecodeEffortUpdate` seeds remain authoritative —
    /// but reading the same file the coordinator restores from means frame 1
    /// already shows the restored choices with no flash of HOLD/AUTO.
    /// Unknown or absent values fall back silently to the defaults (the
    /// coordinator owns the corrupt-file warning).
    pub fn load_session_labels() -> (pancetta_core::TxFreqMode, String) {
        let fallback = (pancetta_core::TxFreqMode::default(), "AUTO".to_string());
        let Some(path) = Self::session_state_path() else {
            return fallback;
        };
        let Some(text) = std::fs::read_to_string(path).ok() else {
            return fallback;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return fallback;
        };
        let mode = value
            .get("tx_freq_mode")
            .and_then(|x| x.as_str())
            .and_then(|s| match s {
                "HOLD" => Some(pancetta_core::TxFreqMode::Hold),
                "AUTO" => Some(pancetta_core::TxFreqMode::Auto),
                _ => None,
            })
            .unwrap_or(pancetta_core::TxFreqMode::default());
        let effort = value
            .get("decode_effort")
            .and_then(|x| x.as_str())
            .filter(|s| matches!(*s, "ECO" | "STANDARD" | "DEEP" | "MAX" | "AUTO"))
            .map(String::from)
            .unwrap_or_else(|| "AUTO".to_string());
        (mode, effort)
    }

    /// Path to the coordinator-owned session state file
    /// (`~/.pancetta/session_state.json`, PAN-270). `None` if the home
    /// directory can't be resolved.
    ///
    /// Test builds (`#[cfg(test)]`) never resolve the real file: they return
    /// only the thread-local override (see [`Self::set_test_session_state_path`]),
    /// and an unset override means `None` — no session file, so the
    /// first-frame labels fall back to their defaults (PAN-194 discipline).
    /// Production builds always use the real `~/.pancetta` path.
    fn session_state_path() -> Option<std::path::PathBuf> {
        #[cfg(test)]
        {
            TEST_SESSION_STATE_PATH_OVERRIDE.with(|cell| cell.borrow().clone())
        }
        #[cfg(not(test))]
        {
            Self::home_session_state_path()
        }
    }

    /// The real `<data-dir>/session_state.json` (PAN-376: `--data-dir`, else
    /// `~/.pancetta`); `None` if no data directory can be resolved.
    fn home_session_state_path() -> Option<std::path::PathBuf> {
        pancetta_core::data_dir::try_current().map(|d| d.join("session_state.json"))
    }

    /// Test-only: point [`Self::session_state_path`] at `path` for the
    /// calling thread only (PAN-270). Leaving it unset means "no session
    /// file" in test builds — never the real
    /// `~/.pancetta/session_state.json`. Same thread-local reasoning as
    /// [`Self::set_test_tui_state_path`].
    #[cfg(test)]
    pub(crate) fn set_test_session_state_path(path: std::path::PathBuf) {
        TEST_SESSION_STATE_PATH_OVERRIDE.with(|cell| *cell.borrow_mut() = Some(path));
    }

    /// Write the persisted field (`active_view`) to
    /// `~/.pancetta/tui_state.json`. PAN-270 removed the cosmetic
    /// `decode_effort` field: the coordinator-owned
    /// `~/.pancetta/session_state.json` is the single source of truth for
    /// the operator's TX-mode and effort choices (it drives the decoder, not
    /// just this chip), and this file now remembers only the TUI-local view
    /// preference. Best-effort: a write failure (e.g. no home dir, read-only
    /// filesystem) is silently ignored and never panics or fails the TUI.
    fn persist_tui_state(&self) {
        if let Some(p) = Self::tui_state_path() {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(
                &p,
                format!("{{\"active_view\":\"{}\"}}", self.active_view.as_str()),
            );
        }
    }

    /// Cycle the active view forward (`v`) or backward (`V`), persisting the
    /// new value best-effort — a write failure (e.g. no home dir, read-only
    /// filesystem) is silently ignored and never panics or fails the TUI.
    pub fn cycle_view(&mut self, forward: bool) {
        self.active_view = if forward {
            self.active_view.next()
        } else {
            self.active_view.prev()
        };
        // Hunt view narrows `displayed_messages()` to CQs + directed-at-us
        // (see `displayed_messages`); a row the cursor/pin was sitting on
        // (e.g. a third-party exchange) can vanish from the list the instant
        // we switch views. Without this, `band_activity_scroll` would keep
        // pointing past the shrunk list until the next decode arrived and
        // happened to trigger a clamp — Space would silently select nothing
        // in the meantime. Re-clamp immediately on every view switch (also a
        // no-op, harmless call for the common case where the list didn't
        // shrink).
        self.clamp_band_activity_selection();
        // PAN-419: the new view may not draw the focused panel (Monitor
        // draws neither QSO Status nor Callers, and Waterfall is Monitor's
        // alone); move focus onto one it does.
        self.focus_a_drawn_panel();
        self.persist_tui_state();
        self.statuses.push(
            crate::presentation::view_message(self.active_view).to_string(),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
    }

    /// Apply the coordinator's authoritative `DecodeEffortUpdate` echo
    /// (decoder-speed-overhaul Task 15, operator `e` keybinding). The TUI no
    /// longer persists the label (PAN-270): the coordinator's relay writes
    /// the choice into its own `~/.pancetta/session_state.json` when the
    /// keystroke is handled, and this file stopped carrying a cosmetic copy.
    pub fn set_decode_effort(&mut self, effort: String, budget_ms: u64) {
        self.statuses.push(
            format!("Decode effort: {} ({} ms budget)", effort, budget_ms),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Relay,
            None,
            None,
            std::time::Instant::now(),
        );
        self.decode_effort = effort;
    }

    /// Returns the `TuiCommand` to send as a result of this event, if any.
    /// `App` doesn't own the outgoing channel (only `TuiRunner` does, same
    /// as every key-event command send), so a click that needs to send one
    /// (click-to-park on the TX-placement strip) hands it back to the
    /// caller rather than sending it itself — mirroring how key events are
    /// dispatched in `tui_runner.rs`.
    pub async fn handle_mouse_event(
        &mut self,
        mouse: MouseEvent,
    ) -> Result<Option<crate::tui_runner::TuiCommand>> {
        use crossterm::event::{MouseButton, MouseEventKind};
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_up();
            }
            MouseEventKind::ScrollDown => {
                self.scroll_down();
            }
            MouseEventKind::Down(MouseButton::Left) => {
                return Ok(self.handle_left_click(mouse.column, mouse.row));
            }
            _ => {}
        }
        Ok(None)
    }

    /// Task 19: click-to-focus and click-to-park. Maps a left-click at
    /// absolute terminal coordinates `(x, y)` to a panel + row via the
    /// pure `ui::hit_test` — the SAME rect map `ui::draw` renders from, so
    /// a click always lands on the panel boundary the operator actually
    /// sees. A hit on any panel other than TxPlacement sets `active_panel`
    /// and moves+pins that panel's cursor to the clicked row, mirroring
    /// Tab + arrow-key navigation (reusing each panel's existing pin
    /// method — no new pinning logic). A hit on the TxPlacement panel's
    /// openness-STRIP row (row 0; other instrument rows just focus the
    /// panel) parks at the clicked frequency via `click_park_tx_placement`.
    fn handle_left_click(&mut self, x: u16, y: u16) -> Option<crate::tui_runner::TuiCommand> {
        let content_area = crate::contest_score::content(
            crate::ui::content_area(Rect::new(0, 0, self.terminal_size.0, self.terminal_size.1)),
            self.contest_score.as_ref(),
        );
        let (panel, row) = crate::ui::hit_test(
            self.active_view,
            self.zoomed,
            self.active_panel,
            content_area,
            self.contest_score.as_ref(),
            x,
            y,
            crate::ui::station_card::focused_qrz_info(self).is_some(),
        )?;

        // Compute from the pre-click focus and geometry, before changing panels.
        let dx_start = crate::ui::view_rects(
            self.active_view,
            self.zoomed,
            self.active_panel,
            content_area,
            crate::ui::station_card::focused_qrz_info(self).is_some(),
        )
        .into_iter()
        .find(|(p, _)| *p == ActivePanel::DxHunter)
        .map(|(_, area)| {
            crate::ui::dx_hunter::viewport(
                area,
                self.dx_hunter_scroll,
                self.active_panel == ActivePanel::DxHunter,
                self.displayed_dx_stations().len(),
            )
            .start
        })
        .unwrap_or(0);
        if panel != ActivePanel::TxPlacement {
            self.active_panel = panel;
            let row = row as usize;
            match panel {
                ActivePanel::BandActivity => {
                    let len = self.displayed_messages().len();
                    if len > 0 {
                        self.band_activity_scroll = row.min(len - 1);
                        self.pin_band_activity_selection();
                    }
                }
                ActivePanel::DxHunter => {
                    let len = self.displayed_dx_stations().len();
                    if len > 0 {
                        self.dx_hunter_scroll = (dx_start + row).min(len - 1);
                        self.repin_dx_hunter();
                    }
                }
                ActivePanel::Callers => {
                    let len = self.displayed_callers().len();
                    if len > 0 {
                        self.callers_scroll = row.min(len - 1);
                        self.repin_callers();
                    }
                }
                ActivePanel::QsoStatus => {
                    // `panel_row_offset`'s border+header subtraction assumes
                    // the multi-QSO table layout; with exactly one active
                    // QSO the panel instead renders a non-table detail view
                    // (issue #97 item 4). Harmless in practice: `row.min(0)`
                    // collapses to 0 regardless of what `row` resolved to,
                    // which is always the right (only) cursor position here.
                    if !self.active_qsos.is_empty() {
                        self.qso_cursor = row.min(self.active_qsos.len() - 1);
                        self.repin_qso_selection();
                    }
                }
                // The waterfall has no row cursor: a click only focuses it.
                ActivePanel::Waterfall => {}
                ActivePanel::TxPlacement => unreachable!("excluded by the guard above"),
            }
            return None;
        }

        // TxPlacement: focus the panel regardless of which row was clicked.
        self.active_panel = ActivePanel::TxPlacement;
        if row != 0 {
            // Only the openness strip (row 0) parks; the other instrument
            // rows (stream markers / BEST row / park line / freq axis)
            // just focus the panel, per the brief.
            return None;
        }
        self.click_park_tx_placement(x, content_area)
    }

    /// Row-0 (openness strip) click on the TX-placement instrument: map
    /// the clicked column to a frequency bin using the SAME column<->
    /// frequency scaling the strip renderer uses (`ui::tx_placement::
    /// freq_for_col` + `strip_width_for`, reused rather than
    /// re-derived), then park there — collision-aware per spec §2:
    /// a bin busy in BOTH windows (openness code 0) refuses to park;
    /// codes 1/2 (busy in exactly one window) park but name which window
    /// is busy; code 3 (fully clear) parks normally. Uses the EXISTING
    /// `TuiCommand::SetTxOffset` path (same one the `o` modal and the
    /// TxPlacement Enter-park key use) — no new command.
    fn click_park_tx_placement(
        &mut self,
        x: u16,
        content_area: Rect,
    ) -> Option<crate::tui_runner::TuiCommand> {
        let placement = self.placement.clone()?;
        let rect = crate::ui::view_rects(
            self.active_view,
            self.zoomed,
            self.active_panel,
            content_area,
            crate::ui::station_card::focused_qrz_info(self).is_some(),
        )
        .into_iter()
        .find(|(p, _)| *p == ActivePanel::TxPlacement)
        .map(|(_, r)| r)?;

        // Inner (border-stripped) geometry, mirroring `block.inner(area)`.
        if rect.width < 3 || x < rect.x + 1 {
            return None;
        }
        let inner_width = (rect.width - 2) as usize;
        let strip_width = crate::ui::tx_placement::strip_width_for(inner_width);
        let col = (x - (rect.x + 1)) as usize;
        if col >= strip_width {
            // Clicked the legend ("█both ▀E ▄O"), not the strip itself.
            return None;
        }

        let freq = crate::ui::tx_placement::freq_for_col(col, strip_width, placement.range)?;
        let n_bins = placement.openness.len();
        let bin = crate::ui::tx_placement::bin_index_for_freq(
            freq,
            placement.range,
            placement.bin_hz,
            n_bins,
        )?;
        let hz = freq.round().max(0.0) as u64;
        let code = placement.openness.get(bin).copied().unwrap_or(0);

        if code == 0 {
            self.statuses.push(
                format!("\u{26a0} {hz} Hz busy in both windows — not parking"),
                pancetta_core::DiagnosticLevel::Warn,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
            return None;
        }

        self.tx_offset_hold_hz = Some(hz);
        self.tx_freq_mode = pancetta_core::TxFreqMode::Hold;
        self.parked_since = Some(UtcTimestamp::now());
        self.statuses.push(
            match code {
                1 => format!("Parked at {hz} Hz (O) \u{2014} Even window busy"),
                2 => format!("Parked at {hz} Hz (E) \u{2014} Odd window busy"),
                _ => format!("Parked at {hz} Hz (E+O)"),
            },
            if code == 3 {
                pancetta_core::DiagnosticLevel::Info
            } else {
                pancetta_core::DiagnosticLevel::Warn
            },
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
        Some(crate::tui_runner::TuiCommand::SetTxOffset {
            offset_hz: Some(hz),
        })
    }

    pub async fn handle_resize(&mut self, width: u16, height: u16) -> Result<()> {
        self.terminal_size = (width, height);
        self.clamp_dx_hunter_selection();
        debug!("Terminal resized to {}x{}", width, height);
        Ok(())
    }

    pub async fn handle_audio_data(&mut self, data: Vec<f32>) -> Result<()> {
        self.process_audio_data(data).await
    }

    pub async fn handle_decoded_message(&mut self, message: DecodedMessageView) -> Result<()> {
        self.add_decoded_message(message).await
    }

    async fn start_audio_monitoring(&mut self, _device: &str) -> Result<()> {
        // Audio pipeline setup is handled by the coordinator, which creates
        // audio → DSP → FT8 → TUI channels before launching the TUI.
        // This method just sets the monitoring flag so the UI knows to expect data.
        // Standalone TUI operation (without coordinator) is not yet supported.
        self.is_monitoring = true;
        self.statuses.push(
            "Audio monitoring active (via coordinator)".to_string(),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
        info!("Audio monitoring flag set — pipeline managed by coordinator");
        Ok(())
    }

    pub async fn toggle_monitoring(&mut self) -> Result<()> {
        self.is_monitoring = !self.is_monitoring;
        self.statuses.push(
            if self.is_monitoring {
                "Audio monitoring enabled"
            } else {
                "Audio monitoring disabled"
            }
            .to_string(),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );

        info!(
            "Audio monitoring: {}",
            if self.is_monitoring {
                "enabled"
            } else {
                "disabled"
            }
        );
        Ok(())
    }

    async fn process_audio_data(&mut self, data: Vec<f32>) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // Calculate audio level (RMS)
        let sum_squares: f32 = data.iter().map(|&x| x * x).sum();
        self.audio_level = (sum_squares / data.len() as f32).sqrt();

        // Waterfall data comes from the DSP pipeline via TuiMessage::WaterfallData
        // We only compute audio level here, not fake FFT data
        Ok(())
    }

    pub async fn add_decoded_message(&mut self, message: DecodedMessageView) -> Result<()> {
        debug!("Adding decoded message: {}", message.message);

        // Add to band activity
        self.decoded_messages.push_back(message.clone());

        // Limit message history. pop_front removes the oldest, which
        // doesn't shift indices counted from the back, so the scroll
        // position stays valid through pruning.
        while self.decoded_messages.len() > 1000 {
            self.decoded_messages.pop_front();
        }

        // Update DX stations list — but never list OURSELVES. Self-decodes of
        // our own transmissions (and frames whose extracted callsign resolves to
        // our station call) must not appear as a DX entry. The `.filter()` makes
        // the `if let` simply not match for our own call, skipping the update.
        // (#42; unified via is_our_call which also catches compound forms like
        // K5ARH/P or EA8/K5ARH)
        //
        // PAN-16: also never list `"<...>"`, FT8's literal placeholder for an
        // i3=4 nonstandard-callsign hash the local hash table couldn't
        // resolve (pancetta-ft8's `parse_nonstd_call`). It's a legitimate,
        // correctly decoded frame — not filtered from `decoded_messages`
        // above — but it isn't a callsign at all and can never actually be
        // called, so it must not become a DX-Hunter/Callers entry. The
        // *resolved* hash form `<CALLSIGN>` (hash found in the table) is a
        // real, identifiable callsign and is deliberately NOT filtered here.
        if let Some(call_sign) = message
            .call_sign
            .as_ref()
            .filter(|c| !self.is_our_call(c) && c.as_str() != "<...>")
            .map(|c| dx_row_call(c).to_string())
        {
            let call_sign = &call_sign;
            // Keep a grid-less decode's grid only when the arriving receiver
            // may claim it. A native decode must discard a WSJT-X grid.
            let (grid_square, grid_origin) = if let Some(grid) = &message.grid_square {
                (
                    Some(grid.clone()),
                    Some(if message.external {
                        GridOrigin::External
                    } else {
                        GridOrigin::Native
                    }),
                )
            } else if let Some(row) = self.dx_stations.get(call_sign) {
                if !message.external && row.grid_origin == Some(GridOrigin::External) {
                    (None, None)
                } else {
                    (row.grid_square.clone(), row.grid_origin)
                }
            } else {
                (None, None)
            };
            // Audio offset where we heard this station, clamped into the
            // FT8 passband. Used by the Space call-target.
            let audio_offset_hz =
                (message.delta_freq as u64).clamp(AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ);
            let local_rank = self.calculate_dx_priority(&message);

            // Merge into any existing entry rather than wholesale-replacing
            // it. A blanket `insert` would clobber network metadata
            // (rarity_tier / reporter_count / is_notable / confidence /
            // best_snr_network) every time the same callsign is re-decoded
            // locally, making rows churn between rich (network-scored) and
            // bare (local-only) on each 15s slot. We update the fields a
            // local decode actually knows about and leave network metadata
            // intact.
            match self.dx_stations.get_mut(call_sign) {
                // PAN-381: pancetta's own receiver heard this station. A
                // WSJT-X decode (possibly another receiver or band) leaves
                // that row, and its call target, as pancetta heard it.
                Some(entry)
                    if message.external
                        && matches!(entry.source, SpotSource::Local | SpotSource::Both) => {}
                Some(entry) => {
                    // A network-only rank may have used the frame's local need
                    // verdict. Once heard locally, keep the spot's cqdx rank
                    // as the independent network half of the mixed row.
                    if entry.local_rank.is_none()
                        && entry.network_rank.is_some_and(|rank| {
                            rank.factors.is_some_and(|f| {
                                f.need_source == pancetta_qso::priority::NeedSource::LocalLogbook
                            })
                        })
                    {
                        let at = entry.network_rank.unwrap().at;
                        entry.network_rank = Some(entry.score_network_spot(at));
                    }
                    entry.grid_square = grid_square;
                    entry.grid_origin = grid_origin;
                    entry.frequency = message.frequency;
                    entry.band = band_from_mhz(message.frequency);
                    entry.mode = message.mode.clone();
                    entry.last_seen = message.timestamp;
                    entry.snr = message.snr;
                    entry.distance = message.distance;
                    entry.bearing = message.bearing;
                    entry.worked_before = message.worked_before;
                    entry.needed = message.needed;
                    entry.atno = message.atno;
                    entry.band_needed = message.band_needed;
                    entry.audio_offset_hz = Some(audio_offset_hz);
                    entry.slot_parity = message.slot_parity;
                    // A station previously known only from the network is
                    // now also heard locally → upgrade to Both. A
                    // local-only station stays Local. PAN-381: a native
                    // decode upgrades an external row; an external decode
                    // never downgrades a locally heard one.
                    entry.source = entry.source.clone().after_decode(message.external);
                    // Keep the latest observation from each source, so ranks can fall.
                    entry.local_rank = Some(local_rank);
                    entry.refresh_priority_score();
                }
                None => {
                    self.dx_stations.insert(
                        call_sign.clone(),
                        DxStation {
                            call_sign: call_sign.clone(),
                            grid_square,
                            grid_origin,
                            frequency: message.frequency,
                            band: band_from_mhz(message.frequency),
                            mode: message.mode.clone(),
                            last_seen: message.timestamp,
                            snr: message.snr,
                            distance: message.distance,
                            bearing: message.bearing,
                            // Carried from the relay's CachedStationLookup
                            // check — same source as the autonomous scorer's
                            // duplicate penalty (band-scoped, uppercase-exact
                            // match).
                            worked_before: message.worked_before,
                            needed: message.needed,
                            atno: message.atno,
                            band_needed: message.band_needed,
                            priority_score: local_rank.score,
                            local_rank: Some(local_rank),
                            network_rank: None,
                            source: if message.external {
                                SpotSource::External
                            } else {
                                SpotSource::Local
                            },
                            entity_name: None,
                            // PAN-284: resolved once, here; frames read it.
                            offline_entity: pancetta_core::dxcc::entity_for_callsign(call_sign),
                            rarity_tier: None,
                            reporter_count: None,
                            is_notable: false,
                            notable_type: None,
                            confidence: None,
                            best_snr_network: None,
                            last_seen_network: None,
                            audio_offset_hz: Some(audio_offset_hz),
                            slot_parity: message.slot_parity,
                            spot_rf_hz: None,
                            watchlisted: false,
                            pinned: false,
                        },
                    );
                }
            }
        }

        // Preserve operator's highlight position. The display reverses
        // (newest first), and `band_activity_scroll` indexes into that
        // reversed view. A push_back makes a new entry the new "row 0",
        // so every previously-highlighted row's index shifts by one.
        // Without this bump, the operator highlights a CQ, a new decode
        // arrives ~15 seconds later, the highlight visually stays put
        // but now points at the freshly-arrived decode — Space-press
        // calls the wrong station. Bumping keeps them on the same
        // logical message. Special case: scroll == 0 means "track the
        // newest", which is what the operator wants — leave it alone.
        // PAN-566: only a row that lands in the displayed list (directed, or
        // kept by Hunt and the filter) shifts the rows below it. Checked
        // after the DX station row above exists, so an entity match counts.
        let arrival_visible = message.is_directed_at_us
            || ((self.active_view != crate::view::ActiveView::Hunt
                || crate::band_filter::is_cq_message(&message.message))
                && (!self.band_filter.is_active() || self.band_filter_keeps(&message)));
        if self.band_activity_scroll > 0 && arrival_visible {
            self.band_activity_scroll += 1;
        }

        // A new decode can grow/reorder both the DX-Hunter and Callers lists
        // (a new caller arrives at row 0; a higher-priority spot re-sorts the
        // DX list). Re-derive both cursors from their pinned callsigns so the
        // operator's Space/Enter target doesn't silently shift onto whoever
        // just appeared.
        self.clamp_band_activity_selection();
        self.clamp_dx_hunter_selection();
        self.clamp_callers_selection();

        // PAN-89: decodes no longer echo on the status line — Band Activity
        // lists them and `Msgs: N` counts them, and the echo was what erased
        // errors and other operator messages within a second of busy band.
        Ok(())
    }

    fn calculate_dx_priority(&self, message: &DecodedMessageView) -> RankedBy {
        // If the coordinator pre-computed a nuanced score from the real
        // `PriorityScorer` (#164 tiered encoding), use it directly.
        if let Some(pre_computed) = message.priority_score {
            return RankedBy {
                score: pre_computed,
                factors: message.priority_factors,
                at: message.timestamp,
            };
        }
        // Fallback: no precomputed score (legacy/test paths). Same
        // reduced-signal adapter as merge_spot_groups's network-spot path.
        let adapter = DxStationLookupAdapter {
            needed: message.needed,
            atno: message.atno,
            need_source: pancetta_qso::priority::NeedSource::Cqdx,
            band_needed: message.band_needed,
            worked_before: message.worked_before,
            recent_failure: false,
            rarity_tier: None,
            is_notable: false,
            network_reports: None,
            network_last_seen: None,
        };
        tui_rank(
            adapter,
            message.call_sign.as_deref().unwrap_or(""),
            message.grid_square.as_deref(),
            message.snr,
            message.frequency,
            message.timestamp,
        )
    }

    fn scroll_up(&mut self) {
        match self.active_panel {
            ActivePanel::BandActivity => {
                if self.band_activity_scroll > 0 {
                    self.band_activity_scroll -= 1;
                }
                self.pin_band_activity_selection();
            }
            ActivePanel::DxHunter => {
                if self.dx_hunter_scroll > 0 {
                    self.dx_hunter_scroll -= 1;
                }
                self.repin_dx_hunter();
            }
            ActivePanel::Callers => {
                if self.callers_scroll > 0 {
                    self.callers_scroll -= 1;
                }
                self.repin_callers();
            }
            _ => {}
        }
    }

    fn scroll_down(&mut self) {
        match self.active_panel {
            ActivePanel::BandActivity => {
                let max_scroll = self.displayed_messages().len().saturating_sub(1);
                if self.band_activity_scroll < max_scroll {
                    self.band_activity_scroll += 1;
                }
                self.pin_band_activity_selection();
            }
            ActivePanel::DxHunter => {
                let max_scroll = self.displayed_dx_stations().len().saturating_sub(1);
                if self.dx_hunter_scroll < max_scroll {
                    self.dx_hunter_scroll += 1;
                }
                self.repin_dx_hunter();
            }
            ActivePanel::Callers => {
                let max_scroll = self.displayed_callers().len().saturating_sub(1);
                if self.callers_scroll < max_scroll {
                    self.callers_scroll += 1;
                }
                self.repin_callers();
            }
            _ => {}
        }
    }

    /// Pin the DX-Hunter selection to whatever callsign currently sits under
    /// `dx_hunter_scroll`. Called after a deliberate cursor move so a later
    /// list mutation re-derives the index from this callsign rather than
    /// snapping back to a stale position.
    fn repin_dx_hunter(&mut self) {
        self.dx_hunter_pinned_call = self
            .displayed_dx_stations()
            .get(self.dx_hunter_scroll)
            .map(|s| s.call_sign.clone());
    }

    /// Pin the Callers selection to whatever callsign currently sits under
    /// `callers_scroll`, and reset the reply override when the pinned caller
    /// changes. Called after a deliberate cursor move.
    fn repin_callers(&mut self) {
        let current = self
            .displayed_callers()
            .get(self.callers_scroll)
            .and_then(|m| {
                m.call_sign
                    .as_deref()
                    .and_then(pancetta_core::callsign::resolve_hash_render)
                    .map(str::to_uppercase)
            });
        self.callers_pinned_call = current.clone();
        if current != self.caller_override_for {
            self.caller_reply_override = None;
            self.caller_override_for = current;
        }
    }

    /// Number of rows a PageUp/PageDown moves the focused list.
    const SCROLL_PAGE: usize = 10;

    /// Jump the focused list to the top — for Band Activity that's the
    /// newest decode (realtime), since the list is newest-first. This is the
    /// "get me back to live" shortcut (Home / `g`), no more holding the arrow.
    pub fn scroll_to_top(&mut self) {
        match self.active_panel {
            ActivePanel::BandActivity => {
                self.band_activity_scroll = 0;
                self.pin_band_activity_selection();
            }
            ActivePanel::DxHunter => {
                self.dx_hunter_scroll = 0;
                self.repin_dx_hunter();
            }
            ActivePanel::Callers => {
                self.callers_scroll = 0;
                self.repin_callers();
            }
            _ => {}
        }
    }

    /// Jump the focused list to the bottom — for Band Activity the oldest
    /// retained decode (End / `G`).
    pub fn scroll_to_bottom(&mut self) {
        match self.active_panel {
            ActivePanel::BandActivity => {
                self.band_activity_scroll = self.displayed_messages().len().saturating_sub(1);
                self.pin_band_activity_selection();
            }
            ActivePanel::DxHunter => {
                self.dx_hunter_scroll = self.displayed_dx_stations().len().saturating_sub(1);
                self.repin_dx_hunter();
            }
            ActivePanel::Callers => {
                self.callers_scroll = self.displayed_callers().len().saturating_sub(1);
                self.repin_callers();
            }
            _ => {}
        }
    }

    /// Page toward the top (newest/realtime for Band Activity).
    pub fn page_up(&mut self) {
        match self.active_panel {
            ActivePanel::BandActivity => {
                self.band_activity_scroll =
                    self.band_activity_scroll.saturating_sub(Self::SCROLL_PAGE);
                self.pin_band_activity_selection();
            }
            ActivePanel::DxHunter => {
                self.dx_hunter_scroll = self.dx_hunter_scroll.saturating_sub(Self::SCROLL_PAGE);
                self.repin_dx_hunter();
            }
            ActivePanel::Callers => {
                self.callers_scroll = self.callers_scroll.saturating_sub(Self::SCROLL_PAGE);
                self.repin_callers();
            }
            _ => {}
        }
    }

    /// Page toward the bottom (older entries).
    pub fn page_down(&mut self) {
        match self.active_panel {
            ActivePanel::BandActivity => {
                let max = self.displayed_messages().len().saturating_sub(1);
                self.band_activity_scroll =
                    (self.band_activity_scroll + Self::SCROLL_PAGE).min(max);
                self.pin_band_activity_selection();
            }
            ActivePanel::DxHunter => {
                let max = self.displayed_dx_stations().len().saturating_sub(1);
                self.dx_hunter_scroll = (self.dx_hunter_scroll + Self::SCROLL_PAGE).min(max);
                self.repin_dx_hunter();
            }
            ActivePanel::Callers => {
                let max = self.displayed_callers().len().saturating_sub(1);
                self.callers_scroll = (self.callers_scroll + Self::SCROLL_PAGE).min(max);
                self.repin_callers();
            }
            _ => {}
        }
    }

    pub fn clear_messages(&mut self) {
        self.decoded_messages.clear();
        self.band_activity_scroll = 0;
        self.clamp_band_activity_selection();
        self.statuses.push(
            "Messages cleared".to_string(),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
        info!("Cleared all decoded messages");
    }

    /// Clear every live decode-derived list and reset associated scroll/pin
    /// state. Used whenever the decode stream is invalidated by something
    /// other than the operator asking for a plain clear — a band change or a
    /// station-wide operating-mode switch (FT8/FT4/FT2) — since Band
    /// Activity/Callers (both derived from `decoded_messages`) and DX Hunter
    /// would otherwise keep showing entries decoded under a frame geometry
    /// that's no longer active.
    pub fn clear_live_decode_lists(&mut self) {
        self.decoded_messages.clear();
        self.dx_stations.clear();
        self.band_activity_scroll = 0;
        self.dx_hunter_scroll = 0;
        self.dx_hunter_pinned_call = None;
        self.callers_scroll = 0;
        self.callers_pinned_call = None;
        self.caller_reply_override = None;
        self.caller_override_for = None;
    }

    /// How long a first `x` press stays armed for a confirming second press
    /// (Task 20f).
    const CLEAR_CONFIRM_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

    /// Confirm-on-`x`: the first press arms a 3-second confirmation window
    /// (and leaves a status hint) instead of clearing immediately; a second
    /// press WITHIN that window actually clears. A press after the window
    /// expired doesn't clear — it re-arms, restarting the 2-press sequence.
    /// Returns `true` iff decodes were actually cleared this call (the
    /// caller uses this to decide whether to also tell the coordinator to
    /// clear its side via `TuiCommand::ClearMessages`).
    pub fn try_clear_decodes(&mut self) -> bool {
        match self.clear_armed_at {
            Some(armed_at) if armed_at.elapsed() <= Self::CLEAR_CONFIRM_WINDOW => {
                self.clear_armed_at = None;
                self.clear_messages();
                true
            }
            _ => {
                self.clear_armed_at = Some(std::time::Instant::now());
                self.statuses.push(
                    "press x again within 3s to clear decodes".to_string(),
                    pancetta_core::DiagnosticLevel::Info,
                    crate::status::Origin::Local,
                    None,
                    None,
                    std::time::Instant::now(),
                );
                false
            }
        }
    }

    fn cleanup_old_data(&mut self) {
        self.cleanup_old_data_at(UtcTimestamp::now());
    }

    fn cleanup_old_data_at(&mut self, now: UtcTimestamp) {
        let cutoff = now - SignedDuration::from_hours(24);

        // Remove old messages
        while let Some(front) = self.decoded_messages.front() {
            if front.timestamp < cutoff {
                self.decoded_messages.pop_front();
            } else {
                break;
            }
        }

        // Remove old DX stations
        self.dx_stations
            .retain(|_, station| station.last_seen > cutoff);

        let live_keys: HashSet<String> = self
            .dx_stations
            .keys()
            .filter_map(|call| station_state_key(call))
            .collect();
        self.dx_states.retain(|call, _| live_keys.contains(call));
        self.clamp_band_activity_selection();
        self.clamp_dx_hunter_selection();
        self.clamp_callers_selection();
    }

    /// Record a station's US state/territory (PAN-85), validating first. An
    /// unrecognized value is silently dropped — the caller then renders the
    /// entity alone, never a placeholder.
    pub fn set_station_state(&mut self, callsign: &str, state: &str) {
        let Some(key) = station_state_key(callsign) else {
            return;
        };
        if let Some(code) = pancetta_core::dxcc::normalize_us_state(state) {
            self.dx_states.insert(key, code.to_string());
        }
    }

    /// The station's known US state, if any. Hash-rendered decodes resolve to
    /// the plain identity first, so a DX Hunter row spotted as `"<W5ABC>"`
    /// finds the state stored for `"W5ABC"` (PAN-85).
    pub fn station_state_for(&self, callsign: &str) -> Option<&str> {
        let key = station_state_key(callsign)?;
        self.dx_states.get(&key).map(String::as_str)
    }

    /// Prepare owned display data, releasing every lookup lock before drawing.
    pub fn refresh_dx_need(&mut self, lookup: Option<&dyn crate::dx_need::DxNeedLookup>) {
        let current_hz = self.station_info.operating_frequency * 1_000_000.0;
        // Match displayed_dx_stations eligibility before allocating or taking
        // lookup locks. The backing station map can retain older, hidden rows.
        let cutoff = UtcTimestamp::now() - SignedDuration::from_secs(Self::DX_HUNTER_STALE_SECS);
        let our_call = self.station_info.call_sign.trim();
        self.dx_need = lookup
            .map(|lookup| {
                self.dx_stations
                    .iter()
                    .filter(|(_, row)| row.last_seen > cutoff)
                    .filter(|(_, row)| {
                        our_call.is_empty() || !row.call_sign.eq_ignore_ascii_case(our_call)
                    })
                    .map(|(key, row)| {
                        let status = lookup.lookup_need(
                            &row.call_sign,
                            // PAN-284: the row's entity, resolved at creation.
                            row.offline_entity,
                            row.grid_square.as_deref(),
                            self.station_state_for(&row.call_sign),
                            current_hz,
                            // PAN-347: only a local decode carries a reliable mode.
                            row.local_rank.is_some().then_some(row.mode.as_str()),
                        );
                        (dx_row_call(key).to_string(), status)
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Reconcile network-only scores with the verdict used by this frame's
        // marker. The spot fields remain cqdx's wire values.
        for (key, row) in &mut self.dx_stations {
            if row.local_rank.is_some() {
                continue;
            }
            let Some(rank) = row.network_rank else {
                continue;
            };
            let local = self.dx_need.get(dx_row_call(key)).filter(|need| {
                need.dxcc_source == Some(pancetta_qso::priority::NeedSource::LocalLogbook)
                    && need.unconfirmed_policy == Some(true)
            });
            let (needed, atno, source) =
                if let Some(need) = local.and_then(|n| n.dxcc_needed.map(|needed| (n, needed))) {
                    (
                        need.1,
                        need.1
                            && need.0.entity_standing
                                == Some(crate::dx_need::EntityStanding::NotWorked),
                        pancetta_qso::priority::NeedSource::LocalLogbook,
                    )
                } else {
                    (
                        row.needed,
                        row.atno,
                        pancetta_qso::priority::NeedSource::Cqdx,
                    )
                };
            if rank.factors.is_some_and(|f| {
                f.needed_dxcc == needed && f.atno == atno && f.need_source == source
            }) {
                continue;
            }
            row.network_rank =
                Some(row.score_network_spot_with_need(needed, atno, source, rank.at));
            row.refresh_priority_score();
        }
    }

    /// The DX-row key in its original case; a resolved hash-render (`"<K1ABC>"`)
    /// finds the plain row it was merged into.
    pub fn dx_need_for(&self, key: &str) -> Option<&crate::dx_need::DxNeedStatus> {
        self.dx_need.get(dx_row_call(key))
    }

    /// PAN-93: `(needed, atno)` as the row at `key` shows them (`+`/`!`, the
    /// station card's `needed`/`ATNO★`). This frame's cqdx verdict, when there
    /// is one, wins over the flags stored at decode or spot time, so both
    /// follow a list that loads or changes between decodes, as the Why view
    /// does. ATNO is a subset of needed, so a "not needed" verdict clears it
    /// too; a network-only ATNO's `!` changes with its score on a frame refresh.
    /// `atno` is the caller's ATNO input; DX Hunter passes
    /// `DxStation::ranked_atno` (PAN-399). With no verdict, the inputs stand.
    pub fn dx_need_flags_shown(&self, key: &str, needed: bool, atno: bool) -> (bool, bool) {
        match self.dx_need_for(key).and_then(|need| need.dxcc_needed) {
            Some(listed) => (listed, atno && listed),
            None => (needed, atno),
        }
    }

    /// PAN-575: whether `call`'s most recent LoTW upload is recent enough
    /// to mark. `false` while the feature is off or the table is loading;
    /// the verdict is display only and never stored.
    pub fn lotw_marked(&self, call: &str) -> bool {
        self.lotw_lookup.as_ref().is_some_and(|lookup| lookup(call))
    }

    /// PAN-589: the never-call entry covering `call`, read from the shared
    /// list at render time. `None` with no lookup installed, so rows render
    /// as before. Display only.
    pub fn never_call_hit(&self, call: &str) -> Option<pancetta_core::never_call::NeverCallHit> {
        self.never_call_lookup
            .as_ref()
            .and_then(|lookup| lookup(call))
    }

    /// PAN-589: what Enter would do with the never-call modal's buffer, a
    /// pure function of the buffer and the read-only lookup.
    pub fn never_call_modal_hint(&self) -> NeverCallModalHint {
        let raw = self.never_call_modal.buffer.trim();
        if raw.is_empty() {
            return NeverCallModalHint::Empty;
        }
        let Ok(entry) = pancetta_core::never_call::normalize_entry(raw) else {
            return NeverCallModalHint::Invalid;
        };
        match self.never_call_hit(&entry) {
            Some(hit) => NeverCallModalHint::Covered {
                exact: hit.entry == entry,
                entry: hit.entry,
            },
            None => NeverCallModalHint::Adds { entry },
        }
    }

    /// Called when the radio reports its actual frequency (via hamlib/rigctld).
    /// Updates radio_frequency for delta display. After the first report it
    /// does NOT change our target operating frequency.
    ///
    /// PAN-496: the first report after launch adopts the rig's band and dial,
    /// because until then the band selection is only the configured starting
    /// frequency (20m by default), not where the radio is. Nothing is sent to
    /// the rig. A band change made before that report wins (see
    /// `rig_band_synced`). Later cross-band reports follow the rig once no
    /// pancetta-commanded QSY is settling (PAN-475).
    pub fn update_frequency(&mut self, freq: u64) {
        self.update_frequency_at(freq, std::time::Instant::now());
    }

    /// PAN-496 adopts the first report; PAN-475 follows later settled band changes.
    pub(crate) fn update_frequency_at(&mut self, freq: u64, now: std::time::Instant) {
        let freq_mhz = freq as f64 / 1_000_000.0;
        self.radio_frequency = Some(freq_mhz);
        if freq == 0 {
            return;
        }
        if !self.rig_band_synced {
            self.adopt_rig_band(freq_mhz);
        } else if self.rig_settled_on_another_band(freq, now) {
            self.follow_rig_band(freq_mhz);
        }
    }

    fn configured_band_index(&self, mhz: f64) -> Option<usize> {
        self.config
            .bands
            .bands
            .iter()
            .position(|b| b.frequency_range.0 <= mhz && mhz <= b.frequency_range.1)
    }

    fn announce_rig_dial(&mut self, freq_mhz: f64, band_idx: Option<usize>) {
        let band = band_idx
            .map(|idx| self.config.bands.bands[idx].name.clone())
            .unwrap_or_else(|| "outside the configured bands".to_string());
        self.statuses.push(
            format!("Rig is on {freq_mhz:.3} MHz ({band})"),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
    }

    fn note_commanded_dial(&mut self, dial_hz: u64) {
        self.commanded_dial = Some((dial_hz, std::time::Instant::now()));
        self.dial_command_seq = self.dial_command_seq.wrapping_add(1);
    }

    /// PAN-532: make a confirmed mode-switch retune the operating target, as
    /// `apply_manual_qsy` does, without counting it as a dial command, so a
    /// Shift+M pressed before this confirmation still owns its own retune.
    pub fn apply_mode_retune(&mut self, dial_hz: u64) {
        let dial_command_seq = self.dial_command_seq;
        self.apply_manual_qsy(dial_hz);
        self.dial_command_seq = dial_command_seq;
    }

    /// PAN-532: the dial-command count, carried by Shift+M's
    /// `CycleOperatingMode` and echoed back in its `ModeUpdate`.
    pub fn dial_command_seq(&self) -> u64 {
        self.dial_command_seq
    }

    /// PAN-532: record that the displayed mode changed, ordered at
    /// `dial_seq`, the dial-command count when the switch was requested. A
    /// dial commanded after that request supersedes the switch's retune,
    /// even when it was handled before this mode echo arrived.
    pub fn note_mode_change(&mut self, dial_seq: u64) {
        self.mode_change_dial_seq = dial_seq;
    }

    /// PAN-532: whether no band key, Shift+F or spot QSY dial was commanded
    /// since the displayed mode last changed.
    pub fn no_dial_command_since_mode_change(&self) -> bool {
        self.dial_command_seq == self.mode_change_dial_seq
    }

    fn rig_settled_on_another_band(&self, readback_hz: u64, now: std::time::Instant) -> bool {
        use pancetta_core::types::band::{is_band_change, FREQ_COMMAND_SETTLE_MS};
        let Some(target) = hz_from_mhz(self.station_info.operating_frequency) else {
            return false;
        };
        if !is_band_change(target, readback_hz) {
            return false;
        }
        !matches!(self.commanded_dial, Some((commanded, at))
            if is_band_change(commanded, readback_hz)
                && now.saturating_duration_since(at)
                    < std::time::Duration::from_millis(FREQ_COMMAND_SETTLE_MS))
    }

    /// Follow a settled rig band without clearing the live decode rows or cache.
    fn follow_rig_band(&mut self, freq_mhz: f64) {
        self.rig_band_synced = true;
        let target = self.configured_band_index(freq_mhz);
        if let Some(idx) = target {
            self.current_band_index = idx;
        }
        self.station_info.operating_frequency = freq_mhz;
        self.announce_rig_dial(freq_mhz, target);
    }

    /// PAN-475: Shift+F sets the target immediately, so old-band EXT rows refuse
    /// while the rig slews. Existing decode rows stay available.
    pub fn apply_manual_qsy(&mut self, dial_hz: u64) {
        self.note_commanded_dial(dial_hz);
        self.rig_band_synced = true;
        let mhz = dial_hz as f64 / 1_000_000.0;
        if let Some(idx) = self.configured_band_index(mhz) {
            self.current_band_index = idx;
        }
        self.station_info.operating_frequency = mhz;
    }

    /// PAN-496: make the rig's reported dial the operating frequency, switching
    /// the band selection when the dial lies in another configured band.
    fn adopt_rig_band(&mut self, freq_mhz: f64) {
        self.rig_band_synced = true;
        let target = self.configured_band_index(freq_mhz);
        if let Some(idx) = target.filter(|&idx| idx != self.current_band_index) {
            let old_band = self
                .config
                .bands
                .bands
                .get(self.current_band_index)
                .map(|b| b.name.clone());
            self.current_band_index = idx;
            self.apply_band_selection(old_band);
        }
        self.station_info.operating_frequency = freq_mhz;
        self.announce_rig_dial(freq_mhz, target);
    }

    /// How long a cached per-band snapshot stays restorable. Return to a band
    /// within this window and its Callers / DX lists come back; older than this
    /// and the operator starts fresh (the stale snapshot is dropped).
    const BAND_CACHE_TTL_SECS: i64 = 600; // 10 minutes
    /// A DX Hunter spot drops off the displayed list this long after it was
    /// last heard (operator request). The underlying `dx_stations` store keeps
    /// it for the 24 h `cleanup_old_data` window (snapshots / worked tracking);
    /// this only governs what the operator sees as "current" DX.
    pub(crate) const DX_HUNTER_STALE_SECS: i64 = 180; // 3 minutes
    /// Cap on the number of bands kept in the snapshot cache so memory stays
    /// bounded regardless of how much the operator band-hops.
    const BAND_CACHE_MAX: usize = 4;

    /// Switch to the next band (higher frequency). Returns the new FT8 dial frequency in Hz.
    pub fn band_up(&mut self) -> u64 {
        let num_bands = self.config.bands.bands.len();
        if num_bands == 0 {
            return (self.station_info.operating_frequency * 1_000_000.0) as u64;
        }
        let old_band = self.config.bands.bands[self.current_band_index]
            .name
            .clone();
        self.current_band_index = (self.current_band_index + 1) % num_bands;
        let dial = self.apply_band_selection(Some(old_band));
        self.note_commanded_dial(dial);
        dial
    }

    /// Switch to the previous band (lower frequency). Returns the new FT8 dial frequency in Hz.
    pub fn band_down(&mut self) -> u64 {
        let num_bands = self.config.bands.bands.len();
        if num_bands == 0 {
            return (self.station_info.operating_frequency * 1_000_000.0) as u64;
        }
        let old_band = self.config.bands.bands[self.current_band_index]
            .name
            .clone();
        self.current_band_index = (self.current_band_index + num_bands - 1) % num_bands;
        let dial = self.apply_band_selection(Some(old_band));
        self.note_commanded_dial(dial);
        dial
    }

    /// PAN-571: index of the configured band named `name` (ASCII
    /// case-insensitive, so `20m` finds `20M`), or `None`.
    pub fn band_index_by_name(&self, name: &str) -> Option<usize> {
        self.config
            .bands
            .bands
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(name))
    }

    /// PAN-571: switch to the band at `idx`, with exactly the effects of
    /// [`Self::band_up`] / [`Self::band_down`] (stash the leaving band, clear
    /// the live lists, note the commanded dial). Returns the new dial in Hz.
    /// An out-of-range `idx` changes nothing and returns the current dial.
    pub fn select_band(&mut self, idx: usize) -> u64 {
        let num_bands = self.config.bands.bands.len();
        if idx >= num_bands {
            return (self.station_info.operating_frequency * 1_000_000.0) as u64;
        }
        let old_band = self.config.bands.bands[self.current_band_index]
            .name
            .clone();
        self.current_band_index = idx;
        let dial = self.apply_band_selection(Some(old_band));
        self.note_commanded_dial(dial);
        dial
    }

    /// Apply the current band selection, updating operating frequency.
    /// Returns the FT8 dial frequency in Hz.
    ///
    /// `leaving_band` is the name of the band we are switching AWAY from (the
    /// one whose live lists are about to be cleared), or `None` on the initial
    /// selection where there is nothing to stash. Spot-only rows and rows
    /// heard on the leaving band or an unknown band go into `band_cache`
    /// (so a return within [`Self::BAND_CACHE_TTL_SECS`] restores callers),
    /// then ALL live lists (Band Activity, Callers — both derive from
    /// `decoded_messages` — and the DX Hunter) are cleared and their cursors /
    /// pins reset. If the band we are switching TO has a fresh cached snapshot,
    /// it is restored and the stale-cache entry is consumed.
    fn apply_band_selection(&mut self, leaving_band: Option<String>) -> u64 {
        self.rig_band_synced = true;
        // 1. Stash the band we're leaving so a return within the TTL restores it.
        if let Some(old) = leaving_band {
            // A manual QSY can leave rows from several bands in the live lists.
            let belongs_to_leaving_band = |mhz, known_band: Option<pancetta_core::Band>| {
                self.configured_band_index(mhz)
                    .map_or(known_band.is_none(), |idx| {
                        self.config.bands.bands[idx].name == old
                    })
            };
            let snapshot = BandSnapshot {
                decoded_messages: self
                    .decoded_messages
                    .iter()
                    .filter(|msg| {
                        belongs_to_leaving_band(msg.frequency, band_from_mhz(msg.frequency))
                    })
                    .cloned()
                    .collect(),
                dx_stations: self
                    .dx_stations
                    .iter()
                    .filter(|(_, row)| {
                        // DX Hunter keeps spot-only rows from any band for QSY.
                        row.audio_offset_hz.is_none()
                            || belongs_to_leaving_band(row.frequency, row.band)
                    })
                    .map(|(call, row)| (call.clone(), row.clone()))
                    .collect(),
                captured_at: UtcTimestamp::now(),
            };
            if !snapshot.decoded_messages.is_empty() || !snapshot.dx_stations.is_empty() {
                self.band_cache.insert(old, snapshot);
            }
        }

        // 2. Prune stale / overflow cache entries to keep memory bounded.
        self.prune_band_cache();

        let band = &self.config.bands.bands[self.current_band_index];
        let band_name = band.name.clone();
        // Mode-aware dial resolution (closes the manual-band-change gap
        // documented for FT4 mode). One function, shared with the Space
        // spot-call path (PAN-287), so band keys and spot QSYs land on
        // identical dials; its doc comment explains the FT4/FT2 fallbacks.
        let crate::spot_call::StandardDial {
            dial_hz: dial,
            operating_mhz: operating_frequency,
            fallback_note,
        } = crate::spot_call::standard_dial(band, &self.station_info.mode);
        self.station_info.operating_frequency = operating_frequency;
        let base_status = match fallback_note {
            Some(note) => format!(
                "Band: {} — {:.3} MHz ({})",
                band_name, self.station_info.operating_frequency, note
            ),
            None => format!(
                "Band: {} — {:.3} MHz",
                band_name, self.station_info.operating_frequency
            ),
        };

        // 3. Clear every live list and reset cursors/pins.
        self.clear_live_decode_lists();

        // 4. Restore a fresh snapshot for the band we're switching TO, if any.
        if let Some(snap) = self.band_cache.remove(&band_name) {
            let age_secs = (UtcTimestamp::now() - snap.captured_at).as_secs();
            if age_secs <= Self::BAND_CACHE_TTL_SECS {
                let caller_count = directed_caller_count(&snap.decoded_messages);
                self.decoded_messages = snap.decoded_messages;
                self.dx_stations = snap.dx_stations;
                let mins = (age_secs / 60).max(0);
                self.statuses.push(
                    if caller_count > 0 {
                        format!(
                            "{} — restored {} caller{} from {}m ago",
                            base_status,
                            caller_count,
                            if caller_count == 1 { "" } else { "s" },
                            mins
                        )
                    } else {
                        format!("{} — restored from {}m ago", base_status, mins)
                    },
                    pancetta_core::DiagnosticLevel::Info,
                    crate::status::Origin::Local,
                    None,
                    None,
                    std::time::Instant::now(),
                );
                return dial;
            }
            // else: too old — already removed; fall through to a fresh start.
        }

        self.statuses.push(
            base_status,
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
        dial
    }

    /// Drop band-cache entries older than the TTL, then evict the oldest until
    /// the cache is within [`Self::BAND_CACHE_MAX`].
    fn prune_band_cache(&mut self) {
        let now = UtcTimestamp::now();
        self.band_cache
            .retain(|_, snap| (now - snap.captured_at).as_secs() <= Self::BAND_CACHE_TTL_SECS);
        while self.band_cache.len() > Self::BAND_CACHE_MAX {
            if let Some(oldest) = self
                .band_cache
                .iter()
                .min_by_key(|(_, s)| s.captured_at)
                .map(|(k, _)| k.clone())
            {
                self.band_cache.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// Returns the frequency delta between our expected frequency and the radio, if known.
    /// Positive means radio is higher than expected.
    pub fn frequency_delta_khz(&self) -> Option<f64> {
        self.radio_frequency
            .map(|radio_mhz| (radio_mhz - self.station_info.operating_frequency) * 1000.0)
    }

    /// Record a rig S-meter reading (hamlib STRENGTH convention: dB
    /// relative to S9). Batch 95: previously this clobbered
    /// `audio_level` (a 0.0-1.0 RMS ratio) with a dB value, which would
    /// have pegged/broken the audio gauge the moment a real reading
    /// arrived — nothing produced the message until now, so the bug was
    /// latent. S-meter and audio level are now separate fields.
    pub fn update_signal_strength(&mut self, db_over_s9: i32) {
        self.signal_strength_db = Some(db_over_s9);
        self.signal_strength_at = Some(UtcTimestamp::now());
    }

    /// PAN-291: record a keyed forward-power/ALC reading from the rig.
    pub fn update_tx_meter(&mut self, reading: pancetta_core::tx_meter::TxMeterReading) {
        self.tx_meter = Some(reading);
        self.tx_meter_at = Some(UtcTimestamp::now());
    }

    /// PAN-291: record which TX meters this Hamlib session reads.
    pub fn set_tx_meter_capability(
        &mut self,
        capability: pancetta_core::tx_meter::TxMeterCapability,
    ) {
        self.tx_meter_capability = Some(capability);
    }

    /// PAN-291: the last TX meter reading when it arrived at most
    /// [`TX_METER_LIVE_SECS`] before `now`, else `None` (not keyed, or stale).
    pub fn tx_meter_live_at(
        &self,
        now: UtcTimestamp,
    ) -> Option<pancetta_core::tx_meter::TxMeterReading> {
        let at = self.tx_meter_at?;
        let age = now.duration_since(at);
        // A negative age (wall clock stepped back) is not live either.
        if age >= SignedDuration::ZERO && age <= SignedDuration::from_secs(TX_METER_LIVE_SECS) {
            self.tx_meter
        } else {
            None
        }
    }

    /// Record a live SWR reading (e.g. 1.3 = 1.3:1) from the rig while keyed.
    pub fn update_swr(&mut self, swr: f32) {
        self.swr = Some(swr);
        self.swr_at = Some(UtcTimestamp::now());
    }

    /// SWR display ("SWR 1.3:1"), or `None` when there's no recent reading
    /// (rig stopped reporting > 5s ago — TX ended). Only sampled during TX, so
    /// this naturally clears shortly after unkey.
    pub fn swr_display(&self) -> Option<String> {
        const STALE_AFTER_SECS: i64 = 5;
        let swr = self.swr?;
        let at = self.swr_at?;
        if (crate::render_time::now() - at).as_secs() > STALE_AFTER_SECS {
            return None;
        }
        Some(format!("SWR {swr:.1}:1"))
    }

    /// S-meter display, or `None` when no reading exists or the last
    /// reading is stale (rig stopped reporting > 10s ago). Formatting
    /// follows the hamlib STRENGTH convention (0 dB = S9, 6 dB per
    /// S-unit below S9).
    pub fn s_meter_display(&self) -> Option<String> {
        let db = self.signal_strength_db?;
        let at = self.signal_strength_at?;
        if (crate::render_time::now() - at).as_secs() > SIGNAL_STRENGTH_STALE_AFTER_SECS {
            return None;
        }
        Some(format_s_meter(db))
    }

    /// Status-bar S-meter span text (Task 18 — demoted from the Station Info
    /// panel): `"S:{db:+}"` (raw signed dB relative to S9) when the last
    /// hamlib STRENGTH reading is fresh, else `"S:---"`. Reuses the exact
    /// same fields + staleness gate as `s_meter_display` (same data/logic);
    /// only the display FORMAT differs (raw signed dB, not the S-unit
    /// conversion) — that's what the status bar's compact single-span layout
    /// calls for.
    pub fn signal_strength_status_bar(&self) -> String {
        match (self.signal_strength_db, self.signal_strength_at) {
            (Some(db), Some(at))
                if (crate::render_time::now() - at).as_secs()
                    <= SIGNAL_STRENGTH_STALE_AFTER_SECS =>
            {
                format!("S:{db:+}")
            }
            _ => "S:---".to_string(),
        }
    }

    /// Get the primary (first) QSO status, or a default standby entry.
    pub fn qso_status(&self) -> &QsoStatus {
        static DEFAULT: std::sync::LazyLock<QsoStatus> =
            std::sync::LazyLock::new(QsoStatus::default);
        self.qso_statuses.first().unwrap_or(&DEFAULT)
    }

    /// Get a mutable reference to the primary QSO, creating one if needed.
    pub fn qso_status_mut(&mut self) -> &mut QsoStatus {
        if self.qso_statuses.is_empty() {
            self.qso_statuses.push(QsoStatus::default());
        }
        &mut self.qso_statuses[0]
    }

    /// Apply an active-QSOs snapshot from the coordinator (Batch 94).
    ///
    /// Replaces BOTH views derived from the snapshot: the one-row banner
    /// (`active_qsos`) and the QSO-detail panel entries (`qso_statuses`).
    /// The sender owns the truth — completed/failed QSOs simply stop
    /// appearing in the next snapshot, so they leave the detail panel
    /// the same way they leave the banner. An empty snapshot clears the
    /// panel back to STANDBY.
    ///
    /// `pending` carries the cross-parity manual-call queue (#40) and is
    /// stored on `self.pending_calls` for the QSO Status panel renderer.
    pub fn apply_active_qsos(
        &mut self,
        qsos: Vec<ActiveQsoBanner>,
        pending: Vec<PendingCallBanner>,
    ) {
        self.qso_statuses = qsos
            .iter()
            .map(|q| QsoStatus {
                active: true,
                call_sign: Some(q.their_callsign.clone()),
                frequency: Some(q.frequency_hz),
                mode: Some("FT8".to_string()),
                state: Some(q.state.clone()),
                // TX gauge: their report of our signal.
                snr_tx: q.report_received,
                // RX gauge: measured SNR of their last message; fall back
                // to the report we sent (same quantity, coarser).
                snr_rx: q.snr_rx.or(q.report_sent),
                started_at: Some(q.started_at),
                last_tx: q.last_tx_at,
                last_rx: q.last_rx_at,
                last_tx_text: q.last_tx_text.clone(),
                last_rx_text: q.last_rx_text.clone(),
                report_sent: q.report_sent,
                report_received: q.report_received,
                exchange_count: q.exchange_count,
                qso_id: Some(q.qso_id.clone()),
                initiated_by: Some(q.initiated_by.clone()),
                ladder_labels: q.ladder_labels.clone(),
                ladder_ours: q.ladder_ours.clone(),
                ladder_index: q.ladder_index,
                now_line: q.now_line.clone(),
                next_line: q.next_line.clone(),
                call_count: q.call_count,
                max_calls: q.max_calls,
                watchdog_deadline: q.watchdog_deadline,
                dx_last_activity: q.dx_last_activity.clone(),
                hound: q.hound,
                pending_freq_drift_hz: q.pending_freq_drift_hz,
                pending_freq_drift_since: q.pending_freq_drift_since,
            })
            .collect();
        self.active_qsos = qsos;
        self.pending_calls = pending;
        // Batch 2 #5: re-derive the cursor from the pinned qso_id so the
        // selection tracks the SAME QSO across snapshots (the emit order is now
        // stable, but a QSO can still appear/disappear, shifting positions).
        self.clamp_qso_selection();
    }

    /// Every active QSO's authoritative assigned TX offset, in spectrum order.
    pub fn live_tx_assignments(&self) -> Vec<LiveTxAssignment> {
        let keyed_ids: std::collections::HashSet<&str> = self
            .tx_now_sending
            .iter()
            .chain(self.tx_queued.iter().filter(|item| !item.deferred))
            .filter_map(|item| item.qso_id.as_deref())
            .collect();
        let mut assignments: Vec<_> = self
            .active_qsos
            .iter()
            .map(|qso| LiveTxAssignment {
                callsign: qso.their_callsign.clone(),
                offset_hz: qso.frequency_hz,
                keyed: keyed_ids.contains(qso.qso_id.as_str()),
            })
            .collect();
        assignments.sort_by(|a, b| a.offset_hz.total_cmp(&b.offset_hz));
        assignments
    }

    /// Record a QSO's terminal outcome for the last-10 history panel (#165).
    /// Most-recent-first; capped at 10, evicting the oldest.
    pub fn push_qso_history(
        &mut self,
        call_sign: String,
        success: bool,
        completed_at: UtcTimestamp,
    ) {
        self.qso_history.push_front(QsoHistoryItem {
            call_sign,
            success,
            completed_at,
        });
        self.qso_history.truncate(10);
    }

    /// Append a keyed TX frame to Band Activity's history (#172) — reuses
    /// the same `decoded_messages` deque, cap, and prune logic RX rows
    /// already go through, so Band Activity shows a chronologically
    /// interleaved view of everything we heard AND everything we sent.
    /// `is_directed_at_us: true` unconditionally pins TX rows into the same
    /// top tier `App::displayed_messages()` already reserves for RX frames
    /// addressed to us — a QSO's full back-and-forth reads as one block.
    pub fn add_tx_frame(&mut self, text: String, freq_hz: f64, timestamp: UtcTimestamp) {
        self.decoded_messages.push_back(DecodedMessageView {
            timestamp,
            frequency: self.station_info.operating_frequency,
            mode: self.station_info.mode.clone(),
            snr: 0,
            delta_time: 0.0,
            delta_freq: freq_hz as f32,
            call_sign: None,
            grid_square: None,
            message: text,
            distance: None,
            bearing: None,
            slot_parity: None,
            is_directed_at_us: true,
            worked_before: false,
            needed: false,
            atno: false,
            band_needed: false,
            priority_score: None,
            priority_factors: None,
            is_own_tx: true,
            external: false,
        });
        // Same highlight-preservation bump `add_decoded_message` does
        // (app.rs:1598-1600) — a push_back makes a new row-0, so a
        // manually-scrolled highlight must shift by one to keep pointing
        // at the same logical row.
        if self.band_activity_scroll > 0 {
            self.band_activity_scroll += 1;
        }
        while self.decoded_messages.len() > 1000 {
            self.decoded_messages.pop_front();
        }
    }

    /// Re-derive `qso_cursor` from `qso_pinned_id` so the selection follows the
    /// same QSO across snapshots. Falls back to a positional clamp (and re-pins)
    /// when the pinned QSO is gone or nothing is pinned yet.
    fn clamp_qso_selection(&mut self) {
        if self.active_qsos.is_empty() {
            self.qso_cursor = 0;
            self.qso_pinned_id = None;
            return;
        }
        if let Some(ref pin) = self.qso_pinned_id {
            if let Some(idx) = self.active_qsos.iter().position(|q| &q.qso_id == pin) {
                self.qso_cursor = idx;
                return;
            }
        }
        // Pinned QSO gone (or none pinned): clamp the index and re-pin to it.
        self.qso_cursor = self.qso_cursor.min(self.active_qsos.len() - 1);
        self.qso_pinned_id = Some(self.active_qsos[self.qso_cursor].qso_id.clone());
    }

    /// Id of the currently selected QSO for management actions, or the
    /// sole QSO when exactly one is active. `None` when there are no
    /// active QSOs.
    pub fn selected_qso_id(&self) -> Option<String> {
        if self.active_qsos.is_empty() {
            return None;
        }
        let idx = self.qso_cursor.min(self.active_qsos.len() - 1);
        Some(self.active_qsos[idx].qso_id.clone())
    }

    /// The DX callsign of the currently selected QSO, for operator feedback
    /// on abort/re-send ("Aborting QSO with W1AW").
    pub fn selected_qso_callsign(&self) -> Option<String> {
        if self.active_qsos.is_empty() {
            return None;
        }
        let idx = self.qso_cursor.min(self.active_qsos.len() - 1);
        Some(self.active_qsos[idx].their_callsign.clone())
    }

    /// Move the QSO selection cursor up (toward index 0), saturating, and
    /// re-pin to the now-selected QSO so it sticks across snapshots.
    pub fn qso_cursor_up(&mut self) {
        self.qso_cursor = self.qso_cursor.saturating_sub(1);
        self.repin_qso_selection();
    }

    /// Move the QSO selection cursor down, clamped to the active set, and
    /// re-pin to the now-selected QSO.
    pub fn qso_cursor_down(&mut self) {
        if !self.active_qsos.is_empty() {
            self.qso_cursor = (self.qso_cursor + 1).min(self.active_qsos.len() - 1);
        }
        self.repin_qso_selection();
    }

    /// Pin the selection to the QSO currently under the cursor (so the next
    /// snapshot re-derives the index from this id, not the old position).
    fn repin_qso_selection(&mut self) {
        self.qso_pinned_id = self
            .active_qsos
            .get(self.qso_cursor)
            .map(|q| q.qso_id.clone());
    }

    /// Returns `true` when `call` resolves to our own station.
    ///
    /// Delegates to the shared `pancetta_core::callsign::callsigns_match`
    /// (PAN-55), which handles both compound-callsign equivalence
    /// (`K5ARH/P`, `EA8/K5ARH`) AND i3=4 hash-render resolution
    /// (`"<K5ARH>"` — a *resolved* hash-render is a real, identifiable
    /// callsign, see PAN-16). An earlier hand-rolled reimplementation here
    /// only handled the compound case, so a resolved hash-render
    /// self-decode (e.g. our own call heard back as `"<K5ARH>"`) slipped
    /// past this filter and appeared as a bogus DX entry.
    ///
    /// Guards against an empty/unconfigured callsign — if our call is blank
    /// we cannot tell what "our" station is, so we return `false` to avoid
    /// filtering every entry (`callsigns_match` would otherwise treat two
    /// blank calls as equal).
    fn is_our_call(&self, call: &str) -> bool {
        let ours = self.station_info.call_sign.trim();
        if ours.is_empty() {
            return false;
        }
        pancetta_core::callsign::callsigns_match(call, ours)
    }

    /// Insert a DX-cluster spot row. `freq` is the cluster's Hz value and
    /// `band` the band the coordinator derived from it (PAN-345).
    #[allow(clippy::too_many_arguments)]
    pub fn add_dx_spot(
        &mut self,
        callsign: String,
        freq: f64,
        band: Option<pancetta_core::Band>,
        mode: String,
        snr: i32,
        worked_before: bool,
        needed: bool,
        atno: bool,
        band_needed: bool,
    ) {
        // Never insert our own station into the DX Hunter. (#42 extension)
        if self.is_our_call(&callsign) {
            return;
        }
        let callsign = dx_row_call(&callsign).to_string();
        // PAN-590: a cluster spot for a station pancetta (or its WSJT-X)
        // currently hears keeps that row, as a cqdx spot does
        // (`merge_spot_groups`). Replacing it would drop the heard band, SNR,
        // offset and parity, hide the row while network spots are off, and
        // send Space to the cluster frequency instead of the heard offset.
        // Only the spot RF moves: the cluster never extends `last_seen`, so a
        // station pancetta stops hearing still ages out, and once its last
        // decode is stale (`heard_since`, which a cqdx spot cannot extend)
        // the next cluster spot replaces it as before.
        let stale_cutoff =
            UtcTimestamp::now() - SignedDuration::from_secs(Self::DX_HUNTER_STALE_SECS);
        if let Some(entry) = self.dx_stations.get_mut(&callsign) {
            if entry.heard_since(stale_cutoff) {
                if freq.is_finite() && freq > 0.0 {
                    entry.spot_rf_hz = Some(freq.round() as u64);
                }
                self.clamp_dx_hunter_selection();
                return;
            }
        }
        let dx_station = DxStation {
            call_sign: callsign.clone(),
            grid_square: None,
            grid_origin: None,
            frequency: freq,
            band,
            mode,
            last_seen: UtcTimestamp::now(),
            snr,
            distance: None,
            bearing: None,
            // Computed at the tui_relay layer against the coordinator's
            // CachedStationLookup (same source as the autonomous
            // scorer's duplicate penalty), keyed on the spot frequency.
            worked_before,
            needed,
            atno,
            band_needed,
            priority_score: 0,
            local_rank: None,
            network_rank: None,
            source: SpotSource::Local,
            entity_name: None,
            // PAN-284: resolved once, here; frames read it.
            offline_entity: pancetta_core::dxcc::entity_for_callsign(&callsign),
            rarity_tier: None,
            reporter_count: None,
            is_notable: false,
            notable_type: None,
            confidence: None,
            best_snr_network: None,
            last_seen_network: None,
            audio_offset_hz: None,
            slot_parity: None,
            // PAN-287: the cluster spot's RF (its one production caller,
            // `tui_runner`'s DxSpot arm, passes Hz). Space reads this.
            spot_rf_hz: (freq.is_finite() && freq > 0.0).then(|| freq.round() as u64),
            watchlisted: false,
            pinned: false,
        };
        self.dx_stations.insert(callsign, dx_station);
        // Adding a spot can re-sort the DX-Hunter list; keep the cursor pinned.
        self.clamp_dx_hunter_selection();
    }

    #[cfg(test)]
    pub(crate) fn status_test_push(
        &mut self,
        text: &str,
        level: pancetta_core::DiagnosticLevel,
        now: std::time::Instant,
    ) {
        self.statuses.push(
            text.into(),
            level,
            crate::status::Origin::Relay,
            None,
            None,
            now,
        );
    }
    #[cfg(test)]
    pub(crate) fn status_test_len(&self) -> usize {
        self.statuses.len()
    }
    #[cfg(test)]
    pub(crate) fn status_test_prune(&mut self, now: std::time::Instant) {
        self.statuses.prune(now);
    }
    /// Current active transient text; readiness is independent.
    pub fn status_message(&self) -> String {
        self.selected_status()
            .map(|(text, _)| text.to_string())
            .unwrap_or_default()
    }
    pub fn selected_status(&self) -> Option<(&str, pancetta_core::DiagnosticLevel)> {
        self.statuses
            .selected(std::time::Instant::now())
            .map(|e| (e.text.as_str(), e.level))
    }
    /// Step the waterfall display gain by `step_db` (PAN-389), clamped to
    /// the config's ±12 dB range, and set the status line. Returns the new
    /// gain only when it changed, so a press at a limit sends no command.
    pub fn adjust_waterfall_gain(&mut self, step_db: f32) -> Option<f32> {
        use pancetta_config::ui::{format_gain_db, WATERFALL_GAIN_DB_MAX, WATERFALL_GAIN_DB_MIN};
        let old = self.waterfall_gain_db;
        let new = (old + step_db).clamp(WATERFALL_GAIN_DB_MIN, WATERFALL_GAIN_DB_MAX);
        let changed = (new - old).abs() > f32::EPSILON;
        let limit = if !changed && step_db > 0.0 {
            " (maximum)"
        } else if !changed && step_db < 0.0 {
            " (minimum)"
        } else {
            ""
        };
        if changed {
            self.waterfall_gain_db = new;
        }
        self.set_local_status(
            format!(
                "Waterfall gain {}{limit}",
                format_gain_db(self.waterfall_gain_db)
            ),
            pancetta_core::DiagnosticLevel::Info,
        );
        changed.then_some(new)
    }

    /// Cycle the waterfall palette forward (`b`) or back (`B`) (PAN-389) and
    /// set the status line; on a 16-colour terminal the line says the palette
    /// only shows on 256-colour terminals. Returns the new palette.
    pub fn cycle_waterfall_palette(
        &mut self,
        forward: bool,
    ) -> pancetta_config::ui::WaterfallPalette {
        let palette = if forward {
            self.waterfall_palette.next()
        } else {
            self.waterfall_palette.prev()
        };
        self.waterfall_palette = palette;
        let suffix = if self.color_capability == ColorCapability::Basic {
            " (shown on 256-colour terminals only)"
        } else {
            ""
        };
        self.set_local_status(
            format!("Waterfall palette: {}{suffix}", palette.as_str()),
            pancetta_core::DiagnosticLevel::Info,
        );
        palette
    }

    pub fn set_local_status(&mut self, text: String, level: pancetta_core::DiagnosticLevel) {
        self.statuses.push(
            text,
            level,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
    }
    pub fn set_relay_status(&mut self, text: String, level: pancetta_core::DiagnosticLevel) {
        self.statuses.push(
            text,
            level,
            crate::status::Origin::Relay,
            None,
            None,
            std::time::Instant::now(),
        );
    }
    #[cfg(test)]
    pub(crate) fn clear_status_for_test(&mut self) {
        self.statuses.clear();
    }
    pub fn prune_status(&mut self) {
        self.statuses.prune(std::time::Instant::now());
    }
    pub fn add_error_message(&mut self, error: String) {
        self.add_coded_error_message(error, None);
    }

    /// Like [`Self::add_error_message`], tagged with the `code` a later
    /// [`Self::resolve_alerts`] clears it by.
    pub fn add_coded_error_message(&mut self, error: String, code: Option<u32>) {
        // PAN-89: also a sticky alert on the readiness strip until `!`
        // acknowledges it. A repeat of an unacknowledged alert counts up
        // instead of stacking.
        if let Some(alert) = self
            .alerts
            .iter_mut()
            .find(|a| !a.acknowledged && a.text == error && a.code == code)
        {
            alert.count += 1;
            self.statuses.push(
                format!("Error: {}", error),
                pancetta_core::DiagnosticLevel::Error,
                crate::status::Origin::Relay,
                code,
                Some(alert.id),
                std::time::Instant::now(),
            );
            return;
        }
        self.next_alert_id += 1;
        self.statuses.push(
            format!("Error: {}", error),
            pancetta_core::DiagnosticLevel::Error,
            crate::status::Origin::Relay,
            code,
            Some(self.next_alert_id),
            std::time::Instant::now(),
        );
        self.alerts.push_back(crate::readiness::Alert {
            id: self.next_alert_id,
            text: error,
            code,
            count: 1,
            first_at: UtcTimestamp::now(),
            acknowledged: false,
        });
        while self.alerts.len() > crate::readiness::ALERT_CAP {
            self.alerts.pop_front();
        }
    }

    /// The fault behind every alert tagged `code` recovered on its own: drop
    /// those alerts and matching transients, acknowledged or not. Returns the
    /// larger removal count, including recovery after readiness eviction.
    pub fn resolve_alerts(&mut self, code: u32) -> usize {
        let before = self.alerts.len();
        self.alerts.retain(|a| a.code != Some(code));
        (before - self.alerts.len()).max(self.statuses.resolve(code))
    }

    /// PAN-89 `!`: acknowledge every visible readiness Warning (alerts are
    /// marked acknowledged). Blockers and Notices are untouched. Returns how
    /// many items were acknowledged.
    pub fn acknowledge_readiness(&mut self) -> usize {
        let mut count = 0;
        for item in crate::readiness::readiness_items(self) {
            if !item.is_visible() || !item.is_acknowledgeable() {
                continue;
            }
            match item.key {
                crate::readiness::ReadinessKey::Alert(id) => {
                    if let Some(alert) = self.alerts.iter_mut().find(|a| a.id == id) {
                        alert.acknowledged = true;
                        self.statuses.acknowledge(id);
                    }
                }
                key => {
                    self.acknowledged_readiness.insert(key);
                }
            }
            count += 1;
        }
        count
    }

    /// PAN-89: forget acks for conditions that are no longer active, so the
    /// next episode of a condition shows again.
    pub fn prune_acknowledged_readiness(&mut self) {
        if self.acknowledged_readiness.is_empty() {
            return;
        }
        let active: HashSet<crate::readiness::ReadinessKey> =
            crate::readiness::readiness_items(self)
                .into_iter()
                .map(|i| i.key)
                .collect();
        self.acknowledged_readiness.retain(|k| active.contains(k));
    }

    /// Append a retained diagnostic event, evicting the oldest once the
    /// bounded history is full (docs/observability-diagnostics-plan.md
    /// Layer 1). Auto-follows: if the overlay is open and was already
    /// scrolled to the newest entry, the cursor advances to the new newest
    /// entry so a live event stream doesn't leave the operator staring at a
    /// stale scroll position.
    pub fn push_diagnostic_event(&mut self, event: DiagnosticEventRecord) {
        const MAX_DIAGNOSTIC_EVENTS: usize = 500;
        let was_at_end = self.diagnostic_events.len().saturating_sub(1) == self.diagnostics_scroll;
        self.diagnostic_events.push_back(event);
        while self.diagnostic_events.len() > MAX_DIAGNOSTIC_EVENTS {
            self.diagnostic_events.pop_front();
        }
        if was_at_end || self.show_diagnostics && self.diagnostic_events.len() == 1 {
            self.diagnostics_scroll = self.diagnostic_events.len().saturating_sub(1);
        }
    }

    /// Append a retained terminal-QSO outcome, evicting the oldest once the
    /// bounded ring is full (docs/observability-diagnostics-plan.md Layer
    /// 2). Same push-back/evict-oldest ordering as `push_diagnostic_event`
    /// above, at a tighter 50-entry cap, and the same scroll-auto-follow
    /// behavior (Task 3: the Recent-QSOs panel).
    pub fn push_recent_qso_outcome(&mut self, outcome: RecentQsoOutcome) {
        const MAX_RECENT_QSOS: usize = 50;
        // PAN-344: only a COMPLETED terminal outcome owns the toast; a
        // failed QSO never gets a "logged" wording.
        if matches!(outcome.outcome, QsoOutcome::Completed) {
            let status = self
                .qso_uploads
                .iter()
                .find(|s| s.uuid == outcome.qso_uuid)
                .cloned();
            self.completion_toast = Some(crate::upload_status::CompletionToast::start(
                &outcome.qso_uuid,
                &outcome.callsign,
                status.as_ref(),
                UtcTimestamp::now(),
            ));
        }
        let was_at_end = self.recent_qsos.len().saturating_sub(1) == self.recent_qsos_scroll;
        self.recent_qsos.push_back(outcome);
        while self.recent_qsos.len() > MAX_RECENT_QSOS {
            self.recent_qsos.pop_front();
        }
        if was_at_end || self.show_recent_qsos && self.recent_qsos.len() == 1 {
            self.recent_qsos_scroll = self.recent_qsos.len().saturating_sub(1);
        }
    }

    /// PAN-569: store a relayed heard-by snapshot. Every row's callsign is
    /// checked again with `heard_by::sanitize_receiver_callsign` (defence in
    /// depth over the client's own check): a failing row is dropped, never
    /// stripped, and a passing one is stored in its normalised form. The
    /// overlay's scroll cursor is clamped to the rows that remain.
    pub fn apply_heard_by(&mut self, mut snapshot: crate::heard_by::HeardBySnapshot) {
        if let Some(reply) = snapshot.last_good.as_mut() {
            reply.rows.retain_mut(|row| {
                match crate::heard_by::sanitize_receiver_callsign(&row.callsign) {
                    Some(call) => {
                        row.callsign = call;
                        true
                    }
                    None => false,
                }
            });
        }
        let rows = snapshot.last_good.as_ref().map_or(0, |r| r.rows.len());
        self.heard_by_scroll = self.heard_by_scroll.min(rows.saturating_sub(1));
        self.heard_by = Some(snapshot);
    }

    /// PAN-344: merge one relayed upload-status snapshot batch. Full
    /// snapshots arrive repeatedly, so correctness never relies on an
    /// individual best-effort transition: each entry merges by UUID and only
    /// a monotonic revision (>= current) replaces known state, and a missing
    /// entry never erases a known row result. Entries arriving before their
    /// row are retained here (bounded) so the row can match later.
    pub fn apply_qso_upload_statuses(
        &mut self,
        statuses: Vec<crate::upload_status::QsoUploadStatus>,
        now: UtcTimestamp,
    ) {
        const MAX_UPLOAD_STATUSES: usize = 100;
        for status in statuses {
            match self.qso_uploads.iter_mut().find(|e| e.uuid == status.uuid) {
                Some(entry) => {
                    if status.revision >= entry.revision {
                        *entry = status.clone();
                    } else {
                        continue;
                    }
                }
                None => {
                    self.qso_uploads.push(status.clone());
                    while self.qso_uploads.len() > MAX_UPLOAD_STATUSES {
                        // Preserve status for every visible row, even when late
                        // results for older registrations arrive afterwards.
                        let evict = self
                            .qso_uploads
                            .iter()
                            .position(|s| !self.recent_qsos.iter().any(|q| q.qso_uuid == s.uuid))
                            .unwrap_or(0);
                        self.qso_uploads.remove(evict);
                    }
                }
            }
            if let Some(toast) = self.completion_toast.as_mut() {
                toast.apply_status(&status, now);
            }
        }
    }

    /// The retained upload status for a QSO UUID, if any (PAN-344).
    pub fn upload_status_for(&self, uuid: &str) -> Option<&crate::upload_status::QsoUploadStatus> {
        self.qso_uploads.iter().find(|s| s.uuid == uuid)
    }

    /// The visible completion-toast text, or `None` when no toast is active
    /// or it has expired (PAN-344).
    pub fn active_toast_text(&self, now: UtcTimestamp) -> Option<String> {
        self.completion_toast
            .as_ref()
            .and_then(|t| t.text_at(now))
            .map(str::to_string)
    }

    /// Apply a relay rescore only to a row whose rank came from the same
    /// decode origin (PAN-381): native inputs rescore an `RX` or `RX+N` row,
    /// same-host WSJT-X inputs an `EXT` or `EX+N` row. A WSJT-X decode never
    /// updates a row pancetta heard itself, so its inputs never rescore one,
    /// and a row rebuilt from WSJT-X decodes after a band change is not
    /// rescored from another band's native inputs.
    pub fn refresh_local_rank_from(
        &mut self,
        callsign: &str,
        score: u32,
        factors: PriorityFactors,
        external: bool,
    ) {
        let Some(entry) = self.dx_stations.get(dx_row_call(callsign)) else {
            return;
        };
        let row_external = matches!(
            entry.source,
            SpotSource::External | SpotSource::ExternalNetwork
        );
        if row_external == external {
            self.refresh_local_rank(callsign, score, factors);
        }
    }

    /// Replace a row's local-decode rank with the relay's rescore after a QSO
    /// with that station ended (PAN-94), and rescore its cqdx spot with the
    /// same history so a stale network score cannot keep the row up. Keeps
    /// when each source was heard; rows with no local decode are left alone.
    ///
    /// A completed QSO (`worked_on_band`) also marks the row and its retained
    /// decodes worked, so the DX Hunter partition and the Station card agree
    /// with the Why line before the station is decoded again (PAN-228).
    /// Decodes match by the relay's hash-render identity, not by base call,
    /// and are marked only on the row's band (PAN-434): the row's dial is the
    /// latest decode of the rescore's origin, the dial the relay scored.
    pub fn refresh_local_rank(&mut self, callsign: &str, score: u32, factors: PriorityFactors) {
        let Some(entry) = self.dx_stations.get_mut(dx_row_call(callsign)) else {
            return;
        };
        let Some(rank) = entry.local_rank.as_mut() else {
            return;
        };
        rank.score = score;
        rank.factors = Some(factors);
        if factors.worked_on_band {
            entry.worked_before = true;
            let row_dial_mhz = entry.frequency;
            for m in &mut self.decoded_messages {
                // PAN-434: a line heard on another band (a WSJT-X dial) stays unmarked.
                if m.call_sign
                    .as_deref()
                    .is_some_and(|c| same_station(c, callsign))
                    && same_band_dial(row_dial_mhz, m.frequency)
                {
                    m.worked_before = true;
                }
            }
        }
        if let Some(network_at) = entry.network_rank.map(|rank| rank.at) {
            entry.network_rank = Some(entry.score_network_spot(network_at));
        }
        entry.refresh_priority_score();
        self.clamp_dx_hunter_selection();
    }

    /// Apply a fresh TX-placement snapshot (relayed from the coordinator's
    /// `MessageType::TxPlacementUpdate`). `v.received_at` is stamped by the
    /// relay layer (`tui_relay.rs`) at conversion time, since it owns the
    /// `pancetta_qso::PlacementSnapshot` -> `PlacementView` mapping; this
    /// method stores it as-is. Clamps `placement_cursor` into the new
    /// (possibly shorter) `slices` list — the same "cursor must survive a
    /// mutation" invariant Band Activity/DX Hunter/Callers established.
    ///
    /// **Parked-slice degradation warning (Task 14, edge-triggered):** when
    /// a park is active (`tx_offset_hold_hz.is_some()`), looks up the
    /// openness code at the parked frequency's bin in the NEW snapshot and
    /// compares it to `park_coverage_last` (the `(frequency, code)` as of
    /// the LAST call) — but ONLY when the tracked frequency still matches
    /// the currently-held one. A STRICT decrease at the SAME frequency
    /// (e.g. 3->1, 3->0, 2->0 — worse coverage than before) fires a
    /// one-shot `status_message` warning; an unchanged or improved code
    /// does not. `park_coverage_last` is updated to the new
    /// `(frequency, code)` every call regardless, so the fire is
    /// edge-triggered — a bin that stays degraded across many consecutive
    /// snapshots warns exactly once, on the transition, not on every update
    /// while still busy. No park active -> `park_coverage_last` resets to
    /// `None` (a fresh park always starts a clean baseline; see the field
    /// doc).
    ///
    /// **Re-park to a different frequency (Fix round 1):** the operator can
    /// re-park (Enter-park or the `o` modal) faster than a `PlacementView`
    /// snapshot arrives (~15s FT8 window), so `tx_offset_hold_hz` can change
    /// between two `apply_placement` calls without an intervening update at
    /// the OLD frequency. If the currently-held frequency doesn't match the
    /// frequency `park_coverage_last` was tracking, that's treated as a
    /// fresh baseline — same as `park_coverage_last == None` — so a
    /// comparison is never made across two different frequencies (which
    /// could otherwise fire a spurious warning, or mask a real one).
    pub fn apply_placement(&mut self, v: PlacementView) {
        let max_index = v.slices.len().saturating_sub(1);

        if let Some(hz) = self.tx_offset_hold_hz {
            let new_code = crate::ui::tx_placement::bin_index_for_freq(
                hz as f64,
                v.range,
                v.bin_hz,
                v.openness.len(),
            )
            .and_then(|b| v.openness.get(b).copied());

            // Only compare against the baseline if it was tracking THIS
            // frequency; a mismatch (re-parked since the last snapshot)
            // means there's no valid prior code to compare against here.
            let baseline_code = self
                .park_coverage_last
                .and_then(|(old_hz, old_code)| (old_hz == hz).then_some(old_code));

            if let (Some(old_code), Some(code)) = (baseline_code, new_code) {
                if code < old_code {
                    let busy = match code {
                        0 => "both",
                        1 => "E",
                        _ => "O",
                    };
                    let best = v
                        .slices
                        .first()
                        .map(|s| format!("{:.0}", s.offset_hz))
                        .unwrap_or_else(|| "\u{2014}".to_string());
                    self.statuses.push(
                        format!(
                        "\u{26a0} parked {hz} now busy in {busy} \u{2014} \u{2460} {best} better"
                    ),
                        pancetta_core::DiagnosticLevel::Warn,
                        crate::status::Origin::Relay,
                        None,
                        None,
                        std::time::Instant::now(),
                    );
                }
            }
            self.park_coverage_last = new_code.map(|code| (hz, code));
        } else {
            self.park_coverage_last = None;
        }

        self.placement = Some(v);
        self.placement_cursor = self.placement_cursor.min(max_index);
    }

    /// Bulk-resync `DxStation.watchlisted` from the autonomous operator's
    /// current DX watchlist (#197). Full replace, not a diff — a callsign
    /// missing from `callsigns` is cleared, matching this codebase's
    /// existing "self-healing bulk replace" convention (e.g.
    /// `FrequencyAllocator::set_own_frequencies`).
    pub fn apply_dx_watchlist(&mut self, callsigns: &[String], pinned: &[String]) {
        self.pinned_callsigns = pinned.iter().map(|c| c.to_uppercase()).collect();
        let watchlisted: std::collections::HashSet<String> =
            callsigns.iter().map(|c| c.to_uppercase()).collect();
        for station in self.dx_stations.values_mut() {
            station.pinned = self
                .pinned_callsigns
                .contains(&station.call_sign.to_uppercase());
            station.watchlisted =
                station.pinned || watchlisted.contains(&station.call_sign.to_uppercase());
        }
    }

    pub fn update_component_status(
        &mut self,
        component: String,
        status: String,
        level: pancetta_core::DiagnosticLevel,
    ) {
        self.set_relay_status(format!("{}: {}", component, status), level);
    }

    /// Replace one transient condition, independently of readiness alerts.
    pub fn update_coded_component_status(
        &mut self,
        component: String,
        status: String,
        level: pancetta_core::DiagnosticLevel,
        code: u32,
    ) {
        self.statuses.resolve(code);
        self.statuses.push(
            format!("{}: {}", component, status),
            level,
            crate::status::Origin::Relay,
            Some(code),
            None,
            std::time::Instant::now(),
        );
    }

    /// Append waterfall rows from a decoded window, keeping last 30 windows of data.
    pub fn push_waterfall_rows(&mut self, rows: Vec<Vec<f32>>) {
        self.cleanup_old_data();
        // 15 rows per 15s FT8 cycle (1 row/sec) × 30 cycles = ~7.5 minutes of history
        const MAX_WATERFALL_ROWS: usize = 450;
        self.waterfall_data.extend(rows);
        if self.waterfall_data.len() > MAX_WATERFALL_ROWS {
            let excess = self.waterfall_data.len() - MAX_WATERFALL_ROWS;
            self.waterfall_data.drain(..excess);
        }
    }

    /// PAN-419: whether the screen shows `panel`. Zoomed, the focused panel fills
    /// the screen in any view; otherwise the view draws exactly its `tab_order`
    /// (pinned to `ui::view_rects` by `tab_order_matches_rendered_panels_per_view`).
    pub fn panel_is_drawn(&self, panel: ActivePanel) -> bool {
        self.zoomed || ActivePanel::tab_order(self.active_view).contains(&panel)
    }

    /// PAN-419: move focus to the view's first panel when the screen does not
    /// show the focused one; a drawn focus is left alone.
    pub fn focus_a_drawn_panel(&mut self) {
        if !self.panel_is_drawn(self.active_panel) {
            self.active_panel = ActivePanel::tab_order(self.active_view)[0];
        }
    }

    pub fn next_panel(&mut self) {
        let order = ActivePanel::tab_order(self.active_view);
        // If the currently-focused panel isn't in this view (e.g. right
        // after a view switch), land on the first — topmost — panel rather
        // than skipping past it.
        let next_idx = match order.iter().position(|p| *p == self.active_panel) {
            Some(i) => (i + 1) % order.len(),
            None => 0,
        };
        self.active_panel = order[next_idx];
    }

    pub fn previous_panel(&mut self) {
        let order = ActivePanel::tab_order(self.active_view);
        let prev_idx = match order.iter().position(|p| *p == self.active_panel) {
            Some(i) => (i + order.len() - 1) % order.len(),
            None => 0,
        };
        self.active_panel = order[prev_idx];
    }

    pub fn next_item(&mut self) {
        self.scroll_down();
    }

    pub fn previous_item(&mut self) {
        self.scroll_up();
    }

    pub fn next_page(&mut self) {
        for _ in 0..10 {
            self.scroll_down();
        }
    }

    pub fn previous_page(&mut self) {
        for _ in 0..10 {
            self.scroll_up();
        }
    }

    pub fn toggle_help(&mut self) {
        self.help_visible = !self.help_visible;
        if self.help_visible {
            self.help_scroll = 0;
            self.statuses.push(
                "Help — press Escape or ? to close".to_string(),
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        } else {
            self.statuses.push(
                "Pancetta TUI Ready".to_string(),
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        }
    }

    /// Decoded messages in display order: directed-at-us first (pinned),
    /// then everything else in newest-first recency. Both the Band Activity
    /// renderer and `get_selected_station` walk this same ordering so
    /// scroll indices stay in sync between visible row and selected
    /// callsign — without that, an arriving directed-at-us decode would
    /// silently slide the highlight onto the wrong call.
    ///
    /// PAN-566: the operator's Band Activity filter narrows the non-directed
    /// rows here too (after Hunt), so every index reader follows it and a
    /// station calling us is never hidden.
    pub fn displayed_messages(&self) -> Vec<&DecodedMessageView> {
        self.band_rows(true)
    }

    /// The Band Activity rows, with (`user_filter`) or without the operator's
    /// display filter. Hunt's CQ narrowing applies either way.
    fn band_rows(&self, user_filter: bool) -> Vec<&DecodedMessageView> {
        let mut directed: Vec<&DecodedMessageView> = self
            .decoded_messages
            .iter()
            .rev()
            .filter(|m| m.is_directed_at_us)
            .collect();
        let mut others: Vec<&DecodedMessageView> = self
            .decoded_messages
            .iter()
            .rev()
            .filter(|m| !m.is_directed_at_us)
            .collect();
        // Hunt view narrows the non-directed rows to CQs only (DXpedition /
        // rare-station chasing wants CQ callers, not third-party exchange
        // noise). Directed-at-us rows are always kept regardless of view —
        // someone calling us must never be hidden. This lives here (not in
        // the renderer) so the cursor, the renderer, and Space all agree on
        // the same filtered list.
        if self.active_view == crate::view::ActiveView::Hunt {
            others.retain(|m| crate::band_filter::is_cq_message(&m.message));
        }
        if user_filter && self.band_filter.is_active() {
            others.retain(|m| self.band_filter_keeps(m));
        }
        directed.extend(others);
        directed
    }

    /// Whether the operator's Band Activity filter keeps a non-directed row
    /// (PAN-566). Preset first, then text. Text matches the sender's call
    /// (a resolved `<K1ABC>` counts as `K1ABC`), the row's grid or the
    /// entity name, case-insensitively, and never the message body.
    fn band_filter_keeps(&self, m: &DecodedMessageView) -> bool {
        use crate::band_filter::{contains_ignore_ascii_case, BandFilterPreset};
        // Own TX rows are directed in practice; keep them whatever the filter.
        if m.is_own_tx {
            return true;
        }
        let call = m.call_sign.as_deref();
        let identity = call.and_then(pancetta_core::callsign::resolve_hash_render);
        let preset_keeps = match self.band_filter.preset {
            BandFilterPreset::All => true,
            BandFilterPreset::Needed => call
                .filter(|_| identity.is_some())
                .is_some_and(|c| self.dx_need_flags_shown(c, m.needed, m.atno).0),
            BandFilterPreset::NotWorked => identity.is_some() && !m.worked_before,
            BandFilterPreset::CqOnly => crate::band_filter::is_cq_message(&m.message),
        };
        if !preset_keeps {
            return false;
        }
        let Some(needle) = self.band_filter.needle() else {
            return true;
        };
        if identity.is_some_and(|id| contains_ignore_ascii_case(id, needle)) {
            return true;
        }
        if m.grid_square
            .as_deref()
            .is_some_and(|g| contains_ignore_ascii_case(g, needle))
        {
            return true;
        }
        call.and_then(|c| self.dx_stations.get(dx_row_call(c)))
            .and_then(DxStation::display_entity)
            .is_some_and(|e| contains_ignore_ascii_case(e, needle))
    }

    /// `(shown, total)` for the Band Activity filter label: rows shown now,
    /// and rows the panel would show in this view with no filter.
    pub fn band_filter_counts(&self) -> (usize, usize) {
        (self.band_rows(true).len(), self.band_rows(false).len())
    }

    /// The Band Activity title label, `None` when no filter is on.
    pub fn band_filter_label(&self) -> Option<String> {
        if !self.band_filter.is_active() {
            return None;
        }
        let (shown, total) = self.band_filter_counts();
        self.band_filter.label(shown, total)
    }

    /// `n`: advance the preset (all → needed → not worked → CQ only → all).
    pub fn cycle_band_filter(&mut self) {
        self.band_filter.preset = self.band_filter.preset.next();
        self.clamp_band_activity_selection();
    }

    /// `n` in DX Hunter (PAN-590): show or hide network-only rows for the
    /// session and return the new setting. Re-clamps the cursor so a pin on
    /// a row that just hid cannot keep steering Space (`focused_callsign`
    /// reads `dx_hunter_pinned_call` first).
    pub fn toggle_network_spots(&mut self) -> bool {
        self.show_network_spots = !self.show_network_spots;
        self.clamp_dx_hunter_selection();
        self.show_network_spots
    }

    /// `Esc` on Band Activity: clear the preset and the text.
    pub fn clear_band_filter(&mut self) {
        self.band_filter = crate::band_filter::BandFilter::default();
        self.clamp_band_activity_selection();
    }

    /// `Shift+N`: open the filter-text prompt, remembering what Esc restores.
    pub fn open_band_filter_prompt(&mut self) {
        self.band_filter_prompt = crate::band_filter::BandFilterPrompt {
            visible: true,
            text_before: self.band_filter.text.clone(),
            pin_before: self.band_activity_pinned_call.clone(),
        };
        self.clamp_band_activity_selection();
    }

    /// A typed character in the prompt; the list narrows live.
    pub fn band_filter_push(&mut self, c: char) {
        if self.band_filter.push_char(c) {
            self.clamp_band_activity_selection();
        }
    }

    /// Backspace in the prompt.
    pub fn band_filter_pop(&mut self) {
        if self.band_filter.text.pop().is_some() {
            self.clamp_band_activity_selection();
        }
    }

    /// Close the prompt. `keep = false` (Esc) puts back the text and the
    /// cursor's station from when the prompt opened.
    pub fn close_band_filter_prompt(&mut self, keep: bool) {
        let prompt = std::mem::take(&mut self.band_filter_prompt);
        if !keep {
            self.band_filter.text = prompt.text_before;
            if prompt.pin_before.is_some() {
                self.band_activity_pinned_call = prompt.pin_before;
            }
        }
        self.clamp_band_activity_selection();
    }

    /// `Shift+J`: open the CQ modifier prompt empty (PAN-573). The prompt is
    /// drawn on the QSO Status panel's border, so it opens only while that
    /// panel is on screen: a hidden prompt would swallow every typed key,
    /// `s` and `k` included, with nothing on screen to explain why.
    pub fn open_cq_modifier_prompt(&mut self) {
        let qso_status_drawn = if self.zoomed {
            self.active_panel == ActivePanel::QsoStatus
        } else {
            ActivePanel::tab_order(self.active_view).contains(&ActivePanel::QsoStatus)
        };
        if !qso_status_drawn {
            self.set_local_status(
                "CQ modifier: show the QSO Status panel first (Operate, Hunt or Run view, not zoomed on another panel)"
                    .to_string(),
                pancetta_core::DiagnosticLevel::Warn,
            );
            return;
        }
        self.cq_modifier_prompt = crate::cq_modifier::CqModifierPrompt::opened();
        self.set_local_status(
            "CQ modifier: type DX, POTA or 123; Enter keeps, blank clears, Esc cancels".to_string(),
            pancetta_core::DiagnosticLevel::Info,
        );
    }

    /// Enter on the CQ modifier prompt (PAN-573): a valid value is stored and
    /// the prompt closes; a blank one clears the modifier and closes; an
    /// invalid one leaves the stored modifier and the typed text alone, keeps
    /// the prompt open, and puts the rule on the status line.
    pub fn submit_cq_modifier_prompt(&mut self) {
        use crate::cq_modifier::CqModifierSubmit;
        use pancetta_core::DiagnosticLevel;
        match self.cq_modifier_prompt.submit() {
            CqModifierSubmit::Set(modifier) => {
                self.cq_modifier_prompt = Default::default();
                self.set_local_status(format!("CQ modifier: {modifier}"), DiagnosticLevel::Info);
                self.cq_modifier = Some(modifier);
            }
            CqModifierSubmit::Cleared => {
                self.cq_modifier_prompt = Default::default();
                self.cq_modifier = None;
                self.set_local_status("CQ modifier cleared".to_string(), DiagnosticLevel::Info);
            }
            CqModifierSubmit::Invalid(err) => {
                self.set_local_status(err.to_string(), DiagnosticLevel::Warn);
            }
        }
    }

    /// Esc on the CQ modifier prompt: close it, stored modifier unchanged.
    pub fn cancel_cq_modifier_prompt(&mut self) {
        self.cq_modifier_prompt = Default::default();
    }

    /// DX stations in display order — the single source of truth for both
    /// the DX Hunter renderer and `get_selected_station`. Walk this exact
    /// ordering in both places so the highlighted row is always the Space
    /// call-target; if the renderer and the chooser sorted differently
    /// (the historic bug: renderer by `priority_score`, chooser by
    /// `last_seen`), Space would call a station the operator never
    /// highlighted.
    ///
    /// Comparator is a stable total order:
    ///   1. implausible callsign last (PAN-54 round 2, Codex #3910544298:
    ///      always sorts after every plausible-callsign row, regardless of
    ///      `worked_before`; without this key, an unworked-but-implausible
    ///      row could outrank an already-worked real station since
    ///      `worked_before` was compared first. Keyed on
    ///      `is_plausible_callsign(&call_sign)` directly rather than
    ///      `priority_score` — round 3, Codex #3910624274: `add_dx_spot`
    ///      stamps every DX-cluster row with a `priority_score: 0`
    ///      "not yet scored" sentinel before its real score arrives on a
    ///      later feed, which a `priority_score`-based check couldn't
    ///      distinguish from a genuinely Suspect-tier row)
    ///   2. needed first (`worked_before == false` before `== true`)
    ///   3. `priority_score` descending
    ///   4. `snr` descending
    ///   5. `frequency` ascending
    ///   6. `call_sign` ascending (final tiebreak → deterministic)
    ///
    /// Rows kept: seen within `DX_HUNTER_STALE_SECS`, not our own call, and
    /// (PAN-590) heard by pancetta or its WSJT-X within the same window unless
    /// network spots are on. "Heard" is [`DxStation::heard_since`]: a decode
    /// sets the offset and its time, while a cqdx.io `NET` row and a DX
    /// cluster row (whose source is `Local`) have no offset, so one predicate
    /// covers both network feeds, and a cqdx spot that keeps a row's
    /// `last_seen` fresh does not keep a stale decode listed as heard.
    pub fn displayed_dx_stations(&self) -> Vec<&DxStation> {
        // Drop spots not heard within the staleness window — a station last
        // heard minutes ago is no longer "current" DX to chase.
        let cutoff = UtcTimestamp::now() - SignedDuration::from_secs(Self::DX_HUNTER_STALE_SECS);
        // Belt-and-suspenders: even if our own callsign somehow slipped into
        // dx_stations (e.g. a stale entry from before #42 was extended), never
        // surface it to the operator at render time. (#42 extension)
        let our_call = self.station_info.call_sign.clone();
        let mut list: Vec<&DxStation> = self
            .dx_stations
            .values()
            .filter(|s| s.last_seen > cutoff)
            // PAN-590: network-only rows show only with network spots on.
            .filter(|s| self.show_network_spots || s.heard_since(cutoff))
            .filter(|s| {
                let ours = our_call.trim();
                ours.is_empty() || !s.call_sign.eq_ignore_ascii_case(ours)
            })
            .collect();
        list.sort_by(|a, b| {
            // PAN-54 round 3 (Codex #3910624274): `add_dx_spot` stamps
            // every DX-cluster row with the SENTINEL `priority_score: 0`
            // ("not yet scored by the tui_relay layer") before its real
            // score arrives on a later feed — comparing against
            // `TIER_BAND_WIDTH` treated that placeholder as genuinely
            // Suspect-tier and sorted a legitimate unworked/needed/ATNO
            // cluster spot to the bottom. Checking the callsign's own
            // plausibility directly sidesteps the placeholder entirely.
            let a_suspect = !pancetta_core::callsign::is_plausible_callsign(&a.call_sign);
            let b_suspect = !pancetta_core::callsign::is_plausible_callsign(&b.call_sign);
            a_suspect
                .cmp(&b_suspect)
                .then(a.worked_before.cmp(&b.worked_before))
                .then(b.priority_score.cmp(&a.priority_score))
                .then(b.snr.cmp(&a.snr))
                .then(
                    a.frequency
                        .partial_cmp(&b.frequency)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(a.call_sign.cmp(&b.call_sign))
        });
        list
    }

    /// Get the callsign, audio offset (Hz, within FT8 passband), and slot
    /// parity of the currently selected station. Returns the AUDIO frequency
    /// offset, not the dial frequency — the TransmitRequest pipeline expects
    /// an audio frequency in `[AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ]`,
    /// comfortably within the modulator's real `MAX_FREQUENCY_DEVIATION`
    /// (3100 Hz; `pancetta_ft8::modulator`). The slot parity is `Some`
    /// when the station was decoded from a Band Activity message (so we know
    /// which 15-second slot they transmit on), and `None` for DX cluster spots.
    ///
    /// Works from both Band Activity (decoded messages) and DX Hunter (spots).
    pub fn get_selected_station(
        &self,
    ) -> Option<(String, u64, Option<pancetta_core::slot::SlotParity>)> {
        match self.active_panel {
            ActivePanel::BandActivity => {
                // Walk the same ordering the renderer does — directed-first,
                // then by recency.
                let displayed = self.displayed_messages();
                let msg = displayed.get(self.band_activity_scroll)?;
                let callsign = msg.call_sign.as_ref()?;
                if callsign.is_empty() {
                    return None;
                }
                // delta_freq is the audio offset in Hz where the signal was
                // decoded. Clamp into the real FT8 passband since some
                // decoders produce out-of-range values for split-VFO or
                // reference markers.
                let audio_hz =
                    (msg.delta_freq as u64).clamp(AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ);
                Some((callsign.clone(), audio_hz, msg.slot_parity))
            }
            ActivePanel::DxHunter => {
                // Walk the SAME ordering the renderer draws (needed-first,
                // priority desc, then snr/freq/call tiebreaks) so the
                // highlighted row is exactly the Space call-target.
                let station = self.selected_dx_hunter_row()?;
                if station.call_sign.is_empty() {
                    return None;
                }
                // Local decodes carry the audio offset where we actually
                // heard the station — reply there. Space on a network spot
                // (no local offset, a known `spot_rf_hz`) never reaches this
                // value: `resolve_space_action` returns `CallSpot` first, and
                // the coordinator QSYs and derives the offset (PAN-287). The
                // 1500 Hz fallback remains only for a row with neither field
                // (test fixtures). Slot parity is `Some` only for local
                // decodes (network spots can't tell us the slot).
                let audio_hz = station.audio_offset_hz.unwrap_or(1500);
                Some((station.call_sign.clone(), audio_hz, station.slot_parity))
            }
            ActivePanel::Callers => {
                let displayed = self.displayed_callers();
                let msg = displayed.get(self.callers_scroll)?;
                let callsign = msg.call_sign.as_ref()?;
                if callsign.is_empty() {
                    return None;
                }
                // delta_freq is the audio offset where we heard them; reply
                // there. Clamp into the FT8 passband like the Band Activity arm.
                let audio_hz = (msg.delta_freq.round() as u64)
                    .clamp(AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ);
                Some((
                    pancetta_core::callsign::resolve_hash_render(callsign)?.to_string(),
                    audio_hz,
                    msg.slot_parity,
                ))
            }
            _ => None,
        }
    }

    /// The DX Hunter row under the cursor, walking the SAME ordering the
    /// renderer draws (needed-first, priority desc, then snr/freq/call
    /// tiebreaks). Shared by `get_selected_station` and the Space spot-call
    /// branch of `resolve_space_action`.
    pub fn selected_dx_hunter_row(&self) -> Option<&DxStation> {
        self.displayed_dx_stations()
            .get(self.dx_hunter_scroll)
            .copied()
    }

    /// PAN-287: the coordinator commanded a spot-call QSY to `dial_hz`
    /// (`TuiMessage::SpotQsy`). Follow it: when the dial lies on a different
    /// band of the operator's band list, switch the TUI's band exactly like a
    /// band key (stash and clear the live lists, restore a fresh cache);
    /// otherwise only the operating frequency moves.
    pub fn apply_spot_qsy(&mut self, dial_hz: u64) {
        let mhz = dial_hz as f64 / 1_000_000.0;
        self.note_commanded_dial(dial_hz);
        let target = self.configured_band_index(mhz);
        match target {
            Some(idx) if idx != self.current_band_index => {
                let old_band = self
                    .config
                    .bands
                    .bands
                    .get(self.current_band_index)
                    .map(|b| b.name.clone());
                self.current_band_index = idx;
                self.apply_band_selection(old_band);
                // The band's standard dial and the commanded dial agree for
                // the active mode; keep the commanded value authoritative.
                self.station_info.operating_frequency = mhz;
            }
            _ => {
                self.rig_band_synced = true;
                self.station_info.operating_frequency = mhz;
            }
        }
    }

    pub fn activate_selected(&mut self) {
        if let Some((callsign, _freq, _parity)) = self.get_selected_station() {
            self.statuses.push(
                format!("Calling {}...", callsign),
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        } else {
            self.statuses.push(
                "No station selected".to_string(),
                pancetta_core::DiagnosticLevel::Warn,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        }
    }

    /// The most-recent decode **directed at us** from `callsign`, if any.
    /// This is the same notion of "directed at us" the Callers panel uses
    /// (`is_directed_at_us`), filtered to a single callsign. `decoded_messages`
    /// is push-back (oldest→newest) so we walk it in reverse and take the first
    /// match. [`Self::resolve_space_action`] uses the same predicate, minus
    /// any WSJT-X decode PAN-435 refuses, to decide whether Space should
    /// answer a CQ (grid) or reply at the correct exchange step.
    pub fn last_directed_at_us_from(&self, callsign: &str) -> Option<&DecodedMessageView> {
        self.decoded_messages.iter().rev().find(|m| {
            m.is_directed_at_us
                && m.call_sign
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(callsign))
        })
    }

    /// PAN-571: Space's full outcome for the current focus: the command
    /// [`Self::resolve_space_action`] maps to, and the exact status text the
    /// TUI shows for it (including the three "nothing to do" texts).
    pub fn space_outcome(&self) -> SpaceOutcome {
        use crate::tui_runner::TuiCommand;
        use pancetta_core::DiagnosticLevel;
        match self.resolve_space_action() {
            Some(SpaceAction::Reply {
                callsign,
                frequency,
                dx_parity,
                step,
                snr,
            }) => SpaceOutcome {
                status: format!("Replying {} to {}", reply_step_label(step), callsign),
                command: Some(TuiCommand::RespondToCaller {
                    callsign,
                    frequency,
                    dx_parity,
                    step,
                    snr,
                }),
                level: DiagnosticLevel::Info,
            },
            Some(SpaceAction::Call {
                callsign,
                frequency,
                dx_parity,
            }) => SpaceOutcome {
                status: format!("Calling {}...", callsign),
                command: Some(TuiCommand::CallStation {
                    callsign,
                    frequency,
                    dx_parity,
                }),
                level: DiagnosticLevel::Info,
            },
            // PAN-287: a DX Hunter network spot; the coordinator QSYs to its
            // dial (after PTT-off when keyed), then calls.
            Some(SpaceAction::CallSpot {
                callsign,
                band,
                dial_hz,
                audio_offset_hz,
            }) => {
                let offset = match audio_offset_hz {
                    Some(o) => format!("{o} Hz"),
                    None => "auto offset".to_string(),
                };
                SpaceOutcome {
                    status: format!(
                        "Calling {} \u{2014} {} {:.3} MHz @ {}...",
                        callsign,
                        band,
                        dial_hz as f64 / 1_000_000.0,
                        offset
                    ),
                    command: Some(TuiCommand::CallNetworkSpot {
                        callsign,
                        band,
                        dial_hz,
                        audio_offset_hz,
                    }),
                    level: DiagnosticLevel::Info,
                }
            }
            // PAN-287: the spot can't be called in the active mode; nothing
            // is sent.
            Some(SpaceAction::Refused { message }) => SpaceOutcome {
                command: None,
                status: message,
                level: DiagnosticLevel::Warn,
            },
            None => {
                let status = match self.focused_callsign() {
                    Some(call) if self.is_engaged(&call) => {
                        format!(
                            "{} already has an active QSO \u{2014} cancel it first",
                            call
                        )
                    }
                    _ if self.has_unresolved_caller_hash() => {
                        "Callsign hash unresolved".to_string()
                    }
                    _ => "No station selected".to_string(),
                };
                SpaceOutcome {
                    command: None,
                    status,
                    level: DiagnosticLevel::Warn,
                }
            }
        }
    }

    /// Resolve what the Space key should do for the current global focus
    /// (Task 3 — `App::focused_callsign()`, NOT any one panel's own cursor),
    /// unifying the Space and Callers-Enter paths into "do the right next
    /// thing". Returns `None` when nothing is focused.
    ///
    /// - If the focused callsign has a most-recent decode directed at us (a
    ///   grid/report/R-report/RR73/73), classify it with the SAME
    ///   [`classify_caller_reply`] logic the Callers panel uses and return
    ///   [`SpaceAction::Reply`] at that smart-default step (their `RR73` → we
    ///   send `73`, their grid → we send our report, etc.).
    /// - PAN-287: if the focused row is the DX Hunter cursor row and it is a
    ///   network spot (no local `audio_offset_hz`, a known `spot_rf_hz`),
    ///   return [`SpaceAction::CallSpot`] with the spot's standard dial and
    ///   derived offset from [`crate::spot_call::resolve_spot_call`], or
    ///   [`SpaceAction::Refused`] with the refusal's status line. The
    ///   coordinator QSYs the rig there before calling.
    /// - Otherwise (a pure CQer, or a station heard locally) return
    ///   [`SpaceAction::Call`] — the historical Space behavior of answering
    ///   their CQ at the grid step on the current dial.
    /// - **Fix round 2 (operator-confirmed 2026-07-03):** if neither of the
    ///   above applies (no directed-at-us reply pending) AND the focused
    ///   callsign already has a live QSO ([`Self::is_engaged`]), Space must
    ///   NOT re-initiate/supersede it — that would blow away an in-progress
    ///   (possibly autonomous) exchange. Returns `None` (the same "nothing to
    ///   do" signal used when no station is focused at all); the caller
    ///   surfaces an operator-facing status message naming the callsign. The
    ///   operator must explicitly cancel the QSO first.
    ///
    /// The reply target's frequency/parity come from the directed decode itself
    /// (where we actually heard them) rather than the selected-row frequency,
    /// so a reply always lands on the right passband even if the operator
    /// selected the station from the DX Hunter (network-spot) row.
    ///
    /// The Call-branch frequency/parity fall back to whatever the active
    /// panel's own cursor resolution knows about this same station (the
    /// common case — a panel's pin and cursor stay in sync with its own
    /// focus) and otherwise to the FT8 calling-frequency default (1500 Hz,
    /// unknown parity) — e.g. focus resolved from the QSO Status panel,
    /// which has no cursor-based frequency lookup of its own.
    pub fn resolve_space_action(&self) -> Option<SpaceAction> {
        let callsign = self.focused_callsign()?;

        // PAN-435: refuse the selected row before looking up older replies
        // for the same callsign.
        let external_origin = self.focused_external_origin(&callsign);
        if let Some(message) = external_origin
            .and_then(|(call, dial, mode)| self.external_origin_refusal(call, dial, mode))
        {
            return Some(SpaceAction::Refused { message });
        }
        let Some(plain_call) = pancetta_core::callsign::resolve_hash_render(&callsign) else {
            return Some(SpaceAction::Refused {
                message: "Callsign hash unresolved".to_string(),
            });
        };

        // A retained native report from another band cannot stand in for
        // the selected WSJT-X decode after a QSY.
        let directed = self.decoded_messages.iter().rev().find(|m| {
            m.is_directed_at_us
                && m.call_sign
                    .as_deref()
                    .and_then(pancetta_core::callsign::resolve_hash_render)
                    .is_some_and(|c| c.eq_ignore_ascii_case(plain_call))
                && external_origin.is_none_or(|(_, dial, _)| same_band_dial(dial, m.frequency))
                && self.external_decode_refusal(m).is_none()
        });
        if let Some(msg) = directed {
            let step = classify_caller_reply(&msg.message, &self.station_info.call_sign);
            // Reply on the passband where we actually heard them, on their slot
            // parity if we know it — mirrors the Callers-Enter reply target.
            let reply_freq =
                (msg.delta_freq.round() as u64).clamp(AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ);
            return Some(SpaceAction::Reply {
                callsign: plain_call.to_string(),
                frequency: reply_freq,
                dx_parity: msg.slot_parity,
                step,
                snr: Some(msg.snr as f32),
            });
        }

        // Fix round 2 (operator-confirmed 2026-07-03): Space must never
        // re-initiate/supersede a station we already have a live QSO with.
        // With no directed-at-us reply pending (the branch above), there is
        // nothing safe left for Space to do — force the operator to cancel
        // the QSO explicitly instead of silently superseding it. `None` is
        // the same "nothing to do" signal already used elsewhere in this
        // function (e.g. no station focused at all); the caller resolves the
        // operator-facing message.
        if self.is_engaged(&callsign) {
            return None;
        }

        // PAN-287: a DX Hunter network spot (never heard locally) is called at
        // its own standard dial and offset, not at 1500 Hz on whatever dial
        // the rig happens to be on.
        if self.active_panel == ActivePanel::DxHunter {
            if let Some(row) = self
                .selected_dx_hunter_row()
                .filter(|r| pancetta_core::callsign::callsigns_match(&r.call_sign, &callsign))
            {
                // PAN-381: an `EX+N` row's offset came from a same-host
                // WSJT-X, possibly on another dial; pancetta never heard it,
                // so it is still called at the spot's own dial.
                let heard_locally =
                    row.audio_offset_hz.is_some() && row.source != SpotSource::ExternalNetwork;
                if let (false, Some(rf)) = (heard_locally, row.spot_rf_hz) {
                    return Some(
                        match crate::spot_call::resolve_spot_call(
                            rf,
                            &self.station_info.mode,
                            &self.config.bands.bands,
                        ) {
                            Ok(t) => SpaceAction::CallSpot {
                                callsign,
                                band: t.band_name,
                                dial_hz: t.dial_hz,
                                audio_offset_hz: t.audio_offset_hz,
                            },
                            Err(r) => SpaceAction::Refused {
                                message: r.status_line(&callsign),
                            },
                        },
                    );
                }
            }
        }

        let (frequency, dx_parity) = self
            .get_selected_station()
            .filter(|(c, _, _)| pancetta_core::callsign::callsigns_match(c, &callsign))
            .map(|(_, f, p)| (f, p))
            .or_else(|| {
                // `get_selected_station()` has no arm for `ActivePanel::QsoStatus`
                // (and its filter above only matches when it DOES resolve the
                // focused callsign), but `focused_callsign()` can still resolve
                // to an already-engaged station via `self.active_qsos`. Falling
                // all the way through to the (1500, None) default in that case
                // would discard the QSO's real TX frequency/parity and — via
                // `respond_to_cq_with`'s unfiltered `supersede_active_qsos_for`
                // — could blow away a live QSO to start a fresh Manual one at a
                // bogus 1500 Hz. Mirror exactly how `focused_callsign` resolves
                // the QsoStatus panel: look the callsign up in `active_qsos` and
                // use ITS real frequency/parity.
                self.active_qsos
                    .iter()
                    .find(|q| {
                        pancetta_core::callsign::callsigns_match(&q.their_callsign, &callsign)
                    })
                    .map(|q| (q.frequency_hz.round() as u64, q.tx_parity))
            })
            .unwrap_or((1500, None));

        Some(SpaceAction::Call {
            callsign,
            frequency,
            dx_parity,
        })
    }

    /// PAN-435, PAN-443: the status line refusing Space or a directed reply
    /// on a decode a same-host WSJT-X sent (PAN-381) unless WSJT-X heard it
    /// on pancetta's dial and mode; `None` for a native decode or a WSJT-X
    /// decode that passes. The dial rule is [`Self::external_origin_refusal`]'s.
    pub fn external_decode_refusal(&self, msg: &DecodedMessageView) -> Option<String> {
        if !msg.external {
            return None;
        }
        let call = msg.call_sign.as_deref().unwrap_or("this station");
        self.external_origin_refusal(call, msg.frequency, &msg.mode)
    }

    /// The callsign, dial in MHz and mode from the selected `EXT` or `EX+N`
    /// row matching `callsign`. An `EX+N` row with a network frequency
    /// keeps the PAN-287 spot-call path.
    fn focused_external_origin(&self, callsign: &str) -> Option<(&str, f64, &str)> {
        let same = |c: &str| {
            c.eq_ignore_ascii_case(callsign)
                || pancetta_core::callsign::callsigns_match(c, callsign)
        };
        let msg = match self.active_panel {
            ActivePanel::BandActivity => self
                .displayed_messages()
                .get(self.band_activity_scroll)
                .copied()?,
            ActivePanel::DxHunter => {
                let row = self
                    .selected_dx_hunter_row()
                    .filter(|r| same(&r.call_sign))?;
                // An `EX+N` row with a network frequency keeps the PAN-287
                // spot call, which retunes to the spot's dial.
                if row.source == SpotSource::ExternalNetwork && row.spot_rf_hz.is_some() {
                    return None;
                }
                return matches!(
                    row.source,
                    SpotSource::External | SpotSource::ExternalNetwork
                )
                .then_some((
                    row.call_sign.as_str(),
                    row.frequency,
                    row.mode.as_str(),
                ));
            }
            ActivePanel::Callers => self.selected_caller()?,
            _ => return None,
        };
        let call = msg.call_sign.as_deref()?;
        (msg.external && same(call)).then_some((call, msg.frequency, msg.mode.as_str()))
    }

    /// PAN-429: the PAN-435/PAN-443 refusal for a DX Hunter row heard only
    /// through WSJT-X (`EXT` or `EX+N`). For these sources the PAN-381 merge
    /// wrote WSJT-X's dial in MHz into `frequency` and WSJT-X's mode into
    /// `mode`, so the row is acted on only on pancetta's dial and mode.
    /// `RX`, `RX+N` and `NET` rows return `None`. Shift+H (Hound engage)
    /// applies this with no exemption; Space exempts an `EX+N` row with a
    /// network spot dial, which keeps the PAN-287 spot call.
    pub fn external_row_refusal(&self, row: &DxStation) -> Option<String> {
        match row.source {
            SpotSource::External | SpotSource::ExternalNetwork => {
                self.external_origin_refusal(&row.call_sign, row.frequency, &row.mode)
            }
            SpotSource::Local | SpotSource::Network | SpotSource::Both => None,
        }
    }

    /// Resolve the Fox offset for Shift+H. A network-only spot must be on
    /// the current dial before Hound can use its absolute RF frequency.
    pub fn hound_fox_offset(&self, row: &DxStation) -> Result<u64, String> {
        if row.source != SpotSource::Network {
            return self
                .external_row_refusal(row)
                .map_or(Ok(row.audio_offset_hz.unwrap_or(1500)), Err);
        }
        let no_spot = || format!("Hound: no usable FT8 spot frequency for {}.", row.call_sign);
        let rf = row.spot_rf_hz.ok_or_else(no_spot)?;
        let target = crate::spot_call::resolve_spot_call(
            rf,
            &self.station_info.mode,
            &self.config.bands.bands,
        )
        .map_err(|_| no_spot())?;
        let offset = target.audio_offset_hz.ok_or_else(no_spot)?;
        let operating = hz_from_mhz(self.station_info.operating_frequency);
        let readback = self.radio_frequency.and_then(hz_from_mhz);
        if matches!((operating, readback), (Some(o), Some(r)) if pancetta_core::types::band::is_band_change(o, r))
        {
            return Err("Hound: rig and operating bands differ.".to_string());
        }
        let current = readback
            .or(operating)
            .ok_or_else(|| "Hound: pancetta's dial is unknown.".to_string())?;
        if !pancetta_core::types::band::same_dial(current, target.dial_hz) {
            return Err(format!(
                "Hound: tune to {} {} for {}.",
                dial_label(target.dial_hz),
                self.station_info.mode,
                row.call_sign
            ));
        }
        Ok(offset)
    }

    /// PAN-435, PAN-443: refuse unless WSJT-X's dial (`wsjtx_dial_mhz`) is
    /// within [`pancetta_core::types::band::SAME_DIAL_SLACK_HZ`] of
    /// pancetta's dial and `mode` is pancetta's mode. Pancetta's dial is the
    /// rig readback when known, else the operating frequency; no band name is
    /// needed, so a shared dial on a band `pancetta_core::Band` cannot name
    /// passes. A readback that is a band change from the operating frequency
    /// also refuses, because the readback lags a band key and the rig
    /// transmits on its own dial. Pancetta never retunes to WSJT-X's dial.
    fn external_origin_refusal(
        &self,
        callsign: &str,
        wsjtx_dial_mhz: f64,
        mode: &str,
    ) -> Option<String> {
        use pancetta_core::types::band::{is_band_change, same_dial};
        let theirs = hz_from_mhz(wsjtx_dial_mhz);
        let target = hz_from_mhz(self.station_info.operating_frequency);
        let readback = self.radio_frequency.and_then(hz_from_mhz);
        let ours = readback.or(target);
        let rig_agrees = match (target, readback) {
            (Some(t), Some(r)) => !is_band_change(t, r),
            _ => true,
        };
        let ours_mode = self.station_info.mode.as_str();
        let mode_ok = mode.trim().eq_ignore_ascii_case(ours_mode.trim());
        let dial_ok = matches!((ours, theirs), (Some(o), Some(t)) if same_dial(o, t));
        if dial_ok && rig_agrees && mode_ok {
            return None;
        }
        let band_of = |hz: Option<u64>| hz.and_then(pancetta_core::Band::from_frequency);
        let named_bands_differ = matches!(
            (band_of(theirs), band_of(ours)),
            (Some(a), Some(b)) if a != b
        );
        let by_band = !rig_agrees || named_bands_differ;
        let label = |hz: Option<u64>| match (hz, band_of(hz)) {
            (Some(_), Some(band)) if by_band => band.to_string(),
            (Some(hz), _) => dial_label(hz),
            (None, _) => "an unknown dial".to_string(),
        };
        let (ours_label, rig_note) = if rig_agrees {
            (label(ours), String::new())
        } else {
            (label(target), format!(" (rig reads {})", label(readback)))
        };
        Some(format!(
            "Can't work {callsign}. WSJT-X heard it on {} {mode}. Pancetta is on {ours_label} \
             {ours_mode}{rig_note}.",
            label(theirs),
        ))
    }

    // === Callers panel ====================================================

    /// Stations currently calling US, in display order (newest first), one row
    /// per callsign (newest decode wins). Source is `decoded_messages`
    /// filtered to `is_directed_at_us`. Both the Callers renderer and
    /// `get_selected_station(Callers)` walk this exact list so the highlighted
    /// row is always the Enter reply-target.
    pub fn displayed_callers(&self) -> Vec<&DecodedMessageView> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut out: Vec<&DecodedMessageView> = Vec::new();
        // newest-first: iterate the deque in reverse (it is push-back oldest→newest)
        for msg in self.decoded_messages.iter().rev() {
            if !msg.is_directed_at_us {
                continue;
            }
            let Some(call) = msg.call_sign.as_ref() else {
                continue;
            };
            if call.is_empty() {
                continue;
            }
            // PAN-23: never surface `"<...>"`, FT8's literal placeholder for
            // an i3=4 nonstandard-callsign hash the local hash table
            // couldn't resolve (see PAN-16, app.rs's dx_stations insert
            // filter, applied to the exact same string). It's a legitimate,
            // correctly decoded frame — left in `decoded_messages` for
            // logs/QSO context — but it isn't a callsign at all and can
            // never actually be called, so it must not become a selectable
            // Callers-panel row (`selected_caller` reads this same list).
            let Some(identity) = pancetta_core::callsign::resolve_hash_render(call) else {
                continue;
            };
            let key = identity.to_uppercase();
            if seen.insert(key) {
                out.push(msg);
            }
        }
        out
    }

    pub fn has_unresolved_caller_hash(&self) -> bool {
        self.decoded_messages.iter().any(|msg| {
            msg.is_directed_at_us
                && msg.call_sign.as_deref().is_some_and(|call| {
                    pancetta_core::callsign::resolve_hash_render(call).is_none()
                })
        })
    }

    /// Re-derive `callers_scroll` from the pinned callsign and reset the reply
    /// override if the selected caller changed (so each newly-selected caller
    /// starts at its own smart default). Call this on EVERY path that can move
    /// the cursor or mutate the Callers list — Up/Down, Home/End/PgUp/PgDn,
    /// and decode arrival (`add_decoded_message`).
    ///
    /// The Callers list is newest-first and grows at row 0 as new callers
    /// arrive, so a bare positional index would slide the operator's selection
    /// (and the Enter reply-target) onto whoever just called. To prevent that
    /// we pin the SELECTED caller's callsign: if the pinned call is still in
    /// the list we re-point `callers_scroll` at its new index; if it's gone we
    /// clamp to the current bounds and adopt whatever caller now sits there.
    pub fn clamp_callers_selection(&mut self) {
        // Snapshot the callsigns in display order (owned) so we can mutate the
        // cursor without holding a borrow of `self` through `displayed_callers`.
        let calls: Vec<Option<String>> = self
            .displayed_callers()
            .iter()
            .map(|m| {
                m.call_sign
                    .as_deref()
                    .and_then(pancetta_core::callsign::resolve_hash_render)
                    .map(str::to_uppercase)
            })
            .collect();
        let len = calls.len();

        // First, re-derive the index from the pinned callsign so a list
        // growth/re-order doesn't retarget the operator.
        if let Some(ref pin) = self.callers_pinned_call {
            if let Some(pos) = calls
                .iter()
                .position(|c| c.as_deref() == Some(pin.as_str()))
            {
                self.callers_scroll = pos;
            }
        }

        let max = len.saturating_sub(1);
        if self.callers_scroll > max {
            self.callers_scroll = max;
        }
        // Adopt whatever caller the cursor now resolves to as the new pin.
        let current = calls.get(self.callers_scroll).cloned().flatten();
        self.callers_pinned_call = current.clone();
        if current != self.caller_override_for {
            self.caller_reply_override = None;
            self.caller_override_for = current;
        }
    }

    /// Re-derive `dx_hunter_scroll` from the pinned callsign so a list
    /// re-sort/growth doesn't silently retarget the Space call-target. Mirror
    /// of [`clamp_callers_selection`] for the DX-Hunter panel. Call this on
    /// every cursor-move and on every DX-list mutation (decode arrival,
    /// network-spot merge).
    ///
    /// If the pinned callsign is still present we re-point the cursor at its
    /// new index; if it left the list we clamp to bounds and adopt whatever
    /// station now sits under the cursor as the new pin.
    pub fn clamp_dx_hunter_selection(&mut self) {
        // Snapshot callsigns in display order (owned) to avoid holding a borrow
        // of `self` while we mutate the cursor.
        let calls: Vec<String> = self
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.clone())
            .collect();
        let len = calls.len();

        if let Some(ref pin) = self.dx_hunter_pinned_call {
            if let Some(pos) = calls.iter().position(|c| c == pin) {
                self.dx_hunter_scroll = pos;
            }
        }

        let max = len.saturating_sub(1);
        if self.dx_hunter_scroll > max {
            self.dx_hunter_scroll = max;
        }
        self.dx_hunter_pinned_call = calls.get(self.dx_hunter_scroll).cloned();
    }

    /// The station under the operator's attention: the ACTIVE panel's pinned
    /// (or cursor-resolved) callsign. One focus, shared by every panel —
    /// renderers highlight it everywhere via `is_focused`.
    pub fn dx_station_for(&self, call: &str) -> Option<&DxStation> {
        self.dx_stations.get(call).or_else(|| {
            self.dx_stations
                .values()
                .find(|row| pancetta_core::callsign::callsigns_match(&row.call_sign, call))
        })
    }

    pub fn focused_callsign(&self) -> Option<String> {
        match self.active_panel {
            ActivePanel::BandActivity => self
                .band_activity_pinned_call
                .clone()
                .or_else(|| self.get_selected_station().map(|(call, _, _)| call)),
            ActivePanel::DxHunter => self.dx_hunter_pinned_call.clone().or_else(|| {
                self.displayed_dx_stations()
                    .get(self.dx_hunter_scroll)
                    .map(|s| s.call_sign.clone())
            }),
            ActivePanel::Callers => self.callers_pinned_call.clone().or_else(|| {
                self.displayed_callers()
                    .get(self.callers_scroll)
                    .and_then(|m| m.call_sign.clone())
            }),
            ActivePanel::QsoStatus => self
                .active_qsos
                .get(self.qso_cursor)
                .map(|q| q.their_callsign.clone()),
            // The instrument has no "focused station" concept of its own —
            // its own selection cursor is `placement_cursor` (a slice index,
            // not a callsign).
            ActivePanel::TxPlacement => None,
            // The waterfall has no station selection either (PAN-389).
            ActivePanel::Waterfall => None,
        }
    }

    /// Compound-aware "is this callsign the current focus?"
    pub fn is_focused(&self, call: &str) -> bool {
        self.focused_callsign()
            .is_some_and(|f| pancetta_core::callsign::callsigns_match(&f, call))
    }

    /// Is this callsign one of our current active-QSO partners (an "engaged"
    /// stream)? Engaged stations get the tier-2 highlight (green ● + underline)
    /// in every list — visible even while the focus is elsewhere (multi-TX).
    pub fn is_engaged(&self, call: &str) -> bool {
        self.active_qsos
            .iter()
            .any(|q| pancetta_core::callsign::callsigns_match(&q.their_callsign, call))
    }

    /// Pin the Band Activity selection to the callsign currently under the
    /// cursor. Call after every deliberate cursor move.
    pub fn pin_band_activity_selection(&mut self) {
        self.band_activity_pinned_call = self
            .displayed_messages()
            .get(self.band_activity_scroll)
            .and_then(|m| m.call_sign.clone());
    }

    /// Re-derive `band_activity_scroll` from the pinned callsign after any
    /// list mutation. Falls back to a clamp (and clears the pin) if the
    /// pinned callsign left the list.
    pub fn clamp_band_activity_selection(&mut self) {
        // Snapshot callsigns in display order (owned) to avoid holding a borrow
        // of `self` while we mutate the cursor.
        let calls: Vec<Option<String>> = self
            .displayed_messages()
            .iter()
            .map(|m| m.call_sign.clone())
            .collect();
        let len = calls.len();

        let mut pinned_aged_out = false;
        if let Some(ref pin) = self.band_activity_pinned_call {
            if let Some(idx) = calls.iter().position(|call| {
                call.as_deref()
                    .is_some_and(|c| pancetta_core::callsign::callsigns_match(c, pin))
            }) {
                self.band_activity_scroll = idx;
                return;
            }
            // Pin was explicitly set but aged out of the list; clear it and re-adopt at scroll
            self.band_activity_pinned_call = None;
            pinned_aged_out = true;
        }
        let max = len.saturating_sub(1);
        self.band_activity_scroll = self.band_activity_scroll.min(max);
        // If the pinned call aged out, re-adopt whatever now sits at the resolved index
        if pinned_aged_out {
            self.band_activity_pinned_call =
                calls.get(self.band_activity_scroll).and_then(|m| m.clone());
        }
    }

    /// The currently-selected caller, if any.
    pub fn selected_caller(&self) -> Option<&DecodedMessageView> {
        self.displayed_callers().get(self.callers_scroll).copied()
    }

    /// The reply step to use for the selected caller: the operator override if
    /// set, otherwise the smart default classified from the caller's last
    /// directed message.
    pub fn current_caller_reply_step(&self) -> pancetta_core::ResponseStep {
        let smart = self
            .selected_caller()
            .map(|m| classify_caller_reply(&m.message, &self.station_info.call_sign))
            .unwrap_or_default();
        self.caller_reply_override.unwrap_or(smart)
    }

    /// Cycle the Callers reply override forward (Right) or backward (Left)
    /// through the ladder. Initializes from the current smart default on the
    /// first press, then steps from there.
    pub fn cycle_caller_reply(&mut self, forward: bool) {
        use pancetta_core::ResponseStep::*;
        const LADDER: [pancetta_core::ResponseStep; 5] =
            [Grid, Report, ReportAck, Rr73, SeventyThree];
        let current = self.current_caller_reply_step();
        let idx = LADDER.iter().position(|s| *s == current).unwrap_or(0);
        let next = if forward {
            (idx + 1) % LADDER.len()
        } else {
            (idx + LADDER.len() - 1) % LADDER.len()
        };
        self.caller_reply_override = Some(LADDER[next]);
        // Pin the override to the selected caller so a later selection change
        // resets it.
        self.caller_override_for = self.selected_caller().and_then(|m| {
            m.call_sign
                .as_deref()
                .and_then(pancetta_core::callsign::resolve_hash_render)
                .map(str::to_uppercase)
        });
    }

    /// Signal report (dB) we would send the selected caller, derived from the
    /// decode's SNR with the same round/clamp/default the QSO engine uses.
    pub fn caller_report_value(&self) -> i8 {
        self.selected_caller()
            .map(|m| (m.snr as f32).round() as i8)
            .map(|r| r.clamp(-30, 50))
            .unwrap_or(-15)
    }

    /// `true` if `callsign` is in an active QSO of ours (MINE flag).
    pub fn is_caller_mine(&self, callsign: &str) -> bool {
        self.active_qsos
            .iter()
            .any(|q| q.their_callsign.eq_ignore_ascii_case(callsign))
    }

    /// `true` if `callsign` appears to be mid-exchange with a THIRD party
    /// (BUSY flag): seen within the last ~90s in a 3-token `<to> <from>
    /// <payload>` exchange where neither party is us and the payload is a
    /// committed report/RR73/RRR/73. PAN-330: the payload classification is
    /// `pancetta_core::ft8_tokens::is_exchange_payload` — the same single
    /// definition `pancetta_qso::autonomous` uses (the TUI already depends
    /// on pancetta-qso and pancetta-core; the old private copy is gone).
    pub fn is_caller_busy(&self, callsign: &str) -> bool {
        const BUSY_WINDOW_SECS: i64 = 90;
        let now = UtcTimestamp::now();
        let our = self.station_info.call_sign.to_uppercase();
        let target = callsign.to_uppercase();
        self.decoded_messages.iter().any(|m| {
            if now.duration_since(m.timestamp).as_secs() > BUSY_WINDOW_SECS {
                return false;
            }
            third_party_exchange_participants(&m.message, &our).contains(&target)
        })
    }

    pub fn get_input_text(&self) -> String {
        self.tx_input_buffer.clone()
    }

    pub fn clear_input(&mut self) {
        self.tx_input_buffer.clear();
        self.tx_input_cursor = 0;
    }

    pub fn input_char(&mut self, c: char) {
        let c = c.to_ascii_uppercase();
        if self.tx_input_buffer.len() < 13 {
            self.tx_input_buffer.insert(self.tx_input_cursor, c);
            self.tx_input_cursor += 1;
            self.statuses.push(
                format!("TX: {}", self.tx_input_buffer),
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        }
    }

    pub fn delete_char(&mut self) {
        if self.tx_input_cursor > 0 {
            self.tx_input_cursor -= 1;
            self.tx_input_buffer.remove(self.tx_input_cursor);
            self.statuses.push(
                format!("TX: {}", self.tx_input_buffer),
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        }
    }

    /// Enter free-text compose mode. Shows the TX-message input line; while
    /// active, Char/Backspace edit the buffer and command letters are inert.
    pub fn enter_compose_mode(&mut self) {
        self.compose_mode = true;
        self.statuses.push(
            "Compose TX message — type, Enter to send, Esc to cancel".to_string(),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
    }

    /// Leave compose mode, discarding the in-progress buffer.
    pub fn cancel_compose_mode(&mut self) {
        self.compose_mode = false;
        self.clear_input();
        self.statuses.push(
            "Compose cancelled".to_string(),
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
    }

    /// A small compose prompt for the status / input line, e.g.
    /// `TX> CQ K5ARH EM00_`. Returns `None` when not composing.
    pub fn compose_prompt(&self) -> Option<String> {
        if self.compose_mode {
            Some(format!("TX> {}_", self.tx_input_buffer))
        } else {
            None
        }
    }

    pub fn update_autonomous_status(&mut self, status: AutonomousStatus) {
        self.autonomous_status = Some(status);
    }

    /// Install the audio device lists enumerated by the coordinator into
    /// the device-selection picker. `current_output` (the configured
    /// output device name) is pre-selected so the picker opens on the
    /// active choice. Matched case-insensitively against the enumerated
    /// names; "default"/empty falls back to the OS-default entry.
    pub fn set_audio_devices(
        &mut self,
        input: Vec<(String, bool)>,
        output: Vec<(String, bool)>,
        current_output: Option<String>,
    ) {
        self.device_selection.input_devices = input;
        self.device_selection.output_devices = output;

        // Pre-select the current output device.
        let want = current_output.unwrap_or_default();
        let want_default = want.is_empty() || want.eq_ignore_ascii_case("default");
        let out_idx = self
            .device_selection
            .output_devices
            .iter()
            .position(|(name, is_default)| {
                if want_default {
                    *is_default
                } else {
                    name.eq_ignore_ascii_case(&want)
                }
            })
            .unwrap_or(0);
        self.device_selection.selected_output_idx = out_idx;

        // Default the input cursor to the OS-default input if present.
        let in_idx = self
            .device_selection
            .input_devices
            .iter()
            .position(|(_, is_default)| *is_default)
            .unwrap_or(0);
        self.device_selection.selected_input_idx = in_idx;
    }

    /// Seed `rig_selection` from a `TuiMessage::RigConfigUpdate` (PAN-59).
    /// Pre-populates the modal with live values so it opens editable, not
    /// blank — mirrors `set_audio_devices`'s seeding of `device_selection`.
    /// Called at startup and again each time the `i` picker opens (PAN-60);
    /// when the open picker already has operator edits, or `select_seq` shows
    /// the reply was read before the coordinator handled the operator's latest
    /// `SelectRig`, it merges only the refreshed port and bookmark lists
    /// instead of overwriting the form.
    #[allow(clippy::too_many_arguments)] // Mirror the rig update message fields and ordering token without changing modal merge behavior.
    pub fn apply_rig_config_update(
        &mut self,
        mut available_ports: Vec<String>,
        current_model: String,
        current_port: String,
        current_baud_rate: u32,
        current_ptt_method: pancetta_config::rig::PttMethod,
        bookmarks: Vec<pancetta_config::rig::RigBookmark>,
        select_seq: u64,
    ) {
        // PAN-60: this arrives a frame or two after `i` opens the picker.
        // If the operator already started editing, only take the new port
        // and bookmark lists -- overwriting the form here would wipe an
        // edit in progress. The same goes for a reply read before the
        // coordinator handled the latest SelectRig, however late it is
        // drained (PAN-60 review): it would put the old rig back.
        if select_seq < self.rig_selection.submits_sent
            || (self.rig_selection.visible && self.rig_selection.has_operator_edits())
        {
            self.rig_selection
                .merge_refreshed_ports(available_ports, bookmarks);
            return;
        }
        // I-2a fix (PAN-59 final review): if the configured port isn't
        // among the enumerated ones (the rig is unplugged, or it's a
        // `host:port` network-rig spec -- `serialport::available_ports()`
        // never enumerates those), falling back to index 0 of an unrelated
        // list would preselect some OTHER device. Combined with I-2b (the
        // Enter-key handler refusing an empty `selected_port()`), that
        // preselection is exactly what silently rewrites the operator's
        // real port the moment they press Enter without ever touching the
        // Port field. Prepend the current value instead so "leave the
        // port alone" is always a selectable, default-selected option.
        let selected_port_idx = match available_ports.iter().position(|p| *p == current_port) {
            Some(idx) => idx,
            None => {
                if !current_port.is_empty() {
                    available_ports.insert(0, current_port.clone());
                }
                0
            }
        };
        // PAN-64: a schema-valid live baud/PTT outside these fixed
        // enumerated choices (e.g. a hand-edited `baud_rate = 230400`, or
        // `PttMethod::Parallel`) previously fell back to `1`/`0` here,
        // silently substituting 9600/None into the index and permanently
        // losing the true value -- `selected_baud()`/`selected_ptt()`
        // (and everything downstream: display, `SelectRig`,
        // `SaveRigBookmark`) had no way to recover it. `NOT_ENUMERATED`
        // preserves the true value in `live_baud_rate`/`live_ptt_method`
        // instead.
        let selected_baud_idx = RIG_BAUD_RATES
            .iter()
            .position(|b| *b == current_baud_rate)
            .unwrap_or(NOT_ENUMERATED);
        let selected_ptt_idx = rig_ptt_methods()
            .iter()
            .position(|m| *m == current_ptt_method)
            .unwrap_or(NOT_ENUMERATED);

        self.rig_selection.available_ports = available_ports;
        self.rig_selection.model = current_model;
        self.rig_selection.selected_port_idx = selected_port_idx;
        self.rig_selection.selected_baud_idx = selected_baud_idx;
        self.rig_selection.selected_ptt_idx = selected_ptt_idx;
        self.rig_selection.live_baud_rate = current_baud_rate;
        self.rig_selection.live_ptt_method = current_ptt_method;
        // Keep the committed snapshot (I-3) in sync with this freshly-
        // authoritative baseline.
        self.rig_selection.snapshot_committed();
        self.rig_selection.bookmarks = bookmarks;
    }

    pub fn toggle_autonomous(&mut self) {
        if let Some(ref mut status) = self.autonomous_status {
            status.enabled = !status.enabled;
            self.statuses.push(
                if status.enabled {
                    "Autonomous mode enabled".to_string()
                } else {
                    "Autonomous mode disabled".to_string()
                },
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
            info!(
                "Autonomous mode: {}",
                if status.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
        } else {
            // No live status yet (the autonomous loop pushes one per
            // 15s slot). The toggle command still goes to the
            // coordinator; the runtime gate flips regardless.
            self.statuses.push(
                "Autonomous toggle sent (waiting for live status)".to_string(),
                pancetta_core::DiagnosticLevel::Info,
                crate::status::Origin::Local,
                None,
                None,
                std::time::Instant::now(),
            );
        }
    }

    /// Toggle local Fox-mode mirror flag for optimistic TUI feedback.
    ///
    /// The coordinator's `SetFoxMode` handler is the authority; this method
    /// only flips the local bool so the title-bar "FOX" chip appears
    /// immediately without waiting for a round-trip. The coordinator echoes
    /// the authoritative state via the standard `StatusUpdate` path.
    pub fn toggle_fox_mode(&mut self) {
        self.fox_mode = !self.fox_mode;
        self.statuses.push(
            if self.fox_mode {
                "Fox mode ON — calling CQ + answering callers (Shift+X to disengage)".to_string()
            } else {
                "Fox mode OFF".to_string()
            },
            pancetta_core::DiagnosticLevel::Info,
            crate::status::Origin::Local,
            None,
            None,
            std::time::Instant::now(),
        );
        info!(
            "Fox mode: {}",
            if self.fox_mode { "enabled" } else { "disabled" }
        );
    }

    /// Merge live spot groups from cqdx.io into the DX station list.
    ///
    /// Network spots used to land with `priority_score: 0`, so they always
    /// sorted to the bottom of the DX Hunter list regardless of how rare
    /// they were. We now run the same #164 tiered `PriorityScorer` the
    /// live-decode path uses (via `DxStationLookupAdapter`), so a
    /// needed/ATNO/notable cluster spot ranks in the tier it actually
    /// belongs to, not just a coarse bucket.
    pub fn merge_spot_groups(&mut self, spots: &[crate::tui_runner::CqdxSpotInfo]) {
        for spot in spots {
            // Never insert our own callsign into the DX Hunter via network
            // spots (e.g. a PSKReporter/cqdx monitor reporting our own TX).
            // (#42 extension)
            if self.is_our_call(&spot.dx_call) {
                continue;
            }
            let entry = self
                .dx_stations
                .entry(spot.dx_call.clone())
                .or_insert_with(|| DxStation {
                    call_sign: spot.dx_call.clone(),
                    grid_square: spot.grid.clone(),
                    grid_origin: spot.grid.is_some().then_some(GridOrigin::Network),
                    frequency: spot.frequency_hz as f64 / 1_000_000.0,
                    band: pancetta_core::Band::from_frequency(spot.frequency_hz),
                    mode: spot.mode.clone(),
                    last_seen: UtcTimestamp::now(),
                    snr: spot.best_snr.unwrap_or(0),
                    distance: None,
                    bearing: None,
                    worked_before: false,
                    needed: spot.needed,
                    atno: spot.atno,
                    // Not computed for cqdx live-spot groups: this path (the
                    // TUI's cqdx network feed) has no access to the
                    // coordinator's CachedStationLookup that the local
                    // per-band QSO-DB cross-reference needs. Network spots
                    // retain cqdx's own `needed`/`atno` flags. The frame
                    // refresh can select a local display verdict.
                    band_needed: false,
                    priority_score: 0,
                    local_rank: None,
                    network_rank: None,
                    source: SpotSource::Network,
                    entity_name: Some(spot.entity_name.clone()).filter(|s| !s.is_empty()),
                    // PAN-284: resolved once, here; frames read it.
                    offline_entity: pancetta_core::dxcc::entity_for_callsign(&spot.dx_call),
                    rarity_tier: Some(spot.rarity_tier.clone()),
                    reporter_count: Some(spot.reporter_count),
                    is_notable: spot.is_notable,
                    notable_type: spot.notable_type.clone(),
                    confidence: Some(spot.confidence),
                    best_snr_network: spot.best_snr,
                    last_seen_network: Some(spot.last_seen),
                    // Network spots carry no passband / slot information.
                    audio_offset_hz: None,
                    slot_parity: None,
                    spot_rf_hz: Some(spot.frequency_hz),
                    watchlisted: false,
                    pinned: false,
                });

            // If already exists from a local (or PAN-381 external) decode,
            // upgrade source
            entry.source = entry.source.clone().after_network_spot();
            // Always update network metadata
            entry.rarity_tier = Some(spot.rarity_tier.clone());
            entry.reporter_count = Some(spot.reporter_count);
            entry.is_notable = spot.is_notable;
            entry.notable_type = spot.notable_type.clone();
            entry.confidence = Some(spot.confidence);
            entry.best_snr_network = spot.best_snr;
            entry.last_seen_network = Some(spot.last_seen);
            // PAN-287: keep the spot RF current (the DX can move).
            entry.spot_rf_hz = Some(spot.frequency_hz);
            // PAN-562: a network-only row has no local band, so its Band
            // column follows the latest spot, the band Space tunes to. A
            // locally heard row keeps its own band and frequency.
            if matches!(entry.source, SpotSource::Network) {
                entry.frequency = spot.frequency_hz as f64 / 1_000_000.0;
                entry.band = pancetta_core::Band::from_frequency(spot.frequency_hz);
            }
            // cqdx is authoritative for needs; keep them current each tick.
            entry.needed = spot.needed;
            entry.atno = spot.atno;
            if !spot.entity_name.is_empty() {
                entry.entity_name = Some(spot.entity_name.clone());
            }
            // Keep `last_seen` (the staleness clock for the DX Hunter display)
            // current with the network's last-heard timestamp so an actively
            // spotted station does not age off the list while it's still being
            // reported. Take the max so a fresh local decode is never aged back.
            if let Some(net_dt) = UtcTimestamp::from_parts(spot.last_seen, 0) {
                if net_dt > entry.last_seen {
                    entry.last_seen = net_dt;
                }
            }

            // Replace this source's score using the latest spot signal.
            // Local band/worked history remains available when previously decoded.
            // The display chooses the higher of the two latest source scores.
            entry.network_rank = Some(entry.score_network_spot(UtcTimestamp::now()));
            entry.refresh_priority_score();
        }

        // A network-spot merge can re-sort the DX-Hunter list; keep the cursor
        // pinned to the operator's selected callsign.
        self.clamp_dx_hunter_selection();
    }

    pub fn toggle_autonomous_pause(&mut self) {
        if let Some(ref mut status) = self.autonomous_status {
            if status.enabled {
                // Toggle paused state via the state string.
                if status.state == "Paused" {
                    status.state = "Hunting".to_string();
                    self.statuses.push(
                        "Autonomous resumed".to_string(),
                        pancetta_core::DiagnosticLevel::Info,
                        crate::status::Origin::Local,
                        None,
                        None,
                        std::time::Instant::now(),
                    );
                } else {
                    status.state = "Paused".to_string();
                    self.statuses.push(
                        "Autonomous paused".to_string(),
                        pancetta_core::DiagnosticLevel::Info,
                        crate::status::Origin::Local,
                        None,
                        None,
                        std::time::Instant::now(),
                    );
                }
                info!("Autonomous state: {}", status.state);
            }
        }
    }

    /// Find the best TX audio offset given current spectral activity and
    /// recent decode history. Returns `None` if every candidate is occupied
    /// in our parity. Caller updates `tx_frequency_offset` if Some.
    ///
    /// Scoring (lower = better):
    ///   spectral_penalty = peak amplitude in latest waterfall row near offset
    ///   decode_penalty   = N decodes within 37.5 Hz in our parity (last 60s)
    ///   own_penalty      = 1.0 if any active QSO within 75 Hz else 0.0
    ///   center_bias      = (|offset - 1500| / 1300) * 0.3   (small)
    ///
    /// Hard reject: any candidate with decode_penalty > 0 or own_penalty > 0.
    /// Among the remaining, lowest spectral + center_bias wins.
    /// Find the best TX audio offset. Returns `(offset_hz, is_truly_clear)`.
    /// Always returns `Some` when the search range is non-empty — on a busy
    /// band it picks the least-congested slot rather than giving up (a fully
    /// clear slot is rare in practice). `is_truly_clear` is false when the
    /// pick is a best-effort gap with stations within `SEPARATION_HZ`.
    pub fn find_clear_offset(&self) -> Option<(f64, bool)> {
        use pancetta_core::slot::SlotParity;

        const MIN_HZ: f64 = 200.0;
        const MAX_HZ: f64 = 2800.0;
        const STEP_HZ: f64 = 25.0;
        const SEPARATION_HZ: f64 = 75.0;
        const NEIGHBOR_HZ: f64 = 37.5;
        const SPECTRAL_RANGE_HZ: (f64, f64) = (0.0, 3000.0);

        let tx_parity: Option<SlotParity> = self.resolve_tx_parity();
        let now = UtcTimestamp::now();
        let cutoff = now - SignedDuration::from_secs(60);

        let latest_row: Option<&Vec<f32>> = self.waterfall_data.last();

        let own_freqs: Vec<f64> = self.active_qsos.iter().map(|q| q.frequency_hz).collect();

        let recent_decodes_in_parity: Vec<f64> = self
            .decoded_messages
            .iter()
            .filter(|m| m.timestamp >= cutoff)
            .filter(|m| match (tx_parity, m.slot_parity) {
                (Some(my), Some(theirs)) => my == theirs,
                // tx_parity unknown → treat all decodes as blocking.
                (None, _) => true,
                // decode parity unknown → treat as blocking (safer default).
                (Some(_), None) => true,
            })
            .map(|m| m.delta_freq as f64)
            .collect();

        // Always return a best-effort offset: a fully clear slot is rare on a
        // live band, so instead of rejecting congested candidates we SCORE
        // every one and pick the least-congested. Tiered penalties guarantee
        // any truly-clear slot beats any congested slot, an occupied-but-
        // distant slot beats a nearer one, and our own running QSO is avoided
        // hardest. The returned bool is whether the chosen slot is truly clear
        // (no station within SEPARATION_HZ), for an honest status message.
        let mut best: Option<(f64, f64, bool)> = None; // (offset, score, is_clear)
        let mut hz = MIN_HZ;
        while hz <= MAX_HZ {
            let nearest_decode = recent_decodes_in_parity
                .iter()
                .map(|&f| (f - hz).abs())
                .fold(f64::INFINITY, f64::min);
            let nearest_own = own_freqs
                .iter()
                .map(|&f| (f - hz).abs())
                .fold(f64::INFINITY, f64::min);
            let near_decode = nearest_decode <= SEPARATION_HZ;
            let near_own = nearest_own <= SEPARATION_HZ;
            let is_clear = !near_decode && !near_own;

            let spectral = if let Some(row) = latest_row {
                spectral_peak(row, hz, NEIGHBOR_HZ, SPECTRAL_RANGE_HZ) as f64
            } else {
                0.0
            };
            let center_bias = ((hz - 1500.0).abs() / 1300.0) * 0.3;
            // Congestion penalties (base ensures tiering: clear < decode-near
            // < own-near; spectral ~[0,1] and center_bias ~[0,0.3] only break
            // ties within a tier). Graded by distance so we drift toward the
            // widest gap when nothing is clear.
            let decode_pen = if near_decode {
                10.0 + (SEPARATION_HZ - nearest_decode)
            } else {
                0.0
            };
            let own_pen = if near_own {
                100.0 + (SEPARATION_HZ - nearest_own)
            } else {
                0.0
            };
            let score = spectral + center_bias + decode_pen + own_pen;
            best = match best {
                Some((_, prev, _)) if prev <= score => best,
                _ => Some((hz, score, is_clear)),
            };
            hz += STEP_HZ;
        }
        best.map(|(hz, _, is_clear)| (hz, is_clear))
    }

    /// Find the best TX offset from the authoritative TX-placement
    /// snapshot (`self.placement`), when one has arrived, rather than
    /// [`Self::find_clear_offset`]'s locally re-derived heuristic (FQ-F8).
    ///
    /// `self.placement`'s slices come from
    /// `AutonomousOperator::placement_snapshot`, the SAME `SmartFrequencyAllocator`
    /// ranking the autonomous operator uses for real TX-frequency decisions
    /// (the single-scorer invariant) — so a pick made here can never
    /// disagree with what the TxPlacement panel is showing or what the
    /// autonomous engine would actually choose, unlike a separately-computed
    /// local score.
    ///
    /// When our own TX parity is resolvable ([`Self::resolve_tx_parity`]),
    /// prefers the highest-scored slice that is clear in THAT specific slot
    /// (`clear_first` for Even, `clear_second` for Odd) — a decode in the
    /// opposite/DX slot cannot collide with our own transmission, so it's
    /// irrelevant to this pick. Falls back to the single best-scored slice
    /// overall (regardless of parity) when parity is unknown, or when no
    /// slice is clear in our own parity.
    ///
    /// Returns `None` if no placement snapshot has arrived yet or it has no
    /// slices — callers should fall back to
    /// [`Self::find_clear_offset`] in that case.
    pub fn find_clear_offset_preferring_placement(&self) -> Option<(f64, bool)> {
        use pancetta_core::slot::SlotParity;

        let placement = self.placement.as_ref()?;
        let top = placement.slices.first()?;

        if let Some(parity) = self.resolve_tx_parity() {
            let clear_in_our_slot = |s: &&PlacementSlice| match parity {
                SlotParity::Even => s.clear_first,
                SlotParity::Odd => s.clear_second,
            };
            if let Some(best) = placement.slices.iter().find(clear_in_our_slot) {
                return Some((best.offset_hz, true));
            }
        }

        // Parity unknown, or nothing is clear in our own slot: best
        // available regardless of parity — the top-ranked slice overall
        // (slices are sorted score-descending by the allocator).
        Some((top.offset_hz, top.clear_first && top.clear_second))
    }

    /// The parity our station will TX in. Active QSO wins; otherwise fall
    /// back to config (Even/Odd) or None for Auto.
    pub fn resolve_tx_parity(&self) -> Option<pancetta_core::slot::SlotParity> {
        if let Some(qso) = self.active_qsos.first() {
            if let Some(p) = qso.tx_parity {
                return Some(p);
            }
        }
        match self.config.station.tx_self_parity {
            pancetta_config::station::TxSelfParity::Even => {
                Some(pancetta_core::slot::SlotParity::Even)
            }
            pancetta_config::station::TxSelfParity::Odd => {
                Some(pancetta_core::slot::SlotParity::Odd)
            }
            pancetta_config::station::TxSelfParity::Auto => None,
        }
    }
}

/// A short human label for a reply step, for operator status messages
/// ("Replying 73 to VB7F"). Matches the vocabulary the Callers panel uses
/// (`ui::callers::reply_label`) but without a filled-in report value, since the
/// Space-feedback line names the action rather than the exact frame.
pub fn reply_step_label(step: pancetta_core::ResponseStep) -> &'static str {
    use pancetta_core::ResponseStep;
    match step {
        ResponseStep::Grid => "grid",
        ResponseStep::Report => "report",
        ResponseStep::ReportAck => "R-report",
        ResponseStep::Rr73 => "RR73",
        ResponseStep::SeventyThree => "73",
    }
}

/// Classify a station's directed-at-us message and pick the sequence step our
/// reply should open at. This is the Callers panel's smart default.
///
/// Mirrors `pancetta_qso::exchange::MessageExchange::parse_message`'s
/// classification, kept small and local because `pancetta-tui` does not depend
/// on `pancetta-qso`. The mapping (third token after two callsigns):
///
/// | their last message | our smart-default reply |
/// |--------------------|-------------------------|
/// | their CQ           | `Grid`                  |
/// | bare directed call (`US THEM`) | `Report`    |
/// | grid (`US THEM FN42`) | `Report`             |
/// | signal report (`US THEM -12`) | `ReportAck`  |
/// | R-report (`US THEM R-12`) | `Rr73`           |
/// | RR73 / RRR (`US THEM RR73`) | `SeventyThree` |
/// | 73 (`US THEM 73`)  | `SeventyThree`          |
/// | anything else      | `Grid`                  |
///
/// `our_call` is unused for the mapping itself (the message is already known
/// to be directed at us) but is accepted for symmetry and future use.
pub fn classify_caller_reply(msg_text: &str, _our_call: &str) -> pancetta_core::ResponseStep {
    use pancetta_core::ResponseStep;
    let text = msg_text.trim().to_uppercase();
    if text.is_empty() {
        return ResponseStep::Grid;
    }
    // Their CQ → start at the top with our grid.
    if text.starts_with("CQ ") || text == "CQ" {
        return ResponseStep::Grid;
    }
    let parts: Vec<&str> = text.split_whitespace().collect();
    match parts.as_slice() {
        // Bare directed call "US THEM" — no payload yet: send our report
        // (they are calling us and expect the report exchange to begin).
        [_to, _from] => ResponseStep::Report,
        // "US THEM <payload>"
        [_to, _from, payload] => {
            let p = *payload;
            if p == "RR73" || p == "RRR" || p == "73" {
                // They closed; we acknowledge with 73 (completes + logs).
                ResponseStep::SeventyThree
            } else if let Some(rest) = p.strip_prefix('R') {
                // "R-12" / "R+05" → they already rogered our report; close.
                // (Bare "R" with no sign falls through to Grid.)
                if rest.starts_with(['-', '+']) && rest[1..].chars().all(|c| c.is_ascii_digit()) {
                    ResponseStep::Rr73
                } else {
                    ResponseStep::Grid
                }
            } else if p.starts_with(['-', '+']) && p[1..].chars().all(|c| c.is_ascii_digit()) {
                // "-12" / "+05" → a signal report; reply with our R-report.
                ResponseStep::ReportAck
            } else if is_maidenhead_grid(p) {
                // A grid → they responded to our CQ; send our report.
                ResponseStep::Report
            } else {
                ResponseStep::Grid
            }
        }
        _ => ResponseStep::Grid,
    }
}

/// Count the unique callsigns that are calling US (directed-at-us decodes) in a
/// decoded-message snapshot — i.e. the number of rows the Callers panel would
/// show. Used to phrase the "restored N callers from Nm ago" status on a
/// band-return. Mirrors the de-dup (AND, PAN-23 round-4, the unresolved-hash
/// placeholder exclusion) in [`App::displayed_callers`], so this count always
/// matches what the Callers panel actually displays once the cached snapshot
/// is restored — otherwise a cached band snapshot containing a directed
/// `"<...>"` decode could report "restored 1 caller" while the Callers panel
/// renders empty (or overcount a mixed list of real callers + placeholders).
fn directed_caller_count(messages: &VecDeque<DecodedMessageView>) -> usize {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for msg in messages.iter() {
        if !msg.is_directed_at_us {
            continue;
        }
        if let Some(call) = msg.call_sign.as_ref() {
            if let Some(identity) = pancetta_core::callsign::resolve_hash_render(call) {
                if !identity.is_empty() {
                    seen.insert(identity.to_uppercase());
                }
            }
        }
    }
    seen.len()
}

/// `true` if `tok` looks like a 4- or 6-character Maidenhead grid.
fn is_maidenhead_grid(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.len() != 4 && b.len() != 6 {
        return false;
    }
    b[0].is_ascii_alphabetic()
        && b[1].is_ascii_alphabetic()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && (b.len() == 4 || (b[4].is_ascii_alphabetic() && b[5].is_ascii_alphabetic()))
}

/// Return the participant callsigns of a THIRD-PARTY exchange in `text`, or an
/// empty vec. A third-party exchange is a 3-token `<to> <from> <payload>`
/// message where the payload is a committed report/RR73/RRR/73 and neither
/// party is `our_call`. Mirrors
/// `pancetta_qso::autonomous::third_party_exchange_callsigns`.
fn third_party_exchange_participants(text: &str, our_call: &str) -> Vec<String> {
    let upper = text.trim().to_uppercase();
    if upper.starts_with("CQ ") || upper == "CQ" {
        return Vec::new();
    }
    let parts: Vec<&str> = upper.split_whitespace().collect();
    if parts.len() != 3 {
        return Vec::new();
    }
    let (to, from, payload) = (parts[0], parts[1], parts[2]);
    if !is_committed_exchange_payload(payload) {
        return Vec::new();
    }
    // PAN-330: party identity is the core compound-aware matcher, so our own
    // portable-form traffic ("EA8/K5ARH DL1ABC -10" while we are K5ARH) is
    // our exchange, not a third party's.
    if pancetta_core::callsign::callsigns_match(to, our_call)
        || pancetta_core::callsign::callsigns_match(from, our_call)
    {
        return Vec::new();
    }
    let looks_like_call =
        |s: &str| s.len() >= 3 && s.chars().any(|c| c.is_ascii_digit()) && s != "73";
    let mut calls = Vec::new();
    if looks_like_call(to) {
        calls.push(to.to_string());
    }
    if looks_like_call(from) {
        calls.push(from.to_string());
    }
    calls
}

/// `true` if `tok` is the payload of a committed exchange (report / RR73 /
/// RRR / 73 / RR). PAN-330: one shared definition —
/// `pancetta_core::ft8_tokens::is_exchange_payload`, the same function
/// `pancetta_qso::autonomous` re-exports.
fn is_committed_exchange_payload(tok: &str) -> bool {
    pancetta_core::ft8_tokens::is_exchange_payload(tok)
}

/// Shared staleness window for rig S-meter readings, used by both
/// `App::s_meter_display` and `App::signal_strength_status_bar` so the two
/// displays (Station panel history / status bar) never disagree about when
/// a reading has gone stale.
const SIGNAL_STRENGTH_STALE_AFTER_SECS: i64 = 10;

/// Format a hamlib STRENGTH reading (dB relative to S9) as a
/// conventional S-meter string: "S0".."S9" below S9, "S9+NN" above.
/// One S-unit = 6 dB. Examples: -54 → "S0", -12 → "S7", 0 → "S9",
/// +20 → "S9+20".
pub fn format_s_meter(db_over_s9: i32) -> String {
    if db_over_s9 >= 0 {
        if db_over_s9 == 0 {
            "S9".to_string()
        } else {
            format!("S9+{}", db_over_s9)
        }
    } else {
        // 6 dB per S-unit below S9; clamp at S0 for very weak readings.
        let s_unit = (9 + db_over_s9.div_euclid(6)).max(0);
        format!("S{}", s_unit)
    }
}

/// Parse an operator-entered frequency in MHz (e.g. "14.085") to Hz. Returns
/// `None` if the input is invalid or rounds to zero Hz.
pub fn parse_mhz_to_hz(s: &str) -> Option<u64> {
    hz_from_mhz(s.trim().parse().ok()?)
}

/// Region-aware TX-outside-band-plan check: `true` when `tx_rf_hz` is outside
/// the ham band ranges implied by `band_plan`. Consumes the previously-unwired
/// `pancetta_config::BandPlanConfig` (see docs/superpowers/specs/2026-07-25-
/// band-plan-region-awareness.md §3.3):
///
/// 1. `edge_warnings == false` suppresses the warning unconditionally.
/// 2. `custom_bands` (keyed by the global table's `Band::Display` name, e.g.
///    `"40m"`) overrides the region table for that band: in-band iff `tx_rf_hz`
///    falls within ANY of the entry's `ranges` (OR semantics).
/// 3. Otherwise resolve `band_plan.region` via `IaruRegion::from_u8` and use
///    `Band::from_frequency_for_region`. An invalid region number (not 1/2/3)
///    falls back to the original global-table behavior
///    (`Band::from_frequency`), matching this function's pre-region-awareness
/// behavior exactly.
///
/// Contract for both callers: the TUI's manual frequency-entry modal
/// treats `true` as grounds for its once-per-session dismissable
/// warning; since PAN-118 the coordinator's TX gate
/// (`tx::tx_band_plan_mute_reason`) also treats `true` as grounds for
/// refusing TX before PTT is asserted, so this boolean is now
/// load-bearing for hard TX safety, not display only.
pub fn tx_rf_out_of_band_plan(tx_rf_hz: u64, band_plan: &pancetta_config::BandPlanConfig) -> bool {
    if !band_plan.edge_warnings {
        return false;
    }
    !band_plan_candidate_ranges(tx_rf_hz, band_plan)
        .iter()
        .any(|&(start, end)| tx_rf_hz >= start && tx_rf_hz <= end)
}

/// PAN-208: interval sibling of [`tx_rf_out_of_band_plan`] for the
/// coordinator's TX gate. `true` unless ONE allowed range holds the whole
/// occupied signal `[low_hz, high_hz]` (inclusive edges, as in the point
/// check). Point membership is OR across a `custom_bands` entry's `ranges`,
/// so checking the two edges separately would let a signal straddle the gap
/// between two ranges. `edge_warnings == false` suppresses it like the point
/// check.
pub fn tx_interval_out_of_band_plan(
    low_hz: u64,
    high_hz: u64,
    band_plan: &pancetta_config::BandPlanConfig,
) -> bool {
    if !band_plan.edge_warnings {
        return false;
    }
    !band_plan_candidate_ranges(low_hz, band_plan)
        .iter()
        .any(|&(start, end)| low_hz >= start && high_hz <= end)
}

/// The allowed `(start, end)` ranges (Hz, inclusive) that govern `freq_hz`
/// under `band_plan`, shared by [`tx_rf_out_of_band_plan`] and
/// [`tx_interval_out_of_band_plan`] so band/region/`custom_bands`
/// resolution has one implementation:
///
/// - the `custom_bands` entry for the global-table band of `freq_hz`, each
///   range clipped to that band's global range (the override only applies
///   to frequencies the global table resolves to the band);
/// - else the region-aware range (global table for an invalid region) that
///   contains `freq_hz`;
/// - else none.
fn band_plan_candidate_ranges(
    freq_hz: u64,
    band_plan: &pancetta_config::BandPlanConfig,
) -> Vec<(u64, u64)> {
    if let Some(band) = pancetta_core::Band::from_frequency(freq_hz) {
        if let Some(custom) = band_plan.custom_bands.get(&band.to_string()) {
            let (band_low, band_high) = band.frequency_range();
            return custom
                .ranges
                .iter()
                .map(|r| (r.start.max(band_low), r.end.min(band_high)))
                .filter(|&(start, end)| start <= end)
                .collect();
        }
    }

    let range = match pancetta_core::IaruRegion::from_u8(band_plan.region) {
        Some(region) => pancetta_core::Band::from_frequency_for_region(freq_hz, region)
            .map(|band| band.frequency_range_for_region(region)),
        None => pancetta_core::Band::from_frequency(freq_hz).map(|band| band.frequency_range()),
    };
    range.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tx_meter_reading_is_live_for_two_seconds() {
        use pancetta_core::tx_meter::{ForwardPower, TxMeterReading};
        let mut app = App::new(Config::default(), None).await.unwrap();
        let now = UtcTimestamp::now();
        assert_eq!(app.tx_meter_live_at(now), None);
        let reading = TxMeterReading {
            forward_power: Some(ForwardPower::Watts(48.0)),
            alc: Some(0.12),
        };
        app.update_tx_meter(reading);
        assert_eq!(app.tx_meter_live_at(UtcTimestamp::now()), Some(reading));
        let at = app.tx_meter_at.unwrap();
        assert_eq!(
            app.tx_meter_live_at(at + SignedDuration::from_secs(TX_METER_LIVE_SECS)),
            Some(reading)
        );
        assert_eq!(
            app.tx_meter_live_at(at + SignedDuration::from_millis(2_001)),
            None
        );
        app.tx_meter_at = Some(UtcTimestamp::now() - SignedDuration::from_secs(3));
        assert_eq!(app.tx_meter_live_at(UtcTimestamp::now()), None);
        // A reading stamped after `now` (clock stepped back) is not live.
        assert_eq!(
            app.tx_meter_live_at(at - SignedDuration::from_secs(3600)),
            None
        );
    }

    #[tokio::test]
    async fn alc_overdrive_alert_stays_until_acknowledged() {
        use pancetta_core::tx_meter::{ForwardPower, TxMeterReading};
        let text = "ALC overdrive: reduce audio drive (ALC above 0.50 while transmitting)";
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.add_coded_error_message(text.to_string(), None);
        for _ in 0..3 {
            app.update_tx_meter(TxMeterReading {
                forward_power: Some(ForwardPower::Watts(48.0)),
                alc: Some(0.2),
            });
        }
        app.tx_meter_at = Some(UtcTimestamp::now() - SignedDuration::from_secs(10));
        assert_eq!(app.tx_meter_live_at(UtcTimestamp::now()), None);
        let unacked: Vec<_> = app.alerts.iter().filter(|a| !a.acknowledged).collect();
        assert_eq!(unacked.len(), 1);
        assert_eq!(unacked[0].text, text);
        assert_eq!(unacked[0].count, 1);
        app.add_coded_error_message(text.to_string(), None);
        assert_eq!(app.alerts.iter().filter(|a| a.text == text).count(), 1);
        assert_eq!(app.alerts.iter().find(|a| a.text == text).unwrap().count, 2);
        assert!(app.acknowledge_readiness() >= 1);
        assert!(app
            .alerts
            .iter()
            .filter(|a| a.text == text)
            .all(|a| a.acknowledged));
    }

    #[tokio::test]
    async fn dx_row_band_is_source_unit_correct() {
        use pancetta_core::Band;
        // PAN-345: each source derives band from its own unit — cluster Hz,
        // cqdx `frequency_hz`, local decode MHz — never from the magnitude.
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.add_dx_spot(
            "JA1CL".into(),
            14_074_000.0,
            Some(Band::Band20m),
            "CW".into(),
            0,
            false,
            false,
            false,
            false,
        );
        app.merge_spot_groups(&[reason_spot("VK3NET", false)]);
        let mut local = fixture_view("K1LOC", -7);
        local.frequency = 14.074;
        app.add_decoded_message(local.clone()).await.unwrap();
        for call in ["JA1CL", "VK3NET", "K1LOC"] {
            assert_eq!(app.dx_stations[call].band, Some(Band::Band20m), "{call}");
        }
        assert_eq!(app.dx_stations["JA1CL"].frequency, 14_074_000.0);
        assert_eq!(app.dx_stations["VK3NET"].frequency, 14.074);
        assert_eq!(app.dx_stations["K1LOC"].frequency, 14.074);

        // An existing row's band follows its frequency when the frequency
        // changes ...
        local.frequency = 7.074;
        app.add_decoded_message(local.clone()).await.unwrap();
        assert_eq!(app.dx_stations["K1LOC"].band, Some(Band::Band40m));
        // ... and a metadata-only cqdx merge keeps the retained frequency's
        // band.
        app.merge_spot_groups(&[reason_spot("K1LOC", false)]);
        assert_eq!(app.dx_stations["K1LOC"].frequency, 7.074);
        assert_eq!(app.dx_stations["K1LOC"].band, Some(Band::Band40m));

        // Outside every band (or unknown), no band.
        local.frequency = 1.0;
        app.add_decoded_message(local).await.unwrap();
        assert_eq!(app.dx_stations["K1LOC"].band, None);
        let mut off_band = reason_spot("ZL1OFF", false);
        off_band.frequency_hz = 1_000_000;
        app.merge_spot_groups(&[off_band]);
        assert_eq!(app.dx_stations["ZL1OFF"].band, None);
        assert_eq!(super::band_from_mhz(f64::NAN), None);
        assert_eq!(super::band_from_mhz(-14.074), None);
        // The shared table's inclusive edges, through the MHz conversion.
        assert_eq!(super::band_from_mhz(14.0), Some(Band::Band20m));
        assert_eq!(super::band_from_mhz(14.35), Some(Band::Band20m));
    }

    fn reason_spot(call: &str, needed: bool) -> crate::tui_runner::CqdxSpotInfo {
        crate::tui_runner::CqdxSpotInfo {
            dx_call: call.into(),
            band: "20m".into(),
            mode: "FT8".into(),
            frequency_hz: 14_074_000,
            grid: Some("PM95".into()),
            rarity_tier: "common".into(),
            reporter_count: 1,
            best_snr: Some(-7),
            confidence: 0.9,
            first_seen: UtcTimestamp::now().as_second(),
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "Japan".into(),
            needed,
            atno: false,
        }
    }

    #[tokio::test]
    async fn local_score_follows_the_latest_decode() {
        let mut app = fixture_app().await;
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(4600);
        app.add_decoded_message(msg.clone()).await.unwrap();
        msg.priority_score = Some(1200);
        msg.worked_before = true;
        msg.priority_factors = Some(
            pancetta_qso::PriorityScorer::new(
                pancetta_qso::priority::PriorityWeights::default(),
                Box::new(pancetta_qso::priority::NullLookup),
            )
            .score_tiered_explained("JA1ABC", None, -7, 14_074_000.0)
            .factors,
        );
        app.add_decoded_message(msg.clone()).await.unwrap();
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.priority_score, 1200);
        let (origin, rank) = row.rank_basis().unwrap();
        assert_eq!(origin, RankOrigin::LocalDecode);
        assert_eq!(rank.factors, msg.priority_factors);
    }

    #[tokio::test]
    async fn network_score_follows_the_latest_spot() {
        let mut app = fixture_app().await;
        app.merge_spot_groups(&[reason_spot("JA1ABC", true)]);
        assert_eq!(app.dx_stations["JA1ABC"].priority_score / 1000, 4);
        app.merge_spot_groups(&[reason_spot("JA1ABC", false)]);
        assert_eq!(app.dx_stations["JA1ABC"].priority_score / 1000, 1);
        let before = app.dx_stations["JA1ABC"].priority_score;
        let mut weak = reason_spot("JA1ABC", false);
        weak.best_snr = Some(-24);
        app.merge_spot_groups(&[weak]);
        let row = &app.dx_stations["JA1ABC"];
        assert!(row.priority_score < before);
        assert_eq!(row.network_rank.unwrap().factors.unwrap().snr_db, -24);
    }

    /// The Why overlay's `network reports` input row for `value`.
    fn network_reports_row(value: &str) -> String {
        format!("  {:<32}  {value:<10} cqdx", "network reports")
    }

    fn merged_network_rank(app: &mut App, spot: &crate::tui_runner::CqdxSpotInfo) -> RankedBy {
        app.merge_spot_groups(std::slice::from_ref(spot));
        app.dx_stations[&spot.dx_call].network_rank.unwrap()
    }

    #[tokio::test]
    async fn network_rank_scores_and_explains_the_spots_reports() {
        // PAN-227: the spot's reporter count and best SNR reach the scorer.
        let mut app = fixture_app().await;
        let mut spot = reason_spot("JA1ABC", false);
        spot.reporter_count = 3;
        spot.best_snr = Some(-12);
        let rank = merged_network_rank(&mut app, &spot);
        let factors = rank.factors.unwrap();
        assert_eq!(factors.network_reports, Some((3, -12)));
        assert_eq!(
            factors.terms.network_bonus, 0.0,
            "under 5 reporters earns no bonus"
        );
        let lines =
            crate::dx_reason::detail_for(&app.dx_stations["JA1ABC"], None, UtcTimestamp::now())
                .lines;
        assert!(
            lines.contains(&network_reports_row("3, best -12 dB")),
            "{lines:#?}"
        );
        assert!(!lines.contains(&network_reports_row("none")), "{lines:#?}");

        // Many strong reporters earn the scorer's bonus.
        spot.best_snr = Some(-10);
        let three_reporters = merged_network_rank(&mut app, &spot).score;
        spot.reporter_count = 6;
        let rank = merged_network_rank(&mut app, &spot);
        let factors = rank.factors.unwrap();
        assert_eq!(factors.network_reports, Some((6, -10)));
        assert_eq!(factors.terms.network_bonus, 0.1);
        assert!(
            rank.score > three_reporters,
            "{} <= {three_reporters}",
            rank.score
        );
        assert_eq!(app.dx_stations["JA1ABC"].priority_score, rank.score);
        let lines =
            crate::dx_reason::detail_for(&app.dx_stations["JA1ABC"], None, UtcTimestamp::now())
                .lines;
        assert!(
            lines.contains(&network_reports_row("6, best -10 dB")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("bonus = +0.100")),
            "{lines:#?}"
        );

        // A single very weak reporter costs the scorer's penalty.
        spot.reporter_count = 1;
        spot.best_snr = Some(-7);
        let strong_single = merged_network_rank(&mut app, &spot).score;
        spot.reporter_count = 2;
        spot.best_snr = Some(-27);
        let weak_pair = merged_network_rank(&mut app, &spot).score;
        spot.reporter_count = 1;
        let rank = merged_network_rank(&mut app, &spot);
        let factors = rank.factors.unwrap();
        assert_eq!(factors.network_reports, Some((1, -27)));
        assert_eq!(factors.terms.network_bonus, -0.1);
        assert!(
            rank.score < strong_single,
            "{} >= {strong_single}",
            rank.score
        );
        assert!(rank.score < weak_pair, "{} >= {weak_pair}", rank.score);
    }

    #[tokio::test]
    async fn stale_network_spot_lowers_its_score_and_shows_the_freshness_used() {
        // PAN-227: a spot last heard 10 minutes ago is not scored as fresh.
        let mut app = fixture_app().await;
        let mut spot = reason_spot("JA1ABC", false);
        let fresh = merged_network_rank(&mut app, &spot).score;
        spot.last_seen = UtcTimestamp::now().as_second() - 600;
        let rank = merged_network_rank(&mut app, &spot);
        let factors = rank.factors.unwrap();
        assert!(factors.terms.freshness < 1.0, "{}", factors.terms.freshness);
        assert!(
            factors.network_age_secs.is_some_and(|age| age >= 600),
            "{:?}",
            factors.network_age_secs
        );
        assert!(rank.score < fresh, "{} >= {fresh}", rank.score);
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.priority_score, rank.score);
        let lines = crate::dx_reason::detail_for(row, None, UtcTimestamp::now()).lines;
        let used = format!("× {:.2} freshness", factors.terms.freshness);
        assert!(lines.iter().any(|l| l.contains(&used)), "{lines:#?}");
        assert!(
            !lines.iter().any(|l| l.contains("× 1.00 freshness")),
            "{lines:#?}"
        );
    }

    #[tokio::test]
    async fn network_spot_without_report_data_keeps_neutral_inputs() {
        // PAN-227: no reports and no age read as today's neutral inputs.
        let mut app = fixture_app().await;
        let mut spot = reason_spot("JA1ABC", false);
        spot.best_snr = None;
        let factors = merged_network_rank(&mut app, &spot).factors.unwrap();
        assert_eq!(
            factors.network_reports, None,
            "a count without an SNR is no report"
        );

        let row = app.dx_stations.get_mut("JA1ABC").unwrap();
        row.reporter_count = None;
        row.best_snr_network = None;
        row.last_seen_network = None;
        row.network_rank = Some(row.score_network_spot(UtcTimestamp::now()));
        row.refresh_priority_score();
        let factors = row.network_rank.unwrap().factors.unwrap();
        assert_eq!(factors.network_reports, None);
        assert_eq!(factors.network_age_secs, None);
        assert_eq!(factors.terms.freshness, 1.0);
        assert_eq!(factors.terms.network_bonus, 0.0);
        let lines = crate::dx_reason::detail_for(row, None, UtcTimestamp::now()).lines;
        assert!(lines.contains(&network_reports_row("none")), "{lines:#?}");
        assert!(
            lines.iter().any(|l| l.contains("× 1.00 freshness")),
            "{lines:#?}"
        );

        row.reporter_count = Some(3);
        let factors = row.score_network_spot(UtcTimestamp::now()).factors.unwrap();
        assert_eq!(
            factors.network_reports, None,
            "a count without an SNR is no report"
        );
    }

    #[tokio::test]
    async fn both_sources_display_the_higher_latest_score() {
        let mut app = fixture_app().await;
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(1500);
        app.add_decoded_message(msg.clone()).await.unwrap();
        let mut spot = reason_spot("JA1ABC", false);
        spot.is_notable = true;
        app.merge_spot_groups(&[spot.clone()]);
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.priority_score, row.network_rank.unwrap().score);
        assert_eq!(row.rank_basis().unwrap().0, RankOrigin::NetworkSpot);
        msg.priority_score = Some(4100);
        app.add_decoded_message(msg).await.unwrap();
        spot.is_notable = false;
        app.merge_spot_groups(&[spot]);
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.priority_score, 4100);
        assert_eq!(row.rank_basis().unwrap().0, RankOrigin::LocalDecode);
    }

    #[tokio::test]
    async fn qso_outcome_refresh_also_lowers_a_winning_network_rank() {
        let mut app = fixture_app().await;
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(1500);
        app.add_decoded_message(msg).await.unwrap();
        let mut spot = reason_spot("JA1ABC", false);
        spot.is_notable = true;
        app.merge_spot_groups(&[spot.clone()]);
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.rank_basis().unwrap().0, RankOrigin::NetworkSpot);
        let before = row.priority_score;
        let spotted_at = row.network_rank.unwrap().at;

        let mut factors = row.network_rank.unwrap().factors.unwrap();
        factors.recent_failure = true;
        app.refresh_local_rank("JA1ABC", 900, factors);
        let row = &app.dx_stations["JA1ABC"];
        let network = row.network_rank.unwrap();
        assert!(network.factors.unwrap().recent_failure);
        assert!(network.score < before, "{} >= {before}", network.score);
        assert_eq!(network.at, spotted_at, "a rescore is not a new spot");
        assert!(row.priority_score < before);

        // The next spot keeps the session's failure history.
        app.merge_spot_groups(&[spot]);
        let network = app.dx_stations["JA1ABC"].network_rank.unwrap();
        assert!(network.factors.unwrap().recent_failure);
    }

    /// Rescore factors as the relay sends them once a QSO with `call` ended.
    fn outcome_factors(app: &App, call: &str, worked: bool, failed: bool) -> PriorityFactors {
        let mut factors = app.dx_stations[call].local_rank.unwrap().factors.unwrap();
        factors.worked_on_band = worked;
        factors.recent_failure = failed;
        factors
    }

    fn null_factors(call: &str) -> PriorityFactors {
        pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(pancetta_qso::priority::NullLookup),
        )
        .score_tiered_explained(call, None, -7, 14_074_000.0)
        .factors
    }

    async fn two_unworked_rows() -> App {
        let mut app = fixture_app().await;
        let mut lead = fixture_view("JA1ABC", -7);
        lead.priority_score = Some(4100);
        lead.priority_factors = Some(null_factors("JA1ABC"));
        app.add_decoded_message(lead).await.unwrap();
        let mut other = fixture_view("K1AAA", -7);
        other.priority_score = Some(1500);
        other.priority_factors = Some(null_factors("K1AAA"));
        app.add_decoded_message(other).await.unwrap();
        let order: Vec<_> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.clone())
            .collect();
        assert_eq!(order, ["JA1ABC", "K1AAA"]);
        app
    }

    /// PAN-228: a completed QSO marks the row worked before the station is
    /// decoded again, so it leaves the unworked-first partition.
    #[tokio::test]
    async fn completed_qso_moves_the_row_out_of_the_unworked_partition() {
        let mut app = two_unworked_rows().await;
        let factors = outcome_factors(&app, "JA1ABC", true, false);
        app.refresh_local_rank("JA1ABC", 4100, factors);
        let order: Vec<_> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| (s.call_sign.clone(), s.worked_before))
            .collect();
        assert_eq!(
            order,
            [("K1AAA".to_owned(), false), ("JA1ABC".to_owned(), true)]
        );
        // The Station card reads the retained decode.
        let decode = app
            .decoded_messages
            .iter()
            .find(|m| m.call_sign.as_deref() == Some("JA1ABC"))
            .unwrap();
        assert!(decode.worked_before);
        let other = app
            .decoded_messages
            .iter()
            .find(|m| m.call_sign.as_deref() == Some("K1AAA"))
            .unwrap();
        assert!(!other.worked_before);
    }

    /// PAN-228: retained decodes match the completed call by the same
    /// hash-render identity the relay's outcome refresh uses (PAN-94), and
    /// never by base call.
    #[tokio::test]
    async fn completed_qso_marks_hash_rendered_decodes_only() {
        let mut app = fixture_app().await;
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(1500);
        msg.priority_factors = Some(null_factors("JA1ABC"));
        app.add_decoded_message(msg).await.unwrap();
        app.decoded_messages.push_back(fixture_view("<JA1ABC>", -7));
        app.decoded_messages.push_back(fixture_view("JA1ABC/P", -7));
        let factors = outcome_factors(&app, "JA1ABC", true, false);
        app.refresh_local_rank("JA1ABC", 1500, factors);
        let worked: Vec<_> = app
            .decoded_messages
            .iter()
            .map(|m| (m.call_sign.clone().unwrap(), m.worked_before))
            .collect();
        assert_eq!(
            worked,
            [
                ("JA1ABC".to_owned(), true),
                ("<JA1ABC>".to_owned(), true),
                ("JA1ABC/P".to_owned(), false),
            ]
        );
    }

    /// PAN-228: a failed QSO is not a worked station.
    #[tokio::test]
    async fn failed_qso_keeps_the_row_in_the_unworked_partition() {
        let mut app = two_unworked_rows().await;
        let factors = outcome_factors(&app, "JA1ABC", false, true);
        app.refresh_local_rank("JA1ABC", 4100, factors);
        let row = &app.dx_stations["JA1ABC"];
        assert!(!row.worked_before);
        assert_eq!(app.displayed_dx_stations()[0].call_sign, "JA1ABC");
        assert!(app.decoded_messages.iter().all(|m| !m.worked_before));
    }

    #[tokio::test]
    async fn equal_scores_prefer_the_local_basis() {
        let mut app = fixture_app().await;
        app.merge_spot_groups(&[reason_spot("JA1ABC", false)]);
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(app.dx_stations["JA1ABC"].priority_score);
        app.add_decoded_message(msg).await.unwrap();
        assert_eq!(
            app.dx_stations["JA1ABC"].rank_basis().unwrap().0,
            RankOrigin::LocalDecode
        );
    }

    #[tokio::test]
    async fn dx_cluster_spot_has_no_rank_and_sentinel_score() {
        let mut app = fixture_app().await;
        app.add_dx_spot(
            "JA1ABC".into(),
            14.074,
            None,
            "FT8".into(),
            -10,
            false,
            false,
            false,
            false,
        );
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.priority_score, 0);
        assert!(row.local_rank.is_none() && row.network_rank.is_none());
    }

    #[tokio::test]
    async fn fallback_scoring_records_factors() {
        let mut app = fixture_app().await;
        let msg = fixture_view("JA1ABC", -7);
        let expected = app.calculate_dx_priority(&msg);
        app.add_decoded_message(msg).await.unwrap();
        let row = &app.dx_stations["JA1ABC"];
        assert_eq!(row.priority_score, expected.score);
        assert!(row.local_rank.unwrap().factors.is_some());
    }

    #[tokio::test]
    async fn precomputed_score_without_factors_is_kept() {
        let mut app = fixture_app().await;
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(723);
        app.add_decoded_message(msg).await.unwrap();
        let rank = app.dx_stations["JA1ABC"].local_rank.unwrap();
        assert_eq!(rank.score, 723);
        assert_eq!(rank.factors, None);
    }

    #[tokio::test]
    async fn pinned_selection_survives_a_score_drop_resort() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;
        let mut msg = fixture_view("JA1ABC", -7);
        msg.priority_score = Some(4600);
        app.add_decoded_message(msg.clone()).await.unwrap();
        let mut other = fixture_view("W1ABC", -7);
        other.priority_score = Some(3000);
        app.add_decoded_message(other).await.unwrap();
        app.dx_hunter_scroll = 0;
        app.repin_dx_hunter();
        msg.priority_score = Some(1200);
        app.add_decoded_message(msg).await.unwrap();
        assert_eq!(app.focused_callsign().as_deref(), Some("JA1ABC"));
        assert_eq!(
            app.displayed_dx_stations()[app.dx_hunter_scroll].call_sign,
            "JA1ABC"
        );
        assert_eq!(app.dx_hunter_scroll, 1);
    }

    #[tokio::test]
    async fn pinned_selection_survives_a_network_drop_resort() {
        let mut app = fixture_app().await;
        app.show_network_spots = true;
        app.active_panel = ActivePanel::DxHunter;
        app.merge_spot_groups(&[reason_spot("JA1ABC", true)]);
        let mut other = fixture_view("W1ABC", -7);
        other.priority_score = Some(3000);
        app.add_decoded_message(other).await.unwrap();
        app.dx_hunter_scroll = 0;
        app.repin_dx_hunter();
        app.merge_spot_groups(&[reason_spot("JA1ABC", false)]);
        assert_eq!(app.focused_callsign().as_deref(), Some("JA1ABC"));
        assert_eq!(app.dx_hunter_scroll, 1);
    }

    /// Monotonic counter giving each test its own `tui_state_path()`
    /// override, so concurrently-running tests never share (and race on)
    /// the same file — mirrors `tui_runner.rs`'s `TEST_STATE_PATH_COUNTER`
    /// (a separate module, so its own private static isn't visible here).
    static TEST_STATE_PATH_COUNTER: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[test]
    fn rarity_tier_to_f64_maps_known_tiers_and_defaults_to_neutral() {
        assert!((rarity_tier_to_f64(Some("legendary")) - 0.98).abs() < f64::EPSILON);
        assert!((rarity_tier_to_f64(Some("very_rare")) - 0.85).abs() < f64::EPSILON);
        assert!((rarity_tier_to_f64(Some("rare")) - 0.65).abs() < f64::EPSILON);
        assert!((rarity_tier_to_f64(Some("uncommon")) - 0.4).abs() < f64::EPSILON);
        assert!((rarity_tier_to_f64(Some("unknown_tier")) - 0.5).abs() < f64::EPSILON);
        assert!((rarity_tier_to_f64(None) - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn dx_station_lookup_adapter_reflects_its_fields_through_the_trait() {
        use pancetta_qso::priority::WorkedStationLookup;
        let adapter = DxStationLookupAdapter {
            needed: true,
            atno: true,
            need_source: pancetta_qso::priority::NeedSource::Cqdx,
            band_needed: false,
            worked_before: true,
            recent_failure: true,
            rarity_tier: Some("rare".to_string()),
            is_notable: true,
            network_reports: Some((3, -12)),
            network_last_seen: Some(1_800_000_000),
        };
        assert!(adapter.is_needed_dxcc("JA1ABC"));
        assert!(adapter.is_atno("JA1ABC"));
        assert!(!adapter.is_dxcc_needed_on_band("JA1ABC", 14_074_000.0));
        assert!(adapter.is_duplicate("JA1ABC", 14_074_000.0));
        assert!(adapter.is_recent_failure("JA1ABC"));
        assert!(adapter.is_notable("JA1ABC"));
        assert!((adapter.rarity("JA1ABC") - 0.65).abs() < f64::EPSILON);
        assert!(!adapter.is_needed_grid("PM95"));
        assert_eq!(adapter.network_snr("JA1ABC"), Some((3, -12)));
        assert_eq!(adapter.network_last_seen("JA1ABC"), Some(1_800_000_000));
    }

    #[tokio::test]
    async fn calculate_dx_priority_fallback_uses_tiered_scorer_when_no_precomputed_score() {
        let app = App::new(Config::default(), None).await.unwrap();
        let message = DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14.074,
            mode: "FT8".to_string(),
            snr: -10,
            delta_time: 0.0,
            delta_freq: 0.0,
            call_sign: Some("JA1ABC".to_string()),
            grid_square: Some("PM95".to_string()),
            message: "CQ JA1ABC PM95".to_string(),
            distance: None,
            bearing: None,
            slot_parity: None,
            is_directed_at_us: false,
            worked_before: false,
            needed: true,
            atno: true,
            band_needed: false,
            priority_score: None,
            priority_factors: None,
            is_own_tx: false,
            external: false,
        };
        let score = app.calculate_dx_priority(&message).score;
        // ATNO + needed -> PriorityTier::Atno -> display range 5000-5999
        // (PAN-54 shifted every band +1000 to make room for the Suspect tier).
        // The old coarse dx_priority_score function would have scored this
        // input (atno=true, distance=None, snr=-10, non-rare-prefix call)
        // at only 1014 (1000 ATNO + 0 rarity + 0 distance + 14 SNR
        // tiebreak), so `>= 5000` alone already distinguishes new from old
        // behavior; `< 6000` further pins it to the Atno band specifically.
        assert!(score >= 5000, "expected ATNO tier range, got {score}");
        assert!(score < 6000, "expected ATNO tier range, got {score}");
    }

    #[test]
    fn freq_modal_default_is_hidden_rxdial() {
        let m = super::FreqModalState::default();
        assert!(!m.visible);
        assert_eq!(m.field, super::FreqModalField::RxDial);
        assert!(m.rx_buffer.is_empty() && m.tx_buffer.is_empty());
    }

    /// `home_tui_state_path()` — what production builds' `tui_state_path()`
    /// resolves to — must be exactly `~/.pancetta/tui_state.json`. This is a
    /// computation-only check (it never reads/writes the file itself), so
    /// it's safe to run without touching the operator's real state file.
    #[test]
    fn home_tui_state_path_is_real_home_pancetta_path() {
        let expected = dirs::home_dir().map(|h| h.join(".pancetta").join("tui_state.json"));
        assert_eq!(App::home_tui_state_path(), expected);
    }

    /// PAN-194: with no override, test builds resolve no state file, so `App::new`
    /// seeds the defaults whatever the developer saved in ~/.pancetta/tui_state.json.
    #[tokio::test]
    async fn tui_state_path_without_override_is_none_and_app_seeds_defaults() {
        TEST_TUI_STATE_PATH_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
        TEST_SESSION_STATE_PATH_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
        assert_eq!(App::tui_state_path(), None);
        assert_eq!(App::session_state_path(), None);
        let app = fixture_app().await;
        assert_eq!(app.decode_effort, "AUTO");
        assert_eq!(
            app.tx_freq_mode,
            pancetta_core::TxFreqMode::Hold,
            "no session file anywhere: the TUI seeds the compiled-in defaults"
        );
        assert_eq!(app.active_view, crate::view::ActiveView::Operate);
    }

    /// PAN-270: `tui_state.json` shrinks to `{"active_view":"..."}` — the
    /// cosmetic `decode_effort` field is retired (the coordinator-owned
    /// `session_state.json` is the single source of truth) — and
    /// `set_decode_effort` updates the label + status but writes NOTHING to
    /// disk.
    #[tokio::test]
    async fn persist_tui_state_writes_only_active_view_and_set_decode_effort_writes_nothing() {
        // A fresh tempdir (not a /tmp counter name, which a previous test
        // process may have left behind) so the non-existence asserts below
        // are hermetic across repeated runs.
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("tui_state.json");
        App::set_test_tui_state_path(state_path.clone());

        let mut app = fixture_app().await;
        app.active_view = crate::view::ActiveView::Hunt;
        app.set_decode_effort("DEEP".to_string(), 1000);
        assert_eq!(app.decode_effort, "DEEP");
        // set_decode_effort must not have written the file: nothing exists
        // until a view change (persist_tui_state) runs.
        assert!(
            !state_path.exists(),
            "set_decode_effort must not persist anything"
        );

        // cycle_view persists — ONLY the active view.
        app.cycle_view(true);
        let text = std::fs::read_to_string(&state_path).unwrap();
        assert_eq!(text, r#"{"active_view":"Run"}"#);
        assert!(
            !text.contains("decode_effort"),
            "the retired cosmetic decode_effort field must never come back"
        );
        // The in-memory label the coordinator echoed still stands.
        assert_eq!(app.decode_effort, "DEEP");
    }

    /// PAN-270, ticket scenario 1 ("no flash of HOLD"): with a session file
    /// saying {AUTO, MAX}, `App::new` seeds `tx_freq_mode = Auto` and the
    /// "MAX" effort label from frame 1.
    #[tokio::test]
    async fn app_new_seeds_first_frame_labels_from_the_session_file() {
        let n = TEST_STATE_PATH_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let session_path =
            std::env::temp_dir().join(format!("pancetta_apprs_test_session_{n}.json"));
        std::fs::write(
            &session_path,
            r#"{"tx_freq_mode":"AUTO","decode_effort":"MAX","decode_effort_config_at_save":"AUTO"}"#,
        )
        .unwrap();
        App::set_test_session_state_path(session_path);

        let app = fixture_app().await;
        assert_eq!(app.tx_freq_mode, pancetta_core::TxFreqMode::Auto);
        assert_eq!(app.decode_effort, "MAX");
    }

    /// PAN-270, ticket scenario 5 (console side): a corrupt or unknown
    /// session file falls back to the defaults silently — no panic, the
    /// coordinator owns the warning.
    #[tokio::test]
    async fn app_new_with_a_corrupt_session_file_seeds_defaults_silently() {
        let n = TEST_STATE_PATH_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let session_path =
            std::env::temp_dir().join(format!("pancetta_apprs_test_session_bad_{n}.json"));
        std::fs::write(&session_path, "{not json").unwrap();
        App::set_test_session_state_path(session_path);

        let app = fixture_app().await;
        assert_eq!(app.tx_freq_mode, pancetta_core::TxFreqMode::Hold);
        assert_eq!(app.decode_effort, "AUTO");
    }

    /// PAN-270 hermeticity: `home_session_state_path()` — what production
    /// builds' `session_state_path()` resolves to — is exactly
    /// `~/.pancetta/session_state.json` (computation-only, like the
    /// tui_state twin above).
    #[test]
    fn home_session_state_path_is_real_home_pancetta_path() {
        let expected = dirs::home_dir().map(|h| h.join(".pancetta").join("session_state.json"));
        assert_eq!(App::home_session_state_path(), expected);
    }

    pub(super) fn fixture_view(call: &str, snr: i32) -> DecodedMessageView {
        DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14_074_000.0,
            mode: "FT8".to_string(),
            snr,
            delta_time: 0.0,
            delta_freq: 1500.0,
            call_sign: Some(call.to_string()),
            grid_square: None,
            message: format!("CQ {} FN42", call),
            distance: None,
            bearing: None,
            slot_parity: None,
            is_directed_at_us: false,
            worked_before: false,
            needed: false,
            atno: false,
            band_needed: false,
            priority_score: None,
            priority_factors: None,
            is_own_tx: false,
            external: false,
        }
    }

    #[tokio::test]
    async fn decoded_message_does_not_overwrite_status_message() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.set_local_status(
            "Applying rig config…".to_string(),
            pancetta_core::DiagnosticLevel::Info,
        );
        for i in 0..30 {
            app.add_decoded_message(fixture_view(&format!("K{i}ABC"), -10))
                .await
                .unwrap();
        }
        assert_eq!(app.status_message(), "Applying rig config…");
    }

    #[tokio::test]
    async fn error_message_becomes_sticky_alert_that_survives_decodes() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.add_error_message("Rig connect failed (connection refused)".to_string());
        for i in 0..50 {
            app.add_decoded_message(fixture_view(&format!("K{i}ABC"), -10))
                .await
                .unwrap();
        }
        assert_eq!(app.alerts.len(), 1);
        assert_eq!(
            app.alerts[0].text,
            "Rig connect failed (connection refused)"
        );
        assert!(!app.alerts[0].acknowledged);
        assert!(app.status_message().starts_with("Error: "));
    }

    pub(super) fn fixture_view_directed(call: &str, snr: i32) -> DecodedMessageView {
        let mut v = fixture_view(call, snr);
        v.is_directed_at_us = true;
        v.message = format!("K5ARH {} -10", call);
        v
    }

    /// Band Activity fixture builder: `directed = false` produces a plain
    /// "CQ <call> ..." decode (via `fixture_view`); `directed = true`
    /// produces a directed-at-us decode (via `fixture_view_directed`).
    fn ba_fixture(call: &str, directed: bool) -> DecodedMessageView {
        if directed {
            fixture_view_directed(call, -10)
        } else {
            fixture_view(call, -10)
        }
    }

    pub(super) async fn fixture_app() -> App {
        App::new(Config::default(), None)
            .await
            .expect("default Config should construct App")
    }

    struct MutableNeed(std::sync::atomic::AtomicBool);

    impl crate::dx_need::DxNeedLookup for MutableNeed {
        fn lookup_need(
            &self,
            _call: &str,
            _: Option<&'static str>,
            grid: Option<&str>,
            state: Option<&str>,
            hz: f64,
            _mode: Option<&str>,
        ) -> crate::dx_need::DxNeedStatus {
            let worked = self.0.load(std::sync::atomic::Ordering::Relaxed);
            crate::dx_need::DxNeedStatus {
                grid_needed: grid.map(|_| !worked || hz != 14_074_000.0),
                state: state.map(str::to_string),
                state_needed: state.map(|_| !worked),
                ..Default::default()
            }
        }
    }

    #[tokio::test]
    async fn dx_need_refresh_looks_up_only_display_eligible_rows() {
        #[derive(Default)]
        struct CountingNeed(std::sync::Mutex<Vec<String>>);
        impl crate::dx_need::DxNeedLookup for CountingNeed {
            fn lookup_need(
                &self,
                call: &str,
                _: Option<&'static str>,
                _: Option<&str>,
                _: Option<&str>,
                _: f64,
                _mode: Option<&str>,
            ) -> crate::dx_need::DxNeedStatus {
                self.0.lock().unwrap().push(call.to_string());
                crate::dx_need::DxNeedStatus::default()
            }
        }

        let mut app = fixture_app().await;
        let provider = CountingNeed::default();
        let old = UtcTimestamp::now() - SignedDuration::from_secs(App::DX_HUNTER_STALE_SECS + 5);
        for i in 0..1000 {
            let call = format!("W{i}OLD");
            let mut row = dx_fixture(&call, 50, 10, 14.074, false);
            row.last_seen = old;
            app.dx_stations.insert(call, row);
        }
        app.station_info.call_sign = " W5SELF ".into();
        for call in ["w5self", "W5ABC"] {
            app.dx_stations
                .insert(call.into(), dx_fixture(call, 50, 10, 14.074, false));
        }
        app.refresh_dx_need(Some(&provider));
        assert_eq!(*provider.0.lock().unwrap(), vec!["W5ABC"]);
        assert!(app.dx_need_for("W5ABC").is_some());
        assert_eq!(app.dx_need.len(), 1);
        assert_eq!(app.dx_stations.len(), 1002, "retain the backing history");

        // An expired row loses its derived status; a newly heard row gains it.
        provider.0.lock().unwrap().clear();
        app.dx_stations.get_mut("W5ABC").unwrap().last_seen = old;
        app.dx_stations.get_mut("W0OLD").unwrap().last_seen = UtcTimestamp::now();
        app.refresh_dx_need(Some(&provider));
        assert_eq!(*provider.0.lock().unwrap(), vec!["W0OLD"]);
        assert!(app.dx_need_for("W5ABC").is_none());
        assert!(app.dx_need_for("W0OLD").is_some());
        assert_eq!(app.dx_need.len(), 1);
    }

    /// PAN-284 scenario 3: the need refresh hands each row's carried entity to
    /// the provider, so no frame resolves an entity.
    #[tokio::test]
    async fn dx_need_refresh_passes_each_rows_carried_entity() {
        #[derive(Default)]
        struct Recording(std::sync::Mutex<Vec<(String, Option<&'static str>)>>);
        impl crate::dx_need::DxNeedLookup for Recording {
            fn lookup_need(
                &self,
                call: &str,
                entity: Option<&'static str>,
                _: Option<&str>,
                _: Option<&str>,
                _: f64,
                _mode: Option<&str>,
            ) -> crate::dx_need::DxNeedStatus {
                self.0.lock().unwrap().push((call.to_string(), entity));
                Default::default()
            }
        }
        let mut app = fixture_app().await;
        for i in 0..150 {
            let call = format!("W{i}ABC");
            let mut row = dx_fixture(&call, 50, 10, 14.074, false);
            row.offline_entity = Some("Sentinel");
            app.dx_stations.insert(call, row);
        }
        let provider = Recording::default();
        app.refresh_dx_need(Some(&provider));
        let seen = provider.0.lock().unwrap();
        assert_eq!(seen.len(), 150);
        assert!(seen.iter().all(|(_, e)| *e == Some("Sentinel")));
    }

    /// PAN-347: only a row with a local decode hands its mode to the
    /// provider; cluster and cqdx spot rows carry no reliable mode.
    #[tokio::test]
    async fn refresh_dx_need_passes_mode_only_for_locally_decoded_rows() {
        #[derive(Default)]
        struct Recording(std::sync::Mutex<Vec<(String, Option<String>)>>);
        impl crate::dx_need::DxNeedLookup for Recording {
            fn lookup_need(
                &self,
                call: &str,
                _: Option<&'static str>,
                _: Option<&str>,
                _: Option<&str>,
                _: f64,
                mode: Option<&str>,
            ) -> crate::dx_need::DxNeedStatus {
                self.0
                    .lock()
                    .unwrap()
                    .push((call.to_string(), mode.map(str::to_string)));
                Default::default()
            }
        }
        let mut app = fixture_app().await;
        let mut view = fixture_view("DL1XYZ", -12);
        view.mode = "FT4".into();
        app.add_decoded_message(view).await.unwrap();
        app.add_dx_spot(
            "JA1XYZ".into(),
            14.074,
            None,
            "FT8".into(),
            -10,
            false,
            false,
            false,
            false,
        );
        app.merge_spot_groups(&[reason_spot("VK3ABC", false)]);
        let provider = Recording::default();
        app.refresh_dx_need(Some(&provider));
        let seen: HashMap<String, Option<String>> =
            provider.0.lock().unwrap().iter().cloned().collect();
        assert_eq!(seen.get("DL1XYZ"), Some(&Some("FT4".to_string())));
        assert_eq!(seen.get("JA1XYZ"), Some(&None));
        assert_eq!(seen.get("VK3ABC"), Some(&None));
    }

    /// PAN-284: every row-creation path resolves the offline entity once.
    #[tokio::test]
    async fn dx_rows_resolve_their_offline_entity_at_creation() {
        let mut app = fixture_app().await;
        // Local decode: new row resolves; a later decode updates in place.
        app.add_decoded_message(fixture_view("JA1XYZ", -10))
            .await
            .unwrap();
        let row = &app.dx_stations["JA1XYZ"];
        assert_eq!(row.offline_entity, Some("Japan"));
        assert_eq!(row.entity_name, None);
        app.dx_stations.get_mut("JA1XYZ").unwrap().offline_entity = Some("Sentinel");
        app.add_decoded_message(fixture_view("JA1XYZ", -8))
            .await
            .unwrap();
        assert_eq!(
            app.dx_stations["JA1XYZ"].offline_entity,
            Some("Sentinel"),
            "an update must not resolve again"
        );
        assert_eq!(app.dx_stations["JA1XYZ"].snr, -8);

        // DX-cluster spot: stored under the plain call, resolved.
        app.add_dx_spot(
            "<W5ABC>".into(),
            14.074,
            None,
            "FT8".into(),
            -10,
            false,
            false,
            false,
            false,
        );
        assert_eq!(
            app.dx_stations["W5ABC"].offline_entity,
            Some("United States")
        );

        // cqdx spot group: offline entity resolved; cqdx's name still displays.
        let mut spot = reason_spot("VK3ABC", false);
        spot.entity_name = "Australia (cqdx)".into();
        app.merge_spot_groups(&[spot]);
        let row = &app.dx_stations["VK3ABC"];
        assert_eq!(row.offline_entity, Some("Australia"));
        assert_eq!(row.display_entity(), Some("Australia (cqdx)"));

        // Unknown prefix: nothing to carry.
        app.add_decoded_message(fixture_view("QZ9ZZ", -10))
            .await
            .unwrap();
        assert_eq!(app.dx_stations["QZ9ZZ"].offline_entity, None);
        assert_eq!(app.dx_stations["QZ9ZZ"].display_entity(), None);
    }

    #[tokio::test]
    async fn dx_need_refresh_updates_existing_rows_and_drops_removed_keys() {
        let mut app = fixture_app().await;
        app.station_info.operating_frequency = 14.074;
        let provider = MutableNeed(std::sync::atomic::AtomicBool::new(false));
        for call in ["w5abc", "<W1XYZ>"] {
            let mut view = fixture_view(call, -10);
            view.grid_square = Some("em34ab".into());
            app.add_decoded_message(view).await.unwrap();
            app.set_station_state(call, "AR");
        }
        app.refresh_dx_need(Some(&provider));
        for call in ["w5abc", "<W1XYZ>"] {
            let status = app.dx_need_for(call).unwrap();
            assert_eq!(status.grid_needed, Some(true));
            assert_eq!(status.state_needed, Some(true));
        }
        provider.0.store(true, std::sync::atomic::Ordering::Relaxed);
        app.refresh_dx_need(Some(&provider));
        for call in ["w5abc", "<W1XYZ>"] {
            let status = app.dx_need_for(call).unwrap();
            assert_eq!(status.grid_needed, Some(false));
            assert_eq!(status.state_needed, Some(false));
        }
        app.dx_stations.remove("w5abc");
        app.refresh_dx_need(Some(&provider));
        assert!(app.dx_need_for("w5abc").is_none());
        app.refresh_dx_need(None);
        assert!(app.dx_need_for("<W1XYZ>").is_none());
        assert_eq!(app.station_state_for("<W1XYZ>"), Some("AR"));
    }

    #[tokio::test]
    async fn dx_need_uses_retained_grids_for_all_sources_and_current_band() {
        let mut app = fixture_app().await;
        app.station_info.operating_frequency = 14.074;
        let provider = MutableNeed(std::sync::atomic::AtomicBool::new(true));
        app.add_dx_spot(
            "W5ABC".into(),
            7.074,
            None,
            "FT8".into(),
            -10,
            false,
            false,
            false,
            false,
        );
        app.refresh_dx_need(Some(&provider));
        assert_eq!(app.dx_need_for("W5ABC").unwrap().grid_needed, None);
        let mut view = fixture_view("W5ABC", -10);
        view.grid_square = Some("EM34".into());
        app.add_decoded_message(view).await.unwrap();
        app.add_decoded_message(fixture_view("W5ABC", -8))
            .await
            .unwrap();
        app.merge_spot_groups(&[crate::tui_runner::CqdxSpotInfo {
            dx_call: "W1XYZ".into(),
            band: "40m".into(),
            mode: "FT8".into(),
            frequency_hz: 7_074_000,
            grid: Some("EM34".into()),
            rarity_tier: "common".into(),
            reporter_count: 2,
            best_snr: Some(-10),
            confidence: 0.9,
            first_seen: UtcTimestamp::now().as_second(),
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "United States".into(),
            needed: false,
            atno: false,
        }]);
        for call in ["W5ABC", "W1XYZ"] {
            app.set_station_state(call, "AR");
        }
        app.refresh_dx_need(Some(&provider));
        for call in ["W5ABC", "W1XYZ"] {
            assert_eq!(app.dx_stations[call].grid_square.as_deref(), Some("EM34"));
            assert_eq!(
                app.dx_need_for(call).unwrap().grid_needed,
                Some(false),
                "current 20m even for an off-band row"
            );
        }
        app.station_info.operating_frequency = 7.074;
        app.refresh_dx_need(Some(&provider));
        assert_eq!(app.dx_need_for("W1XYZ").unwrap().grid_needed, Some(true));
        assert_eq!(app.dx_need_for("W1XYZ").unwrap().state_needed, Some(false));
        app.station_info.operating_frequency = 14.074;
        app.band_up();
        app.refresh_dx_need(Some(&provider));
        assert!(app.dx_need_for("W1XYZ").is_none());
        app.band_down();
        app.refresh_dx_need(Some(&provider));
        assert_eq!(app.dx_need_for("W1XYZ").unwrap().grid_needed, Some(false));
        assert_eq!(app.dx_need_for("W1XYZ").unwrap().state_needed, Some(false));
    }

    // --- PAN-85: per-callsign US state store ---

    #[tokio::test]
    async fn station_state_is_stored_uppercase_and_survives_lookup() {
        let mut app = fixture_app().await;
        app.set_station_state("w5abc", "AR");
        assert_eq!(app.station_state_for("W5ABC"), Some("AR"));
        assert_eq!(app.station_state_for("w5abc"), Some("AR"));
        assert_eq!(app.station_state_for("W1XYZ"), None);
    }

    #[tokio::test]
    async fn pan319_cleanup_boundary_and_selection() {
        let mut app = fixture_app().await;
        let now = UtcTimestamp::now();
        for (call, age) in [
            ("W5ABC", SignedDuration::from_hours(24)),
            (
                "W6ABC",
                SignedDuration::from_hours(24) - SignedDuration::from_nanos(1),
            ),
            ("W7ABC", SignedDuration::ZERO),
        ] {
            app.add_decoded_message(fixture_view(call, -10))
                .await
                .unwrap();
            app.dx_stations.get_mut(call).unwrap().last_seen = now - age;
            app.set_station_state(call, "AR");
        }
        app.dx_hunter_scroll = 40;
        app.cleanup_old_data_at(now);
        assert!(!app.dx_stations.contains_key("W5ABC"));
        assert!(app.dx_stations.contains_key("W6ABC"));
        assert_eq!(app.station_state_for("W5ABC"), None);
        assert_eq!(app.station_state_for("W6ABC"), Some("AR"));
        assert_eq!(app.dx_hunter_scroll, 0);
        assert_eq!(app.dx_hunter_pinned_call.as_deref(), Some("W7ABC"));
    }

    #[tokio::test]
    async fn pan319_cleanup_preserves_band_activity_call_target() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        let now = UtcTimestamp::now();
        let mut expired = fixture_view_directed("K1OLD", -10);
        expired.timestamp = now - SignedDuration::from_hours(25);
        app.add_decoded_message(expired).await.unwrap();
        app.add_decoded_message(fixture_view("K2AAA", -8))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("K3BBB", -6))
            .await
            .unwrap();
        // Directed messages sort first: [K1OLD, K3BBB, K2AAA].
        app.band_activity_scroll = 1;
        app.pin_band_activity_selection();
        assert_eq!(app.get_selected_station().unwrap().0, "K3BBB");

        app.cleanup_old_data_at(now);

        assert_eq!(app.decoded_messages.len(), 2);
        assert_eq!(app.band_activity_scroll, 0);
        assert_eq!(app.band_activity_pinned_call.as_deref(), Some("K3BBB"));
        assert_eq!(app.get_selected_station().unwrap().0, "K3BBB");

        // When the selected call also expires, adopt the surviving row.
        app.band_activity_scroll = 1;
        app.pin_band_activity_selection();
        app.decoded_messages.front_mut().unwrap().timestamp = now - SignedDuration::from_hours(25);
        app.cleanup_old_data_at(now);
        assert_eq!(app.band_activity_pinned_call.as_deref(), Some("K3BBB"));
        assert_eq!(app.get_selected_station().unwrap().0, "K3BBB");

        app.cleanup_old_data_at(now + SignedDuration::from_hours(25));
        assert_eq!(app.band_activity_scroll, 0);
        assert!(app.band_activity_pinned_call.is_none());
        assert!(app.get_selected_station().is_none());
    }

    #[tokio::test]
    async fn pan319_resized_dx_click_targets_visible_station() {
        let mut app = fixture_app().await;
        app.active_view = crate::view::ActiveView::Hunt;
        app.active_panel = ActivePanel::DxHunter;
        for i in 0..60 {
            app.add_decoded_message(fixture_view(&format!("W{i}ABC"), -10))
                .await
                .unwrap();
        }
        app.dx_hunter_scroll = 40;
        app.clamp_dx_hunter_selection();
        app.handle_resize(132, 24).await.unwrap();
        let focused = app.get_selected_station().unwrap().0;
        app.qrz_stations.insert(
            focused,
            QrzStationInfo {
                name: Some("Test Operator".into()),
                qth: None,
                country: None,
                state: None,
                grid: None,
            },
        );
        for (zoomed, height, contest) in [(false, 24, false), (true, 24, false), (false, 48, true)]
        {
            app.handle_resize(132, height).await.unwrap();
            app.contest_score =
                contest.then(|| pancetta_qso::contest::ledger::ContestScoreUpdate {
                    generation: 1,
                    instance_id: "test".into(),
                    rules_id: "test".into(),
                    display_name: "Test".into(),
                    outside_period: false,
                    state: pancetta_qso::contest::ledger::ContestScoreState::Loading,
                });
            app.zoomed = zoomed;
            let content = crate::contest_score::content(
                crate::ui::content_area(Rect::new(0, 0, 132, height)),
                app.contest_score.as_ref(),
            );
            let rect = crate::ui::view_rects(
                app.active_view,
                app.zoomed,
                app.active_panel,
                content,
                crate::ui::station_card::focused_qrz_info(&app).is_some(),
            )
            .into_iter()
            .find(|(p, _)| *p == ActivePanel::DxHunter)
            .unwrap()
            .1;
            let start = crate::ui::dx_hunter::viewport(rect, app.dx_hunter_scroll, true, 60).start;
            let expected = app.displayed_dx_stations()[start].call_sign.clone();
            app.handle_left_click(rect.x + 2, rect.y + 2);
            assert_eq!(app.get_selected_station().unwrap().0, expected);
            assert_eq!(
                app.dx_hunter_pinned_call.as_deref(),
                Some(expected.as_str())
            );
        }
    }

    #[tokio::test]
    async fn cleanup_drops_states_for_expired_stations() {
        let mut app = fixture_app().await;
        app.set_station_state("W5ABC", "AR");
        // No DxStation for W5ABC -> the state entry is not retained.
        app.cleanup_old_data();
        assert_eq!(app.station_state_for("W5ABC"), None);
    }

    /// The other half of the retain: a state whose station is still live must
    /// SURVIVE the sweep — including when `dx_stations` holds the callsign in
    /// a different case than the UPPERCASE `dx_states` key.
    #[tokio::test]
    async fn cleanup_retains_states_for_live_stations() {
        let mut app = fixture_app().await;
        app.set_station_state("w5abc", "AR");
        app.add_decoded_message(fixture_view("w5abc", -10))
            .await
            .unwrap();
        assert!(
            app.dx_stations.contains_key("w5abc"),
            "fixture must key dx_stations exactly as received"
        );

        app.cleanup_old_data();

        assert_eq!(app.station_state_for("W5ABC"), Some("AR"));
    }

    /// PAN-85 / F2: a DX Hunter row spotted hash-rendered (`"<W5ABC>"`) must
    /// read the state stored for the plain callsign, and vice versa —
    /// otherwise the Entity column silently drops the suffix for exactly the
    /// decodes `entity_for_callsign` already resolves.
    #[tokio::test]
    async fn station_state_resolves_hash_render_both_directions() {
        let mut app = fixture_app().await;
        app.set_station_state("W5ABC", "AR");
        assert_eq!(app.station_state_for("<W5ABC>"), Some("AR"));

        app.set_station_state("<W1XYZ>", "MA");
        assert_eq!(app.station_state_for("W1XYZ"), Some("MA"));
        assert_eq!(app.station_state_for("<W1XYZ>"), Some("MA"));

        // The unresolved hash-miss placeholder identifies no station.
        app.set_station_state("<...>", "AR");
        assert_eq!(app.station_state_for("<...>"), None);
    }

    /// The cleanup retain must use the same normalization, or a live
    /// hash-rendered station would have its state pruned out from under it.
    #[tokio::test]
    async fn cleanup_retains_states_for_live_hash_rendered_stations() {
        let mut app = fixture_app().await;
        app.set_station_state("<W5ABC>", "AR");
        app.add_decoded_message(fixture_view("<W5ABC>", -10))
            .await
            .unwrap();

        app.cleanup_old_data();

        assert_eq!(app.station_state_for("<W5ABC>"), Some("AR"));
    }

    /// Regression: highlighting a CQ at scroll>0, then a new decode arrives
    /// via add_decoded_message, must not silently change which logical
    /// message the operator's selector points at. Without the
    /// scroll-bump-on-insert in add_decoded_message, Space-press would
    /// call the wrong station every time a new slot's decodes landed.
    #[tokio::test]
    async fn add_decoded_message_preserves_highlight_on_arrival() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;

        app.add_decoded_message(fixture_view("OLDONE", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("MIDONE", -5))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("NEWONE", 0))
            .await
            .unwrap();

        // Reverse-order display: NEWONE (row 0), MIDONE (row 1), OLDONE (row 2).
        // Operator scrolls down twice to highlight OLDONE.
        app.band_activity_scroll = 2;
        let pre = app.get_selected_station().expect("OLDONE selectable");
        assert_eq!(pre.0, "OLDONE");

        // New decode lands a slot later.
        app.add_decoded_message(fixture_view("FRESH1", 3))
            .await
            .unwrap();

        // Highlight must STILL point at OLDONE — not at whatever happens
        // to be at row 2 after the prepend.
        let post = app.get_selected_station().expect("OLDONE still selectable");
        assert_eq!(
            post.0, "OLDONE",
            "highlight slid off-target after new decode arrived"
        );
    }

    /// When the operator has NOT scrolled (scroll == 0, tracking newest),
    /// add_decoded_message keeps them on row 0 — they want to see the
    /// freshest decode. Don't bump in this case.
    #[tokio::test]
    async fn add_decoded_message_keeps_tracking_newest_when_unscrolled() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;

        app.add_decoded_message(fixture_view("FIRST", -10))
            .await
            .unwrap();
        let pre = app.get_selected_station().expect("FIRST selectable");
        assert_eq!(pre.0, "FIRST");

        app.add_decoded_message(fixture_view("SECOND", -5))
            .await
            .unwrap();

        let post = app.get_selected_station().expect("SECOND selectable");
        assert_eq!(post.0, "SECOND");
        assert_eq!(app.band_activity_scroll, 0);
    }

    /// Directed-at-us decodes pin to the top of the displayed list,
    /// regardless of when they arrived relative to non-directed decodes.
    /// `get_selected_station` walks the same ordering, so scroll=0 lands
    /// on the directed message.
    #[tokio::test]
    async fn directed_decodes_pin_to_top_of_display() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;

        // Three plain decodes arrive first.
        app.add_decoded_message(fixture_view("PLAIN1", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("PLAIN2", -8))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("PLAIN3", -6))
            .await
            .unwrap();

        // Then a directed one arrives.
        app.add_decoded_message(fixture_view_directed("CALLER1", -4))
            .await
            .unwrap();

        // Display order: CALLER1 (directed, pinned top), then PLAIN3, PLAIN2,
        // PLAIN1 in newest-first.
        let displayed: Vec<&str> = app
            .displayed_messages()
            .iter()
            .filter_map(|m| m.call_sign.as_deref())
            .collect();
        assert_eq!(displayed, vec!["CALLER1", "PLAIN3", "PLAIN2", "PLAIN1"]);

        // band_activity_scroll was bumped from 0 → 1 by the prepend (CALLER1
        // is the new "row 0", so the previous track-newest position now
        // points one down). Move scroll back to 0 to highlight CALLER1.
        app.band_activity_scroll = 0;
        let selected = app.get_selected_station().expect("CALLER1 selectable");
        assert_eq!(selected.0, "CALLER1");
    }

    /// Hunt view narrows Band Activity to CQs-only among non-directed rows;
    /// directed-at-us rows are always kept regardless of view. This is the
    /// filter that drives the cursor, the renderer, and Space in Hunt view —
    /// it must live inside `displayed_messages()` so all three agree.
    #[tokio::test]
    async fn hunt_view_filters_band_activity_to_cqs_and_directed() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.add_decoded_message(ba_fixture("K1AAA", false))
            .await
            .unwrap(); // "CQ K1AAA EM12"
        let mut non_cq = ba_fixture("K2BBB", false);
        non_cq.message = "K9ZZZ K2BBB -10".into();
        app.add_decoded_message(non_cq).await.unwrap();
        let mut directed = ba_fixture("K3CCC", true);
        directed.message = "K5ARH K3CCC RR73".into();
        app.add_decoded_message(directed).await.unwrap();

        app.active_view = crate::view::ActiveView::Hunt;
        let shown: Vec<_> = app
            .displayed_messages()
            .iter()
            .filter_map(|m| m.call_sign.clone())
            .collect();
        assert!(shown.contains(&"K1AAA".to_string()), "CQ kept");
        assert!(
            shown.contains(&"K3CCC".to_string()),
            "directed-at-us always kept"
        );
        assert!(
            !shown.contains(&"K2BBB".to_string()),
            "third-party exchange filtered"
        );
    }

    /// Tab/Shift+Tab must never land on a panel the current view doesn't
    /// render — each view's `tab_order()` should exactly match what
    /// `ui::view_rects` draws for that view (as a set; order is asserted
    /// separately below).
    #[test]
    fn tab_order_matches_rendered_panels_per_view() {
        use crate::view::ActiveView;

        let area = Rect::new(0, 0, 120, 40);
        for view in [
            ActiveView::Operate,
            ActiveView::Hunt,
            ActiveView::Run,
            ActiveView::Monitor,
        ] {
            let rendered: Vec<ActivePanel> =
                crate::ui::view_rects(view, false, ActivePanel::BandActivity, area, false)
                    .into_iter()
                    .map(|(p, _)| p)
                    .collect();
            let tab_order = ActivePanel::tab_order(view);
            assert_eq!(
                tab_order.len(),
                rendered.len(),
                "tab_order({view:?}) count must match view_rects"
            );
            for p in tab_order {
                assert!(
                    rendered.contains(p),
                    "tab_order({view:?}) contains {p:?}, which view_rects doesn't draw"
                );
            }
        }
    }

    /// Operate's Tab order is the on-screen top-to-bottom, left-then-right
    /// order: the full-width TxPlacement strip first (it sits above the
    /// two-column grid), then the left column (Band Activity, QSO Status),
    /// then the right column (DX Hunter, Callers).
    #[test]
    fn operate_tab_order_is_visual_top_to_bottom() {
        assert_eq!(
            ActivePanel::tab_order(crate::view::ActiveView::Operate),
            &[
                ActivePanel::TxPlacement,
                ActivePanel::BandActivity,
                ActivePanel::QsoStatus,
                ActivePanel::DxHunter,
                ActivePanel::Callers,
            ]
        );
    }

    /// Tab/Shift+Tab cycle within the active view and wrap at both ends.
    #[tokio::test]
    async fn next_and_previous_panel_cycle_within_active_view() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.active_view = crate::view::ActiveView::Operate;
        app.active_panel = ActivePanel::TxPlacement;

        app.next_panel();
        assert_eq!(app.active_panel, ActivePanel::BandActivity);
        app.next_panel();
        assert_eq!(app.active_panel, ActivePanel::QsoStatus);
        app.next_panel();
        assert_eq!(app.active_panel, ActivePanel::DxHunter);
        app.next_panel();
        assert_eq!(app.active_panel, ActivePanel::Callers);
        app.next_panel();
        assert_eq!(app.active_panel, ActivePanel::TxPlacement, "wraps forward");

        app.previous_panel();
        assert_eq!(app.active_panel, ActivePanel::Callers, "wraps backward");
    }

    /// Switching to a narrower view (e.g. Run, which has no Band Activity or
    /// DX Hunter) while focused on a panel that view doesn't render must not
    /// panic, and the next Tab press should land on that view's first panel
    /// rather than getting stuck or skipping it.
    #[tokio::test]
    async fn next_panel_recovers_when_focus_not_in_current_view() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.active_panel = ActivePanel::BandActivity;
        app.active_view = crate::view::ActiveView::Run;

        app.next_panel();
        assert_eq!(app.active_panel, ActivePanel::TxPlacement);
    }

    /// Regression: in Hunt view `displayed_messages()` is shorter than the
    /// raw `decoded_messages` (non-CQ third-party rows are filtered out).
    /// `scroll_down`/`page_down`/`scroll_to_bottom` on the BandActivity panel
    /// must bound `band_activity_scroll` against the FILTERED length, not the
    /// raw decode count — otherwise the cursor can land on an index that's
    /// in-range for the raw list but out-of-range for the filtered one, and
    /// `pin_band_activity_selection()` silently drops the pin to `None`
    /// (`displayed_messages().get(band_activity_scroll)` misses), reintroducing
    /// the "cursor outlives a list mutation unpinned" bug class in a new guise.
    #[tokio::test]
    async fn hunt_view_scroll_clamps_to_filtered_length_not_raw() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        app.active_view = crate::view::ActiveView::Hunt;

        // 5 third-party (non-CQ) rows — filtered OUT of the Hunt view.
        for i in 0i32..5i32 {
            let mut m = fixture_view(&format!("K{i}NONCQ"), -10);
            m.message = format!("K9ZZZ K{i}NONCQ -10");
            app.add_decoded_message(m).await.unwrap();
        }
        // 2 CQ rows — kept in the Hunt view.
        app.add_decoded_message(fixture_view("K1CQA", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("K2CQB", -8))
            .await
            .unwrap();

        // Raw list has 7 rows; the Hunt-filtered list has only 2.
        assert_eq!(app.decoded_messages.len(), 7);
        assert_eq!(app.displayed_messages().len(), 2);

        // scroll_down repeatedly: with the bug, this walks past index 1
        // (bounded against the raw len of 7) instead of clamping at 1.
        for _ in 0..6 {
            app.scroll_down();
        }
        assert_eq!(
            app.band_activity_scroll, 1,
            "scroll_down must clamp to the filtered list's last index"
        );
        assert!(
            app.band_activity_pinned_call.is_some(),
            "scroll_down must not drop the pin by walking past the filtered list"
        );

        // page_down from a mid-filtered-list position must clamp the same way.
        app.band_activity_scroll = 0;
        app.pin_band_activity_selection();
        app.page_down();
        assert_eq!(
            app.band_activity_scroll, 1,
            "page_down must clamp to the filtered list's last index"
        );
        assert!(
            app.band_activity_pinned_call.is_some(),
            "page_down must not drop the pin by walking past the filtered list"
        );

        // scroll_to_bottom (End/G) must land on the filtered list's last row too.
        app.band_activity_scroll = 0;
        app.pin_band_activity_selection();
        app.scroll_to_bottom();
        assert_eq!(
            app.band_activity_scroll, 1,
            "scroll_to_bottom must jump to the filtered list's last index"
        );
        assert!(
            app.band_activity_pinned_call.is_some(),
            "scroll_to_bottom must not drop the pin by jumping past the filtered list"
        );
    }

    #[tokio::test]
    async fn quit_confirm_visible_defaults_false() {
        let app = App::new(Config::default(), None).await.unwrap();
        assert!(!app.quit_confirm_visible);
    }

    #[tokio::test]
    async fn resolves_parity_from_active_qso_when_present() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.active_qsos = vec![fixture_banner(
            "W1AW",
            "Calling",
            Some(pancetta_core::slot::SlotParity::Even),
        )];
        assert_eq!(
            app.resolve_tx_parity(),
            Some(pancetta_core::slot::SlotParity::Even)
        );
    }

    fn fixture_banner(
        call: &str,
        state: &str,
        tx_parity: Option<pancetta_core::slot::SlotParity>,
    ) -> ActiveQsoBanner {
        ActiveQsoBanner {
            their_callsign: call.into(),
            state: state.into(),
            started_at: UtcTimestamp::now(),
            frequency_hz: 1234.0,
            tx_parity,
            last_tx_text: Some(format!("{} K5ARH EM10", call)),
            last_tx_at: Some(UtcTimestamp::now()),
            last_rx_text: Some(format!("K5ARH {} -12", call)),
            last_rx_at: Some(UtcTimestamp::now()),
            snr_rx: Some(-12),
            report_sent: Some(-8),
            report_received: Some(-15),
            exchange_count: 3,
            qso_id: format!("{}-id", call),
            initiated_by: "Manual".into(),
            ladder_labels: vec!["Grid".into(), "Rpt".into(), "R-Rpt".into()],
            ladder_ours: vec![true, false, true],
            ladder_index: 1,
            now_line: "waiting".into(),
            next_line: "their signal report".into(),
            call_count: 0,
            max_calls: 0,
            watchdog_deadline: None,
            dx_last_activity: None,
            hound: false,
            pending_freq_drift_hz: None,
            pending_freq_drift_since: None,
        }
    }

    #[tokio::test]
    async fn live_tx_assignments_reports_every_qso_in_frequency_order_while_idle() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut high = fixture_banner("JA1ABC", "wait rpt", None);
        high.frequency_hz = 1720.0;
        let mut low = fixture_banner("K1ABC", "sending rpt", None);
        low.frequency_hz = 1480.0;
        app.apply_active_qsos(vec![high, low], Vec::new());

        let live = app.live_tx_assignments();
        assert_eq!(
            live.iter().map(|a| a.callsign.as_str()).collect::<Vec<_>>(),
            ["K1ABC", "JA1ABC"]
        );
        assert!(live.iter().all(|a| !a.keyed));
    }

    #[tokio::test]
    async fn live_tx_assignments_marks_all_non_deferred_bundle_items_keyed() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut a = fixture_banner("JA1ABC", "sending rpt", None);
        a.qso_id = "qso-a".into();
        let mut b = fixture_banner("K1ABC", "sending rpt", None);
        b.qso_id = "qso-b".into();
        app.apply_active_qsos(vec![a, b], Vec::new());
        app.tx_now_sending = Some(TxQueueItem {
            text: "a".into(),
            freq_hz: 1234.0,
            qso_id: Some("qso-a".into()),
            deferred: false,
        });
        app.tx_queued = vec![TxQueueItem {
            text: "b".into(),
            freq_hz: 1234.0,
            qso_id: Some("qso-b".into()),
            deferred: false,
        }];
        assert!(app.live_tx_assignments().iter().all(|a| a.keyed));
    }

    #[tokio::test]
    async fn live_tx_assignments_does_not_mark_deferred_items_keyed() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut qso = fixture_banner("JA1ABC", "sending rpt", None);
        qso.qso_id = "qso-a".into();
        app.apply_active_qsos(vec![qso], Vec::new());
        app.tx_queued = vec![TxQueueItem {
            text: "later".into(),
            freq_hz: 1234.0,
            qso_id: Some("qso-a".into()),
            deferred: true,
        }];

        assert!(!app.live_tx_assignments()[0].keyed);
    }

    #[tokio::test]
    async fn live_tx_assignments_ignores_tx_items_with_no_qso_id() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.apply_active_qsos(
            vec![fixture_banner("JA1ABC", "sending rpt", None)],
            Vec::new(),
        );
        app.tx_now_sending = Some(TxQueueItem {
            text: "CQ TEST".into(),
            freq_hz: 1234.0,
            qso_id: None,
            deferred: false,
        });

        assert!(!app.live_tx_assignments()[0].keyed);
    }

    #[tokio::test]
    async fn live_tx_assignments_is_empty_without_active_qsos() {
        let app = App::new(Config::default(), None).await.unwrap();
        assert!(app.live_tx_assignments().is_empty());
    }

    /// Batch 94: an active-QSOs snapshot populates the QSO-detail panel
    /// entries (qso_statuses) alongside the banner list.
    #[tokio::test]
    async fn apply_active_qsos_populates_detail_panel() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        assert!(app.qso_statuses.is_empty());

        app.apply_active_qsos(vec![fixture_banner("JA1ABC", "wait rpt", None)], Vec::new());

        assert_eq!(app.active_qsos.len(), 1);
        assert_eq!(app.qso_statuses.len(), 1);
        let q = &app.qso_statuses[0];
        assert!(q.active);
        assert_eq!(q.call_sign.as_deref(), Some("JA1ABC"));
        assert_eq!(q.state.as_deref(), Some("wait rpt"));
        assert_eq!(q.frequency, Some(1234.0));
        assert_eq!(q.last_tx_text.as_deref(), Some("JA1ABC K5ARH EM10"));
        assert_eq!(q.last_rx_text.as_deref(), Some("K5ARH JA1ABC -12"));
        assert_eq!(q.report_sent, Some(-8));
        assert_eq!(q.report_received, Some(-15));
        // TX gauge = their report of us; RX gauge = measured RX SNR.
        assert_eq!(q.snr_tx, Some(-15));
        assert_eq!(q.snr_rx, Some(-12));
        assert_eq!(q.exchange_count, 3);
    }

    fn fixture_diag_event(text: &str) -> DiagnosticEventRecord {
        DiagnosticEventRecord {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Info,
            text: text.to_string(),
            qso_id: None,
            callsign: None,
        }
    }

    fn fixture_recent_qso(callsign: &str) -> RecentQsoOutcome {
        RecentQsoOutcome {
            callsign: callsign.to_string(),
            qso_uuid: format!("uuid-{callsign}"),
            outcome: QsoOutcome::Completed,
            last_state: "Completed".to_string(),
            freq_hz: 1500,
            ts: UtcTimestamp::now(),
            brief_timeline: vec!["QSO with X logged".to_string()],
        }
    }

    /// PAN-344 AC3: UUID correlation keeps repeated callsigns independent;
    /// snapshots arriving in any order converge, and stale (lower-revision)
    /// snapshots cannot regress accepted results.
    #[tokio::test]
    async fn pan344_upload_updates_are_order_independent() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut a = fixture_recent_qso("K1ABC");
        a.qso_uuid = "u-a".into();
        let mut b = fixture_recent_qso("K1ABC");
        b.qso_uuid = "u-b".into();
        app.push_recent_qso_outcome(a);
        app.push_recent_qso_outcome(b);

        let now = UtcTimestamp::now();
        let accepted = crate::upload_status::QsoUploadStatus {
            uuid: "u-a".into(),
            callsign: "K1ABC".into(),
            revision: 2,
            targets: vec![(
                crate::upload_status::UploadTarget::Qrz,
                crate::upload_status::TargetUploadStatus::new(
                    crate::upload_status::UploadState::Accepted,
                    "accepted",
                ),
            )],
        };
        let pending = crate::upload_status::QsoUploadStatus {
            uuid: "u-b".into(),
            callsign: "K1ABC".into(),
            revision: 1,
            targets: vec![(
                crate::upload_status::UploadTarget::Qrz,
                crate::upload_status::TargetUploadStatus::pending("retrying"),
            )],
        };

        // An early snapshot converges with the normal outcome-first path.
        let mut early = App::new(Config::default(), None).await.unwrap();
        early.apply_qso_upload_statuses(vec![accepted.clone()], now);
        let mut row = fixture_recent_qso("K1ABC");
        row.qso_uuid = "u-a".into();
        early.push_recent_qso_outcome(row);
        assert_eq!(
            early.active_toast_text(now).as_deref(),
            Some("K1ABC uploaded")
        );

        // Reverse arrival order converges to the same display.
        app.apply_qso_upload_statuses(vec![accepted.clone(), pending.clone()], now);
        assert_eq!(
            app.upload_status_for("u-a")
                .unwrap()
                .state(crate::upload_status::UploadTarget::Qrz),
            Some(crate::upload_status::UploadState::Accepted)
        );
        assert_eq!(
            app.upload_status_for("u-b")
                .unwrap()
                .state(crate::upload_status::UploadTarget::Qrz),
            Some(crate::upload_status::UploadState::Pending)
        );

        // An older snapshot for u-a cannot regress the accepted result.
        let stale = crate::upload_status::QsoUploadStatus {
            uuid: "u-a".into(),
            callsign: "K1ABC".into(),
            revision: 1,
            targets: vec![(
                crate::upload_status::UploadTarget::Qrz,
                crate::upload_status::TargetUploadStatus::pending("queued"),
            )],
        };
        app.apply_qso_upload_statuses(vec![stale], now);
        assert_eq!(
            app.upload_status_for("u-a")
                .unwrap()
                .state(crate::upload_status::UploadTarget::Qrz),
            Some(crate::upload_status::UploadState::Accepted)
        );

        // A missing snapshot entry never erases a known row result.
        app.apply_qso_upload_statuses(Vec::new(), now);
        assert!(app.upload_status_for("u-a").is_some());
    }

    /// PAN-344 AC6: the App-side upload cache is bounded and does not evict
    /// the rows' own lookups (row ring stays capped at 50 independently).
    #[tokio::test]
    async fn pan344_upload_history_bounds() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let now = UtcTimestamp::now();
        for i in 0..120 {
            let s = crate::upload_status::QsoUploadStatus {
                uuid: format!("u-{i}"),
                callsign: format!("N{i}TEST"),
                revision: 0,
                targets: vec![(
                    crate::upload_status::UploadTarget::Qrz,
                    crate::upload_status::TargetUploadStatus::pending("queued"),
                )],
            };
            app.apply_qso_upload_statuses(vec![s], now);
        }
        assert!(app.qso_uploads.len() <= 100, "cache bounded at 100");
        assert!(app.upload_status_for("u-0").is_none(), "oldest evicted");
        assert!(app.upload_status_for("u-119").is_some(), "newest retained");
        let mut row = fixture_recent_qso("K1ABC");
        row.qso_uuid = "u-20".into();
        app.push_recent_qso_outcome(row);
        for i in 120..240 {
            app.apply_qso_upload_statuses(
                vec![crate::upload_status::QsoUploadStatus {
                    uuid: format!("u-{i}"),
                    callsign: "K1ABC".into(),
                    revision: 0,
                    targets: vec![],
                }],
                now,
            );
        }
        assert!(
            app.upload_status_for("u-20").is_some(),
            "visible row survives late unrelated statuses"
        );
    }

    /// docs/observability-diagnostics-plan.md Layer 2 (Recent-QSOs panel):
    /// pushing outcomes grows the retained history, newest at the back
    /// (matching `push_diagnostic_event`'s ordering), bounded at 50 —
    /// tighter than `diagnostic_events`'s 500 since these are per-QSO
    /// terminal events, not per-decode.
    #[tokio::test]
    async fn push_recent_qso_outcome_appends_and_bounds_history() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        assert!(app.recent_qsos.is_empty());

        app.push_recent_qso_outcome(fixture_recent_qso("K1ABC"));
        app.push_recent_qso_outcome(fixture_recent_qso("W2XYZ"));
        assert_eq!(app.recent_qsos.len(), 2);
        assert_eq!(app.recent_qsos[0].callsign, "K1ABC");
        assert_eq!(app.recent_qsos[1].callsign, "W2XYZ");

        for i in 0..60 {
            app.push_recent_qso_outcome(fixture_recent_qso(&format!("N{i}TEST")));
        }
        assert!(
            app.recent_qsos.len() <= 50,
            "recent-QSO history must stay bounded, got {}",
            app.recent_qsos.len()
        );
        // The oldest entries must have been evicted.
        assert!(!app.recent_qsos.iter().any(|e| e.callsign == "K1ABC"));
    }

    /// Same auto-follow contract as `push_diagnostic_event_auto_follows_
    /// only_when_at_the_end` (Task 3: the Recent-QSOs panel gets the same
    /// UX as Diagnostics).
    #[tokio::test]
    async fn push_recent_qso_outcome_auto_follows_only_when_at_the_end() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.push_recent_qso_outcome(fixture_recent_qso("K1ABC"));
        app.push_recent_qso_outcome(fixture_recent_qso("W2XYZ"));
        assert_eq!(
            app.recent_qsos_scroll, 1,
            "cursor starts at the newest entry"
        );

        app.push_recent_qso_outcome(fixture_recent_qso("N3TEST"));
        assert_eq!(
            app.recent_qsos_scroll, 2,
            "cursor auto-follows when it was at the end"
        );

        // Operator scrolls back to review history.
        app.recent_qsos_scroll = 0;
        app.push_recent_qso_outcome(fixture_recent_qso("K4LMN"));
        assert_eq!(
            app.recent_qsos_scroll, 0,
            "cursor must NOT jump while the operator is scrolled back"
        );
    }

    /// docs/observability-diagnostics-plan.md Layer 1: pushing events grows
    /// the retained history, and it's bounded (oldest evicted past the cap).
    #[tokio::test]
    async fn push_diagnostic_event_appends_and_bounds_history() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        assert!(app.diagnostic_events.is_empty());

        app.push_diagnostic_event(fixture_diag_event("first"));
        app.push_diagnostic_event(fixture_diag_event("second"));
        assert_eq!(app.diagnostic_events.len(), 2);
        assert_eq!(app.diagnostic_events[0].text, "first");
        assert_eq!(app.diagnostic_events[1].text, "second");

        for i in 0..600 {
            app.push_diagnostic_event(fixture_diag_event(&format!("event-{i}")));
        }
        assert!(
            app.diagnostic_events.len() <= 500,
            "diagnostic history must stay bounded, got {}",
            app.diagnostic_events.len()
        );
        // The oldest entries ("first"/"second") must have been evicted.
        assert!(!app.diagnostic_events.iter().any(|e| e.text == "first"));
    }

    /// The scroll cursor auto-follows new events when it was already at the
    /// newest entry (so a live event stream doesn't leave the operator
    /// staring at a stale position), but does NOT jump the cursor if the
    /// operator had scrolled back to review history.
    #[tokio::test]
    async fn push_diagnostic_event_auto_follows_only_when_at_the_end() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.push_diagnostic_event(fixture_diag_event("a"));
        app.push_diagnostic_event(fixture_diag_event("b"));
        assert_eq!(
            app.diagnostics_scroll, 1,
            "cursor starts at the newest entry"
        );

        app.push_diagnostic_event(fixture_diag_event("c"));
        assert_eq!(
            app.diagnostics_scroll, 2,
            "cursor auto-follows when it was at the end"
        );

        // Operator scrolls back to review history.
        app.diagnostics_scroll = 0;
        app.push_diagnostic_event(fixture_diag_event("d"));
        assert_eq!(
            app.diagnostics_scroll, 0,
            "cursor must NOT jump while the operator is scrolled back"
        );
    }

    /// Stale QSOs leave the detail panel when the next snapshot omits
    /// them — and an empty snapshot returns the panel to STANDBY.
    #[tokio::test]
    async fn apply_active_qsos_empty_snapshot_clears_panel() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.apply_active_qsos(vec![fixture_banner("JA1ABC", "wait rpt", None)], Vec::new());
        assert_eq!(app.qso_statuses.len(), 1);

        app.apply_active_qsos(Vec::new(), Vec::new());
        assert!(app.qso_statuses.is_empty());
        assert!(app.active_qsos.is_empty());
        assert!(!app.qso_status().active, "default entry is STANDBY");
    }

    /// Measured RX SNR missing → fall back to the report we sent.
    #[tokio::test]
    async fn apply_active_qsos_snr_rx_falls_back_to_report_sent() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut banner = fixture_banner("JA1ABC", "wait rpt", None);
        banner.snr_rx = None;
        app.apply_active_qsos(vec![banner], Vec::new());
        assert_eq!(app.qso_statuses[0].snr_rx, Some(-8));
    }

    /// Batch 2 #1: the watchdog fields map from banner → QsoStatus.
    #[tokio::test]
    async fn apply_active_qsos_carries_watchdog_fields() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut banner = fixture_banner("JA1ABC", "→ called", None);
        banner.call_count = 4;
        banner.max_calls = 10;
        let deadline = UtcTimestamp::now() + SignedDuration::from_mins(5);
        banner.watchdog_deadline = Some(deadline);
        app.apply_active_qsos(vec![banner], Vec::new());
        let q = &app.qso_statuses[0];
        assert_eq!(q.call_count, 4);
        assert_eq!(q.max_calls, 10);
        assert_eq!(q.watchdog_deadline, Some(deadline));
    }

    /// Batch 2 #5: the QSO selection follows the SAME qso_id across snapshots
    /// even when row order/membership changes. Select the 2nd QSO, then push a
    /// new snapshot where a QSO was inserted at the front; the selection must
    /// still point at the originally-selected qso_id.
    #[tokio::test]
    async fn qso_cursor_pins_to_qso_id_across_snapshots() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.apply_active_qsos(
            vec![
                fixture_banner_id("AAA", "aaa-id"),
                fixture_banner_id("BBB", "bbb-id"),
            ],
            Vec::new(),
        );
        // Select BBB (index 1) and pin it.
        app.qso_cursor_down();
        assert_eq!(app.selected_qso_id().as_deref(), Some("bbb-id"));

        // New snapshot inserts CCC at the front → BBB moves to index 2.
        app.apply_active_qsos(
            vec![
                fixture_banner_id("CCC", "ccc-id"),
                fixture_banner_id("AAA", "aaa-id"),
                fixture_banner_id("BBB", "bbb-id"),
            ],
            Vec::new(),
        );
        assert_eq!(
            app.selected_qso_id().as_deref(),
            Some("bbb-id"),
            "selection must track the pinned qso_id, not the old position"
        );
    }

    /// When the pinned QSO disappears, the cursor falls back to a clamp and
    /// re-pins (no panic, points at a valid QSO).
    #[tokio::test]
    async fn qso_cursor_falls_back_when_pinned_qso_gone() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.apply_active_qsos(
            vec![
                fixture_banner_id("AAA", "aaa-id"),
                fixture_banner_id("BBB", "bbb-id"),
            ],
            Vec::new(),
        );
        app.qso_cursor_down(); // pin bbb-id
                               // bbb-id gone; only aaa remains.
        app.apply_active_qsos(vec![fixture_banner_id("AAA", "aaa-id")], Vec::new());
        assert_eq!(app.selected_qso_id().as_deref(), Some("aaa-id"));
    }

    fn fixture_banner_id(call: &str, qso_id: &str) -> ActiveQsoBanner {
        let mut b = fixture_banner(call, "wait rpt", None);
        b.qso_id = qso_id.to_string();
        b
    }

    #[tokio::test]
    async fn resolves_parity_from_config_when_idle() {
        let mut config = Config::default();
        config.station.tx_self_parity = pancetta_config::station::TxSelfParity::Even;
        let app = App::new(config, None).await.unwrap();
        assert_eq!(
            app.resolve_tx_parity(),
            Some(pancetta_core::slot::SlotParity::Even)
        );
    }

    #[tokio::test]
    async fn resolves_none_when_auto_and_idle() {
        let app = App::new(Config::default(), None).await.unwrap();
        // Default tx_self_parity is Auto.
        assert_eq!(app.resolve_tx_parity(), None);
    }

    /// Multiple directed decodes stack newest-first within the pinned
    /// region. Plain decodes follow in their own newest-first ordering.
    #[tokio::test]
    async fn directed_decodes_stack_newest_first_among_themselves() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;

        app.add_decoded_message(fixture_view_directed("DIR1", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("PLAIN1", -8))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed("DIR2", -6))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("PLAIN2", -4))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed("DIR3", -2))
            .await
            .unwrap();

        let displayed: Vec<&str> = app
            .displayed_messages()
            .iter()
            .filter_map(|m| m.call_sign.as_deref())
            .collect();
        // Pinned: DIR3, DIR2, DIR1 (newest-first); then PLAIN2, PLAIN1.
        assert_eq!(displayed, vec!["DIR3", "DIR2", "DIR1", "PLAIN2", "PLAIN1"]);
    }

    #[tokio::test]
    async fn find_clear_offset_avoids_busy_parity() {
        use jiff::SignedDuration;
        use pancetta_core::slot::SlotParity;
        use pancetta_core::time::UtcTimestamp;

        let mut app = App::new(Config::default(), None).await.unwrap();
        // Set TX parity so the finder knows what to avoid.
        app.config.station.tx_self_parity = pancetta_config::station::TxSelfParity::Even;

        // Saturate the band 1400-1600 Hz with Even-parity decodes (busy for us).
        let now = UtcTimestamp::now();
        for f in (1400..1600).step_by(50) {
            app.decoded_messages.push_back(fixture_view_at(
                "AB1CD",
                f as f32,
                SlotParity::Even,
                now - SignedDuration::from_secs(5),
            ));
        }

        // Latest waterfall row is mostly quiet except 1400-1600.
        let mut row = vec![0.0f32; 100];
        for cell in &mut row[47..54] {
            *cell = 1.0;
        }
        app.waterfall_data.push(row);

        let (pick, is_clear) = app.find_clear_offset().expect("should find a clear spot");
        assert!(
            is_clear,
            "mostly-empty band should yield a truly clear slot"
        );
        // Should land outside 1400-1600 ± 75 Hz separation.
        assert!(
            !(1325.0..=1675.0).contains(&pick),
            "picked {} which is too close to busy band",
            pick
        );
        // Should be in the allowed range (200..2800).
        assert!((200.0..=2800.0).contains(&pick));
    }

    #[tokio::test]
    async fn find_clear_offset_best_effort_when_band_saturated() {
        use jiff::SignedDuration;
        use pancetta_core::slot::SlotParity;
        use pancetta_core::time::UtcTimestamp;

        let mut app = App::new(Config::default(), None).await.unwrap();
        app.config.station.tx_self_parity = pancetta_config::station::TxSelfParity::Even;

        // Decode every 25 Hz across the whole 200-2800 range in our parity.
        let now = UtcTimestamp::now();
        for f in (200..=2800).step_by(25) {
            app.decoded_messages.push_back(fixture_view_at(
                "ZZZZZ",
                f as f32,
                SlotParity::Even,
                now - SignedDuration::from_secs(5),
            ));
        }

        // Even with the band saturated, t must still pick a best-effort
        // offset (never give up) — flagged as not-truly-clear.
        let (pick, is_clear) = app
            .find_clear_offset()
            .expect("must still return a best-effort offset on a busy band");
        assert!(!is_clear, "saturated band cannot yield a truly clear slot");
        assert!((200.0..=2800.0).contains(&pick));
    }

    /// FQ-F8: with a placement snapshot present, `find_clear_offset_preferring_placement`
    /// must prefer a lower-scored slice that's clear in OUR OWN TX parity
    /// over a higher-scored slice that's busy in our parity but clear in
    /// the opposite/DX slot — a decode in the opposite slot cannot collide
    /// with our own transmission, so it's irrelevant to this pick.
    #[tokio::test]
    async fn find_clear_offset_preferring_placement_favors_own_parity_over_higher_score() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.config.station.tx_self_parity = pancetta_config::station::TxSelfParity::Even;

        app.apply_placement(PlacementView {
            slices: vec![
                // Highest score, but busy in OUR slot (First/Even) — a real
                // collision risk for us, regardless of Second being clear.
                PlacementSlice {
                    offset_hz: 1500.0,
                    score: 90.0,
                    clear_first: false,
                    clear_second: true,
                },
                // Lower score, but clear in OUR slot (First/Even) — no
                // collision risk to us.
                PlacementSlice {
                    offset_hz: 900.0,
                    score: 60.0,
                    clear_first: true,
                    clear_second: false,
                },
            ],
            openness: vec![3; 96],
            bin_hz: 25.0,
            range: (200.0, 2600.0),
            received_at: UtcTimestamp::now(),
        });

        let (pick, is_clear) = app
            .find_clear_offset_preferring_placement()
            .expect("placement snapshot present, should yield a pick");
        assert_eq!(
            pick, 900.0,
            "expected the lower-scored-but-parity-clear slice to win, got {pick}"
        );
        assert!(is_clear);
    }

    /// FQ-F8: when our own TX parity is unknown (Auto, no active QSO), the
    /// placement-preferring picker degrades gracefully to the single
    /// best-scored slice overall — it must not guess or reject a top-ranked
    /// slice just because we don't know which slot we'd transmit in.
    #[tokio::test]
    async fn find_clear_offset_preferring_placement_falls_back_to_top_score_when_parity_unknown() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        // Default tx_self_parity is Auto and no active QSO -> resolve_tx_parity() == None.
        assert_eq!(app.resolve_tx_parity(), None);

        app.apply_placement(PlacementView {
            slices: vec![
                PlacementSlice {
                    offset_hz: 1500.0,
                    score: 90.0,
                    clear_first: false,
                    clear_second: true,
                },
                PlacementSlice {
                    offset_hz: 900.0,
                    score: 60.0,
                    clear_first: true,
                    clear_second: false,
                },
            ],
            openness: vec![3; 96],
            bin_hz: 25.0,
            range: (200.0, 2600.0),
            received_at: UtcTimestamp::now(),
        });

        let (pick, is_clear) = app
            .find_clear_offset_preferring_placement()
            .expect("placement snapshot present, should yield a pick");
        assert_eq!(pick, 1500.0, "expected the top-scored slice to win");
        assert!(
            !is_clear,
            "top slice is only clear_second, not clear in both -> not fully clear"
        );
    }

    /// FQ-F8: with no placement snapshot at all, the placement-preferring
    /// picker must return `None` so callers fall back to
    /// `find_clear_offset`'s local heuristic.
    #[tokio::test]
    async fn find_clear_offset_preferring_placement_returns_none_without_a_snapshot() {
        let app = App::new(Config::default(), None).await.unwrap();
        assert!(app.find_clear_offset_preferring_placement().is_none());
    }

    #[tokio::test]
    async fn band_activity_jump_and_page_navigation() {
        use pancetta_core::slot::SlotParity;
        use pancetta_core::time::UtcTimestamp;

        let mut app = App::new(Config::default(), None).await.unwrap();
        app.active_panel = ActivePanel::BandActivity;
        let now = UtcTimestamp::now();
        for i in 0..50 {
            app.decoded_messages.push_back(fixture_view_at(
                "Z",
                1000.0 + i as f32,
                SlotParity::Even,
                now,
            ));
        }

        // Scrolled deep into history, then Home snaps back to realtime (0).
        app.band_activity_scroll = 40;
        app.scroll_to_top();
        assert_eq!(app.band_activity_scroll, 0, "Home → newest/realtime");

        // End jumps to the oldest (len-1).
        app.scroll_to_bottom();
        assert_eq!(app.band_activity_scroll, 49, "End → oldest");

        // Page up moves toward realtime by a page; clamps at 0.
        app.page_up();
        assert_eq!(app.band_activity_scroll, 39);
        app.band_activity_scroll = 3;
        app.page_up();
        assert_eq!(app.band_activity_scroll, 0, "page up clamps at top");

        // Page down moves toward older; clamps at len-1.
        app.page_down();
        assert_eq!(app.band_activity_scroll, 10);
        app.band_activity_scroll = 45;
        app.page_down();
        assert_eq!(app.band_activity_scroll, 49, "page down clamps at bottom");
    }

    // Helper for the tests above.
    fn fixture_view_at(
        call: &str,
        delta_freq: f32,
        parity: pancetta_core::slot::SlotParity,
        timestamp: UtcTimestamp,
    ) -> DecodedMessageView {
        let mut v = fixture_view(call, -10);
        v.delta_freq = delta_freq;
        v.slot_parity = Some(parity);
        v.timestamp = timestamp;
        v
    }

    /// Batch 95: worked_before computed at the relay must flow through
    /// add_decoded_message into the DxStation entry the DX hunter
    /// renders (previously hardcoded false with a TODO).
    #[tokio::test]
    async fn add_decoded_message_carries_worked_before_into_dx_station() {
        let mut app = fixture_app().await;

        let mut worked = fixture_view("JA1ABC", -10);
        worked.worked_before = true;
        app.add_decoded_message(worked).await.unwrap();
        assert!(
            app.dx_stations.get("JA1ABC").unwrap().worked_before,
            "worked_before=true must reach the DX station entry"
        );

        let fresh = fixture_view("DL5XYZ", -10);
        app.add_decoded_message(fresh).await.unwrap();
        assert!(!app.dx_stations.get("DL5XYZ").unwrap().worked_before);
    }

    /// Pre-computed priority_score from the coordinator's real PriorityScorer
    /// must flow through `add_decoded_message` → `calculate_dx_priority` →
    /// `DxStation.priority_score` and produce DISTINCT scores for stations
    /// with different pre-computed values. When `priority_score: Some(v)`,
    /// `calculate_dx_priority` returns `v` directly (no coarse bucket rounding).
    /// Two stations with different scores must remain distinct in the DX Hunter.
    #[tokio::test]
    async fn pre_computed_priority_score_produces_nuanced_display() {
        let mut app = fixture_app().await;

        // Station A: pre-computed score 723 (e.g. needed DXCC + moderate SNR).
        let mut msg_a = fixture_view("JA1ABC", -12);
        msg_a.needed = true;
        msg_a.priority_score = Some(723);
        app.add_decoded_message(msg_a).await.unwrap();

        // Station B: pre-computed score 412 (e.g. rare but not needed + good SNR).
        let mut msg_b = fixture_view("W1XYZ", -5);
        msg_b.priority_score = Some(412);
        app.add_decoded_message(msg_b).await.unwrap();

        let score_a = app.dx_stations.get("JA1ABC").unwrap().priority_score;
        let score_b = app.dx_stations.get("W1XYZ").unwrap().priority_score;

        // Scores must be distinct (not collapsed to coarse 0/500/1000).
        assert_ne!(
            score_a, score_b,
            "pre-computed scores must produce distinct display values"
        );
        // And the values must exactly match what the coordinator set.
        assert_eq!(
            score_a, 723,
            "JA1ABC score must be exactly 723 (from scorer)"
        );
        assert_eq!(
            score_b, 412,
            "W1XYZ score must be exactly 412 (from scorer)"
        );
    }

    /// Fallback path (priority_score: None) still produces distinct scores via
    /// the SNR tiebreak fix — the full FT8 SNR range now contributes nuance.
    #[tokio::test]
    async fn fallback_snr_nuance_produces_distinct_scores() {
        let mut app = fixture_app().await;

        // Same station at two different SNR levels with no pre-computed score.
        let msg_weak = fixture_view("DL5XYZ", -20); // priority_score: None → fallback
        let msg_strong = fixture_view("G8KHF", 5); // priority_score: None → fallback

        app.add_decoded_message(msg_weak).await.unwrap();
        app.add_decoded_message(msg_strong).await.unwrap();

        let weak_score = app.dx_stations.get("DL5XYZ").unwrap().priority_score;
        let strong_score = app.dx_stations.get("G8KHF").unwrap().priority_score;

        assert!(
            strong_score > weak_score,
            "SNR +5 ({strong_score}) must rank above SNR -20 ({weak_score}) in fallback path"
        );
        assert_ne!(
            weak_score, strong_score,
            "fallback scores must not collapse to same value"
        );
    }

    /// #42: a self-decode of our own callsign must never appear as a DX entry.
    #[tokio::test]
    async fn self_decode_not_added_to_dx_hunter() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();

        // Our own call (any case) — must be skipped.
        app.add_decoded_message(fixture_view("K5ARH", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("k5arh", -10))
            .await
            .unwrap();
        assert!(
            !app.dx_stations.contains_key("K5ARH") && !app.dx_stations.contains_key("k5arh"),
            "must never list our own station in the DX Hunter"
        );

        // A real DX still gets added.
        app.add_decoded_message(fixture_view("JA1ABC", -10))
            .await
            .unwrap();
        assert!(app.dx_stations.contains_key("JA1ABC"));
    }

    /// PAN-55: a *resolved* i3=4 hash-render of our own callsign
    /// (`"<K5ARH>"` — the hash table found a match, unlike the unresolved
    /// `"<...>"` placeholder covered by `unresolved_hash_placeholder_not_added_to_dx_hunter`)
    /// is a legitimate, identifiable self-decode and must be caught by the
    /// same #42 self-filter as the bare form.
    #[tokio::test]
    async fn resolved_hash_render_self_decode_not_added_to_dx_hunter() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();

        app.add_decoded_message(fixture_view("<K5ARH>", -10))
            .await
            .unwrap();
        assert!(
            !app.dx_stations.contains_key("<K5ARH>") && !app.dx_stations.contains_key("K5ARH"),
            "a resolved hash-render of our own call must never be listed in the DX Hunter"
        );
    }

    /// PAN-16: `"<...>"` is FT8's literal placeholder for an i3=4
    /// nonstandard-callsign hash that had no local hash-table entry to
    /// resolve it back to a real callsign. It's a legitimate, correctly
    /// decoded frame — not a bad decode — so it must stay in band-activity
    /// history, but it is not a callable station and must never appear in
    /// the DX-Hunter/Callers list.
    #[tokio::test]
    async fn unresolved_hash_placeholder_not_added_to_dx_hunter() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();

        app.add_decoded_message(fixture_view("<...>", -10))
            .await
            .unwrap();
        assert!(
            !app.dx_stations.contains_key("<...>"),
            "unresolved hash placeholder must never be listed as a workable station"
        );
        assert!(
            app.decoded_messages
                .iter()
                .any(|m| m.call_sign.as_deref() == Some("<...>")),
            "the decode itself must still be retained for logs/QSO context"
        );

        // Out of scope / must NOT regress: a *resolved* hash form (a real
        // callsign the hash table successfully mapped) still looks and
        // scores like any other identifiable callsign.
        app.add_decoded_message(fixture_view("<K1ABC>", -10))
            .await
            .unwrap();
        assert!(
            app.dx_stations.contains_key("K1ABC"),
            "a resolved hash form is a real, identifiable callsign and must still be listed"
        );
    }

    /// A station heard both plainly (`6W/IK2HKT`) and as a resolved i3=4
    /// hash-render (`<6W/IK2HKT>`) is one station: it must share one DX
    /// Hunter row (keyed and shown by the plain call), not split into two
    /// rows that each carry half its decodes and lose the entity on the
    /// bracketed one.
    #[tokio::test]
    async fn plain_and_hash_render_decodes_share_one_dx_hunter_row() {
        let mut app = fixture_app().await;
        for (call, snr) in [("6W/IK2HKT", -12), ("<6W/IK2HKT>", -8)] {
            let mut view = fixture_view(call, snr);
            view.priority_score = Some(1000);
            view.priority_factors = Some(null_factors("6W/IK2HKT"));
            app.add_decoded_message(view).await.unwrap();
        }

        assert_eq!(
            app.dx_stations.len(),
            1,
            "keys: {:?}",
            app.dx_stations.keys()
        );
        let row = app.dx_stations.get("6W/IK2HKT").expect("plain-keyed row");
        assert_eq!(row.call_sign, "6W/IK2HKT");
        assert_eq!(row.snr, -8, "the hash-render decode updated the same row");

        // Relay rescores name the row by the decode's raw spelling.
        app.refresh_local_rank("<6W/IK2HKT>", 1234, null_factors("6W/IK2HKT"));
        assert_eq!(app.dx_stations["6W/IK2HKT"].local_rank.unwrap().score, 1234);
    }

    /// #42 extension: add_dx_spot (PSKReporter/local path) must not insert our
    /// own callsign into dx_stations.
    #[tokio::test]
    async fn self_spot_not_added_via_add_dx_spot() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();

        // Our own call — must be rejected.
        app.add_dx_spot(
            "K5ARH".to_string(),
            14.074,
            None,
            "FT8".to_string(),
            -10,
            false,
            false,
            false,
            false,
        );
        app.add_dx_spot(
            "k5arh".to_string(),
            14.074,
            None,
            "FT8".to_string(),
            -10,
            false,
            false,
            false,
            false,
        );
        assert!(
            !app.dx_stations.contains_key("K5ARH") && !app.dx_stations.contains_key("k5arh"),
            "add_dx_spot must never insert our own callsign"
        );

        // A different station is still accepted.
        app.add_dx_spot(
            "JA1ABC".to_string(),
            14.074,
            None,
            "FT8".to_string(),
            -5,
            false,
            false,
            false,
            false,
        );
        assert!(app.dx_stations.contains_key("JA1ABC"));
    }

    /// #42 extension: merge_spot_groups (cqdx network path) must not insert our
    /// own callsign into dx_stations.
    #[test]
    fn self_spot_not_added_via_merge_spot_groups() {
        // merge_spot_groups is sync, so no async/await needed.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = rt.block_on(fixture_app());
        app.station_info.call_sign = "K5ARH".to_string();

        let self_spot = crate::tui_runner::CqdxSpotInfo {
            dx_call: "K5ARH".to_string(),
            band: "20m".to_string(),
            mode: "FT8".to_string(),
            frequency_hz: 14_074_000,
            grid: None,
            rarity_tier: "common".to_string(),
            reporter_count: 1,
            best_snr: Some(-10),
            confidence: 1.0,
            first_seen: 0,
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "United States".to_string(),
            needed: false,
            atno: false,
        };
        let other_spot = crate::tui_runner::CqdxSpotInfo {
            dx_call: "JA1ABC".to_string(),
            ..self_spot.clone()
        };

        app.merge_spot_groups(&[self_spot, other_spot]);

        assert!(
            !app.dx_stations.contains_key("K5ARH"),
            "merge_spot_groups must skip our own callsign"
        );
        assert!(
            app.dx_stations.contains_key("JA1ABC"),
            "merge_spot_groups must still insert other stations"
        );
    }

    #[tokio::test]
    async fn ranked_atno_follows_the_displayed_rank() {
        let mut app = fixture_app().await;
        let mut view = fixture_view("JA1ABC", -10);
        view.frequency = 14.074;
        view.needed = true;
        view.atno = true;
        app.add_decoded_message(view.clone()).await.unwrap();
        let local = app.dx_stations["JA1ABC"].local_rank.unwrap();
        let spot = crate::tui_runner::CqdxSpotInfo {
            dx_call: "JA1ABC".to_string(),
            band: "20m".to_string(),
            mode: "FT8".to_string(),
            frequency_hz: 14_074_000,
            grid: Some("PM95".to_string()),
            rarity_tier: "rare".to_string(),
            reporter_count: 3,
            best_snr: Some(-10),
            confidence: 0.9,
            first_seen: UtcTimestamp::now().as_second(),
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "Japan".to_string(),
            needed: false,
            atno: false,
        };

        app.merge_spot_groups(std::slice::from_ref(&spot));
        let entry = &app.dx_stations["JA1ABC"];
        assert!(!entry.atno);
        assert!(entry.ranked_atno());
        // No rank, then a precomputed rank with no factors, use the stored flag.
        let mut fallback = entry.clone();
        fallback.local_rank = None;
        fallback.network_rank = None;
        for stored in [false, true] {
            fallback.atno = stored;
            assert_eq!(fallback.ranked_atno(), stored);
            fallback.local_rank = Some(RankedBy {
                factors: None,
                ..local
            });
            assert_eq!(fallback.ranked_atno(), stored);
            fallback.local_rank = None;
        }
        // A higher network score wins even after a decode overwrites the flag.
        view.atno = false;
        app.add_decoded_message(view.clone()).await.unwrap();
        app.merge_spot_groups(&[crate::tui_runner::CqdxSpotInfo {
            needed: true,
            atno: true,
            ..spot
        }]);
        app.add_decoded_message(view).await.unwrap();
        assert!(!app.dx_stations["JA1ABC"].atno);
        assert!(
            app.dx_stations["JA1ABC"].network_rank.unwrap().score
                > app.dx_stations["JA1ABC"].local_rank.unwrap().score
        );
        assert!(app.dx_stations["JA1ABC"].ranked_atno());
        // A local refresh clears a stale stored ATNO when its new rank wins.
        let mut factors = local.factors.unwrap();
        factors.atno = false;
        app.dx_stations.get_mut("JA1ABC").unwrap().network_rank = None;
        app.dx_stations.get_mut("JA1ABC").unwrap().atno = true;
        app.refresh_local_rank("JA1ABC", 4000, factors);
        assert!(!app.dx_stations["JA1ABC"].ranked_atno());
    }

    #[tokio::test]
    async fn merge_spot_groups_scores_atno_spot_into_the_atno_display_range() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let spot = crate::tui_runner::CqdxSpotInfo {
            dx_call: "JA1ABC".to_string(),
            band: "20m".to_string(),
            mode: "FT8".to_string(),
            frequency_hz: 14_074_000,
            grid: Some("PM95".to_string()),
            rarity_tier: "rare".to_string(),
            reporter_count: 3,
            best_snr: Some(-10),
            confidence: 0.9,
            first_seen: UtcTimestamp::now().as_second(),
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "Japan".to_string(),
            needed: true,
            atno: true,
        };
        app.merge_spot_groups(&[spot]);
        let entry = app.dx_stations.get("JA1ABC").expect("spot merged");
        assert!(
            entry.priority_score >= 5000,
            "expected ATNO tier range, got {}",
            entry.priority_score
        );
    }

    /// #42 extension: displayed_dx_stations (render-time backstop) must not
    /// return our own callsign even if it somehow ended up in dx_stations.
    #[test]
    fn displayed_dx_stations_excludes_self() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = rt.block_on(fixture_app());
        app.station_info.call_sign = "K5ARH".to_string();

        // Inject our own call directly (bypassing the population guards).
        app.dx_stations.insert(
            "K5ARH".to_string(),
            DxStation {
                call_sign: "K5ARH".to_string(),
                grid_square: None,
                grid_origin: None,
                frequency: 14.074,
                band: None,
                mode: "FT8".to_string(),
                last_seen: UtcTimestamp::now(),
                snr: -10,
                distance: None,
                bearing: None,
                worked_before: false,
                needed: false,
                atno: false,
                band_needed: false,
                priority_score: 0,
                local_rank: None,
                network_rank: None,
                source: SpotSource::Local,
                entity_name: None,
                offline_entity: pancetta_core::dxcc::entity_for_callsign("K5ARH"),
                rarity_tier: None,
                reporter_count: None,
                is_notable: false,
                notable_type: None,
                confidence: None,
                best_snr_network: None,
                last_seen_network: None,
                audio_offset_hz: None,
                slot_parity: None,
                spot_rf_hz: None,
                watchlisted: false,
                pinned: false,
            },
        );

        let displayed = app.displayed_dx_stations();
        assert!(
            displayed
                .iter()
                .all(|s| !s.call_sign.eq_ignore_ascii_case("K5ARH")),
            "displayed_dx_stations must never surface our own callsign"
        );
    }

    #[test]
    fn apply_dx_watchlist_bulk_resyncs_flag_case_insensitively() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = rt.block_on(fixture_app());

        app.dx_stations.insert(
            "ja1abc".to_string(),
            dx_fixture("ja1abc", 3000, -10, 14.074, false),
        );
        app.dx_stations.insert(
            "W1XYZ".to_string(),
            dx_fixture("W1XYZ", 500, -10, 14.074, false),
        );

        app.apply_dx_watchlist(&["JA1ABC".to_string()], &[]);

        assert!(app.dx_stations["ja1abc"].watchlisted);
        assert!(!app.dx_stations["W1XYZ"].watchlisted);
    }

    #[test]
    fn watchlist_pins_bulk_replace_case_insensitively() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = rt.block_on(fixture_app());
        app.dx_stations.insert(
            "VP8PJ".into(),
            dx_fixture("VP8PJ", 3000, -10, 14.074, false),
        );
        app.apply_dx_watchlist(&[], &["vp8pj".into()]);
        assert!(app.pinned_callsigns.contains("VP8PJ"));
        assert!(app.dx_stations["VP8PJ"].pinned);
        app.apply_dx_watchlist(&[], &[]);
        assert!(app.pinned_callsigns.is_empty());
    }

    #[test]
    fn apply_dx_watchlist_clears_flag_once_no_longer_listed() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut app = rt.block_on(fixture_app());

        let mut station = dx_fixture("JA1ABC", 3000, -10, 14.074, false);
        station.watchlisted = true;
        app.dx_stations.insert("JA1ABC".to_string(), station);

        // Bulk resync with an empty list — must clear, not just leave stale.
        app.apply_dx_watchlist(&[], &[]);

        assert!(!app.dx_stations["JA1ABC"].watchlisted);
    }

    /// Batch 95 regression: an S-meter reading must NOT clobber the
    /// audio level gauge (the old update_signal_strength wrote the dB
    /// value into audio_level, a 0.0-1.0 RMS ratio).
    #[tokio::test]
    async fn s_meter_update_does_not_clobber_audio_level() {
        let mut app = fixture_app().await;
        app.audio_level = 0.42;
        app.update_signal_strength(-12);
        assert_eq!(app.audio_level, 0.42, "audio level must be untouched");
        assert_eq!(app.signal_strength_db, Some(-12));
        assert_eq!(app.s_meter_display().as_deref(), Some("S7"));
    }

    /// A stale S-meter reading (rig stopped reporting) renders as None
    /// so the UI shows "---" instead of a misleading frozen value.
    #[tokio::test]
    async fn s_meter_display_goes_stale() {
        let mut app = fixture_app().await;
        assert_eq!(app.s_meter_display(), None, "no reading yet");
        app.update_signal_strength(0);
        assert_eq!(app.s_meter_display().as_deref(), Some("S9"));
        // Backdate the reading past the staleness window.
        app.signal_strength_at = Some(UtcTimestamp::now() - SignedDuration::from_secs(11));
        assert_eq!(app.s_meter_display(), None, "stale reading must hide");
    }

    /// Task 18 status-bar S-meter span: raw signed dB (NOT the S-unit
    /// conversion `s_meter_display` uses), same staleness gate/fields.
    #[tokio::test]
    async fn signal_strength_status_bar_reflects_reading_and_staleness() {
        let mut app = fixture_app().await;
        assert_eq!(app.signal_strength_status_bar(), "S:---", "no reading yet");
        app.update_signal_strength(20);
        assert_eq!(app.signal_strength_status_bar(), "S:+20");
        app.update_signal_strength(-12);
        assert_eq!(app.signal_strength_status_bar(), "S:-12");
        app.update_signal_strength(0);
        assert_eq!(
            app.signal_strength_status_bar(),
            "S:+0",
            "Rust's {{:+}} formats zero with an explicit sign"
        );
        // Backdate the reading past the shared staleness window.
        app.signal_strength_at = Some(UtcTimestamp::now() - SignedDuration::from_secs(11));
        assert_eq!(
            app.signal_strength_status_bar(),
            "S:---",
            "stale reading must hide behind the same S:--- placeholder"
        );
    }

    /// hamlib STRENGTH convention: 0 dB = S9, 6 dB per S-unit below.
    #[test]
    fn format_s_meter_follows_hamlib_convention() {
        assert_eq!(format_s_meter(-54), "S0");
        assert_eq!(format_s_meter(-24), "S5");
        assert_eq!(format_s_meter(-12), "S7");
        assert_eq!(format_s_meter(-6), "S8");
        assert_eq!(format_s_meter(0), "S9");
        assert_eq!(format_s_meter(20), "S9+20");
        assert_eq!(format_s_meter(60), "S9+60");
        // Very weak readings clamp at S0 rather than going negative.
        assert_eq!(format_s_meter(-120), "S0");
    }

    // === Task A: DX Hunter unified sort + cursor ===

    pub(super) fn dx_fixture(
        call: &str,
        priority: u32,
        snr: i32,
        freq: f64,
        worked_before: bool,
    ) -> DxStation {
        DxStation {
            call_sign: call.to_string(),
            grid_square: None,
            grid_origin: None,
            frequency: freq,
            band: None,
            mode: "FT8".to_string(),
            last_seen: UtcTimestamp::now(),
            snr,
            distance: None,
            bearing: None,
            worked_before,
            needed: false,
            atno: false,
            band_needed: false,
            priority_score: priority,
            local_rank: None,
            network_rank: None,
            source: SpotSource::Local,
            entity_name: None,
            offline_entity: pancetta_core::dxcc::entity_for_callsign(call),
            rarity_tier: None,
            reporter_count: None,
            is_notable: false,
            notable_type: None,
            confidence: None,
            best_snr_network: None,
            last_seen_network: None,
            audio_offset_hz: Some(1200),
            slot_parity: None,
            spot_rf_hz: None,
            watchlisted: false,
            pinned: false,
        }
    }

    /// The comparator must put needed (worked_before==false) stations first,
    /// then sort by priority desc, then snr desc, then freq asc, then call
    /// asc — a stable TOTAL order so the same set always renders the same way.
    #[tokio::test]
    async fn displayed_dx_stations_orders_needed_first_then_priority() {
        let mut app = fixture_app().await;
        // Worked station with very high priority should still sort AFTER
        // any needed station.
        app.dx_stations
            .insert("WORKED".into(), dx_fixture("WORKED", 999, 30, 14.074, true));
        app.dx_stations
            .insert("LOWPRI".into(), dx_fixture("LOWPRI", 10, 0, 14.074, false));
        app.dx_stations.insert(
            "HIGHPRI".into(),
            dx_fixture("HIGHPRI", 200, 5, 14.074, false),
        );

        let order: Vec<&str> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.as_str())
            .collect();
        assert_eq!(order, vec!["HIGHPRI", "LOWPRI", "WORKED"]);
    }

    /// PAN-54 round 2 (Codex #3910544298): a Suspect-tier row (priority_score
    /// in 0-999, worked_before == false — the default for an invalid/new
    /// spot) must sort BELOW an already-worked real station, even though
    /// `worked_before` alone would otherwise put the unworked Suspect row
    /// first.
    #[tokio::test]
    async fn displayed_dx_stations_sorts_suspect_tier_below_worked_real_station() {
        let mut app = fixture_app().await;
        // "FN42" is a bare grid square, not a real callsign — implausible
        // regardless of its (deliberately high) priority_score.
        app.dx_stations
            .insert("FN42".into(), dx_fixture("FN42", 500, 20, 14.074, false));
        app.dx_stations
            .insert("JA1ABC".into(), dx_fixture("JA1ABC", 1500, 5, 14.074, true));

        let order: Vec<&str> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.as_str())
            .collect();
        assert_eq!(
            order,
            vec!["JA1ABC", "FN42"],
            "an implausible-callsign row must never outrank a real, already-worked station"
        );
    }

    /// PAN-54 round 3 (Codex #3910624274): a DX-cluster spot's
    /// `priority_score: 0` "not yet scored" sentinel (`add_dx_spot`, before
    /// the tui_relay layer's real score arrives on a later feed) must NOT
    /// be misread as genuinely Suspect-tier — a real, unworked, plausible
    /// callsign with that placeholder score must still rank above an
    /// already-worked real station.
    #[tokio::test]
    async fn displayed_dx_stations_does_not_treat_unscored_placeholder_as_suspect() {
        let mut app = fixture_app().await;
        app.dx_stations.insert(
            "JA1ABC".into(),
            dx_fixture("JA1ABC", 0, 20, 14.074, false), // real call, not yet scored
        );
        app.dx_stations.insert(
            "W1XYZ".into(),
            dx_fixture("W1XYZ", 1500, 5, 14.074, true), // already worked, real score
        );

        let order: Vec<&str> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.as_str())
            .collect();
        assert_eq!(
            order,
            vec!["JA1ABC", "W1XYZ"],
            "an unworked real station with the unscored priority_score:0 placeholder must still outrank an already-worked real station"
        );
    }

    /// A spot last heard beyond the staleness window drops off the displayed
    /// DX Hunter list, while a fresh one stays — even though both remain in the
    /// underlying `dx_stations` store (24 h retention).
    #[tokio::test]
    async fn displayed_dx_stations_drops_stale_entries() {
        let mut app = fixture_app().await;
        app.dx_stations
            .insert("FRESH".into(), dx_fixture("FRESH", 50, 10, 14.074, false));
        let mut stale = dx_fixture("STALE", 999, 30, 14.074, false);
        stale.last_seen =
            UtcTimestamp::now() - SignedDuration::from_secs(App::DX_HUNTER_STALE_SECS + 5);
        app.dx_stations.insert("STALE".into(), stale);

        let shown: Vec<&str> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.as_str())
            .collect();
        assert_eq!(shown, vec!["FRESH"], "stale spot must not be displayed");
        // But it is still in the store (not yet 24h-cleaned).
        assert!(app.dx_stations.contains_key("STALE"));
    }

    /// Ties on priority break by snr desc, then freq asc, then call asc —
    /// deterministic regardless of HashMap iteration order.
    #[tokio::test]
    async fn displayed_dx_stations_tiebreak_is_deterministic() {
        let mut app = fixture_app().await;
        // Same priority + same snr + same freq → fall through to call asc.
        app.dx_stations
            .insert("ZZ9ZZ".into(), dx_fixture("ZZ9ZZ", 50, 10, 14.074, false));
        app.dx_stations
            .insert("AA1AA".into(), dx_fixture("AA1AA", 50, 10, 14.074, false));
        // Higher snr wins over the call tiebreak.
        app.dx_stations
            .insert("MM5MM".into(), dx_fixture("MM5MM", 50, 20, 14.074, false));

        let order: Vec<&str> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.as_str())
            .collect();
        assert_eq!(order, vec!["MM5MM", "AA1AA", "ZZ9ZZ"]);
    }

    /// The Space call-target (`get_selected_station`) MUST return the same
    /// station shown under the cursor — i.e. it walks the SAME order as
    /// `displayed_dx_stations`. This is the core bug Task A fixes (the old
    /// chooser sorted by last_seen, the renderer by priority).
    #[tokio::test]
    async fn get_selected_station_matches_displayed_cursor() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;
        app.dx_stations
            .insert("WORKED".into(), dx_fixture("WORKED", 999, 30, 14.074, true));
        app.dx_stations
            .insert("LOWPRI".into(), dx_fixture("LOWPRI", 10, 0, 14.075, false));
        app.dx_stations.insert(
            "HIGHPRI".into(),
            dx_fixture("HIGHPRI", 200, 5, 14.073, false),
        );

        let expected_order: Vec<String> = app
            .displayed_dx_stations()
            .iter()
            .map(|s| s.call_sign.clone())
            .collect();
        // For every cursor position, the selected callsign equals the
        // displayed row at that index.
        for (idx, expected) in expected_order.iter().enumerate() {
            app.dx_hunter_scroll = idx;
            let (call, _freq, _parity) = app.get_selected_station().expect("station at cursor");
            assert_eq!(&call, expected, "cursor {idx} must select the shown row");
        }
    }

    /// Local decodes carry the audio offset where we heard the station;
    /// network-only spots fall back to 1500 Hz. The Space target must
    /// preserve the local offset.
    #[tokio::test]
    async fn get_selected_station_preserves_local_audio_offset() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;
        let mut local = dx_fixture("LOCAL", 100, 10, 14.074, false);
        local.audio_offset_hz = Some(871);
        app.dx_stations.insert("LOCAL".into(), local);

        app.dx_hunter_scroll = 0;
        let (call, freq, _) = app.get_selected_station().unwrap();
        assert_eq!(call, "LOCAL");
        assert_eq!(freq, 871, "local audio offset must be preserved, not 1500");
    }

    /// A row with neither a local audio offset nor a spot RF (only test
    /// fixtures build one) keeps the legacy 1500 Hz fallback inside
    /// `get_selected_station`. Real network spots never reach it from Space:
    /// they carry `spot_rf_hz` and resolve to `SpaceAction::CallSpot` (PAN-287).
    #[tokio::test]
    async fn get_selected_station_row_without_rf_or_offset_defaults_to_1500() {
        let mut app = fixture_app().await;
        app.show_network_spots = true;
        app.active_panel = ActivePanel::DxHunter;
        let mut net = dx_fixture("NETONLY", 100, 10, 14.074, false);
        net.source = SpotSource::Network;
        net.audio_offset_hz = None;
        net.spot_rf_hz = None;
        app.dx_stations.insert("NETONLY".into(), net);

        app.dx_hunter_scroll = 0;
        let (_, freq, _) = app.get_selected_station().unwrap();
        assert_eq!(
            freq, 1500,
            "row with no RF and no offset falls back to 1500 Hz"
        );
    }

    /// PAN-287: Space on a network spot resolves the spot's standard dial and
    /// derived audio offset instead of 1500 Hz on the current dial.
    #[tokio::test]
    async fn space_on_network_spot_resolves_dial_and_offset() {
        let mut app = fixture_app().await;
        app.show_network_spots = true;
        app.active_panel = ActivePanel::DxHunter;
        let mut net = dx_fixture("NETONLY", 100, 10, 14.075, false);
        net.source = SpotSource::Network;
        net.audio_offset_hz = None; // network spots carry no passband info
        net.spot_rf_hz = Some(14_075_210);
        app.dx_stations.insert("NETONLY".into(), net);
        app.dx_hunter_scroll = 0;

        assert_eq!(
            app.resolve_space_action(),
            Some(SpaceAction::CallSpot {
                callsign: "NETONLY".to_string(),
                band: "20M".to_string(),
                dial_hz: 14_074_000,
                audio_offset_hz: Some(1210),
            })
        );
    }

    /// PAN-287 scenario 1: rig on 40 m, a 20 m cluster spot (through the
    /// production `add_dx_spot` path) targets the 20 m dial at its offset.
    #[tokio::test]
    async fn space_on_cluster_spot_with_rig_on_40m_targets_20m() {
        let mut app = fixture_app().await;
        app.show_network_spots = true;
        app.update_frequency(7_074_000);
        app.active_panel = ActivePanel::DxHunter;
        app.add_dx_spot(
            "ZL1ABC".into(),
            14_075_210.0,
            Some(pancetta_core::Band::Band20m),
            "FT8".into(),
            0,
            false,
            true,
            false,
            false,
        );
        app.dx_hunter_scroll = 0;
        assert_eq!(
            app.resolve_space_action(),
            Some(SpaceAction::CallSpot {
                callsign: "ZL1ABC".to_string(),
                band: "20M".to_string(),
                dial_hz: 14_074_000,
                audio_offset_hz: Some(1210),
            })
        );
    }

    /// PAN-287 scenario 2: a dial-only cluster spot has no offset, so the
    /// coordinator's frequency allocator picks it.
    #[tokio::test]
    async fn space_on_dial_only_spot_has_no_offset() {
        let mut app = fixture_app().await;
        app.show_network_spots = true;
        app.active_panel = ActivePanel::DxHunter;
        app.add_dx_spot(
            "ZL1ABC".into(),
            14_074_000.0,
            Some(pancetta_core::Band::Band20m),
            "FT8".into(),
            0,
            false,
            true,
            false,
            false,
        );
        app.dx_hunter_scroll = 0;
        assert_eq!(
            app.resolve_space_action(),
            Some(SpaceAction::CallSpot {
                callsign: "ZL1ABC".to_string(),
                band: "20M".to_string(),
                dial_hz: 14_074_000,
                audio_offset_hz: None,
            })
        );
    }

    /// PAN-287: a CW cluster spot is refused with a status line; nothing to
    /// call.
    #[tokio::test]
    async fn space_on_cw_cluster_spot_is_refused() {
        let mut app = fixture_app().await;
        app.show_network_spots = true;
        app.active_panel = ActivePanel::DxHunter;
        app.add_dx_spot(
            "ZL1ABC".into(),
            14_025_000.0,
            Some(pancetta_core::Band::Band20m),
            "FT8".into(),
            0,
            false,
            true,
            false,
            false,
        );
        app.dx_hunter_scroll = 0;
        assert_eq!(
            app.resolve_space_action(),
            Some(SpaceAction::Refused {
                message: "Can't call ZL1ABC — spot 14.0250 MHz is not on the 20M FT8 sub-band"
                    .to_string(),
            })
        );
    }

    /// PAN-287: a row we heard locally keeps today's behaviour exactly — the
    /// call goes out at the heard offset on the current dial.
    #[tokio::test]
    async fn space_on_locally_heard_row_still_calls_at_heard_offset() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;
        let mut row = dx_fixture("VK9XX", 100, 10, 14.074, false);
        row.audio_offset_hz = Some(750);
        row.spot_rf_hz = Some(14_075_210);
        app.dx_stations.insert("VK9XX".into(), row);
        app.dx_hunter_scroll = 0;
        match app.resolve_space_action() {
            Some(SpaceAction::Call {
                callsign,
                frequency,
                ..
            }) => {
                assert_eq!(callsign, "VK9XX");
                assert_eq!(frequency, 750);
            }
            other => panic!("expected Call at the heard offset, got {other:?}"),
        }
    }

    /// PAN-287: the coordinator's SpotQsy moves the TUI to the spot's band
    /// exactly like a band key (live lists stashed and cleared).
    #[tokio::test]
    async fn apply_spot_qsy_switches_band_and_clears_lists() {
        let mut app = fixture_app().await;
        let forty = app
            .config
            .bands
            .bands
            .iter()
            .position(|b| b.name == "40M")
            .unwrap();
        app.current_band_index = forty;
        app.station_info.operating_frequency = 7.074;
        app.dx_stations
            .insert("OLDBAND".into(), dx_fixture("OLDBAND", 10, 0, 7.074, false));

        app.apply_spot_qsy(14_074_000);

        assert_eq!(
            app.config.bands.bands[app.current_band_index].name, "20M",
            "band follows the commanded dial"
        );
        assert_eq!(app.station_info.operating_frequency, 14.074);
        assert!(
            !app.dx_stations.contains_key("OLDBAND"),
            "old band's DX list is stashed, not shown on the new band"
        );
    }

    /// PAN-287: a QSY inside the current band only moves the dial; the lists
    /// stay.
    #[tokio::test]
    async fn apply_spot_qsy_same_band_only_updates_dial() {
        let mut app = fixture_app().await;
        let twenty = app
            .config
            .bands
            .bands
            .iter()
            .position(|b| b.name == "20M")
            .unwrap();
        app.current_band_index = twenty;
        app.station_info.operating_frequency = 14.074;
        app.dx_stations
            .insert("KEEP".into(), dx_fixture("KEEP", 10, 0, 14.074, false));

        app.apply_spot_qsy(14_080_000);

        assert_eq!(app.current_band_index, twenty);
        assert_eq!(app.station_info.operating_frequency, 14.08);
        assert!(app.dx_stations.contains_key("KEEP"));
    }

    /// PAN-287: a cluster spot records its RF (Hz) for the Space path.
    #[tokio::test]
    async fn add_dx_spot_records_spot_rf_hz() {
        let mut app = fixture_app().await;
        app.add_dx_spot(
            "ZL1ABC".into(),
            14_075_210.0,
            Some(pancetta_core::Band::Band20m),
            "FT8".into(),
            0,
            false,
            false,
            false,
            false,
        );
        assert_eq!(app.dx_stations["ZL1ABC"].spot_rf_hz, Some(14_075_210));
    }

    /// PAN-287: a cqdx spot records its RF on insert and keeps it current on
    /// every update.
    #[tokio::test]
    async fn merge_spot_groups_records_spot_rf_hz() {
        let mut app = fixture_app().await;
        let mut spot = crate::tui_runner::CqdxSpotInfo {
            dx_call: "ZL1ABC".into(),
            band: "20m".into(),
            mode: "FT8".into(),
            frequency_hz: 14_075_210,
            grid: None,
            rarity_tier: "common".into(),
            reporter_count: 1,
            best_snr: Some(-7),
            confidence: 0.9,
            first_seen: UtcTimestamp::now().as_second(),
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "New Zealand".into(),
            needed: false,
            atno: false,
        };
        app.merge_spot_groups(std::slice::from_ref(&spot));
        assert_eq!(app.dx_stations["ZL1ABC"].spot_rf_hz, Some(14_075_210));
        spot.frequency_hz = 14_075_400;
        app.merge_spot_groups(std::slice::from_ref(&spot));
        assert_eq!(app.dx_stations["ZL1ABC"].spot_rf_hz, Some(14_075_400));
    }

    /// Real on-air regression (2026-07-25): OM5NU decoded consistently at
    /// 2846.9 Hz across ~15 separate exchanges with other stations in the
    /// same log. Selecting them and pressing Space silently truncated the
    /// tracked DX frequency to 2500 Hz (`TUI CallStation: OM5NU at 2500 Hz`),
    /// which then fed the QSO engine's frequency-relevance gate — every
    /// genuine reply from OM5NU (always at their real 2846.9 Hz) fell outside
    /// even the widened 100 Hz established-QSO tolerance and was silently
    /// dropped, so the QSO never advanced automatically. The FT8 passband
    /// legitimately extends to ~3000 Hz (matches `hound.rs`'s
    /// `AUDIO_MIN`/`AUDIO_MAX` validation range), so 2500 Hz was simply the
    /// wrong upper bound.
    #[tokio::test]
    async fn get_selected_station_band_activity_high_passband_frequency_not_truncated() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        let mut msg = fixture_view("OM5NU", -13);
        msg.delta_freq = 2846.9;
        app.add_decoded_message(msg).await.unwrap();
        app.band_activity_scroll = 0;

        let (call, freq, _) = app.get_selected_station().expect("station at cursor");
        assert_eq!(call, "OM5NU");
        assert_eq!(
            freq, 2846,
            "a real 2846.9 Hz decode must not be truncated down to 2500 Hz"
        );
    }

    /// Same regression as the Band Activity test above, but for the DX
    /// Hunter panel's path: `add_decoded_message` clamps the frequency
    /// stored on the `DxStation` entry (`audio_offset_hz`) before
    /// `get_selected_station`'s DxHunter arm ever reads it.
    #[tokio::test]
    async fn get_selected_station_dx_hunter_high_passband_frequency_not_truncated() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;
        let mut msg = fixture_view("OM5NU", -13);
        msg.delta_freq = 2846.9;
        app.add_decoded_message(msg).await.unwrap();
        app.dx_hunter_scroll = 0;

        let (call, freq, _) = app.get_selected_station().expect("station at cursor");
        assert_eq!(call, "OM5NU");
        assert_eq!(
            freq, 2846,
            "a real 2846.9 Hz decode must not be truncated down to 2500 Hz"
        );
    }

    /// Same regression, Callers panel path.
    #[tokio::test]
    async fn get_selected_station_callers_high_passband_frequency_not_truncated() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::Callers;
        let mut msg = fixture_view_directed("OM5NU", -13);
        msg.delta_freq = 2846.9;
        app.add_decoded_message(msg).await.unwrap();
        app.callers_scroll = 0;

        let (call, freq, _) = app.get_selected_station().expect("station at cursor");
        assert_eq!(call, "OM5NU");
        assert_eq!(
            freq, 2847,
            "a real 2846.9 Hz decode must not be truncated down to 2500 Hz"
        );
    }

    /// Same regression, the manual-reply path (`resolve_space_action`'s
    /// `SpaceAction::Reply` branch) — this is the path the operator had to
    /// fall back to manually, and it carries the same clamp bug: replying to
    /// a station heard above 2500 Hz would itself compute the wrong
    /// `reply_freq`.
    #[tokio::test]
    async fn resolve_space_action_reply_high_passband_frequency_not_truncated() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        let mut msg = fixture_view_directed_payload("OM5NU", "+04", -13);
        msg.delta_freq = 2846.9;
        app.add_decoded_message(msg).await.unwrap();
        app.band_activity_scroll = 0;

        match app.resolve_space_action().expect("station selectable") {
            SpaceAction::Reply {
                callsign,
                frequency,
                ..
            } => {
                assert_eq!(callsign, "OM5NU");
                assert_eq!(
                    frequency, 2847,
                    "a real 2846.9 Hz decode must not be truncated down to 2500 Hz"
                );
            }
            other => panic!("expected Reply, got {:?}", other),
        }
    }

    /// A local re-decode of a callsign already known from the network must
    /// NOT blank the network metadata (rarity/reporter/notable). Before the
    /// fix, `add_decoded_message` did a blanket insert that wiped those.
    #[tokio::test]
    async fn add_decoded_message_preserves_network_metadata() {
        let mut app = fixture_app().await;
        // Seed a rich network entry.
        let mut net = dx_fixture("DX1ABC", 100, 5, 14.074, false);
        net.source = SpotSource::Network;
        net.rarity_tier = Some("legendary".to_string());
        net.reporter_count = Some(42);
        net.is_notable = true;
        app.dx_stations.insert("DX1ABC".into(), net);

        // Local re-decode of the same callsign.
        let view = fixture_view("DX1ABC", 12);
        app.add_decoded_message(view).await.unwrap();

        let entry = app.dx_stations.get("DX1ABC").unwrap();
        assert_eq!(
            entry.rarity_tier.as_deref(),
            Some("legendary"),
            "network rarity must survive a local re-decode"
        );
        assert_eq!(entry.reporter_count, Some(42));
        assert!(entry.is_notable);
        assert_eq!(entry.source, SpotSource::Both, "now heard both ways");
        assert_eq!(entry.snr, 12, "local snr updates");
        assert_eq!(
            entry.audio_offset_hz,
            Some(1500),
            "local audio offset captured"
        );
    }

    // === Task E: device picker state + config persistence ===

    #[tokio::test]
    async fn set_audio_devices_preselects_current_output() {
        let mut app = fixture_app().await;
        let input = vec![("Mic A".to_string(), true), ("Mic B".to_string(), false)];
        let output = vec![
            ("Speakers".to_string(), true),
            ("USB Codec".to_string(), false),
            ("HDMI".to_string(), false),
        ];
        app.set_audio_devices(input, output, Some("USB Codec".to_string()));
        assert_eq!(app.device_selection.selected_output_idx, 1);
        assert_eq!(
            app.device_selection.selected_output_name().as_deref(),
            Some("USB Codec")
        );
        // Input cursor defaults to the OS-default input.
        assert_eq!(app.device_selection.selected_input_idx, 0);
    }

    #[tokio::test]
    async fn set_audio_devices_default_falls_back_to_os_default() {
        let mut app = fixture_app().await;
        let output = vec![
            ("Speakers".to_string(), false),
            ("Default Out".to_string(), true),
        ];
        app.set_audio_devices(Vec::new(), output, Some("default".to_string()));
        assert_eq!(
            app.device_selection.selected_output_idx, 1,
            "'default' selects the OS-default entry"
        );
    }

    #[test]
    fn device_selection_nav_and_select_transitions() {
        let mut st = DeviceSelectionState::new();
        st.input_devices = vec![("In0".into(), true), ("In1".into(), false)];
        st.output_devices = vec![
            ("Out0".into(), true),
            ("Out1".into(), false),
            ("Out2".into(), false),
        ];

        // Starts on Input panel.
        assert_eq!(st.active_panel, DevicePanel::Input);
        st.move_down();
        assert_eq!(st.selected_input_idx, 1);
        st.move_down(); // clamp
        assert_eq!(st.selected_input_idx, 1);
        st.move_up();
        assert_eq!(st.selected_input_idx, 0);

        // Switch to Output and navigate independently.
        st.toggle_panel();
        assert_eq!(st.active_panel, DevicePanel::Output);
        st.move_down();
        st.move_down();
        assert_eq!(st.selected_output_idx, 2);
        assert_eq!(st.selected_output_name().as_deref(), Some("Out2"));
        // Input selection was untouched by output navigation.
        assert_eq!(st.selected_input_name().as_deref(), Some("In0"));
    }

    // === Rig config picker (PAN-59) =======================================

    #[test]
    fn rig_selection_state_defaults_to_9600_baud_and_none_ptt() {
        let state = RigSelectionState::default();
        assert_eq!(state.selected_baud(), 9600);
        assert!(matches!(
            state.selected_ptt(),
            pancetta_config::rig::PttMethod::None
        ));
        assert!(!state.visible);
    }

    #[test]
    fn rig_selection_state_next_field_cycles_through_all_four() {
        let mut state = RigSelectionState::default();
        assert_eq!(state.active_field, RigField::Model);
        state.next_field();
        assert_eq!(state.active_field, RigField::Port);
        state.next_field();
        assert_eq!(state.active_field, RigField::Baud);
        state.next_field();
        assert_eq!(state.active_field, RigField::Ptt);
        state.next_field();
        assert_eq!(state.active_field, RigField::Model);
    }

    #[test]
    fn rig_selection_state_move_up_down_clamp_on_baud_field() {
        let mut state = RigSelectionState {
            active_field: RigField::Baud,
            selected_baud_idx: 0,
            ..Default::default()
        };
        state.move_up();
        assert_eq!(state.selected_baud_idx, 0, "must clamp at 0, not wrap");

        state.selected_baud_idx = RIG_BAUD_RATES.len() - 1;
        state.move_down();
        assert_eq!(
            state.selected_baud_idx,
            RIG_BAUD_RATES.len() - 1,
            "must clamp at the last index, not wrap"
        );
    }

    #[test]
    fn rig_selection_state_model_field_text_editing() {
        let mut state = RigSelectionState::default();
        state.push_model_char('I');
        state.push_model_char('C');
        assert_eq!(state.model, "IC");
        state.pop_model_char();
        assert_eq!(state.model, "I");
    }

    #[test]
    fn rig_selection_state_bookmark_name_input_text_editing() {
        let mut state = RigSelectionState::default();
        state.push_bookmark_name_char('S');
        state.push_bookmark_name_char('K');
        assert_eq!(state.bookmark_name_input, "SK");
        state.pop_bookmark_name_char();
        assert_eq!(state.bookmark_name_input, "S");
    }

    #[test]
    fn rig_selection_state_move_bookmark_selection_clamps_at_bounds() {
        let mut state = RigSelectionState {
            bookmarks: vec![
                pancetta_config::rig::RigBookmark {
                    name: "A".to_string(),
                    model: "FTdx10".to_string(),
                    port: "/dev/ttyUSB0".to_string(),
                    baud_rate: 38400,
                    ptt_method: pancetta_config::rig::PttMethod::None,
                },
                pancetta_config::rig::RigBookmark {
                    name: "B".to_string(),
                    model: "IC-7300".to_string(),
                    port: "/dev/ttyUSB1".to_string(),
                    baud_rate: 19200,
                    ptt_method: pancetta_config::rig::PttMethod::Cat,
                },
            ],
            ..Default::default()
        };
        state.move_bookmark_selection_up();
        assert_eq!(state.selected_bookmark_idx, 0, "must clamp at 0, not wrap");

        state.move_bookmark_selection_down();
        assert_eq!(state.selected_bookmark_idx, 1);
        state.move_bookmark_selection_down();
        assert_eq!(
            state.selected_bookmark_idx, 1,
            "must clamp at the last index, not wrap"
        );
    }

    #[test]
    fn rig_selection_state_load_bookmark_populates_form_fields() {
        let mut state = RigSelectionState {
            available_ports: vec!["/dev/ttyUSB0".to_string()],
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::Cat,
            }],
            ..Default::default()
        };
        assert_eq!(state.load_bookmark(0), Ok(()));
        assert_eq!(state.model, "FTdx10");
        assert_eq!(state.selected_port(), "/dev/ttyUSB0");
        assert_eq!(state.selected_baud(), 38400);
        assert!(matches!(
            state.selected_ptt(),
            pancetta_config::rig::PttMethod::Cat
        ));
    }

    #[test]
    fn rig_selection_state_load_bookmark_prepends_unenumerated_port() {
        let mut state = RigSelectionState {
            available_ports: vec!["/dev/ttyUSB0".to_string()],
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "Remote".to_string(),
                model: "FTdx10".to_string(),
                port: "remote-rig.example:4532".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }],
            ..Default::default()
        };
        assert_eq!(state.load_bookmark(0), Ok(()));
        assert_eq!(state.selected_port(), "remote-rig.example:4532");
        assert!(state
            .available_ports
            .contains(&"remote-rig.example:4532".to_string()));
    }

    /// PAN-61 review round 1 (Codex P1): loading a bookmark with an
    /// unenumerated port prepends it to `available_ports`, shifting every
    /// existing index up by one. `committed_port_idx` is a snapshot into
    /// that same list -- it must shift too, or Esc after loading such a
    /// bookmark restores an index that now names a different device than
    /// the one actually committed when the modal opened.
    #[test]
    fn rig_selection_state_load_bookmark_prepend_preserves_committed_port_idx() {
        let mut state = RigSelectionState {
            available_ports: vec!["/dev/ttyUSB0".to_string(), "/dev/ttyUSB1".to_string()],
            selected_port_idx: 1,
            committed_port_idx: 1, // committed to /dev/ttyUSB1 at modal-open time
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "Remote".to_string(),
                model: "FTdx10".to_string(),
                port: "remote-rig.example:4532".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }],
            ..Default::default()
        };
        assert_eq!(state.load_bookmark(0), Ok(()));

        // The bookmark's port is prepended at index 0, shifting the
        // previously-committed /dev/ttyUSB1 from index 1 to index 2.
        assert_eq!(
            state.available_ports,
            vec![
                "remote-rig.example:4532".to_string(),
                "/dev/ttyUSB0".to_string(),
                "/dev/ttyUSB1".to_string(),
            ]
        );
        assert_eq!(
            state.committed_port_idx, 2,
            "committed_port_idx must shift with the list so it still names /dev/ttyUSB1"
        );

        // Esc after abandoning the loaded bookmark must restore the
        // ORIGINAL committed port, not some other device that happens to
        // now sit at the stale index.
        state.restore_committed();
        assert_eq!(
            state.selected_port(),
            "/dev/ttyUSB1",
            "restore_committed must land back on the port that was actually committed"
        );
    }

    /// PAN-61 review round 10 (Codex P1, superseding round 3's "leave
    /// unchanged"): a bookmark with an empty port (reachable via a
    /// hand-edited config file even though the TUI's own save path refuses
    /// to create one) must reject the whole load, not silently combine the
    /// bookmark's model/baud/PTT with whatever port the form happened to
    /// be showing and report that hybrid as "the bookmark loaded".
    #[test]
    fn rig_selection_state_load_bookmark_with_empty_port_is_rejected() {
        let mut state = RigSelectionState {
            model: "Unchanged".to_string(),
            available_ports: vec!["/dev/ttyUSB0".to_string(), "/dev/ttyUSB1".to_string()],
            selected_port_idx: 1,
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "NoPort".to_string(),
                model: "FTdx10".to_string(),
                port: String::new(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }],
            ..Default::default()
        };
        let result = state.load_bookmark(0);

        assert!(
            result.is_err(),
            "a bookmark with no saved port must be rejected outright"
        );
        assert!(result.unwrap_err().contains("NoPort"));
        assert_eq!(
            state.model, "Unchanged",
            "a rejected load must not mutate any field, including the other 3 that would \
             otherwise have loaded fine"
        );
        assert_eq!(
            state.selected_port(),
            "/dev/ttyUSB1",
            "a rejected load must leave the port field untouched"
        );
        assert_eq!(
            state.available_ports,
            vec!["/dev/ttyUSB0".to_string(), "/dev/ttyUSB1".to_string()],
            "a rejected load must not prepend the empty port into the list"
        );
    }

    /// PAN-61 review round 5 (Codex P2, escalating round 4's "leave
    /// unchanged" fix): a bookmarked baud rate outside `RIG_BAUD_RATES`
    /// (reachable via a hand-edited config, even though the picker only
    /// ever offers the 6 enumerated choices) has no correct substitute
    /// value -- the whole load must be rejected, not partially applied
    /// with the baud field silently left at its prior value.
    #[test]
    fn rig_selection_state_load_bookmark_with_unsupported_baud_is_rejected() {
        let mut state = RigSelectionState {
            model: "Unchanged".to_string(),
            selected_baud_idx: 3, // 38400
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "OddBaud".to_string(),
                model: "FTdx10".to_string(),
                port: String::new(),
                baud_rate: 230_400, // not in RIG_BAUD_RATES
                ptt_method: pancetta_config::rig::PttMethod::None,
            }],
            ..Default::default()
        };
        let result = state.load_bookmark(0);

        assert!(
            result.is_err(),
            "a bookmark with an unrepresentable baud rate must be rejected outright"
        );
        assert!(result.unwrap_err().contains("OddBaud"));
        assert_eq!(
            state.model, "Unchanged",
            "a rejected load must not mutate any field, including the other 3 that would \
             otherwise have loaded fine"
        );
        assert_eq!(
            state.selected_baud(),
            38400,
            "a rejected load must leave the baud field untouched"
        );
    }

    /// Same class of bug as the baud-rate case above, for PTT method.
    #[test]
    fn rig_selection_state_load_bookmark_with_unsupported_ptt_is_rejected() {
        let mut state = RigSelectionState {
            model: "Unchanged".to_string(),
            selected_ptt_idx: 1, // Cat
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "OddPtt".to_string(),
                model: "FTdx10".to_string(),
                port: String::new(),
                baud_rate: 9600,
                // Not one of the choices `rig_ptt_methods()` offers.
                ptt_method: pancetta_config::rig::PttMethod::Parallel,
            }],
            ..Default::default()
        };
        let result = state.load_bookmark(0);

        assert!(
            result.is_err(),
            "a bookmark with an unrepresentable PTT method must be rejected outright"
        );
        assert_eq!(state.model, "Unchanged");
        assert!(
            matches!(state.selected_ptt(), pancetta_config::rig::PttMethod::Cat),
            "a rejected load must leave the PTT field untouched"
        );
    }

    /// PAN-357 (AC11): the picker offers only the PTT methods that have a
    /// keying path, in the order Up/Down cycles them, with these labels.
    #[test]
    fn rig_ptt_methods_are_the_implemented_methods() {
        use pancetta_config::rig::PttMethod;
        let methods = rig_ptt_methods();
        assert_eq!(
            methods,
            [
                PttMethod::None,
                PttMethod::Cat,
                PttMethod::SerialRts,
                PttMethod::SerialDtr,
                PttMethod::Cm108,
                PttMethod::Vox,
            ]
        );
        let labels: Vec<&str> = methods.iter().map(crate::presentation::ptt_label).collect();
        assert_eq!(
            labels,
            ["none", "CAT", "serial RTS", "serial DTR", "CM108", "VOX"]
        );
    }

    /// PAN-357: `serial` left the picker's choices, so a bookmark that
    /// stores it is refused whole, like any other unsupported PTT method;
    /// one that stores `serial_rts` loads. PAN-618 brought `vox` back as a
    /// choice (`vox_rig_picker_tests`).
    #[test]
    fn rig_selection_state_load_bookmark_with_serial_is_rejected() {
        use pancetta_config::rig::PttMethod;
        let mut state = RigSelectionState {
            model: "Unchanged".to_string(),
            selected_ptt_idx: 1, // Cat
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "OldPtt".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 9600,
                ptt_method: PttMethod::Serial,
            }],
            ..Default::default()
        };
        let err = state.load_bookmark(0).unwrap_err();
        assert!(
            err.contains("PTT method the picker doesn't support"),
            "{err}"
        );
        assert_eq!(state.model, "Unchanged");
        assert_eq!(state.selected_ptt(), PttMethod::Cat);

        let mut state = RigSelectionState {
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "Rts".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 9600,
                ptt_method: PttMethod::SerialRts,
            }],
            ..Default::default()
        };
        assert_eq!(state.load_bookmark(0), Ok(()));
        assert_eq!(state.selected_ptt_idx, 2);
        assert_eq!(state.selected_ptt(), PttMethod::SerialRts);
    }

    #[test]
    fn rig_selection_state_load_bookmark_out_of_range_is_a_no_op() {
        let mut state = RigSelectionState {
            model: "Unchanged".to_string(),
            ..Default::default()
        };
        assert_eq!(state.load_bookmark(5), Ok(()));
        assert_eq!(state.model, "Unchanged");
    }

    #[tokio::test]
    async fn apply_rig_config_update_seeds_bookmarks() {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            vec!["/dev/ttyUSB0".to_string()],
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            38400,
            pancetta_config::rig::PttMethod::None,
            vec![pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }],
            0,
        );
        assert_eq!(app.rig_selection.bookmarks.len(), 1);
        assert_eq!(app.rig_selection.bookmarks[0].name, "Shack");
    }

    #[tokio::test]
    async fn apply_rig_config_update_preselects_current_values() {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            vec!["/dev/ttyUSB0".to_string(), "/dev/ttyUSB1".to_string()],
            "FTdx10".to_string(),
            "/dev/ttyUSB1".to_string(),
            38400,
            pancetta_config::rig::PttMethod::SerialRts,
            vec![],
            0,
        );
        assert_eq!(app.rig_selection.model, "FTdx10");
        assert_eq!(app.rig_selection.selected_port_idx, 1);
        assert_eq!(app.rig_selection.selected_port(), "/dev/ttyUSB1");
        assert_eq!(app.rig_selection.selected_baud(), 38400);
        assert_eq!(app.rig_selection.selected_ptt_idx, 2);
        assert_eq!(
            app.rig_selection.selected_ptt(),
            pancetta_config::rig::PttMethod::SerialRts
        );
    }

    /// I-2a fix (PAN-59 final review): when the configured port isn't
    /// enumerated at all (rig unplugged, or a `host:port` network-rig spec
    /// `serialport::available_ports()` never lists), the picker must NOT
    /// silently fall back to index 0 of an unrelated enumerated list --
    /// that would preselect some OTHER device, ready to be persisted over
    /// the operator's real port by a bare Enter press. It must prepend the
    /// current value and select it instead.
    #[tokio::test]
    async fn apply_rig_config_update_preserves_unenumerated_current_port() {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            vec!["/dev/ttyUSB0".to_string(), "/dev/ttyUSB1".to_string()],
            "FTdx10".to_string(),
            "remote-rig.example:4532".to_string(), // network rig -- never enumerated
            38400,
            pancetta_config::rig::PttMethod::Cat,
            vec![],
            0,
        );
        assert_eq!(
            app.rig_selection.selected_port(),
            "remote-rig.example:4532",
            "the configured (unenumerated) port must stay selected, not fall back to an \
             unrelated enumerated device"
        );
        assert_eq!(app.rig_selection.selected_port_idx, 0);
        assert!(
            app.rig_selection
                .available_ports
                .contains(&"remote-rig.example:4532".to_string()),
            "the current port must be prepended so it's a selectable option in the list"
        );
    }

    /// PAN-64: when the live rig config has a baud rate outside the
    /// picker's fixed enumerated choices (`RIG_BAUD_RATES`) -- e.g. a
    /// hand-edited `pancetta.toml` with `baud_rate = 230400` -- the
    /// previous `.unwrap_or(1)` fallback substituted 9600 into the index,
    /// permanently losing the true value. `selected_baud()` must still
    /// report the true live value even though it has no representable
    /// index.
    #[tokio::test]
    async fn apply_rig_config_update_preserves_unenumerated_baud_rate() {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            vec![],
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            230_400, // not in RIG_BAUD_RATES
            pancetta_config::rig::PttMethod::None,
            vec![],
            0,
        );
        assert_eq!(
            app.rig_selection.selected_baud(),
            230_400,
            "an unenumerated live baud rate must be preserved, not silently \
             substituted with a default"
        );
    }

    /// PAN-64: same bug, PTT side -- e.g. a hand-edited
    /// `PttMethod::Parallel` (schema-valid, not one of the picker's
    /// choices). Previously substituted with `PttMethod::None`.
    #[tokio::test]
    async fn apply_rig_config_update_preserves_unenumerated_ptt_method() {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            vec![],
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            9600,
            pancetta_config::rig::PttMethod::Parallel,
            vec![],
            0,
        );
        assert!(
            matches!(
                app.rig_selection.selected_ptt(),
                pancetta_config::rig::PttMethod::Parallel
            ),
            "an unenumerated live PTT method must be preserved, not silently \
             substituted with a default"
        );
    }

    /// PAN-64: an operator who sees the true unenumerated value and then
    /// browses the picker (Down) must land on a real enumerated choice
    /// (index 0), not stay stuck on the sentinel or panic.
    #[tokio::test]
    async fn apply_rig_config_update_unenumerated_baud_then_move_down_selects_first_choice() {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            vec![],
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            230_400,
            pancetta_config::rig::PttMethod::None,
            vec![],
            0,
        );
        app.rig_selection.active_field = RigField::Baud;
        app.rig_selection.move_down();
        assert_eq!(app.rig_selection.selected_baud(), RIG_BAUD_RATES[0]);
    }

    fn rig_ports(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn rig_bookmark(name: &str) -> pancetta_config::rig::RigBookmark {
        pancetta_config::rig::RigBookmark {
            name: name.to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: pancetta_config::rig::PttMethod::Cat,
        }
    }

    /// Seed the picker as the startup push does, then open it as the `i`
    /// arm does (visible + committed snapshot), ready for a PAN-60 refresh.
    async fn opened_rig_picker(
        ports: &[&str],
        current_port: &str,
        bookmarks: Vec<pancetta_config::rig::RigBookmark>,
    ) -> App {
        let mut app = fixture_app().await;
        app.apply_rig_config_update(
            rig_ports(ports),
            "FTdx10".to_string(),
            current_port.to_string(),
            38400,
            pancetta_config::rig::PttMethod::Cat,
            bookmarks,
            0,
        );
        app.rig_selection.visible = true;
        app.rig_selection.snapshot_committed();
        app
    }

    /// The operator's PAN-60 mid-edit edit: Model typed to `FTdx1X`, Port
    /// moved to index 1, baud moved down by one.
    fn edit_rig_picker(app: &mut App) {
        app.rig_selection.model = "FTdx1X".to_string();
        app.rig_selection.selected_port_idx = 1;
        app.rig_selection.active_field = RigField::Baud;
        app.rig_selection.move_down();
    }

    /// PAN-60: the refresh sent on `i` lands a frame or two later. If the
    /// operator already started editing, it must take the new port list
    /// without overwriting a single field they chose.
    #[tokio::test]
    async fn apply_rig_config_update_while_editing_keeps_the_form_and_adds_new_ports() {
        let mut app =
            opened_rig_picker(&["/dev/ttyUSB0", "/dev/ttyUSB1"], "/dev/ttyUSB0", vec![]).await;
        edit_rig_picker(&mut app);
        let before = app.rig_selection.clone();

        app.apply_rig_config_update(
            rig_ports(&["/dev/ttyACM0", "/dev/ttyUSB0", "/dev/ttyUSB1"]),
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            38400,
            pancetta_config::rig::PttMethod::Cat,
            vec![],
            0,
        );

        let rs = &app.rig_selection;
        assert_eq!(rs.model, "FTdx1X", "the typed model must survive a refresh");
        assert_eq!(rs.selected_port(), "/dev/ttyUSB1");
        assert_eq!(rs.selected_baud_idx, before.selected_baud_idx);
        assert_eq!(rs.selected_ptt_idx, before.selected_ptt_idx);
        assert_eq!(rs.live_baud_rate, before.live_baud_rate);
        assert_eq!(
            format!("{:?}", rs.live_ptt_method),
            format!("{:?}", before.live_ptt_method)
        );
        assert_eq!(rs.active_field, RigField::Baud);
        assert_eq!(
            rs.available_ports,
            rig_ports(&["/dev/ttyACM0", "/dev/ttyUSB0", "/dev/ttyUSB1"]),
            "the refreshed port list must replace the old one"
        );
    }

    /// PAN-60: the refresh can reorder ports, so the Esc baseline must be
    /// re-found by name -- not left pointing at whatever now sits at the
    /// old index.
    #[tokio::test]
    async fn apply_rig_config_update_while_editing_tracks_the_committed_port_by_name() {
        let mut app =
            opened_rig_picker(&["/dev/ttyUSB0", "/dev/ttyUSB1"], "/dev/ttyUSB0", vec![]).await;
        edit_rig_picker(&mut app);

        app.apply_rig_config_update(
            rig_ports(&["/dev/ttyACM0", "/dev/ttyUSB0", "/dev/ttyUSB1"]),
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            38400,
            pancetta_config::rig::PttMethod::Cat,
            vec![],
            0,
        );
        app.rig_selection.restore_committed(); // Esc

        assert_eq!(
            app.rig_selection.selected_port(),
            "/dev/ttyUSB0",
            "Esc must restore the port the picker opened with, now at a new index"
        );
        assert_eq!(app.rig_selection.selected_port_idx, 1);
        assert_eq!(app.rig_selection.model, "FTdx10");
    }

    /// PAN-60: an operator who picked a port that then vanished from the
    /// refresh (unplugged mid-edit) keeps it selected -- prepended, the way
    /// the I-2a fix keeps an unenumerated configured port -- and the Esc
    /// baseline still resolves by name.
    #[tokio::test]
    async fn apply_rig_config_update_while_editing_keeps_a_vanished_selected_port_selectable() {
        let mut app =
            opened_rig_picker(&["/dev/ttyUSB0", "/dev/ttyUSB1"], "/dev/ttyUSB0", vec![]).await;
        edit_rig_picker(&mut app);

        app.apply_rig_config_update(
            rig_ports(&["/dev/ttyUSB0"]),
            "FTdx10".to_string(),
            "/dev/ttyUSB0".to_string(),
            38400,
            pancetta_config::rig::PttMethod::Cat,
            vec![],
            0,
        );

        assert_eq!(
            app.rig_selection.selected_port(),
            "/dev/ttyUSB1",
            "a port that vanished mid-edit must stay selected, not silently become another"
        );
        assert!(app
            .rig_selection
            .available_ports
            .contains(&"/dev/ttyUSB1".to_string()));
        app.rig_selection.restore_committed();
        assert_eq!(app.rig_selection.selected_port(), "/dev/ttyUSB0");
    }

    /// PAN-60: an open F2/F3 sub-overlay counts as editing even with no
    /// field changed. The refresh replaces bookmarks (clamping the overlay
    /// selection, as `RigBookmarksUpdate` does) and leaves the form alone.
    #[tokio::test]
    async fn apply_rig_config_update_with_bookmark_overlay_open_keeps_the_form_and_clamps_the_selection(
    ) {
        let mut app = opened_rig_picker(
            &["/dev/ttyUSB0"],
            "/dev/ttyUSB0",
            vec![rig_bookmark("A"), rig_bookmark("B"), rig_bookmark("C")],
        )
        .await;
        app.rig_selection.bookmark_overlay_visible = true;
        app.rig_selection.selected_bookmark_idx = 2;

        app.apply_rig_config_update(
            rig_ports(&["/dev/ttyUSB0"]),
            "IC-7300".to_string(),
            "/dev/ttyUSB0".to_string(),
            38400,
            pancetta_config::rig::PttMethod::Cat,
            vec![rig_bookmark("A")],
            0,
        );

        assert_eq!(
            app.rig_selection.model, "FTdx10",
            "a refresh landing while a bookmark overlay is open must not touch the form"
        );
        assert_eq!(app.rig_selection.bookmarks.len(), 1);
        assert_eq!(app.rig_selection.selected_bookmark_idx, 0);
        assert!(app.rig_selection.bookmark_overlay_visible);
    }

    /// PAN-60: an open but untouched picker takes the refresh in full, so a
    /// reopen shows what the coordinator really holds (e.g. after a switch
    /// it refused, or one applied while the picker was closed).
    #[tokio::test]
    async fn apply_rig_config_update_on_an_untouched_open_form_adopts_fresh_values() {
        let mut app =
            opened_rig_picker(&["/dev/ttyUSB0", "/dev/ttyUSB1"], "/dev/ttyUSB0", vec![]).await;

        app.apply_rig_config_update(
            rig_ports(&["/dev/ttyUSB0", "/dev/ttyUSB1"]),
            "IC-7300".to_string(),
            "/dev/ttyUSB1".to_string(),
            38400,
            pancetta_config::rig::PttMethod::Cat,
            vec![],
            0,
        );

        let rs = &app.rig_selection;
        assert_eq!(rs.model, "IC-7300");
        assert_eq!(rs.selected_port(), "/dev/ttyUSB1");
        assert_eq!(rs.committed_model, "IC-7300");
        assert_eq!(rs.committed_port_idx, 1);
    }

    /// PAN-60: with the picker closed nothing is in progress, so the
    /// update is applied in full exactly as before -- even if the fields
    /// differ from the committed snapshot.
    #[tokio::test]
    async fn apply_rig_config_update_while_closed_replaces_everything() {
        let mut app =
            opened_rig_picker(&["/dev/ttyUSB0", "/dev/ttyUSB1"], "/dev/ttyUSB0", vec![]).await;
        edit_rig_picker(&mut app);
        app.rig_selection.visible = false;

        app.apply_rig_config_update(
            rig_ports(&["/dev/ttyUSB0", "/dev/ttyUSB1"]),
            "IC-7300".to_string(),
            "/dev/ttyUSB0".to_string(),
            19200,
            pancetta_config::rig::PttMethod::SerialRts,
            vec![rig_bookmark("A")],
            0,
        );

        let rs = &app.rig_selection;
        assert_eq!(rs.model, "IC-7300");
        assert_eq!(rs.selected_port(), "/dev/ttyUSB0");
        assert_eq!(rs.selected_baud(), 19200);
        assert_eq!(
            rs.selected_ptt(),
            pancetta_config::rig::PttMethod::SerialRts
        );
        assert_eq!(rs.committed_model, "IC-7300");
        assert_eq!(rs.bookmarks.len(), 1);
    }

    /// I-3 fix (PAN-59 final review): pressing Esc after an abandoned edit
    /// must restore the modal's live fields from the committed snapshot,
    /// not merely hide the modal -- otherwise a LATER, unrelated Enter
    /// press picks up the abandoned edit. Exercised here at the
    /// `RigSelectionState` level (the `i`/Esc/Enter key wiring is covered
    /// separately in `pancetta-tui/src/tui_runner.rs`).
    #[test]
    fn rig_selection_restore_committed_undoes_an_abandoned_edit() {
        let mut state = RigSelectionState {
            model: "FTdx10".to_string(),
            selected_port_idx: 1,
            selected_baud_idx: 2,
            selected_ptt_idx: 1,
            ..Default::default()
        };
        state.snapshot_committed(); // modal "opens" here

        // Operator types garbage into the model field, then abandons the
        // edit.
        state.model = "garbage".to_string();
        state.selected_port_idx = 0;

        state.restore_committed(); // Esc

        assert_eq!(state.model, "FTdx10");
        assert_eq!(state.selected_port_idx, 1);
        assert_eq!(state.selected_baud_idx, 2);
        assert_eq!(state.selected_ptt_idx, 1);
    }

    // === Callers panel ===================================================

    #[test]
    fn classify_caller_reply_smart_defaults() {
        use pancetta_core::ResponseStep as RS;
        let our = "K5ARH";
        // Their CQ → grid.
        assert_eq!(classify_caller_reply("CQ K9ZZ EM12", our), RS::Grid);
        // Bare directed call → report.
        assert_eq!(classify_caller_reply("K5ARH K9ZZ", our), RS::Report);
        // Grid reply → report.
        assert_eq!(classify_caller_reply("K5ARH K9ZZ FN42", our), RS::Report);
        // Signal report → report-ack.
        assert_eq!(classify_caller_reply("K5ARH K9ZZ -12", our), RS::ReportAck);
        assert_eq!(classify_caller_reply("K5ARH K9ZZ +05", our), RS::ReportAck);
        // R-report → RR73.
        assert_eq!(classify_caller_reply("K5ARH K9ZZ R-12", our), RS::Rr73);
        // Close tokens → 73.
        assert_eq!(
            classify_caller_reply("K5ARH K9ZZ RR73", our),
            RS::SeventyThree
        );
        assert_eq!(
            classify_caller_reply("K5ARH K9ZZ RRR", our),
            RS::SeventyThree
        );
        assert_eq!(
            classify_caller_reply("K5ARH K9ZZ 73", our),
            RS::SeventyThree
        );
        // Garbage → grid.
        assert_eq!(classify_caller_reply("???", our), RS::Grid);
    }

    #[test]
    fn third_party_exchange_participants_matches_qso_logic() {
        let our = "K5ARH";
        // Third-party exchange: both participants returned.
        let p = third_party_exchange_participants("JA1ABC W1XYZ -12", our);
        assert_eq!(p, vec!["JA1ABC".to_string(), "W1XYZ".to_string()]);
        // RR73 close also counts as an exchange.
        assert_eq!(
            third_party_exchange_participants("JA1ABC W1XYZ RR73", our).len(),
            2
        );
        // Grid reply is not yet a committed exchange.
        assert!(third_party_exchange_participants("JA1ABC W1XYZ FN42", our).is_empty());
        // CQ is not an exchange.
        assert!(third_party_exchange_participants("CQ JA1ABC PM95", our).is_empty());
        // Involving us → our own traffic, not third-party.
        assert!(third_party_exchange_participants("K5ARH JA1ABC -12", our).is_empty());
        assert!(third_party_exchange_participants("JA1ABC K5ARH R-12", our).is_empty());
    }

    #[tokio::test]
    async fn displayed_callers_dedups_newest_first() {
        let mut app = fixture_app().await;
        // Two directed-at-us decodes from K9ZZ (older then newer) + one from W1XYZ.
        let mut older = fixture_view_directed("K9ZZ", -10);
        older.timestamp = UtcTimestamp::now() - SignedDuration::from_secs(30);
        older.message = "K5ARH K9ZZ -15".to_string();
        let newer = {
            let mut v = fixture_view_directed("K9ZZ", -5);
            v.message = "K5ARH K9ZZ R-10".to_string();
            v
        };
        let other = fixture_view_directed("W1XYZ", -8);
        let non_directed = fixture_view("NOTME", 0);

        app.add_decoded_message(older).await.unwrap();
        app.add_decoded_message(other).await.unwrap();
        app.add_decoded_message(newer).await.unwrap();
        app.add_decoded_message(non_directed).await.unwrap();

        let callers = app.displayed_callers();
        // Two unique callers (K9ZZ deduped), non-directed excluded.
        assert_eq!(callers.len(), 2);
        // K9ZZ's row is the NEWER decode (R-10), and it's newest-first.
        assert_eq!(callers[0].call_sign.as_deref(), Some("K9ZZ"));
        assert_eq!(callers[0].message, "K5ARH K9ZZ R-10");
    }

    /// PAN-23: the unresolved-hash placeholder `"<...>"` must never surface
    /// as a selectable Caller. PAN-16 (#249) filtered it out of the
    /// DX-Hunter list's underlying `dx_stations` store, but a Codex round-2
    /// review of that PR flagged that `displayed_callers`/`selected_caller`
    /// were NOT covered by the same filter — they read directly from
    /// `decoded_messages`, which deliberately still retains the placeholder
    /// decode for logs/QSO context. Production logs (2026-08-20..22) show
    /// the gap firing for real: an operator selected `"<...>"` from the
    /// Callers panel and pancetta tried (and failed) to transmit to it.
    #[tokio::test]
    async fn displayed_callers_excludes_unresolved_hash_placeholder() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();

        let placeholder = fixture_view_directed("<...>", -10);
        let real = fixture_view_directed("K9ZZ", -8);
        app.add_decoded_message(placeholder).await.unwrap();
        app.add_decoded_message(real).await.unwrap();

        let callers = app.displayed_callers();
        assert!(
            !callers
                .iter()
                .any(|m| m.call_sign.as_deref() == Some("<...>")),
            "unresolved hash placeholder must never appear in displayed_callers"
        );
        assert_eq!(callers.len(), 1);
        assert_eq!(callers[0].call_sign.as_deref(), Some("K9ZZ"));

        // selected_caller() derives from displayed_callers(), so with the
        // placeholder filtered, the cursor at index 0 resolves to the real
        // caller, never the placeholder.
        app.callers_scroll = 0;
        assert_eq!(
            app.selected_caller().and_then(|m| m.call_sign.as_deref()),
            Some("K9ZZ")
        );

        // The decode itself must still be retained in decoded_messages for
        // logs/QSO context (mirrors PAN-16's dx_stations behavior).
        assert!(
            app.decoded_messages
                .iter()
                .any(|m| m.call_sign.as_deref() == Some("<...>")),
            "the decode itself must still be retained for logs/QSO context"
        );
    }

    #[tokio::test]
    async fn is_caller_busy_detects_third_party_exchange() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();
        // A third-party exchange decode (JA1ABC mid-QSO with W1XYZ).
        let mut tp = fixture_view("JA1ABC", -10);
        tp.message = "W1XYZ JA1ABC -12".to_string();
        app.add_decoded_message(tp).await.unwrap();
        assert!(app.is_caller_busy("JA1ABC"));
        assert!(app.is_caller_busy("W1XYZ"));
        assert!(!app.is_caller_busy("K9ZZ"));
    }

    /// PAN-330 AC2: a prefix-portable decode the relay marked directed at
    /// us surfaces the caller (DL1ABC) in the eligible Callers list.
    #[tokio::test]
    async fn prefix_portable_caller_visible() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();
        // The relay-produced directed flag for `EA8/K5ARH DL1ABC -10`.
        let mut v = fixture_view("DL1ABC", -10);
        v.is_directed_at_us = true;
        v.message = "EA8/K5ARH DL1ABC -10".to_string();
        app.add_decoded_message(v).await.unwrap();

        let callers = app.displayed_callers();
        assert_eq!(
            callers
                .iter()
                .map(|m| m.call_sign.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("DL1ABC")],
            "prefix-portable directed decode must surface its caller"
        );
        // And it is not flagged busy (nobody is mid-third-party-exchange).
        assert!(!app.is_caller_busy("DL1ABC"));
        // A non-directed decode never becomes a caller row.
        let mut plain = fixture_view("W2XYZ", -10);
        plain.message = "CQ W2XYZ FN42".to_string();
        app.add_decoded_message(plain).await.unwrap();
        assert!(app
            .displayed_callers()
            .iter()
            .all(|m| m.call_sign.as_deref() != Some("W2XYZ")));
    }

    /// PAN-330 AC5: the TUI busy detector classifies committed payloads
    /// through the same core function as pancetta-qso (parity with
    /// `pancetta_qso::autonomous`'s table).
    #[tokio::test]
    async fn committed_exchange_payload_table() {
        for payload in ["-12", "+05", "R-12", "R+05", "RR73", "RRR", "73", "rr73"] {
            let mut app = fixture_app().await;
            app.station_info.call_sign = "K5ARH".to_string();
            let mut v = fixture_view("JA1ABC", -10);
            v.message = format!("W1XYZ JA1ABC {payload}");
            app.add_decoded_message(v).await.unwrap();
            assert!(
                app.is_caller_busy("JA1ABC"),
                "expected busy for {payload:?}"
            );
        }
        for payload in ["FN42", "ZZ99", "12", "-", "+", "R", "RR7", "-12x"] {
            let mut app = fixture_app().await;
            app.station_info.call_sign = "K5ARH".to_string();
            let mut v = fixture_view("JA1ABC", -10);
            v.message = format!("W1XYZ JA1ABC {payload}");
            app.add_decoded_message(v).await.unwrap();
            assert!(
                !app.is_caller_busy("JA1ABC"),
                "expected not busy for {payload:?}"
            );
        }
    }

    // === UX audit Batch 1: callsign-pinned cursors ====================

    /// Selecting a DX-Hunter station then having a higher-priority spot
    /// arrive must keep the cursor on the operator's chosen callsign, not
    /// slide it to whatever sorts to the same row.
    #[tokio::test]
    async fn dx_hunter_cursor_pins_to_callsign_across_resort() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;

        // Two local decodes; both worked_before=false, same priority. Order is
        // by the stable comparator (snr desc then call asc). Add LOWPRI first.
        app.add_decoded_message(fixture_view("AA1AA", -15))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("BB2BB", -15))
            .await
            .unwrap();

        // Select whichever station is at row 1.
        let displayed = app.displayed_dx_stations();
        assert_eq!(displayed.len(), 2);
        let chosen = displayed[1].call_sign.clone();
        app.dx_hunter_scroll = 1;
        app.repin_dx_hunter();

        // A NEW higher-SNR station arrives — it sorts to the top, shifting rows.
        app.add_decoded_message(fixture_view("CC3CC", 10))
            .await
            .unwrap();

        // The cursor must still resolve to the operator's chosen callsign.
        let (sel, _, _) = app.get_selected_station().expect("a station selected");
        assert_eq!(sel, chosen, "DX-Hunter cursor must stay on pinned callsign");
    }

    /// Direct DX-Hunter analog of the Band Activity scroll-bump-on-push fix:
    /// with the operator scrolled DOWN (`dx_hunter_scroll > 0`), a new decode
    /// that sorts ABOVE the selection (shifting existing rows down by one)
    /// must not slide the highlight onto the freshly-arrived station. The
    /// callsign-pin mechanism re-derives `dx_hunter_scroll` from the pinned
    /// callsign after the list mutation, so the underlying scroll index
    /// advances in lock-step (the equivalent of Band Activity's `+= 1` bump),
    /// keeping the operator on the same logical row.
    #[tokio::test]
    async fn dx_hunter_scroll_index_tracks_pinned_row_on_new_top_arrival() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::DxHunter;

        // Three decodes, ascending SNR so display order (snr desc) is
        // CC3CC, BB2BB, AA1AA top-to-bottom.
        app.add_decoded_message(fixture_view("AA1AA", -15))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("BB2BB", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("CC3CC", -5))
            .await
            .unwrap();

        // Operator scrolls down to row 1 (BB2BB) and pins it.
        let displayed = app.displayed_dx_stations();
        assert_eq!(
            displayed
                .iter()
                .map(|s| s.call_sign.as_str())
                .collect::<Vec<_>>(),
            vec!["CC3CC", "BB2BB", "AA1AA"]
        );
        let chosen = displayed[1].call_sign.clone();
        assert_eq!(chosen, "BB2BB");
        app.dx_hunter_scroll = 1;
        app.repin_dx_hunter();

        // A NEW highest-SNR station arrives and sorts to the very top, pushing
        // every existing row (including the selection) down by one.
        app.add_decoded_message(fixture_view("ZZ9ZZ", 20))
            .await
            .unwrap();

        // The scroll index must have advanced 1 → 2 so it still points at the
        // pinned callsign — never at the freshly-arrived ZZ9ZZ at row 0.
        let displayed = app.displayed_dx_stations();
        assert_eq!(displayed[0].call_sign, "ZZ9ZZ", "new spot sorts to top");
        assert_eq!(
            app.dx_hunter_scroll, 2,
            "scroll index must bump to keep the highlight on the pinned row"
        );
        let (sel, _, _) = app.get_selected_station().expect("a station selected");
        assert_eq!(
            sel, chosen,
            "highlight stays on the operator's chosen station"
        );
    }

    /// A new caller arriving at row 0 must not shift the operator's selection
    /// off the caller they had pinned.
    #[tokio::test]
    async fn callers_cursor_pins_across_new_arrival() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();
        app.active_panel = ActivePanel::Callers;

        app.add_decoded_message(fixture_view_directed("AA1AA", -10))
            .await
            .unwrap();
        // Single caller selected at row 0.
        app.clamp_callers_selection();
        assert_eq!(
            app.selected_caller()
                .and_then(|m| m.call_sign.clone())
                .as_deref(),
            Some("AA1AA")
        );

        // A new caller arrives — newest-first puts it at row 0.
        app.add_decoded_message(fixture_view_directed("BB2BB", -8))
            .await
            .unwrap();

        // The selection must still be the originally-pinned caller.
        assert_eq!(
            app.selected_caller()
                .and_then(|m| m.call_sign.clone())
                .as_deref(),
            Some("AA1AA"),
            "Callers cursor must stay on pinned callsign across list growth"
        );
    }

    /// When the pinned caller leaves the list, the cursor clamps to bounds and
    /// the reply override resets (new pinned callsign).
    #[tokio::test]
    async fn callers_cursor_falls_back_when_pinned_call_gone() {
        let mut app = fixture_app().await;
        app.station_info.call_sign = "K5ARH".to_string();
        app.active_panel = ActivePanel::Callers;
        app.add_decoded_message(fixture_view_directed("AA1AA", -10))
            .await
            .unwrap();
        app.clamp_callers_selection();
        // Pin to AA1AA, set an override.
        app.caller_reply_override = Some(pancetta_core::ResponseStep::Rr73);
        app.caller_override_for = Some("AA1AA".to_string());

        // Wipe the list (simulating the caller aging out) and add a different one.
        app.decoded_messages.clear();
        app.add_decoded_message(fixture_view_directed("ZZ9ZZ", -5))
            .await
            .unwrap();

        // Cursor clamps; pin + override reset to the new caller's default.
        assert_eq!(
            app.selected_caller()
                .and_then(|m| m.call_sign.clone())
                .as_deref(),
            Some("ZZ9ZZ")
        );
        assert!(
            app.caller_reply_override.is_none(),
            "override resets when pinned callsign changes"
        );
    }

    // === Item 1: context-aware Space ======================================

    /// A directed-at-us decode from `call` carrying `payload` as the 3rd token
    /// (`<us> <them> <payload>`).
    fn fixture_view_directed_payload(call: &str, payload: &str, snr: i32) -> DecodedMessageView {
        let mut v = fixture_view(call, snr);
        v.is_directed_at_us = true;
        v.message = format!("K5ARH {} {}", call, payload);
        v
    }

    /// Space on a station that last sent us RR73 must REPLY at the 73 step
    /// (`SpaceAction::Reply { step: SeventyThree }`) — the core on-air bug fix
    /// (operator pressed Space to send 73, got their grid instead).
    #[tokio::test]
    async fn space_replies_seventy_three_to_rr73_sender() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        // VB7F repeatedly sending us RR73 (never copied our 73).
        app.add_decoded_message(fixture_view_directed_payload("VB7F", "RR73", -8))
            .await
            .unwrap();
        app.band_activity_scroll = 0;

        let action = app.resolve_space_action().expect("station selectable");
        match action {
            SpaceAction::Reply { callsign, step, .. } => {
                assert_eq!(callsign, "VB7F");
                assert_eq!(step, pancetta_core::ResponseStep::SeventyThree);
            }
            other => panic!("expected Reply(SeventyThree), got {:?}", other),
        }
    }

    /// Space on a pure CQer (nothing directed at us) keeps the historical
    /// behavior: `SpaceAction::Call` (answer their CQ with our grid).
    #[tokio::test]
    async fn space_calls_pure_cqer() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        // Only a CQ from this station — never directed at us.
        app.add_decoded_message(fixture_view("DL5XYZ", -3))
            .await
            .unwrap();
        app.band_activity_scroll = 0;

        let action = app.resolve_space_action().expect("station selectable");
        match action {
            SpaceAction::Call { callsign, .. } => assert_eq!(callsign, "DL5XYZ"),
            other => panic!("expected Call, got {:?}", other),
        }
    }

    /// Fix round 2 (operator-confirmed 2026-07-03): Space must NOT return a
    /// `Call` (fresh-initiation/supersede) for a station that already has a
    /// live QSO (`is_engaged`), even when the focus is resolved from a panel
    /// OTHER than QSO Status (here, Band Activity) — the guard is keyed off
    /// the callsign's engagement, not which panel it was focused from.
    /// `resolve_space_action` returns `None`, same as "nothing selected".
    #[tokio::test]
    async fn space_blocks_call_for_an_engaged_station_seen_in_band_activity() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        // DL5XYZ is calling CQ (nothing directed at us) but we already have a
        // live QSO with them (e.g. a concurrent multi-TX stream on another
        // slot) — Space here must not re-initiate/supersede it.
        app.add_decoded_message(fixture_view("DL5XYZ", -3))
            .await
            .unwrap();
        app.band_activity_scroll = 0;
        app.active_qsos = vec![fixture_banner("DL5XYZ", "Calling", None)];

        assert!(app.is_engaged("DL5XYZ"));
        assert!(app.last_directed_at_us_from("DL5XYZ").is_none());
        assert!(
            app.resolve_space_action().is_none(),
            "Space must be a no-op for an already-engaged station with no \
             pending directed-at-us reply"
        );
    }

    /// Space classifies each directed payload at the right rung: their grid →
    /// Report, their report → ReportAck, their R-report → Rr73, their RR73 → 73.
    #[tokio::test]
    async fn space_reply_step_tracks_their_last_message() {
        for (payload, expect) in [
            ("FN42", pancetta_core::ResponseStep::Report),
            ("-12", pancetta_core::ResponseStep::ReportAck),
            ("R-05", pancetta_core::ResponseStep::Rr73),
            ("73", pancetta_core::ResponseStep::SeventyThree),
        ] {
            let mut app = fixture_app().await;
            app.active_panel = ActivePanel::BandActivity;
            app.add_decoded_message(fixture_view_directed_payload("K9XYZ", payload, -10))
                .await
                .unwrap();
            app.band_activity_scroll = 0;
            match app.resolve_space_action().expect("selectable") {
                SpaceAction::Reply { step, .. } => assert_eq!(
                    step, expect,
                    "payload {payload:?} should classify to {expect:?}"
                ),
                other => panic!("payload {payload:?} expected Reply, got {other:?}"),
            }
        }
    }

    /// Space uses the MOST-RECENT directed message: an earlier report followed
    /// by a later RR73 from the same station resolves to the 73 step.
    #[tokio::test]
    async fn space_uses_most_recent_directed_message() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        app.add_decoded_message(fixture_view_directed_payload("VB7F", "-10", -8))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed_payload("VB7F", "RR73", -8))
            .await
            .unwrap();
        app.band_activity_scroll = 0;
        match app.resolve_space_action().expect("selectable") {
            SpaceAction::Reply { step, .. } => {
                assert_eq!(step, pancetta_core::ResponseStep::SeventyThree)
            }
            other => panic!("expected Reply(SeventyThree), got {other:?}"),
        }
    }

    // === Item 3: band-switch clear + 10-min restore =======================

    /// A band switch clears the Band Activity, Callers (both derive from
    /// `decoded_messages`) and DX Hunter lists, and resets their cursors.
    #[tokio::test]
    async fn band_switch_clears_all_lists() {
        let mut app = fixture_app().await;
        app.add_decoded_message(fixture_view_directed("AA1AA", -5))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("BB2BB", -3))
            .await
            .unwrap();
        app.dx_hunter_scroll = 1;
        app.callers_scroll = 0;
        assert!(!app.decoded_messages.is_empty());
        assert!(!app.dx_stations.is_empty());

        app.band_up();

        assert!(app.decoded_messages.is_empty(), "decodes cleared");
        assert!(app.dx_stations.is_empty(), "DX list cleared");
        assert!(app.displayed_callers().is_empty(), "Callers cleared");
        assert_eq!(app.band_activity_scroll, 0);
        assert_eq!(app.dx_hunter_scroll, 0);
        assert_eq!(app.callers_scroll, 0);
    }

    /// Manual band-change is mode-aware: in FT4 mode, `apply_band_selection`
    /// resolves the dial via `pancetta_core::Band::dial_for(true)` (the same
    /// call the autonomous ChangeBand handler already uses) rather than
    /// always using the TUI's own FT8 band table.
    #[tokio::test]
    async fn apply_band_selection_uses_ft4_dial_when_mode_is_ft4() {
        let mut app = fixture_app().await;
        app.station_info.mode = "FT4".to_string();
        // Land on 20M, which has a standard FT4 sub-band.
        let idx = app
            .config
            .bands
            .bands
            .iter()
            .position(|b| b.name == "20M")
            .expect("20M band must exist in default config");
        app.current_band_index = idx;
        let dial_hz = app.apply_band_selection(None);
        assert_eq!(dial_hz, 14_080_000); // pancetta_core::Band::Band20m.ft4_frequency()
    }

    /// Regression: the default (FT8) mode must be byte-identical to before —
    /// the mode-aware dial resolution must not perturb the FT8 path.
    #[tokio::test]
    async fn apply_band_selection_ft8_unaffected_by_mode_field() {
        let mut app = fixture_app().await;
        assert_eq!(app.station_info.mode, "FT8");
        let idx = app
            .config
            .bands
            .bands
            .iter()
            .position(|b| b.name == "20M")
            .unwrap();
        app.current_band_index = idx;
        let expected_ft8_frequency = app.config.bands.bands[idx].ft8_frequency;
        let dial_hz = app.apply_band_selection(None);
        assert_eq!(dial_hz, 14_074_000); // unchanged FT8 dial
                                         // operating_frequency must be the band's own float, assigned
                                         // directly (no u64-Hz round-trip) — exact equality, not just
                                         // numerically-equal-by-coincidence for the default config's values.
        assert_eq!(
            app.station_info.operating_frequency, expected_ft8_frequency,
            "FT8 operating_frequency must be assigned directly from band.ft8_frequency"
        );
    }

    /// Returning to a band within the 10-minute TTL restores its Callers (and
    /// DX) list and surfaces a "restored N callers" status.
    #[tokio::test]
    async fn band_return_within_ttl_restores_callers() {
        let mut app = fixture_app().await;
        app.add_decoded_message(fixture_view_directed("AA1AA", -5))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed("CC3CC", -7))
            .await
            .unwrap();
        assert_eq!(app.displayed_callers().len(), 2);

        app.band_up(); // leave 20M (snapshot stashed), lists cleared
        assert!(app.displayed_callers().is_empty());

        app.band_down(); // back to 20M within TTL → restore

        assert_eq!(
            app.displayed_callers().len(),
            2,
            "callers restored on return within TTL"
        );
        assert!(
            app.status_message().contains("restored") && app.status_message().contains("2 caller"),
            "restore should be visible in status: {:?}",
            app.status_message()
        );
    }

    /// PAN-23 round-4 (Codex review of #283): the "restored N caller(s)"
    /// status must count only what the Callers panel will actually show on
    /// return — the unresolved-hash placeholder `"<...>"` is excluded from
    /// `displayed_callers()` (PAN-23 round 1), so `directed_caller_count`
    /// (which phrases this status) must apply the identical exclusion.
    /// Without it, a cached snapshot containing a directed `"<...>"` decode
    /// among real callers could report "restored 3 callers" while only 2
    /// rows actually render.
    #[tokio::test]
    async fn band_return_restored_caller_count_excludes_unresolved_hash_placeholder() {
        let mut app = fixture_app().await;
        app.add_decoded_message(fixture_view_directed("AA1AA", -5))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed("CC3CC", -7))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed("<...>", -9))
            .await
            .unwrap();
        // Precondition: the placeholder decode is retained (for logs/QSO
        // context) but never rendered as a Caller.
        assert_eq!(app.displayed_callers().len(), 2);

        app.band_up(); // leave 20M (snapshot stashed, including the placeholder)
        app.band_down(); // back to 20M within TTL → restore

        assert_eq!(
            app.displayed_callers().len(),
            2,
            "the placeholder must still be excluded from the restored Callers panel"
        );
        assert!(
            app.status_message().contains("restored") && app.status_message().contains("2 caller"),
            "restored-count status must match the displayed rows (2), not the raw \
             directed-decode count (3, which would wrongly include the placeholder): {:?}",
            app.status_message()
        );
        assert!(
            !app.status_message().contains("3 caller"),
            "restored-count status must never count the unresolved hash \
             placeholder as a caller: {:?}",
            app.status_message()
        );
    }

    /// A snapshot older than the 10-minute TTL is dropped — returning to that
    /// band starts fresh (no restore).
    #[tokio::test]
    async fn band_return_after_ttl_starts_fresh() {
        let mut app = fixture_app().await;
        app.add_decoded_message(fixture_view_directed("AA1AA", -5))
            .await
            .unwrap();

        app.band_up(); // stash 20M snapshot

        // Age the stashed snapshot past the TTL.
        let twenty_m = app.config.bands.bands[5].name.clone();
        assert_eq!(twenty_m, "20M");
        if let Some(snap) = app.band_cache.get_mut(&twenty_m) {
            snap.captured_at =
                UtcTimestamp::now() - SignedDuration::from_secs(App::BAND_CACHE_TTL_SECS + 60);
        } else {
            panic!("20M snapshot should have been cached");
        }

        app.band_down(); // back to 20M, but snapshot is stale

        assert!(
            app.displayed_callers().is_empty(),
            "stale snapshot must not restore"
        );
        assert!(
            !app.status_message().contains("restored"),
            "no restore status for stale snapshot: {:?}",
            app.status_message()
        );
    }

    /// The band cache is bounded: hopping across more than `BAND_CACHE_MAX`
    /// bands never grows the cache past the cap.
    #[tokio::test]
    async fn band_cache_is_bounded() {
        let mut app = fixture_app().await;
        for _ in 0..(App::BAND_CACHE_MAX + 4) {
            // Each band gets a decode so a snapshot is actually stashed.
            app.add_decoded_message(fixture_view_directed("AA1AA", -5))
                .await
                .unwrap();
            app.band_up();
        }
        assert!(
            app.band_cache.len() <= App::BAND_CACHE_MAX,
            "band cache exceeded cap: {}",
            app.band_cache.len()
        );
    }

    #[test]
    fn parse_mhz_to_hz_accepts_and_rejects() {
        assert_eq!(super::parse_mhz_to_hz("14.085"), Some(14_085_000));
        assert_eq!(super::parse_mhz_to_hz("7.074"), Some(7_074_000));
        assert_eq!(super::parse_mhz_to_hz("14"), Some(14_000_000));
        assert_eq!(super::parse_mhz_to_hz("  14.085  "), Some(14_085_000));
        assert_eq!(super::parse_mhz_to_hz(""), None);
        assert_eq!(super::parse_mhz_to_hz("abc"), None);
        assert_eq!(super::parse_mhz_to_hz("14.0.0"), None);
        assert_eq!(super::parse_mhz_to_hz("-5"), None);
    }

    #[test]
    fn tx_rf_out_of_band_plan_region2_flags_only_out_of_band() {
        // Region 2 falls back to the unchanged global table, so this
        // reproduces the exact pre-region-awareness behavior.
        let band_plan = pancetta_config::BandPlanConfig {
            region: 2,
            custom_bands: Default::default(),
            edge_warnings: true,
        };
        assert!(!super::tx_rf_out_of_band_plan(
            14_074_000 + 1_500,
            &band_plan
        )); // 20m
        assert!(!super::tx_rf_out_of_band_plan(28_500_000, &band_plan)); // 10m
        assert!(super::tx_rf_out_of_band_plan(15_000_000, &band_plan)); // between 20m and 17m
        assert!(super::tx_rf_out_of_band_plan(100_000_000, &band_plan)); // nowhere near a ham band
    }

    #[test]
    fn tx_rf_out_of_band_plan_respects_edge_warnings_toggle() {
        let band_plan = pancetta_config::BandPlanConfig {
            region: 2,
            custom_bands: Default::default(),
            edge_warnings: false,
        };
        // 15 MHz is between bands (out of band under any region) -- but the
        // toggle being off must suppress the warning regardless.
        assert!(!super::tx_rf_out_of_band_plan(15_000_000, &band_plan));
    }

    #[test]
    fn tx_rf_out_of_band_plan_is_region_aware() {
        let region1 = pancetta_config::BandPlanConfig {
            region: 1,
            custom_bands: Default::default(),
            edge_warnings: true,
        };
        let region2 = pancetta_config::BandPlanConfig {
            region: 2,
            custom_bands: Default::default(),
            edge_warnings: true,
        };
        // 7.25 MHz: in-band for Region 2 (US-shaped 40m), out-of-band for Region 1
        // (international broadcast band there).
        assert!(!super::tx_rf_out_of_band_plan(7_250_000, &region2));
        assert!(super::tx_rf_out_of_band_plan(7_250_000, &region1));
    }

    #[test]
    fn tx_rf_out_of_band_plan_invalid_region_falls_back_to_global_table() {
        let bogus_region = pancetta_config::BandPlanConfig {
            region: 9, // invalid -- IaruRegion::from_u8 returns None
            custom_bands: Default::default(),
            edge_warnings: true,
        };
        // Must not panic; must fall back to the existing global-table behavior
        // (7.25 MHz is in-band under the global/Region-2-shaped table).
        assert!(!super::tx_rf_out_of_band_plan(7_250_000, &bogus_region));
    }

    #[test]
    fn tx_rf_out_of_band_plan_custom_bands_override_wins() {
        use pancetta_config::{BandDefinition, BandType, FrequencyRange};
        let mut custom_bands = std::collections::HashMap::new();
        custom_bands.insert(
            "40m".to_string(),
            BandDefinition {
                name: "40m".to_string(),
                ranges: vec![FrequencyRange {
                    start: 7_000_000,
                    end: 7_100_000,
                    modes: vec![],
                }],
                default_mode: "FT8".to_string(),
                band_type: BandType::Hf,
            },
        );
        let with_override = pancetta_config::BandPlanConfig {
            region: 2, // Region 2's global 40m would allow 7.25 MHz, but the custom override doesn't
            custom_bands,
            edge_warnings: true,
        };
        assert!(super::tx_rf_out_of_band_plan(7_250_000, &with_override));
        assert!(!super::tx_rf_out_of_band_plan(7_050_000, &with_override));
    }

    /// PAN-208: 20m carved into two custom ranges with a 20 Hz gap.
    fn gapped_20m_plan(ranges: &[(u64, u64)]) -> pancetta_config::BandPlanConfig {
        use pancetta_config::{BandDefinition, BandType, FrequencyRange};
        let mut custom_bands = std::collections::HashMap::new();
        custom_bands.insert(
            "20m".to_string(),
            BandDefinition {
                name: "20m".to_string(),
                ranges: ranges
                    .iter()
                    .map(|&(start, end)| FrequencyRange {
                        start,
                        end,
                        modes: vec![],
                    })
                    .collect(),
                default_mode: "FT8".to_string(),
                band_type: BandType::Hf,
            },
        );
        pancetta_config::BandPlanConfig {
            region: 2,
            custom_bands,
            edge_warnings: true,
        }
    }

    #[test]
    fn tx_interval_out_of_band_plan_requires_one_custom_range() {
        let plan = gapped_20m_plan(&[(14_070_000, 14_071_000), (14_071_020, 14_072_000)]);
        // Each edge is in some range, but no single range holds both.
        assert!(!super::tx_rf_out_of_band_plan(14_070_990, &plan));
        assert!(!super::tx_rf_out_of_band_plan(14_071_034, &plan));
        assert!(super::tx_interval_out_of_band_plan(
            14_070_990, 14_071_034, &plan
        ));
        // Wholly inside the second range.
        assert!(!super::tx_interval_out_of_band_plan(
            14_071_100, 14_071_144, &plan
        ));
        // Range edges are inclusive, as in the point check.
        assert!(!super::tx_interval_out_of_band_plan(
            14_070_990, 14_071_000, &plan
        ));
    }

    #[test]
    fn tx_interval_out_of_band_plan_respects_edge_warnings_toggle() {
        let mut plan = gapped_20m_plan(&[(14_070_000, 14_071_000), (14_071_020, 14_072_000)]);
        plan.edge_warnings = false;
        assert!(!super::tx_interval_out_of_band_plan(
            14_070_990, 14_071_034, &plan
        ));
    }

    #[test]
    fn tx_interval_out_of_band_plan_region_fallback_checks_the_top_edge() {
        let plan = pancetta_config::BandPlanConfig {
            region: 2,
            custom_bands: Default::default(),
            edge_warnings: true,
        };
        assert!(!super::tx_interval_out_of_band_plan(
            14_075_500, 14_075_544, &plan
        ));
        // Top tone past 20m's 14.350 MHz upper edge.
        assert!(super::tx_interval_out_of_band_plan(
            14_349_990, 14_350_034, &plan
        ));
    }

    #[test]
    fn tx_interval_out_of_band_plan_custom_range_stops_at_the_global_band_edge() {
        // A custom range past the global 20m top (14.350 MHz) is honoured by
        // the point check only inside 20m, so the interval check must agree.
        let plan = gapped_20m_plan(&[(14_300_000, 14_400_000)]);
        assert!(super::tx_rf_out_of_band_plan(14_350_034, &plan));
        assert!(super::tx_interval_out_of_band_plan(
            14_349_990, 14_350_034, &plan
        ));
        assert!(!super::tx_interval_out_of_band_plan(
            14_349_900, 14_349_944, &plan
        ));
    }

    #[test]
    fn freq_modal_buffers_parse_simplex_and_split() {
        let mut m = super::FreqModalState {
            visible: true,
            ..Default::default()
        };
        m.rx_buffer.push_str("14.085");
        assert_eq!(super::parse_mhz_to_hz(&m.rx_buffer), Some(14_085_000));
        // empty tx buffer = simplex
        assert_eq!(super::parse_mhz_to_hz(&m.tx_buffer), None);
        m.tx_buffer.push_str("14.090");
        assert_eq!(super::parse_mhz_to_hz(&m.tx_buffer), Some(14_090_000));
    }

    #[tokio::test]
    async fn band_activity_cursor_follows_callsign_across_reorder() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        app.add_decoded_message(fixture_view("K1AAA", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("K2BBB", -8))
            .await
            .unwrap();
        // Newest-first display: [K2BBB, K1AAA]. Move cursor to K1AAA (row 1) and pin.
        app.scroll_down();
        app.pin_band_activity_selection();
        let (call, _, _) = app.get_selected_station().expect("K1AAA selectable");
        assert_eq!(call, "K1AAA");

        // A new decode lands (K3CCC becomes row 0) AND a directed-at-us decode
        // pins to the very top — both shift K1AAA's index.
        app.add_decoded_message(fixture_view("K3CCC", -6))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view_directed("K4DDD", -4))
            .await
            .unwrap();

        // The cursor must still resolve to K1AAA, not whatever occupies row 1 now.
        let (call, _, _) = app.get_selected_station().expect("K1AAA still selectable");
        assert_eq!(call, "K1AAA");
    }

    #[tokio::test]
    async fn band_activity_pin_degrades_gracefully_when_station_ages_out() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        app.add_decoded_message(fixture_view("K1AAA", -10))
            .await
            .unwrap();
        app.pin_band_activity_selection();
        app.clear_messages();
        // Pinned call gone: index clamps to 0, pin cleared, no panic.
        assert_eq!(app.band_activity_scroll, 0);
    }

    #[tokio::test]
    async fn band_activity_pageup_pagedown_pin_selection() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        // Add 15 messages so PageUp/PageDown (10-row jumps) have room to move.
        for i in 0i32..15i32 {
            app.add_decoded_message(fixture_view(&format!("K{:02}XXX", i), -20 + i))
                .await
                .unwrap();
        }
        // Newest-first: [K14XXX, K13XXX, ..., K0XXX]. Move to row 5 and page down.
        app.band_activity_scroll = 5;
        app.page_down();
        // After page_down, we moved down 10 rows. The key is that band_activity_pinned_call
        // should now be set to whatever station is at the new scroll position.
        let (pinned_call_after, _, _) =
            app.get_selected_station().expect("station after page_down");
        assert_eq!(
            app.band_activity_pinned_call,
            Some(pinned_call_after.clone()),
            "PageDown should pin to the new selection"
        );
        // Now add a high-priority directed-at-us decode that would normally shift indices.
        // Without the fix, the pin would be stale and the cursor would snap to the old position.
        app.add_decoded_message(fixture_view_directed("K99NEW", -2))
            .await
            .unwrap();
        // Verify cursor stayed on the same pinned callsign despite the reorder.
        let (current_call, _, _) = app.get_selected_station().expect("station after reorder");
        assert_eq!(
            current_call, pinned_call_after,
            "PageDown pin should survive a reorder"
        );
    }

    #[tokio::test]
    async fn band_activity_pin_self_heals_when_station_ages_out() {
        let mut app = fixture_app().await;
        app.active_panel = ActivePanel::BandActivity;
        // Add three stations so we have backup after removing the pinned one
        app.add_decoded_message(fixture_view("K1AAA", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("K2BBB", -12))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("K3CCC", -14))
            .await
            .unwrap();
        // Newest-first: [K3CCC, K2BBB, K1AAA]
        // Pin K2BBB (the middle station)
        app.band_activity_scroll = 1;
        app.pin_band_activity_selection();
        assert_eq!(
            app.band_activity_pinned_call,
            Some("K2BBB".to_string()),
            "Should pin to K2BBB at index 1"
        );
        // Manually remove K2BBB from the list to simulate it aging out
        // (without clearing all messages)
        app.decoded_messages
            .retain(|m| m.call_sign.as_deref() != Some("K2BBB"));
        // Displayed list is now [K3CCC, K1AAA]
        app.clamp_band_activity_selection();
        // After clamp with K2BBB gone:
        // - K2BBB is not found, so pinned_call is cleared
        // - Scroll was 1, now clamped to 1 (max index in a 2-element list)
        // - Re-adoption should set pinned_call to whatever is at index 1, which is K1AAA
        assert_eq!(
            app.band_activity_pinned_call,
            Some("K1AAA".to_string()),
            "Pin should self-heal to K1AAA at the resolved scroll index"
        );
        // Now add a new high-priority decode that reorders the list
        app.add_decoded_message(fixture_view_directed("K4DDD", -2))
            .await
            .unwrap();
        // Displayed list is now [K4DDD (directed), K3CCC, K1AAA]
        // The self-healed pin to K1AAA should survive this reorder
        assert_eq!(
            app.band_activity_pinned_call,
            Some("K1AAA".to_string()),
            "Self-healed pin should survive a reorder"
        );
        // Verify cursor is still on K1AAA despite the new decode at index 0
        let (current_call, _, _) = app
            .get_selected_station()
            .expect("station after re-adopt reorder");
        assert_eq!(
            current_call, "K1AAA",
            "Cursor should still resolve to K1AAA after reorder"
        );
    }

    #[tokio::test]
    async fn focused_callsign_follows_the_active_panel() {
        let mut app = fixture_app().await;
        app.add_decoded_message(fixture_view("K1AAA", -10))
            .await
            .unwrap();
        app.active_panel = ActivePanel::BandActivity;
        app.pin_band_activity_selection();
        assert_eq!(app.focused_callsign().as_deref(), Some("K1AAA"));
        // Compound equivalence: EA8/K1AAA is the same focus target.
        assert!(app.is_focused("EA8/K1AAA"));
        assert!(!app.is_focused("K1AAB"));
    }

    #[tokio::test]
    async fn engaged_calls_are_flagged_compound_aware() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.active_qsos
            .push(fixture_banner("JA1ABC", "wait rpt", None));
        assert!(app.is_engaged("JA1ABC"));
        assert!(app.is_engaged("JA1ABC/P"));
        assert!(!app.is_engaged("JA1ABD"));
    }

    #[tokio::test]
    async fn placement_update_clamps_cursor() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.placement_cursor = 7;
        app.apply_placement(PlacementView {
            slices: vec![PlacementSlice {
                offset_hz: 1480.0,
                score: 98.0,
                clear_first: true,
                clear_second: true,
            }],
            openness: vec![3; 96],
            bin_hz: 25.0,
            range: (200.0, 2600.0),
            received_at: UtcTimestamp::now(),
        });
        assert_eq!(app.placement_cursor, 0);
    }

    /// Build a 96-bin PlacementView (matching `range`/`bin_hz` used
    /// elsewhere in this test module) with every bin at code 3 (both
    /// clear) except `parked_bin`, which is set to `code`.
    fn placement_view_with_bin_code(parked_bin: usize, code: u8) -> PlacementView {
        let mut openness = vec![3u8; 96];
        openness[parked_bin] = code;
        PlacementView {
            slices: vec![PlacementSlice {
                offset_hz: 900.0,
                score: 80.0,
                clear_first: true,
                clear_second: true,
            }],
            openness,
            bin_hz: 25.0,
            range: (200.0, 2600.0),
            received_at: UtcTimestamp::now(),
        }
    }

    #[tokio::test]
    async fn park_degradation_warning_fires_once_on_edge_transition() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        // Park at 1500 Hz -> bin (1500-200)/25 = 52.
        app.tx_offset_hold_hz = Some(1500);

        // First snapshot after parking: bin is fully clear (code 3). No
        // prior baseline (`park_coverage_last` starts `None`), so this
        // must NOT fire — it only establishes the baseline.
        app.apply_placement(placement_view_with_bin_code(52, 3));
        assert_eq!(app.park_coverage_last, Some((1500, 3)));
        assert!(
            !app.status_message().contains("now busy"),
            "no warning on the baseline-establishing snapshot, got: {}",
            app.status_message()
        );

        // Coverage degrades 3 -> 1 (strict decrease): fires exactly once.
        app.apply_placement(placement_view_with_bin_code(52, 1));
        assert!(
            app.status_message().contains("now busy"),
            "expected a degradation warning, got: {}",
            app.status_message()
        );
        assert_eq!(app.park_coverage_last, Some((1500, 1)));

        // Stash a sentinel, then apply an UNCHANGED (still code 1) snapshot.
        // Edge-triggered: must NOT re-fire / rewrite status_message.
        app.set_local_status("SENTINEL".to_string(), pancetta_core::DiagnosticLevel::Info);
        app.apply_placement(placement_view_with_bin_code(52, 1));
        assert_eq!(
            app.status_message(),
            "SENTINEL",
            "warning must not repeat while still degraded (edge-triggered, not per-update)"
        );
        assert_eq!(app.park_coverage_last, Some((1500, 1)));
    }

    #[tokio::test]
    async fn park_degradation_warning_does_not_fire_on_improvement_or_lateral_move() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.tx_offset_hold_hz = Some(1500);

        // Establish baseline at code 1.
        app.apply_placement(placement_view_with_bin_code(52, 1));
        assert_eq!(app.park_coverage_last, Some((1500, 1)));

        // Improves 1 -> 2: no warning.
        app.set_local_status("SENTINEL".to_string(), pancetta_core::DiagnosticLevel::Info);
        app.apply_placement(placement_view_with_bin_code(52, 2));
        assert_eq!(
            app.status_message(),
            "SENTINEL",
            "an improvement must not trigger the degradation warning"
        );
        assert_eq!(app.park_coverage_last, Some((1500, 2)));
    }

    #[tokio::test]
    async fn park_coverage_last_resets_to_none_when_not_parked() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        app.tx_offset_hold_hz = Some(1500);
        app.apply_placement(placement_view_with_bin_code(52, 3));
        assert_eq!(app.park_coverage_last, Some((1500, 3)));

        app.tx_offset_hold_hz = None;
        app.apply_placement(placement_view_with_bin_code(52, 3));
        assert_eq!(
            app.park_coverage_last, None,
            "no park active -> baseline resets to None"
        );
    }

    /// Fix round 1 regression: re-parking to a DIFFERENT frequency between
    /// two `apply_placement` calls (entirely plausible — the operator can
    /// re-park faster than the ~15s FT8-window `PlacementView` cadence)
    /// must NOT compare the new frequency's code against the old
    /// frequency's stale baseline. Here bin 52 (freq A, 1500 Hz) degrades
    /// 3->1 while parked, matching the genuine-degradation test above — but
    /// the operator then re-parks to bin 10 (freq B, 450 Hz) BEFORE the
    /// next snapshot arrives, and B's code hasn't moved at all (stays at
    /// 3 across the re-park). No warning should fire on that next
    /// `apply_placement`, because the tracked baseline was for A, not B.
    #[tokio::test]
    async fn re_park_to_different_frequency_does_not_compare_against_stale_baseline() {
        let mut app = App::new(Config::default(), None).await.unwrap();

        // Park at freq A (1500 Hz -> bin 52), establish baseline code 3.
        app.tx_offset_hold_hz = Some(1500);
        app.apply_placement(placement_view_with_bin_code(52, 3));
        assert_eq!(app.park_coverage_last, Some((1500, 3)));

        // Re-park to a DIFFERENT frequency B (450 Hz -> bin 10) WITHOUT an
        // intervening apply_placement call at A — exactly the ordinary
        // "oops, wrong slice" interaction the operator can trigger via
        // Enter-park or the `o` modal faster than a snapshot arrives.
        app.tx_offset_hold_hz = Some(450);

        // Next snapshot: B's bin (10) is untouched (still code 3, i.e. no
        // real degradation happened at B at all). A stale-baseline bug
        // would compare B's code 3 against A's leftover baseline code 3 —
        // which wouldn't spuriously fire here since they're equal, so
        // additionally verify the baseline correctly rebases to B (not
        // left pointing at A) and no warning fires.
        app.set_local_status("SENTINEL".to_string(), pancetta_core::DiagnosticLevel::Info);
        app.apply_placement(placement_view_with_bin_code(10, 3));
        assert_eq!(
            app.status_message(),
            "SENTINEL",
            "no real degradation at the newly-parked frequency -> no warning"
        );
        assert_eq!(
            app.park_coverage_last,
            Some((450, 3)),
            "baseline must rebase to the newly-parked frequency, not stay on the old one"
        );

        // Now degrade B genuinely (3 -> 1) at the SAME frequency: this
        // must warn, proving the rebase above established a real usable
        // baseline (not just permanently suppressed).
        app.apply_placement(placement_view_with_bin_code(10, 1));
        assert!(
            app.status_message().contains("now busy"),
            "a genuine degradation at the (now-current) parked frequency must still warn, got: {}",
            app.status_message()
        );
        assert_eq!(app.park_coverage_last, Some((450, 1)));
    }

    /// Fix round 1 regression, the sharper case — this is the scenario that
    /// would actually fire a SPURIOUS warning under the pre-fix code: park
    /// at freq A with a HIGH tracked code (3), re-park to freq B whose OWN
    /// code has always been LOWER (1, unrelated to A, no real change at
    /// B), then apply a snapshot where B's code is unchanged. Comparing B's
    /// code (1) against A's stale baseline (3) is a strict decrease
    /// (1 < 3) and would incorrectly fire "now busy" purely from the
    /// frequency swap, even though nothing degraded at B at all.
    #[tokio::test]
    async fn re_park_to_different_frequency_with_worse_baseline_does_not_spuriously_warn() {
        let mut app = App::new(Config::default(), None).await.unwrap();

        // Park at freq A (1500 Hz -> bin 52); baseline established at the
        // BEST code (3) — this is the value a stale comparison would use.
        app.tx_offset_hold_hz = Some(1500);
        app.apply_placement(placement_view_with_bin_code(52, 3));
        assert_eq!(app.park_coverage_last, Some((1500, 3)));

        // Re-park to freq B (450 Hz -> bin 10), which has ALREADY been at
        // code 1 the whole time (unrelated to A) — no real degradation
        // occurs at B between this and the next snapshot.
        app.tx_offset_hold_hz = Some(450);
        app.set_local_status("SENTINEL".to_string(), pancetta_core::DiagnosticLevel::Info);
        app.apply_placement(placement_view_with_bin_code(10, 1));

        // The fix: B's fresh code (1) must NOT be compared against A's
        // stale baseline (3) — that comparison (1 < 3) would spuriously
        // fire. Since park_coverage_last was tracking A's frequency, not
        // B's, this must be treated as a fresh baseline instead.
        assert_eq!(
            app.status_message(),
            "SENTINEL",
            "must not compare B's code against A's stale baseline across a re-park"
        );
        assert_eq!(
            app.park_coverage_last,
            Some((450, 1)),
            "baseline must rebase to the newly-parked frequency B, not stay on A"
        );
    }

    // === Task 19: mouse click-to-focus / click-to-park =====================

    pub(super) fn left_click(x: u16, y: u16) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: x,
            row: y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    /// Both the click handler and the test derive the panel's rect from
    /// the SAME `ui::view_rects` the renderer draws from — so this proves
    /// the click lands on the boundary the operator actually sees, not
    /// just on whatever coordinates the test happened to hand-compute.
    pub(super) fn operate_panel_rect(app: &App, panel: ActivePanel) -> ratatui::layout::Rect {
        let content_area =
            crate::ui::content_area(Rect::new(0, 0, app.terminal_size.0, app.terminal_size.1));
        crate::ui::view_rects(
            app.active_view,
            app.zoomed,
            app.active_panel,
            content_area,
            crate::ui::station_card::focused_qrz_info(app).is_some(),
        )
        .into_iter()
        .find(|(p, _)| *p == panel)
        .map(|(_, r)| r)
        .unwrap_or_else(|| panic!("{:?} not present in this view", panel))
    }

    #[tokio::test]
    async fn click_band_activity_row_focuses_and_pins_it() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::DxHunter; // start on a different panel
        app.add_decoded_message(fixture_view("K1AAA", -10))
            .await
            .unwrap();
        app.add_decoded_message(fixture_view("K2BBB", -5))
            .await
            .unwrap();
        // Newest-first: row 0 = K2BBB, row 1 = K1AAA.
        assert_eq!(
            app.displayed_messages()[1].call_sign.as_deref(),
            Some("K1AAA")
        );

        let rect = operate_panel_rect(&app, ActivePanel::BandActivity);
        // border(1) + header(1) + row 1 (K1AAA).
        let y = rect.y + 2 + 1;
        let x = rect.x + 2;

        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        assert!(cmd.is_none(), "click-to-focus never sends a TuiCommand");
        assert_eq!(app.active_panel, ActivePanel::BandActivity);
        assert_eq!(app.band_activity_scroll, 1);
        assert_eq!(
            app.band_activity_pinned_call.as_deref(),
            Some("K1AAA"),
            "click must pin via the SAME pin_band_activity_selection Up/Down uses"
        );
    }

    #[tokio::test]
    async fn click_dx_hunter_row_focuses_and_pins_it() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::Callers;
        app.dx_stations.insert(
            "W1AW".to_string(),
            dx_fixture("W1AW", 50, -10, 14_074_000.0, false),
        );

        let rect = operate_panel_rect(&app, ActivePanel::DxHunter);
        let y = rect.y + 2; // border(1) + header(1) + row 0
        let x = rect.x + 2;

        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        assert!(cmd.is_none());
        assert_eq!(app.active_panel, ActivePanel::DxHunter);
        assert_eq!(app.dx_hunter_pinned_call.as_deref(), Some("W1AW"));
    }

    #[tokio::test]
    async fn click_outside_every_panel_is_a_no_op() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::BandActivity;

        // Row 0 of the terminal is the title bar — outside the content
        // area `view_rects` was computed from, so no panel rect contains
        // it (mirrors the brief's "point on the status bar" case).
        let cmd = app.handle_mouse_event(left_click(5, 0)).await.unwrap();
        assert!(cmd.is_none());
        assert_eq!(
            app.active_panel,
            ActivePanel::BandActivity,
            "a miss must not change focus"
        );
    }

    #[tokio::test]
    async fn click_tx_placement_non_strip_row_only_focuses_no_park() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::Callers;
        app.apply_placement(placement_view_with_bin_code(0, 3));

        let rect = operate_panel_rect(&app, ActivePanel::TxPlacement);
        // border(1) + row 3 (park line) — NOT the strip row (row 0).
        let y = rect.y + 1 + 3;
        let x = rect.x + 2;

        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        assert!(cmd.is_none(), "non-strip row must not park");
        assert_eq!(app.active_panel, ActivePanel::TxPlacement);
        assert!(app.tx_offset_hold_hz.is_none(), "no park happened");
    }

    /// Clicking the openness strip on a fully-clear bin (code 3) parks
    /// normally via the EXISTING `SetTxOffset` command path.
    #[tokio::test]
    async fn click_tx_placement_strip_clear_bin_parks() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::Callers;
        // Every bin clear (code 3) — whatever bin the click lands on will
        // be code 3.
        app.apply_placement(placement_view_with_bin_code(0, 3));

        let rect = operate_panel_rect(&app, ActivePanel::TxPlacement);
        let y = rect.y + 1; // border(1) + row 0 (strip)
        let x = rect.x + 1 + 5; // a few columns into the strip

        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        match cmd {
            Some(crate::tui_runner::TuiCommand::SetTxOffset {
                offset_hz: Some(hz),
            }) => {
                assert_eq!(app.tx_offset_hold_hz, Some(hz));
                assert_eq!(app.tx_freq_mode, pancetta_core::TxFreqMode::Hold);
                assert!(app.parked_since.is_some());
                assert!(
                    app.status_message().contains(&format!("Parked at {hz} Hz")),
                    "status: {}",
                    app.status_message()
                );
            }
            other => panic!("expected SetTxOffset(Some(_)), got {other:?}"),
        }
    }

    /// Collision-aware refusal (spec §2): a bin busy in BOTH windows
    /// (openness code 0) refuses to park — no `SetTxOffset` is sent, and
    /// `tx_offset_hold_hz` is left untouched.
    #[tokio::test]
    async fn click_tx_placement_strip_busy_both_windows_refuses_to_park() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::Callers;

        let rect = operate_panel_rect(&app, ActivePanel::TxPlacement);
        let y = rect.y + 1;
        let x = rect.x + 1 + 5;

        // Figure out which bin this column resolves to, then mark THAT bin
        // busy-both (code 0) so the click is guaranteed to land on it.
        let inner_width = (rect.width - 2) as usize;
        let strip_width = crate::ui::tx_placement::strip_width_for(inner_width);
        let col = (x - (rect.x + 1)) as usize;
        let range = (200.0, 2600.0);
        let freq = crate::ui::tx_placement::freq_for_col(col, strip_width, range).unwrap();
        let bin = crate::ui::tx_placement::bin_index_for_freq(freq, range, 25.0, 96).unwrap();
        app.apply_placement(placement_view_with_bin_code(bin, 0));

        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        assert!(cmd.is_none(), "busy-both-windows must refuse to park");
        assert!(
            app.tx_offset_hold_hz.is_none(),
            "no park should have been latched"
        );
        assert!(
            app.status_message()
                .contains("busy in both windows — not parking"),
            "status: {}",
            app.status_message()
        );
    }

    /// Codes 1/2 (busy in exactly one window) still park, but the status
    /// message names which window is busy.
    #[tokio::test]
    async fn click_tx_placement_strip_partial_busy_parks_and_names_window() {
        let mut app = fixture_app().await;
        app.terminal_size = (120, 40);
        app.active_panel = ActivePanel::Callers;

        let rect = operate_panel_rect(&app, ActivePanel::TxPlacement);
        let y = rect.y + 1;
        let x = rect.x + 1 + 5;
        let inner_width = (rect.width - 2) as usize;
        let strip_width = crate::ui::tx_placement::strip_width_for(inner_width);
        let col = (x - (rect.x + 1)) as usize;
        let range = (200.0, 2600.0);
        let freq = crate::ui::tx_placement::freq_for_col(col, strip_width, range).unwrap();
        let bin = crate::ui::tx_placement::bin_index_for_freq(freq, range, 25.0, 96).unwrap();

        // Code 1 = second (Odd) window clear, first (Even) window busy.
        app.apply_placement(placement_view_with_bin_code(bin, 1));
        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        assert!(matches!(
            cmd,
            Some(crate::tui_runner::TuiCommand::SetTxOffset { offset_hz: Some(_) })
        ));
        assert!(app.tx_offset_hold_hz.is_some(), "code 1 still parks");
        assert!(
            app.status_message().contains("Even window busy"),
            "status: {}",
            app.status_message()
        );

        // Code 2 = first (Even) window clear, second (Odd) window busy.
        app.tx_offset_hold_hz = None;
        app.apply_placement(placement_view_with_bin_code(bin, 2));
        let cmd = app.handle_mouse_event(left_click(x, y)).await.unwrap();
        assert!(matches!(
            cmd,
            Some(crate::tui_runner::TuiCommand::SetTxOffset { offset_hz: Some(_) })
        ));
        assert!(app.tx_offset_hold_hz.is_some(), "code 2 still parks");
        assert!(
            app.status_message().contains("Odd window busy"),
            "status: {}",
            app.status_message()
        );
    }

    #[tokio::test]
    async fn push_qso_history_prepends_most_recent_first() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let t1 = UtcTimestamp::now();
        let t2 = t1 + SignedDuration::from_secs(15);
        app.push_qso_history("K5ARH".to_string(), true, t1);
        app.push_qso_history("JA1ABC".to_string(), false, t2);
        assert_eq!(app.qso_history.len(), 2);
        assert_eq!(app.qso_history[0].call_sign, "JA1ABC");
        assert!(!app.qso_history[0].success);
        assert_eq!(app.qso_history[1].call_sign, "K5ARH");
        assert!(app.qso_history[1].success);
    }

    #[tokio::test]
    async fn push_qso_history_caps_at_ten_evicting_oldest() {
        let mut app = App::new(Config::default(), None).await.unwrap();
        let base = UtcTimestamp::now();
        for i in 0i64..11i64 {
            app.push_qso_history(
                format!("CALL{i}"),
                true,
                base + SignedDuration::from_secs(i),
            );
        }
        assert_eq!(app.qso_history.len(), 10);
        // The oldest (CALL0) was evicted; the most recent (CALL10) is at the front.
        assert_eq!(app.qso_history[0].call_sign, "CALL10");
        assert!(!app.qso_history.iter().any(|item| item.call_sign == "CALL0"));
    }

    #[tokio::test]
    async fn station_info_resolves_own_entity_from_call_sign() {
        let mut config = crate::config::Config::default();
        config.station.call_sign = "K5ARH".to_string();
        let app = App::new(config, None).await.unwrap();
        assert_eq!(
            app.station_info.entity_name.as_deref(),
            Some("United States")
        );
    }

    #[tokio::test]
    async fn station_info_entity_none_for_unresolvable_call_sign() {
        // Use a fictional callsign that doesn't match any DXCC prefix.
        let mut config = crate::config::Config::default();
        config.station.call_sign = "QZ9ZZ".to_string();
        let app = App::new(config, None).await.unwrap();
        assert_eq!(app.station_info.entity_name, None);
    }

    #[tokio::test]
    async fn add_tx_frame_produces_own_tx_row_with_correct_fields() {
        let mut config = crate::config::Config::default();
        config.station.call_sign = "K5ARH".to_string();
        config.station.default_frequency = 14.074;
        let mut app = App::new(config, None).await.unwrap();
        let ts = UtcTimestamp::now();

        app.add_tx_frame("K5ARH JA1ABC RR73".to_string(), 1500.0, ts);

        assert_eq!(app.decoded_messages.len(), 1);
        let row = &app.decoded_messages[0];
        assert!(row.is_own_tx);
        assert_eq!(row.message, "K5ARH JA1ABC RR73");
        assert_eq!(row.call_sign, None);
        assert_eq!(row.delta_freq, 1500.0);
        assert_eq!(row.frequency, 14.074);
        assert!(row.is_directed_at_us);
        assert_eq!(row.timestamp, ts);
    }

    #[tokio::test]
    async fn add_tx_frame_respects_the_1000_row_cap() {
        let mut app = App::new(crate::config::Config::default(), None)
            .await
            .unwrap();
        for i in 0..1005 {
            app.add_tx_frame(format!("frame {i}"), 1500.0, UtcTimestamp::now());
        }
        assert_eq!(app.decoded_messages.len(), 1000);
        // Oldest evicted first (pop_front), newest retained.
        assert_eq!(app.decoded_messages.back().unwrap().message, "frame 1004");
    }
}

#[cfg(test)]
#[path = "app/tests/waterfall_panel_focus_tests.rs"]
mod waterfall_panel_focus_tests;

#[cfg(test)]
#[path = "app/tests/vox_rig_picker_tests.rs"]
mod vox_rig_picker_tests;

#[cfg(test)]
#[path = "app/tests/external_decode_tests.rs"]
mod external_decode_tests;
#[cfg(test)]
#[path = "app/tests/grid_origin_tests.rs"]
mod grid_origin_tests;

#[cfg(test)]
#[path = "app/tests/dial_label_tests.rs"]
mod dial_label_tests;

#[cfg(test)]
#[path = "app/tests/startup_rig_band_tests.rs"]
mod startup_rig_band_tests;

#[cfg(test)]
#[path = "app/tests/settled_rig_band_tests.rs"]
mod settled_rig_band_tests;

#[cfg(test)]
#[path = "app/tests/caller_hash_identity_tests.rs"]
mod caller_hash_identity_tests;

#[cfg(test)]
#[path = "app/tests/apply_message_tests.rs"]
mod apply_message_tests;

#[cfg(test)]
#[path = "app/tests/space_outcome_tests.rs"]
mod space_outcome_tests;

#[cfg(test)]
#[path = "app/tests/select_band_tests.rs"]
mod select_band_tests;

#[cfg(test)]
#[path = "app/tests/band_filter_tests.rs"]
mod band_filter_tests;

#[cfg(test)]
#[path = "app/tests/network_spot_merge_tests.rs"]
mod network_spot_merge_tests;

#[cfg(test)]
#[path = "app/tests/network_spots_toggle_tests.rs"]
mod network_spots_toggle_tests;
