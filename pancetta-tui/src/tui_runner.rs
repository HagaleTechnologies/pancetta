// TUI Runner - Main loop for terminal user interface
//
// This module implements the main TUI event loop with message bus integration,
// real-time updates, and efficient rendering.

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use ratatui::{
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph, Wrap},
    Frame, Terminal,
};
use std::io::{self, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use crate::app::{App, DecodedMessageView, DevicePanel, DeviceSelectionState};
use crate::config::Config;
use crate::keymap::Action;
use crate::theme::{self, Theme};

// Set before the first mutation, so partial setup is owned too. The panic
// hook uses this without locking the runner, including during unwinding.
static TERMINAL_OWNED: AtomicBool = AtomicBool::new(false);

trait TerminalOps {
    fn raw_off(&mut self) -> io::Result<()>;
    fn leave(&mut self) -> io::Result<()>;
    fn show(&mut self) -> io::Result<()>;
}

struct SystemTerminal;
impl TerminalOps for SystemTerminal {
    fn raw_off(&mut self) -> io::Result<()> {
        disable_raw_mode()
    }
    fn leave(&mut self) -> io::Result<()> {
        execute!(io::stdout(), LeaveAlternateScreen)
    }
    fn show(&mut self) -> io::Result<()> {
        execute!(io::stdout(), crossterm::cursor::Show)
    }
}

fn restore(owned: &AtomicBool, ops: &mut impl TerminalOps) -> io::Result<()> {
    if !owned.swap(false, Ordering::AcqRel) {
        return Ok(());
    }
    // Evaluate every step before selecting the first error.
    let raw = ops.raw_off();
    let screen = ops.leave();
    let cursor = ops.show();
    raw.and(screen).and(cursor)
}

/// Restore only terminal state acquired by this process's TUI.
/// Safe to call repeatedly, including from the process panic hook.
pub fn restore_terminal() {
    let _ = restore(&TERMINAL_OWNED, &mut SystemTerminal);
}

struct TerminalGuard<O: TerminalOps = SystemTerminal> {
    ops: O,
    owned: &'static AtomicBool,
}
impl TerminalGuard<SystemTerminal> {
    fn acquire() -> Self {
        TERMINAL_OWNED.store(true, Ordering::Release);
        Self {
            ops: SystemTerminal,
            owned: &TERMINAL_OWNED,
        }
    }
}
impl<O: TerminalOps> TerminalGuard<O> {
    fn cleanup(&mut self) -> io::Result<()> {
        restore(self.owned, &mut self.ops)
    }
}
impl<O: TerminalOps> Drop for TerminalGuard<O> {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// TUI runner that manages the terminal interface
pub struct TuiRunner {
    /// Application state
    app: Arc<RwLock<App>>,
    dx_need_lookup: Option<Arc<dyn crate::dx_need::DxNeedLookup>>,
    /// TUI configuration
    config: Config,
    /// Terminal instance. `None` only in unit tests built via
    /// `new_for_test`, where constructing a `CrosstermBackend(stdout)`
    /// on CI hits EAGAIN on the terminal-size ioctl. The render and
    /// cleanup paths that touch `terminal` aren't exercised by the
    /// key-event unit tests, so `Option` is the smallest seam.
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
    terminal_guard: Option<TerminalGuard>,
    /// Message receiver from message bus
    message_rx: Receiver<TuiMessage>,
    /// Message sender to message bus
    message_tx: Sender<TuiCommand>,
    /// Shutdown signal
    shutdown: Arc<AtomicBool>,
    /// Operator-presence clock (FCC §97.221): Unix-epoch milliseconds of the
    /// last key the operator pressed at the console. Stamped on every key event
    /// and read by the coordinator's autonomous-initiation gate. Shared with the
    /// coordinator; a fresh standalone atomic in unit tests.
    last_input_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Test-only dispatch log: every `Action` `handle_key_event` resolved
    /// and dispatched, in order (PAN-327 gherkin tests).
    #[cfg(test)]
    dispatched: Vec<crate::keymap::Action>,
    /// Frame rate limiter
    redraw: RedrawSchedule,
    /// Performance metrics
    metrics: TuiMetrics,
}

/// Lightweight spot info for TUI display (avoids pancetta-cqdx dependency)
#[derive(Debug, Clone)]
pub struct CqdxSpotInfo {
    pub dx_call: String,
    pub band: String,
    pub mode: String,
    pub frequency_hz: u64,
    pub grid: Option<String>,
    pub rarity_tier: String,
    pub reporter_count: u32,
    pub best_snr: Option<i32>,
    pub confidence: f64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub is_notable: bool,
    pub notable_type: Option<String>,
    pub entity_name: String,
    /// DXCC entity still needed, computed in the bridge poller against the
    /// shared `CachedStationLookup`: true only when the station's cqdx.io
    /// needed list has loaded and names this entity; false when not needed
    /// or unknown (PAN-93).
    pub needed: bool,
    /// Entity is an ATNO (all-time new one). Subset of `needed`.
    pub atno: bool,
}

/// Messages received by the TUI
#[derive(Debug, Clone)]
pub enum TuiMessage {
    /// Decoded FT8 message
    DecodedMessage(DecodedMessageView),
    /// Frequency update
    FrequencyUpdate {
        vfo: u8,
        frequency: u64,
    },
    /// Rig S-meter update. Value follows the hamlib STRENGTH
    /// convention: dB relative to S9 (0 = S9, -54 ≈ S0, +20 = S9+20).
    /// Produced by the coordinator's rig polling loop (Batch 95); only
    /// real rig readings arrive here — never synthesized data.
    SignalStrengthUpdate {
        db_over_s9: i32,
    },
    /// Live SWR reading (e.g. 1.3 = 1.3:1) from the rig while keyed. Shown in
    /// the status bar only during TX. Real `\get_level SWR` reads.
    SwrUpdate {
        swr: f32,
    },
    /// PAN-291: one keyed forward-power/ALC reading from the rig. Shown in
    /// the Shift+S station health panel. Real CAT reads, never synthesized.
    TxMeterUpdate(pancetta_core::tx_meter::TxMeterReading),
    /// PAN-291: which TX meters this Hamlib session reads, and the ALC
    /// warning limit when the warning is on.
    TxMeterCapability(pancetta_core::tx_meter::TxMeterCapability),
    /// Authoritative TX audio drive from the station.
    TxDriveState {
        db: f32,
        ceiling_db: f32,
        mode: pancetta_core::tx_drive_mode::TxDriveMode,
        available: bool,
    },
    /// DX spot
    DxSpot {
        callsign: String,
        /// Spot frequency in Hz.
        frequency: u64,
        /// Mode parsed from the cluster spot comment; `None` when unknown
        /// (PAN-345). Shown as `Unknown`, never assumed FT8.
        mode: Option<pancetta_core::Mode>,
        /// Band derived from `frequency` by the shared band table; `None`
        /// outside it (PAN-345).
        band: Option<pancetta_core::Band>,
        spotter: String,
        /// Worked-before flag computed by the coordinator relay against
        /// the same CachedStationLookup the autonomous scorer uses
        /// (band-scoped on the spot frequency, uppercase-exact match).
        worked_before: bool,
        /// DXCC entity still needed (cqdx needed set). Inert when off.
        needed: bool,
        /// Entity is an ATNO (all-time new one). Subset of `needed`.
        atno: bool,
        /// Entity never worked on THIS specific band before, per the local
        /// QSO database. Independent of `needed`/`atno` (cqdx's needed set
        /// for the operator's currently-tuned band, not necessarily this
        /// spot's own band). 2026-07-18, DX Hunter per-band-needed gap.
        band_needed: bool,
    },
    /// Error message
    Error {
        component: String,
        message: String,
        /// Set when the producer will report recovery with `ErrorResolved`.
        code: Option<u32>,
    },
    /// The fault behind `Error`s with this `code` recovered on its own;
    /// their alerts clear.
    ErrorResolved {
        component: String,
        code: u32,
    },
    /// PAN-89: station readiness snapshot — coordinator relay, 2 s tick,
    /// pushed on change. Drives the readiness strip's verdict and items.
    StationReadiness(crate::readiness::StationReadiness),
    TxSelfParityUpdate(pancetta_config::TxSelfParity),
    ContestScore(pancetta_qso::contest::ledger::ContestScoreUpdate),
    /// Session lookup result for the requested callsign, independent of current focus.
    QrzLookupUpdate {
        callsign: String,
        name: Option<String>,
        qth: Option<String>,
        grid: Option<String>,
        country: Option<String>,
        state: Option<String>,
    },
    /// Component-authored status text.
    StatusUpdate {
        component: String,
        status: String,

        level: pancetta_core::DiagnosticLevel,
    },
    /// A transient condition update. A new update replaces the same code,
    /// including when a warning recovers, without changing readiness alerts.
    CodedStatusUpdate {
        component: String,
        status: String,
        level: pancetta_core::DiagnosticLevel,
        code: u32,
    },
    /// PAN-287: the coordinator commanded a spot-call QSY to `dial_hz`. The
    /// TUI applies its band state now (`App::apply_spot_qsy`), not at the
    /// keypress, so a refused or parked spot call leaves the band alone.
    SpotQsy {
        dial_hz: u64,
    },
    /// A retained, operator-facing diagnostic event (docs/observability-
    /// diagnostics-plan.md Layer 1) — relayed from
    /// `MessageType::DiagnosticEvent`. Appended to `App`'s bounded event
    /// history rather than overwriting the single status line.
    DiagnosticEvent {
        ts: UtcTimestamp,
        target: &'static str,
        level: pancetta_core::DiagnosticLevel,
        text: String,
        qso_id: Option<String>,
        callsign: Option<String>,
    },
    /// A structured, retained terminal-QSO outcome (docs/observability-
    /// diagnostics-plan.md Layer 2 — the Recent-QSOs panel) — relayed from
    /// `MessageType::RecentQsoOutcome`. Sibling to `DiagnosticEvent` above:
    /// appended to `App`'s own bounded ring (`App::recent_qsos`), separate
    /// from `diagnostic_events`.
    RecentQsoOutcome(crate::app::RecentQsoOutcome),
    /// PAN-344: full bounded snapshot of per-QSO upload statuses, relayed on
    /// the coordinator's existing 2 s health tick. Sent repeatedly so
    /// correctness never relies on an individual best-effort transition;
    /// merged by UUID and revision in `App::apply_qso_upload_statuses`.
    QsoUploadStatuses(Vec<crate::upload_status::QsoUploadStatus>),
    /// PAN-569: the coordinator's heard-by snapshot (who PSKReporter says
    /// heard our signal), sent only when it changed. Display only (I46);
    /// stored by `App::apply_heard_by`, which re-checks every callsign.
    HeardBy(crate::heard_by::HeardBySnapshot),
    /// Waterfall display data (normalized power rows, each Vec<f32> is one time-slice)
    WaterfallUpdate {
        rows: Vec<Vec<f32>>,
    },
    /// Live spot groups from cqdx.io
    SpotGroupUpdate {
        spots: Vec<CqdxSpotInfo>,
    },
    /// Audio level update (RMS, 0.0-1.0)
    AudioLevel {
        level: f32,
    },
    /// Pipeline health snapshot (sent periodically by coordinator)
    PipelineHealth(crate::app::PipelineHealth),
    /// Snapshot of QSOs currently in progress, pushed by the QSO
    /// coordinator on every state change. The TUI replaces its
    /// previous active-QSOs list with this snapshot — sender
    /// owns the truth, receiver is a passive renderer. Batch 94:
    /// also rebuilds the QSO-detail panel entries (`qso_statuses`)
    /// from the same snapshot via `App::apply_active_qsos`.
    /// `pending_calls` carries the cross-parity manual-call queue
    /// (#40) in the same push so the TUI sees a consistent
    /// (active, queued) pair.
    ActiveQsosUpdate {
        qsos: Vec<crate::app::ActiveQsoBanner>,
        pending_calls: Vec<crate::app::PendingCallBanner>,
    },
    /// Pushed once per QSO reaching a terminal state — #165's last-10-QSOs
    /// history panel.
    QsoHistoryEntry {
        call_sign: String,
        band: String,
        success: bool,
        reason: Option<String>,
        completed_at: UtcTimestamp,
    },
    /// Pushed once per keyed TX frame (#172) — Band Activity's own-TX
    /// history. Forwarded by the coordinator relay from the TX worker's
    /// `TxFrameLogged`, fired alongside (not instead of) `TxQueueUpdate`.
    TxFrameLogged {
        text: String,
        freq_hz: f64,
        qso_id: Option<String>,
        timestamp: UtcTimestamp,
    },
    /// Structured autonomous-operator status, forwarded by the
    /// coordinator's relay from the autonomous loop (one per 15s
    /// slot). Replaces the old flattened status-bar-text-only path —
    /// the relay still sends the text line too (additive), but this
    /// is what drives the live `[AUTO]` panel in station_info.
    AutonomousStatusUpdate(crate::app::AutonomousStatus),
    /// TX-active indicator. `active: true` is sent by the coordinator's
    /// TX worker when PTT is asserted; `false` when the transmission
    /// ends — normal completion, operator abort (F8 / Shift+Q), or
    /// shutdown all clear it. Drives the title-bar " TX " badge.
    TxStatus {
        active: bool,
    },
    /// Richer TX-queue snapshot: what is on the air RIGHT NOW and what is
    /// queued for an upcoming slot. Forwarded by the coordinator relay from
    /// the TX worker's `TxQueueStatus`. Drives the "TX" NOW/QUEUED lines.
    TxQueueUpdate {
        /// Message + frequency being transmitted now (`None` = idle).
        sending: Option<crate::app::TxQueueItem>,
        /// Items dequeued/scheduled but not yet on the air.
        queued: Vec<crate::app::TxQueueItem>,
    },
    /// Current global tri-state TX policy. Echoed by the coordinator relay
    /// whenever the operator changes it (cycle key `g`, or Shift+Q →
    /// Disabled). Drives the bold, color-coded TX-policy banner.
    TxPolicyUpdate {
        /// New global TX policy.
        policy: pancetta_core::TxPolicy,
    },
    /// Authoritative mode echo. Sent by the coordinator relay after a
    /// successful `CycleOperatingMode` switch. Drives the title-bar mode
    /// span (Task 10) and the manual band-change dial resolution.
    ModeUpdate {
        /// New mode string (`"FT8"` / `"FT4"` / `"FT2"`).
        mode: String,
        /// PAN-532: the `dial_seq` the switching `CycleOperatingMode`
        /// carried, so a dial command issued after Shift+M but handled
        /// before this echo still supersedes the switch's retune.
        dial_seq: u64,
    },
    /// PAN-532: the rig confirmed a mode-switch retune from `from_hz` to
    /// `dial_hz`, the standard dial for `mode` on the same band (or, with
    /// `from_hz == dial_hz`, a fresh read left a hand-tuned dial alone).
    /// Applied as the operating target only while `mode` is still the
    /// displayed mode, no band key, Shift+F or spot QSY dial was commanded
    /// since the mode last changed, and `dial_hz` is on the target's band.
    ModeDialConfirmed {
        /// Mode the retune was made for (`"FT8"` / `"FT4"`).
        mode: String,
        /// Receive dial in Hz before the retune.
        from_hz: u64,
        /// Confirmed receive dial in Hz.
        dial_hz: u64,
    },
    /// Authoritative decode-effort echo (decoder-speed-overhaul Task 15).
    /// Sent by the coordinator relay both once at startup (so the chip is
    /// correct from frame 1) and after every `CycleDecodeEffort` (operator
    /// `e`). Drives the "DECODE: <PRESET>" title-bar chip; the
    /// elapsed time and budget exhaustion appear in Shift+S station health.
    DecodeEffortUpdate {
        /// New decode-effort preset label ("ECO"/"STANDARD"/"DEEP"/"MAX"/
        /// "AUTO").
        effort: String,
        /// The budget (ms) now active for this preset (`0` = unlimited).
        budget_ms: u64,
    },
    /// Split-TX frequency echo. Sent by the coordinator relay after every
    /// write to the split atomic: modal set, manual band-change clear,
    /// and autonomous band-hop clear. `tx_hz == 0` means simplex (chip
    /// hidden). Drives the "SPLIT TX" title-bar chip authoritatively.
    SplitUpdate {
        /// Current split TX frequency in Hz, or 0 for simplex.
        tx_hz: u64,
    },
    /// TX-offset-hold authoritative echo. Sent by the coordinator relay
    /// from `MessageType::TxOffsetStatus`, which Task 16's opt-in
    /// auto-repark emits right after it writes the shared
    /// `tx_offset_hold_hz` atomic — a coordinator-INITIATED write with no
    /// operator keypress, so unlike the `o` modal / Enter-park (which set
    /// `App.tx_offset_hold_hz` directly, optimistically, before this could
    /// ever arrive), this is the ONLY way the TUI learns of it. Drives the
    /// TX-placement instrument's park line + title-bar HOLD chip and
    /// re-stamps `parked_since` so "holding N min" reflects the fresh
    /// park, not the stale one.
    TxOffsetUpdate {
        /// New held TX offset in Hz, or 0 for unheld/Auto.
        offset_hz: u64,
    },
    /// Fox-mode authoritative echo. Sent by the coordinator's `SetFoxMode`
    /// handler on every path — successful engage, refused engage (TX policy
    /// blocks initiation), and disengage — carrying the **actual** resulting
    /// state.  The TUI sets `app.fox_mode` from this, overriding the
    /// optimistic Shift+X flip so the FOX chip is never stuck in a desync.
    FoxModeUpdate {
        /// `true` if Fox mode is now active; `false` if refused or disengaged.
        on: bool,
    },
    /// TX-frequency-mode authoritative seed (PAN-270). Sent once by the
    /// coordinator relay at startup — the missing sibling of the
    /// `TxPolicyUpdate`/`FoxModeUpdate`/`DecodeEffortUpdate` seeds — so a
    /// session-restored Auto mode is shown from frame 1 and the `f` chip can
    /// never disagree with the shared atomic. The `f` key handler still flips
    /// optimistically; this seed lands before the first render.
    TxFreqModeUpdate {
        /// The restored/current TX-frequency mode.
        mode: pancetta_core::TxFreqMode,
    },
    /// Available audio devices, enumerated by the coordinator (which owns
    /// the `pancetta-audio` host) and pushed to the TUI once at startup so
    /// the `d` device-selection picker can list them. Each entry is
    /// `(name, is_default)`. The TUI is a passive renderer — it never
    /// enumerates hardware itself.
    DeviceListUpdate {
        input: Vec<(String, bool)>,
        output: Vec<(String, bool)>,
        current_output: Option<String>,
    },
    /// Current rig config + enumerated serial ports (PAN-59) so the `i`
    /// rig-picker modal can pre-populate with live values. Pushed at
    /// startup and again in answer to every `TuiCommand::RequestRigConfig`
    /// (PAN-60), so the `i` picker lists ports that appeared after startup;
    /// while the open picker has edits, or when `select_seq` shows the reply
    /// predates the operator's latest submit, the TUI merges only the port
    /// and bookmark lists (`App::apply_rig_config_update`). The TUI is a
    /// passive renderer — it never enumerates serial ports itself,
    /// mirroring `DeviceListUpdate` above.
    RigConfigUpdate {
        available_ports: Vec<String>,
        current_model: String,
        current_port: String,
        current_baud_rate: u32,
        current_ptt_method: pancetta_config::rig::PttMethod,
        /// Saved rig-config bookmarks (PAN-61), pushed at startup and in
        /// answer to every `TuiCommand::RequestRigConfig` (PAN-60)
        /// alongside the live values so the `b` load overlay has data from
        /// frame 1.
        bookmarks: Vec<pancetta_config::rig::RigBookmark>,
        /// How many `TuiCommand::SelectRig` the coordinator had handled when
        /// it read these values (PAN-60 review). Fewer than the TUI has sent
        /// means the reply predates the operator's latest submit, so the TUI
        /// takes only its port and bookmark lists.
        select_seq: u64,
    },
    /// Saved rig-config bookmarks changed (PAN-61: after a `SaveRigBookmark`
    /// or `DeleteRigBookmark` command). Full resync, mirroring
    /// `DxWatchlistUpdate`'s bulk-replace style — never a diff.
    RigBookmarksUpdate {
        bookmarks: Vec<pancetta_config::rig::RigBookmark>,
    },
    /// Rig connection state for the station-panel badge. Pushed by the
    /// coordinator relay from the hamlib connect/poll loop.
    RigStatusUpdate {
        /// Current rig connection state.
        state: crate::app::RigConnDisplay,
    },
    /// Whether TX audio is routed to the system default output rather than an
    /// explicit rig CODEC (the "PTT keys, audio on speakers" misconfig).
    /// Drives a persistent station-panel warning badge.
    AudioOutputDefault {
        /// `true` = system-default fallback (misconfig).
        is_default: bool,
    },
    /// The configured `[audio] input_device` was not found and RX capture is
    /// running on a fallback device (RX mirror of `AudioOutputDefault`).
    AudioInputFallback {
        /// `true` = capture is on a fallback device, not the configured one.
        active: bool,
    },
    /// TX-placement instrument snapshot, relayed from the coordinator's
    /// `MessageType::TxPlacementUpdate` (which carries a
    /// `pancetta_qso::frequency::PlacementSnapshot`). The relay
    /// (`tui_relay.rs`) converts it to the TUI-local `PlacementView` field-
    /// for-field so `pancetta-tui` never depends on `pancetta-qso`.
    TxPlacementUpdate {
        /// TUI-local mirror of the qso-crate snapshot.
        view: crate::app::PlacementView,
    },
    /// Currently-watchlisted callsigns (#197 DX watchlist). Full resync each
    /// time — `App::apply_dx_watchlist` bulk-replaces, never diffs.
    DxWatchlistUpdate {
        callsigns: Vec<String>,
        pinned: Vec<String>,
    },
    /// Ring the configured terminal bell.
    AlertBell,
    /// A station's US state/territory became known (PAN-85). Sent at most
    /// once per callsign per sender, and only when a value actually exists,
    /// so a state learned later in the session still propagates.
    StationState {
        callsign: String,
        state: String,
    },
    /// The relay rescored a station's latest decode after a QSO with it ended
    /// (PAN-94), so new worked or failure history reaches DX Hunter before
    /// that station is decoded again.
    DxRankRefresh {
        callsign: String,
        score: u32,
        factors: pancetta_qso::priority::PriorityFactors,
        /// The rescored inputs came from a same-host WSJT-X decode (PAN-381).
        /// It applies only to a row of the same origin.
        external: bool,
    },
}

/// Commands sent from TUI
/// Status line for `{ } b B` while the waterfall is not the focused,
/// on-screen panel (PAN-389).
const WATERFALL_FOCUS_HINT: &str =
    "Focus the waterfall (Monitor view, Tab) to change its gain or palette";

/// Status line for `n` / `Shift+N` while another panel is focused (PAN-566).
const BAND_FILTER_FOCUS_HINT: &str = "Focus Band Activity (1 or Tab) to filter it";

/// Status line when the Band Activity filter-text prompt opens (PAN-566).
const BAND_FILTER_PROMPT_STATUS: &str = "Filter Band Activity: type part of a call, grid or entity";

/// PAN-419: a jump key (`1`-`5`) focuses its panel only when the screen
/// shows it; otherwise focus stays put and the status line says why.
fn focus_jump(app: &mut App, panel: crate::app::ActivePanel, name: &str) {
    let text = if app.panel_is_drawn(panel) {
        app.active_panel = panel;
        format!("Panel: {name}")
    } else {
        format!(
            "{name} is not shown in {}",
            crate::presentation::view_message(app.active_view)
        )
    };
    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
}

#[derive(Debug, Clone)]
pub enum TuiCommand {
    /// Add or remove an operator watchlist pin.
    WatchlistToggle { callsign: String },
    /// Change frequency
    SetFrequency { vfo: u8, frequency: u64 },
    /// Enable/disable rig split (RX dial ≠ TX dial). `tx_frequency` is the
    /// split TX dial in Hz (ignored when `enabled == false`).
    SetSplit { enabled: bool, tx_frequency: u64 },
    /// Start CQ
    StartCq {
        /// Operator's TX audio offset (Hz) from the waterfall cursor.
        frequency_offset: f64,
    },
    /// Stop CQ
    StopCq,
    /// Send message
    SendMessage {
        text: String,
        /// Operator's TX audio offset (Hz) from the waterfall cursor.
        frequency_offset: f64,
    },
    /// Toggle PTT
    TogglePtt,
    /// Abort the in-flight TX without exiting pancetta. Operator-pressed `h`.
    /// Distinct from `q` (whole-app shutdown, with confirm) and `s`/StopCq
    /// (turn off repeating CQ). Drops PTT within ~150ms via the same
    /// PttGuard mechanism the shutdown path uses.
    StopTx,
    /// Operator pressed `t` — find and hold the clearest TX audio offset.
    /// TUI-local trigger: the handler prefers
    /// `App::find_clear_offset_preferring_placement` (the authoritative
    /// TX-placement snapshot, parity-aware) and falls back to
    /// `App::find_clear_offset` (local heuristic) when no snapshot has
    /// arrived yet. The pick is committed via the existing `SetTxOffset`
    /// command — the same path the `o` modal and TxPlacement-panel Enter
    /// use — rather than only moving the local cursor with no lasting
    /// effect (FQ-F8: this variant itself is never constructed/sent; it
    /// documents the trigger the local handler realizes).
    #[allow(dead_code)]
    // Part of the TuiCommand API for future remote-control or scripting use
    FindClearOffset,
    /// Toggle a single-tone tune transmission for antenna tuning. Maps
    /// to Shift+T. First press starts a 12-second tone; subsequent press
    /// while a tune is active aborts it. `h` (halt TX) also aborts.
    /// Coordinator owns the tone-active state; the TUI just sends the
    /// toggle.
    ToggleTune,
    /// Start a one-shot Tune carrier calibration; h halts it.
    StartDriveCalibration,
    /// Adjust station TX audio drive by one signed dB step.
    AdjustTxDrive { delta_db: i8 },
    /// Toggle Auto or Manual TX drive on the effective TX band.
    ToggleTxDriveMode,
    /// Call a station (click-to-call from band activity)
    CallStation {
        callsign: String,
        frequency: u64,
        dx_parity: Option<pancetta_core::slot::SlotParity>,
    },
    /// PAN-287: call a DX Hunter network spot (cluster/cqdx row never heard
    /// locally). The TUI resolved the spot's standard dial for the active
    /// mode and its audio offset (`spot RF − dial`, `None` when outside
    /// 200-2900 Hz). The coordinator admits it, QSYs the rig first when the
    /// dial differs (waiting for PTT-off), then opens the call — at
    /// `audio_offset_hz`, or at the frequency allocator's pick when `None`.
    CallNetworkSpot {
        callsign: String,
        /// Band name from the operator's band list (status lines only).
        band: String,
        /// Standard FT8/FT4 dial for the spot, in Hz.
        dial_hz: u64,
        /// The spot's audio offset on that dial; `None` = allocator's choice.
        audio_offset_hz: Option<u64>,
    },
    /// Reply to a station calling US (from the Callers panel), opening the
    /// exchange at the operator-chosen sequence step (smart default +
    /// override) rather than always sending our grid.
    RespondToCaller {
        /// The caller's callsign.
        callsign: String,
        /// Audio offset (Hz) where we heard them / will reply.
        frequency: u64,
        /// The slot parity the caller transmits on, if known.
        dx_parity: Option<pancetta_core::slot::SlotParity>,
        /// Which rung of the exchange ladder to open at.
        step: pancetta_core::ResponseStep,
        /// Our measured SNR of the caller (drives the report we send).
        snr: Option<f32>,
    },
    /// Clear decoded messages
    ClearMessages,
    /// Request status
    RequestStatus,
    /// Select audio devices by name
    SelectDevice {
        input_device: Option<String>,
        output_device: Option<String>,
    },
    /// Switch the live rig config (PAN-59): model, serial port, baud rate,
    /// and PTT method, mirroring `SelectDevice` for audio. Unlike
    /// `SelectDevice`'s independent input/output axes, this modal is a
    /// single form — all four fields always carry a definite value (no
    /// `Option`/"leave unchanged" semantics).
    SelectRig {
        model: String,
        port: String,
        baud_rate: u32,
        ptt_method: pancetta_config::rig::PttMethod,
    },
    /// Read the live rig preamp and attenuator and save them for the current band.
    SaveReceiveGainPreset,
    /// Save the rig picker's current 4 form values as a named bookmark
    /// (PAN-61). Save-as-name semantics: overwrites an existing bookmark
    /// with the same name, else appends. Pure config-list mutation — never
    /// touches the live rig connection or Hamlib reconnect path.
    SaveRigBookmark {
        name: String,
        model: String,
        port: String,
        baud_rate: u32,
        ptt_method: pancetta_config::rig::PttMethod,
    },
    /// Delete a saved rig-config bookmark by name (PAN-61). No-op if the
    /// name doesn't match any saved bookmark.
    DeleteRigBookmark { name: String },
    /// Ask the coordinator for a fresh `RigConfigUpdate` (PAN-60), sent
    /// each time the `i` rig picker opens so a serial port that appeared
    /// after startup (a newly plugged-in rig) is listed without a restart.
    /// The coordinator enumerates off its relay loop and replies
    /// asynchronously; until the reply lands the picker shows the
    /// last-known list.
    RequestRigConfig,
    /// PAN-569: ask the heard-by task for a fresh PSKReporter query, sent
    /// when the heard-by view opens with heard-by on. The client refuses it
    /// inside its five-minute floor, so the view then shows the saved reports.
    RefreshHeardBy,
    /// User requested quit
    Quit,
    /// Operator pressed the emergency-stop key (`Q` / `q` with Shift).
    /// hb-161: Phase 5 safety driver. One keypress halts everything the
    /// station is doing without exiting pancetta. The coordinator's
    /// command-forwarding task aborts any in-flight TX, disables
    /// autonomous mode at runtime, stops the repeating-CQ loop and any
    /// active tune tone, and logs the event at WARN with
    /// `target: "operator.override"`.
    ///
    /// Distinct from:
    /// - `Quit` (whole-app shutdown via the `q` confirm modal)
    /// - `StopTx` (halt current TX only; autonomous keeps running)
    /// - `StopCq` (turn off repeating CQ only)
    OperatorEmergencyStop,
    /// Operator pressed `a` — toggle the autonomous runtime gate.
    /// The coordinator flips the SAME `autonomous_enabled_runtime`
    /// flag that `OperatorEmergencyStop` clears, so Shift+Q → `a`
    /// is the documented safety-recovery path: emergency stop
    /// disables autonomous TX, `a` re-enables it. Re-enabling never
    /// starts a transmission directly — it only re-opens the gate
    /// the autonomous decision loop checks before dispatching TX
    /// (which has its own slot/priority/QSO gates).
    ToggleAutonomous,
    /// Operator pressed `k` — abort the currently selected QSO. The
    /// coordinator cancels it (→ Failed{UserCancelled}, callsign mapping
    /// cleared). No-op when no QSO is selected.
    AbortQso { qso_id: String },
    /// Operator pressed `r` — re-send the most recent message we
    /// transmitted in the selected QSO. No-op when no QSO is selected.
    ResendQso { qso_id: String },
    /// Operator pressed `g` — cycle the global tri-state TX policy
    /// (Full → RespondOnly → Disabled → Full). The coordinator updates
    /// the shared `tx_policy` atomic and echoes the new state back as a
    /// `TxPolicyUpdate` for the bold TX banner. RespondOnly suppresses all
    /// new initiations (CQ, hunting) while keeping in-progress QSOs and
    /// answering callers; Disabled is a hard RX-only mute.
    CycleTxPolicy,
    /// Operator requested a read-only QRZ lookup of the focused station.
    LookupCallsign { callsign: String },
    /// Operator pressed Shift+M: cycle the station-wide operating mode
    /// FT8 → FT4 → FT8 (FT8 → FT4 → FT2 → FT8 with the `ft2` feature).
    /// Unlike `CycleTxPolicy` this can be REFUSED
    /// (a QSO is active) — the coordinator relay does not optimistically
    /// flip anything locally; it waits for either a `ModeUpdate` (success)
    /// or a `StatusUpdate` (refusal) echo.
    CycleOperatingMode {
        /// PAN-532: the TUI's dial-command count when Shift+M was pressed,
        /// echoed back in `ModeUpdate`.
        dial_seq: u64,
    },
    /// Operator pressed `e`: cycle the live decode-effort preset Eco →
    /// Standard → Deep → Max → Auto → Eco (decoder-speed-overhaul Task 15).
    /// Unlike `CycleOperatingMode` this can NEVER be refused — a budget
    /// change never invalidates in-flight decode state (spec §6.2), so
    /// there is no active-QSO gate. No optimistic local flip: the TUI
    /// waits for the coordinator's authoritative `DecodeEffortUpdate` echo,
    /// since only the coordinator knows the resolved hardware tier `Auto`
    /// needs to pick the right budget.
    CycleDecodeEffort,
    /// Operator pressed `{` or `}` with the waterfall focused (PAN-389). The
    /// TUI has already applied the new absolute gain; the coordinator only
    /// persists it to the session file and sends no echo.
    SetWaterfallGain { gain_db: f32 },
    /// Operator pressed `b` or `B` with the waterfall focused (PAN-389). The
    /// TUI has already applied the new palette; the coordinator only persists
    /// it to the session file and sends no echo.
    SetWaterfallPalette {
        palette: pancetta_config::ui::WaterfallPalette,
    },
    /// Operator pressed `f`: toggle the TX-frequency mode Hold ↔ Auto. The
    /// coordinator flips the shared `tx_freq_mode` atomic. Hold (default) keeps
    /// the operator's picked offset sticky; Auto lets pancetta choose/adjust it
    /// (smart allocator, collision jitter, adaptive stall switch/revert, and
    /// the `u` nudge).
    ToggleTxFreqMode,
    /// Operator used the `o` modal to set (or clear) the held TX audio offset.
    /// `Some(hz)` → store `hz` into `tx_offset_hold_hz` AND flip
    /// `tx_freq_mode` to `Hold` so the offset is actually used.
    /// `None` → store `0` into `tx_offset_hold_hz` AND flip `tx_freq_mode` to
    /// `Auto` (clear / release the offset).
    SetTxOffset {
        /// The desired held TX audio offset in Hz, or `None` to clear (→ Auto).
        offset_hz: Option<u64>,
    },
    /// Operator pressed `H` (Shift+H) on the DX Hunter panel to engage Hound
    /// mode on the selected Fox station. The coordinator opens a manual Hound
    /// QSO: calls the Fox low (300–900 Hz), QSYs up (>1000 Hz) when the Fox
    /// answers, and completes on RR73. TX-policy gated (initiation, same as
    /// `CallStation`).
    ///
    /// Note: lowercase `h` is already bound to `StopTx` (halt TX), so Hound
    /// engage uses `Shift+H` as the spec's documented fallback.
    EngageHound {
        /// The Fox's callsign.
        callsign: String,
        /// The Fox's RX audio offset (Hz) — where we hear the Fox; becomes the
        /// `partner_freq` for the relevance gate.
        fox_freq: u64,
        /// The Fox's slot parity (we TX on the opposite). `None` when unknown.
        dx_parity: Option<pancetta_core::slot::SlotParity>,
        /// The Fox's Maidenhead grid square, if known (logging only).
        fox_grid: Option<String>,
    },
    /// Operator pressed `Shift+X` — toggle Fox (DXpedition) mode.
    ///
    /// `x` is already bound to `ClearMessages`, so Fox-mode uses `Shift+X`
    /// (spec's documented fallback). The coordinator's `SetFoxMode` handler
    /// is the authority; the relay reads the current `fox_mode` atomic and
    /// sends `SetFoxMode { on: !current }`. TX-policy gated on engage
    /// (Fox originates CQ = initiation).
    ///
    /// The TUI flips its local `fox_mode` flag optimistically for immediate
    /// chip feedback; the coordinator echoes the authoritative state via the
    /// standard `StatusUpdate` path.
    ToggleFoxMode,
    /// Operator pressed `u`: force an immediate TX-offset nudge (PAN-72) on
    /// whatever is currently active — an in-progress QSO, or the CQ-hunting
    /// offset if none — without leaving Auto TX-freq mode. No fields: unlike
    /// `t`, the target isn't known client-side (the coordinator decides
    /// based on `active_tx_qsos`), so there's no local optimistic state to
    /// flip.
    NudgeTxOffset,
}

/// TUI performance metrics
#[derive(Debug, Default, Clone)]
struct TuiMetrics {
    frames_rendered: u64,
    messages_processed: u64,
    avg_render_time_ms: f64,
    peak_render_time_ms: f64,
    dropped_frames: u64,
}

// Monotonic deadlines are supplied by the loop, so delays coalesce clock ticks.
struct RedrawSchedule {
    dirty: bool,
    urgent: bool,
    last_draw: Option<Instant>,
    next_tick: Instant,
}

impl RedrawSchedule {
    fn new(now: Instant) -> Self {
        Self {
            dirty: true,
            urgent: true,
            last_draw: None,
            next_tick: now + Duration::from_secs(1),
        }
    }
    fn request(&mut self, urgent: bool) {
        self.dirty = true;
        self.urgent |= urgent;
    }
    fn due(&mut self, now: Instant) -> bool {
        if now >= self.next_tick {
            self.request(true);
            self.next_tick += Duration::from_secs(now.duration_since(self.next_tick).as_secs() + 1);
        }
        self.dirty
            && (self.urgent
                || self
                    .last_draw
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(33)))
    }
    fn drawn(&mut self, now: Instant) {
        self.dirty = false;
        self.urgent = false;
        self.last_draw = Some(now);
    }
    fn wait(&self, now: Instant) -> Duration {
        let deadline = if self.dirty {
            if self.urgent {
                now
            } else {
                self.last_draw
                    .map_or(now, |last| last + Duration::from_millis(33))
            }
        } else {
            self.next_tick
        };
        deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(50))
    }
}

fn begin_frame(writer: &mut impl Write) -> io::Result<()> {
    crossterm::queue!(writer, crossterm::terminal::BeginSynchronizedUpdate)
}
fn end_frame(writer: &mut impl Write) -> io::Result<()> {
    let end = crossterm::queue!(writer, crossterm::terminal::EndSynchronizedUpdate);
    let flush = writer.flush();
    end.and(flush)
}
fn record_terminal_size<B: Backend>(
    app: &mut App,
    terminal: &Terminal<B>,
) -> std::result::Result<(), B::Error> {
    let size = terminal.size()?;
    app.terminal_size = (size.width, size.height);
    Ok(())
}

// The output owner is borrowed only inside each operation, never across draw.
fn synchronized_frame<T, R>(
    output: &mut T,
    begin: impl FnOnce(&mut T) -> io::Result<()>,
    draw: impl FnOnce(&mut T) -> io::Result<R>,
    end: impl FnOnce(&mut T) -> io::Result<()>,
) -> io::Result<R> {
    begin(output)?;
    let drawn = draw(output);
    let ended = end(output);
    match drawn {
        Err(error) => Err(error),
        Ok(value) => ended.map(|()| value),
    }
}

impl TuiRunner {
    /// Create new TUI runner
    pub fn new(
        app: Arc<RwLock<App>>,
        config: Config,
        message_rx: Receiver<TuiMessage>,
        message_tx: Sender<TuiCommand>,
        shutdown: Arc<AtomicBool>,
        last_input_ms: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<Self> {
        let terminal_guard = TerminalGuard::acquire();
        // Setup terminal
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        // Force a full repaint on the first draw. Without this, ratatui's
        // first frame diffs against its default-blank buffer and skips any
        // cell that matches the default (e.g. regions a widget leaves
        // unpainted), so the terminal's pre-launch scrollback bleeds through
        // the alternate screen. clear() resets the back buffer so every cell
        // is written on the next draw.
        terminal.clear()?;
        record_terminal_size(
            &mut *app
                .try_write()
                .map_err(|_| anyhow::anyhow!("App locked during terminal startup"))?,
            &terminal,
        )?;

        Ok(Self {
            app,
            dx_need_lookup: None,
            config,
            terminal: Some(terminal),
            terminal_guard: Some(terminal_guard),
            message_rx,
            message_tx,
            shutdown,
            last_input_ms,
            #[cfg(test)]
            dispatched: Vec::new(),
            redraw: RedrawSchedule::new(Instant::now()),
            metrics: TuiMetrics::default(),
        })
    }

    /// Create a TUI runner for unit tests — bypasses `enable_raw_mode`
    /// AND skips terminal construction entirely. `Terminal::new`
    /// internally queries the backend for its size, which on a
    /// `CrosstermBackend(io::stdout())` does a tty ioctl. In a
    /// headless CI runner that ioctl returns `EAGAIN`/
    /// `Resource temporarily unavailable` and the constructor panics.
    /// The key-event unit tests never render, so `terminal = None` is
    /// fine — render-path callsites are gated by `if let Some(t)`.
    #[cfg(test)]
    fn new_for_test(
        app: Arc<RwLock<App>>,
        config: Config,
        message_rx: Receiver<TuiMessage>,
        message_tx: Sender<TuiCommand>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<Self> {
        Ok(Self {
            app,
            dx_need_lookup: None,
            config,
            terminal: None,
            terminal_guard: None,
            message_rx,
            message_tx,
            shutdown,
            last_input_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            dispatched: Vec::new(),
            redraw: RedrawSchedule::new(Instant::now()),
            metrics: TuiMetrics::default(),
        })
    }

    /// Run the TUI main loop
    pub async fn run(mut self) -> Result<()> {
        info!("Starting TUI main loop");

        loop {
            if self.shutdown.load(Ordering::Relaxed) {
                break;
            }
            let before = self.metrics.messages_processed;
            self.process_messages().await?;
            let mut wait = self.redraw.wait(Instant::now());
            if self.metrics.messages_processed > before {
                wait = wait.min(Duration::from_millis(10));
            }
            if event::poll(wait)? && !self.dispatch_event(event::read()?).await? {
                break;
            }
            self.iteration(Instant::now(), |runner| {
                Box::pin(async move { runner.render_frame().await })
            })
            .await?;
        }

        self.cleanup()?;
        info!(
            "TUI main loop completed (frames={}, msgs={})",
            self.metrics.frames_rendered, self.metrics.messages_processed
        );
        Ok(())
    }

    async fn dispatch_event(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::Key(key) if key.kind == crossterm::event::KeyEventKind::Press => {
                self.redraw.request(true);
                return self.handle_key_event(key).await;
            }
            Event::Mouse(mouse)
                if !matches!(mouse.kind, crossterm::event::MouseEventKind::Moved) =>
            {
                let cmd = self.app.write().await.handle_mouse_event(mouse).await?;
                if let Some(cmd) = cmd {
                    self.message_tx.send(cmd)?;
                }
                self.redraw.request(true);
            }
            Event::Resize(width, height) => {
                self.app.write().await.handle_resize(width, height).await?;
                self.redraw.request(true);
            }
            Event::FocusGained => self.redraw.request(true),
            _ => {}
        }
        Ok(true)
    }

    async fn iteration<F>(&mut self, now: Instant, draw: F) -> Result<()>
    where
        F: for<'a> FnOnce(
            &'a mut Self,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>,
        >,
    {
        if !self.redraw.due(now) {
            return Ok(());
        }
        let start = Instant::now();
        draw(self).await?;
        self.redraw.drawn(now);
        self.update_metrics(start.elapsed());
        Ok(())
    }

    async fn prepare_frame(&mut self) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let last = self.last_input_ms.load(Ordering::Relaxed);
        let mut app = self.app.write().await;
        app.autonomous_init_paused = app.autonomous_status.as_ref().is_some_and(|s| s.enabled)
            && (last == 0 || now_ms.saturating_sub(last) >= 120_000);
        app.prune_status();
        app.refresh_dx_need(self.dx_need_lookup.as_deref());
        // PAN-566: the needed filter reads this frame's verdict, so a verdict
        // change can hide the cursor's station; re-clamp like the other lists.
        app.clamp_band_activity_selection();
        app.clamp_dx_hunter_selection();
        app.clamp_callers_selection();
    }

    /// Process incoming messages from message bus
    async fn process_messages(&mut self) -> Result<()> {
        let mut message_count = 0;
        const MAX_MESSAGES_PER_FRAME: usize = 10;

        // Process up to MAX_MESSAGES_PER_FRAME to avoid blocking render
        while message_count < MAX_MESSAGES_PER_FRAME {
            match self.message_rx.try_recv() {
                Ok(message) => {
                    if matches!(message, TuiMessage::DecodedMessage(_)) {
                        // Routine decodes stay quiet at the default INFO filter.
                        debug!("TUI process_messages: received DecodedMessage");
                    }
                    self.handle_message(message).await?;
                    self.redraw.request(false);
                    message_count += 1;
                    self.metrics.messages_processed += 1;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    warn!("TUI message channel disconnected — UI will continue without live data");
                    break;
                }
            }
        }

        Ok(())
    }

    /// Handle incoming message
    async fn handle_message(&mut self, message: TuiMessage) -> Result<()> {
        let mut app = self.app.write().await;

        match message {
            TuiMessage::DecodedMessage(decoded) => {
                let _ = app.add_decoded_message(decoded).await;
            }
            TuiMessage::FrequencyUpdate { vfo: _, frequency } => {
                app.update_frequency(frequency);
            }
            TuiMessage::SignalStrengthUpdate { db_over_s9 } => {
                app.update_signal_strength(db_over_s9);
            }
            TuiMessage::SwrUpdate { swr } => {
                app.update_swr(swr);
            }
            TuiMessage::TxMeterUpdate(reading) => {
                app.update_tx_meter(reading);
            }
            TuiMessage::TxMeterCapability(capability) => {
                app.set_tx_meter_capability(capability);
                if !capability.alc {
                    app.tx_drive_available = false;
                }
            }
            TuiMessage::TxDriveState {
                db,
                ceiling_db,
                mode,
                available,
            } => {
                app.tx_drive = Some((db, ceiling_db));
                app.tx_drive_mode = Some(mode);
                app.tx_drive_available = available
                    && app
                        .tx_meter_capability
                        .is_none_or(|capability| capability.alc);
            }
            TuiMessage::DxSpot {
                callsign,
                frequency,
                mode,
                band,
                spotter: _,
                worked_before,
                needed,
                atno,
                band_needed,
            } => {
                // PAN-345: the cluster's parsed mode, `Unknown` when the
                // comment named none; the band the coordinator derived.
                app.add_dx_spot(
                    callsign,
                    frequency as f64,
                    band,
                    mode.map_or_else(|| "Unknown".to_string(), |m| m.to_string()),
                    0,
                    worked_before,
                    needed,
                    atno,
                    band_needed,
                );
            }
            TuiMessage::Error {
                component: _,
                message,
                code,
            } => {
                app.add_coded_error_message(message, code);
            }
            TuiMessage::ErrorResolved { component, code } => {
                if app.resolve_alerts(code) > 0 {
                    app.set_relay_status(
                        format!("{component} recovered — alert cleared"),
                        pancetta_core::DiagnosticLevel::Info,
                    );
                }
            }
            TuiMessage::QrzLookupUpdate {
                callsign,
                name,
                qth,
                grid,
                country,
                state,
            } => {
                app.qrz_stations.insert(
                    callsign.trim().to_uppercase(),
                    crate::app::QrzStationInfo {
                        name,
                        qth,
                        grid,
                        country,
                        state,
                    },
                );
            }
            TuiMessage::StatusUpdate {
                component,
                status,
                level,
            } => {
                app.update_component_status(component, status, level);
            }
            TuiMessage::CodedStatusUpdate {
                component,
                status,
                level,
                code,
            } => {
                app.update_coded_component_status(component, status, level, code);
            }
            // PAN-287: the coordinator commanded a spot-call QSY; follow it.
            TuiMessage::SpotQsy { dial_hz } => {
                app.apply_spot_qsy(dial_hz);
            }
            TuiMessage::WaterfallUpdate { rows } => {
                app.push_waterfall_rows(rows);
            }
            TuiMessage::SpotGroupUpdate { spots } => {
                app.merge_spot_groups(&spots);
            }
            TuiMessage::AudioLevel { level } => {
                app.audio_level = level;
            }
            TuiMessage::PipelineHealth(health) => {
                app.pipeline_health = Some(health);
                app.prune_acknowledged_readiness();
            }
            TuiMessage::ContestScore(update) => {
                if app
                    .contest_score
                    .as_ref()
                    .is_none_or(|current| update.generation > current.generation)
                {
                    app.contest_score = Some(update);
                }
            }
            TuiMessage::TxSelfParityUpdate(parity) => {
                app.config.station.tx_self_parity = parity;
            }
            TuiMessage::StationReadiness(readiness) => {
                app.station_readiness = Some(readiness);
                app.prune_acknowledged_readiness();
            }
            TuiMessage::ActiveQsosUpdate {
                qsos,
                pending_calls,
            } => {
                app.apply_active_qsos(qsos, pending_calls);
            }
            TuiMessage::QsoHistoryEntry {
                call_sign,
                success,
                completed_at,
                ..
            } => {
                app.push_qso_history(call_sign, success, completed_at);
            }
            TuiMessage::TxFrameLogged {
                text,
                freq_hz,
                timestamp,
                ..
            } => {
                app.add_tx_frame(text, freq_hz, timestamp);
            }
            TuiMessage::AutonomousStatusUpdate(status) => {
                app.update_autonomous_status(status);
            }
            TuiMessage::TxStatus { active } => {
                app.is_transmitting = active;
            }
            TuiMessage::TxQueueUpdate { sending, queued } => {
                app.tx_now_sending = sending;
                app.tx_queued = queued;
            }
            TuiMessage::TxPolicyUpdate { policy } => {
                app.tx_policy = policy;
            }
            TuiMessage::ModeUpdate { mode, dial_seq } => {
                app.station_info.mode = mode;
                app.note_mode_change(dial_seq);
                // A mode switch changes the whole slot/symbol geometry —
                // anything decoded under the old mode is meaningless now.
                // Mirrors the same clear `apply_band_selection` does on a
                // band change.
                app.clear_live_decode_lists();
            }
            TuiMessage::ModeDialConfirmed {
                mode,
                from_hz: _,
                dial_hz,
            } => {
                // Ordered by operator commands, not by the title: a same-band
                // front-panel tune moves only the readback, so the title may
                // differ from the pre-retune dial and still be superseded by
                // nothing. A band key, Shift+F or spot QSY since the switch
                // wins, and the confirmation never changes band.
                let target_hz = (app.station_info.operating_frequency * 1_000_000.0).round() as u64;
                if app.station_info.mode == mode
                    && app.no_dial_command_since_mode_change()
                    && !pancetta_core::types::band::is_band_change(target_hz, dial_hz)
                {
                    app.apply_mode_retune(dial_hz);
                    app.update_frequency(dial_hz);
                }
            }
            TuiMessage::DecodeEffortUpdate { effort, budget_ms } => {
                app.set_decode_effort(effort, budget_ms);
            }
            TuiMessage::SplitUpdate { tx_hz } => {
                app.split_tx_hz = tx_hz;
            }
            TuiMessage::TxOffsetUpdate { offset_hz } => {
                // Whole-branch-review fix: auto-repark (Task 16) writes the
                // shared `tx_offset_hold_hz` atomic with no operator
                // keypress, so this coordinator echo is the ONLY path that
                // updates the TUI's own copy — mirrors what the `o` modal /
                // Enter-park handlers do locally (set the held offset +
                // stamp `parked_since`), plus an explicit
                // `park_coverage_last` reset so the degradation-warning
                // tracker starts a fresh baseline against the NEW
                // frequency instead of comparing against the old one's
                // stale coverage code.
                app.tx_offset_hold_hz = if offset_hz == 0 {
                    None
                } else {
                    Some(offset_hz)
                };
                app.parked_since = if offset_hz == 0 {
                    None
                } else {
                    Some(UtcTimestamp::now())
                };
                app.park_coverage_last = None;
            }
            TuiMessage::FoxModeUpdate { on } => {
                // Authoritative echo from the coordinator — overrides the
                // optimistic Shift+X flip so the FOX chip is always correct.
                app.fox_mode = on;
                // Suggest-never-auto-switch (spec §1): Fox mode benefits from
                // the Run view, but we never change the operator's view for
                // them — just hint that `v` is available.
                if on && app.active_view != crate::view::ActiveView::Run {
                    app.set_relay_status(
                        "FOX on — press v for Run view".to_string(),
                        pancetta_core::DiagnosticLevel::Info,
                    );
                }
            }
            TuiMessage::TxFreqModeUpdate { mode } => {
                // PAN-270: authoritative startup seed from the coordinator's
                // session-restored shared atomic.
                app.tx_freq_mode = mode;
            }
            TuiMessage::DeviceListUpdate {
                input,
                output,
                current_output,
            } => {
                app.set_audio_devices(input, output, current_output);
            }
            TuiMessage::RigConfigUpdate {
                available_ports,
                current_model,
                current_port,
                current_baud_rate,
                current_ptt_method,
                bookmarks,
                select_seq,
            } => {
                app.apply_rig_config_update(
                    available_ports,
                    current_model,
                    current_port,
                    current_baud_rate,
                    current_ptt_method,
                    bookmarks,
                    select_seq,
                );
            }
            TuiMessage::RigBookmarksUpdate { bookmarks } => {
                if app.rig_selection.selected_bookmark_idx >= bookmarks.len() {
                    app.rig_selection.selected_bookmark_idx = bookmarks.len().saturating_sub(1);
                }
                app.rig_selection.bookmarks = bookmarks;
            }
            TuiMessage::RigStatusUpdate { state } => {
                app.rig_connected = state;
            }
            TuiMessage::AudioOutputDefault { is_default } => {
                app.tx_output_default = is_default;
                app.prune_acknowledged_readiness();
            }
            TuiMessage::AudioInputFallback { active } => {
                app.input_fallback = active;
                app.prune_acknowledged_readiness();
            }
            TuiMessage::DiagnosticEvent {
                ts,
                target,
                level,
                text,
                qso_id,
                callsign,
            } => {
                // Task 20d: session QSO counter, counted TUI-side from this
                // same stream (no new bus message) — the coordinator's exact
                // completion text ("QSO with {call} logged (RST …/…)",
                // target "qso", Info) since PR #84.
                if target == "qso"
                    && level == pancetta_core::DiagnosticLevel::Info
                    && text.starts_with("QSO with")
                {
                    app.session_completed += 1;
                }
                if target == "qso"
                    && level == pancetta_core::DiagnosticLevel::Warn
                    && text.starts_with("QSO failed:")
                {
                    app.session_failed += 1;
                }
                if target == "tx.policy" && text.starts_with("dropping stale") {
                    app.session_tx_drops += 1;
                }
                app.push_diagnostic_event(crate::app::DiagnosticEventRecord {
                    ts,
                    target,
                    level,
                    text,
                    qso_id,
                    callsign,
                });
            }
            TuiMessage::RecentQsoOutcome(outcome) => {
                app.push_recent_qso_outcome(outcome);
            }
            TuiMessage::QsoUploadStatuses(statuses) => {
                app.apply_qso_upload_statuses(statuses, UtcTimestamp::now());
            }
            TuiMessage::HeardBy(snapshot) => {
                app.apply_heard_by(snapshot);
            }
            TuiMessage::TxPlacementUpdate { view } => {
                app.apply_placement(view);
            }
            TuiMessage::AlertBell => {
                io::stdout().write_all(b"\x07")?;
                io::stdout().flush()?;
            }
            TuiMessage::DxWatchlistUpdate { callsigns, pinned } => {
                app.apply_dx_watchlist(&callsigns, &pinned);
            }
            TuiMessage::StationState { callsign, state } => {
                app.set_station_state(&callsign, &state);
            }
            TuiMessage::DxRankRefresh {
                callsign,
                score,
                factors,
                external,
            } => {
                app.refresh_local_rank_from(&callsign, score, factors, external);
            }
        }

        Ok(())
    }

    /// Abort the currently selected/pinned QSO (`App::selected_qso_id`),
    /// echoing the target callsign, or fall back to the standard "nothing to
    /// abort" hint when no QSO is active. Shared by `k`'s global handler (any
    /// panel) and the Diagnostics/Recent-QSOs/station-health/Help overlays,
    /// which all let `k` fall through to this even while open (PAN-21;
    /// Help added PAN-24) since they're read-only informational views, not
    /// modals the operator is editing.
    fn abort_selected_qso(&self, app: &mut App) -> Result<()> {
        match (app.selected_qso_id(), app.selected_qso_callsign()) {
            (Some(qso_id), Some(call)) => {
                self.message_tx.send(TuiCommand::AbortQso { qso_id })?;
                {
                    let text = format!("Aborting QSO with {}", call);
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            _ => {
                {
                    let text = "No active QSO to abort".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                };
            }
        }
        Ok(())
    }

    /// Shift+Q emergency stop (hb-161, PAN-113): flip the local banner and
    /// TX policy at once and tell the coordinator to halt the station.
    fn emergency_stop(&self, app: &mut App) -> Result<()> {
        app.stopped_by_operator = true;
        // Emergency stop hard-mutes TX: reflect Disabled in the local
        // banner immediately; the coordinator confirms via
        // TxPolicyUpdate.
        app.tx_policy = pancetta_core::TxPolicy::Disabled;
        {
            let text =
                "STOPPED BY OPERATOR — autonomous off, TX aborted (press Esc to clear banner)"
                    .to_string();
            app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
        };
        warn!(
            target: "operator.override",
            "Operator pressed Q emergency stop key — halting station"
        );
        self.message_tx.send(TuiCommand::OperatorEmergencyStop)?;
        Ok(())
    }

    /// Current terminal viewport, with the legacy headless fallback.
    fn overlay_viewport(&self) -> Rect {
        self.terminal
            .as_ref()
            .and_then(|t| t.size().ok())
            .map(|s| Rect::new(0, 0, s.width, s.height))
            .unwrap_or(Rect::new(0, 0, crate::ui::MIN_TERMINAL_WIDTH, 24))
    }

    fn help_scroll_bounds(&self) -> (u16, u16) {
        let geom = help_overlay_geometry(self.overlay_viewport());
        (geom.max_scroll, geom.body_height.max(1))
    }

    fn health_scroll_bounds(&self, app: &App) -> (u16, u16) {
        crate::ui::health_panel_scroll_bounds(self.overlay_viewport(), app)
    }

    fn clamp_overlay_scroll(&self, scope: crate::keymap::Scope, app: &mut App) {
        match scope {
            crate::keymap::Scope::Help => {
                app.help_scroll = app.help_scroll.min(self.help_scroll_bounds().0)
            }
            crate::keymap::Scope::Health => {
                app.health_scroll = app.health_scroll.min(self.health_scroll_bounds(app).0)
            }
            _ => {}
        }
    }

    /// Resolve a key once and dispatch exactly one operator action.
    async fn handle_key_event(&mut self, key: KeyEvent) -> Result<bool> {
        // Operator-presence stamp (FCC §97.221): ANY key the operator presses is
        // proof they are at the console, which lets the autonomous engine
        // initiate contact for the presence window. Stamp before routing so even
        // navigation/no-op keys count as presence.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.last_input_ms
            .store(now_ms, std::sync::atomic::Ordering::Relaxed);

        let mut app = self.app.write().await;

        // Global emergency stop precedes all dialog chords and text entry.
        let ctx = crate::keymap::KeyContext::from_app(&app);
        let action = crate::keymap::resolve(&ctx, key);
        // Help and Health clamp even swallowed keys, except emergency stop.
        if action != Some(Action::EmergencyStop) {
            self.clamp_overlay_scroll(ctx.scope, &mut app);
        }
        let Some(action) = action else {
            return Ok(true);
        };
        #[cfg(test)]
        self.dispatched.push(action);

        match action {
            Action::TxDriveDown | Action::TxDriveUp => {
                self.message_tx.send(TuiCommand::AdjustTxDrive {
                    delta_db: if action == Action::TxDriveDown { -1 } else { 1 },
                })?;
            }
            Action::ToggleTxDriveMode => {
                self.message_tx.send(TuiCommand::ToggleTxDriveMode)?;
            }
            Action::AckOutOfBand => {
                app.out_of_band_ack_visible = false;
                {
                    let text = "Out-of-band TX acknowledged".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::ConfirmQuit => {
                app.quit_confirm_visible = false;
                let _ = self.message_tx.send(TuiCommand::Quit);
                return Ok(false);
            }

            Action::CancelQuit => {
                app.quit_confirm_visible = false;
                {
                    let text = "Quit cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::HelpScrollUp => app.help_scroll = app.help_scroll.saturating_sub(1),

            Action::HelpScrollDown => {
                let (max_scroll, _) = self.help_scroll_bounds();
                app.help_scroll = app.help_scroll.saturating_add(1).min(max_scroll)
            }

            Action::HelpPageUp => {
                let (_, page) = self.help_scroll_bounds();
                app.help_scroll = app.help_scroll.saturating_sub(page)
            }

            Action::HelpPageDown => {
                let (max_scroll, page) = self.help_scroll_bounds();
                app.help_scroll = app.help_scroll.saturating_add(page).min(max_scroll)
            }

            Action::HelpTop => app.help_scroll = 0,

            Action::HelpBottom => {
                let (max_scroll, _) = self.help_scroll_bounds();
                app.help_scroll = max_scroll
            }

            Action::CancelDevicePicker => {
                app.device_selection.visible = false;
                {
                    let text = "Device selection cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::DevicePickerSwitchList => {
                app.device_selection.toggle_panel();
            }

            Action::DevicePickerUp => {
                app.device_selection.move_up();
            }

            Action::DevicePickerDown => {
                app.device_selection.move_down();
            }

            Action::ApplyDevices => {
                let input = app.device_selection.selected_input_name();
                let output = app.device_selection.selected_output_name();
                app.device_selection.visible = false;

                let msg = format!(
                    "Devices: IN={} OUT={}",
                    input.as_deref().unwrap_or("(none)"),
                    output.as_deref().unwrap_or("(none)")
                );
                {
                    let text = msg;
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };

                self.message_tx.send(TuiCommand::SelectDevice {
                    input_device: input,
                    output_device: output,
                })?;
            }

            Action::CancelBookmarkName => {
                app.rig_selection.naming_bookmark = false;
                app.rig_selection.bookmark_name_input.clear();
                {
                    let text = "Save bookmark cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::BookmarkNameBackspace => {
                app.rig_selection.pop_bookmark_name_char();
            }

            Action::BookmarkNameChar(c) => {
                app.rig_selection.push_bookmark_name_char(c);
            }

            Action::SaveBookmark => {
                let name = app.rig_selection.bookmark_name_input.trim().to_string();
                let port = app.rig_selection.selected_port();
                if name.is_empty() {
                    {
                        let text = "Bookmark name cannot be empty".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                } else if port.is_empty() {
                    // Mirrors the I-2b fix on the main form's Enter
                    // key (below): an empty port would silently
                    // reselect whatever device happens to be first
                    // in `available_ports` on load. Refuse instead.
                    {
                        let text = "No port selected — cannot save bookmark".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                } else {
                    app.rig_selection.naming_bookmark = false;
                    app.rig_selection.bookmark_name_input.clear();
                    self.message_tx.send(TuiCommand::SaveRigBookmark {
                        name,
                        model: app.rig_selection.model.clone(),
                        port,
                        baud_rate: app.rig_selection.selected_baud(),
                        ptt_method: app.rig_selection.selected_ptt(),
                    })?;
                    {
                        let text = "Saving bookmark…".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
            }

            Action::CancelBookmarkList => {
                app.rig_selection.bookmark_overlay_visible = false;
                {
                    let text = "Load bookmark cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::BookmarkListUp => {
                app.rig_selection.move_bookmark_selection_up();
            }

            Action::BookmarkListDown => {
                app.rig_selection.move_bookmark_selection_down();
            }

            Action::LoadBookmark => {
                if app.rig_selection.bookmarks.is_empty() {
                    {
                        let text = "No saved bookmarks".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                } else {
                    let idx = app.rig_selection.selected_bookmark_idx;
                    // I-12 fix (PAN-61 review round 5): load_bookmark
                    // now rejects (rather than partially applying)
                    // a bookmark with an unrepresentable baud/PTT
                    // value -- surface that reason and keep the
                    // overlay open so the operator can pick a
                    // different bookmark or Esc out, instead of
                    // silently closing on a load that didn't fully
                    // happen.
                    match app.rig_selection.load_bookmark(idx) {
                        Ok(()) => {
                            app.rig_selection.bookmark_overlay_visible = false;
                            {
                                let text = "Bookmark loaded — Enter to apply".to_string();
                                app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                            };
                        }
                        Err(reason) => {
                            {
                                let text = reason;
                                app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                            };
                        }
                    }
                }
            }

            Action::DeleteBookmark => {
                if let Some(bookmark) = app
                    .rig_selection
                    .bookmarks
                    .get(app.rig_selection.selected_bookmark_idx)
                {
                    let name = bookmark.name.clone();
                    self.message_tx
                        .send(TuiCommand::DeleteRigBookmark { name })?;
                    {
                        let text = "Deleting bookmark…".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
            }

            Action::CancelRigPicker => {
                // I-3 fix (PAN-59 final review): restore the live
                // fields from the committed snapshot BEFORE hiding the
                // modal, so an abandoned edit (e.g. garbage typed into
                // Model) doesn't linger in `RigSelectionState` to be
                // picked up by a LATER, unrelated Enter press the next
                // time the modal opens.
                app.rig_selection.restore_committed();
                app.rig_selection.visible = false;
                {
                    let text = "Rig config picker cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::RigNextField => {
                app.rig_selection.next_field();
            }

            Action::RigFieldUp => {
                app.rig_selection.move_up();
            }

            Action::RigFieldDown => {
                app.rig_selection.move_down();
            }

            Action::RigModelBackspace => {
                app.rig_selection.pop_model_char();
            }

            Action::RigModelChar(c) => {
                app.rig_selection.push_model_char(c);
            }

            Action::OpenBookmarkList => {
                app.rig_selection.bookmark_overlay_visible = true;
                app.rig_selection.selected_bookmark_idx = 0;
                {
                    let text =
                        "Load bookmark (Up/Down: select, Enter: load, x: delete, Esc: cancel)"
                            .to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::StartBookmarkName => {
                app.rig_selection.naming_bookmark = true;
                app.rig_selection.bookmark_name_input.clear();
                {
                    let text = "Name this bookmark (Enter: save, Esc: cancel)".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::ApplyRig => {
                let port = app.rig_selection.selected_port();
                if port.is_empty() {
                    // I-2b fix (PAN-59 final review): no ports were
                    // enumerated (or none is selected) -- submitting
                    // now would persist `port = ""` into
                    // ~/.pancetta/pancetta.toml, destroying whatever
                    // was previously configured there. Refuse and keep
                    // the modal open instead.
                    {
                        let text = "No port selected — cannot apply".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                } else {
                    app.rig_selection.visible = false;
                    self.message_tx.send(TuiCommand::SelectRig {
                        model: app.rig_selection.model.clone(),
                        port,
                        baud_rate: app.rig_selection.selected_baud(),
                        ptt_method: app.rig_selection.selected_ptt(),
                    })?;
                    // I-3 fix (PAN-59 final review): sync the committed
                    // snapshot to the just-applied values so a later
                    // open/cancel cycle doesn't revert past them.
                    app.rig_selection.snapshot_committed();
                    // PAN-60 review: replies read before the coordinator
                    // handles this SelectRig must not revert the form.
                    app.rig_selection.submits_sent += 1;
                    {
                        let text = "Applying rig config…".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
            }

            Action::CloseWatchlistModal => app.watchlist_modal.visible = false,

            Action::WatchlistBackspace => {
                app.watchlist_modal.buffer.pop();
            }

            Action::WatchlistChar(c) => app.watchlist_modal.buffer.push(c),

            Action::SubmitWatchlist => {
                let callsign = app.watchlist_modal.buffer.trim().to_uppercase();
                if callsign.is_empty() {
                    {
                        let text = "Enter a callsign to watch".into();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                } else {
                    let action = if app.pinned_callsigns.contains(&callsign) {
                        "removed from"
                    } else {
                        "added to"
                    };
                    {
                        let text = format!("{callsign} {action} watchlist");
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                    self.message_tx
                        .send(TuiCommand::WatchlistToggle { callsign })?;
                    app.watchlist_modal.visible = false;
                }
            }

            Action::CancelFreqModal => {
                app.freq_modal.visible = false;
                {
                    let text = "Frequency entry cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::FreqModalSwitchField => {
                app.freq_modal.field = match app.freq_modal.field {
                    crate::app::FreqModalField::RxDial => crate::app::FreqModalField::TxSplit,
                    crate::app::FreqModalField::TxSplit => crate::app::FreqModalField::RxDial,
                };
            }

            Action::FreqModalChar(c) => match app.freq_modal.field {
                crate::app::FreqModalField::RxDial => app.freq_modal.rx_buffer.push(c),
                crate::app::FreqModalField::TxSplit => app.freq_modal.tx_buffer.push(c),
            },

            Action::FreqModalBackspace => match app.freq_modal.field {
                crate::app::FreqModalField::RxDial => {
                    app.freq_modal.rx_buffer.pop();
                }
                crate::app::FreqModalField::TxSplit => {
                    app.freq_modal.tx_buffer.pop();
                }
            },

            Action::SubmitFreqModal => {
                let rx_hz = crate::app::parse_mhz_to_hz(&app.freq_modal.rx_buffer);
                let tx_hz = crate::app::parse_mhz_to_hz(&app.freq_modal.tx_buffer); // None = simplex
                match rx_hz {
                    None => {
                        {
                            let text = "Invalid RX dial — enter MHz e.g. 14.085".to_string();
                            app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                        };
                    }
                    Some(rx) => {
                        app.freq_modal.visible = false;
                        self.message_tx.send(TuiCommand::SetFrequency {
                            vfo: 0,
                            frequency: rx,
                        })?;
                        app.apply_manual_qsy(rx);
                        let (split_enabled, split_freq) = match tx_hz {
                            Some(tx) => (true, tx),
                            None => (false, 0),
                        };
                        app.split_tx_hz = split_freq;
                        self.message_tx.send(TuiCommand::SetSplit {
                            enabled: split_enabled,
                            tx_frequency: split_freq,
                        })?;
                        // Out-of-band check on the effective TX RF + current offset.
                        let tx_dial = if split_enabled { split_freq } else { rx };
                        let tx_rf = tx_dial + app.tx_frequency_offset as u64;
                        if crate::app::tx_rf_out_of_band_plan(tx_rf, &app.config.band_plan)
                            && !app.out_of_band_warned
                        {
                            app.out_of_band_warned = true;
                            app.out_of_band_ack_visible = true;
                            app.out_of_band_rf_hz = tx_rf;
                        }
                        {
                            let text = if split_enabled {
                                format!(
                                    "Dial {:.3} MHz, SPLIT TX {:.3} MHz",
                                    rx as f64 / 1e6,
                                    split_freq as f64 / 1e6
                                )
                            } else {
                                format!("Dial {:.3} MHz (simplex)", rx as f64 / 1e6)
                            };
                            app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                        };
                        app.freq_modal.rx_buffer.clear();
                        app.freq_modal.tx_buffer.clear();
                        app.freq_modal.field = crate::app::FreqModalField::RxDial;
                    }
                }
            }

            Action::CancelOffsetModal => {
                app.offset_modal.visible = false;
                {
                    let text = "TX offset entry cancelled".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            Action::OffsetModalChar(c) => {
                app.offset_modal.buffer.push(c);
            }

            Action::OffsetModalBackspace => {
                app.offset_modal.buffer.pop();
            }

            Action::SubmitOffsetModal => {
                let trimmed = app.offset_modal.buffer.trim().to_string();
                if trimmed.is_empty() {
                    // Blank → clear held offset → Auto
                    app.offset_modal.visible = false;
                    app.offset_modal.buffer.clear();
                    app.tx_offset_hold_hz = None;
                    app.tx_freq_mode = pancetta_core::TxFreqMode::Auto;
                    {
                        let text = "TX offset auto (Tx=Rx)".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                    self.message_tx
                        .send(TuiCommand::SetTxOffset { offset_hz: None })?;
                } else {
                    match crate::app::parse_hz(&trimmed) {
                        Some(hz)
                            if (crate::app::operator_tx_offset_range().0
                                ..=crate::app::operator_tx_offset_range().1)
                                .contains(&hz) =>
                        {
                            app.offset_modal.visible = false;
                            app.offset_modal.buffer.clear();
                            app.tx_offset_hold_hz = Some(hz);
                            app.tx_freq_mode = pancetta_core::TxFreqMode::Hold;
                            {
                                let text = format!("TX offset held @ {} Hz", hz);
                                app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                            };
                            self.message_tx.send(TuiCommand::SetTxOffset {
                                offset_hz: Some(hz),
                            })?;
                        }
                        _ => {
                            {
                                let text = format!(
                                    "Invalid offset — enter {} to {} Hz (blank = Auto)",
                                    crate::app::operator_tx_offset_range().0,
                                    crate::app::operator_tx_offset_range().1
                                );
                                app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                            };
                        }
                    }
                }
            }

            Action::CancelCompose => {
                app.cancel_compose_mode();
            }

            Action::SendCompose => {
                let text = app.get_input_text();
                if text.trim().is_empty() {
                    app.cancel_compose_mode();
                } else {
                    self.message_tx.send(TuiCommand::SendMessage {
                        text: text.clone(),
                        frequency_offset: app.tx_frequency_offset,
                    })?;
                    app.clear_input();
                    app.compose_mode = false;
                    {
                        let text = format!("TX sent: {}", text);
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
            }

            Action::ComposeBackspace => {
                app.delete_char();
            }

            Action::ComposeChar(c) => {
                app.input_char(c);
            }

            Action::CloseDiagnostics => {
                app.show_diagnostics = false;
            }

            Action::DiagnosticsUp => {
                app.diagnostics_scroll = app.diagnostics_scroll.saturating_sub(1);
            }

            Action::DiagnosticsDown => {
                let max = app.diagnostic_events.len().saturating_sub(1);
                app.diagnostics_scroll = (app.diagnostics_scroll + 1).min(max);
            }

            Action::CloseHealth => {
                app.show_health = false;
            }

            Action::HealthScrollUp => app.health_scroll = app.health_scroll.saturating_sub(1),

            Action::HealthScrollDown => {
                let (max_scroll, _) = self.health_scroll_bounds(&app);
                app.health_scroll = app.health_scroll.saturating_add(1).min(max_scroll)
            }

            Action::HealthPageUp => {
                let (_, page) = self.health_scroll_bounds(&app);
                app.health_scroll = app.health_scroll.saturating_sub(page)
            }

            Action::HealthPageDown => {
                let (max_scroll, page) = self.health_scroll_bounds(&app);
                app.health_scroll = app.health_scroll.saturating_add(page).min(max_scroll)
            }

            Action::HealthTop => app.health_scroll = 0,

            Action::HealthBottom => {
                let (max_scroll, _) = self.health_scroll_bounds(&app);
                app.health_scroll = max_scroll
            }

            Action::CloseRecentQsos => {
                app.show_recent_qsos = false;
            }

            Action::RecentQsosUp => {
                app.recent_qsos_scroll = app.recent_qsos_scroll.saturating_sub(1);
            }

            Action::RecentQsosDown => {
                let max = app.recent_qsos.len().saturating_sub(1);
                app.recent_qsos_scroll = (app.recent_qsos_scroll + 1).min(max);
            }

            Action::CloseWhy => app.show_why = false,

            Action::WhyUp => app.why_scroll = app.why_scroll.saturating_sub(1),

            Action::WhyDown => app.why_scroll = app.why_scroll.saturating_add(1),

            Action::CloseHeardBy => app.show_heard_by = false,

            Action::HeardByUp => app.heard_by_scroll = app.heard_by_scroll.saturating_sub(1),

            Action::HeardByDown => {
                let inner_height = crate::ui::heard_by::modal_area(self.overlay_viewport())
                    .height
                    .saturating_sub(2);
                let max = crate::ui::heard_by::max_scroll(&app, inner_height);
                app.heard_by_scroll = (app.heard_by_scroll + 1).min(max);
            }

            Action::ClearStopBanner => {
                app.stopped_by_operator = false;
                {
                    let text = "Operator-stop banner cleared".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                };
            }

            // `z` panel zoom: Esc restores the normal view layout (in
            // addition to `z` itself toggling it off). Guarded so it only
            // fires when nothing else claimed this Esc press above.
            Action::ClearZoom => {
                app.zoomed = false;
                // PAN-419: the panel zoom showed may be one this view does
                // not draw.
                app.focus_a_drawn_panel();
                {
                    let text = "Zoom cleared".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            // PAN-89: acknowledge every visible yellow readiness warning (and
            // sticky alert). Red blockers can't be acknowledged — they clear
            // only when resolved. Not a TX key, so no Ctrl/Alt guard (PAN-112:
            // crossterm sets SHIFT on `!`, so match the char alone).
            Action::AckReadiness => {
                let acknowledged = app.acknowledge_readiness();
                let anything_visible = crate::readiness::readiness_items(&app)
                    .iter()
                    .any(|i| i.is_visible());
                {
                    let text = if acknowledged > 0 {
                        format!("Acknowledged {acknowledged} warning(s) — Shift+S lists them")
                    } else if anything_visible {
                        "Nothing to acknowledge — red items clear when resolved".to_string()
                    } else {
                        "Nothing to acknowledge".to_string()
                    };
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            // Panel navigation
            Action::NextPanel => {
                app.zoomed = false;
                app.next_panel();
            }
            Action::PrevPanel => {
                app.previous_panel();
            }

            // Arrow keys for list navigation. When the QSO Status panel is
            // focused, Up/Down move the QSO selection cursor instead (which
            // drives the abort/re-send target).
            Action::QsoCursorUp => {
                app.qso_cursor_up();
            }
            Action::ListUp => {
                app.previous_item();
                // Moving the Callers selection resets the reply override
                // so each newly-selected caller starts at its smart default.
                if matches!(app.active_panel, crate::app::ActivePanel::Callers) {
                    app.clamp_callers_selection();
                }
            }
            Action::QsoCursorDown => {
                app.qso_cursor_down();
            }
            Action::ListDown => {
                app.next_item();
                if matches!(app.active_panel, crate::app::ActivePanel::Callers) {
                    app.clamp_callers_selection();
                }
            }
            // Jump/page navigation for the focused list (Band Activity is
            // newest-first, so Home = back to realtime — no more holding Up).
            // `,`/`<` and `.`/`>` duplicate Home/End for keyboards without
            // dedicated Home/End keys (e.g. the iPad on-screen / Magic Keyboard).
            // `<` (left) = back to newest/realtime, `>` (right) = oldest. Both the
            // shifted glyphs and their unshifted `,`/`.` bases are bound so the
            // operator never needs a modifier.
            Action::JumpNewest => {
                app.scroll_to_top();
                {
                    let text = "Jumped to newest (realtime)".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            Action::JumpOldest => {
                app.scroll_to_bottom();
                {
                    let text = "Jumped to oldest".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            Action::ListPageUp => {
                app.page_up();
            }
            Action::ListPageDown => {
                app.page_down();
            }
            // Left/Right are globally TX-offset ±50 Hz, BUT when the Callers
            // panel is focused they cycle the reply sequence step for the
            // selected caller instead (so the operator can override the smart
            // default without leaving the panel), and when the TxPlacement
            // panel is focused they step `placement_cursor` through the
            // ranked BEST list instead (index-based, saturating) — a
            // deliberate divergence from the original free-Hz-cursor spec
            // sketch: the ranked slices ARE the instrument's point, and
            // free-Hz parking already exists via the `o` modal.
            // Left/Right on any other panel resolve to TxOffsetDown/Up below.
            Action::PrevReplyStep => {
                app.cycle_caller_reply(false);
                let step = app.current_caller_reply_step();
                {
                    let text = format!("Reply step: {}", crate::presentation::reply_label(step));
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            Action::PlacementCursorLeft => {
                app.placement_cursor = app.placement_cursor.saturating_sub(1);
            }
            Action::NextReplyStep => {
                app.cycle_caller_reply(true);
                let step = app.current_caller_reply_step();
                {
                    let text = format!("Reply step: {}", crate::presentation::reply_label(step));
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            Action::PlacementCursorRight => {
                if let Some(max_index) = app
                    .placement
                    .as_ref()
                    .map(|p| p.slices.len().saturating_sub(1))
                {
                    app.placement_cursor = (app.placement_cursor + 1).min(max_index);
                }
            }

            // Operator offset steps use the same bounds as offset entry.
            Action::TxOffsetDown => {
                app.tx_frequency_offset = (app.tx_frequency_offset - 50.0).clamp(
                    crate::app::operator_tx_offset_range().0 as f64,
                    crate::app::operator_tx_offset_range().1 as f64,
                );
                {
                    let text = format!("TX offset: {:.0} Hz", app.tx_frequency_offset);
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            Action::TxOffsetUp => {
                app.tx_frequency_offset = (app.tx_frequency_offset + 50.0).clamp(
                    crate::app::operator_tx_offset_range().0 as f64,
                    crate::app::operator_tx_offset_range().1 as f64,
                );
                {
                    let text = format!("TX offset: {:.0} Hz", app.tx_frequency_offset);
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            // Band switching: = = band up (+ dropped; Shift not required),
            // - / _ = band down
            Action::BandUp => {
                let freq_hz = app.band_up();
                app.split_tx_hz = 0; // band change reverts rig to simplex (coordinator clears atomic+rig)
                self.message_tx.send(TuiCommand::SetFrequency {
                    vfo: 0,
                    frequency: freq_hz,
                })?;
            }
            Action::BandDown => {
                let freq_hz = app.band_down();
                app.split_tx_hz = 0; // band change reverts rig to simplex (coordinator clears atomic+rig)
                self.message_tx.send(TuiCommand::SetFrequency {
                    vfo: 0,
                    frequency: freq_hz,
                })?;
            }

            // Panel jump 1-5 (advertised in help). Task 18: Station Info was
            // removed from `ActivePanel` (demoted to a non-navigable station
            // card + status-bar spans), which freed up a number key —
            // TxPlacement now gets one (`5`), unlike Task 11's original
            // "no number key" scoping. 1=Band, 2=QSO, 3=Callers, 4=DX,
            // 5=Placement. PAN-419: a panel the active view does not draw
            // is refused (see `focus_jump`).
            Action::FocusBandActivity => {
                focus_jump(
                    &mut app,
                    crate::app::ActivePanel::BandActivity,
                    "Band Activity",
                );
            }
            Action::FocusQsoStatus => {
                focus_jump(&mut app, crate::app::ActivePanel::QsoStatus, "QSO Status");
            }
            Action::FocusCallers => {
                focus_jump(&mut app, crate::app::ActivePanel::Callers, "Callers");
            }
            Action::FocusDxHunter => {
                focus_jump(&mut app, crate::app::ActivePanel::DxHunter, "DX Hunter");
            }
            Action::FocusTxPlacement => {
                focus_jump(
                    &mut app,
                    crate::app::ActivePanel::TxPlacement,
                    "TX Placement",
                );
            }

            // === Quit (with confirm modal) ===
            Action::OpenQuitConfirm => {
                app.quit_confirm_visible = true;
                {
                    let text =
                        "Quit pancetta? Press y/Enter to confirm, n/Esc/q to cancel".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            // Shift+Q (emergency stop) resolves in the Global scope, ahead of
            // every dialog chord and text-entry rule (PAN-113). This arm is
            // the only emergency-stop path in every scope: never make it a
            // no-op.
            Action::EmergencyStop => {
                self.emergency_stop(&mut app)?;
            }

            // === Modal shortcuts ===
            Action::OpenDevicePicker => {
                app.device_selection.visible = true;
                if app.device_selection.input_devices.is_empty()
                    && app.device_selection.output_devices.is_empty()
                {
                    {
                        let text =
                            "No audio devices reported — check coordinator connection".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                } else {
                    {
                        let text =
                            "Select audio devices (Tab to switch, Enter to confirm, Esc to cancel)"
                                .to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
            }
            Action::OpenRigPicker => {
                // I-3 fix (PAN-59 final review): snapshot the current
                // fields as the committed baseline BEFORE the operator can
                // edit anything, so an Esc later in this session has
                // correct values to restore.
                app.rig_selection.snapshot_committed();
                app.rig_selection.visible = true;
                {
                    let text = "Edit rig config (Tab: next, Up/Down: change, F2: load bookmark, F3: save bookmark, Enter: apply, Esc: cancel)"
                        .to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
                // PAN-60: ask the coordinator to re-enumerate serial ports
                // so a rig plugged in after startup is listed. The reply
                // lands a frame or two later; `apply_rig_config_update`
                // keeps any edit the operator has already made.
                self.message_tx.send(TuiCommand::RequestRigConfig)?;
            }
            Action::ToggleHelp => {
                app.toggle_help();
            }

            // === CQ + QSO actions ===
            Action::StartCq => {
                self.message_tx.send(TuiCommand::StartCq {
                    frequency_offset: app.tx_frequency_offset,
                })?;
            }
            Action::StopCq => {
                self.message_tx.send(TuiCommand::StopCq)?;
            }
            Action::HaltTx => {
                // h - Halt current TX. Releases PTT within ~150ms; pancetta
                // keeps running and listening.
                self.message_tx.send(TuiCommand::StopTx)?;
            }
            // Shift+D — toggle the diagnostics overlay (retained
            // DiagnosticEvent history: QSO outcomes, drops, rejects — why
            // things happened, not just that they did). Lowercase `d` is
            // taken by the device-selection modal, so diagnostics uses D.
            // Opens scrolled to the newest event.
            Action::OpenDiagnostics => {
                app.show_diagnostics = true;
                app.diagnostics_scroll = app.diagnostic_events.len().saturating_sub(1);
            }
            // Shift+S — toggle the consolidated station-health panel (is the
            // station healthy right now?). Lowercase `s` is taken by StopCq,
            // so health uses S.
            Action::OpenHealth => {
                app.show_health = true;
                app.health_scroll = 0;
            }
            // Shift+R — toggle the Recent-QSOs panel (retained terminal-QSO
            // outcome history: what happened to my last N QSOs). Lowercase
            // `r` is taken by re-send-last-TX, so Recent-QSOs uses R. Opens
            // scrolled to the newest entry.
            Action::OpenWhy => {
                app.show_why = true;
                app.why_scroll = 0;
            }
            Action::OpenRecentQsos => {
                app.show_recent_qsos = true;
                app.recent_qsos_scroll = app.recent_qsos.len().saturating_sub(1);
            }
            // Shift+Y — the PAN-569 heard-by view. With heard-by on (a
            // snapshot has arrived) it also asks the task for a fresh query,
            // which the client refuses inside its five-minute floor; the view
            // then shows the saved reports with their ages.
            Action::OpenHeardBy => {
                app.show_heard_by = true;
                app.heard_by_scroll = 0;
                if app.heard_by.is_some() {
                    self.message_tx.send(TuiCommand::RefreshHeardBy)?;
                }
            }
            // Shift+H — Engage Hound mode on the selected DX-Hunter station.
            // Lowercase `h` is taken by StopTx (halt TX), so Hound uses H.
            // Only active when the DX Hunter panel is focused; a no-op hint
            // is shown on other panels so the operator knows to switch.
            Action::EngageHound => {
                // Pull callsign + fox_freq + parity from the selected row,
                // and also the grid (one extra field beyond get_selected_station).
                // PAN-429: a Fox heard only through WSJT-X (`EXT`, `EX+N`)
                // is engaged only on pancetta's dial and mode, the same rule
                // Space follows (PAN-435, PAN-443). Its offset is WSJT-X's,
                // and Hound has no spot-call path, so an `EX+N` row with a
                // network spot dial is refused too. Pancetta never retunes.
                let selected = app.selected_dx_hunter_row().map(|station| {
                    (
                        station.call_sign.clone(),
                        app.hound_fox_offset(station),
                        station.slot_parity,
                        station.grid_square.clone(),
                    )
                });
                match selected {
                    Some((_, Err(refusal), _, _)) => {
                        app.set_local_status(refusal, pancetta_core::DiagnosticLevel::Warn);
                    }
                    Some((callsign, Ok(fox_freq), dx_parity, fox_grid)) => {
                        self.message_tx.send(TuiCommand::EngageHound {
                            callsign: callsign.clone(),
                            fox_freq,
                            dx_parity,
                            fox_grid,
                        })?;
                        let text = format!("Hound: engaging {} as Fox...", callsign);
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    }
                    None => {
                        let text = "No DX station selected for Hound".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    }
                }
            }
            Action::HoundFocusHint => {
                {
                    let text =
                        "Focus DX Hunter (H key) to engage Hound on selected station".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            // Shift+X — toggle Fox (DXpedition) mode. Lowercase `x` is taken
            // by ClearMessages, so Fox uses Shift+X (spec's documented fallback).
            // Flip local state optimistically for immediate chip feedback, then
            // send ToggleFoxMode; the coordinator's SetFoxMode handler is the
            // authority (TX-policy gated on engage, starts/stops repeating CQ,
            // raises/restores the caller-answer cap).
            Action::ToggleFoxMode => {
                app.toggle_fox_mode();
                self.message_tx.send(TuiCommand::ToggleFoxMode)?;
            }
            Action::TogglePtt => {
                // TX-policy safety gate (mirror of the relay's authoritative
                // check): refuse keying PTT while TX is Disabled. The relay
                // can't tell a key-up from a key-down across the toggle, but
                // the common operator intent for `p` after a Shift+Q is to
                // key up — so we hard-refuse here for instant feedback and the
                // relay enforces the real ON-transition gate. PTT-OFF is never
                // blocked there.
                if !app.tx_policy.allows_any_tx() {
                    {
                        let text =
                            "Can't key PTT — TX is DISABLED (press g to re-enable)".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                } else {
                    self.message_tx.send(TuiCommand::TogglePtt)?;
                }
            }

            // === QSO management (operate on the selected QSO) ===
            // r stays gated to the QSO Status panel so the operator can't
            // accidentally re-send the selected QSO's last TX while scrolling
            // Band Activity or DX Hunter. Echoes the target callsign.
            // r - re-send our most recent message in the selected QSO.
            Action::ResendLastTx => match (app.selected_qso_id(), app.selected_qso_callsign()) {
                (Some(qso_id), Some(call)) => {
                    self.message_tx.send(TuiCommand::ResendQso { qso_id })?;
                    {
                        let text = format!("Re-sending last TX to {}", call);
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
                _ => {
                    {
                        let text = "No active QSO to re-send".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                }
            },
            // k - kill/abort the selected QSO, from ANY panel (PAN-21). The
            // old panel-gating was a defense against `k`-as-vim-scroll muscle
            // memory firing an accidental abort while browsing an unrelated
            // list — but that vim overload only ever existed in the
            // Diagnostics/Recent-QSOs/station-health overlays (all handled
            // above, and dropped there too), never on the everyday
            // tab-focused panels, which use Up/Down only. The abort target
            // is `App::selected_qso_id` (pinned via
            // `qso_cursor`/`qso_pinned_id`), which is independent of
            // `active_panel`. Two things keep it visible no matter where
            // focus currently is: the QSO Status panel's own table
            // highlights the pin regardless of focus when it's on screen,
            // and `ui::active_qsos::render_active_qsos` — the persistent
            // one-line banner rendered in EVERY view and while zoomed,
            // including Monitor view (which drops QSO Status entirely) and
            // zooming any other panel — marks the same pin with a "▶"
            // whenever more than one QSO is active. So there's always a
            // stable, visible answer to "what does k hit," even in the
            // views that have no QSO Status table on screen at all.
            //
            // Guarded to a BARE `k` (`keymap::Mods::Bare`, PAN-21
            // round-2 remediation): crossterm reports Ctrl+K / Alt+K as the
            // same `Char('k')` with the modifier carried separately
            // in `key.modifiers`, so without this guard an operator's
            // Ctrl+K readline/terminal muscle memory (kill-line — nothing to
            // do with this app) would ALSO abort the QSO. That's exactly the
            // accidental-trigger foot-gun the old QsoStatus-only gating
            // existed to prevent, just via a different physical input than
            // vim-scroll. Modified k matches no chord (a no-op). Chords that
            // can key the transmitter (CQ, PTT, autonomous, TX policy,
            // re-send, the `u` nudge, tune, Fox, Hound, Space, Callers Enter)
            // use `keymap::Mods::NoCtrlAlt` (PAN-112, `Action::starts_tx`). The unguarded letter arms only open overlays, change
            // local view state, retune or re-pick the TX offset without
            // re-keying, or stop TX (`s`, `h`).
            Action::AbortSelectedQso => {
                self.abort_selected_qso(&mut app)?;
            }
            // r pressed outside the QSO Status panel: hint, don't act.
            Action::ResendFocusHint => {
                {
                    let text = "Focus the QSO Status panel (2) to re-send (r)".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }

            // === Tune / clear-offset (case-sensitive) ===
            Action::ToggleTune => {
                // Shift-T: 12-second single-tone tune. Shift requirement is a
                // small barrier against accidental TX during keyboard fumbling.
                // TX-policy safety gate: a tune carrier is a transmission, so
                // refuse it while TX is Disabled (RX-only). A tune can never be
                // in flight while Disabled — cycling to Disabled aborts any
                // active tune — so blocking the toggle wholesale is safe.
                if !app.tx_policy.allows_any_tx() {
                    {
                        let text = "Can't tune — TX is DISABLED (press g to re-enable)".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                } else {
                    self.message_tx.send(TuiCommand::ToggleTune)?;
                }
            }
            Action::CalibrateTxDrive => {
                if !app.tx_policy.allows_any_tx() {
                    app.set_local_status(
                        "Can't calibrate — TX is DISABLED (press g to re-enable)".to_string(),
                        pancetta_core::DiagnosticLevel::Warn,
                    );
                } else {
                    self.message_tx.send(TuiCommand::StartDriveCalibration)?;
                }
            }
            Action::FindClearOffset => {
                // Lowercase t: find and HOLD the best TX offset. Always
                // picks something (least-congested if nothing is truly
                // clear). FQ-F8: prefers the authoritative TX-placement
                // snapshot (same single-scorer ranking the TxPlacement
                // panel and the autonomous operator use, and parity-aware
                // — see `find_clear_offset_preferring_placement`) and
                // falls back to the local waterfall/decode-history
                // heuristic when no snapshot has arrived yet. Commits via
                // the existing `SetTxOffset` command (the same path the
                // `o` modal and TxPlacement-panel Enter use) so this is a
                // real, lasting pin of the operator's held TX offset —
                // not just a cursor preview with no bus effect.
                let picked = app
                    .find_clear_offset_preferring_placement()
                    .or_else(|| app.find_clear_offset());
                match picked {
                    Some((hz, is_clear)) => {
                        let hz_u64 = hz.round() as u64;
                        app.tx_frequency_offset = hz;
                        app.tx_offset_hold_hz = Some(hz_u64);
                        app.tx_freq_mode = pancetta_core::TxFreqMode::Hold;
                        app.parked_since = Some(UtcTimestamp::now());
                        {
                            let text = if is_clear {
                                format!("TX cursor → {:.0} Hz (clear, held)", hz)
                            } else {
                                format!(
                                    "TX cursor → {:.0} Hz (best available — band is busy, held)",
                                    hz
                                )
                            };
                            app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                        };
                        self.message_tx.send(TuiCommand::SetTxOffset {
                            offset_hz: Some(hz_u64),
                        })?;
                    }
                    None => {
                        {
                            let text = "No TX offset available".to_string();
                            app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                        };
                    }
                }
            }
            // Guarded (PAN-112): in Auto TX-frequency mode with an active
            // QSO the nudge re-arms the current frame for transmission
            // (a CQ for a QSO still calling CQ), so Ctrl+U / Alt+U must not
            // reach it.
            Action::NudgeTxOffset => {
                // PAN-72: "un-stick" — force a nudge without leaving Auto.
                // The coordinator resolves the target (active QSO vs.
                // CQ-hunting) since App doesn't track that state locally.
                self.message_tx.send(TuiCommand::NudgeTxOffset)?;
            }

            Action::LookupSelectedStation => {
                if let Some(callsign) = app.focused_callsign() {
                    self.message_tx
                        .send(TuiCommand::LookupCallsign { callsign })?;
                } else {
                    app.set_local_status(
                        "no station focused — Tab to a list, ↑/↓ to pick".into(),
                        pancetta_core::DiagnosticLevel::Warn,
                    );
                }
            }

            // === Autonomous controls ===
            Action::ToggleAutonomous => {
                // Flip local state optimistically for immediate feedback,
                // then send the toggle to the coordinator — it flips the
                // authoritative `autonomous_enabled_runtime` gate (the
                // same one Shift+Q clears) and the next live
                // AutonomousStatusUpdate confirms/corrects the panel.
                // Also clear the operator-stop banner: pressing `a` is
                // the documented re-engagement action after Shift+Q.
                app.toggle_autonomous();
                if app.stopped_by_operator {
                    app.stopped_by_operator = false;
                }
                self.message_tx.send(TuiCommand::ToggleAutonomous)?;
            }
            Action::ToggleAutonomousPause => {
                // Shift-P: pause/resume autonomous (uppercase to disambiguate from p=PTT).
                app.toggle_autonomous_pause();
            }

            // === Global TX policy (tri-state) ===
            // g - cycle Full → RespondOnly → Disabled → Full. Optimistically
            // flip the local banner for instant feedback; the coordinator
            // echoes the authoritative state back via TxPolicyUpdate.
            Action::SaveGainPreset => {
                let frequency = (app.station_info.operating_frequency * 1_000_000.0).round() as u64;
                let band = pancetta_core::Band::from_frequency(frequency)
                    .map(|band| band.to_string())
                    .unwrap_or_else(|| "unknown band".into());
                {
                    let text = format!("Saving {} gain preset…", band);
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
                self.message_tx.send(TuiCommand::SaveReceiveGainPreset)?;
            }
            Action::CycleTxPolicy => {
                let next = app.tx_policy.cycle();
                app.tx_policy = next;
                {
                    let text = format!("TX policy: {}", next.label());
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
                self.message_tx.send(TuiCommand::CycleTxPolicy)?;
            }

            // Shift+M - cycle the station-wide operating mode. No optimistic
            // local flip (unlike `g`): a mode switch can be refused while a
            // QSO is active, and flip-then-rollback would flicker the
            // title-bar mode span. Wait for the coordinator's echo.
            Action::CycleOperatingMode => {
                let dial_seq = app.dial_command_seq();
                self.message_tx
                    .send(TuiCommand::CycleOperatingMode { dial_seq })?;
            }

            // e - cycle the live decode-effort preset Eco → Standard → Deep
            // → Max → Auto → Eco (decoder-speed-overhaul Task 15). No
            // optimistic local flip (mirrors Shift+M): only the coordinator
            // knows the resolved hardware tier `Auto` needs, so the TUI
            // waits for the authoritative `DecodeEffortUpdate` echo. Unlike
            // Shift+M this can never be refused (no active-QSO gate).
            Action::CycleDecodeEffort => {
                self.message_tx.send(TuiCommand::CycleDecodeEffort)?;
            }
            // PAN-389: unzoomed, the waterfall is drawn only in the Monitor
            // view; zoomed (`z`), the focused panel is drawn in every view.
            // Since PAN-419 no key leaves the waterfall focused off screen
            // (a view switch or cleared zoom moves focus onto a drawn panel).
            // This guard stays as a backstop, so a future writer of
            // `active_panel` cannot change or persist a gain or palette the
            // operator cannot see; off screen, the keys explain themselves.
            Action::WaterfallGainDown
            | Action::WaterfallGainUp
            | Action::CycleWaterfallPaletteForward
            | Action::CycleWaterfallPaletteBack
                if !app.zoomed && app.active_view != crate::view::ActiveView::Monitor =>
            {
                app.set_local_status(
                    WATERFALL_FOCUS_HINT.to_string(),
                    pancetta_core::DiagnosticLevel::Info,
                );
            }
            // PAN-389: `{`/`}` step the waterfall display gain while the
            // waterfall is focused. The TUI applies the new value at once and
            // sends the absolute gain for the coordinator to persist; a press
            // at the ±12 dB limit changes nothing and sends nothing.
            Action::WaterfallGainDown => {
                if let Some(gain_db) =
                    app.adjust_waterfall_gain(-crate::app::WATERFALL_GAIN_STEP_DB)
                {
                    self.message_tx
                        .send(TuiCommand::SetWaterfallGain { gain_db })?;
                }
            }
            Action::WaterfallGainUp => {
                if let Some(gain_db) = app.adjust_waterfall_gain(crate::app::WATERFALL_GAIN_STEP_DB)
                {
                    self.message_tx
                        .send(TuiCommand::SetWaterfallGain { gain_db })?;
                }
            }
            // PAN-389: `b`/`B` cycle the waterfall palette while focused.
            Action::CycleWaterfallPaletteForward => {
                let palette = app.cycle_waterfall_palette(true);
                self.message_tx
                    .send(TuiCommand::SetWaterfallPalette { palette })?;
            }
            Action::CycleWaterfallPaletteBack => {
                let palette = app.cycle_waterfall_palette(false);
                self.message_tx
                    .send(TuiCommand::SetWaterfallPalette { palette })?;
            }
            Action::WaterfallFocusHint => {
                app.set_local_status(
                    WATERFALL_FOCUS_HINT.to_string(),
                    pancetta_core::DiagnosticLevel::Info,
                );
            }
            // PAN-566: the Band Activity display filter. Display only: none
            // of these arms sends a TuiCommand.
            Action::CycleBandFilter => {
                app.cycle_band_filter();
                let text = app.band_filter.preset.status().to_string();
                app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
            }
            Action::OpenBandFilterPrompt => {
                app.open_band_filter_prompt();
                app.set_local_status(
                    BAND_FILTER_PROMPT_STATUS.to_string(),
                    pancetta_core::DiagnosticLevel::Info,
                );
            }
            Action::ClearBandFilter => {
                app.clear_band_filter();
                app.set_local_status(
                    "Band Activity filter cleared".to_string(),
                    pancetta_core::DiagnosticLevel::Info,
                );
            }
            Action::BandFilterFocusHint => {
                app.set_local_status(
                    BAND_FILTER_FOCUS_HINT.to_string(),
                    pancetta_core::DiagnosticLevel::Info,
                );
            }
            Action::BandFilterChar(c) => app.band_filter_push(c),
            Action::BandFilterBackspace => app.band_filter_pop(),
            Action::KeepBandFilterText => app.close_band_filter_prompt(true),
            Action::CancelBandFilterPrompt => app.close_band_filter_prompt(false),

            // === Activity views (Phase 2 TUI redesign) ===
            // v / V - cycle the operator's active view forward/backward
            // through the 4-value ring (Operate/Hunt/Run/Monitor). Local-only
            // (no coordinator round-trip): every view still renders today's
            // Operate layout until Tasks 5-7 land the per-view differences.
            Action::CycleViewForward => {
                app.cycle_view(true);
            }
            Action::CycleViewBack => {
                app.cycle_view(false);
            }
            // z - zoom the focused panel to fill the whole content area,
            // bypassing the active view's grid. Orthogonal to v/V: works
            // the same in any of the 4 views, and toggles the same panel
            // back off (Esc also clears it; see the guarded Esc arm above).
            Action::ToggleZoom => {
                app.zoomed = !app.zoomed;
                // PAN-419: unzoomed, move an undrawn focus onto the view;
                // zooming in is a no-op (every panel counts as drawn).
                app.focus_a_drawn_panel();
                {
                    let text = if app.zoomed {
                        "Panel zoomed".to_string()
                    } else {
                        "Zoom cleared".to_string()
                    };
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            // f - toggle TX-frequency mode Hold ↔ Auto. Hold (default) keeps the
            // offset you picked sticky; Auto lets pancetta choose/adjust it.
            // Optimistically flip the local chip; the coordinator flips the
            // authoritative shared atomic.
            Action::ToggleTxFreqMode => {
                let next = app.tx_freq_mode.toggle();
                app.tx_freq_mode = next;
                {
                    let text = format!("TX freq: {}", next.label());
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
                self.message_tx.send(TuiCommand::ToggleTxFreqMode)?;
            }
            // Shift+F — open the arbitrary-frequency / split entry modal.
            Action::OpenFreqModal => {
                app.freq_modal.visible = true;
                app.freq_modal.field = crate::app::FreqModalField::RxDial;
                app.freq_modal.rx_buffer.clear();
                app.freq_modal.tx_buffer.clear();
                {
                    let text = "Freq entry: dial MHz, Tab→split, Enter, Esc".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            // `o` — open the TX-audio-offset modal. Prompts for an integer Hz
            // value in the operator range; blank Enter = clear (→ Auto). Mirrors the
            // Shift+F pattern but for audio offsets within the passband.
            Action::OpenWatchlistModal => {
                app.watchlist_modal.buffer =
                    if matches!(app.active_panel, crate::app::ActivePanel::DxHunter) {
                        app.displayed_dx_stations()
                            .get(app.dx_hunter_scroll)
                            .map(|s| s.call_sign.clone())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                app.watchlist_modal.visible = true;
            }
            Action::OpenOffsetModal => {
                app.offset_modal.visible = true;
                app.offset_modal.buffer.clear();
                {
                    let text = format!(
                        "TX offset: enter Hz ({}–{}), blank=Auto, Enter, Esc",
                        crate::app::operator_tx_offset_range().0,
                        crate::app::operator_tx_offset_range().1
                    );
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
            Action::ToggleMonitoring => {
                app.toggle_monitoring().await?;
            }

            // === Compose free-text TX ===
            // `/` enters compose mode (a visible TX input line). Outside
            // compose, letters are commands only — this is the single entry
            // point for typing a free-text message so command keys never fire
            // mid-typing.
            Action::EnterCompose => {
                app.enter_compose_mode();
            }

            // === Display / housekeeping ===
            // Task 20f: confirm-on-`x`. First press arms a 3s confirmation
            // window (status hint, no clear); a second press within that
            // window actually clears. `try_clear_decodes` returns `true`
            // only when it cleared, so we only tell the coordinator to
            // clear its side on the confirming press.
            Action::ClearDecodes => {
                if app.try_clear_decodes() {
                    self.message_tx.send(TuiCommand::ClearMessages)?;
                }
            }

            // Space - context-aware action on the selected station ("do the
            // right next thing"). If the selected callsign most-recently sent
            // us something directed at us (grid/report/R/RR73/73), reply at the
            // correct exchange step (same smart-default the Callers panel uses);
            // otherwise answer their CQ with our grid. This unifies Space with
            // Callers-Enter and fixes "I clicked to send 73 but it sent my
            // grid" — pressing Space on a station still sending us RR73 sends
            // another 73.
            //
            // Fix round 2 (operator-confirmed 2026-07-03): if the focused
            // callsign already has a live QSO and nothing directed-at-us is
            // pending, `resolve_space_action` returns `None` rather than a
            // `Call` that would supersede it — surface a specific status
            // message so the operator knows why nothing happened.
            Action::CallOrReplySelected => match app.resolve_space_action() {
                Some(crate::app::SpaceAction::Reply {
                    callsign,
                    frequency,
                    dx_parity,
                    step,
                    snr,
                }) => {
                    self.message_tx.send(TuiCommand::RespondToCaller {
                        callsign: callsign.clone(),
                        frequency,
                        dx_parity,
                        step,
                        snr,
                    })?;
                    {
                        let text = format!(
                            "Replying {} to {}",
                            crate::app::reply_step_label(step),
                            callsign
                        );
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
                Some(crate::app::SpaceAction::Call {
                    callsign,
                    frequency,
                    dx_parity,
                }) => {
                    self.message_tx.send(TuiCommand::CallStation {
                        callsign: callsign.clone(),
                        frequency,
                        dx_parity,
                    })?;
                    {
                        let text = format!("Calling {}...", callsign);
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                }
                // PAN-287: a DX Hunter network spot — the coordinator QSYs
                // to its dial (after PTT-off when keyed), then calls.
                Some(crate::app::SpaceAction::CallSpot {
                    callsign,
                    band,
                    dial_hz,
                    audio_offset_hz,
                }) => {
                    let offset = match audio_offset_hz {
                        Some(o) => format!("{o} Hz"),
                        None => "auto offset".to_string(),
                    };
                    app.set_local_status(
                        format!(
                            "Calling {} — {} {:.3} MHz @ {}...",
                            callsign,
                            band,
                            dial_hz as f64 / 1_000_000.0,
                            offset
                        ),
                        pancetta_core::DiagnosticLevel::Info,
                    );
                    self.message_tx.send(TuiCommand::CallNetworkSpot {
                        callsign,
                        band,
                        dial_hz,
                        audio_offset_hz,
                    })?;
                }
                // PAN-287: the spot can't be called in the active mode;
                // nothing is sent.
                Some(crate::app::SpaceAction::Refused { message }) => {
                    app.set_local_status(message, pancetta_core::DiagnosticLevel::Warn);
                }
                None => {
                    {
                        let text = match app.focused_callsign() {
                            Some(call) if app.is_engaged(&call) => {
                                format!("{} already has an active QSO — cancel it first", call)
                            }
                            _ if app.has_unresolved_caller_hash() => {
                                "Callsign hash unresolved".to_string()
                            }
                            _ => "No station selected".to_string(),
                        };
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                }
            },

            // Enter - confirm the selected caller reply. When the Callers panel
            // is focused and a caller is selected, this commits the reply at the
            // shown sequence step. When the TxPlacement panel is focused, this
            // parks at the cursor-selected BEST slice (via the EXISTING
            // `SetTxOffset` command — the same path the `o` modal uses).
            // Free-text TX now lives in compose mode (`/`), so outside
            // Callers/TxPlacement there's nothing for Enter to send — it
            // hints the operator toward compose instead.
            //
            // PAN-112: Ctrl/Alt+Enter on Callers would reply on air, so its
            // chord is `Mods::NoCtrlAlt` and the modified press matches no
            // chord. TxPlacement parking does not transmit and keeps
            // accepting modifiers. Only chords the terminal reports are caught:
            // legacy Unix terminals send Ctrl+Enter and Ctrl+M as a plain
            // Enter, which no guard can tell apart.
            Action::ReplyToSelectedCaller => {
                let selected = app.get_selected_station();
                // PAN-435: a reply to a caller heard only through a same-host
                // WSJT-X on another band or mode would key on pancetta's own
                // dial and mode, where that station is not; refuse it.
                let refusal = selected.as_ref().and_then(|(callsign, _, _)| {
                    app.selected_caller()
                        .filter(|m| {
                            m.call_sign.as_deref().is_some_and(|c| {
                                pancetta_core::callsign::callsigns_match(c, callsign)
                            })
                        })
                        .and_then(|m| app.external_decode_refusal(m))
                });
                if let Some(text) = refusal {
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                } else if let Some((callsign, frequency, dx_parity)) = selected {
                    let step = app.current_caller_reply_step();
                    let snr = app.selected_caller().map(|m| m.snr as f32);
                    self.message_tx.send(TuiCommand::RespondToCaller {
                        callsign: callsign.clone(),
                        frequency,
                        dx_parity,
                        step,
                        snr,
                    })?;
                    {
                        let text = format!(
                            "Replying to {} ({})",
                            callsign,
                            crate::presentation::reply_label(step)
                        );
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                } else {
                    {
                        let text = if app.has_unresolved_caller_hash() {
                            "Callsign hash unresolved"
                        } else {
                            "No caller selected"
                        }
                        .to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                }
            }
            Action::ParkAtPlacement => {
                if let Some(slice) = app
                    .placement
                    .as_ref()
                    .and_then(|p| p.slices.get(app.placement_cursor))
                    .cloned()
                {
                    let hz = slice.offset_hz.round() as u64;
                    let coverage = crate::ui::tx_placement::coverage_label(
                        slice.clear_first,
                        slice.clear_second,
                    );
                    app.tx_offset_hold_hz = Some(hz);
                    app.tx_freq_mode = pancetta_core::TxFreqMode::Hold;
                    app.parked_since = Some(UtcTimestamp::now());
                    {
                        let text = format!("Parked at {hz} Hz ({coverage})");
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                    };
                    self.message_tx.send(TuiCommand::SetTxOffset {
                        offset_hz: Some(hz),
                    })?;
                } else {
                    {
                        let text = "No placement candidate selected".to_string();
                        app.set_local_status(text, pancetta_core::DiagnosticLevel::Warn);
                    };
                }
            }
            Action::ComposeHint => {
                {
                    let text = "Press / to compose a free-text TX message".to_string();
                    app.set_local_status(text, pancetta_core::DiagnosticLevel::Info);
                };
            }
        }

        Ok(true)
    }

    /// Render a frame
    async fn render_frame(&mut self) -> Result<()> {
        self.prepare_frame().await;
        let mut app = self.app.write().await;
        let Some(terminal) = self.terminal.as_mut() else {
            // Headless mode (unit tests) — nothing to render.
            return Ok(());
        };
        Self::draw_terminal(terminal, &mut app)?;

        self.metrics.frames_rendered += 1;
        Ok(())
    }

    fn draw_terminal<W: Write>(
        terminal: &mut Terminal<CrosstermBackend<W>>,
        app: &mut App,
    ) -> io::Result<()> {
        synchronized_frame(
            terminal,
            |t| begin_frame(t.backend_mut()),
            |terminal| terminal.draw(|f| draw_frame(f, app)).map(|_| ()),
            |t| end_frame(t.backend_mut()),
        )
    }

    /// Render device selection modal as an overlay
    fn render_device_selection_modal(
        f: &mut Frame,
        area: Rect,
        state: &DeviceSelectionState,
        theme: &Theme,
    ) {
        // Defensive: a zero/near-zero area (terminal not yet sized, or a
        // remote session reporting 0×0 at launch) makes every dimension
        // computation below underflow. In release builds an unchecked
        // `area.height - 2` wraps to a huge u16 → out-of-bounds render →
        // SIGBUS ("bus error") instead of a clean panic. Skip the overlay
        // entirely until there's room for it; the base UI's min-size guard
        // already shows the "terminal too small" notice.
        if area.width < 10 || area.height < 4 {
            return;
        }
        // Modal dimensions: roughly 60% width, height to fit content
        let modal_width = (area.width * 3 / 5).clamp(40, 70).min(area.width);
        let modal_height = {
            let max_devices = state.input_devices.len().max(state.output_devices.len());
            // title(1) + border(2) + header(1) + devices + footer(2) + border
            (max_devices as u16 + 7)
                .min(area.height.saturating_sub(2))
                .max(10)
                .min(area.height)
        };

        let modal_area = Rect {
            x: (area.width.saturating_sub(modal_width)) / 2,
            y: (area.height.saturating_sub(modal_height)) / 2,
            width: modal_width,
            height: modal_height,
        };

        // Clear background behind modal
        f.render_widget(ratatui::widgets::Clear, modal_area);

        let outer_block = Block::default()
            .title(" Audio Device Selection ")
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .style(theme.modal);

        let inner = outer_block.inner(modal_area);
        f.render_widget(outer_block, modal_area);

        // Split inner area: two side-by-side panels + footer
        let vert_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),    // Device lists
                Constraint::Length(2), // Footer / help text
            ])
            .split(inner);

        let panel_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(vert_chunks[0]);

        // --- Input devices panel ---
        let input_border_style = if state.active_panel == DevicePanel::Input {
            theme.modal_focus
        } else {
            theme.muted
        };

        let input_items: Vec<ListItem> = state
            .input_devices
            .iter()
            .enumerate()
            .map(|(i, (name, is_default))| {
                let marker = if *is_default { " *" } else { "" };
                let label = format!("{}{}", name, marker);
                let style =
                    if i == state.selected_input_idx && state.active_panel == DevicePanel::Input {
                        theme.selection.add_modifier(Modifier::BOLD)
                    } else if i == state.selected_input_idx {
                        theme.selection_inactive
                    } else {
                        Style::default()
                    };
                ListItem::new(label).style(style)
            })
            .collect();

        let input_list = List::new(input_items).block(
            Block::default()
                .title(" Input ")
                .borders(Borders::ALL)
                .border_style(input_border_style),
        );
        f.render_widget(input_list, panel_chunks[0]);

        // --- Output devices panel ---
        let output_border_style = if state.active_panel == DevicePanel::Output {
            theme.modal_focus
        } else {
            theme.muted
        };

        let output_items: Vec<ListItem> = state
            .output_devices
            .iter()
            .enumerate()
            .map(|(i, (name, is_default))| {
                let marker = if *is_default { " *" } else { "" };
                let label = format!("{}{}", name, marker);
                let style = if i == state.selected_output_idx
                    && state.active_panel == DevicePanel::Output
                {
                    theme.selection.add_modifier(Modifier::BOLD)
                } else if i == state.selected_output_idx {
                    theme.selection_inactive
                } else {
                    Style::default()
                };
                ListItem::new(label).style(style)
            })
            .collect();

        let output_list = List::new(output_items).block(
            Block::default()
                .title(" Output ")
                .borders(Borders::ALL)
                .border_style(output_border_style),
        );
        f.render_widget(output_list, panel_chunks[1]);

        // --- Footer help text ---
        let footer =
            Paragraph::new(" Tab: switch panel | Up/Down: select | Enter: confirm | Esc: cancel")
                .style(theme.muted);
        f.render_widget(footer, vert_chunks[1]);
    }

    /// Render the rig-config picker as a centered modal (PAN-59). Mirrors
    /// `render_device_selection_modal`'s sizing/centering/clear idiom, but as
    /// a 4-field single form (model/port/baud/PTT) instead of a 2-panel list.
    fn render_rig_selection_modal(
        f: &mut Frame,
        area: Rect,
        state: &crate::app::RigSelectionState,
        theme: &Theme,
    ) {
        use crate::app::RigField;
        use ratatui::text::{Line, Span};

        if state.naming_bookmark {
            Self::render_bookmark_name_input(f, area, state, theme);
            return;
        }
        if state.bookmark_overlay_visible {
            Self::render_bookmark_overlay(f, area, state, theme);
            return;
        }

        // Defensive: see the identical guard in `render_device_selection_modal`.
        if area.width < 10 || area.height < 4 {
            return;
        }
        const FOOTER: &str =
            "Tab: next | Up/Down: change | F2: load | F3: save | Enter: apply | Esc: cancel";

        let fields: [(&str, String, bool); 4] = [
            (
                "Model",
                state.model.clone(),
                state.active_field == RigField::Model,
            ),
            (
                "Port",
                state.selected_port(),
                state.active_field == RigField::Port,
            ),
            (
                "Baud",
                state.selected_baud().to_string(),
                state.active_field == RigField::Baud,
            ),
            (
                "PTT",
                crate::presentation::ptt_label(&state.selected_ptt()).to_string(),
                state.active_field == RigField::Ptt,
            ),
        ];

        let mut lines: Vec<Line> = Vec::with_capacity(fields.len() + 2);
        for (label, value, active) in &fields {
            let value_style = if *active {
                theme.selection.add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push(Line::from(vec![
                Span::raw(format!("{:>6}: ", label)),
                Span::styled(value.clone(), value_style),
            ]));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(FOOTER, theme.muted)));

        let modal_width = (area.width * 3 / 5).clamp(40, 70).min(area.width);
        let inner_width = modal_width.saturating_sub(2);
        // Every rendered line can wrap, not just the footer — a long edited
        // value (e.g. a `/dev/serial/by-id/...` port path) wraps exactly
        // like the footer does, and the modal must reserve its rows too, or
        // a wrapped field pushes into the footer's space and clips it right
        // back (round-1 review finding, PAN-66). A hand-rolled column-count
        // approximation of wrapping undercounts wide (CJK/emoji) graphemes
        // that don't divide evenly into the line width, since ratatui packs
        // whole graphemes rather than splitting at arbitrary column offsets
        // (round-2 AND round-3 review findings) — so ask ratatui itself how
        // many rows this exact content wraps to, rather than re-deriving it.
        let content_rows = Paragraph::new(lines.clone())
            .wrap(Wrap { trim: true })
            .line_count(inner_width) as u16;
        // border(2, title rides the top border row) + content rows
        let modal_height = (2 + content_rows).min(area.height);

        let modal_area = Rect {
            x: (area.width.saturating_sub(modal_width)) / 2,
            y: (area.height.saturating_sub(modal_height)) / 2,
            width: modal_width,
            height: modal_height,
        };

        // Clear background behind modal
        f.render_widget(ratatui::widgets::Clear, modal_area);

        let outer_block = Block::default()
            .title(" Rig Config ")
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .style(theme.modal);

        let inner = outer_block.inner(modal_area);
        f.render_widget(outer_block, modal_area);

        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });
        f.render_widget(paragraph, inner);
    }

    /// Render the "save as bookmark" name-input overlay (PAN-61), stacked
    /// on top of the rig-config modal. Mirrors
    /// `render_rig_selection_modal`'s sizing/centering/clear idiom.
    fn render_bookmark_name_input(
        f: &mut Frame,
        area: Rect,
        state: &crate::app::RigSelectionState,
        theme: &Theme,
    ) {
        use ratatui::text::{Line, Span};

        if area.width < 10 || area.height < 4 {
            return;
        }
        let modal_width = (area.width * 2 / 5).clamp(30, 50).min(area.width);
        let modal_height = 5u16.min(area.height);

        let modal_area = Rect {
            x: (area.width.saturating_sub(modal_width)) / 2,
            y: (area.height.saturating_sub(modal_height)) / 2,
            width: modal_width,
            height: modal_height,
        };

        f.render_widget(ratatui::widgets::Clear, modal_area);

        let outer_block = Block::default()
            .title(" Save Bookmark ")
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .style(theme.modal);

        let inner = outer_block.inner(modal_area);
        f.render_widget(outer_block, modal_area);

        let lines = vec![
            Line::from(vec![
                Span::raw("Name: "),
                Span::styled(
                    state.bookmark_name_input.clone(),
                    theme.selection.add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(""),
            Line::from(Span::styled("Enter: save | Esc: cancel", theme.muted)),
        ];

        let paragraph = Paragraph::new(lines);
        f.render_widget(paragraph, inner);
    }

    /// Render the "load bookmark" list overlay (PAN-61), stacked on top of
    /// the rig-config modal. Mirrors `render_device_selection_modal`'s
    /// list-select idiom.
    fn render_bookmark_overlay(
        f: &mut Frame,
        area: Rect,
        state: &crate::app::RigSelectionState,
        theme: &Theme,
    ) {
        use ratatui::text::{Line, Span};

        if area.width < 10 || area.height < 4 {
            return;
        }
        let modal_width = (area.width * 3 / 5).clamp(40, 70).min(area.width);
        let modal_height = (state.bookmarks.len() as u16 + 5).max(6).min(area.height);

        let modal_area = Rect {
            x: (area.width.saturating_sub(modal_width)) / 2,
            y: (area.height.saturating_sub(modal_height)) / 2,
            width: modal_width,
            height: modal_height,
        };

        f.render_widget(ratatui::widgets::Clear, modal_area);

        let outer_block = Block::default()
            .title(" Load Bookmark ")
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .style(theme.modal);

        let inner = outer_block.inner(modal_area);
        f.render_widget(outer_block, modal_area);

        let mut lines: Vec<Line> = Vec::with_capacity(state.bookmarks.len().max(1) + 2);
        if state.bookmarks.is_empty() {
            lines.push(Line::from(
                "(no saved bookmarks — press F3 from the form to save one)",
            ));
        } else {
            // I-6 fix (PAN-61 review round 1): the 20-bookmark soft cap is
            // advisory, so the list can exceed `inner`'s available rows on
            // a short terminal. Without windowing, `Paragraph` silently
            // clips trailing rows -- a selection past the visible slice
            // could be loaded/deleted while its highlight is off-screen.
            // Reserve 2 rows for the trailing blank line + footer (added
            // below) and render a window anchored around the current
            // selection, clamped to the list's own bounds.
            let visible_rows = (inner.height.saturating_sub(2) as usize).max(1);
            let total = state.bookmarks.len();
            let window_start = if total <= visible_rows {
                0
            } else {
                state
                    .selected_bookmark_idx
                    .saturating_sub(visible_rows / 2)
                    .min(total - visible_rows)
            };
            let window_end = (window_start + visible_rows).min(total);
            for (offset, bookmark) in state.bookmarks[window_start..window_end].iter().enumerate() {
                let idx = window_start + offset;
                let selected = idx == state.selected_bookmark_idx;
                let style = if selected {
                    theme.selection.add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(
                    format!(
                        "{} — {} @ {}, {}, {}",
                        bookmark.name,
                        bookmark.model,
                        bookmark.port,
                        bookmark.baud_rate,
                        crate::presentation::ptt_label(&bookmark.ptt_method)
                    ),
                    style,
                )));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Up/Down: select | Enter: load | x: delete | Esc: cancel",
            theme.muted,
        )));

        let paragraph = Paragraph::new(lines);
        f.render_widget(paragraph, inner);
    }

    /// Render help overlay as a centered modal.
    /// Content comes from the single-source-of-truth keybinding table
    /// (`crate::keymap::KEYBINDINGS`) — the same table that generates
    /// docs/KEYBINDINGS.md, so overlay and docs can never disagree.
    ///
    /// PAN-88: the body scrolls by `scroll` rendered lines (see
    /// `help_overlay_geometry`); the top blank row, the blank row before the
    /// footer and the footer itself stay put. While the list can't fit, the
    /// footer always names the emergency-stop key.
    fn render_help_overlay(f: &mut Frame, area: Rect, scroll: u16, theme: &Theme) {
        use ratatui::text::{Line, Span};

        let geom = help_overlay_geometry(area);
        let modal_area = geom.modal;

        // Clear the area behind the modal
        f.render_widget(ratatui::widgets::Clear, modal_area);

        let outer_block = Block::default()
            .title(" Pancetta Help ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(bordered_surface(theme, theme.modal_border))
            .border_style(theme.modal_border)
            .title_style(theme.modal_border);

        let inner = outer_block.inner(modal_area);
        f.render_widget(outer_block, modal_area);
        let bg = theme::bg_of(theme.modal);
        f.render_widget(Paragraph::new("").style(bg), inner);

        // Chrome: blank row, scrolling body, blank row, footer.
        let [_, body_area, _, footer_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(geom.body_height),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        let scroll = scroll.min(geom.max_scroll);
        let body = Paragraph::new(help_body_lines(inner.width, theme))
            .style(bg)
            .scroll((scroll, 0));
        f.render_widget(body, body_area);

        let footer = if geom.max_scroll == 0 {
            "  Press Escape or ? to close".to_string()
        } else {
            let first = scroll + 1;
            let last = (scroll + geom.body_height).min(geom.total_lines);
            format!(
                "  ↑↓ PgUp PgDn scroll · {first}–{last} of {} · Shift+Q EMERGENCY STOP · Esc close",
                geom.total_lines
            )
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(footer, theme.muted))).style(bg),
            footer_area,
        );
    }

    /// hb-161: render the "STOPPED BY OPERATOR" banner across the top of
    /// the frame. Non-modal — the operator can still interact with the
    /// rest of the TUI, but the red banner makes it impossible to miss
    /// that the emergency-stop is in effect. Cleared by Esc.
    fn render_stopped_by_operator_banner(f: &mut Frame, area: Rect, theme: &Theme) {
        use ratatui::text::{Line, Span};

        // Two-row banner pinned to the top of the screen. Tall enough to
        // be unmistakable, short enough not to obliterate the main view.
        let banner_height: u16 = 3;
        let banner_height = banner_height.min(area.height);
        let banner_area = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: banner_height,
        };

        f.render_widget(ratatui::widgets::Clear, banner_area);

        let lines = vec![
            Line::from(Span::styled(
                "  STOPPED BY OPERATOR — autonomous off, TX aborted",
                theme.alarm.add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "  Press Esc to clear banner. Press `a` to re-enable autonomous.",
                theme.alarm,
            )),
        ];

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Double)
            .style(theme.alarm);

        let para = Paragraph::new(lines).block(block).style(theme.alarm);
        f.render_widget(para, banner_area);
    }

    /// Render quit-confirm overlay as a centered modal
    fn render_quit_confirm_overlay(f: &mut Frame, area: Rect, theme: &Theme) {
        use ratatui::text::{Line, Span};

        let lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  Quit pancetta?  [y/N]",
                theme.emphasis.add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  y / Enter = quit    n / Esc / q = cancel",
                theme.muted,
            )),
        ];

        let modal_width: u16 = 50;
        let modal_height: u16 = lines.len() as u16 + 2;
        let modal_width = modal_width.min(area.width.saturating_sub(4));
        let modal_height = modal_height.min(area.height.saturating_sub(4));
        let modal_area = Rect {
            x: (area.width.saturating_sub(modal_width)) / 2,
            y: (area.height.saturating_sub(modal_height)) / 2,
            width: modal_width,
            height: modal_height,
        };

        f.render_widget(ratatui::widgets::Clear, modal_area);

        let block = Block::default()
            .title(" Confirm Quit ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(bordered_surface(theme, theme.modal_danger))
            .border_style(theme.modal_danger)
            .title_style(theme.modal_danger);

        let para = Paragraph::new(lines).block(block);
        f.render_widget(para, modal_area);
    }

    /// Update performance metrics
    fn update_metrics(&mut self, render_time: Duration) {
        let render_ms = render_time.as_millis() as f64;

        // Update average (simple moving average)
        self.metrics.avg_render_time_ms =
            (self.metrics.avg_render_time_ms * 0.9) + (render_ms * 0.1);

        // Update peak
        if render_ms > self.metrics.peak_render_time_ms {
            self.metrics.peak_render_time_ms = render_ms;
        }

        // Check for dropped frames
        let target_frame_time = 1000.0 / 30.0;
        if render_ms > target_frame_time {
            self.metrics.dropped_frames += 1;
            debug!("Dropped frame: render took {:.2}ms", render_ms);
        }
    }

    /// Cleanup terminal on exit
    fn cleanup(&mut self) -> Result<()> {
        if let Some(guard) = self.terminal_guard.as_mut() {
            guard.cleanup()?;
        }

        info!(
            "TUI metrics - Frames: {}, Messages: {}, Avg render: {:.2}ms, Dropped: {}",
            self.metrics.frames_rendered,
            self.metrics.messages_processed,
            self.metrics.avg_render_time_ms,
            self.metrics.dropped_frames
        );

        Ok(())
    }
}

/// Draw one full frame: the view through `ui::draw`, then whichever overlays
/// are open, in stacking order. The body of `TuiRunner::draw_terminal`'s
/// draw closure, kept free of the terminal so tests can render it into a
/// `TestBackend`.
pub(crate) fn draw_frame(f: &mut Frame, app: &mut App) {
    // Use the rich ui::draw for the full frame
    if let Err(e) = crate::ui::draw(f, app) {
        // Fallback: render a minimal error message
        let error_text = format!("Render error: {}", e);
        let paragraph = Paragraph::new(error_text).style(app.theme.error);
        f.render_widget(paragraph, f.area());
    }

    // Render device selection modal overlay if visible
    if app.device_selection.visible {
        TuiRunner::render_device_selection_modal(f, f.area(), &app.device_selection, &app.theme);
    }

    // Render rig config picker modal overlay if visible (PAN-59)
    if app.rig_selection.visible {
        TuiRunner::render_rig_selection_modal(f, f.area(), &app.rig_selection, &app.theme);
    }

    // Render help overlay if visible
    if app.help_visible {
        TuiRunner::render_help_overlay(f, f.area(), app.help_scroll, &app.theme);
    }

    // Render operator-stop banner if active. Drawn before the
    // quit-confirm overlay so the latter sits on top — Q-press
    // then q-press should still let the operator quit.
    if app.stopped_by_operator {
        TuiRunner::render_stopped_by_operator_banner(f, f.area(), &app.theme);
    }

    // Render quit-confirm overlay if visible (drawn last so it sits on top)
    if app.quit_confirm_visible {
        TuiRunner::render_quit_confirm_overlay(f, f.area(), &app.theme);
    }

    // Render freq/split/offset modals (out-of-band ack has priority;
    // then freq modal; then offset modal — only one visible at a time).
    if app.out_of_band_ack_visible {
        crate::ui::render_out_of_band_modal(f, f.area(), app.out_of_band_rf_hz, &app.theme);
    } else if app.freq_modal.visible {
        crate::ui::render_freq_modal(f, f.area(), &app.freq_modal, &app.theme);
    } else if app.watchlist_modal.visible {
        crate::ui::render_watchlist_modal(f, f.area(), &app.watchlist_modal, &app.theme);
    } else if app.offset_modal.visible {
        crate::ui::render_offset_modal(f, f.area(), &app.offset_modal, &app.theme);
    } else if app.show_diagnostics {
        crate::ui::render_diagnostics_overlay(f, f.area(), app);
    } else if app.show_health {
        crate::ui::render_health_panel(f, f.area(), app);
    } else if app.show_recent_qsos {
        crate::ui::render_recent_qsos_panel(f, f.area(), app);
    } else if app.show_why {
        crate::ui::why::render_why_overlay(f, f.area(), app);
    } else if app.show_heard_by {
        crate::ui::heard_by::render_heard_by_overlay(f, f.area(), app);
    }
}

/// The outer style of an overlay whose block has always painted its border
/// colour across the whole box (help, quit confirm): the `modal` surface
/// background with the `border` token's foreground, so every Dark cell keeps
/// the colours it had. The caller still sets `border_style`/`title_style` so
/// the border token's modifiers reach the frame only.
fn bordered_surface(theme: &Theme, border: Style) -> Style {
    theme::bg_of(theme.modal).fg(theme::fg_color(border))
}

/// Create and run TUI with message bus integration
#[allow(clippy::too_many_arguments)]
pub async fn run_tui_with_message_bus(
    config: Config,
    message_rx: Receiver<TuiMessage>,
    message_tx: Sender<TuiCommand>,
    shutdown: Arc<AtomicBool>,
    last_input_ms: Arc<std::sync::atomic::AtomicU64>,
) -> Result<()> {
    run_tui_with_message_bus_and_need(
        config,
        message_rx,
        message_tx,
        shutdown,
        last_input_ms,
        None,
    )
    .await
}

/// Run with the coordinator's shared, read-only worked-history provider.
pub async fn run_tui_with_message_bus_and_need(
    config: Config,
    message_rx: Receiver<TuiMessage>,
    message_tx: Sender<TuiCommand>,
    shutdown: Arc<AtomicBool>,
    last_input_ms: Arc<std::sync::atomic::AtomicU64>,
    lookup: Option<Arc<dyn crate::dx_need::DxNeedLookup>>,
) -> Result<()> {
    let app = Arc::new(RwLock::new(App::new(config.clone(), None).await?));
    let mut runner = TuiRunner::new(app, config, message_rx, message_tx, shutdown, last_input_ms)?;
    runner.dx_need_lookup = lookup;
    runner.run().await
}

/// Width of the `?` overlay's key column (≥ longest key (21) + gap).
const HELP_KEY_COL: usize = 24;

/// PAN-88: `?` overlay geometry for a terminal of size `area`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HelpGeometry {
    /// The modal, borders included.
    pub modal: Rect,
    /// Rows available to the scrolling binding list.
    pub body_height: u16,
    /// Rendered body lines: group headings plus wrapped binding lines.
    pub total_lines: u16,
    /// Largest useful scroll offset; 0 when everything fits.
    pub max_scroll: u16,
}

/// Modal sizing: as wide as the widest unwrapped "  <key:24><desc>" or
/// "  <heading>" line, capped to the terminal; as tall as every line plus
/// chrome (title, 2 blank rows, footer, borders), capped likewise. Whatever
/// doesn't fit scrolls.
pub(crate) fn help_overlay_geometry(area: Rect) -> HelpGeometry {
    let widest_line = crate::keymap::KEYBINDINGS
        .iter()
        .map(|b| 2 + HELP_KEY_COL + b.action.chars().count())
        .chain(
            crate::keymap::Category::ALL
                .iter()
                .map(|c| 2 + c.heading().chars().count()),
        )
        .max()
        .unwrap_or(50);
    // +2 for the left/right borders.
    let modal_width = ((widest_line + 2) as u16).min(area.width.saturating_sub(2));
    // Line count only: styles never change how the body wraps.
    let total_lines = help_body_lines(modal_width.saturating_sub(2), &Theme::DARK).len() as u16;
    let modal_height = total_lines
        .saturating_add(5)
        .min(area.height.saturating_sub(2));
    // Inner height minus the 3 chrome rows (top blank, blank, footer).
    let body_height = modal_height.saturating_sub(2).saturating_sub(3);
    HelpGeometry {
        modal: Rect {
            x: (area.width.saturating_sub(modal_width)) / 2,
            y: (area.height.saturating_sub(modal_height)) / 2,
            width: modal_width,
            height: modal_height,
        },
        body_height,
        total_lines,
        max_scroll: total_lines.saturating_sub(body_height),
    }
}

/// Greedy word wrap of `text` into lines of at most `width` characters;
/// a word longer than `width` is split.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let mut word: Vec<char> = word.chars().collect();
        loop {
            let cur_len = cur.chars().count();
            let sep = usize::from(cur_len > 0);
            if cur_len + sep + word.len() <= width {
                if sep == 1 {
                    cur.push(' ');
                }
                cur.extend(word.iter());
                break;
            }
            if cur_len > 0 {
                lines.push(std::mem::take(&mut cur));
                continue;
            }
            // Word alone is wider than the column: hard-split it.
            let rest = word.split_off(width);
            lines.push(word.into_iter().collect());
            word = rest;
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// The `?` overlay's binding list for a modal `inner_width` columns wide.
/// PAN-111: grouped by task — a heading line per `Category::ALL` entry (the
/// same headings and order as docs/KEYBINDINGS.md), then that group's
/// bindings in table order. One line per binding, with a description that
/// doesn't fit wrapped under its own column (a hanging indent of
/// `2 + HELP_KEY_COL`), never back to column 0.
fn help_body_lines(inner_width: u16, theme: &Theme) -> Vec<ratatui::text::Line<'static>> {
    use ratatui::text::{Line, Span};
    let desc_width = (inner_width as usize).saturating_sub(2 + HELP_KEY_COL);
    let heading_style = theme.heading.add_modifier(Modifier::BOLD);
    let key_style = theme.help_key.add_modifier(Modifier::BOLD);
    let desc_style = theme.text;
    let mut out = Vec::new();
    for category in crate::keymap::Category::ALL {
        out.push(Line::from(Span::styled(
            format!("  {}", category.heading()),
            heading_style,
        )));
        for b in crate::keymap::KEYBINDINGS
            .iter()
            .filter(|b| b.category == category)
        {
            let mut desc_lines = wrap_words(b.action, desc_width).into_iter();
            out.push(Line::from(vec![
                Span::styled(
                    format!("  {:<width$}", b.key, width = HELP_KEY_COL),
                    key_style,
                ),
                Span::styled(desc_lines.next().unwrap_or_default(), desc_style),
            ]));
            for cont in desc_lines {
                out.push(Line::from(vec![
                    Span::raw(" ".repeat(2 + HELP_KEY_COL)),
                    Span::styled(cont, desc_style),
                ]));
            }
        }
    }
    out
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::app::App;
    use crate::config::Config;
    use crossbeam_channel::unbounded;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    /// Monotonic counter giving each `make_runner()` call its own
    /// `tui_state_path()` override, so concurrently-running tests never
    /// share (and race on) the same file — see `App::set_test_tui_state_path`.
    static TEST_STATE_PATH_COUNTER: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    #[tokio::test]
    async fn pan291_tx_meter_messages_update_the_app() {
        use pancetta_core::tx_meter::{ForwardPower, TxMeterCapability, TxMeterReading};
        let (mut runner, _, app) = make_runner().await;
        let capability = TxMeterCapability {
            forward_power: true,
            alc: true,
            alc_limit: Some(0.5),
        };
        let reading = TxMeterReading {
            forward_power: Some(ForwardPower::Watts(48.0)),
            alc: Some(0.12),
        };
        runner
            .handle_message(TuiMessage::TxMeterCapability(capability))
            .await
            .unwrap();
        runner
            .handle_message(TuiMessage::TxMeterUpdate(reading))
            .await
            .unwrap();
        let app = app.read().await;
        assert_eq!(app.tx_meter_capability, Some(capability));
        assert_eq!(app.tx_meter, Some(reading));
        assert!(app.tx_meter_at.is_some());
        assert_eq!(app.tx_meter_live_at(UtcTimestamp::now()), Some(reading));
    }

    #[tokio::test]
    async fn pan351_health_recovery_removes_only_matching_warning() {
        use pancetta_core::DiagnosticLevel::{Info, Warn};
        let (mut runner, _, app) = make_runner().await;
        // Both conditions can be active. Recovering one must leave the other.
        for (code, component) in [(101, "dsp"), (102, "audio")] {
            runner
                .handle_message(TuiMessage::CodedStatusUpdate {
                    component: component.into(),
                    status: "fault".into(),
                    level: Warn,
                    code,
                })
                .await
                .unwrap();
        }
        runner
            .handle_message(TuiMessage::CodedStatusUpdate {
                component: "audio".into(),
                status: "restored".into(),
                level: Info,
                code: 102,
            })
            .await
            .unwrap();
        assert_eq!(app.read().await.status_message(), "dsp: fault");
        runner
            .handle_message(TuiMessage::CodedStatusUpdate {
                component: "dsp".into(),
                status: "resumed".into(),
                level: Info,
                code: 101,
            })
            .await
            .unwrap();
        let a = app.read().await;
        assert_eq!(a.selected_status(), Some(("dsp: resumed", Info)));
        assert!(
            a.alerts.is_empty(),
            "transient health feedback must not create strip alerts"
        );
    }

    #[tokio::test]
    async fn contest_score_ignores_old_generation_and_survives_status_updates() {
        use pancetta_qso::contest::ledger::*;
        let (mut runner, _, app) = make_runner().await;
        let update = ContestScoreUpdate {
            generation: 2,
            instance_id: "test".into(),
            rules_id: "ksqp-ft-2026".into(),
            display_name: "KSQP 2026".into(),
            outside_period: false,
            state: ContestScoreState::Loading,
        };
        runner
            .handle_message(TuiMessage::ContestScore(update.clone()))
            .await
            .unwrap();
        let mut stale = update.clone();
        stale.generation = 1;
        stale.state = ContestScoreState::Unavailable("old failure".into());
        runner
            .handle_message(TuiMessage::ContestScore(stale))
            .await
            .unwrap();
        runner
            .handle_message(TuiMessage::StatusUpdate {
                component: "qso".into(),
                status: "update".into(),

                level: pancetta_core::DiagnosticLevel::Info,
            })
            .await
            .unwrap();
        pan89_decode_burst(&mut runner, 5).await;
        assert_eq!(app.read().await.contest_score.as_ref(), Some(&update));
        let mut recovered = update;
        recovered.generation = 3;
        recovered.state =
            ContestScoreState::Unavailable("contest history could not be read".into());
        runner
            .handle_message(TuiMessage::ContestScore(recovered.clone()))
            .await
            .unwrap();
        assert_eq!(app.read().await.contest_score.as_ref(), Some(&recovered));
    }

    #[tokio::test]
    async fn pan351_error_survives_decodes_and_service_info() {
        let (mut r, _, app) = make_runner().await;
        r.handle_message(TuiMessage::Error {
            component: "Logbook".into(),
            message: "ADIF write failed".into(),
            code: Some(351),
        })
        .await
        .unwrap();
        pan89_decode_burst(&mut r, 28).await;
        r.handle_message(TuiMessage::StatusUpdate {
            component: "Autonomous".into(),
            status: "Idle".into(),
            level: pancetta_core::DiagnosticLevel::Info,
        })
        .await
        .unwrap();
        r.handle_message(TuiMessage::DecodeEffortUpdate {
            effort: "DEEP".into(),
            budget_ms: 1000,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read().await.status_message(),
            "Error: ADIF write failed"
        );
    }
    #[tokio::test]
    async fn pan351_status_message_levels() {
        for level in [
            pancetta_core::DiagnosticLevel::Info,
            pancetta_core::DiagnosticLevel::Warn,
        ] {
            let (mut r, _, app) = make_runner().await;
            r.handle_message(TuiMessage::StatusUpdate {
                component: "Test".into(),
                status: "feedback".into(),
                level,
            })
            .await
            .unwrap();
            assert_eq!(app.read().await.selected_status().unwrap().1, level);
        }
        let (mut r, _, app) = make_runner().await;
        r.handle_message(TuiMessage::Error {
            component: "Test".into(),
            message: "failure".into(),
            code: None,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read().await.selected_status().unwrap().1,
            pancetta_core::DiagnosticLevel::Error
        );
    }
    #[tokio::test]
    async fn pan351_idle_frame_prunes_expired_status() {
        let (mut r, _, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.clear_status_for_test();
            a.status_test_push(
                "old",
                pancetta_core::DiagnosticLevel::Info,
                std::time::Instant::now() - Duration::from_secs(5),
            );
            assert_eq!(a.status_test_len(), 1);
        }
        r.render_frame().await.unwrap();
        let a = app.read().await;
        assert_eq!(a.status_test_len(), 0);
        assert!(a.status_message().is_empty());
    }
    #[tokio::test]
    async fn pan351_resolve_and_acknowledge_status() {
        let (mut r, _, app) = make_runner().await;
        for (code, message) in [(1, "one"), (2, "two")] {
            r.handle_message(TuiMessage::Error {
                component: "Audio".into(),
                message: message.into(),
                code: Some(code),
            })
            .await
            .unwrap();
        }
        r.handle_message(TuiMessage::ErrorResolved {
            component: "Audio".into(),
            code: 1,
        })
        .await
        .unwrap();
        assert_eq!(app.read().await.status_message(), "Error: two");
        {
            let mut a = app.write().await;
            a.set_local_status("key echo".into(), pancetta_core::DiagnosticLevel::Info);
            a.acknowledge_readiness();
            a.status_test_prune(std::time::Instant::now() + Duration::from_secs(5));
            assert!(a.selected_status().is_none());
        }
        // Resolution still clears a transient whose readiness identity was evicted.
        {
            let mut a = app.write().await;
            a.add_coded_error_message("lost alert".into(), Some(3));
            a.alerts.clear();
        }
        r.handle_message(TuiMessage::ErrorResolved {
            component: "Audio".into(),
            code: 3,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read().await.status_message(),
            "Audio recovered — alert cleared"
        );
        // More than eight errors evict the oldest transient but not its readiness alert.
        {
            let mut a = app.write().await;
            a.add_coded_error_message("failure 10".into(), Some(10));
            for code in 11..19 {
                a.status_test_push(
                    &format!("Error: failure {code}"),
                    pancetta_core::DiagnosticLevel::Error,
                    std::time::Instant::now(),
                );
            }
            assert!(a.alerts.iter().any(|a| a.code == Some(10)));
            assert_eq!(a.resolve_alerts(10), 1);
            assert_eq!(a.status_message(), "Error: failure 18");
            a.acknowledge_readiness();
        }
        // Recovery still clears readiness when the transient has already expired.
        {
            let mut a = app.write().await;
            a.add_coded_error_message("expired transient".into(), Some(4));
            a.status_test_prune(std::time::Instant::now() + Duration::from_secs(30));
        }
        r.handle_message(TuiMessage::ErrorResolved {
            component: "Audio".into(),
            code: 4,
        })
        .await
        .unwrap();
        assert!(app.read().await.alerts.iter().all(|a| a.code != Some(4)));
    }
    #[tokio::test]
    async fn pan351_status_expiry_preserves_readiness() {
        let (_, _, app) = make_runner().await;
        let mut a = app.write().await;
        a.add_coded_error_message("sticky".into(), Some(351));
        let before = crate::readiness::readiness_items(&a);
        a.status_test_prune(std::time::Instant::now() + Duration::from_secs(30));
        assert_eq!(a.alerts.len(), 1);
        assert!(!a.alerts[0].acknowledged);
        assert_eq!(crate::readiness::readiness_items(&a), before);
        for i in 0..28 {
            a.status_test_push(
                &i.to_string(),
                pancetta_core::DiagnosticLevel::Info,
                std::time::Instant::now(),
            );
        }
        assert_eq!(a.alerts.len(), 1);
        assert!(!a.alerts[0].acknowledged);
    }

    #[tokio::test]
    async fn cluster_spot_message_preserves_mode_and_band() {
        // PAN-345: the cluster's parsed mode and the coordinator's band reach
        // the row through the real handler; CW stays CW and an unknown mode
        // is `Unknown`, never FT8.
        let (mut runner, _, app) = make_runner().await;
        for (call, mode, band, shown) in [
            (
                "JA1FT8",
                Some(pancetta_core::Mode::FT8),
                Some(pancetta_core::Band::Band20m),
                "FT8",
            ),
            (
                "JA1CW",
                Some(pancetta_core::Mode::CW),
                Some(pancetta_core::Band::Band20m),
                "CW",
            ),
            ("JA1UNK", None, None, "Unknown"),
        ] {
            runner
                .handle_message(TuiMessage::DxSpot {
                    callsign: call.to_string(),
                    frequency: 14_074_000,
                    mode,
                    band,
                    spotter: "W1ABC".to_string(),
                    worked_before: false,
                    needed: false,
                    atno: false,
                    band_needed: false,
                })
                .await
                .unwrap();
            let app = app.read().await;
            let row = &app.dx_stations[call];
            assert_eq!(row.mode, shown, "{call}");
            assert_eq!(row.band, band, "{call}");
            assert_eq!(row.frequency, 14_074_000.0, "{call}: Hz kept unchanged");
        }
    }

    fn counted_draw(
        runner: &mut TuiRunner,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            runner.prepare_frame().await;
            let app = runner.app.read().await;
            let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(
                app.terminal_size.0,
                app.terminal_size.1,
            ))?;
            terminal.draw(|f| crate::ui::draw(f, &app).unwrap())?;
            runner.metrics.frames_rendered += 1;
            Ok(())
        })
    }

    #[tokio::test]
    async fn pan319_idle_draws_only_initial_and_clock_ticks() {
        let (mut runner, _, _) = make_runner().await;
        let start = Instant::now();
        runner.redraw = RedrawSchedule::new(start);
        for ms in (0..=10_000).step_by(10) {
            runner
                .iteration(start + Duration::from_millis(ms), counted_draw)
                .await
                .unwrap();
            assert_eq!(runner.metrics.frames_rendered, 1 + ms / 1000);
        }
        runner
            .iteration(start + Duration::from_secs(25), counted_draw)
            .await
            .unwrap();
        assert_eq!(runner.metrics.frames_rendered, 12, "late ticks coalesce");
    }

    #[tokio::test]
    async fn pan319_input_and_messages_request_redraw() {
        let (mut r, _, _) = make_runner().await;
        let start = Instant::now();
        r.redraw = RedrawSchedule::new(start);
        r.iteration(start, counted_draw).await.unwrap();
        r.dispatch_event(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)))
            .await
            .unwrap();
        r.iteration(start + Duration::from_millis(1), counted_draw)
            .await
            .unwrap();
        assert_eq!(r.metrics.frames_rendered, 2);
        r.dispatch_event(Event::FocusLost).await.unwrap();
        r.iteration(start + Duration::from_millis(2), counted_draw)
            .await
            .unwrap();
        assert_eq!(r.metrics.frames_rendered, 2);
        r.dispatch_event(Event::FocusGained).await.unwrap();
        r.iteration(start + Duration::from_millis(3), counted_draw)
            .await
            .unwrap();
        assert_eq!(r.metrics.frames_rendered, 3);
        r.dispatch_event(Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            column: 2,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }))
        .await
        .unwrap();
        r.iteration(start + Duration::from_millis(4), counted_draw)
            .await
            .unwrap();
        assert_eq!(r.metrics.frames_rendered, 4);
    }

    #[tokio::test]
    async fn pan319_message_burst_coalesces_without_losing_dirty() {
        let (mut r, _, _) = make_runner().await;
        let start = Instant::now();
        r.redraw = RedrawSchedule::new(start);
        r.iteration(start, counted_draw).await.unwrap();
        let (tx, rx) = unbounded();
        r.message_rx = rx;
        for _ in 0..25 {
            tx.send(TuiMessage::WaterfallUpdate { rows: vec![] })
                .unwrap();
        }
        for ms in [1, 2, 3] {
            r.process_messages().await.unwrap();
            r.iteration(start + Duration::from_millis(ms), counted_draw)
                .await
                .unwrap();
            assert!(r.redraw.dirty);
        }
        assert_eq!(r.metrics.messages_processed, 25);
        assert_eq!(r.metrics.frames_rendered, 1);
        r.iteration(start + Duration::from_millis(33), counted_draw)
            .await
            .unwrap();
        assert_eq!(r.metrics.frames_rendered, 2);
        assert!(!r.redraw.dirty);
        r.redraw.request(false);
        let failed = r
            .iteration(start + Duration::from_millis(66), |_| {
                Box::pin(async { anyhow::bail!("draw failed") })
            })
            .await;
        assert!(failed.is_err());
        assert!(r.redraw.dirty);
    }

    #[tokio::test]
    async fn pan319_resize_bypasses_redraw_deadlines() {
        let (mut r, commands, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::DxHunter;
            a.active_view = crate::view::ActiveView::Hunt;
            for i in 0..60 {
                a.add_dx_spot(
                    format!("W{i}ABC"),
                    14.074,
                    None,
                    "FT8".into(),
                    -10,
                    false,
                    false,
                    false,
                    false,
                );
            }
            for row in a.dx_stations.values_mut() {
                row.source = crate::app::SpotSource::Local;
                row.spot_rf_hz = None;
                row.audio_offset_hz = Some(1500);
            }
            a.dx_hunter_scroll = 40;
            a.clamp_dx_hunter_selection();
        }
        let target = app.read().await.get_selected_station().unwrap().0;
        let start = Instant::now();
        r.redraw = RedrawSchedule::new(start);
        r.iteration(start, counted_draw).await.unwrap();
        for (i, (w, h)) in [(132, 24), (0, 0), (1, 1)].into_iter().enumerate() {
            r.dispatch_event(Event::Resize(w, h)).await.unwrap();
            assert_eq!(app.read().await.terminal_size, (w, h));
            if i == 0 {
                r.dispatch_event(Event::Key(key(' '))).await.unwrap();
                assert!(
                    matches!(commands.try_recv(), Ok(TuiCommand::CallStation { callsign, .. }) if callsign == target)
                );
            }
            r.iteration(start + Duration::from_millis(i as u64 + 1), counted_draw)
                .await
                .unwrap();
        }
        assert_eq!(r.metrics.frames_rendered, 4);
        assert_eq!(app.read().await.get_selected_station().unwrap().0, target);
    }

    #[tokio::test]
    async fn pan319_initial_size_matches_backend() {
        let (_, _, app) = make_runner().await;
        let terminal = Terminal::new(ratatui::backend::TestBackend::new(132, 48)).unwrap();
        record_terminal_size(&mut *app.write().await, &terminal).unwrap();
        assert_eq!(app.read().await.terminal_size, (132, 48));
    }

    #[derive(Default)]
    struct FrameOutput {
        bytes: Vec<u8>,
        flushes: usize,
        fail_flush: bool,
        fail_write: bool,
        flush_offsets: Vec<usize>,
    }
    impl Write for FrameOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(bytes);
            if self.fail_write {
                return Err(io::Error::other("write"));
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            self.flush_offsets.push(self.bytes.len());
            if self.fail_flush {
                Err(io::Error::other("flush"))
            } else {
                Ok(())
            }
        }
    }

    #[derive(Clone, Default)]
    struct RecordingOutput(Arc<std::sync::Mutex<FrameOutput>>);
    impl Write for RecordingOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.lock().unwrap().flush()
        }
    }

    #[tokio::test]
    async fn pan319_frame_output_is_synchronized() {
        let (_, _, app) = make_runner().await;
        for view in [
            crate::view::ActiveView::Operate,
            crate::view::ActiveView::Hunt,
            crate::view::ActiveView::Run,
            crate::view::ActiveView::Monitor,
        ] {
            let mut a = app.write().await;
            a.active_view = view;
            a.help_visible = true;
            let recording = RecordingOutput::default();
            let mut terminal = Terminal::with_options(
                CrosstermBackend::new(recording.clone()),
                ratatui::TerminalOptions {
                    viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 132, 40)),
                },
            )
            .unwrap();
            TuiRunner::draw_terminal(&mut terminal, &mut a).unwrap();
            let output = recording.0.lock().unwrap();
            assert!(output.bytes.starts_with(b"\x1b[?2026h"));
            assert!(output.bytes.ends_with(b"\x1b[?2026l"));
            assert!(output.bytes.windows(4).any(|w| w == b"Help"));
            // Ratatui flushes inside draw as well; the last flush is ours.
            assert!(output.flushes >= 2);
            assert_eq!(output.flush_offsets.last(), Some(&output.bytes.len()));
        }
    }

    #[test]
    fn pan319_draw_error_ends_synchronization() {
        let mut output = FrameOutput {
            fail_flush: true,
            ..Default::default()
        };
        let err = synchronized_frame(
            &mut output,
            begin_frame,
            |_| Err::<(), _>(io::Error::other("original draw")),
            end_frame,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "original draw");
        assert!(output.bytes.ends_with(b"\x1b[?2026l"));
        assert_eq!(output.flushes, 1);
        assert_eq!(
            synchronized_frame(&mut output, begin_frame, |_| Ok(()), end_frame)
                .unwrap_err()
                .to_string(),
            "flush"
        );
        let mut output = FrameOutput::default();
        let err = synchronized_frame(
            &mut output,
            begin_frame,
            |w| {
                w.fail_write = true;
                Ok(())
            },
            end_frame,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "write");
        assert_eq!(
            output.flushes, 1,
            "flush is attempted even after an end-marker error"
        );
    }

    #[tokio::test]
    async fn pan319_waterfall_prunes_station_maps() {
        let (mut r, _, app) = make_runner().await;
        for rows in [vec![], vec![vec![1.0]; 451]] {
            {
                let mut a = app.write().await;
                for call in ["W5ABC", "w6abc", "<W7ABC>"] {
                    a.add_dx_spot(
                        call.into(),
                        14.074,
                        None,
                        "FT8".into(),
                        -10,
                        false,
                        false,
                        false,
                        false,
                    );
                    a.set_station_state(call, "AR");
                }
                a.dx_stations.get_mut("W5ABC").unwrap().last_seen -= SignedDuration::from_hours(25);
                a.set_station_state("W8ABC", "AR");
                a.dx_hunter_scroll = 40;
            }
            r.handle_message(TuiMessage::WaterfallUpdate { rows })
                .await
                .unwrap();
            let a = app.read().await;
            assert!(!a.dx_stations.contains_key("W5ABC"));
            assert_eq!(a.station_state_for("W5ABC"), None);
            assert_eq!(a.station_state_for("W8ABC"), None);
            for call in ["w6abc", "<W7ABC>"] {
                assert_eq!(a.station_state_for(call), Some("AR"));
            }
            assert!(a.waterfall_data.len() <= 450);
            assert!(a.dx_hunter_scroll < a.displayed_dx_stations().len());
        }
    }

    #[tokio::test]
    async fn pan319_tick_refreshes_time_dependent_state() {
        let (mut r, _, app) = make_runner().await;
        let start = Instant::now();
        r.redraw = RedrawSchedule::new(start);
        r.iteration(start, counted_draw).await.unwrap();
        {
            let mut a = app.write().await;
            a.add_error_message("sticky readiness".into());
            a.clear_status_for_test();
            a.status_test_push(
                "expired",
                pancetta_core::DiagnosticLevel::Info,
                Instant::now() - Duration::from_secs(6),
            );
            a.autonomous_status = Some(crate::app::AutonomousStatus {
                enabled: true,
                state: "Hunting".into(),
                slot_parity: None,
                listen_counter: "0/5".into(),
                active_qsos: 0,
                max_qsos: 1,
                idle_cycles: 0,
                band_name: "20m".into(),
                tx_offset_hz: 1500.0,
            });
        }
        r.iteration(start + Duration::from_secs(1), counted_draw)
            .await
            .unwrap();
        let a = app.read().await;
        assert_eq!(a.status_test_len(), 0);
        assert!(a.autonomous_init_paused);
        assert_eq!(a.alerts.len(), 1);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(132, 40)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &a).unwrap()).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("sticky readiness"));
        assert!(!text.contains("expired"));
        assert!(text.contains(" UTC"));
        assert_eq!(r.metrics.frames_rendered, 2);
    }

    pub(super) async fn make_runner() -> (
        TuiRunner,
        crossbeam_channel::Receiver<TuiCommand>,
        Arc<RwLock<App>>,
    ) {
        // Test seam: every test that builds an App via make_runner() gets
        // its own throwaway state-file path, so no test — including the
        // `v`/`V` view-cycling tests, which actually write to it — ever
        // touches the operator's real `~/.pancetta/tui_state.json`, and no
        // two tests running in parallel can race on the same file. Include the
        // process ID because nextest starts a fresh counter in each process.
        let n = TEST_STATE_PATH_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let state_path = std::env::temp_dir().join(format!(
            "pancetta_tui_test_state_{}_{n}.json",
            std::process::id()
        ));
        App::set_test_tui_state_path(state_path);

        let app = Arc::new(RwLock::new(
            App::new(Config::default(), None).await.unwrap(),
        ));
        let (_tui_msg_tx, tui_msg_rx) = unbounded::<TuiMessage>();
        let (cmd_tx, cmd_rx) = unbounded::<TuiCommand>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let runner = TuiRunner::new_for_test(
            Arc::clone(&app),
            Config::default(),
            tui_msg_rx,
            cmd_tx,
            shutdown,
        )
        .unwrap();
        (runner, cmd_rx, app)
    }

    #[tokio::test]
    async fn idle_headless_render_refreshes_need_without_a_message() {
        use crate::dx_need::{DxNeedLookup, DxNeedStatus};
        struct Need(AtomicBool);
        impl DxNeedLookup for Need {
            fn lookup_need(
                &self,
                _: &str,
                _: Option<&'static str>,
                _: Option<&str>,
                _: Option<&str>,
                hz: f64,
                _mode: Option<&str>,
            ) -> DxNeedStatus {
                assert_eq!(hz, 14_074_000.0);
                let needed = self.0.load(Ordering::Relaxed);
                DxNeedStatus {
                    grid_needed: Some(needed),
                    state: Some("AR".into()),
                    state_needed: Some(needed),
                    ..Default::default()
                }
            }
        }
        let (mut runner, _, app) = make_runner().await;
        let provider = Arc::new(Need(AtomicBool::new(true)));
        runner.dx_need_lookup = Some(provider.clone());
        {
            let mut app = app.write().await;
            app.station_info.operating_frequency = 14.074;
            app.add_dx_spot(
                "W5ABC".into(),
                14.074,
                None,
                "FT8".into(),
                -10,
                false,
                false,
                false,
                false,
            );
        }
        let now = runner.redraw.next_tick;
        runner.iteration(now, counted_draw).await.unwrap();
        assert_eq!(
            app.read().await.dx_need_for("W5ABC").unwrap().state_needed,
            Some(true)
        );
        provider.0.store(false, Ordering::Relaxed);
        let now = runner.redraw.next_tick;
        runner.iteration(now, counted_draw).await.unwrap();
        let app = app.read().await;
        let need = app.dx_need_for("W5ABC").unwrap();
        assert_eq!(need.grid_needed, Some(false));
        assert_eq!(need.state_needed, Some(false));
        assert_eq!(need.state.as_deref(), Some("AR"));
    }

    pub(super) fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    pub(super) fn key_shift(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)
    }

    // ---- PAN-327: key dispatch through the keymap table -------------------

    /// Put `app` into a main-view context where `when` holds: `Panel(p)`
    /// focuses `p`; `NotPanel`/`NeitherPanel` focus the first panel (in
    /// BandActivity, QsoStatus, Callers, DxHunter, TxPlacement order) that
    /// satisfies them; `StopBanner` raises the stop banner; `ZoomNoBanner`
    /// zooms.
    fn enter_context(app: &mut App, when: crate::keymap::When) {
        use crate::app::ActivePanel;
        use crate::keymap::When;
        let first_panel = |ok: &dyn Fn(ActivePanel) -> bool| {
            [
                ActivePanel::BandActivity,
                ActivePanel::QsoStatus,
                ActivePanel::Callers,
                ActivePanel::DxHunter,
                ActivePanel::TxPlacement,
            ]
            .into_iter()
            .find(|p| ok(*p))
            .expect("some panel satisfies the condition")
        };
        match when {
            When::RigModelField => app.rig_selection.active_field = crate::app::RigField::Model,
            When::Always => {}
            When::Panel(p) => app.active_panel = p,
            When::NotPanel(p) => app.active_panel = first_panel(&|q| q != p),
            When::NeitherPanel(a, b) => app.active_panel = first_panel(&|q| q != a && q != b),
            When::StopBanner => app.stopped_by_operator = true,
            When::ZoomNoBanner => app.zoomed = true,
            When::BandFilterClearable => {
                app.active_panel = ActivePanel::BandActivity;
                app.band_filter.preset = crate::band_filter::BandFilterPreset::Needed;
            }
        }
    }

    fn enter_scope(app: &mut App, scope: crate::keymap::Scope) {
        use crate::keymap::Scope;
        match scope {
            Scope::Global | Scope::Main => {}
            Scope::OutOfBandAck => app.out_of_band_ack_visible = true,
            Scope::QuitConfirm => app.quit_confirm_visible = true,
            Scope::Help => app.help_visible = true,
            Scope::DevicePicker => app.device_selection.visible = true,
            Scope::RigBookmarkName | Scope::RigBookmarkList | Scope::RigForm => {
                app.rig_selection.visible = true;
                app.rig_selection.naming_bookmark = scope == Scope::RigBookmarkName;
                app.rig_selection.bookmark_overlay_visible = scope == Scope::RigBookmarkList;
            }
            Scope::WatchlistModal => app.watchlist_modal.visible = true,
            Scope::FreqModal => app.freq_modal.visible = true,
            Scope::OffsetModal => app.offset_modal.visible = true,
            Scope::BandFilterPrompt => app.band_filter_prompt.visible = true,
            Scope::Compose => app.compose_mode = true,
            Scope::Diagnostics => app.show_diagnostics = true,
            Scope::Health => app.show_health = true,
            Scope::RecentQsos => app.show_recent_qsos = true,
            Scope::Why => app.show_why = true,
            Scope::HeardBy => app.show_heard_by = true,
        }
    }

    /// Gherkin (PAN-327): Given each row of KEYBINDINGS.md, When its key is
    /// pressed in the documented context, Then the named action fires and
    /// no other. Pressed with a modifier its chord refuses, the action never
    /// fires.
    #[tokio::test]
    async fn every_documented_key_fires_its_action_and_no_other() {
        use crate::keymap::{Mods, KEYBINDINGS};
        const ANY: [KeyModifiers; 4] = [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
        ];
        for row in KEYBINDINGS {
            for chord in row.chords {
                let (admitted, refused): (&[KeyModifiers], &[KeyModifiers]) = match chord.mods {
                    Mods::Any => (&ANY, &[]),
                    Mods::NoCtrlAlt => (&ANY[..2], &ANY[2..]),
                    Mods::Bare => (&ANY[..1], &ANY[1..]),
                };
                for &mods in admitted {
                    let (mut runner, _cmd_rx, app) = make_runner().await;
                    {
                        let mut app = app.write().await;
                        enter_scope(&mut app, chord.scope);
                        enter_context(&mut app, chord.when);
                    }
                    let result = runner
                        .handle_key_event(KeyEvent::new(chord.code, mods))
                        .await;
                    assert!(
                        result.is_ok(),
                        "row {:?}: {:?}+{mods:?} returned {result:?}",
                        row.key,
                        chord.code
                    );
                    assert_eq!(
                        runner.dispatched,
                        vec![chord.action],
                        "row {:?}: {:?}+{mods:?} in {:?}",
                        row.key,
                        chord.code,
                        chord.when
                    );
                }
                for &mods in refused {
                    let (mut runner, _cmd_rx, app) = make_runner().await;
                    {
                        let mut app = app.write().await;
                        enter_scope(&mut app, chord.scope);
                        enter_context(&mut app, chord.when);
                    }
                    let result = runner
                        .handle_key_event(KeyEvent::new(chord.code, mods))
                        .await;
                    assert!(
                        result.is_ok(),
                        "row {:?}: {:?}+{mods:?} returned {result:?}",
                        row.key,
                        chord.code
                    );
                    assert!(
                        !runner.dispatched.contains(&chord.action),
                        "row {:?}: {:?}+{mods:?} must not fire {:?}",
                        row.key,
                        chord.code,
                        chord.action
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn every_modal_key_fires_its_action_and_no_other() {
        use crate::keymap::{Mods, MODAL_BINDINGS};
        for chord in MODAL_BINDINGS {
            for mods in [
                KeyModifiers::NONE,
                KeyModifiers::SHIFT,
                KeyModifiers::CONTROL,
                KeyModifiers::ALT,
            ] {
                assert_eq!(chord.mods, Mods::Any);
                let (mut runner, _rx, app) = make_runner().await;
                {
                    let mut app = app.write().await;
                    enter_scope(&mut app, chord.scope);
                    enter_context(&mut app, chord.when);
                }
                runner
                    .handle_key_event(KeyEvent::new(chord.code, mods))
                    .await
                    .unwrap();
                assert_eq!(runner.dispatched, vec![chord.action], "{chord:?} {mods:?}");
            }
        }
    }

    #[tokio::test]
    async fn every_text_entry_scope_dispatches_its_char_action() {
        use crate::keymap::Scope;
        for scope in [
            Scope::RigBookmarkName,
            Scope::RigForm,
            Scope::WatchlistModal,
            Scope::FreqModal,
            Scope::OffsetModal,
            Scope::BandFilterPrompt,
            Scope::Compose,
        ] {
            for model in [false, true] {
                for c in ['a', '7', '.', '\n', 'Q'] {
                    for mods in [KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT] {
                        let (mut runner, _rx, app) = make_runner().await;
                        let expected = {
                            let mut app = app.write().await;
                            enter_scope(&mut app, scope);
                            app.rig_selection.active_field = if model {
                                crate::app::RigField::Model
                            } else {
                                crate::app::RigField::Port
                            };
                            if c == 'Q' {
                                Some(Action::EmergencyStop)
                            } else {
                                match scope {
                                    Scope::RigBookmarkName if !c.is_control() => {
                                        Some(Action::BookmarkNameChar(c))
                                    }
                                    Scope::RigForm if model && !c.is_control() => {
                                        Some(Action::RigModelChar(c))
                                    }
                                    Scope::WatchlistModal => Some(Action::WatchlistChar(c)),
                                    Scope::FreqModal if c.is_ascii_digit() || c == '.' => {
                                        Some(Action::FreqModalChar(c))
                                    }
                                    Scope::OffsetModal if c.is_ascii_digit() => {
                                        Some(Action::OffsetModalChar(c))
                                    }
                                    Scope::BandFilterPrompt if !c.is_control() => {
                                        Some(Action::BandFilterChar(c))
                                    }
                                    Scope::Compose => Some(Action::ComposeChar(c)),
                                    _ => None,
                                }
                            }
                        };
                        runner
                            .handle_key_event(KeyEvent::new(KeyCode::Char(c), mods))
                            .await
                            .unwrap();
                        assert_eq!(
                            runner.dispatched,
                            expected.into_iter().collect::<Vec<_>>(),
                            "{scope:?} {c:?} {mods:?}"
                        );
                    }
                }
            }
        }
    }

    /// Shift+Q dispatches EmergencyStop, and only that, while the quit
    /// confirm is open (a dialog the main-view chords never reach).
    #[tokio::test]
    async fn shift_q_dispatches_emergency_stop_through_an_open_dialog() {
        let (mut runner, cmd_rx, app) = make_runner().await;
        app.write().await.quit_confirm_visible = true;
        runner.handle_key_event(key_shift('Q')).await.unwrap();
        assert_eq!(runner.dispatched, vec![Action::EmergencyStop]);
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::OperatorEmergencyStop)
        ));
        assert!(app.read().await.quit_confirm_visible);
    }

    /// Characterization (PAN-327): the Ctrl/Alt guards on `G`, `W` and `w`
    /// were untested before the table carried them. Each modified press at
    /// the main view sends nothing, opens nothing and leaves the status line.
    #[tokio::test]
    async fn ctrl_or_alt_g_w_and_w_are_swallowed_at_main_view() {
        for c in ['G', 'W', 'w'] {
            for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
                let (mut runner, cmd_rx, app) = make_runner().await;
                let before = app.read().await.status_message().clone();
                runner
                    .handle_key_event(KeyEvent::new(KeyCode::Char(c), mods))
                    .await
                    .unwrap();
                let app = app.read().await;
                assert!(cmd_rx.try_recv().is_err(), "{c:?}+{mods:?} sent a command");
                assert!(
                    !app.watchlist_modal.visible,
                    "{c:?}+{mods:?} opened the watchlist"
                );
                assert!(!app.show_why, "{c:?}+{mods:?} opened Why");
                assert_eq!(
                    app.status_message(),
                    before,
                    "{c:?}+{mods:?} wrote the status line"
                );
                assert!(runner.dispatched.is_empty());
            }
        }
    }

    /// Every effectful golden press dispatches exactly one action in every scope.
    #[tokio::test]
    async fn every_effectful_key_resolves_to_an_action() {
        use super::key_effects::{key_universe, press, scratch_dir, MOD_SETS, SCENARIOS};
        let dir = scratch_dir("dispatch");
        let mut n = 0usize;
        for scenario in SCENARIOS {
            for code in key_universe() {
                for (mod_name, mods) in MOD_SETS {
                    n += 1;
                    let (runner, effect) = press(&dir, n, scenario, code, mods).await;
                    let what = format!("{} | {code:?} | {mod_name}", scenario.name);
                    if code == KeyCode::Char('Q') {
                        assert_eq!(runner.dispatched, vec![Action::EmergencyStop], "{what}");
                    } else {
                        assert!(
                            runner.dispatched.len() <= 1,
                            "{what}: {:?}",
                            runner.dispatched
                        );
                        assert!(
                            effect.is_empty() || runner.dispatched.len() == 1,
                            "{what}: effect {effect:?} but no action dispatched"
                        );
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Characterization (PAN-327): while Help or Health is open, every key
    /// except Shift+Q first clamps the stored scroll to the viewport maximum,
    /// even a key the overlay swallows. Shift+Q returns before the clamp.
    #[tokio::test]
    async fn help_and_health_clamp_scroll_on_swallowed_keys() {
        let (mut runner, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.help_visible = true;
            a.help_scroll = 10_000;
        }
        runner.handle_key_event(key_shift('Q')).await.unwrap();
        assert_eq!(app.read().await.help_scroll, 10_000);
        runner.handle_key_event(key('j')).await.unwrap();
        assert!(app.read().await.help_scroll < 10_000);
        assert!(app.read().await.help_visible);

        let (mut runner, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.show_health = true;
            a.health_scroll = 10_000;
        }
        runner.handle_key_event(key('j')).await.unwrap();
        assert!(app.read().await.health_scroll < 10_000);
        assert!(app.read().await.show_health);
    }

    // ---- PAN-89: readiness strip ------------------------------------------

    fn pan89_decode(i: usize) -> crate::app::DecodedMessageView {
        crate::app::DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14_074_000.0,
            mode: "FT8".to_string(),
            snr: -10,
            delta_time: 0.0,
            delta_freq: 1500.0,
            call_sign: Some(format!("K{i}ABC")),
            grid_square: None,
            message: format!("CQ K{i}ABC FN42"),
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

    async fn pan89_decode_burst(r: &mut TuiRunner, n: usize) {
        for i in 0..n {
            r.handle_message(TuiMessage::DecodedMessage(pan89_decode(i)))
                .await
                .unwrap();
        }
    }

    /// Row 1 (the readiness strip) of a full 120x40 render.
    async fn pan89_strip_row(app: &Arc<RwLock<App>>) -> String {
        use ratatui::{backend::TestBackend, Terminal};
        let app = app.read().await;
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| crate::ui::draw(f, &app).unwrap()).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.width)
            .map(|x| buf[(x, 1)].symbol().chars().next().unwrap_or(' '))
            .collect()
    }

    fn pan89_readiness(
        causes: &[crate::readiness::TxMuteCause],
        clock: crate::readiness::ClockState,
        ptt_off_unconfirmed: bool,
    ) -> TuiMessage {
        TuiMessage::StationReadiness(crate::readiness::StationReadiness {
            tx_mute_causes: causes.to_vec(),
            ptt_off_unconfirmed,
            clock,
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn pan302_live_self_parity_updates_display_and_placement_parity() {
        use pancetta_config::TxSelfParity;
        use pancetta_core::slot::SlotParity;
        let (mut runner, _cmd_rx, app) = make_runner().await;
        for (saved, expected) in [
            (TxSelfParity::Even, Some(SlotParity::Even)),
            (TxSelfParity::Odd, Some(SlotParity::Odd)),
            (TxSelfParity::Auto, None),
        ] {
            runner
                .handle_message(TuiMessage::TxSelfParityUpdate(saved))
                .await
                .unwrap();
            assert_eq!(app.read().await.resolve_tx_parity(), expected);
        }
        // An active contact's parity still wins over the new preference.
        {
            let mut app = app.write().await;
            let mut contact = banner("W1AW", "pan302");
            contact.tx_parity = Some(SlotParity::Even);
            app.active_qsos.push(contact);
        }
        runner
            .handle_message(TuiMessage::TxSelfParityUpdate(TxSelfParity::Odd))
            .await
            .unwrap();
        assert_eq!(app.read().await.resolve_tx_parity(), Some(SlotParity::Even));
        app.write().await.active_qsos.clear();
        assert_eq!(app.read().await.resolve_tx_parity(), Some(SlotParity::Odd));
    }

    #[tokio::test]
    async fn station_readiness_message_sets_app_field() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        assert!(app.read().await.station_readiness.is_none());
        r.handle_message(pan89_readiness(
            &[crate::readiness::TxMuteCause::RigDisconnected],
            crate::readiness::ClockState::InSpec,
            false,
        ))
        .await
        .unwrap();
        let app = app.read().await;
        let readiness = app.station_readiness.as_ref().expect("snapshot stored");
        assert_eq!(
            readiness.tx_mute_causes,
            vec![crate::readiness::TxMuteCause::RigDisconnected]
        );
    }

    #[tokio::test]
    async fn bang_acknowledges_visible_warnings_at_main_view() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(pan89_readiness(
            &[],
            crate::readiness::ClockState::Unreachable,
            false,
        ))
        .await
        .unwrap();
        r.handle_key_event(key_shift('!')).await.unwrap();
        let app = app.read().await;
        assert_eq!(
            app.status_message(),
            "Acknowledged 1 warning(s) — Shift+S lists them"
        );
        assert!(app
            .acknowledged_readiness
            .contains(&crate::readiness::ReadinessKey::ClockUnverified));
    }

    #[tokio::test]
    async fn bang_with_only_blockers_reports_nothing_to_acknowledge() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(pan89_readiness(
            &[crate::readiness::TxMuteCause::RigDisconnected],
            crate::readiness::ClockState::InSpec,
            true,
        ))
        .await
        .unwrap();
        r.handle_key_event(key('!')).await.unwrap();
        let app = app.read().await;
        assert_eq!(
            app.status_message(),
            "Nothing to acknowledge — red items clear when resolved"
        );
        assert!(app.acknowledged_readiness.is_empty());
    }

    #[tokio::test]
    async fn bang_is_inert_while_help_overlay_is_open() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(pan89_readiness(
            &[],
            crate::readiness::ClockState::Unreachable,
            false,
        ))
        .await
        .unwrap();
        app.write().await.help_visible = true;
        r.handle_key_event(key_shift('!')).await.unwrap();
        let app = app.read().await;
        assert!(app.acknowledged_readiness.is_empty());
        assert!(!app.status_message().contains("cknowledge"));
    }

    /// Gherkin Scenario 1: a durable blocker survives incoming decode
    /// traffic until it is resolved (warnings: or acknowledged).
    #[tokio::test]
    async fn pan89_scenario1_blocker_survives_decode_burst_until_resolved() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(pan89_readiness(
            &[crate::readiness::TxMuteCause::RigDisconnected],
            crate::readiness::ClockState::Unreachable,
            false,
        ))
        .await
        .unwrap();
        pan89_decode_burst(&mut r, 50).await;
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("RIG CAT LINK LOST"), "row 1: {row}");
        assert!(row.contains("CLOCK UNVERIFIED"), "row 1: {row}");

        r.handle_key_event(key_shift('!')).await.unwrap();
        pan89_decode_burst(&mut r, 10).await;
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("RIG CAT LINK LOST"), "row 1: {row}");
        assert!(!row.contains("CLOCK UNVERIFIED"), "row 1: {row}");
        assert!(row.contains("1 ack'd"), "row 1: {row}");

        r.handle_message(pan89_readiness(
            &[],
            crate::readiness::ClockState::InSpec,
            false,
        ))
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("✓ TX READY"), "row 1: {row}");
        assert!(!row.contains("RIG CAT LINK LOST"), "row 1: {row}");
    }

    /// Gherkin Scenario 2: a failed PTT-off is a standing warning `!` can't
    /// hide, and it clears only when the coordinator reports PTT confirmed off.
    #[tokio::test]
    async fn pan89_scenario2_ptt_warning_persists_until_cleared() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(pan89_readiness(
            &[crate::readiness::TxMuteCause::RigRestarting],
            crate::readiness::ClockState::InSpec,
            true,
        ))
        .await
        .unwrap();
        pan89_decode_burst(&mut r, 50).await;
        r.handle_key_event(key_shift('!')).await.unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(
            row.contains("PTT MAY STILL BE KEYED — check radio"),
            "row 1: {row}"
        );
        assert!(row.contains("TX HELD"), "row 1: {row}");

        r.handle_message(TuiMessage::StationReadiness(
            crate::readiness::StationReadiness {
                ptt_off_unconfirmed: false,
                ..Default::default()
            },
        ))
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(!row.contains("PTT MAY STILL BE KEYED"), "row 1: {row}");
    }

    /// PAN-104: the audit-health warning is a degraded strip warning that
    /// decodes and status updates cannot erase; `!` hides it for its
    /// episode, recovery clears it, and a new failure shows it again.
    #[tokio::test]
    async fn pan104_audit_warning_survives_decodes_and_recurs_after_recovery() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let audit_down = || {
            TuiMessage::StationReadiness(crate::readiness::StationReadiness {
                degraded: Some("Remote audit unavailable; events may be missing".to_string()),
                ..Default::default()
            })
        };
        let warning = "⚠ DEGRADED: Remote audit unavailable; events may be missing";
        r.handle_message(audit_down()).await.unwrap();
        pan89_decode_burst(&mut r, 50).await;
        r.handle_message(TuiMessage::StatusUpdate {
            component: "QSO".to_string(),
            status: "Calling K1ABC".to_string(),

            level: pancetta_core::DiagnosticLevel::Info,
        })
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("✓ TX READY"), "row 1: {row}");
        assert!(row.contains(warning), "row 1: {row}");

        r.handle_key_event(key_shift('!')).await.unwrap();
        r.handle_message(audit_down()).await.unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(!row.contains("Remote audit unavailable"), "row 1: {row}");
        assert!(row.contains("1 ack'd"), "row 1: {row}");

        // Recovery clears it; a later failure is a new episode.
        r.handle_message(TuiMessage::StationReadiness(Default::default()))
            .await
            .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(!row.contains("ack'd"), "row 1: {row}");
        r.handle_message(audit_down()).await.unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(row.contains(warning), "row 1: {row}");
    }

    /// PAN-93: a cqdx.io needed list that has not loaded is a strip warning
    /// decodes and status updates cannot erase, and the snapshot after the
    /// list loads removes it.
    #[tokio::test]
    async fn pan93_cqdx_warning_survives_decodes_and_clears_on_recovery() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::StationReadiness(
            crate::readiness::StationReadiness {
                cqdx_dxcc_needs: crate::readiness::NeedListHealth::Unavailable {
                    error: "HTTP request failed".to_string(),
                    retrying: true,
                },
                ..Default::default()
            },
        ))
        .await
        .unwrap();
        pan89_decode_burst(&mut r, 50).await;
        r.handle_message(TuiMessage::StatusUpdate {
            component: "QSO".to_string(),
            status: "Calling K1ABC".to_string(),

            level: pancetta_core::DiagnosticLevel::Info,
        })
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("✓ TX READY"), "row 1: {row}");
        assert!(row.contains("⚠ CQDX NEEDS UNKNOWN"), "row 1: {row}");

        // The list loads: the next snapshot carries NoWarning.
        r.handle_message(TuiMessage::StationReadiness(
            crate::readiness::StationReadiness {
                cqdx_dxcc_needs: crate::readiness::NeedListHealth::NoWarning,
                cqdx_grid_needs: crate::readiness::NeedListHealth::NoWarning,
                ..Default::default()
            },
        ))
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("✓ TX READY"), "row 1: {row}");
        assert!(!row.contains("CQDX"), "row 1: {row}");
    }

    #[tokio::test]
    async fn recovered_error_clears_its_alert_without_ack() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::Error {
            component: "Audio".to_string(),
            message: "Audio processing error: Stream error".to_string(),
            code: Some(1),
        })
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("Audio processing error"), "row 1: {row}");

        r.handle_message(TuiMessage::ErrorResolved {
            component: "Audio".to_string(),
            code: 1,
        })
        .await
        .unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(!row.contains("Audio processing error"), "row 1: {row}");
        assert!(!row.contains("ack"), "row 1: {row}");
    }

    #[tokio::test]
    async fn pan89_error_alert_survives_decode_burst_until_acknowledged() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::Error {
            component: "Hamlib".to_string(),
            message: "Rig connect failed (connection refused)".to_string(),
            code: None,
        })
        .await
        .unwrap();
        pan89_decode_burst(&mut r, 50).await;
        let row = pan89_strip_row(&app).await;
        assert!(row.contains("Rig connect failed"), "row 1: {row}");
        assert!(row.contains("! ack"), "row 1: {row}");

        r.handle_key_event(key_shift('!')).await.unwrap();
        let row = pan89_strip_row(&app).await;
        assert!(!row.contains("Rig connect failed"), "row 1: {row}");
        assert!(row.contains("1 ack'd"), "row 1: {row}");
    }

    /// crossterm reports Ctrl+<letter> as the SAME `KeyCode::Char(<letter>)`
    /// as a bare press, with the modifier carried separately in
    /// `key.modifiers` — used by the PAN-21 round-2 modifier-guard
    /// regression tests below.
    fn key_ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// Same as `key_ctrl` but for Alt+<letter>.
    fn key_alt(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    fn cq_dx_station() -> crate::app::DxStation {
        crate::app::DxStation {
            call_sign: "VK9XX".to_string(),
            grid_square: Some("QH30".to_string()),
            grid_origin: None,
            frequency: 14.074,
            band: None,
            mode: "FT8".to_string(),
            last_seen: UtcTimestamp::now(),
            snr: -10,
            distance: None,
            bearing: None,
            worked_before: false,
            needed: true,
            atno: false,
            band_needed: false,
            priority_score: 800,
            local_rank: None,
            network_rank: None,
            source: crate::app::SpotSource::Local,
            entity_name: None,
            offline_entity: pancetta_core::dxcc::entity_for_callsign("VK9XX"),
            rarity_tier: None,
            reporter_count: None,
            is_notable: false,
            notable_type: None,
            confidence: None,
            best_snr_network: None,
            last_seen_network: None,
            audio_offset_hz: Some(750),
            slot_parity: Some(pancetta_core::slot::SlotParity::Even),
            spot_rf_hz: None,
            watchlisted: false,
            pinned: false,
        }
    }

    #[tokio::test]
    async fn ctrl_c_at_main_view_does_not_start_cq() {
        let (mut r, cmd_rx, app) = make_runner().await;
        let status_before = {
            let a = app.read().await;
            assert_eq!(a.active_view, crate::view::ActiveView::Operate);
            assert!(!a.quit_confirm_visible);
            assert!(!a.help_visible);
            assert!(!a.compose_mode);
            a.status_message().clone()
        };
        for modified_key in [key_ctrl('c'), key_alt('c')] {
            r.handle_key_event(modified_key).await.unwrap();
            assert!(
                cmd_rx.try_recv().is_err(),
                "{modified_key:?} must not start CQ"
            );
            assert_eq!(app.read().await.status_message(), status_before);
        }
        r.handle_key_event(key('c')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::StartCq { .. })));
    }

    #[tokio::test]
    async fn ctrl_or_alt_chords_do_not_reach_tx_arms() {
        use crate::app::ActivePanel;
        use pancetta_core::TxPolicy;

        for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            for (letter, panel) in [
                ('p', ActivePanel::BandActivity),
                ('a', ActivePanel::BandActivity),
                ('g', ActivePanel::BandActivity),
                ('r', ActivePanel::QsoStatus),
                ('r', ActivePanel::BandActivity),
                ('u', ActivePanel::QsoStatus),
                ('T', ActivePanel::BandActivity),
                ('X', ActivePanel::BandActivity),
                ('H', ActivePanel::DxHunter),
                (' ', ActivePanel::DxHunter),
            ] {
                let modifiers = if letter.is_uppercase() {
                    modifier | KeyModifiers::SHIFT
                } else {
                    modifier
                };
                let modified_key = KeyEvent::new(KeyCode::Char(letter), modifiers);
                let (mut r, cmd_rx, app) = make_runner().await;
                let status_before = {
                    let mut a = app.write().await;
                    a.active_panel = panel;
                    a.tx_policy = TxPolicy::Full;
                    a.fox_mode = false;
                    a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
                    if panel == ActivePanel::DxHunter {
                        let station = cq_dx_station();
                        a.dx_stations.insert(station.call_sign.clone(), station);
                        a.clamp_dx_hunter_selection();
                        assert_eq!(a.focused_callsign().as_deref(), Some("VK9XX"));
                    }
                    a.status_message().clone()
                };
                r.handle_key_event(modified_key).await.unwrap();
                assert!(
                    cmd_rx.try_recv().is_err(),
                    "{modified_key:?} on {panel:?} must not send a command"
                );
                let a = app.read().await;
                assert_eq!(
                    a.status_message(),
                    status_before,
                    "{modified_key:?} on {panel:?}"
                );
                assert_eq!(a.tx_policy, TxPolicy::Full, "{modified_key:?}");
                assert!(!a.fox_mode, "{modified_key:?}");
            }
        }
    }

    /// PAN-112: in Auto TX-frequency mode with an active QSO, `u`
    /// (`NudgeTxOffset`) makes the coordinator re-key the current frame, so
    /// Ctrl+U / Alt+U (readline kill-line muscle memory) must be no-ops.
    #[tokio::test]
    async fn ctrl_or_alt_u_does_not_nudge_tx_offset() {
        let (mut r, cmd_rx, app) = make_runner().await;
        let status_before = {
            let mut a = app.write().await;
            a.tx_freq_mode = pancetta_core::TxFreqMode::Auto;
            a.active_panel = crate::app::ActivePanel::QsoStatus;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.status_message().clone()
        };
        for modified_key in [key_ctrl('u'), key_alt('u')] {
            r.handle_key_event(modified_key).await.unwrap();
            assert!(
                cmd_rx.try_recv().is_err(),
                "{modified_key:?} must not nudge (and re-key) the TX offset"
            );
            let a = app.read().await;
            assert_eq!(a.status_message(), status_before, "{modified_key:?}");
            assert_eq!(a.tx_freq_mode, pancetta_core::TxFreqMode::Auto);
        }
        r.handle_key_event(key('u')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::NudgeTxOffset)));
    }

    #[tokio::test]
    async fn ctrl_or_alt_enter_on_callers_does_not_reply() {
        let (mut r, cmd_rx, app) = make_runner().await;
        let status_before = {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::Callers;
            a.decoded_messages
                .push_back(crate::app::DecodedMessageView {
                    timestamp: UtcTimestamp::now(),
                    frequency: 14_074_000.0,
                    mode: "FT8".to_string(),
                    snr: -8,
                    delta_time: 0.0,
                    delta_freq: 1234.0,
                    call_sign: Some("G8KHF".to_string()),
                    grid_square: Some("IO91".to_string()),
                    message: "K5ARH G8KHF IO91".to_string(),
                    distance: None,
                    bearing: None,
                    slot_parity: Some(pancetta_core::slot::SlotParity::Even),
                    is_directed_at_us: true,
                    worked_before: false,
                    needed: false,
                    atno: false,
                    band_needed: false,
                    priority_score: None,
                    priority_factors: None,
                    is_own_tx: false,
                    external: false,
                });
            a.callers_scroll = 0;
            assert!(a.get_selected_station().is_some());
            a.status_message().clone()
        };
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let modified_key = KeyEvent::new(KeyCode::Enter, modifier);
            r.handle_key_event(modified_key).await.unwrap();
            assert!(
                cmd_rx.try_recv().is_err(),
                "{modified_key:?} on Callers must not reply"
            );
            assert_eq!(app.read().await.status_message(), status_before);
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::RespondToCaller { .. })
        ));
    }

    fn pan353_scan_narrow(app: &App) {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        term.draw(|f| crate::ui::draw(f, app).unwrap()).unwrap();
        crate::presentation::assert_readable_buffer(term.backend().buffer());
    }

    fn pan353_buffer_text(buf: &ratatui::buffer::Buffer) -> String {
        crate::presentation::assert_readable_buffer(buf);
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn pan353_rendered_text_actions() {
        use crate::app::ActivePanel;
        use pancetta_core::ResponseStep::*;
        let (mut runner, _rx, app) = make_runner().await;
        for event in [key('v'), key_shift('V')] {
            app.write().await.active_view = crate::ActiveView::Operate;
            for _ in 0..4 {
                runner.handle_key_event(event).await.unwrap();
                let a = app.read().await;
                pan353_scan_narrow(&a);
                let expected = match a.active_view {
                    crate::ActiveView::Operate => "Operate view",
                    crate::ActiveView::Hunt => "Hunt view",
                    crate::ActiveView::Run => "Run view",
                    crate::ActiveView::Monitor => "Monitor view",
                };
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
                term.draw(|f| crate::ui::draw(f, &a).unwrap()).unwrap();
                assert!(pan353_buffer_text(term.backend().buffer()).contains(expected));
            }
        }
        {
            let mut a = app.write().await;
            a.active_panel = ActivePanel::Callers;
            a.decoded_messages
                .push_back(crate::app::DecodedMessageView {
                    timestamp: UtcTimestamp::now(),
                    frequency: 14_074_000.0,
                    mode: "FT8".into(),
                    snr: -7,
                    delta_time: 0.0,
                    delta_freq: 1234.0,
                    call_sign: Some("N2ABC".into()),
                    grid_square: Some("FN42".into()),
                    message: "N0CALL N2ABC -07".into(),
                    distance: None,
                    bearing: None,
                    slot_parity: Some(pancetta_core::slot::SlotParity::Even),
                    is_directed_at_us: true,
                    worked_before: false,
                    needed: false,
                    atno: false,
                    band_needed: false,
                    priority_score: None,
                    priority_factors: None,
                    is_own_tx: false,
                    external: false,
                });
        }
        for event in [
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        ] {
            for _ in 0..5 {
                runner.handle_key_event(event).await.unwrap();
                let a = app.read().await;
                pan353_scan_narrow(&a);
                let expected = match a.current_caller_reply_step() {
                    Grid => "grid",
                    Report => "signal report",
                    ReportAck => "acknowledged report",
                    Rr73 => "RR73",
                    SeventyThree => "73",
                };
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
                term.draw(|f| crate::ui::draw(f, &a).unwrap()).unwrap();
                assert!(pan353_buffer_text(term.backend().buffer())
                    .contains(&format!("Reply step: {expected}")));
                drop(a);
                runner
                    .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                    .await
                    .unwrap();
                let a = app.read().await;
                pan353_scan_narrow(&a);
                term.draw(|f| crate::ui::draw(f, &a).unwrap()).unwrap();
                assert!(pan353_buffer_text(term.backend().buffer())
                    .contains(&format!("Replying to N2ABC ({expected})")));
            }
        }
        app.write().await.decoded_messages.clear();
        runner
            .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        pan353_scan_narrow(&a);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| crate::ui::draw(f, &a).unwrap()).unwrap();
        assert!(pan353_buffer_text(term.backend().buffer()).contains("No caller selected"));
    }

    #[test]
    fn pan353_rendered_text_rig_and_bookmarks() {
        use pancetta_config::rig::{PttMethod::*, RigBookmark};
        let mut state = crate::app::RigSelectionState::new();
        state.model = "FTdx10".into();
        state.available_ports = vec!["/dev/ttyUSB0".into()];
        for (method, label) in [
            (None, "none"),
            (Cat, "CAT"),
            (Serial, "serial"),
            (Parallel, "parallel"),
            (Usb, "USB"),
            (SoundCard, "sound card"),
            (Vox, "VOX"),
            (Network, "network"),
            (SerialRts, "serial RTS"),
            (SerialDtr, "serial DTR"),
            (Cm108, "CM108"),
        ] {
            state.selected_ptt_idx = usize::MAX;
            state.live_ptt_method = method.clone();
            state.bookmarks = vec![RigBookmark {
                name: "Home".into(),
                model: "FTdx10".into(),
                port: "/rig".into(),
                baud_rate: 38400,
                ptt_method: method,
            }];
            for (w, h) in [(120, 40), (80, 24)] {
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
                term.draw(|f| {
                    TuiRunner::render_rig_selection_modal(f, f.area(), &state, &Theme::DARK)
                })
                .unwrap();
                assert!(
                    pan353_buffer_text(term.backend().buffer()).contains(&format!("PTT: {label}"))
                );
                term.draw(|f| {
                    TuiRunner::render_bookmark_overlay(f, f.area(), &state, &Theme::DARK)
                })
                .unwrap();
                assert!(pan353_buffer_text(term.backend().buffer())
                    .contains(&format!("38400, {label}")));
            }
        }
        state.bookmarks.clear();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| TuiRunner::render_bookmark_overlay(f, f.area(), &state, &Theme::DARK))
            .unwrap();
        assert!(pan353_buffer_text(term.backend().buffer()).contains("no saved bookmarks"));
    }

    #[tokio::test]
    async fn key_c_emits_start_cq() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('c')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::StartCq { .. })));
    }

    /// `v` cycles the active view forward, locally — no coordinator command
    /// is sent (Task 4: the view ring only starts driving different layouts
    /// in later tasks).
    #[tokio::test]
    async fn key_v_cycles_view_forward() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Force a known starting point regardless of whatever
        // make_runner()'s throwaway state file happened to contain
        // (it's a per-test path — see TEST_STATE_PATH_COUNTER — so this is
        // just belt-and-suspenders, not working around cross-test state).
        app.write().await.active_view = crate::view::ActiveView::Operate;
        r.handle_key_event(key('v')).await.unwrap();
        assert_eq!(app.read().await.active_view, crate::view::ActiveView::Hunt);
        assert_eq!(app.read().await.status_message(), "Hunt view");
        assert!(
            cmd_rx.try_recv().is_err(),
            "view cycling is local-only, no coordinator command should be sent"
        );
    }

    /// Shift+V (`V`) cycles the active view backward.
    #[tokio::test]
    async fn key_shift_v_cycles_view_backward() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.active_view = crate::view::ActiveView::Operate;
        r.handle_key_event(key_shift('V')).await.unwrap();
        assert_eq!(
            app.read().await.active_view,
            crate::view::ActiveView::Monitor
        );
    }

    /// `z` toggles panel zoom, local-only (no coordinator command).
    #[tokio::test]
    async fn key_z_toggles_zoom() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.zoomed = false;
        r.handle_key_event(key('z')).await.unwrap();
        assert!(app.read().await.zoomed);
        r.handle_key_event(key('z')).await.unwrap();
        assert!(!app.read().await.zoomed);
        assert!(
            cmd_rx.try_recv().is_err(),
            "zoom is local-only, no coordinator command should be sent"
        );
    }

    /// Esc clears an active zoom (and does not fall through to any other
    /// Esc behavior once zoom is cleared).
    #[tokio::test]
    async fn key_esc_clears_zoom() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.zoomed = true;
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.read().await.zoomed);
    }

    /// Tab clears an active zoom before switching panels.
    #[tokio::test]
    async fn key_tab_clears_zoom() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.zoomed = true;
        r.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.read().await.zoomed);
    }

    #[tokio::test]
    async fn key_s_emits_stop_cq() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('s')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::StopCq)));
    }

    #[tokio::test]
    async fn key_h_emits_stop_tx() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('h')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::StopTx)));
    }

    #[tokio::test]
    async fn key_p_emits_toggle_ptt() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('p')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::TogglePtt)));
    }

    #[tokio::test]
    async fn key_uppercase_t_emits_toggle_tune() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key_shift('T')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::ToggleTune)));
    }

    #[tokio::test]
    async fn key_lowercase_t_does_not_emit_toggle_tune() {
        // Lowercase t is FindClearOffset, distinct from Shift+T (ToggleTune):
        // it must never fire a tone-tune transmission.
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('t')).await.unwrap();
        assert!(!matches!(cmd_rx.try_recv(), Ok(TuiCommand::ToggleTune)));
    }

    /// FQ-F8: lowercase `t` (FindClearOffset) must not be a no-op — it
    /// commits the picked offset via the existing `SetTxOffset` command
    /// (the same path the `o` modal and TxPlacement-panel Enter use), not
    /// just move a local-only cursor with no bus effect. With no placement
    /// snapshot and an empty band (the `make_runner()` default fixture),
    /// the local heuristic fallback picks the center of the range.
    #[tokio::test]
    async fn key_lowercase_t_commits_a_real_offset_via_set_tx_offset() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('t')).await.unwrap();
        match cmd_rx.try_recv() {
            Ok(TuiCommand::SetTxOffset {
                offset_hz: Some(hz),
            }) => {
                assert!(
                    (200..=2800).contains(&hz),
                    "expected a real in-range offset, got {hz}"
                );
            }
            other => panic!("expected SetTxOffset(Some(_)), got {other:?}"),
        }
        let a = app.read().await;
        assert!(
            a.tx_offset_hold_hz.is_some(),
            "FindClearOffset must set the operator's held TX offset"
        );
        assert_eq!(a.tx_freq_mode, pancetta_core::TxFreqMode::Hold);
    }

    #[tokio::test]
    async fn key_q_opens_modal_does_not_quit() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('q')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err(), "must not send Quit yet");
        assert!(
            app.read().await.quit_confirm_visible,
            "modal must be visible"
        );
    }

    #[tokio::test]
    async fn key_y_in_modal_confirms_quit() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.quit_confirm_visible = true;
        r.handle_key_event(key('y')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::Quit)));
    }

    #[tokio::test]
    async fn key_n_in_modal_dismisses() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.quit_confirm_visible = true;
        r.handle_key_event(key('n')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err(), "must not Quit");
        assert!(!app.read().await.quit_confirm_visible);
    }

    #[tokio::test]
    async fn key_esc_in_modal_dismisses() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.quit_confirm_visible = true;
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(cmd_rx.try_recv().is_err());
        assert!(!app.read().await.quit_confirm_visible);
    }

    #[tokio::test]
    async fn key_q_in_modal_dismisses() {
        // Pressing q again while modal is up should dismiss.
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.quit_confirm_visible = true;
        r.handle_key_event(key('q')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err());
        assert!(!app.read().await.quit_confirm_visible);
    }

    #[tokio::test]
    async fn key_enter_in_modal_confirms() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.quit_confirm_visible = true;
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::Quit)));
    }

    #[tokio::test]
    async fn key_d_lowercase_opens_device_picker() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('d')).await.unwrap();
        assert!(app.read().await.device_selection.visible);
    }

    #[tokio::test]
    async fn key_d_uppercase_no_longer_opens_device_picker() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_key_event(key_shift('D')).await.unwrap();
        assert!(!app.read().await.device_selection.visible);
    }

    /// Regression: the device-selection modal must not underflow its
    /// dimension math at a tiny/zero terminal area. Pre-fix, the
    /// `area.height - 2` subtraction underflowed → debug panic / release
    /// SIGBUS ("bus error" on launch over a remote session reporting 0×0).
    /// Render at a range of degenerate sizes and assert no panic.
    #[test]
    fn device_modal_renders_without_underflow_at_tiny_sizes() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut state = DeviceSelectionState::new();
        state.input_devices = vec![("USB CODEC".into(), true), ("Jump Audio".into(), false)];
        state.output_devices = vec![("USB CODEC".into(), true)];
        state.visible = true;

        for (w, h) in [(1u16, 1u16), (0, 0), (3, 1), (10, 2), (40, 3), (80, 24)] {
            let backend = TestBackend::new(w.max(1), h.max(1));
            let mut terminal = Terminal::new(backend).unwrap();
            // Must not panic (subtract-with-overflow) at any size.
            terminal
                .draw(|f| {
                    TuiRunner::render_device_selection_modal(f, f.area(), &state, &Theme::DARK);
                })
                .unwrap();
        }
    }

    /// PAN-66 round-1 review: a wrapped FIELD line (not just the footer)
    /// must not consume the footer's reserved space. A long edited port
    /// path (e.g. `/dev/serial/by-id/...`) forces the Port field to wrap at
    /// the modal's clamped inner width — the full footer, including its
    /// last word, must still render unclipped.
    #[test]
    fn rig_modal_footer_survives_a_wrapped_field_value() {
        use crate::app::RigSelectionState;
        use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

        let long_port = "/dev/serial/by-id/usb-Yaesu_Corporation_FTdx10_00000000-if00-port0";
        let mut state = RigSelectionState::new();
        state.visible = true;
        state.available_ports = vec![long_port.to_string()];
        state.selected_port_idx = 0;
        state.model = "FTdx10".to_string();

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                TuiRunner::render_rig_selection_modal(f, f.area(), &state, &Theme::DARK);
            })
            .unwrap();

        let buf: Buffer = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                    .collect::<String>()
            })
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("Esc: cancel")),
            "footer's last word must render unclipped even with a wrapped field \
             above it; rendered rows:\n{}",
            rows.join("\n")
        );
    }

    /// PAN-66 round-3 review: sizing the modal from a column-count
    /// approximation of wrapping (aggregate display width / line width)
    /// undercounts when double-width graphemes don't divide the line width
    /// evenly — ratatui packs whole graphemes per row rather than splitting
    /// one across a row boundary, so a run of 9 double-width (CJK) glyphs
    /// at a 9-column inner width needs 3 rows (4 glyphs + 4 glyphs + 1
    /// glyph), not the 2 a naive `18 / 9` would compute. Reserving too few
    /// rows clips the footer again. Uses a narrow terminal (11 cols; below
    /// the modal's 40-col clamp floor so `modal_width == area.width`) to
    /// force `inner_width == 9`, matching the review comment's example.
    #[test]
    fn rig_modal_footer_survives_ungainly_wide_grapheme_packing() {
        use crate::app::RigSelectionState;
        use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

        let mut state = RigSelectionState::new();
        state.visible = true;
        state.model = "模".repeat(9);

        let backend = TestBackend::new(11, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                TuiRunner::render_rig_selection_modal(f, f.area(), &state, &Theme::DARK);
            })
            .unwrap();

        let buf: Buffer = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                    .collect::<String>()
            })
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("cancel")),
            "footer must render unclipped even when a field's double-width \
             graphemes don't divide the inner width evenly; rendered rows:\n{}",
            rows.join("\n")
        );
    }

    /// Task 20f: confirm-on-`x`. A single press must NOT clear (it only
    /// arms); a second press within the 3s window does.
    #[tokio::test]
    async fn key_x_first_press_arms_second_press_within_window_clears() {
        let (mut r, cmd_rx, app) = make_runner().await;

        r.handle_key_event(key('x')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err(), "first press must not clear yet");
        assert!(app.read().await.clear_armed_at.is_some());
        assert_eq!(
            app.read().await.status_message(),
            "press x again within 3s to clear decodes"
        );

        r.handle_key_event(key('x')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::ClearMessages)));
        assert!(
            app.read().await.clear_armed_at.is_none(),
            "confirming press disarms"
        );
    }

    /// A press arriving AFTER the 3s window has expired must NOT clear —
    /// it re-arms instead, restarting the 2-press sequence. Simulated by
    /// stashing an artificially-past `Instant` (no real sleeping needed:
    /// `Instant` supports subtracting a `Duration`).
    #[tokio::test]
    async fn key_x_press_after_window_expired_rearms_instead_of_clearing() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.clear_armed_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(4));
        }

        r.handle_key_event(key('x')).await.unwrap();
        assert!(
            cmd_rx.try_recv().is_err(),
            "expired arm must not clear on this press"
        );
        assert!(
            app.read().await.clear_armed_at.is_some(),
            "must re-arm rather than staying disarmed"
        );

        // The re-arm starts a fresh window: a follow-up press now clears.
        r.handle_key_event(key('x')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::ClearMessages)));
    }

    #[tokio::test]
    async fn key_f4_no_longer_does_anything() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn key_ctrl_q_no_longer_quits() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        assert!(cmd_rx.try_recv().is_err(), "Ctrl-Q must no longer quit");
    }

    #[tokio::test]
    async fn key_esc_does_not_quit_when_no_modal() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn key_equals_emits_band_up() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('=')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::SetFrequency { .. })
        ));
    }

    #[tokio::test]
    async fn key_plus_no_longer_changes_band() {
        // Spec drops `+` so we don't require Shift.
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('+')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err());
    }

    // === hb-161: Q STOP key emergency operator override ===

    /// Shift+Q emits OperatorEmergencyStop AND flips the
    /// `stopped_by_operator` banner flag immediately so the operator
    /// sees the keypress register without waiting for the coordinator
    /// round trip.
    #[tokio::test]
    async fn key_shift_q_emits_emergency_stop_and_sets_banner() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key_shift('Q')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::OperatorEmergencyStop)),
            "Shift+Q must emit OperatorEmergencyStop"
        );
        assert!(
            app.read().await.stopped_by_operator,
            "Shift+Q must flip the banner state"
        );
    }

    /// Lowercase q must NOT emit OperatorEmergencyStop — it's reserved
    /// for the quit-confirm modal. Regression guard against accidentally
    /// re-binding lowercase q while shipping the safety driver.
    #[tokio::test]
    async fn key_lowercase_q_does_not_emit_emergency_stop() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('q')).await.unwrap();
        // The quit-confirm modal should be visible, NOT the operator-stop banner.
        assert!(
            app.read().await.quit_confirm_visible,
            "lowercase q must open quit-confirm modal"
        );
        assert!(
            !app.read().await.stopped_by_operator,
            "lowercase q must not flip the operator-stop banner"
        );
        let cmd = cmd_rx.try_recv();
        assert!(
            !matches!(cmd, Ok(TuiCommand::OperatorEmergencyStop)),
            "lowercase q must not emit OperatorEmergencyStop (got {:?})",
            cmd
        );
    }

    /// PAN-113: every modal/overlay block in `handle_key_event` ends in
    /// `_ => {}` + `return Ok(true)`, so Shift+Q used to die inside all of
    /// them. One case per early-return block, including the frequency and
    /// offset modals the ticket didn't list. The stop leaves dialog state
    /// alone, so each case also checks its overlay is still open.
    #[tokio::test]
    async fn shift_q_emergency_stops_through_every_overlay() {
        type Open = fn(&mut crate::app::App);
        type IsOpen = fn(&crate::app::App) -> bool;
        let cases: [(&str, Open, IsOpen); 16] = [
            (
                "watchlist",
                |a| a.watchlist_modal.visible = true,
                |a| a.watchlist_modal.visible,
            ),
            (
                "out-of-band ack",
                |a| a.out_of_band_ack_visible = true,
                |a| a.out_of_band_ack_visible,
            ),
            (
                "quit confirm",
                |a| a.quit_confirm_visible = true,
                |a| a.quit_confirm_visible,
            ),
            ("help", |a| a.help_visible = true, |a| a.help_visible),
            (
                "device selection",
                |a| a.device_selection.visible = true,
                |a| a.device_selection.visible,
            ),
            (
                "rig selection",
                |a| a.rig_selection.visible = true,
                |a| a.rig_selection.visible,
            ),
            (
                "rig bookmark name",
                |a| {
                    a.rig_selection.visible = true;
                    a.rig_selection.naming_bookmark = true;
                },
                |a| a.rig_selection.naming_bookmark,
            ),
            (
                "rig bookmark list",
                |a| {
                    a.rig_selection.visible = true;
                    a.rig_selection.bookmark_overlay_visible = true;
                },
                |a| a.rig_selection.bookmark_overlay_visible,
            ),
            (
                "frequency modal",
                |a| a.freq_modal.visible = true,
                |a| a.freq_modal.visible,
            ),
            (
                "offset modal",
                |a| a.offset_modal.visible = true,
                |a| a.offset_modal.visible,
            ),
            ("composer", |a| a.compose_mode = true, |a| a.compose_mode),
            (
                "diagnostics",
                |a| a.show_diagnostics = true,
                |a| a.show_diagnostics,
            ),
            (
                "station health",
                |a| a.show_health = true,
                |a| a.show_health,
            ),
            (
                "recent QSOs",
                |a| a.show_recent_qsos = true,
                |a| a.show_recent_qsos,
            ),
            ("why", |a| a.show_why = true, |a| a.show_why),
            ("heard by", |a| a.show_heard_by = true, |a| a.show_heard_by),
        ];
        for (name, open, is_open) in cases {
            let (mut r, cmd_rx, app) = make_runner().await;
            open(&mut *app.write().await);
            r.handle_key_event(key_shift('Q')).await.unwrap();
            assert!(
                matches!(cmd_rx.try_recv(), Ok(TuiCommand::OperatorEmergencyStop)),
                "{name}: Shift+Q must emit OperatorEmergencyStop"
            );
            let a = app.read().await;
            assert!(
                a.stopped_by_operator,
                "{name}: Shift+Q must raise the stop banner"
            );
            assert_eq!(
                a.tx_policy,
                pancetta_core::TxPolicy::Disabled,
                "{name}: Shift+Q must show TX disabled"
            );
            assert!(is_open(&a), "{name}: the stop must leave the overlay open");
        }
    }

    /// PAN-113 scenario 1: Shift+Q with quit-confirm open stops the station
    /// and leaves the dialog up; lowercase `q` then cancels it as before.
    #[tokio::test]
    async fn shift_q_through_quit_confirm_then_q_still_cancels() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('q')).await.unwrap();
        assert!(app.read().await.quit_confirm_visible);

        r.handle_key_event(key_shift('Q')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::OperatorEmergencyStop)
        ));
        assert!(app.read().await.quit_confirm_visible);

        assert!(
            r.handle_key_event(key('q')).await.unwrap(),
            "q cancels the dialog, it does not quit"
        );
        let a = app.read().await;
        assert!(!a.quit_confirm_visible);
        assert!(
            a.stopped_by_operator,
            "cancelling the dialog keeps the stop banner"
        );
    }

    /// PAN-113: in the composer Shift+Q stops the station instead of typing
    /// `Q`. Lowercase `q` still types `Q` (`App::input_char` uppercases), so
    /// "CQ" stays typeable.
    #[tokio::test]
    async fn shift_q_in_composer_stops_without_typing() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.enter_compose_mode();
        r.handle_key_event(key('c')).await.unwrap();
        r.handle_key_event(key('q')).await.unwrap();
        assert_eq!(app.read().await.get_input_text(), "CQ");
        assert!(cmd_rx.try_recv().is_err(), "typing must not send anything");

        r.handle_key_event(key_shift('Q')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::OperatorEmergencyStop)
        ));
        let a = app.read().await;
        assert_eq!(
            a.get_input_text(),
            "CQ",
            "Shift+Q must not reach the TX buffer"
        );
        assert!(a.compose_mode, "the composer stays open with its text");
    }

    /// PAN-113: the rig picker's free-text fields lose capital Q the same
    /// way. Model lookup is case-insensitive (`hamlib_model_id` lowercases),
    /// so lowercase `q` still works there.
    #[tokio::test]
    async fn shift_q_in_rig_text_fields_stops_without_typing() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.rig_selection.visible = true;
            a.rig_selection.active_field = crate::app::RigField::Model;
            a.rig_selection.model = "FT".to_string();
        }
        r.handle_key_event(key_shift('Q')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::OperatorEmergencyStop)
        ));
        assert_eq!(app.read().await.rig_selection.model, "FT");

        app.write().await.rig_selection.naming_bookmark = true;
        r.handle_key_event(key_shift('Q')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::OperatorEmergencyStop)
        ));
        assert_eq!(app.read().await.rig_selection.bookmark_name_input, "");
    }

    /// PAN-113: extra modifiers never disarm the stop. Windows reports
    /// Ctrl+Shift+Q as `Char('Q')` + CONTROL|SHIFT (see PAN-112).
    #[tokio::test]
    async fn modified_shift_q_emergency_stops_through_overlay() {
        for mods in [
            KeyModifiers::SHIFT | KeyModifiers::CONTROL,
            KeyModifiers::SHIFT | KeyModifiers::ALT,
        ] {
            let (mut r, cmd_rx, app) = make_runner().await;
            app.write().await.help_visible = true;
            r.handle_key_event(KeyEvent::new(KeyCode::Char('Q'), mods))
                .await
                .unwrap();
            assert!(
                matches!(cmd_rx.try_recv(), Ok(TuiCommand::OperatorEmergencyStop)),
                "{mods:?}+Q must emit OperatorEmergencyStop"
            );
        }
    }

    /// Esc clears the operator-stop banner. The banner is informational,
    /// not modal, so other keys keep working even while it's visible —
    /// but Esc is the documented dismissal.
    #[tokio::test]
    async fn key_esc_clears_operator_stop_banner() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.stopped_by_operator = true;
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(
            !app.read().await.stopped_by_operator,
            "Esc must clear the banner"
        );
    }

    /// While the operator-stop banner is up, regular keys still work.
    /// The banner is a warning, not a modal — other interactions (e.g.
    /// switching panels) keep functioning so the operator can inspect
    /// the state of the system.
    #[tokio::test]
    async fn banner_visible_does_not_block_other_keys() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.stopped_by_operator = true;
        r.handle_key_event(key('c')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::StartCq { .. })),
            "c key must still emit StartCq even with banner visible"
        );
    }

    // === Batch 93: autonomous toggle + live status + TX indicator ===

    /// `a` must emit ToggleAutonomous to the coordinator — the local
    /// state flip alone is not enough (that was the pre-Batch-93 bug:
    /// the key only mutated TUI-local state and the runtime gate never
    /// moved, so Shift+Q could not be recovered from).
    #[tokio::test]
    async fn key_a_emits_toggle_autonomous() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('a')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::ToggleAutonomous)),
            "a key must emit ToggleAutonomous"
        );
    }

    /// Safety-recovery path (Shift+Q → a): pressing `a` while the
    /// operator-stop banner is up clears the banner AND emits the
    /// toggle so the coordinator re-opens the runtime gate.
    #[tokio::test]
    async fn key_a_clears_operator_stop_banner_and_emits_toggle() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Simulate the emergency stop having happened.
        app.write().await.stopped_by_operator = true;
        r.handle_key_event(key('a')).await.unwrap();
        assert!(
            !app.read().await.stopped_by_operator,
            "a must clear the operator-stop banner"
        );
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::ToggleAutonomous)),
            "a must emit ToggleAutonomous after an emergency stop"
        );
    }

    /// `u` must emit NudgeTxOffset with no local optimistic state — unlike
    /// `t`, the target (active QSO vs. CQ-hunting offset) isn't known
    /// client-side, so there's nothing for App to flip locally (PAN-72).
    #[tokio::test]
    async fn u_key_sends_nudge_tx_offset() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('u')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::NudgeTxOffset)),
            "u key must emit NudgeTxOffset"
        );
    }

    /// AutonomousStatusUpdate populates `app.autonomous_status` so the
    /// `[AUTO]` panel renders from live data instead of staying on the
    /// muted "Disabled" placeholder forever.
    #[tokio::test]
    async fn autonomous_status_update_populates_app_state() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        assert!(app.read().await.autonomous_status.is_none());
        let status = crate::app::AutonomousStatus {
            enabled: true,
            state: "Hunting".to_string(),
            slot_parity: Some("Even".to_string()),
            listen_counter: "2/5".to_string(),
            active_qsos: 1,
            max_qsos: 3,
            idle_cycles: 0,
            band_name: "20m".to_string(),
            tx_offset_hz: 1500.0,
        };
        r.handle_message(TuiMessage::AutonomousStatusUpdate(status))
            .await
            .unwrap();
        let app = app.read().await;
        let live = app.autonomous_status.as_ref().expect("status must be set");
        assert!(live.enabled);
        assert_eq!(live.state, "Hunting");
        assert_eq!(live.active_qsos, 1);
        assert_eq!(live.band_name, "20m");
    }

    /// Batch 94: ActiveQsosUpdate feeds BOTH the banner list and the
    /// QSO-detail panel; an empty follow-up snapshot clears both (this
    /// is how completed/failed QSOs leave the panel).
    #[tokio::test]
    async fn active_qsos_update_drives_detail_panel() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let banner = crate::app::ActiveQsoBanner {
            their_callsign: "JA1ABC".to_string(),
            state: "wait rpt".to_string(),
            started_at: UtcTimestamp::now(),
            frequency_hz: 1500.0,
            tx_parity: None,
            last_tx_text: Some("JA1ABC K5ARH EM10".to_string()),
            last_tx_at: Some(UtcTimestamp::now()),
            last_rx_text: Some("K5ARH JA1ABC -12".to_string()),
            last_rx_at: Some(UtcTimestamp::now()),
            snr_rx: Some(-12),
            report_sent: Some(-8),
            report_received: Some(-15),
            exchange_count: 2,
            qso_id: "33333333-3333-3333-3333-333333333333".to_string(),
            initiated_by: "Manual".to_string(),
            ladder_labels: vec!["Grid".to_string(), "Rpt".to_string()],
            ladder_ours: vec![true, false],
            ladder_index: 1,
            now_line: "waiting".to_string(),
            next_line: "their signal report".to_string(),
            call_count: 0,
            max_calls: 0,
            watchdog_deadline: None,
            dx_last_activity: None,
            hound: false,
            pending_freq_drift_hz: None,
            pending_freq_drift_since: None,
        };
        r.handle_message(TuiMessage::ActiveQsosUpdate {
            qsos: vec![banner],
            pending_calls: Vec::new(),
        })
        .await
        .unwrap();
        {
            let app = app.read().await;
            assert_eq!(app.active_qsos.len(), 1, "banner list populated");
            assert_eq!(app.qso_statuses.len(), 1, "detail panel populated");
            let q = &app.qso_statuses[0];
            assert_eq!(q.call_sign.as_deref(), Some("JA1ABC"));
            assert_eq!(q.state.as_deref(), Some("wait rpt"));
            assert_eq!(q.last_rx_text.as_deref(), Some("K5ARH JA1ABC -12"));
        }

        // Completed/failed QSOs vanish from the next snapshot → panel clears.
        r.handle_message(TuiMessage::ActiveQsosUpdate {
            qsos: Vec::new(),
            pending_calls: Vec::new(),
        })
        .await
        .unwrap();
        let app = app.read().await;
        assert!(app.active_qsos.is_empty());
        assert!(app.qso_statuses.is_empty());
    }

    /// TxStatus drives `app.is_transmitting` (the title-bar " TX "
    /// badge) — true lights it, false clears it.
    #[tokio::test]
    async fn tx_status_sets_and_clears_is_transmitting() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        assert!(!app.read().await.is_transmitting);
        r.handle_message(TuiMessage::TxStatus { active: true })
            .await
            .unwrap();
        assert!(app.read().await.is_transmitting, "TX badge must light");
        r.handle_message(TuiMessage::TxStatus { active: false })
            .await
            .unwrap();
        assert!(!app.read().await.is_transmitting, "TX badge must clear");
    }

    /// `g` emits CycleTxPolicy and optimistically advances the local banner
    /// state Full → RespondOnly.
    #[tokio::test]
    async fn key_g_cycles_tx_policy() {
        let (mut r, cmd_rx, app) = make_runner().await;
        assert_eq!(
            app.read().await.tx_policy,
            pancetta_core::TxPolicy::Full,
            "default policy is Full"
        );
        r.handle_key_event(key('g')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::CycleTxPolicy)),
            "g must emit CycleTxPolicy"
        );
        assert_eq!(
            app.read().await.tx_policy,
            pancetta_core::TxPolicy::RespondOnly,
            "local banner advances optimistically"
        );
    }

    #[tokio::test]
    async fn key_shift_l_emits_lookup_callsign() {
        let (mut runner, commands, app) = make_runner().await;
        focus_cluster_spot(&app, "DL1ABC", 14_074_000.0).await;
        runner.handle_key_event(key('L')).await.unwrap();
        assert!(
            matches!(commands.try_recv(), Ok(TuiCommand::LookupCallsign {callsign}) if callsign == "DL1ABC")
        );
        runner
            .handle_message(TuiMessage::QrzLookupUpdate {
                callsign: "dl1abc".into(),
                name: Some("Hans".into()),
                qth: Some("Amberg".into()),
                grid: Some("JO62jk".into()),
                country: Some("Germany".into()),
                state: None,
            })
            .await
            .unwrap();
        assert_eq!(
            app.read().await.qrz_stations["DL1ABC"].qth.as_deref(),
            Some("Amberg")
        );
    }

    #[tokio::test]
    async fn key_shift_l_without_focus_explains_selection() {
        let (mut runner, commands, app) = make_runner().await;
        runner.handle_key_event(key('L')).await.unwrap();
        assert!(commands.try_recv().is_err());
        assert_eq!(
            app.read().await.status_message(),
            "no station focused — Tab to a list, ↑/↓ to pick"
        );
    }

    /// Shift+M emits CycleOperatingMode with NO optimistic local flip — a
    /// mode switch can be refused (QSO active) and flip-then-rollback would
    /// flicker the title bar, so the TUI waits for the coordinator's
    /// ModeUpdate/StatusUpdate echo.
    #[tokio::test]
    async fn key_shift_m_emits_cycle_operating_mode() {
        let (mut r, cmd_rx, app) = make_runner().await;
        let mode_before = app.read().await.station_info.mode.clone();
        r.handle_key_event(key('M')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::CycleOperatingMode { .. })),
            "Shift+M must emit CycleOperatingMode"
        );
        assert_eq!(
            app.read().await.station_info.mode,
            mode_before,
            "no optimistic local flip — wait for the coordinator's ModeUpdate/StatusUpdate echo"
        );
    }

    /// `e` emits CycleDecodeEffort with NO optimistic local flip (decoder-
    /// speed-overhaul Task 15) — mirrors Shift+M: only the coordinator
    /// knows the resolved hardware tier `Auto` needs, so the TUI waits for
    /// the authoritative `DecodeEffortUpdate` echo. Unlike Shift+M this can
    /// never be refused, but the plumbing shape is identical.
    #[tokio::test]
    async fn key_e_emits_cycle_decode_effort() {
        let (mut r, cmd_rx, app) = make_runner().await;
        let effort_before = app.read().await.decode_effort.clone();
        r.handle_key_event(key('e')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::CycleDecodeEffort)),
            "e must emit CycleDecodeEffort"
        );
        assert_eq!(
            app.read().await.decode_effort,
            effort_before,
            "no optimistic local flip — wait for the coordinator's DecodeEffortUpdate echo"
        );
    }

    /// `DecodeEffortUpdate` (coordinator echo) is the ONLY thing that ever
    /// changes `app.decode_effort` — the authoritative preset + budget from
    /// the coordinator's `cycle_decode_effort`/startup seed.
    #[tokio::test]
    async fn decode_effort_update_sets_app_state() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::DecodeEffortUpdate {
            effort: "DEEP".to_string(),
            budget_ms: 1000,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read().await.decode_effort,
            "DEEP",
            "DecodeEffortUpdate must set app.decode_effort to the echoed preset"
        );
    }

    /// PAN-270: the coordinator's `TxFreqModeUpdate` startup seed sets the
    /// `FREQ` chip's backing field, so a session-restored Auto mode shows
    /// from frame 1 and never disagrees with the shared atomic.
    #[tokio::test]
    async fn tx_freq_mode_update_sets_app_state() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::TxFreqModeUpdate {
            mode: pancetta_core::TxFreqMode::Auto,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read().await.tx_freq_mode,
            pancetta_core::TxFreqMode::Auto,
            "TxFreqModeUpdate must set app.tx_freq_mode to the seeded mode"
        );
    }

    /// TxPolicyUpdate (coordinator echo) drives the authoritative banner.
    #[tokio::test]
    async fn tx_policy_update_sets_banner() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::TxPolicyUpdate {
            policy: pancetta_core::TxPolicy::Disabled,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read().await.tx_policy,
            pancetta_core::TxPolicy::Disabled
        );
    }

    /// `SplitUpdate` (coordinator echo) drives the authoritative SPLIT TX chip.
    /// A non-zero tx_hz sets the chip; zero clears it (simplex).
    #[tokio::test]
    async fn split_update_sets_chip() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Default is simplex (0).
        assert_eq!(app.read().await.split_tx_hz, 0, "default is simplex");
        // Coordinator pushes a split freq → chip lights.
        r.handle_message(TuiMessage::SplitUpdate { tx_hz: 14_074_000 })
            .await
            .unwrap();
        assert_eq!(
            app.read().await.split_tx_hz,
            14_074_000,
            "SplitUpdate sets split_tx_hz"
        );
        // Coordinator pushes 0 (band-hop / manual clear) → chip clears.
        r.handle_message(TuiMessage::SplitUpdate { tx_hz: 0 })
            .await
            .unwrap();
        assert_eq!(
            app.read().await.split_tx_hz,
            0,
            "SplitUpdate tx_hz=0 clears chip"
        );
    }

    /// Task 20d: the session QSO counter increments ONLY on a target="qso",
    /// Info-level `DiagnosticEvent` whose text starts with the coordinator's
    /// exact completion prefix ("QSO with ..."). A same-target Warn (e.g. a
    /// QSO-failed event, which also flows through this same handler) must
    /// NOT count.
    #[tokio::test]
    async fn diagnostic_event_qso_completed_increments_session_counter() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        assert_eq!(app.read().await.session_completed, 0);

        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Info,
            text: "QSO with K1ABC logged (RST -10/-05)".to_string(),
            qso_id: None,
            callsign: Some("K1ABC".to_string()),
        })
        .await
        .unwrap();
        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Info,
            text: "QSO with W2XYZ logged (RST -05/-10)".to_string(),
            qso_id: None,
            callsign: Some("W2XYZ".to_string()),
        })
        .await
        .unwrap();
        // A same-target Warn whose text STILL matches the "QSO with" prefix
        // must not count — isolates the level guard (issue #98 item 4):
        // varying only `level` here, unlike the combined negative case
        // below, so a regression in the level check alone is caught.
        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Warn,
            text: "QSO with K1ABC logged (RST -10/-05)".to_string(),
            qso_id: None,
            callsign: Some("K1ABC".to_string()),
        })
        .await
        .unwrap();
        // An Info-level event whose text does NOT match the prefix must not
        // count — isolates the text-prefix guard, varying only `text` from
        // the positive cases above.
        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Info,
            text: "QSO failed: timeout".to_string(),
            qso_id: None,
            callsign: None,
        })
        .await
        .unwrap();
        // Combined negative case (both level AND prefix differ) — the
        // original real-world shape (a QSO-failed event), kept alongside
        // the two isolated cases above rather than in place of them.
        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Warn,
            text: "QSO failed: timeout".to_string(),
            qso_id: None,
            callsign: None,
        })
        .await
        .unwrap();

        assert_eq!(app.read().await.session_completed, 2);
    }

    /// Layer 3 health panel (Task 4): `session_failed` and
    /// `session_tx_drops` are tallied TUI-side from the same
    /// DiagnosticEvent stream `session_completed` uses — a QSO-failed event
    /// (target "qso", Warn, "QSO failed: ...") increments `session_failed`,
    /// and a tx.policy stale-drop event (target "tx.policy", "dropping
    /// stale ...") increments `session_tx_drops`. Neither counter reacts to
    /// the other's event.
    #[tokio::test]
    async fn session_failed_and_tx_drops_are_tallied_from_diagnostic_text() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        assert_eq!(app.read().await.session_failed, 0);
        assert_eq!(app.read().await.session_tx_drops, 0);

        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Warn,
            text: "QSO failed: timeout".to_string(),
            qso_id: None,
            callsign: None,
        })
        .await
        .unwrap();

        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "tx.policy",
            level: pancetta_core::DiagnosticLevel::Info,
            text: "dropping stale TX for ended QSO: 'CQ K5ARH EM12'".to_string(),
            qso_id: None,
            callsign: None,
        })
        .await
        .unwrap();

        assert_eq!(app.read().await.session_failed, 1);
        assert_eq!(app.read().await.session_tx_drops, 1);
    }

    /// Layer 2 Recent-QSOs panel (Task 2): a relayed `RecentQsoOutcome`
    /// bus message reaches `App.recent_qsos`, and the ring evicts the
    /// oldest entry once past its 50-entry cap — the relay round-trip
    /// mirroring `diagnostic_event_qso_completed_increments_session_counter`
    /// above, but for the new ring instead of the diagnostic scrollback.
    #[tokio::test]
    async fn recent_qso_outcome_relays_into_bounded_app_ring() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        assert!(app.read().await.recent_qsos.is_empty());

        r.handle_message(TuiMessage::RecentQsoOutcome(crate::app::RecentQsoOutcome {
            callsign: "K1ABC".to_string(),
            qso_uuid: "u-1".to_string(),
            outcome: crate::app::QsoOutcome::Completed,
            last_state: "Completed".to_string(),
            freq_hz: 1500,
            ts: UtcTimestamp::now(),
            brief_timeline: vec!["QSO with K1ABC logged".to_string()],
        }))
        .await
        .unwrap();
        assert_eq!(app.read().await.recent_qsos.len(), 1);
        assert_eq!(app.read().await.recent_qsos[0].callsign, "K1ABC");

        for i in 0..60 {
            r.handle_message(TuiMessage::RecentQsoOutcome(crate::app::RecentQsoOutcome {
                callsign: format!("N{i}TEST"),
                qso_uuid: format!("u-{i}"),
                outcome: crate::app::QsoOutcome::Failed(pancetta_qso::QsoFailureReason::Timeout),
                last_state: "Failed".to_string(),
                freq_hz: 1500,
                ts: UtcTimestamp::now(),
                brief_timeline: vec!["QSO failed: timeout".to_string()],
            }))
            .await
            .unwrap();
        }

        let recent = app.read().await;
        assert!(
            recent.recent_qsos.len() <= 50,
            "recent-QSO ring must stay bounded, got {}",
            recent.recent_qsos.len()
        );
        assert!(!recent.recent_qsos.iter().any(|e| e.callsign == "K1ABC"));
    }

    /// PAN-344 AC8: upload snapshots feed the toast without touching the
    /// session counters or the readiness strip, and ordinary status updates
    /// cannot erase the toast (only compose input outranks it).
    #[tokio::test]
    async fn pan344_upload_updates_preserve_counters_and_readiness() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::DiagnosticEvent {
            ts: UtcTimestamp::now(),
            target: "qso",
            level: pancetta_core::DiagnosticLevel::Info,
            text: "QSO with K1ABC logged (RST -10/-05)".to_string(),
            qso_id: Some("u-1".into()),
            callsign: Some("K1ABC".to_string()),
        })
        .await
        .unwrap();
        assert_eq!(app.read().await.session_completed, 1);

        r.handle_message(TuiMessage::RecentQsoOutcome(crate::app::RecentQsoOutcome {
            callsign: "K1ABC".to_string(),
            qso_uuid: "u-1".to_string(),
            outcome: crate::app::QsoOutcome::Completed,
            last_state: "Completed".to_string(),
            freq_hz: 1500,
            ts: UtcTimestamp::now(),
            brief_timeline: vec!["QSO with K1ABC logged".to_string()],
        }))
        .await
        .unwrap();
        {
            let a = app.read().await;
            assert_eq!(
                a.active_toast_text(UtcTimestamp::now()).as_deref(),
                Some("K1ABC logged \u{b7} uploads queued")
            );
        }

        // An ordinary status update must not erase the typed toast.
        r.handle_message(TuiMessage::StatusUpdate {
            component: "dsp".into(),
            status: "decoding".into(),
            level: pancetta_core::DiagnosticLevel::Info,
        })
        .await
        .unwrap();
        assert_eq!(
            app.read()
                .await
                .active_toast_text(UtcTimestamp::now())
                .as_deref(),
            Some("K1ABC logged \u{b7} uploads queued")
        );

        // A readiness snapshot stays untouched by upload updates.
        let readiness_before = app.read().await.station_readiness.clone();

        let accepted = crate::upload_status::QsoUploadStatus {
            uuid: "u-1".to_string(),
            callsign: "K1ABC".to_string(),
            revision: 1,
            targets: vec![(
                crate::upload_status::UploadTarget::Qrz,
                crate::upload_status::TargetUploadStatus::new(
                    crate::upload_status::UploadState::Accepted,
                    "accepted",
                ),
            )],
        };
        r.handle_message(TuiMessage::QsoUploadStatuses(vec![accepted]))
            .await
            .unwrap();

        let a = app.read().await;
        assert_eq!(
            a.active_toast_text(UtcTimestamp::now()).as_deref(),
            Some("K1ABC uploaded"),
            "all-accepted transitions the toast in place"
        );
        assert_eq!(
            a.session_completed, 1,
            "upload updates never count as completions"
        );
        assert_eq!(
            a.station_readiness, readiness_before,
            "upload updates never remove readiness warnings"
        );
    }

    /// PAN-344 AC7: scrolling the Recent-QSOs selection moves only the
    /// overlay cursor — the live station focus is untouched, and closing
    /// the overlay leaves it alone too.
    #[tokio::test]
    async fn pan344_recent_selection_leaves_live_focus_unchanged() {
        use crate::app::DecodedMessageView;
        use pancetta_core::slot::SlotParity;
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.decoded_messages.push_back(DecodedMessageView {
                timestamp: UtcTimestamp::now(),
                frequency: 14.074,
                mode: "FT8".to_string(),
                snr: -3,
                delta_time: 0.0,
                delta_freq: 1500.0,
                call_sign: Some("JA1ABC".to_string()),
                grid_square: Some("FN42".to_string()),
                message: "CQ JA1ABC FN42".to_string(),
                distance: Some(1234.0),
                bearing: None,
                slot_parity: Some(SlotParity::Even),
                is_directed_at_us: false,
                worked_before: false,
                needed: false,
                atno: false,
                band_needed: false,
                priority_score: None,
                priority_factors: None,
                is_own_tx: false,
                external: false,
            });
            for i in 0..2 {
                a.push_recent_qso_outcome(crate::app::RecentQsoOutcome {
                    callsign: format!("N{i}TEST"),
                    qso_uuid: format!("u-{i}"),
                    outcome: crate::app::QsoOutcome::Completed,
                    last_state: "Completed".to_string(),
                    freq_hz: 14075000,
                    ts: UtcTimestamp::now(),
                    brief_timeline: vec!["Completed".to_string()],
                });
            }
            a.show_recent_qsos = true;
            a.recent_qsos_scroll = 1;
        }
        let focus_before = app.read().await.focused_callsign().clone();

        r.handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Up,
            crossterm::event::KeyModifiers::NONE,
        ))
        .await
        .unwrap();
        {
            let a = app.read().await;
            assert_eq!(a.recent_qsos_scroll, 0, "selection cursor moved up");
            assert_eq!(a.focused_callsign(), focus_before, "live focus unchanged");
        }

        r.handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        ))
        .await
        .unwrap();
        {
            let a = app.read().await;
            assert_eq!(a.recent_qsos_scroll, 1);
            assert_eq!(a.focused_callsign(), focus_before, "live focus unchanged");
        }
    }

    /// Whole-branch-review fix (finding 1): `TxOffsetUpdate` (the
    /// coordinator's auto-repark echo) must re-sync the TUI's OWN
    /// `tx_offset_hold_hz` copy to the NEW frequency, re-stamp
    /// `parked_since` for a fresh park, and reset `park_coverage_last` so
    /// the Task-14 degradation-warning tracker starts a clean baseline
    /// against the new frequency instead of comparing against the old
    /// one's stale coverage code. Simulates the exact stale-state gap the
    /// finding described: the operator was parked at 500 Hz with a
    /// recorded (500, busy-both) baseline; auto-repark silently moved the
    /// shared atomic to 920 Hz with no operator keypress.
    #[tokio::test]
    async fn tx_offset_update_resyncs_stale_park_state_after_auto_repark() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let stale_park_time = UtcTimestamp::now() - SignedDuration::from_mins(10);
        {
            let mut a = app.write().await;
            a.tx_offset_hold_hz = Some(500);
            a.parked_since = Some(stale_park_time);
            a.park_coverage_last = Some((500, 0)); // busy-both baseline at the OLD freq
        }

        r.handle_message(TuiMessage::TxOffsetUpdate { offset_hz: 920 })
            .await
            .unwrap();

        let a = app.read().await;
        assert_eq!(
            a.tx_offset_hold_hz,
            Some(920),
            "held offset must reflect the NEW auto-reparked frequency, not the stale 500"
        );
        assert!(
            a.parked_since.is_some_and(|t| t > stale_park_time),
            "parked_since must be re-stamped fresh, not left at the old park time"
        );
        assert_eq!(
            a.park_coverage_last, None,
            "park_coverage_last must be reset — the old (500, busy-both) baseline no \
             longer applies to the new 920 Hz park"
        );
    }

    /// `offset_hz: 0` (the unheld/Auto sentinel) clears the held offset and
    /// park timestamp rather than parking at a bogus 0 Hz.
    #[tokio::test]
    async fn tx_offset_update_zero_clears_hold() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.tx_offset_hold_hz = Some(500);
            a.parked_since = Some(UtcTimestamp::now());
            a.park_coverage_last = Some((500, 2));
        }

        r.handle_message(TuiMessage::TxOffsetUpdate { offset_hz: 0 })
            .await
            .unwrap();

        let a = app.read().await;
        assert_eq!(a.tx_offset_hold_hz, None);
        assert_eq!(a.parked_since, None);
        assert_eq!(a.park_coverage_last, None);
    }

    /// End-to-end proof that the reset baseline actually prevents a
    /// spurious degradation warning at the OLD frequency: after
    /// `TxOffsetUpdate` moves the park to 920 Hz, the next `apply_placement`
    /// snapshot (which would show the OLD 500 Hz bin as busy-both, code 0)
    /// must NOT fire the "parked … now busy" warning, because the tracked
    /// frequency is now 920, not 500.
    #[tokio::test]
    async fn tx_offset_update_prevents_stale_frequency_degradation_warning() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.tx_offset_hold_hz = Some(500);
            a.park_coverage_last = Some((500, 3)); // was clear at 500
        }

        r.handle_message(TuiMessage::TxOffsetUpdate { offset_hz: 920 })
            .await
            .unwrap();
        {
            let mut a = app.write().await;
            a.clear_status_for_test();
        }

        // A fresh snapshot where the bin nearest 500 Hz (now unheld) is
        // degraded to busy-both — if the tracker were still comparing
        // against the OLD 500 Hz baseline, this would wrongly fire.
        let mut view = placement_fixture();
        view.openness = vec![3; 96];
        // Degrade the bin at 500 Hz (index (500-200)/25 = 12) to busy-both.
        view.openness[12] = 0;
        app.write().await.apply_placement(view);

        let a = app.read().await;
        assert!(
            !a.status_message().contains("parked 500"),
            "must not warn about the OLD 500 Hz frequency after re-park to 920: {}",
            a.status_message()
        );
    }

    /// TxQueueUpdate populates the NOW-SENDING / QUEUED view.
    #[tokio::test]
    async fn tx_queue_update_populates_view() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(TuiMessage::TxQueueUpdate {
            sending: Some(crate::app::TxQueueItem {
                text: "K5ARH JA1ABC -12".to_string(),
                freq_hz: 1500.0,
                qso_id: Some("q1".to_string()),
                deferred: false,
            }),
            queued: vec![crate::app::TxQueueItem {
                text: "CQ K5ARH EM00".to_string(),
                freq_hz: 1200.0,
                qso_id: None,
                deferred: true,
            }],
        })
        .await
        .unwrap();
        let app = app.read().await;
        assert_eq!(
            app.tx_now_sending.as_ref().map(|i| i.text.as_str()),
            Some("K5ARH JA1ABC -12")
        );
        assert_eq!(app.tx_queued.len(), 1);
        assert_eq!(app.tx_queued[0].freq_hz, 1200.0);
    }

    #[tokio::test]
    async fn tx_frame_logged_appends_to_band_activity() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let ts = UtcTimestamp::now();
        r.handle_message(TuiMessage::TxFrameLogged {
            text: "K5ARH JA1ABC RR73".to_string(),
            freq_hz: 1500.0,
            qso_id: Some("qso-1".to_string()),
            timestamp: ts,
        })
        .await
        .unwrap();
        let app = app.read().await;
        assert_eq!(app.decoded_messages.len(), 1);
        let row = app.decoded_messages.back().unwrap();
        assert!(row.is_own_tx);
        assert_eq!(row.message, "K5ARH JA1ABC RR73");
        assert_eq!(row.timestamp, ts);
    }

    // === UX audit Batch 3 ===========================================

    /// The TX offset clamp matches the allocator default range (200–2800 Hz):
    /// hammering `[` never goes below 200, hammering `]` never exceeds 2800.
    #[tokio::test]
    async fn tx_offset_clamps_to_modulator_passband() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Drive far below the floor with `[` (down 50 Hz each press).
        for _ in 0..200 {
            r.handle_key_event(key('[')).await.unwrap();
        }
        assert_eq!(
            app.read().await.tx_frequency_offset,
            200.0,
            "TX offset must clamp at the 200 Hz floor"
        );
        // Drive far above the ceiling with `]` (up 50 Hz each press).
        for _ in 0..200 {
            r.handle_key_event(key(']')).await.unwrap();
        }
        assert_eq!(
            app.read().await.tx_frequency_offset,
            2800.0,
            "TX offset must clamp at the 2800 Hz ceiling"
        );
    }

    /// The waterfall TX cursor follows the LIVE TX frequency while sending,
    /// and falls back to the manual offset when idle (the 1350→2300 fix lives
    /// in `render_waterfall`; here we assert the App state the renderer reads).
    #[tokio::test]
    async fn waterfall_cursor_prefers_live_tx_freq_when_sending() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Idle: cursor source is the manual offset (default 1500).
        {
            let a = app.read().await;
            assert!(a.tx_now_sending.is_none());
            assert_eq!(a.tx_frequency_offset, 1500.0);
        }
        // Now sending at a different live frequency.
        r.handle_message(TuiMessage::TxQueueUpdate {
            sending: Some(crate::app::TxQueueItem {
                text: "K5ARH W1AW -10".to_string(),
                freq_hz: 2300.0,
                qso_id: Some("q1".to_string()),
                deferred: false,
            }),
            queued: vec![],
        })
        .await
        .unwrap();
        let a = app.read().await;
        // The renderer uses tx_now_sending.freq_hz (2300) over the manual
        // offset (still 1500) — the exact state branch the cursor reads.
        assert_eq!(a.tx_now_sending.as_ref().unwrap().freq_hz, 2300.0);
        assert_eq!(a.tx_frequency_offset, 1500.0);
    }

    // === UX audit Batch 1 ===========================================

    /// Build a minimal active-QSO banner for the r/k panel-gating tests.
    pub(super) fn banner(call: &str, qso_id: &str) -> crate::app::ActiveQsoBanner {
        crate::app::ActiveQsoBanner {
            their_callsign: call.to_string(),
            state: "wait rpt".to_string(),
            started_at: UtcTimestamp::now(),
            frequency_hz: 1500.0,
            tx_parity: None,
            last_tx_text: None,
            last_tx_at: None,
            last_rx_text: None,
            last_rx_at: None,
            snr_rx: None,
            report_sent: None,
            report_received: None,
            exchange_count: 0,
            qso_id: qso_id.to_string(),
            initiated_by: "Manual".to_string(),
            ladder_labels: vec![],
            ladder_ours: vec![],
            ladder_index: 0,
            now_line: String::new(),
            next_line: String::new(),
            call_count: 0,
            max_calls: 0,
            watchdog_deadline: None,
            dx_last_activity: None,
            hound: false,
            pending_freq_drift_hz: None,
            pending_freq_drift_since: None,
        }
    }

    /// `p` (PTT) must NOT emit TogglePtt while the local policy mirror is
    /// Disabled — keying the rig there would put a carrier on the air after
    /// Shift+Q / cycle-to-Disabled.
    #[tokio::test]
    async fn key_p_refused_while_tx_disabled() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.tx_policy = pancetta_core::TxPolicy::Disabled;
        r.handle_key_event(key('p')).await.unwrap();
        assert!(
            cmd_rx.try_recv().is_err(),
            "p must not emit TogglePtt while TX is Disabled"
        );
        assert!(app.read().await.status_message().contains("Can't key PTT"));
    }

    /// `p` still keys PTT under Full / RespondOnly.
    #[tokio::test]
    async fn key_p_allowed_while_respond_only() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.tx_policy = pancetta_core::TxPolicy::RespondOnly;
        r.handle_key_event(key('p')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::TogglePtt)));
    }

    /// Shift+T (tune) must be refused while TX is Disabled.
    #[tokio::test]
    async fn key_tune_refused_while_tx_disabled() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.tx_policy = pancetta_core::TxPolicy::Disabled;
        r.handle_key_event(key_shift('T')).await.unwrap();
        assert!(
            cmd_rx.try_recv().is_err(),
            "Shift+T must not emit ToggleTune while TX is Disabled"
        );
        assert!(app.read().await.status_message().contains("Can't tune"));
    }

    #[tokio::test]
    async fn shift_c_emits_start_drive_calibration_only_when_tx_allowed() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key_shift('C')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::StartDriveCalibration)
        ));
        app.write().await.tx_policy = pancetta_core::TxPolicy::Disabled;
        r.handle_key_event(key_shift('C')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err());
        assert!(app
            .read()
            .await
            .status_message()
            .contains("Can't calibrate"));
    }

    // === PAN-21: global `k` abort ===================================

    /// Acceptance scenario 1: pressing `k` from the DX Hunter panel (not
    /// QSO Status) aborts the selected/pinned QSO, echoes the callsign, and
    /// leaves focus exactly where it was — no forced panel switch.
    #[tokio::test]
    async fn key_k_aborts_from_dx_hunter_panel() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.active_panel = crate::app::ActivePanel::DxHunter;
        }
        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
        let a = app.read().await;
        assert!(a.status_message().contains("W1AW"));
        assert_eq!(
            a.active_panel,
            crate::app::ActivePanel::DxHunter,
            "k must not force a panel switch"
        );
    }

    /// PAN-263: one bare `k` is the whole abort. It sends exactly one
    /// `AbortQso` for the selected QSO and shows "Aborting QSO with CALL"
    /// with no confirmation step; `y` afterwards confirms nothing, and
    /// Shift+Q still fires the emergency stop at once (PAN-113).
    #[tokio::test]
    async fn key_k_aborts_on_one_press_without_confirmation() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(
                vec![banner("W1AW", "qso-1"), banner("K2BBB", "qso-2")],
                Vec::new(),
            );
            a.active_panel = crate::app::ActivePanel::QsoStatus;
        }
        let (selected_id, selected_call) = {
            let a = app.read().await;
            (
                a.selected_qso_id().expect("a QSO is selected"),
                a.selected_qso_callsign().expect("selected QSO has a call"),
            )
        };
        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == selected_id
        ));
        assert!(cmd_rx.try_recv().is_err(), "exactly one command per k");
        assert_eq!(
            app.read().await.status_message(),
            format!("Aborting QSO with {selected_call}")
        );

        r.handle_key_event(key('y')).await.unwrap();
        while let Ok(cmd) = cmd_rx.try_recv() {
            assert!(
                !matches!(cmd, TuiCommand::AbortQso { .. }),
                "y after k must not send a second abort"
            );
        }

        r.handle_key_event(key_shift('Q')).await.unwrap();
        let mut stopped = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            stopped |= matches!(cmd, TuiCommand::OperatorEmergencyStop);
        }
        assert!(stopped, "Shift+Q after k must still emergency-stop");
    }

    /// `k` aborts from every everyday panel, not just DX Hunter — Band
    /// Activity and Callers too.
    #[tokio::test]
    async fn key_k_aborts_from_band_activity_and_callers_panels() {
        for panel in [
            crate::app::ActivePanel::BandActivity,
            crate::app::ActivePanel::Callers,
        ] {
            let (mut r, cmd_rx, app) = make_runner().await;
            {
                let mut a = app.write().await;
                a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
                a.active_panel = panel;
            }
            r.handle_key_event(key('k')).await.unwrap();
            assert!(
                matches!(
                    cmd_rx.try_recv(),
                    Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
                ),
                "k must abort from {panel:?}"
            );
        }
    }

    /// `k` still aborts when QSO Status itself is focused (unchanged from
    /// before PAN-21).
    #[tokio::test]
    async fn key_k_aborts_from_qso_status_panel() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.active_panel = crate::app::ActivePanel::QsoStatus;
        }
        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
        assert!(app.read().await.status_message().contains("W1AW"));
    }

    /// PAN-21 round-2 remediation (Codex P1): crossterm reports Ctrl+K /
    /// Alt+K as the SAME `KeyCode::Char('k')` as a bare press, with the
    /// modifier carried separately — so an operator's Ctrl+K
    /// readline/terminal muscle memory (kill-line, unrelated to this app)
    /// must NOT abort the QSO. Only a bare, unmodified `k` may.
    #[tokio::test]
    async fn ctrl_k_and_alt_k_do_not_abort_from_any_panel() {
        for modified_key in [key_ctrl('k'), key_alt('k')] {
            let (mut r, cmd_rx, app) = make_runner().await;
            {
                let mut a = app.write().await;
                a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
                a.active_panel = crate::app::ActivePanel::QsoStatus;
            }
            r.handle_key_event(modified_key).await.unwrap();
            assert!(
                cmd_rx.try_recv().is_err(),
                "{modified_key:?} must not abort the QSO"
            );
            assert!(
                !app.read().await.status_message().contains("Aborting"),
                "{modified_key:?} must not even attempt an abort status update"
            );
        }

        // A bare, unmodified k in the same setup still aborts — proves the
        // guard is specific to modifiers, not a blanket regression of k.
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.active_panel = crate::app::ActivePanel::QsoStatus;
        }
        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
    }

    /// Same modifier guard, exercised from the Diagnostics, Recent-QSOs,
    /// station-health, and Help overlays (the fall-through sites added by
    /// the round-1/round-2/PAN-24 remediations) — Ctrl+K/Alt+K must not
    /// abort there either.
    #[tokio::test]
    async fn w_opens_and_closes_the_why_overlay() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('w')).await.unwrap();
        assert!(app.read().await.show_why);
        r.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.why_scroll, 1);
        r.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.why_scroll, 0);
        r.handle_key_event(key('c')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err());
        r.handle_key_event(key('w')).await.unwrap();
        assert!(!app.read().await.show_why);
        r.handle_key_event(key('w')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.read().await.show_why);
        // Opening a new explanation always starts at its first line.
        app.write().await.why_scroll = 20;
        r.handle_key_event(key('w')).await.unwrap();
        assert_eq!(app.read().await.why_scroll, 0);
    }

    #[tokio::test]
    async fn bare_k_aborts_through_why_overlay() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.show_why = true;
        }
        r.handle_key_event(key('k')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1")
        );
        assert!(app.read().await.show_why);
    }

    #[tokio::test]
    async fn ctrl_k_and_alt_k_do_not_abort_through_overlays() {
        for set_overlay in [
            (|a: &mut crate::app::App| a.show_diagnostics = true) as fn(&mut crate::app::App),
            |a: &mut crate::app::App| a.show_recent_qsos = true,
            |a: &mut crate::app::App| a.show_why = true,
            |a: &mut crate::app::App| a.show_health = true,
            |a: &mut crate::app::App| a.help_visible = true,
            |a: &mut crate::app::App| a.show_heard_by = true,
        ] {
            for modified_key in [key_ctrl('k'), key_alt('k')] {
                let (mut r, cmd_rx, app) = make_runner().await;
                {
                    let mut a = app.write().await;
                    a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
                    set_overlay(&mut a);
                }
                r.handle_key_event(modified_key).await.unwrap();
                assert!(
                    cmd_rx.try_recv().is_err(),
                    "{modified_key:?} must not abort through an overlay"
                );
            }
        }
    }

    /// Acceptance scenario 2: with no active QSO, `k` from any panel shows
    /// the "no active QSO" hint and sends nothing to the coordinator.
    #[tokio::test]
    async fn key_k_no_active_qso_shows_hint_from_any_panel() {
        for panel in [
            crate::app::ActivePanel::BandActivity,
            crate::app::ActivePanel::DxHunter,
            crate::app::ActivePanel::Callers,
            crate::app::ActivePanel::QsoStatus,
        ] {
            let (mut r, cmd_rx, app) = make_runner().await;
            app.write().await.active_panel = panel;
            r.handle_key_event(key('k')).await.unwrap();
            assert!(
                cmd_rx.try_recv().is_err(),
                "k with no active QSO must not send a command from {panel:?}"
            );
            assert!(
                app.read()
                    .await
                    .status_message()
                    .contains("No active QSO to abort"),
                "expected the no-active-QSO hint from {panel:?}"
            );
        }
    }

    /// Acceptance scenario 3 (Diagnostics half) + overlay-abort decision:
    /// with the Diagnostics overlay open, `j`/`k` no longer scroll it (only
    /// Up/Down do), and `k` instead falls through to abort the selected QSO
    /// — the operator chose to let the global abort work even over this
    /// read-only overlay, per PAN-21.
    #[tokio::test]
    async fn diagnostics_overlay_drops_jk_scroll_and_k_falls_through_to_abort() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.show_diagnostics = true;
            a.diagnostics_scroll = 5;
        }
        // `j` no longer scrolls (nor does anything else diagnostics-scroll
        // related) — scroll cursor unchanged.
        r.handle_key_event(key('j')).await.unwrap();
        assert_eq!(app.read().await.diagnostics_scroll, 5, "j must not scroll");

        // Up still scrolls.
        r.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.diagnostics_scroll,
            4,
            "Up must still scroll"
        );

        // `k` no longer scrolls either — it falls through to abort, and the
        // overlay stays open (k is not its dismiss key).
        r.handle_key_event(key('k')).await.unwrap();
        assert_eq!(
            app.read().await.diagnostics_scroll,
            4,
            "k must not scroll the diagnostics overlay"
        );
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
        assert!(app.read().await.show_diagnostics, "overlay stays open");
    }

    /// Same overlay-abort behavior for the Recent-QSOs overlay.
    #[tokio::test]
    async fn recent_qsos_overlay_drops_jk_scroll_and_k_falls_through_to_abort() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.show_recent_qsos = true;
            a.recent_qsos_scroll = 5;
        }
        r.handle_key_event(key('j')).await.unwrap();
        assert_eq!(app.read().await.recent_qsos_scroll, 5, "j must not scroll");

        r.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        // recent_qsos is empty in this test, so Down clamps to 0 (max index
        // of an empty deque), confirming Down is still wired up.
        assert_eq!(app.read().await.recent_qsos_scroll, 0);

        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
        assert!(app.read().await.show_recent_qsos, "overlay stays open");
    }

    /// PAN-21 round-1 remediation (Codex P2): the station-health (Shift+S)
    /// panel is a third read-only informational overlay with the same
    /// early-return-and-swallow shape as Diagnostics/Recent-QSOs, and had
    /// been left out of the `k`-falls-through wiring. `k` must abort there
    /// too, and Esc/`S` must remain the only way to dismiss it.
    #[tokio::test]
    async fn station_health_panel_lets_k_fall_through_to_abort() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.show_health = true;
        }
        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
        assert!(app.read().await.show_health, "overlay stays open");
    }

    /// PAN-89 (Codex P2 on PR #420): Shift+S scrolls when its readiness
    /// section outgrows the panel; keys clamp like the `?` overlay's and a
    /// reopen starts from the top.
    #[tokio::test]
    async fn health_panel_scroll_keys_are_clamped_and_reset_on_reopen() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let special = |code| KeyEvent::new(code, KeyModifiers::NONE);
        {
            let mut a = app.write().await;
            a.station_readiness = Some(crate::readiness::StationReadiness {
                ptt_off_unconfirmed: true,
                clock: crate::readiness::ClockState::Unreachable,
                tx_mute_causes: vec![crate::readiness::TxMuteCause::RigDisconnected],
                ..Default::default()
            });
            a.tx_output_default = true;
            a.input_fallback = true;
            for i in 0..3 {
                a.add_error_message(format!("config warning {i}"));
            }
        }
        let (max_scroll, page) =
            crate::ui::health_panel_scroll_bounds(Rect::new(0, 0, 80, 24), &*app.read().await);
        assert!(max_scroll > 0, "80x24 can't fit eight items");

        r.handle_key_event(key('S')).await.unwrap();
        assert!(app.read().await.show_health);
        assert_eq!(app.read().await.health_scroll, 0);

        r.handle_key_event(special(KeyCode::Down)).await.unwrap();
        assert_eq!(app.read().await.health_scroll, 1);
        r.handle_key_event(special(KeyCode::End)).await.unwrap();
        assert_eq!(app.read().await.health_scroll, max_scroll);
        r.handle_key_event(special(KeyCode::Down)).await.unwrap();
        assert_eq!(app.read().await.health_scroll, max_scroll, "stays put");
        r.handle_key_event(special(KeyCode::Up)).await.unwrap();
        assert_eq!(app.read().await.health_scroll, max_scroll - 1);
        r.handle_key_event(special(KeyCode::Home)).await.unwrap();
        assert_eq!(app.read().await.health_scroll, 0);
        r.handle_key_event(special(KeyCode::PageDown))
            .await
            .unwrap();
        assert_eq!(app.read().await.health_scroll, page.min(max_scroll));
        r.handle_key_event(special(KeyCode::PageUp)).await.unwrap();
        assert_eq!(app.read().await.health_scroll, 0);

        r.handle_key_event(special(KeyCode::End)).await.unwrap();
        r.handle_key_event(special(KeyCode::Esc)).await.unwrap();
        assert!(!app.read().await.show_health);
        r.handle_key_event(key('S')).await.unwrap();
        assert_eq!(app.read().await.health_scroll, 0, "reopen resets scroll");
    }

    /// PAN-24 (Codex round-2 P2 on PR #252): the help overlay (`?`) is the
    /// same shape as Diagnostics/Recent-QSOs/station-health — a read-only
    /// informational view, not a modal the operator is editing — but had
    /// been left out of the `k`-falls-through wiring, so the help text's own
    /// "k works from any panel" line was false while help was open. `k`
    /// must abort here too, and Esc/`?` must remain the only way to close
    /// the overlay.
    #[tokio::test]
    async fn help_overlay_lets_k_fall_through_to_abort() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("W1AW", "qso-1")], Vec::new());
            a.help_visible = true;
        }
        r.handle_key_event(key('k')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::AbortQso { qso_id }) if qso_id == "qso-1"
        ));
        assert!(app.read().await.help_visible, "overlay stays open");
    }

    // ---- PAN-88: scrollable `?` overlay ----

    fn render_help(w: u16, h: u16, scroll: u16) -> ratatui::buffer::Buffer {
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| TuiRunner::render_help_overlay(f, f.area(), scroll, &Theme::DARK))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn cells_text(buf: &ratatui::buffer::Buffer, y: u16, xs: std::ops::Range<u16>) -> String {
        xs.map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
            .collect()
    }

    /// The modal's inner rect (inside the borders) for a `w`×`h` terminal.
    fn help_inner(w: u16, h: u16) -> Rect {
        let m = help_overlay_geometry(Rect::new(0, 0, w, h)).modal;
        Rect::new(m.x + 1, m.y + 1, m.width - 2, m.height - 2)
    }

    fn help_footer(w: u16, h: u16, scroll: u16) -> String {
        let inner = help_inner(w, h);
        let buf = render_help(w, h, scroll);
        cells_text(
            &buf,
            inner.y + inner.height - 1,
            inner.x..inner.x + inner.width,
        )
    }

    #[test]
    fn help_overlay_reaches_every_binding_at_80x24() {
        let geom = help_overlay_geometry(Rect::new(0, 0, 80, 24));
        assert!(geom.max_scroll > 0, "80x24 can't fit every binding");
        let inner = help_inner(80, 24);
        let mut seen = std::collections::HashSet::new();
        for scroll in 0..=geom.max_scroll {
            let buf = render_help(80, 24, scroll);
            for y in inner.y + 1..inner.y + 1 + geom.body_height {
                let key = cells_text(&buf, y, inner.x + 2..inner.x + 2 + HELP_KEY_COL as u16);
                seen.insert(key.trim().to_string());
            }
        }
        for b in crate::keymap::KEYBINDINGS {
            assert!(seen.contains(b.key), "binding {:?} never shown", b.key);
        }
        assert!(seen.contains("Shift+Q") && seen.contains("Esc"));
    }

    #[test]
    fn help_overlay_footer_names_emergency_stop_when_scrollable() {
        for (w, h) in [(80, 24), (100, 30)] {
            let footer = help_footer(w, h, 0);
            assert!(
                footer.contains("Shift+Q EMERGENCY STOP"),
                "{w}x{h}: [{footer}]"
            );
            assert!(footer.contains(" 1–"), "{w}x{h}: [{footer}]");
        }
        let geom = help_overlay_geometry(Rect::new(0, 0, 80, 24));
        let footer = help_footer(80, 24, geom.max_scroll);
        assert!(
            footer.contains(&format!("of {} ·", geom.total_lines)),
            "[{footer}]"
        );
    }

    /// PAN-111: the 80×24 sweep again at the crate's minimum supported
    /// terminal (`MIN_TERMINAL_HEIGHT` = 20 rows).
    #[test]
    fn help_overlay_reaches_every_binding_at_80x20() {
        let geom = help_overlay_geometry(Rect::new(0, 0, 80, 20));
        assert!(geom.max_scroll > 0, "80x20 can't fit every binding");
        let inner = help_inner(80, 20);
        let mut seen = std::collections::HashSet::new();
        for scroll in 0..=geom.max_scroll {
            let buf = render_help(80, 20, scroll);
            for y in inner.y + 1..inner.y + 1 + geom.body_height {
                let key = cells_text(&buf, y, inner.x + 2..inner.x + 2 + HELP_KEY_COL as u16);
                seen.insert(key.trim().to_string());
            }
        }
        for b in crate::keymap::KEYBINDINGS {
            assert!(seen.contains(b.key), "binding {:?} never shown", b.key);
        }
        assert!(seen.contains("Shift+Q") && seen.contains("Esc"));
    }

    /// PAN-111: the body is grouped by task — one heading per
    /// `Category::ALL` entry, in that order, each followed by exactly its
    /// own bindings.
    #[test]
    fn help_overlay_groups_bindings_by_category() {
        use crate::keymap::{Category, KEYBINDINGS};
        let rows: Vec<String> = help_body_lines(200, &Theme::DARK)
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let headings: Vec<usize> = Category::ALL
            .iter()
            .map(|c| {
                let want = format!("  {}", c.heading());
                rows.iter()
                    .position(|r| *r == want)
                    .unwrap_or_else(|| panic!("heading {want:?} missing"))
            })
            .collect();
        assert_eq!(headings[0], 0, "the body opens with a heading");
        assert!(
            headings.windows(2).all(|w| w[0] < w[1]),
            "headings out of Category::ALL order: {headings:?}"
        );
        for b in KEYBINDINGS {
            let idx = Category::ALL.iter().position(|c| *c == b.category).unwrap();
            let start = headings[idx];
            let end = headings.get(idx + 1).copied().unwrap_or(rows.len());
            let want = format!("  {:<width$}", b.key, width = HELP_KEY_COL);
            assert!(
                rows[start + 1..end].iter().any(|r| r.starts_with(&want)),
                "{:?} not under {:?}",
                b.key,
                b.category.heading()
            );
        }
        assert_eq!(
            rows.len(),
            KEYBINDINGS.len() + Category::ALL.len(),
            "one heading per group, nothing wraps at 200 cols"
        );
    }

    #[test]
    fn help_overlay_is_unchanged_when_everything_fits() {
        // Leave enough rows for all bindings and headings, including F9.
        let geom = help_overlay_geometry(Rect::new(0, 0, 160, 80));
        assert_eq!(geom.max_scroll, 0);
        assert_eq!(
            geom.total_lines as usize,
            crate::keymap::KEYBINDINGS.len() + crate::keymap::Category::ALL.len(),
            "nothing wraps at full width; one heading per group"
        );
        let buf = render_help(160, 80, 0);
        let inner = help_inner(160, 80);
        let body: Vec<String> = (inner.y..inner.y + inner.height)
            .map(|y| cells_text(&buf, y, inner.x..inner.x + inner.width))
            .collect();
        for b in crate::keymap::KEYBINDINGS {
            assert!(
                body.iter()
                    .any(|row| row.contains(b.key) && row.contains(b.action)),
                "{:?} missing",
                b.key
            );
        }
        assert!(help_footer(160, 80, 0).contains("Press Escape or ? to close"));
    }

    #[test]
    fn help_overlay_wraps_with_a_hanging_indent() {
        let geom = help_overlay_geometry(Rect::new(0, 0, 80, 24));
        let inner = help_inner(80, 24);
        let mut found = false;
        for scroll in 0..=geom.max_scroll {
            let buf = render_help(80, 24, scroll);
            for y in inner.y + 1..inner.y + 1 + geom.body_height {
                let row = cells_text(&buf, y, inner.x..inner.x + inner.width);
                if row.contains("at selected slice") {
                    found = true;
                    let indent: String = row.chars().take(2 + HELP_KEY_COL).collect();
                    assert!(indent.trim().is_empty(), "no hanging indent: [{row}]");
                }
            }
        }
        assert!(found, "the wrapped Enter description never rendered");
    }

    #[test]
    fn wrap_words_splits_at_word_boundaries_and_overlong_words() {
        assert_eq!(wrap_words("a bb ccc", 4), vec!["a bb", "ccc"]);
        assert_eq!(wrap_words("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap_words("", 5), vec![""]);
    }

    #[tokio::test]
    async fn help_overlay_scroll_keys_are_clamped_and_reset_on_reopen() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let geom = help_overlay_geometry(Rect::new(0, 0, 80, 24));
        let special = |code| KeyEvent::new(code, KeyModifiers::NONE);

        r.handle_key_event(key('?')).await.unwrap();
        assert!(app.read().await.help_visible);
        assert_eq!(app.read().await.help_scroll, 0);

        for _ in 0..3 {
            r.handle_key_event(special(KeyCode::Down)).await.unwrap();
        }
        assert_eq!(app.read().await.help_scroll, 3);

        r.handle_key_event(special(KeyCode::End)).await.unwrap();
        assert_eq!(app.read().await.help_scroll, geom.max_scroll);
        r.handle_key_event(special(KeyCode::Down)).await.unwrap();
        assert_eq!(app.read().await.help_scroll, geom.max_scroll, "stays put");
        r.handle_key_event(special(KeyCode::Up)).await.unwrap();
        assert_eq!(
            app.read().await.help_scroll,
            geom.max_scroll - 1,
            "Up after End moves immediately"
        );

        r.handle_key_event(special(KeyCode::Home)).await.unwrap();
        assert_eq!(app.read().await.help_scroll, 0);
        r.handle_key_event(special(KeyCode::PageDown))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.help_scroll,
            geom.body_height.min(geom.max_scroll)
        );
        r.handle_key_event(special(KeyCode::PageUp)).await.unwrap();
        assert_eq!(app.read().await.help_scroll, 0);

        r.handle_key_event(special(KeyCode::Down)).await.unwrap();
        r.handle_key_event(special(KeyCode::Esc)).await.unwrap();
        assert!(!app.read().await.help_visible);
        r.handle_key_event(key('?')).await.unwrap();
        assert_eq!(app.read().await.help_scroll, 0, "reopen resets scroll");
    }

    /// An offset stored at a shorter terminal (End at 80×20) outlives a
    /// resize to 80×24 (the no-terminal fallback). Up/PageUp must move from
    /// the new maximum, not from the stale offset.
    #[tokio::test]
    async fn help_overlay_scroll_up_after_resize_moves_immediately() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let small = help_overlay_geometry(Rect::new(0, 0, 80, 20));
        let geom = help_overlay_geometry(Rect::new(0, 0, 80, 24));
        assert!(geom.max_scroll > 0 && small.max_scroll > geom.max_scroll);
        let special = |code| KeyEvent::new(code, KeyModifiers::NONE);

        r.handle_key_event(key('?')).await.unwrap();
        app.write().await.help_scroll = small.max_scroll;
        r.handle_key_event(special(KeyCode::Up)).await.unwrap();
        assert_eq!(app.read().await.help_scroll, geom.max_scroll - 1);

        app.write().await.help_scroll = small.max_scroll;
        r.handle_key_event(special(KeyCode::PageUp)).await.unwrap();
        assert_eq!(
            app.read().await.help_scroll,
            geom.max_scroll.saturating_sub(geom.body_height.max(1))
        );
    }

    /// `r` (re-send) is still gated to the QSO Status panel — out of scope
    /// for PAN-21 — and its hint no longer mentions `k`/abort now that k
    /// works from anywhere.
    #[tokio::test]
    async fn key_r_gated_to_qso_status_panel() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.apply_active_qsos(vec![banner("K5ARH", "qso-9")], Vec::new());
            a.active_panel = crate::app::ActivePanel::DxHunter;
        }
        r.handle_key_event(key('r')).await.unwrap();
        assert!(cmd_rx.try_recv().is_err(), "r gated off DX Hunter panel");
        let msg = app.read().await.status_message().clone();
        assert!(
            msg.contains("re-send"),
            "hint should mention re-send: {msg}"
        );
        assert!(
            !msg.contains('k') && !msg.to_lowercase().contains("abort"),
            "r hint must no longer mention k/abort now that k works from any panel: {msg}"
        );

        app.write().await.active_panel = crate::app::ActivePanel::QsoStatus;
        r.handle_key_event(key('r')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::ResendQso { qso_id }) if qso_id == "qso-9"
        ));
    }

    /// Digit keys 1-5 jump panels in the production handler (were dead before).
    /// Task 18 renumbered these after `StationInfo` was removed from
    /// `ActivePanel`: 1=Band, 2=QSO, 3=Callers, 4=DX, 5=TxPlacement (which
    /// gets a number key now that Station Info's slot freed one up).
    #[tokio::test]
    async fn digits_jump_panels() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('5')).await.unwrap();
        assert_eq!(
            app.read().await.active_panel,
            crate::app::ActivePanel::TxPlacement
        );
        r.handle_key_event(key('2')).await.unwrap();
        assert_eq!(
            app.read().await.active_panel,
            crate::app::ActivePanel::QsoStatus
        );
        r.handle_key_event(key('1')).await.unwrap();
        assert_eq!(
            app.read().await.active_panel,
            crate::app::ActivePanel::BandActivity
        );
        r.handle_key_event(key('3')).await.unwrap();
        assert_eq!(
            app.read().await.active_panel,
            crate::app::ActivePanel::Callers
        );
        r.handle_key_event(key('4')).await.unwrap();
        assert_eq!(
            app.read().await.active_panel,
            crate::app::ActivePanel::DxHunter
        );
    }

    /// `/` enters compose mode; outside compose, command letters fire instead
    /// of feeding the TX buffer.
    #[tokio::test]
    async fn slash_enters_compose_and_routes_text() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Outside compose: 'c' is the StartCq command, NOT text.
        r.handle_key_event(key('c')).await.unwrap();
        assert!(matches!(cmd_rx.try_recv(), Ok(TuiCommand::StartCq { .. })));
        assert!(app.read().await.tx_input_buffer.is_empty());

        // Enter compose with '/'.
        r.handle_key_event(key('/')).await.unwrap();
        assert!(app.read().await.compose_mode, "/ enters compose mode");

        // Now letters edit the buffer (uppercased) and no command fires.
        for c in "cq".chars() {
            r.handle_key_event(key(c)).await.unwrap();
        }
        assert!(cmd_rx.try_recv().is_err(), "no command fires in compose");
        assert_eq!(app.read().await.tx_input_buffer, "CQ");
    }

    /// Enter in compose mode sends the buffer and exits compose.
    #[tokio::test]
    async fn compose_enter_sends_and_exits() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('/')).await.unwrap();
        for c in "test".chars() {
            r.handle_key_event(key(c)).await.unwrap();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::SendMessage { text, .. }) if text == "TEST"
        ));
        assert!(!app.read().await.compose_mode, "Enter exits compose");
        assert!(app.read().await.tx_input_buffer.is_empty());
    }

    /// Esc in compose mode cancels without sending.
    #[tokio::test]
    async fn compose_esc_cancels() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('/')).await.unwrap();
        r.handle_key_event(key('x')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(cmd_rx.try_recv().is_err(), "Esc must not send");
        let a = app.read().await;
        assert!(!a.compose_mode);
        assert!(a.tx_input_buffer.is_empty());
    }

    // ── Hound mode key binding (Shift+H on DX Hunter) ────────────────────────

    /// Pressing Shift+H on the DX Hunter panel with a station selected emits
    /// `EngageHound` carrying the station's callsign, audio offset, parity,
    /// and grid.
    #[tokio::test]
    async fn shift_h_on_dx_hunter_emits_engage_hound() {
        use pancetta_core::time::UtcTimestamp;
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::DxHunter;
            // Inject a DX station directly into dx_stations so
            // displayed_dx_stations() returns it.
            a.dx_stations.insert(
                "VK9XX".to_string(),
                crate::app::DxStation {
                    call_sign: "VK9XX".to_string(),
                    grid_square: Some("QH30".to_string()),
                    grid_origin: None,
                    frequency: 14.074,
                    band: None,
                    mode: "FT8".to_string(),
                    last_seen: UtcTimestamp::now(),
                    snr: -10,
                    distance: None,
                    bearing: None,
                    worked_before: false,
                    needed: true,
                    atno: false,
                    band_needed: false,
                    priority_score: 800,
                    local_rank: None,
                    network_rank: None,
                    source: crate::app::SpotSource::Local,
                    entity_name: None,
                    offline_entity: pancetta_core::dxcc::entity_for_callsign("VK9XX"),
                    rarity_tier: None,
                    reporter_count: None,
                    is_notable: false,
                    notable_type: None,
                    confidence: None,
                    best_snr_network: None,
                    last_seen_network: None,
                    audio_offset_hz: Some(750),
                    slot_parity: Some(pancetta_core::slot::SlotParity::Even),
                    spot_rf_hz: None,
                    watchlisted: false,
                    pinned: false,
                },
            );
            a.dx_hunter_scroll = 0;
        }
        r.handle_key_event(key_shift('H')).await.unwrap();
        match cmd_rx.try_recv() {
            Ok(TuiCommand::EngageHound {
                callsign,
                fox_freq,
                dx_parity,
                fox_grid,
            }) => {
                assert_eq!(callsign, "VK9XX");
                assert_eq!(fox_freq, 750);
                assert_eq!(dx_parity, Some(pancetta_core::slot::SlotParity::Even));
                assert_eq!(fox_grid, Some("QH30".to_string()));
            }
            other => panic!("Expected EngageHound, got {:?}", other),
        }
        assert!(
            app.read().await.status_message().contains("VK9XX"),
            "status message echoes the Fox callsign"
        );
    }

    /// Pressing Shift+H when NOT on the DX Hunter panel emits nothing and
    /// shows a panel-focus hint (no accidental Hound engage from other panels).
    #[tokio::test]
    async fn shift_h_outside_dx_hunter_emits_nothing() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.active_panel = crate::app::ActivePanel::BandActivity;
        r.handle_key_event(key_shift('H')).await.unwrap();
        assert!(
            cmd_rx.try_recv().is_err(),
            "Shift+H outside DX Hunter must not emit EngageHound"
        );
        assert!(
            app.read().await.status_message().contains("DX Hunter"),
            "shows a panel-focus hint"
        );
    }

    /// Pressing Shift+H on the DX Hunter when no station is selected emits
    /// nothing and shows an appropriate hint.
    #[tokio::test]
    async fn shift_h_on_empty_dx_hunter_emits_nothing() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::DxHunter;
            // Leave dx_stations empty so displayed_dx_stations() is empty.
        }
        r.handle_key_event(key_shift('H')).await.unwrap();
        assert!(
            cmd_rx.try_recv().is_err(),
            "Shift+H with no station selected must not emit EngageHound"
        );
        assert!(
            app.read().await.status_message().contains("selected"),
            "shows a 'no station selected' hint"
        );
    }

    #[tokio::test]
    async fn watchlist_modal_validates_toggles_and_cancels() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('W')).await.unwrap();
        assert!(app.read().await.watchlist_modal.visible);
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.status_message(),
            "Enter a callsign to watch"
        );
        assert!(app.read().await.watchlist_modal.visible);
        for c in " vp8pj ".chars() {
            r.handle_key_event(key(c)).await.unwrap();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.read().await.watchlist_modal.visible);
        assert_eq!(
            app.read().await.status_message(),
            "VP8PJ added to watchlist"
        );
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::WatchlistToggle { callsign }) if callsign == "VP8PJ")
        );
        app.write().await.pinned_callsigns.insert("VP8PJ".into());
        r.handle_key_event(key('W')).await.unwrap();
        app.write().await.watchlist_modal.buffer = "VP8PJ".into();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.status_message(),
            "VP8PJ removed from watchlist"
        );
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::WatchlistToggle { callsign }) if callsign == "VP8PJ")
        );
        r.handle_key_event(key('W')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.read().await.watchlist_modal.visible);
        assert!(cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn watchlist_modal_prefills_focused_dx_station() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::DxHunter;
            let station = cq_dx_station();
            a.dx_stations.insert(station.call_sign.clone(), station);
        }
        r.handle_key_event(key('W')).await.unwrap();
        assert_eq!(app.read().await.watchlist_modal.buffer, "VK9XX");
    }

    // === TX-offset modal (`o` key) =====================================

    /// `o` opens the offset modal and clears the buffer.
    #[tokio::test]
    async fn key_o_opens_offset_modal() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Pre-populate buffer from a hypothetical previous open.
        app.write().await.offset_modal.buffer = "1234".to_string();
        r.handle_key_event(key('o')).await.unwrap();
        let a = app.read().await;
        assert!(a.offset_modal.visible, "modal must be visible after 'o'");
        assert!(a.offset_modal.buffer.is_empty(), "buffer cleared on open");
    }

    /// Valid Hz entry on Enter emits `SetTxOffset{Some(hz)}`, sets Hold mode,
    /// and closes the modal.
    #[tokio::test]
    async fn offset_modal_valid_entry_emits_set_tx_offset() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Open the modal.
        r.handle_key_event(key('o')).await.unwrap();
        assert!(app.read().await.offset_modal.visible);
        // Type "1500".
        for c in "1500".chars() {
            r.handle_key_event(key(c)).await.unwrap();
        }
        // Enter → apply.
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        assert!(!a.offset_modal.visible, "modal closes on valid Enter");
        assert_eq!(a.tx_offset_hold_hz, Some(1500), "local offset set to 1500");
        assert_eq!(
            a.tx_freq_mode,
            pancetta_core::TxFreqMode::Hold,
            "mode flipped to Hold"
        );
        drop(a);
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(TuiCommand::SetTxOffset {
                    offset_hz: Some(1500)
                })
            ),
            "SetTxOffset(Some(1500)) emitted"
        );
    }

    /// Out-of-range entry is rejected; modal stays open with a status message.
    #[tokio::test]
    async fn offset_modal_out_of_range_rejected() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('o')).await.unwrap();
        // Type "100" (below minimum 200).
        for c in "100".chars() {
            r.handle_key_event(key(c)).await.unwrap();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        assert!(a.offset_modal.visible, "modal stays open on bad input");
        assert!(
            a.status_message().contains("Invalid"),
            "status message says invalid"
        );
        drop(a);
        assert!(
            cmd_rx.try_recv().is_err(),
            "no command emitted for out-of-range"
        );
    }

    #[tokio::test]
    async fn offset_modal_operator_boundaries() {
        for input in ["200", "2800", "199", "2801", "abc", "18446744073709551616"] {
            let (mut r, cmd_rx, app) = make_runner().await;
            r.handle_key_event(key('o')).await.unwrap();
            assert!(app.read().await.status_message().contains("200–2800"));
            app.write().await.offset_modal.buffer = input.to_string();
            r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                .await
                .unwrap();
            let a = app.read().await;
            if let Ok(hz @ (200 | 2800)) = input.parse::<u64>() {
                assert!(!a.offset_modal.visible);
                assert_eq!(a.status_message(), format!("TX offset held @ {hz} Hz"));
                assert!(
                    matches!(cmd_rx.try_recv(), Ok(TuiCommand::SetTxOffset { offset_hz: Some(v) }) if v == hz)
                );
            } else {
                assert!(a.offset_modal.visible);
                assert_eq!(
                    a.status_message(),
                    "Invalid offset — enter 200 to 2800 Hz (blank = Auto)"
                );
                assert!(cmd_rx.try_recv().is_err());
            }
        }
    }

    #[tokio::test]
    async fn offset_arrows_clamp_both_ends_and_keep_commands_local() {
        let (mut r, cmd_rx, app) = make_runner().await;
        for (start, key_char, expected) in [
            (200.0, '[', 200.0),
            (200.0, ']', 250.0),
            (2800.0, ']', 2800.0),
            (2800.0, '[', 2750.0),
            (0.0, ']', 200.0),
            (0.0, '[', 200.0),
            (3000.0, ']', 2800.0),
            (3000.0, '[', 2800.0),
        ] {
            app.write().await.tx_frequency_offset = start;
            r.handle_key_event(key(key_char)).await.unwrap();
            assert_eq!(app.read().await.tx_frequency_offset, expected);
            assert!(cmd_rx.try_recv().is_err());
        }
    }

    /// Blank entry on Enter emits `SetTxOffset{None}` (→ Auto) and closes.
    #[tokio::test]
    async fn offset_modal_blank_entry_clears_to_auto() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Set a held offset first.
        app.write().await.tx_offset_hold_hz = Some(1500);
        r.handle_key_event(key('o')).await.unwrap();
        // Enter immediately (empty buffer).
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        assert!(!a.offset_modal.visible, "modal closes on blank Enter");
        assert_eq!(a.tx_offset_hold_hz, None, "offset cleared to None");
        assert_eq!(
            a.tx_freq_mode,
            pancetta_core::TxFreqMode::Auto,
            "mode flipped to Auto"
        );
        drop(a);
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(TuiCommand::SetTxOffset { offset_hz: None })
            ),
            "SetTxOffset(None) emitted"
        );
    }

    /// Esc cancels without emitting a command.
    #[tokio::test]
    async fn offset_modal_esc_cancels() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('o')).await.unwrap();
        for c in "1500".chars() {
            r.handle_key_event(key(c)).await.unwrap();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        assert!(!a.offset_modal.visible, "modal closed on Esc");
        drop(a);
        assert!(cmd_rx.try_recv().is_err(), "Esc must not emit a command");
    }

    // === TX Placement instrument (Task 12: cursor + Enter-park) ========

    /// Builds a 3-slice `PlacementView` fixture for the placement-cursor
    /// tests. Slice index 2 (the one Right-stepping should land on) is
    /// 920 Hz — the offset the Enter-park test expects on the wire.
    fn placement_fixture() -> crate::app::PlacementView {
        crate::app::PlacementView {
            slices: vec![
                crate::app::PlacementSlice {
                    offset_hz: 500.0,
                    score: 90.0,
                    clear_first: true,
                    clear_second: true,
                },
                crate::app::PlacementSlice {
                    offset_hz: 700.0,
                    score: 80.0,
                    clear_first: true,
                    clear_second: false,
                },
                crate::app::PlacementSlice {
                    offset_hz: 920.0,
                    score: 70.0,
                    clear_first: false,
                    clear_second: true,
                },
            ],
            openness: vec![3; 96],
            bin_hz: 25.0,
            range: (200.0, 2600.0),
            received_at: UtcTimestamp::now(),
        }
    }

    /// Left/Right step `placement_cursor` through the ranked BEST list
    /// (index-based) when the TxPlacement panel is focused, saturating at
    /// both ends — NOT the raw TX-offset nudge Left/Right performs for
    /// every other panel.
    #[tokio::test]
    async fn tx_placement_left_right_step_cursor_and_saturate() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::TxPlacement;
            a.apply_placement(placement_fixture());
        }
        assert_eq!(app.read().await.placement_cursor, 0);

        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 1, "Right steps 0->1");

        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 2, "Right steps 1->2");

        // Saturate at the top (3 slices → max index 2).
        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.placement_cursor,
            2,
            "Right saturates at len-1"
        );

        r.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 1, "Left steps 2->1");

        r.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 0, "Left steps 1->0");

        // Saturate at the bottom.
        r.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 0, "Left saturates at 0");
    }

    /// With no placement snapshot loaded, Left/Right on the TxPlacement
    /// panel must not panic (graceful no-op).
    #[tokio::test]
    async fn tx_placement_left_right_no_panic_when_no_placement() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.active_panel = crate::app::ActivePanel::TxPlacement;
        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 0);
    }

    /// Left/Right for every OTHER panel must be completely unaffected —
    /// still the raw TX-offset ±50 Hz nudge (regression guard).
    #[tokio::test]
    async fn tx_placement_cursor_guard_does_not_affect_other_panels() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::BandActivity;
            a.apply_placement(placement_fixture());
        }
        let before = app.read().await.tx_frequency_offset;
        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        assert_eq!(
            a.placement_cursor, 0,
            "cursor untouched outside TxPlacement"
        );
        assert_eq!(
            a.tx_frequency_offset,
            (before + 50.0).min(2800.0),
            "Right still nudges TX offset on Band Activity"
        );
        drop(a);
        // No SetTxOffset command — the raw nudge doesn't touch the modal/park path.
        assert!(cmd_rx.try_recv().is_err());
    }

    /// Enter, with TxPlacement active and a slice at the cursor, parks via
    /// the EXISTING `SetTxOffset` command — not a new TX-offset-setting path.
    #[tokio::test]
    async fn tx_placement_enter_parks_selected_slice_via_set_tx_offset() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::TxPlacement;
            a.apply_placement(placement_fixture());
        }
        // Step to slice index 2 (920 Hz).
        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(app.read().await.placement_cursor, 2);

        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();

        let a = app.read().await;
        assert!(a.parked_since.is_some(), "parked_since stamped");
        assert_eq!(a.tx_offset_hold_hz, Some(920), "held offset set to 920");
        assert_eq!(
            a.tx_freq_mode,
            pancetta_core::TxFreqMode::Hold,
            "mode flipped to Hold"
        );
        assert!(
            a.status_message().contains("Parked at 920 Hz"),
            "status message announces park: {}",
            a.status_message()
        );
        assert!(
            a.status_message().contains('O'),
            "status message includes the O coverage label: {}",
            a.status_message()
        );
        drop(a);
        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(TuiCommand::SetTxOffset {
                    offset_hz: Some(920)
                })
            ),
            "SetTxOffset(Some(920)) emitted via the existing path"
        );
    }

    /// Enter on TxPlacement with an empty slice list is a graceful no-op —
    /// no command, no crash.
    #[tokio::test]
    async fn tx_placement_enter_no_op_when_no_slices() {
        let (mut r, cmd_rx, app) = app_with_empty_placement().await;
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let a = app.read().await;
        assert!(a.parked_since.is_none());
        assert!(a.tx_offset_hold_hz.is_none());
        drop(a);
        assert!(cmd_rx.try_recv().is_err());
    }

    async fn app_with_empty_placement() -> (
        TuiRunner,
        crossbeam_channel::Receiver<TuiCommand>,
        Arc<RwLock<App>>,
    ) {
        let (r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::TxPlacement;
            a.apply_placement(crate::app::PlacementView {
                slices: vec![],
                openness: vec![3; 96],
                bin_hz: 25.0,
                range: (200.0, 2600.0),
                received_at: UtcTimestamp::now(),
            });
        }
        (r, cmd_rx, app)
    }

    /// `parse_hz` unit tests.
    #[test]
    fn parse_hz_accepts_and_rejects() {
        assert_eq!(crate::app::parse_hz("1500"), Some(1500));
        assert_eq!(crate::app::parse_hz("200"), Some(200));
        assert_eq!(crate::app::parse_hz("2900"), Some(2900));
        assert_eq!(crate::app::parse_hz("  1500  "), Some(1500));
        assert_eq!(crate::app::parse_hz(""), None);
        assert_eq!(crate::app::parse_hz("abc"), None);
        assert_eq!(crate::app::parse_hz("-500"), None);
    }

    // === Fox mode (Shift+X) ===

    /// `Shift+X` must emit `ToggleFoxMode` to the coordinator AND optimistically
    /// flip `app.fox_mode` for immediate chip feedback — mirrors the `a`
    /// (ToggleAutonomous) pattern.
    #[tokio::test]
    async fn key_shift_x_emits_toggle_fox_mode_and_flips_local_state() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Fox mode starts off.
        assert!(!app.read().await.fox_mode, "fox_mode must start false");
        r.handle_key_event(key_shift('X')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::ToggleFoxMode)),
            "Shift+X must emit ToggleFoxMode"
        );
        assert!(
            app.read().await.fox_mode,
            "Shift+X must flip fox_mode to true optimistically"
        );
    }

    /// Pressing `Shift+X` again toggles Fox mode back off.
    #[tokio::test]
    async fn key_shift_x_twice_returns_fox_mode_to_false() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key_shift('X')).await.unwrap();
        let _ = cmd_rx.try_recv();
        r.handle_key_event(key_shift('X')).await.unwrap();
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::ToggleFoxMode)),
            "second Shift+X must also emit ToggleFoxMode"
        );
        assert!(
            !app.read().await.fox_mode,
            "fox_mode must return to false after second Shift+X"
        );
    }

    /// Lowercase `x` must NOT emit ToggleFoxMode — it is bound to ClearMessages.
    #[tokio::test]
    async fn key_lowercase_x_does_not_emit_toggle_fox_mode() {
        let (mut r, cmd_rx, _app) = make_runner().await;
        r.handle_key_event(key('x')).await.unwrap();
        let cmd = cmd_rx.try_recv();
        assert!(
            !matches!(cmd, Ok(TuiCommand::ToggleFoxMode)),
            "lowercase x must not emit ToggleFoxMode (got {:?})",
            cmd
        );
    }

    // ── FoxModeUpdate authoritative echo (Fix 2) ─────────────────────────────

    /// `FoxModeUpdate { on: true }` must set `app.fox_mode = true` — the
    /// coordinator's successful-engage echo drives the chip authoritatively.
    #[tokio::test]
    async fn fox_mode_update_on_sets_flag() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Start false.
        assert!(!app.read().await.fox_mode, "fox_mode must start false");
        r.handle_message(TuiMessage::FoxModeUpdate { on: true })
            .await
            .unwrap();
        assert!(
            app.read().await.fox_mode,
            "FoxModeUpdate{{on:true}} must set fox_mode=true"
        );
    }

    /// `FoxModeUpdate { on: false }` must set `app.fox_mode = false` — mirrors
    /// the refused-engage or disengage path from the coordinator.
    #[tokio::test]
    async fn fox_mode_update_off_clears_flag() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Pre-set to true to confirm it gets cleared.
        app.write().await.fox_mode = true;
        r.handle_message(TuiMessage::FoxModeUpdate { on: false })
            .await
            .unwrap();
        assert!(
            !app.read().await.fox_mode,
            "FoxModeUpdate{{on:false}} must clear fox_mode"
        );
    }

    /// A successful `ModeUpdate` echo (Shift+M, e.g. FT8 -> FT4) must clear
    /// Band Activity / DX Hunter, mirroring the clear a band change already
    /// does — the old mode's decodes are meaningless frame geometry once the
    /// new mode is active. Regression for an operator-reported bug (2026-07-05):
    /// stale FT8 stations kept showing in the lists after switching to FT4.
    #[tokio::test]
    async fn mode_update_clears_live_decode_lists() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        let stale = DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14_074_000.0,
            mode: "FT8".to_string(),
            snr: -5,
            delta_time: 0.0,
            delta_freq: 1500.0,
            call_sign: Some("AA1AA".to_string()),
            grid_square: None,
            message: "CQ AA1AA FN42".to_string(),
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
        };
        app.write().await.add_decoded_message(stale).await.unwrap();
        assert!(!app.read().await.decoded_messages.is_empty());
        assert!(!app.read().await.dx_stations.is_empty());

        r.handle_message(TuiMessage::ModeUpdate {
            mode: "FT4".to_string(),
            dial_seq: 0,
        })
        .await
        .unwrap();

        assert!(
            app.read().await.decoded_messages.is_empty(),
            "stale FT8 decodes must be cleared on mode switch to FT4"
        );
        assert!(
            app.read().await.dx_stations.is_empty(),
            "stale FT8 DX Hunter entries must be cleared on mode switch to FT4"
        );
    }

    /// Optimistic Shift+X flip followed by a refused-engage echo
    /// (`FoxModeUpdate { on: false }`) must result in `fox_mode = false`.
    /// This is the desync fix: before Fix 2 the chip stayed stuck on true.
    #[tokio::test]
    async fn refused_engage_echo_corrects_optimistic_flip() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        // Simulate Shift+X: optimistic flip to true.
        r.handle_key_event(key_shift('X')).await.unwrap();
        assert!(
            app.read().await.fox_mode,
            "after Shift+X, fox_mode should be true (optimistic)"
        );
        // Coordinator refuses and echoes FoxModeUpdate{on:false}.
        r.handle_message(TuiMessage::FoxModeUpdate { on: false })
            .await
            .unwrap();
        assert!(
            !app.read().await.fox_mode,
            "after refused-engage echo, fox_mode must be false (corrected)"
        );
    }

    /// Suggest-never-auto-switch (spec §1): `FoxModeUpdate { on: true }`
    /// while the operator is on Operate must NOT change the active view —
    /// only hint that `v` is available.
    #[tokio::test]
    async fn fox_mode_on_hints_run_view_without_switching() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        app.write().await.active_view = crate::view::ActiveView::Operate;
        r.handle_message(TuiMessage::FoxModeUpdate { on: true })
            .await
            .unwrap();
        let a = app.read().await;
        assert_eq!(
            a.active_view,
            crate::view::ActiveView::Operate,
            "FoxModeUpdate must never auto-switch the operator's view"
        );
        assert!(
            a.status_message().contains("press v"),
            "expected a hint to press v, got: {}",
            a.status_message()
        );
    }

    /// Task 3: Space acts on the operator's GLOBAL focus
    /// (`App::focused_callsign()`), not a hardcoded per-panel cursor. Pin
    /// focus to a CQing station via the DX Hunter panel, press Space, and
    /// confirm the resulting `CallStation` targets that pinned callsign.
    #[tokio::test]
    async fn space_targets_the_dx_hunter_pinned_focus() {
        use pancetta_core::time::UtcTimestamp;
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::DxHunter;
            // Inject a pure-CQer DX station directly into dx_stations so
            // displayed_dx_stations() returns it (never directed at us, so
            // Space resolves to SpaceAction::Call, not Reply).
            a.dx_stations.insert(
                "VK9XX".to_string(),
                crate::app::DxStation {
                    call_sign: "VK9XX".to_string(),
                    grid_square: Some("QH30".to_string()),
                    grid_origin: None,
                    frequency: 14.074,
                    band: None,
                    mode: "FT8".to_string(),
                    last_seen: UtcTimestamp::now(),
                    snr: -10,
                    distance: None,
                    bearing: None,
                    worked_before: false,
                    needed: true,
                    atno: false,
                    band_needed: false,
                    priority_score: 800,
                    local_rank: None,
                    network_rank: None,
                    source: crate::app::SpotSource::Local,
                    entity_name: None,
                    offline_entity: pancetta_core::dxcc::entity_for_callsign("VK9XX"),
                    rarity_tier: None,
                    reporter_count: None,
                    is_notable: false,
                    notable_type: None,
                    confidence: None,
                    best_snr_network: None,
                    last_seen_network: None,
                    audio_offset_hz: Some(750),
                    slot_parity: Some(pancetta_core::slot::SlotParity::Even),
                    spot_rf_hz: None,
                    watchlisted: false,
                    pinned: false,
                },
            );
            a.dx_hunter_scroll = 0;
            // Pin the focus (mirrors what a deliberate cursor move does).
            a.clamp_dx_hunter_selection();
            assert_eq!(a.focused_callsign().as_deref(), Some("VK9XX"));
        }
        r.handle_key_event(key(' ')).await.unwrap();
        match cmd_rx.try_recv() {
            Ok(TuiCommand::CallStation {
                callsign,
                frequency,
                dx_parity,
            }) => {
                assert_eq!(callsign, "VK9XX");
                assert_eq!(frequency, 750);
                assert_eq!(dx_parity, Some(pancetta_core::slot::SlotParity::Even));
            }
            other => panic!("Expected CallStation, got {:?}", other),
        }
    }

    /// PAN-287: put one DX-cluster spot (production `add_dx_spot` path) on
    /// the DX Hunter and focus it.
    async fn focus_cluster_spot(app: &Arc<RwLock<App>>, call: &str, rf_hz: f64) {
        let mut a = app.write().await;
        a.active_panel = crate::app::ActivePanel::DxHunter;
        a.add_dx_spot(
            call.to_string(),
            rf_hz,
            pancetta_core::Band::from_frequency(rf_hz.round() as u64),
            "FT8".to_string(),
            0,
            false,
            true,
            false,
            false,
        );
        a.dx_hunter_scroll = 0;
        a.clamp_dx_hunter_selection();
        assert_eq!(a.focused_callsign().as_deref(), Some(call));
    }

    /// PAN-287 scenario 1: Space on a network spot sends `CallNetworkSpot`
    /// with the spot's dial and derived offset, not `CallStation` at 1500 Hz.
    #[tokio::test]
    async fn space_on_network_spot_sends_call_network_spot() {
        let (mut r, cmd_rx, app) = make_runner().await;
        focus_cluster_spot(&app, "ZL1ABC", 14_075_210.0).await;
        r.handle_key_event(key(' ')).await.unwrap();
        match cmd_rx.try_recv() {
            Ok(TuiCommand::CallNetworkSpot {
                callsign,
                band,
                dial_hz,
                audio_offset_hz,
            }) => {
                assert_eq!(callsign, "ZL1ABC");
                assert_eq!(band, "20M");
                assert_eq!(dial_hz, 14_074_000);
                assert_eq!(audio_offset_hz, Some(1210));
            }
            other => panic!("Expected CallNetworkSpot, got {:?}", other),
        }
        assert_eq!(
            app.read().await.status_message(),
            "Calling ZL1ABC — 20M 14.074 MHz @ 1210 Hz..."
        );
    }

    /// PAN-287 scenario 2: a dial-only spot says the allocator picks.
    #[tokio::test]
    async fn space_on_dial_only_spot_status_says_auto_offset() {
        let (mut r, cmd_rx, app) = make_runner().await;
        focus_cluster_spot(&app, "ZL1ABC", 14_074_000.0).await;
        r.handle_key_event(key(' ')).await.unwrap();
        match cmd_rx.try_recv() {
            Ok(TuiCommand::CallNetworkSpot {
                audio_offset_hz, ..
            }) => assert_eq!(audio_offset_hz, None),
            other => panic!("Expected CallNetworkSpot, got {:?}", other),
        }
        assert_eq!(
            app.read().await.status_message(),
            "Calling ZL1ABC — 20M 14.074 MHz @ auto offset..."
        );
    }

    /// PAN-287: a spot that can't be called in the active mode sends nothing
    /// and explains why.
    #[tokio::test]
    async fn space_on_refused_spot_sends_nothing() {
        let (mut r, cmd_rx, app) = make_runner().await;
        focus_cluster_spot(&app, "ZL1ABC", 14_025_000.0).await;
        r.handle_key_event(key(' ')).await.unwrap();
        assert!(
            cmd_rx.try_recv().is_err(),
            "a refused spot sends no command"
        );
        assert_eq!(
            app.read().await.status_message(),
            "Can't call ZL1ABC — spot 14.0250 MHz is not on the 20M FT8 sub-band"
        );
    }

    /// PAN-287: the coordinator's `SpotQsy` moves the TUI's band.
    #[tokio::test]
    async fn spot_qsy_message_applies_band() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            let forty = a
                .config
                .bands
                .bands
                .iter()
                .position(|b| b.name == "40M")
                .unwrap();
            a.current_band_index = forty;
            a.station_info.operating_frequency = 7.074;
        }
        r.handle_message(TuiMessage::SpotQsy {
            dial_hz: 14_074_000,
        })
        .await
        .unwrap();
        let a = app.read().await;
        assert_eq!(a.config.bands.bands[a.current_band_index].name, "20M");
        assert_eq!(a.station_info.operating_frequency, 14.074);
    }

    /// Task 3's actual behavior change: `resolve_space_action` used to key
    /// off `get_selected_station()`, which only resolves a callsign for
    /// BandActivity/DxHunter/Callers — Space was a silent no-op on the QSO
    /// Status panel. Routed through the global `focused_callsign()`, Space
    /// now also works from the QSO Status panel (via the Reply branch —
    /// see `space_replies_for_an_engaged_qso_status_station_with_pending_reply`
    /// below; the bare Call branch is blocked for an engaged station, see
    /// `space_blocks_call_for_an_already_engaged_qso_status_station`).
    ///
    /// Fix round 1 (TX-safety regression found in review): `get_selected_station()`
    /// has NO arm for `ActivePanel::QsoStatus`, so its filter in the Call-branch
    /// fallback always fell through to the disconnected `(1500, None)` default,
    /// discarding the real frequency/parity of a station already being worked.
    ///
    /// Fix round 2 (operator-confirmed 2026-07-03): stepping back further,
    /// Space should never re-initiate/supersede an already-**engaged**
    /// station at all — the QSO Status panel's `focused_callsign()` always
    /// resolves to a live `active_qsos` entry, so this scenario (no pending
    /// directed-at-us reply) now must be BLOCKED, not answered with a
    /// (correctly-frequencied) `Call`. This supersedes fix round 1's test of
    /// the same name/shape; see `space_blocks_call_for_an_already_engaged_qso_status_station`.
    #[tokio::test]
    async fn space_blocks_call_for_an_already_engaged_qso_status_station() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::QsoStatus;
            a.apply_active_qsos(
                vec![crate::app::ActiveQsoBanner {
                    their_callsign: "JA1ABC".to_string(),
                    state: "wait rpt".to_string(),
                    started_at: UtcTimestamp::now(),
                    frequency_hz: 1234.0,
                    tx_parity: Some(pancetta_core::slot::SlotParity::Odd),
                    last_tx_text: None,
                    last_tx_at: None,
                    last_rx_text: None,
                    last_rx_at: None,
                    snr_rx: None,
                    report_sent: None,
                    report_received: None,
                    exchange_count: 1,
                    qso_id: "ja1abc-id".to_string(),
                    initiated_by: "Manual".to_string(),
                    ladder_labels: Vec::new(),
                    ladder_ours: Vec::new(),
                    ladder_index: 0,
                    now_line: String::new(),
                    next_line: String::new(),
                    call_count: 0,
                    max_calls: 0,
                    watchdog_deadline: None,
                    dx_last_activity: None,
                    hound: false,
                    pending_freq_drift_hz: None,
                    pending_freq_drift_since: None,
                }],
                Vec::new(),
            );
            a.qso_cursor = 0;
            assert_eq!(a.focused_callsign().as_deref(), Some("JA1ABC"));
            // No decode directed-at-us from JA1ABC is on record, so the only
            // pre-round-2 option was Call/supersede — now blocked.
            assert!(a.last_directed_at_us_from("JA1ABC").is_none());
            assert!(a.is_engaged("JA1ABC"));
        }
        r.handle_key_event(key(' ')).await.unwrap();
        // No TuiCommand at all — NOT a Call/supersede of the live QSO.
        assert!(
            cmd_rx.try_recv().is_err(),
            "Space must not send any command for an already-engaged station \
             with no pending directed-at-us reply"
        );
        let a = app.read().await;
        assert_eq!(
            a.status_message(),
            "JA1ABC already has an active QSO — cancel it first"
        );
    }

    /// Sibling of the above: an engaged station (live `active_qsos` entry)
    /// that HAS most-recently sent us something directed-at-us must still
    /// get a `Reply` from Space — the block only narrows the `Call`
    /// (fresh-initiation/supersede) branch, never the ordinary reply-in-an-
    /// existing-exchange path (the whole point of the Task 3 feature).
    #[tokio::test]
    async fn space_replies_for_an_engaged_qso_status_station_with_pending_reply() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut a = app.write().await;
            a.active_panel = crate::app::ActivePanel::QsoStatus;
            a.apply_active_qsos(
                vec![crate::app::ActiveQsoBanner {
                    their_callsign: "G8KHF".to_string(),
                    state: "wait rpt".to_string(),
                    started_at: UtcTimestamp::now(),
                    frequency_hz: 2222.0,
                    tx_parity: None,
                    last_tx_text: None,
                    last_tx_at: None,
                    last_rx_text: None,
                    last_rx_at: None,
                    snr_rx: None,
                    report_sent: None,
                    report_received: None,
                    exchange_count: 1,
                    qso_id: "g8khf-id".to_string(),
                    initiated_by: "Manual".to_string(),
                    ladder_labels: Vec::new(),
                    ladder_ours: Vec::new(),
                    ladder_index: 0,
                    now_line: String::new(),
                    next_line: String::new(),
                    call_count: 0,
                    max_calls: 0,
                    watchdog_deadline: None,
                    dx_last_activity: None,
                    hound: false,
                    pending_freq_drift_hz: None,
                    pending_freq_drift_since: None,
                }],
                Vec::new(),
            );
            a.qso_cursor = 0;
            // G8KHF most-recently sent us an RR73 directed at us — the Reply
            // branch must fire (Space → our 73), never the blocked Call branch.
            a.decoded_messages
                .push_back(crate::app::DecodedMessageView {
                    timestamp: UtcTimestamp::now(),
                    frequency: 14_074_000.0,
                    mode: "FT8".to_string(),
                    snr: -8,
                    delta_time: 0.0,
                    delta_freq: 2222.0,
                    call_sign: Some("G8KHF".to_string()),
                    grid_square: None,
                    message: "K5ARH G8KHF RR73".to_string(),
                    distance: None,
                    bearing: None,
                    slot_parity: Some(pancetta_core::slot::SlotParity::Even),
                    is_directed_at_us: true,
                    worked_before: false,
                    needed: false,
                    atno: false,
                    band_needed: false,
                    priority_score: None,
                    priority_factors: None,
                    is_own_tx: false,
                    external: false,
                });
            assert_eq!(a.focused_callsign().as_deref(), Some("G8KHF"));
            assert!(a.is_engaged("G8KHF"));
            assert!(a.last_directed_at_us_from("G8KHF").is_some());
        }
        r.handle_key_event(key(' ')).await.unwrap();
        match cmd_rx.try_recv() {
            Ok(TuiCommand::RespondToCaller {
                callsign,
                frequency,
                dx_parity,
                ..
            }) => {
                assert_eq!(callsign, "G8KHF");
                assert_eq!(frequency, 2222);
                assert_eq!(dx_parity, Some(pancetta_core::slot::SlotParity::Even));
            }
            other => panic!("Expected RespondToCaller targeting G8KHF, got {:?}", other),
        }
    }

    /// I-2b fix (PAN-59 final review): pressing Enter with no port
    /// selected (no ports enumerated at all) must refuse to submit --
    /// otherwise it would persist `port = ""` into
    /// ~/.pancetta/pancetta.toml, destroying whatever was previously
    /// configured there.
    #[tokio::test]
    async fn rig_modal_enter_with_no_port_refuses_to_submit() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            app.rig_selection.available_ports.clear();
            app.rig_selection.selected_port_idx = 0;
            app.rig_selection.model = "FTdx10".to_string();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();

        assert!(
            cmd_rx.try_recv().is_err(),
            "no SelectRig command should be sent when no port is selected"
        );
        let app = app.read().await;
        assert!(
            app.rig_selection.visible,
            "the modal must stay open when the submission is refused"
        );
        assert!(app.status_message().contains("No port selected"));
    }

    /// I-3 fix (PAN-59 final review): Esc after an abandoned edit must
    /// restore the modal's committed values, so a LATER `i`+Enter cycle
    /// applies the ORIGINAL values, not the abandoned garbage.
    #[tokio::test]
    async fn rig_modal_esc_then_reopen_and_enter_applies_original_values_not_abandoned_edit() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.model = "FTdx10".to_string();
            app.rig_selection.available_ports = vec!["/dev/ttyUSB0".to_string()];
            app.rig_selection.selected_port_idx = 0;
        }

        // Open the modal (snapshots the committed baseline).
        r.handle_key_event(key('i')).await.unwrap();
        assert!(app.read().await.rig_selection.visible);

        // Type garbage into the Model field (active_field defaults to
        // Model on open), then abandon the edit with Esc.
        r.handle_key_event(key('X')).await.unwrap();
        r.handle_key_event(key('X')).await.unwrap();
        assert_eq!(app.read().await.rig_selection.model, "FTdx10XX");
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.read().await.rig_selection.visible);
        assert_eq!(
            app.read().await.rig_selection.model,
            "FTdx10",
            "Esc must restore the model field, not leave the abandoned edit sitting in state"
        );

        // Reopen and submit with no further edits -- must apply the
        // ORIGINAL value, not the abandoned "FTdx10XX".
        r.handle_key_event(key('i')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let cmds: Vec<TuiCommand> = cmd_rx.try_iter().collect();
        match cmds.as_slice() {
            [TuiCommand::RequestRigConfig, TuiCommand::RequestRigConfig, TuiCommand::SelectRig { model, .. }] =>
            {
                assert_eq!(
                    model, "FTdx10",
                    "a later, unrelated Enter must never apply an abandoned edit from a \
                     prior cancelled session"
                );
            }
            other => panic!(
                "expected two RequestRigConfig then SelectRig, got {:?}",
                other
            ),
        }
    }

    /// A `RigConfigUpdate` as the coordinator's refresh sends it (PAN-60):
    /// 38400 baud, CAT PTT, no bookmarks, read before any `SelectRig`.
    fn rig_config_update(ports: &[&str], model: &str, current_port: &str) -> TuiMessage {
        rig_config_update_after(0, ports, model, current_port)
    }

    /// `rig_config_update`, read after the coordinator handled
    /// `select_seq` `SelectRig` commands.
    fn rig_config_update_after(
        select_seq: u64,
        ports: &[&str],
        model: &str,
        current_port: &str,
    ) -> TuiMessage {
        TuiMessage::RigConfigUpdate {
            available_ports: ports.iter().map(|p| p.to_string()).collect(),
            current_model: model.to_string(),
            current_port: current_port.to_string(),
            current_baud_rate: 38400,
            current_ptt_method: pancetta_config::rig::PttMethod::Cat,
            bookmarks: vec![],
            select_seq,
        }
    }

    /// PAN-60: opening the rig picker asks the coordinator to re-enumerate
    /// serial ports, exactly once per open.
    #[tokio::test]
    async fn i_opens_rig_picker_and_requests_a_fresh_rig_config() {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_key_event(key('i')).await.unwrap();

        assert!(app.read().await.rig_selection.visible);
        assert!(
            matches!(cmd_rx.try_recv(), Ok(TuiCommand::RequestRigConfig)),
            "opening the rig picker must request a fresh rig config"
        );
        assert!(
            cmd_rx.try_recv().is_err(),
            "one open must send exactly one RequestRigConfig"
        );
    }

    /// PAN-60: inside the open picker `i` is a Model character, not an
    /// open, so it must not request again.
    #[tokio::test]
    async fn typing_i_into_the_open_rig_picker_does_not_request_again() {
        let (mut r, cmd_rx, app) = make_runner().await;
        app.write().await.rig_selection.model = "FTdx10".to_string();
        r.handle_key_event(key('i')).await.unwrap();
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(TuiCommand::RequestRigConfig)
        ));

        r.handle_key_event(key('i')).await.unwrap();

        assert_eq!(app.read().await.rig_selection.model, "FTdx10i");
        assert!(
            cmd_rx.try_recv().is_err(),
            "typing `i` into the open picker must not request another refresh"
        );
    }

    /// PAN-60, the ticket's scenario: a rig plugged in after startup is
    /// unreachable until the refresh sent on open lands, then Down reaches
    /// its port and Enter applies it.
    #[tokio::test]
    async fn rig_picker_reaches_a_port_plugged_in_after_startup() {
        let (mut r, cmd_rx, app) = make_runner().await;
        // Startup push: only the original rig's port exists.
        r.handle_message(rig_config_update(
            &["/dev/ttyUSB0"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();

        r.handle_key_event(key('i')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.rig_selection.selected_port(),
            "/dev/ttyUSB0",
            "before the refresh lands, the new rig's port is not in the list"
        );

        // The refresh `i` asked for lands, listing the newly plugged-in rig.
        r.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_message(rig_config_update(
            &["/dev/ttyUSB0", "/dev/ttyUSB1"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.read().await.rig_selection.selected_port(),
            "/dev/ttyUSB1",
            "after the refresh, Down must reach the newly plugged-in rig's port"
        );

        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let cmds: Vec<TuiCommand> = cmd_rx.try_iter().collect();
        match cmds.as_slice() {
            [TuiCommand::RequestRigConfig, TuiCommand::SelectRig { port, .. }] => {
                assert_eq!(port, "/dev/ttyUSB1");
            }
            other => panic!("expected RequestRigConfig then SelectRig, got {:?}", other),
        }
    }

    /// PAN-60: the refresh lands asynchronously, so an operator who starts
    /// typing the moment the picker opens must not have the edit wiped by
    /// it -- and Esc must still restore the values the picker opened with.
    #[tokio::test]
    async fn rig_config_refresh_landing_mid_edit_keeps_the_edit() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(rig_config_update(
            &["/dev/ttyUSB0", "/dev/ttyUSB1"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();

        r.handle_key_event(key('i')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(key('X')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        {
            let app = app.read().await;
            assert_eq!(app.rig_selection.model, "FTdx1X");
            assert_eq!(app.rig_selection.selected_port(), "/dev/ttyUSB1");
        }

        r.handle_message(rig_config_update(
            &["/dev/ttyACM0", "/dev/ttyUSB0", "/dev/ttyUSB1"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();
        {
            let app = app.read().await;
            assert_eq!(
                app.rig_selection.model, "FTdx1X",
                "a refresh landing mid-edit must not wipe the typed model"
            );
            assert_eq!(
                app.rig_selection.selected_port(),
                "/dev/ttyUSB1",
                "a refresh landing mid-edit must not move the chosen port"
            );
        }

        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        let app = app.read().await;
        assert_eq!(app.rig_selection.model, "FTdx10");
        assert_eq!(
            app.rig_selection.selected_port(),
            "/dev/ttyUSB0",
            "Esc must restore the port the picker opened with, even after the refresh \
             moved it to a new index"
        );
    }

    /// PAN-60 review: the refresh `i` asked for can be read before Enter's
    /// `SelectRig` reaches the coordinator, and drained after the picker has
    /// closed or, behind a backlog of decodes, after it has reopened. It must
    /// not overwrite the just-submitted rig, or Enter on the reopened picker
    /// would re-apply the old one.
    async fn stale_refresh_keeps_the_submitted_rig(land_after_reopen: bool) {
        let (mut r, cmd_rx, app) = make_runner().await;
        r.handle_message(rig_config_update(
            &["/dev/ttyUSB0", "/dev/ttyUSB1"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();

        r.handle_key_event(key('i')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(key('X')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        if land_after_reopen {
            r.handle_key_event(key('i')).await.unwrap();
        }

        // Read before the coordinator handled the SelectRig.
        r.handle_message(rig_config_update(
            &["/dev/ttyACM0", "/dev/ttyUSB0", "/dev/ttyUSB1"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();
        {
            let app = app.read().await;
            assert_eq!(
                app.rig_selection.model, "FTdx1X",
                "a refresh read before the submit must not revert the submitted model"
            );
            assert_eq!(
                app.rig_selection.selected_port(),
                "/dev/ttyUSB1",
                "a refresh read before the submit must not revert the submitted port"
            );
            assert_eq!(
                app.rig_selection.available_ports,
                vec!["/dev/ttyACM0", "/dev/ttyUSB0", "/dev/ttyUSB1"],
                "the refreshed port list is still taken"
            );
        }

        if !land_after_reopen {
            r.handle_key_event(key('i')).await.unwrap();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let cmds: Vec<TuiCommand> = cmd_rx.try_iter().collect();
        match cmds.as_slice() {
            [TuiCommand::RequestRigConfig, TuiCommand::SelectRig {
                model: m1,
                port: p1,
                ..
            }, TuiCommand::RequestRigConfig, TuiCommand::SelectRig {
                model: m2,
                port: p2,
                ..
            }] => {
                assert_eq!((m1.as_str(), p1.as_str()), ("FTdx1X", "/dev/ttyUSB1"));
                assert_eq!(
                    (m2.as_str(), p2.as_str()),
                    ("FTdx1X", "/dev/ttyUSB1"),
                    "Enter on the reopened picker must re-apply the submitted rig, not the stale one"
                );
            }
            other => panic!(
                "expected RequestRigConfig, SelectRig, RequestRigConfig, SelectRig; got {:?}",
                other
            ),
        }
    }

    #[tokio::test]
    async fn rig_config_refresh_landing_after_enter_keeps_the_submitted_rig() {
        stale_refresh_keeps_the_submitted_rig(false).await;
    }

    #[tokio::test]
    async fn rig_config_refresh_landing_after_reopen_keeps_the_submitted_rig() {
        stale_refresh_keeps_the_submitted_rig(true).await;
    }

    /// PAN-60 (folds in the PAN-59 "no re-push after a switch" finding):
    /// Enter commits the form locally whether or not the coordinator
    /// accepts it, so after a refused switch the reopened picker must take
    /// the refresh's configured model rather than keep the refused one.
    #[tokio::test]
    async fn rig_picker_reopen_adopts_the_configured_model_after_a_refused_switch() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        r.handle_message(rig_config_update(
            &["/dev/ttyUSB0"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();

        r.handle_key_event(key('i')).await.unwrap();
        r.handle_key_event(key('X')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(key('i')).await.unwrap();
        assert_eq!(app.read().await.rig_selection.model, "FTdx10X");

        // The coordinator refused the unknown model, so config still holds
        // FTdx10 and the refresh, read after it handled that SelectRig, says so.
        r.handle_message(rig_config_update_after(
            1,
            &["/dev/ttyUSB0"],
            "FTdx10",
            "/dev/ttyUSB0",
        ))
        .await
        .unwrap();
        assert_eq!(
            app.read().await.rig_selection.model,
            "FTdx10",
            "an untouched reopened picker must show the model the coordinator holds"
        );
    }

    #[tokio::test]
    async fn rig_modal_b_opens_bookmark_overlay_and_enter_loads_without_applying() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            // F(2)/F(3) never collide with the Model-field printable-char
            // guard (they're not KeyCode::Char at all), so active_field no
            // longer needs to dodge RigField::Model here. Left off Model
            // anyway since it's harmless and matches the other tests below.
            app.rig_selection.active_field = crate::app::RigField::Ptt;
            app.rig_selection.available_ports = vec!["/dev/ttyUSB0".to_string()];
            app.rig_selection.bookmarks = vec![pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::Cat,
            }];
        }

        r.handle_key_event(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(app.read().await.rig_selection.bookmark_overlay_visible);

        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();

        let app = app.read().await;
        assert!(
            !app.rig_selection.bookmark_overlay_visible,
            "Enter must close the overlay"
        );
        assert_eq!(app.rig_selection.model, "FTdx10", "must load into the form");
        assert!(
            cmd_rx.try_recv().is_err(),
            "loading a bookmark must never send SelectRig itself"
        );
    }

    #[tokio::test]
    async fn rig_modal_b_overlay_esc_cancels_without_loading() {
        let (mut r, _cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            // See the comment in rig_modal_b_opens_bookmark_overlay_...
            // above: F(2) never collides with Model-field text entry, but
            // active_field is kept off Model here anyway for consistency.
            app.rig_selection.active_field = crate::app::RigField::Ptt;
            app.rig_selection.model = "Original".to_string();
            app.rig_selection.bookmarks = vec![pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }];
        }
        r.handle_key_event(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();

        let app = app.read().await;
        assert!(!app.rig_selection.bookmark_overlay_visible);
        assert!(
            app.rig_selection.visible,
            "Esc on the overlay must return to the form, not close the whole modal"
        );
        assert_eq!(
            app.rig_selection.model, "Original",
            "must not have loaded anything"
        );
    }

    #[tokio::test]
    async fn rig_modal_b_overlay_x_sends_delete_rig_bookmark() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            // See the comment in rig_modal_b_opens_bookmark_overlay_...
            // above: F(2) never collides with Model-field text entry, but
            // active_field is kept off Model here anyway for consistency.
            app.rig_selection.active_field = crate::app::RigField::Ptt;
            app.rig_selection.bookmarks = vec![pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }];
        }
        r.handle_key_event(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(key('x')).await.unwrap();

        match cmd_rx.try_recv() {
            Ok(TuiCommand::DeleteRigBookmark { name }) => assert_eq!(name, "Shack"),
            other => panic!("expected DeleteRigBookmark, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn rig_modal_s_opens_name_input_and_enter_sends_save_rig_bookmark() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            app.rig_selection.active_field = crate::app::RigField::Ptt;
            app.rig_selection.model = "FTdx10".to_string();
            app.rig_selection.available_ports = vec!["/dev/ttyUSB0".to_string()];
        }

        r.handle_key_event(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(app.read().await.rig_selection.naming_bookmark);

        r.handle_key_event(key('S')).await.unwrap();
        r.handle_key_event(key('K')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();

        assert!(!app.read().await.rig_selection.naming_bookmark);
        match cmd_rx.try_recv() {
            Ok(TuiCommand::SaveRigBookmark { name, model, .. }) => {
                assert_eq!(name, "SK");
                assert_eq!(model, "FTdx10");
            }
            other => panic!("expected SaveRigBookmark, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn rig_modal_s_name_input_enter_with_empty_name_refuses() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            // See the comment in rig_modal_b_opens_bookmark_overlay_...
            // above: F(3) never collides with Model-field text entry, but
            // active_field is kept off Model here anyway for consistency.
            app.rig_selection.active_field = crate::app::RigField::Ptt;
        }
        r.handle_key_event(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();

        assert!(
            app.read().await.rig_selection.naming_bookmark,
            "must stay open on an empty name"
        );
        assert!(cmd_rx.try_recv().is_err());
    }

    /// Fix 4 (PAN-61 final review): saving a bookmark with no port
    /// selected (e.g. no ports were enumerated) must be refused, mirroring
    /// the I-2b guard already in place on the main form's Enter key --
    /// otherwise the saved bookmark's empty `port` silently preselects
    /// whatever device happens to be first in `available_ports` on a
    /// later load.
    #[tokio::test]
    async fn rig_modal_s_name_input_enter_with_empty_port_refuses() {
        let (mut r, cmd_rx, app) = make_runner().await;
        {
            let mut app = app.write().await;
            app.rig_selection.visible = true;
            app.rig_selection.active_field = crate::app::RigField::Ptt;
            // No ports enumerated -- selected_port() returns "".
            app.rig_selection.available_ports = Vec::new();
        }
        r.handle_key_event(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE))
            .await
            .unwrap();
        r.handle_key_event(key('S')).await.unwrap();
        r.handle_key_event(key('K')).await.unwrap();
        r.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();

        assert!(
            app.read().await.rig_selection.naming_bookmark,
            "must stay open when no port is selected"
        );
        assert!(cmd_rx.try_recv().is_err());
    }
    #[tokio::test]
    async fn g_saves_receive_gain_preset() {
        let (mut runner, commands, app) = make_runner().await;
        app.write().await.station_info.operating_frequency = 21.074;
        runner.handle_key_event(key('G')).await.unwrap();
        assert!(matches!(
            commands.try_recv(),
            Ok(TuiCommand::SaveReceiveGainPreset)
        ));
        assert_eq!(app.read().await.status_message(), "Saving 15m gain preset…");
        assert!(crate::keymap::KEYBINDINGS
            .iter()
            .any(|binding| binding.key == "G" && binding.action.contains("save gain preset")));
    }

    #[tokio::test]
    async fn g_does_not_save_while_rig_or_help_overlay_is_open() {
        let (mut runner, commands, app) = make_runner().await;
        app.write().await.rig_selection.visible = true;
        runner.handle_key_event(key('G')).await.unwrap();
        assert!(!commands
            .try_iter()
            .any(|cmd| matches!(cmd, TuiCommand::SaveReceiveGainPreset)));
        {
            let mut state = app.write().await;
            state.rig_selection.naming_bookmark = true;
        }
        runner.handle_key_event(key('G')).await.unwrap();
        assert_eq!(app.read().await.rig_selection.bookmark_name_input, "G");
        assert!(!commands
            .try_iter()
            .any(|cmd| matches!(cmd, TuiCommand::SaveReceiveGainPreset)));
        {
            let mut state = app.write().await;
            state.rig_selection.naming_bookmark = false;
            state.rig_selection.visible = false;
            state.help_visible = true;
        }
        runner.handle_key_event(key('G')).await.unwrap();
        assert!(!commands
            .try_iter()
            .any(|cmd| matches!(cmd, TuiCommand::SaveReceiveGainPreset)));
    }
}

#[cfg(test)]
mod pan_59_command_tests {
    use super::*;

    #[test]
    fn select_rig_command_round_trips_all_four_fields() {
        let cmd = TuiCommand::SelectRig {
            model: "IC-7300".to_string(),
            port: "/dev/ttyUSB1".to_string(),
            baud_rate: 38400,
            ptt_method: pancetta_config::rig::PttMethod::SerialRts,
        };
        match cmd {
            TuiCommand::SelectRig {
                model,
                port,
                baud_rate,
                ptt_method,
            } => {
                assert_eq!(model, "IC-7300");
                assert_eq!(port, "/dev/ttyUSB1");
                assert_eq!(baud_rate, 38400);
                assert_eq!(ptt_method, pancetta_config::rig::PttMethod::SerialRts);
            }
            _ => panic!("expected SelectRig"),
        }
    }

    #[test]
    fn rig_config_update_message_carries_ports_and_current_values() {
        let msg = TuiMessage::RigConfigUpdate {
            available_ports: vec!["/dev/ttyUSB0".to_string(), "/dev/ttyUSB1".to_string()],
            current_model: "FTdx10".to_string(),
            current_port: "/dev/ttyUSB0".to_string(),
            current_baud_rate: 38400,
            current_ptt_method: pancetta_config::rig::PttMethod::SerialRts,
            bookmarks: vec![],
            select_seq: 0,
        };
        match msg {
            TuiMessage::RigConfigUpdate {
                available_ports,
                current_model,
                current_ptt_method,
                ..
            } => {
                assert_eq!(available_ports.len(), 2);
                assert_eq!(current_model, "FTdx10");
                assert_eq!(
                    current_ptt_method,
                    pancetta_config::rig::PttMethod::SerialRts
                );
            }
            _ => panic!("expected RigConfigUpdate"),
        }
    }

    #[test]
    fn rig_config_update_message_carries_bookmarks() {
        let msg = TuiMessage::RigConfigUpdate {
            available_ports: vec![],
            current_model: "FTdx10".to_string(),
            current_port: "/dev/ttyUSB0".to_string(),
            current_baud_rate: 38400,
            current_ptt_method: pancetta_config::rig::PttMethod::None,
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }],
            select_seq: 0,
        };
        match msg {
            TuiMessage::RigConfigUpdate { bookmarks, .. } => {
                assert_eq!(bookmarks.len(), 1);
                assert_eq!(bookmarks[0].name, "Shack");
            }
            _ => panic!("expected RigConfigUpdate"),
        }
    }

    #[test]
    fn rig_bookmarks_update_message_carries_bookmarks() {
        let msg = TuiMessage::RigBookmarksUpdate {
            bookmarks: vec![pancetta_config::rig::RigBookmark {
                name: "Portable".to_string(),
                model: "IC-7300".to_string(),
                port: "/dev/ttyUSB1".to_string(),
                baud_rate: 19200,
                ptt_method: pancetta_config::rig::PttMethod::Vox,
            }],
        };
        match msg {
            TuiMessage::RigBookmarksUpdate { bookmarks } => {
                assert_eq!(bookmarks.len(), 1);
                assert_eq!(bookmarks[0].name, "Portable");
            }
            _ => panic!("expected RigBookmarksUpdate"),
        }
    }

    #[test]
    fn save_rig_bookmark_command_round_trips_all_fields() {
        let cmd = TuiCommand::SaveRigBookmark {
            name: "Shack".to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: pancetta_config::rig::PttMethod::Cat,
        };
        match cmd {
            TuiCommand::SaveRigBookmark {
                name,
                model,
                port,
                baud_rate,
                ptt_method,
            } => {
                assert_eq!(name, "Shack");
                assert_eq!(model, "FTdx10");
                assert_eq!(port, "/dev/ttyUSB0");
                assert_eq!(baud_rate, 38400);
                assert!(matches!(ptt_method, pancetta_config::rig::PttMethod::Cat));
            }
            _ => panic!("expected SaveRigBookmark"),
        }
    }

    #[test]
    fn delete_rig_bookmark_command_carries_name() {
        let cmd = TuiCommand::DeleteRigBookmark {
            name: "Shack".to_string(),
        };
        match cmd {
            TuiCommand::DeleteRigBookmark { name } => assert_eq!(name, "Shack"),
            _ => panic!("expected DeleteRigBookmark"),
        }
    }
}

#[cfg(test)]
mod key_effects;

#[cfg(test)]
mod theme_snapshots;

#[cfg(test)]
mod decode_log_level_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// In-memory capture for a thread-local tracing subscriber: records
    /// (level, message) for every event the filter lets through. This
    /// crate has no tracing-subscriber dependency, so the subscriber is
    /// hand-rolled — which is all the assertion needs: a level filter
    /// (like the default `pancetta=info,warn`) plus the formatted
    /// message field.
    #[derive(Default, Clone)]
    struct CapturedEvents(Arc<Mutex<Vec<(tracing::Level, String)>>>);

    struct CaptureSubscriber {
        /// Most verbose level allowed through, mirroring an env-filter
        /// level directive. tracing orders levels by verbosity
        /// (ERROR < WARN < INFO < DEBUG < TRACE), so an `info` directive
        /// keeps events whose level is at or below INFO.
        filter: tracing::Level,
        events: CapturedEvents,
    }

    impl tracing::Subscriber for CaptureSubscriber {
        fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
            *meta.level() <= self.filter
        }

        // Spans are never inspected here; only events are captured.
        fn new_span(&self, _attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct MessageVisitor {
                message: String,
            }
            impl tracing::field::Visit for MessageVisitor {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.message = format!("{value:?}");
                    }
                }
            }
            let mut visitor = MessageVisitor {
                message: String::new(),
            };
            event.record(&mut visitor);
            self.events
                .0
                .lock()
                .unwrap()
                .push((*event.metadata().level(), visitor.message));
        }
    }

    fn decoded_view(i: usize) -> crate::app::DecodedMessageView {
        crate::app::DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14_074_000.0,
            mode: "FT8".to_string(),
            snr: -10,
            delta_time: 0.0,
            delta_freq: 1500.0,
            call_sign: Some(format!("K{i}ABC")),
            grid_square: None,
            message: format!("CQ K{i}ABC FN42"),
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

    async fn make_runner(state_path: std::path::PathBuf) -> TuiRunner {
        App::set_test_tui_state_path(state_path);

        let app = Arc::new(RwLock::new(
            App::new(Config::default(), None).await.unwrap(),
        ));
        let (_msg_tx, msg_rx) = crossbeam_channel::unbounded::<TuiMessage>();
        let (cmd_tx, _cmd_rx) = crossbeam_channel::unbounded::<TuiCommand>();
        TuiRunner::new_for_test(
            app,
            Config::default(),
            msg_rx,
            cmd_tx,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn forty_decodes_are_quiet_at_info_and_visible_at_debug() {
        // Feed forty ordinary decodes through the real TUI message
        // processor (the exact production `process_messages` path that
        // carries the per-decode record) under an INFO-level filter, the
        // default `pancetta=info,warn` shape: zero per-decode records.
        let state_dir = tempfile::tempdir().unwrap();
        let mut runner = make_runner(state_dir.path().join("tui_state.json")).await;
        let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<TuiMessage>();
        runner.message_rx = msg_rx;
        for i in 0..40 {
            msg_tx
                .send(TuiMessage::DecodedMessage(decoded_view(i)))
                .unwrap();
        }
        let at_info = CapturedEvents::default();
        {
            let _guard = tracing::subscriber::set_default(CaptureSubscriber {
                filter: tracing::Level::INFO,
                events: at_info.clone(),
            });
            for _ in 0..4 {
                runner.process_messages().await.unwrap();
            }
        }
        assert_eq!(
            runner.metrics.messages_processed, 40,
            "all forty decodes went through the production processor"
        );
        let records = at_info.0.lock().unwrap().clone();
        assert!(
            records
                .iter()
                .all(|(_, message)| !message.contains("received DecodedMessage")),
            "no per-decode record may survive the default INFO filter: {records:?}"
        );

        // Same forty decodes at DEBUG: exactly one DEBUG record each.
        for i in 0..40 {
            msg_tx
                .send(TuiMessage::DecodedMessage(decoded_view(i)))
                .unwrap();
        }
        let at_debug = CapturedEvents::default();
        {
            let _guard = tracing::subscriber::set_default(CaptureSubscriber {
                filter: tracing::Level::DEBUG,
                events: at_debug.clone(),
            });
            for _ in 0..4 {
                runner.process_messages().await.unwrap();
            }
        }
        let records = at_debug.0.lock().unwrap().clone();
        let decode_records: Vec<_> = records
            .iter()
            .filter(|(_, message)| message.contains("received DecodedMessage"))
            .collect();
        assert_eq!(decode_records.len(), 40, "{records:?}");
        assert!(
            decode_records
                .iter()
                .all(|(level, _)| *level == tracing::Level::DEBUG),
            "the per-decode record is a DEBUG record: {decode_records:?}"
        );
    }
}

#[cfg(test)]
mod pan333_terminal_guard {
    use super::*;
    use std::sync::Mutex;
    struct Fake {
        calls: Arc<Mutex<Vec<&'static str>>>,
        fail: bool,
    }
    impl TerminalOps for Fake {
        fn raw_off(&mut self) -> io::Result<()> {
            self.calls.lock().unwrap().push("raw");
            if self.fail {
                Err(io::Error::other("cleanup failed"))
            } else {
                Ok(())
            }
        }
        fn leave(&mut self) -> io::Result<()> {
            self.calls.lock().unwrap().push("leave");
            Ok(())
        }
        fn show(&mut self) -> io::Result<()> {
            self.calls.lock().unwrap().push("show");
            Ok(())
        }
    }
    fn guard(fail: bool) -> (TerminalGuard<Fake>, Arc<Mutex<Vec<&'static str>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            TerminalGuard {
                ops: Fake {
                    calls: calls.clone(),
                    fail,
                },
                owned: Box::leak(Box::new(AtomicBool::new(true))),
            },
            calls,
        )
    }
    #[test]
    fn setup_failure_preserves_cause_and_restores_every_step() {
        let (guard, calls) = guard(true);
        let result: Result<()> = (|| {
            let _guard = guard;
            anyhow::bail!("setup failure")
        })();
        assert_eq!(result.unwrap_err().to_string(), "setup failure");
        assert_eq!(*calls.lock().unwrap(), ["raw", "leave", "show"]);
    }
    #[test]
    fn run_error_restores_on_drop() {
        let (guard, calls) = guard(false);
        let result: Result<()> = (|| {
            let _runner_guard = guard;
            anyhow::bail!("run error")
        })();
        assert_eq!(result.unwrap_err().to_string(), "run error");
        assert_eq!(*calls.lock().unwrap(), ["raw", "leave", "show"]);
    }
    #[test]
    fn repeated_cleanup_and_drop_are_noops() {
        let (mut guard, calls) = guard(false);
        guard.cleanup().unwrap();
        guard.cleanup().unwrap();
        drop(guard);
        assert_eq!(*calls.lock().unwrap(), ["raw", "leave", "show"]);
    }
    #[test]
    fn cleanup_step_failure_does_not_skip_screen_or_cursor() {
        let (mut guard, calls) = guard(true);
        assert!(guard.cleanup().is_err());
        assert_eq!(*calls.lock().unwrap(), ["raw", "leave", "show"]);
    }
}

#[cfg(test)]
#[path = "tui_runner/tests/waterfall_key_tests.rs"]
mod waterfall_key_tests;

#[cfg(test)]
#[path = "tui_runner/tests/tx_drive_tests.rs"]
mod tx_drive_tests;

#[cfg(test)]
#[path = "tui_runner/tests/mode_dial_tests.rs"]
mod mode_dial_tests;

#[cfg(test)]
#[path = "tui_runner/tests/external_reply_tests.rs"]
mod external_reply_tests;

#[cfg(test)]
#[path = "tui_runner/tests/drawn_focus_tests.rs"]
mod drawn_focus_tests;

#[cfg(test)]
#[path = "tui_runner/tests/caller_hash_reply_tests.rs"]
mod caller_hash_reply_tests;

#[cfg(test)]
<<<<<<< HEAD
#[path = "tui_runner/tests/heard_by_key_tests.rs"]
mod heard_by_key_tests;
=======
#[path = "tui_runner/tests/band_filter_key_tests.rs"]
mod band_filter_key_tests;
>>>>>>> 8c5c1d58b803d998ad76afd3adfd140bf0f176c0
