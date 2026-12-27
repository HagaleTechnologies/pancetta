//! QSO state definitions for FT8 communications
//!
//! This module defines the various states a QSO can be in during the
//! standard FT8 communication flow and contest operations.

use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

/// Unique identifier for a QSO
pub type QsoId = Uuid;

/// Signal report in dB
pub type SignalReport = i8;

/// Grid square locator (e.g., "FN42")
pub type GridSquare = String;

/// Contest serial number
pub type SerialNumber = u32;

/// QSO state in the FT8 communication flow
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum QsoState {
    /// Initial state - no communication started
    Idle,

    /// Calling CQ and waiting for response
    CallingCq {
        frequency: f64,
        started_at: UtcTimestamp,
        call_count: u32,
    },

    /// Responding to a CQ call
    RespondingToCq {
        target_callsign: String,
        frequency: f64,
        started_at: UtcTimestamp,
    },

    /// Waiting for signal report
    WaitingForReport {
        their_callsign: String,
        frequency: f64,
        started_at: UtcTimestamp,
        /// Their grid square, latched from the opening CqResponse (CQer
        /// flow) so it can be carried through to the logged QSO. `None`
        /// when the response carried no grid.
        #[serde(default)]
        their_grid: Option<GridSquare>,
        /// The report WE sent them on the CallingCq → WaitingForReport
        /// transition (SM-F4). Latched at construction time so a repeated
        /// `CqResponse` (the caller never copied our report) can re-send an
        /// IDENTICAL value instead of recomputing from that decode's SNR —
        /// the same anti-jitter rationale as `SendingReport::our_report`
        /// (see "REGRESSION 2": the report we give a station must not
        /// jitter with per-decode SNR noise when they re-request).
        #[serde(default)]
        our_report: SignalReport,
    },

    /// Sending signal report
    SendingReport {
        their_callsign: String,
        their_report: Option<SignalReport>,
        our_report: SignalReport,
        frequency: f64,
        started_at: UtcTimestamp,
    },

    /// Waiting for confirmation (RR73 or similar)
    WaitingForConfirmation {
        their_callsign: String,
        their_report: SignalReport,
        our_report: SignalReport,
        frequency: f64,
        grid_square: Option<GridSquare>,
        started_at: UtcTimestamp,
    },

    /// Sending final confirmation
    SendingConfirmation {
        their_callsign: String,
        their_report: SignalReport,
        our_report: SignalReport,
        frequency: f64,
        grid_square: Option<GridSquare>,
        started_at: UtcTimestamp,
    },

    /// QSO completed successfully
    Completed {
        their_callsign: String,
        their_report: SignalReport,
        our_report: SignalReport,
        frequency: f64,
        grid_square: Option<GridSquare>,
        completed_at: UtcTimestamp,
        duration_seconds: u32,
    },

    /// QSO failed or timed out
    Failed {
        reason: QsoFailureReason,
        failed_at: UtcTimestamp,
        last_state: Box<QsoState>,
    },

    /// Contest-specific states
    Contest(ContestState),
}

/// Contest-specific QSO states
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ContestState {
    /// Exchanging contest information (serial numbers, etc.)
    ExchangingInfo {
        their_callsign: String,
        our_serial: SerialNumber,
        their_serial: Option<SerialNumber>,
        frequency: f64,
        started_at: UtcTimestamp,
    },

    /// Contest QSO completed
    ContestCompleted {
        their_callsign: String,
        our_serial: SerialNumber,
        their_serial: SerialNumber,
        frequency: f64,
        completed_at: UtcTimestamp,
        contest_category: String,
    },
}

/// Reasons why a QSO might fail
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QsoFailureReason {
    /// Timeout waiting for response
    Timeout,

    /// Signal lost or too weak
    SignalLost,

    /// Duplicate QSO detected
    Duplicate,

    /// Invalid callsign format
    InvalidCallsign,

    /// Frequency conflict
    FrequencyConflict,

    /// User cancelled the QSO
    UserCancelled,

    /// Replaced by a more recent QSO with the same station on the same band.
    /// Operator policy: when two exchanges exist for one (callsign, band),
    /// the more recent one wins and the older is superseded.
    Superseded,

    /// Other station went QRT
    StationQrt,

    /// Protocol error
    ProtocolError(String),

    /// The QSO engine's task was restarted by the coordinator's supervisor
    /// (a panic or crash mid-QSO), dropping this QSO's in-flight state. Not
    /// the operator's or the DX station's fault — surfaced distinctly so
    /// the Recent-QSOs panel doesn't misattribute it as e.g. a Timeout.
    SupervisorRestart,

    /// A component this QSO depended on -- rig control, audio, or TX-arm security --
    /// crashed mid-QSO, so the QSO could not continue. The payload is the crashed
    /// component's coordinator-side name. Distinct from `SupervisorRestart` (which
    /// means the QSO engine's own task died) so the Recent-QSOs panel misattributes
    /// neither as a Timeout.
    ComponentCrash(String),

    /// PAN-17: the DX's callsign (or, defensively, our own) cannot be
    /// represented in any FT8 wire format the encoder supports -- neither
    /// `pack28` (the fixed 6-char standard scheme) nor the i3=4
    /// nonstandard-callsign hash/58-bit path (>11 chars, or a character
    /// outside the hash-callsign charset -- e.g. the decoder's own
    /// `<...>` hash-miss placeholder leaking into a QSO's partner field).
    /// The payload is a short human-readable detail (the offending
    /// callsign). Distinct from `Timeout` ("the DX never answered") --
    /// this QSO can never transmit anything at all, so the watchdog
    /// retires it immediately instead of re-arming the identical
    /// unencodable message for the full manual-call-watchdog window (see
    /// `QsoManager::check_timeouts_at`).
    MessageUnencodable(String),

    /// PAN-137: another station-agent client took control. End this client's
    /// QSO to free its TX window and capacity slot; arms never transfer.
    ControlTransferred,

    /// PAN-280: the QSO opened directly at the close and its 73 never aired
    /// (dropped or denied at key time, or no TX outcome before the pending
    /// completion expired). Nothing was logged.
    CloseNotAired,

    /// PAN-565: the partner was put on the never-call list before they
    /// answered, so the unanswered call was retired.
    NeverCall,
}

/// Why the QSO engine refused a decoded frame on sender-verification grounds.
///
/// This type originates in the QSO state machine and rides the existing QSO
/// event channel to consumers that turn it into operator-facing diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RejectionReason {
    /// The frame's sender is not the callsign this QSO latched as its partner.
    SenderNotPartner,
    /// The frame is not addressed to our station callsign.
    AddresseeNotUs,
    /// Neither half of sender verification held.
    SenderAndAddresseeMismatch,
    /// A same-base, longer sender callsign failed the safe-compound upgrade
    /// check, so the logged partner callsign was not rewritten.
    UnsafeCompoundUpgrade,
}

impl RejectionReason {
    /// A short, stable token for structured logs, audit trails, and tests.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SenderNotPartner => "sender-not-partner",
            Self::AddresseeNotUs => "addressee-not-us",
            Self::SenderAndAddresseeMismatch => "sender-and-addressee-mismatch",
            Self::UnsafeCompoundUpgrade => "unsafe-compound-upgrade",
        }
    }

    /// Classify sender verification, returning `None` when both checks hold.
    pub fn classify(sender_is_partner: bool, addressed_to_us: bool) -> Option<Self> {
        match (sender_is_partner, addressed_to_us) {
            (true, true) => None,
            (false, true) => Some(Self::SenderNotPartner),
            (true, false) => Some(Self::AddresseeNotUs),
            (false, false) => Some(Self::SenderAndAddresseeMismatch),
        }
    }
}

/// FT8 message types used in QSO flow
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageType {
    /// CQ call: "CQ W1ABC FN42"
    Cq {
        callsign: String,
        grid: Option<GridSquare>,
        /// The directed-CQ modifier of our own CQ (`DX`, `POTA`, `123`), or
        /// `None` for a plain CQ (PAN-573). Left out of the stored JSON when
        /// absent so a plain CQ is byte-identical to before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modifier: Option<String>,
    },

    /// Response to CQ: "W1ABC K1DEF FN31"
    CqResponse {
        calling_station: String,
        responding_station: String,
        grid: Option<GridSquare>,
    },

    /// Signal report: "K1DEF W1ABC -15"
    SignalReport {
        to_station: String,
        from_station: String,
        report: SignalReport,
    },

    /// Report acknowledgment: "W1ABC K1DEF R-12"
    ReportAck {
        to_station: String,
        from_station: String,
        report: SignalReport,
    },

    /// Final confirmation: "K1DEF W1ABC RR73"
    FinalConfirmation {
        to_station: String,
        from_station: String,
    },

    /// 73 message: "W1ABC K1DEF 73"
    SeventyThree {
        to_station: String,
        from_station: String,
    },

    /// Contest exchange: "W1ABC K1DEF 599 001"
    ContestExchange {
        to_station: String,
        from_station: String,
        report: SignalReport,
        serial: SerialNumber,
    },

    /// Contest ack via grid instead of a numeric report:
    /// "K1ABC W9XYZ R EN37" (PAN-49 — state QSO parties, ARRL Intl Digital).
    ContestReply {
        to_station: String,
        from_station: String,
        grid: String,
        is_ack: bool,
    },

    /// Non-standard message
    NonStandard { text: String },
}

/// QSO progress tracking
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QsoProgress {
    /// Current state
    pub state: QsoState,

    /// State history
    pub state_history: Vec<StateTransition>,

    /// Messages exchanged
    pub messages: Vec<QsoMessage>,

    /// QSO metadata
    pub metadata: QsoMetadata,
}

/// State transition record
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateTransition {
    /// Previous state
    pub from_state: QsoState,

    /// New state
    pub to_state: QsoState,

    /// Timestamp of transition
    pub timestamp: UtcTimestamp,

    /// Reason for transition
    pub reason: TransitionReason,
}

/// Reasons for state transitions
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TransitionReason {
    /// Message received
    MessageReceived(MessageType),

    /// Message sent
    MessageSent(MessageType),

    /// Timeout occurred
    Timeout,

    /// User initiated
    UserAction,

    /// Automatic progression
    AutoSequence,

    /// Error condition
    Error(String),
}

/// QSO message record
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QsoMessage {
    /// Message timestamp
    pub timestamp: UtcTimestamp,

    /// Message direction
    pub direction: MessageDirection,

    /// Message content
    pub message_type: MessageType,

    /// Raw message text
    pub raw_text: String,

    /// Signal strength when received
    pub signal_strength: Option<f32>,

    /// Frequency
    pub frequency: f64,
}

/// Message direction
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageDirection {
    /// Message we sent
    Sent,

    /// Message we received
    Received,
}

/// The TX offset a QSO most recently moved away from, and what moved it.
///
/// PAN-72. See [`QsoMetadata::pre_switch_offset`], which owns the narrative;
/// this type exists so the *provenance* of the relocation travels with the
/// vacated offset rather than being re-derived (or guessed) at crediting time.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PreSwitchOffset {
    /// The offset we left, in Hz.
    pub offset_hz: f64,
    /// When we left it.
    pub left_at: UtcTimestamp,
    /// `true` when the operator's `u` nudge forced the move, `false` when the
    /// silence-driven stall detector did.
    ///
    /// PAN-72 (Codex round 6 on PR #350, finding 2). This is the ONLY thing
    /// that can separate the two cases on any split — one that predates the
    /// switch, or the one `QsoManager::apply_tx_offset_switch`'s
    /// established-QSO latch creates by setting `partner_freq` to the vacated
    /// offset (PAN-132) — where the DX transmits at `partner_freq` no matter
    /// where we key and its reply frequency therefore cannot discriminate our
    /// vacated offset from our new one. The two provenances warrant opposite
    /// conclusions there:
    ///
    /// - a STALL-triggered switch only happens BECAUSE the old offset
    ///   demonstrably stopped working, and the frame that triggered it went out
    ///   on that old offset one slot before the commit — so the vacated offset
    ///   is the one with a proven history and gets the credit;
    /// - an OPERATOR-forced nudge indicts nothing. The operator chose to move;
    ///   our very next frame goes out on the NEW offset, and an advancing reply
    ///   after it is better evidence for that new offset than for the one we
    ///   left of our own accord.
    ///
    /// Since PAN-83 this is the fallback. The crediting site first credits the
    /// offset of the frame that aired in our slot just before the reply
    /// (`answered_frame_offset_hz`) and reads this bit only when no aired
    /// frame pins that down.
    #[serde(default)]
    pub operator_forced: bool,
}

/// QSO metadata and additional information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QsoMetadata {
    /// QSO unique identifier
    pub qso_id: QsoId,

    /// Our callsign
    pub our_callsign: String,

    /// Their callsign (if known)
    pub their_callsign: Option<String>,

    /// Operating frequency in Hz — always the AUDIO OFFSET within the slot
    /// (e.g. ~200-3000 Hz), even after the QSO completes. Every TX-path
    /// consumer (the modulator's ~3100 Hz limit, `resend_last_tx`, QSY,
    /// Hound offset logic, duplicate-checking) depends on this invariant
    /// holding for the QSO's ENTIRE lifetime, not just while active — do not
    /// overwrite it with a dial-adjusted RF value after completion (PAN-25
    /// round 2 regression: doing so made a close-step retry/73-recovery try
    /// to transmit at the ~14 MHz RF frequency, which the TX worker
    /// correctly rejected as exceeding its modulation limit, so the 73 never
    /// keyed). See `completed_rf_frequency_hz` for the true RF frequency.
    pub frequency: f64,

    /// The true RF frequency (dial + `frequency`) at the moment this QSO
    /// completed, stamped once by the completion-transition sites in
    /// `qso_manager.rs` (PAN-25 round 2) — separate from `frequency` so the
    /// audio-offset invariant above stays intact for every other consumer.
    /// `None` for an active QSO, or a completed QSO stamped before this
    /// field existed / with no dial source configured. Used only for
    /// band-scoping the recently-completed-QSO suppression checks
    /// (`find_qsos_for_message`, `find_recently_completed_manual_qso_for_at`)
    /// — falls back to `frequency` itself (audio-offset comparison, matching
    /// pre-PAN-25 behavior) when unset.
    #[serde(default)]
    pub completed_rf_frequency_hz: Option<f64>,

    /// Operating mode (should be "FT8")
    pub mode: String,

    /// QSO start time
    pub start_time: UtcTimestamp,

    /// Receive time of the first accepted answer to our CQ, latched once.
    /// None until answered, and for QSOs created with a known partner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_answer_at: Option<UtcTimestamp>,

    /// The directed-CQ modifier our CQ carries (`DX`, `POTA`, `123`), set
    /// once when a CQ opens and read back by every repeat and nudge rebuild
    /// so each re-emitted CQ keeps it (PAN-573). `None` for a plain CQ and
    /// for every non-CQ QSO; left out of the stored JSON when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cq_modifier: Option<String>,

    /// QSO end time (if completed)
    pub end_time: Option<UtcTimestamp>,

    /// Signal reports
    pub reports: SignalReports,

    /// Grid squares
    pub grids: GridSquares,

    /// The contacted station's primary administrative subdivision (ADIF
    /// `STATE`) when known — e.g. "AR". Populated by ADIF import and by QRZ
    /// XML enrichment; `None` for a live QSO whose state was never looked up.
    /// PAN-85. Never inferred from a callsign prefix.
    #[serde(default)]
    pub their_state: Option<String>,

    /// Contest information
    pub contest_info: Option<ContestInfo>,

    /// Additional tags
    pub tags: HashMap<String, String>,

    /// ADIF data-type indicators of an imported record's fields, by field name
    /// (`APP_LOGGER_SCORE` → `N`), so `pancetta export` writes
    /// `<APP_LOGGER_SCORE:2:N>42` back as read (PAN-214). Empty for every QSO
    /// pancetta logs itself, and then left out of the stored JSON.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub adif_field_types: HashMap<String, String>,

    /// Notes
    pub notes: Option<String>,

    /// Latched TX parity for this QSO. Set once at QSO creation
    /// (respond_to_cq passes the DX's parity, which is flipped to
    /// the opposite for our TX; start_cq passes our self-parity
    /// directly). Every subsequent MessageToSend event for this QSO
    /// carries the same value, ensuring all of our transmissions stay
    /// on the slot the contra station expects.
    pub tx_parity: Option<pancetta_core::slot::SlotParity>,

    /// `true` when the latched [`Self::tx_parity`] above was picked WITHOUT
    /// ever having observed the DX's actual decoded slot parity (e.g. a
    /// cluster/DX-Hunter spot answered before any live decode exists for that
    /// station, so `respond_to_cq_with`/`respond_to_caller` had to fall back
    /// to `latch_cq_parity_if_none`'s "nearest next slot" heuristic instead of
    /// flipping a real observed `dx_parity`). Such a provisional latch should
    /// be refined to the true opposite-of-DX parity the first time a frame
    /// from the latched partner is actually decoded (see
    /// `process_message_for_qso`'s first-decode refinement). `false` — the
    /// common case — means `tx_parity` was latched from a real observed
    /// `dx_parity` (or via a CQ-path latch, which is self-consistent by
    /// construction) and must never be touched again.
    #[serde(default)]
    pub tx_parity_provisional: bool,

    /// How this QSO was initiated. Manual calls bypass the self-duplicate
    /// gate and keep-call under the manual watchdog; auto calls do not.
    /// Defaults to `Auto` (the pre-existing behavior for every internal
    /// constructor that does not set it explicitly).
    #[serde(default)]
    pub initiated_by: CallInitiation,

    /// Which side of the exchange we play. `Cqer` when the QSO began with
    /// `start_cq` (we called CQ and a station answered), `Caller` otherwise
    /// (the historical responder path). Drives the role-aware display
    /// ladder; the state machine itself is role-agnostic. Defaults to
    /// `Caller` for every internal constructor that does not set it.
    #[serde(default)]
    pub role: QsoRole,

    /// Number of times we have transmitted the initial call for this QSO
    /// (relevant only for manual keep-calling). Starts at 1 when the QSO
    /// is created (the first call is emitted immediately) and increments
    /// on each watchdog re-arm. Drives the `manual_call_max_calls` cap.
    /// PAN-75 reverses remembered keep-call emissions reported as not sent;
    /// the opening call and silently coalesced emissions remain counted.
    #[serde(default)]
    pub call_count: u32,

    /// Timestamp of the first call transmitted for this QSO. Used by the
    /// manual watchdog's elapsed-time bound (`manual_call_watchdog_minutes`).
    #[serde(default)]
    pub first_call_at: Option<UtcTimestamp>,

    /// Timestamp of the most recent call transmitted (manual keep-calling).
    /// PAN-75 restores this stamp for a remembered emission reported as not
    /// sent. Rearm pacing uses the later of this stamp and the separate
    /// ledger last-emitted anchor, so rollback cannot accelerate cadence.
    #[serde(default)]
    pub last_call_at: Option<UtcTimestamp>,

    /// C3 race guard: set `true` whenever this (manual) QSO makes a forward
    /// state advance, and cleared by each manual-watchdog pass. It grants a
    /// one-pass reprieve from `manual_call_max_calls` retirement to a QSO that
    /// advanced in the same slot the cap trips (a just-in-time DX answer), so
    /// the operator never loses a QSO the DX just came back on. It does NOT
    /// reset `call_count`, so the per-QSO cap still bounds total calls across
    /// the whole QSO (C12 per-QSO, not per-step semantics): a QSO that advances
    /// once then goes silent still retires at the cap on the following pass.
    #[serde(default)]
    pub progressed_this_cycle: bool,

    /// Silent rearms since this QSO last made forward progress (a genuinely
    /// new/advancing DX message), counted once per own-parity TX slot the
    /// re-sends feed (PAN-128) — not once per protocol slot. Incremented
    /// solely by `QsoManager::rearm_manual_calls_at`: each real re-send (the
    /// DX did not respond) counts only if no surviving attempt already
    /// holds the count for the own-parity TX slot it feeds, so the streak
    /// climbs once per real TX opportunity (every other protocol slot under
    /// FT8); incoming frame content is no longer inspected for this (the
    /// old identical/differing-frame counting in `process_message` was
    /// replaced by PAN-72). Since the last reset the counter has gained one
    /// per distinct TX slot among the counted rearm attempts, and a slot
    /// keeps its count while any of its attempts survives. Reset to 0 in
    /// exactly two places — `process_message_for_qso` on any forward state
    /// advance, and `QsoManager::apply_tx_offset_switch` when a relocation
    /// actually COMMITS. See [`Self::last_known_good_offset_hz`] for what
    /// happens once this trips a switch (PAN-72).
    ///
    /// Raising `QsoEvent::TxOffsetActionNeeded` deliberately does NOT reset it
    /// (Codex round 7 on PR #350, finding 2). The coordinator drains that
    /// mailbox once per slot and the commit can still be refused — notably
    /// `OffsetActionNoOp` when a crowded band left the allocator no valid
    /// candidate — so clearing at emission time destroyed the evidence before
    /// anything acted on it and delayed the next attempt by another full
    /// `qso_stall_switch_after` window. The streak instead stays at/above the
    /// threshold and re-raises once per slot until a commit succeeds.
    ///
    /// A rearm cycle whose re-send cannot reach the air does NOT count, and
    /// two independent gates can swallow it: `TxPolicy::Disabled`, the
    /// coordinator's hard TX mute (Codex round 2, finding 5), and — for a
    /// [`Self::remote_origin`] QSO only — the station-agent armed-TX gate the
    /// TX worker applies to every `TxOrigin::Remote` frame (Codex round 7,
    /// finding 3). Silence we caused ourselves is not evidence about the DX.
    /// Whatever was already accumulated from real transmissions is kept, not
    /// reset. PAN-75 also reverses remembered rearm increments when the TX
    /// worker later reports the frame as not sent.
    #[serde(default)]
    pub stall_cycles: u32,

    /// The TX audio offset this QSO was on the last time it made forward
    /// progress (a genuinely new/advancing DX message). `None` until the
    /// first advance. Used to decide, when [`Self::stall_cycles`] trips a
    /// switch: if we're currently ON this offset (or it's `None`), search for
    /// a new one; if we're currently on some OTHER (previously-switched)
    /// offset, revert to this one instead of searching again (PAN-72).
    #[serde(default)]
    pub last_known_good_offset_hz: Option<f64>,

    /// PAN-72 (Codex round 1 on PR #350, finding 8): monotonic count of
    /// forward advances this QSO has made. Incremented at the same single
    /// site that resets [`Self::stall_cycles`] and records
    /// [`Self::last_known_good_offset_hz`], so all three always move together.
    ///
    /// This is the staleness token for a queued TX-offset action. A
    /// `QsoEvent::TxOffsetActionNeeded` is drained by the coordinator's
    /// autonomous task only once per 15-second slot, so the DX can send an
    /// advancing frame in between — which resets the stall counter and marks
    /// the CURRENT offset known-good, while the already-queued request would
    /// still move us off the offset that just demonstrably worked. The
    /// request carries the generation it was raised at;
    /// `QsoManager::apply_tx_offset_switch` discards it if this counter has
    /// moved since. An operator-forced nudge (`u`) carries no generation and
    /// is therefore never treated as stale.
    #[serde(default)]
    pub advance_generation: u32,

    /// Hound (DXpedition chaser) mode: this QSO calls a Fox low and QSYs up on
    /// the Fox's report. `false` for every normal QSO. This flag, rather than
    /// `partner_freq.is_some()`, is the Hound/Fox discriminator used by the
    /// frequency-drift carve-out.
    #[serde(default)]
    pub hound: bool,

    /// `true` for a QSO that Fox mode opened in FT8 (the Fox CQ or a Hound
    /// answer, PAN-386). A Fox-role QSO transmits on a 60 Hz slot in
    /// 300-900 Hz and keeps that slot for its life. Never set together with
    /// `hound`.
    #[serde(default)]
    pub fox: bool,

    /// Where we hear the DX when it differs from our TX offset. Hound sets this
    /// to the protocol-fixed Fox offset; ordinary manual QSOs set it after an
    /// operator hold, collision nudge, or `[300, 2700]` TX clamp. The relevance
    /// gate uses it instead of `frequency`, and non-Hound drift confirmation may
    /// relatch it without moving our TX. Use `hound`, not presence of this field,
    /// to identify the Hound/Fox procedure.
    #[serde(default)]
    pub partner_freq: Option<f64>,

    /// The last off-latch frequency seen from this QSO's partner that didn't yet match
    /// the relevance gate's tolerance, together with the timestamp it was FIRST noted.
    /// `None` normally. Set when an identity-matching message arrives outside tolerance
    /// but inside the FT8 passband; cleared either when a SECOND message, at least 5
    /// real seconds after the ORIGINAL timestamp, confirms the same frequency
    /// (triggering a relatch) or when a message arrives back within the existing
    /// tolerance. See `QsoManager::maybe_confirm_frequency_drift_at`. A single
    /// off-frequency identity-matching message can't be safely trusted on its own —
    /// FT8 decoded text has no cryptographic identity, so frequency proximity to the
    /// partner's last confirmed location is the only defense against a spoofed
    /// callsign claim (see
    /// `adversarial_3party.rs::b10_partner_call_used_by_other_station_discarded`). The
    /// timestamp is deliberately NOT reset on a near-duplicate same-frequency sighting
    /// within the 5s gap — see `QsoManager::maybe_confirm_frequency_drift_at` — so
    /// repeated fast redeliveries of the same physical transmission (e.g. the hb-091
    /// scoped fast-path decoding one audio window twice) can never independently
    /// satisfy the "two strikes" requirement.
    #[serde(default)]
    pub pending_freq_drift: Option<(f64, UtcTimestamp)>,

    /// The TX offset this QSO most recently moved AWAY from, together with the
    /// instant it left — `None` normally, set by
    /// `QsoManager::apply_tx_offset_switch` on every committed relocation and
    /// cleared on the next forward advance (or once the grace below lapses).
    ///
    /// PAN-72 (Codex round 4 on PR #350, finding 3). A relocation is decided
    /// and committed AFTER the frame that triggered it has already been emitted
    /// on the old offset: `QsoManager::rearm_manual_calls_at` re-sends at
    /// `metadata.frequency` and trips the stall threshold in the same pass, and
    /// the coordinator's once-per-slot drain only commits the switch afterwards.
    /// Whoever answers that transmission answers the offset we have just left,
    /// and their reply lands after the move. Without this field:
    ///
    /// - an unanswered manual CQ rejects the answer outright — `CallingCq` now
    ///   carries the new offset, [`Self::partner_freq`] is deliberately `None`
    ///   pre-establishment (there is no DX at the abandoned offset to aim the
    ///   RX gates at), and the pre-establishment gate is only 15 Hz wide — and
    ///   `maybe_answer_caller` then spawns a duplicate QSO in its place;
    /// - an established QSO's reply routes (the switch latches `partner_freq`)
    ///   but credits [`Self::last_known_good_offset_hz`] to an offset that has
    ///   never been transmitted on, poisoning the Revert target.
    ///
    /// So the vacated offset stays a valid RX baseline, and stays a CANDIDATE
    /// for the offset an advance is credited to, for `PRE_SWITCH_OFFSET_GRACE`
    /// — two FT8 slots, long enough for the reply to the last pre-switch frame
    /// to be decoded and processed.
    ///
    /// Round 5, finding 2: a candidate, not a foregone conclusion. The grace
    /// bounds how long the vacated offset is worth considering; it does not
    /// establish that a reply inside it was answering the pre-switch frame.
    /// That reasoning is specific to a STALL-triggered switch, whose trigger is
    /// the old-offset resend itself. An operator-forced `u` nudge has no such
    /// coupling — the next rearm transmits on the NEW offset and can be
    /// answered well inside the same window — so the crediting site picks
    /// between the two baselines by the frequency the reply actually decoded
    /// at, and only falls back to the vacated offset when the frame matches it.
    /// Crediting it blindly would record an offset that had just failed as
    /// known-good and aim a later `Revert` straight back at it.
    ///
    /// Round 6, finding 2: the decode-frequency comparison round 5 added is
    /// evidence only on a Tx=Rx QSO. On any split — a pre-existing one (Hound,
    /// an `o` hold, a de-conflict nudge, a passband clamp), or the one the
    /// switch's own established-QSO latch creates (PAN-132) — the DX's
    /// frequency does not move when OUR TX offset moves, so it can never say
    /// which of our two offsets was answered — which is exactly why
    /// [`PreSwitchOffset::operator_forced`] is carried alongside the offset. See
    /// its doc comment.
    ///
    /// PAN-83: on a split the crediting site now answers "which of our frames
    /// did this reply answer" directly, from the TX worker's aired-frame
    /// record, and falls back to the provenance rule above only when no aired
    /// frame pins the answer down. See `answered_frame_offset_hz`.
    #[serde(default)]
    pub pre_switch_offset: Option<PreSwitchOffset>,

    /// Hound: whether we have already QSY'd up to the response region after the
    /// Fox answered us (so the QSY fires exactly once).
    #[serde(default)]
    pub hound_qsyed: bool,

    /// SECURITY: this QSO was initiated by a REMOTE operator (station agent).
    /// Every `MessageToSend` this QSO emits is forwarded as a
    /// `TransmitRequest`/`MultiTransmitRequest` tagged `TxOrigin::Remote`, so it
    /// is gated by the armed-TX gate at pickup + key-time (P2/P3). `false` for
    /// every Local / TUI / autonomous QSO (byte-identical to pre-existing
    /// behavior). Defaults to `false`; MUST NEVER default `true`.
    #[serde(default)]
    pub remote_origin: bool,

    /// The station-agent peer (client keyId) that requested this QSO, iff
    /// [`Self::remote_origin`]. This is the identity the pickup/key-time arm
    /// gate binds the QSO to: TX is permitted only while THIS client is the
    /// one currently armed, not merely while *some* client is armed — a
    /// different peer taking control and arming must not authorize a QSO it
    /// never requested. `None` for every Local/TUI/autonomous QSO.
    #[serde(default)]
    pub remote_client_key_id: Option<String>,
}

/// Signal reports exchanged
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SignalReports {
    /// Report we sent
    pub sent: Option<SignalReport>,

    /// Report we received
    pub received: Option<SignalReport>,
}

/// Grid squares exchanged
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GridSquares {
    /// Our grid square
    pub ours: Option<GridSquare>,

    /// Their grid square
    pub theirs: Option<GridSquare>,
}

/// Contest-specific information
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "ContestInfoRow")]
pub struct ContestInfo {
    /// Contest name/identifier
    pub contest_name: String,

    /// Contest category
    pub category: String,

    /// Serial numbers
    pub serials: ContestSerials,

    /// Points value
    pub points: u32,

    /// Multiplier information
    pub multiplier: Option<String>,

    /// The ADIF `CONTEST_ID` value this QSO exports with (PAN-52): an
    /// ADIF 3.1.5 Contest_ID enumeration value when the engaged contest has
    /// one, `None` (field omitted) when it does not. Kept separate from
    /// `contest_name`, which remains the internal catalog/session key:
    /// `engage_contest_profile` copies it from
    /// `ContestProfile::adif_contest_id`, and ADIF import stores a
    /// third-party file's verbatim `CONTEST_ID` here so re-export is
    /// lossless.
    ///
    /// `QsoMetadata` is persisted as JSON in SQLite, and every pre-PAN-52
    /// row's serialized `ContestInfo` lacks this key; deserialization fills
    /// it for those rows (`legacy_adif_contest_id`).
    pub adif_contest_id: Option<String>,

    /// PAN-50 contest-scoring stamp: which contest instance this contact
    /// was made under. Exchange verification (`ContestProfile::verified`)
    /// and scoring provenance stay separate — this carries no cached score
    /// and no multiplier; those are always derived from raw evidence by
    /// `contest::scoring::reduce_contest_score`. Old rows lack the key and
    /// default to `None` (ordinary, noncontest contacts keep `None` too).
    #[serde(default)]
    pub scoring: Option<crate::contest::scoring::ContestScoringStamp>,
}

/// How [`ContestInfo`] deserializes: the same fields, except that it tells
/// a row written before `adif_contest_id` existed (key absent) apart from
/// one written since (key present; `null` when the contest has no ADIF id).
#[derive(Deserialize)]
struct ContestInfoRow {
    contest_name: String,
    category: String,
    serials: ContestSerials,
    points: u32,
    multiplier: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_key")]
    adif_contest_id: Option<Option<String>>,
    #[serde(default)]
    scoring: Option<crate::contest::scoring::ContestScoringStamp>,
}

/// `Some(value)` whenever the key is present, so a present `null` stays
/// distinguishable from an absent key (which `#[serde(default)]` makes
/// `None`).
fn deserialize_present_key<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// The `adif_contest_id` of a pre-PAN-52 row (PR #502 review): its
/// `contest_name`, verbatim.
///
/// Before PAN-52, ADIF import was the only production code that persisted a
/// `ContestInfo` — `engage_contest_profile` had no caller outside tests —
/// and it stored the file's verbatim `CONTEST_ID` in `contest_name`, which
/// export then stamped as `CONTEST_ID`. So every legacy row's
/// `contest_name` is an imported `CONTEST_ID`, including one that happens
/// to equal a built-in profile slug such as `us-state-qso-party`, and
/// restoring it unconditionally keeps the upgraded index → export path
/// lossless. Rows written since PAN-52 always carry the key, so the
/// profile-slug exclusion lives in `engage_contest_profile`, never here.
fn legacy_adif_contest_id(contest_name: &str) -> Option<String> {
    Some(contest_name.to_string())
}

impl From<ContestInfoRow> for ContestInfo {
    fn from(row: ContestInfoRow) -> Self {
        let adif_contest_id = match row.adif_contest_id {
            Some(written) => written,
            None => legacy_adif_contest_id(&row.contest_name),
        };
        Self {
            contest_name: row.contest_name,
            category: row.category,
            serials: row.serials,
            points: row.points,
            multiplier: row.multiplier,
            adif_contest_id,
            scoring: row.scoring,
        }
    }
}

/// Contest serial numbers
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContestSerials {
    /// Serial number we sent
    pub sent: Option<SerialNumber>,

    /// Serial number we received
    pub received: Option<SerialNumber>,
}

/// Which side of the QSO we play.
///
/// FT8 has two roles that share the middle states (`WaitingForReport`,
/// `SendingReport`, `WaitingForConfirmation`) but ride DIFFERENT ladders:
///
/// - [`QsoRole::Cqer`] — we called CQ; a station answered. Our rungs are
///   `CQ → Grid → Rpt → R-Rpt → RR73`.
/// - [`QsoRole::Caller`] — we answered someone's CQ (or replied to a
///   station calling us). Our rungs are `Grid → Rpt → R-Rpt → RR73 → 73`.
///
/// The role is latched once at QSO creation (CQer when started via
/// `start_cq`, Caller otherwise) and carried in [`QsoMetadata`]. It is
/// used purely to pick the correct [`QsoLadderView`] for display — the
/// state-machine transitions are role-agnostic (they verify sender/target
/// and the message type, which already disambiguate direction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum QsoRole {
    /// We called CQ; the other station answered us.
    Cqer,

    /// We answered the other station (default — the historical responder path).
    #[default]
    Caller,
}

/// How a QSO was initiated.
///
/// Distinguishes operator-driven manual calls from autonomous-operator
/// calls. Manual calls bypass the self-duplicate gate (the operator
/// explicitly chose to call this station) and keep-call every TX slot
/// under a watchdog; autonomous calls retain the duplicate gate and the
/// autonomous operator's own cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CallInitiation {
    /// Operator pressed call / Space — explicit, bypasses duplicate check
    /// and keep-calls under the manual watchdog.
    Manual,

    /// Autonomous operator initiated — duplicate check applies, autonomous
    /// cadence drives re-calls (no manual keep-calling).
    #[default]
    Auto,
}

/// QSO validation result
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QsoValidation {
    /// QSO is valid
    Valid,

    /// QSO is invalid with reason
    Invalid(String),

    /// QSO is duplicate
    Duplicate {
        original_qso_id: QsoId,
        original_timestamp: UtcTimestamp,
    },
}

impl QsoProgress {
    /// PAN-565: has the partner answered this QSO? True once any decoded
    /// partner message moved it (`TransitionReason::MessageReceived`).
    /// `first_answer_at` is not used: it is set only for answers to our CQ.
    pub fn partner_has_answered(&self) -> bool {
        self.state_history
            .iter()
            .any(|t| matches!(t.reason, TransitionReason::MessageReceived(_)))
    }

    /// PAN-565: the partner's callsign, if this QSO has one.
    pub fn partner_callsign(&self) -> Option<&str> {
        self.metadata
            .their_callsign
            .as_deref()
            .filter(|c| !c.trim().is_empty())
    }
}

impl QsoMetadata {
    /// Start of the contact for logging and display, falling back to creation time.
    pub fn contact_started_at(&self) -> UtcTimestamp {
        self.first_answer_at.unwrap_or(self.start_time)
    }
}

impl QsoState {
    /// Check if the QSO is in a terminal state
    pub fn is_terminal(&self) -> bool {
        matches!(self, QsoState::Completed { .. } | QsoState::Failed { .. })
    }

    /// Check if the QSO is active (not idle or terminal)
    pub fn is_active(&self) -> bool {
        !matches!(self, QsoState::Idle) && !self.is_terminal()
    }

    /// Get the current frequency if available
    pub fn frequency(&self) -> Option<f64> {
        match self {
            QsoState::CallingCq { frequency, .. }
            | QsoState::RespondingToCq { frequency, .. }
            | QsoState::WaitingForReport { frequency, .. }
            | QsoState::SendingReport { frequency, .. }
            | QsoState::WaitingForConfirmation { frequency, .. }
            | QsoState::SendingConfirmation { frequency, .. }
            | QsoState::Completed { frequency, .. } => Some(*frequency),
            QsoState::Contest(ContestState::ExchangingInfo { frequency, .. }) => Some(*frequency),
            QsoState::Contest(ContestState::ContestCompleted { frequency, .. }) => Some(*frequency),
            _ => None,
        }
    }

    /// Overwrite the frequency embedded in an **active** state, returning
    /// `true` when a field was actually written.
    ///
    /// The mutable sibling of [`QsoState::frequency`], for the same reason
    /// the Hound QSY block in `qso_manager.rs` hand-writes
    /// `SendingReport.frequency` after a QSY: several later transitions
    /// (notably `Completed`, built from the preceding state's `frequency`)
    /// inherit this field, so a TX-offset move that updates only
    /// `QsoMetadata::frequency` would log the pre-move offset.
    ///
    /// Terminal states (`Completed`, `ContestCompleted`, `Failed`) are
    /// deliberately **not** writable here even though `frequency()` reads
    /// `Completed`: their frequency is the historical record of where the
    /// QSO actually happened, and a late offset action arriving after
    /// completion must never rewrite it. `Idle` carries no frequency.
    pub fn set_frequency(&mut self, hz: f64) -> bool {
        match self {
            QsoState::CallingCq { frequency, .. }
            | QsoState::RespondingToCq { frequency, .. }
            | QsoState::WaitingForReport { frequency, .. }
            | QsoState::SendingReport { frequency, .. }
            | QsoState::WaitingForConfirmation { frequency, .. }
            | QsoState::SendingConfirmation { frequency, .. } => {
                *frequency = hz;
                true
            }
            QsoState::Contest(ContestState::ExchangingInfo { frequency, .. }) => {
                *frequency = hz;
                true
            }
            _ => false,
        }
    }

    /// Get the other station's callsign if known
    pub fn their_callsign(&self) -> Option<&str> {
        match self {
            QsoState::RespondingToCq {
                target_callsign, ..
            } => Some(target_callsign),
            QsoState::WaitingForReport { their_callsign, .. }
            | QsoState::SendingReport { their_callsign, .. }
            | QsoState::WaitingForConfirmation { their_callsign, .. }
            | QsoState::SendingConfirmation { their_callsign, .. }
            | QsoState::Completed { their_callsign, .. } => Some(their_callsign),
            QsoState::Contest(ContestState::ExchangingInfo { their_callsign, .. }) => {
                Some(their_callsign)
            }
            QsoState::Contest(ContestState::ContestCompleted { their_callsign, .. }) => {
                Some(their_callsign)
            }
            _ => None,
        }
    }

    /// Get the duration of the current state
    pub fn state_duration(&self, now: UtcTimestamp) -> Option<SignedDuration> {
        let start_time = match self {
            QsoState::CallingCq { started_at, .. }
            | QsoState::RespondingToCq { started_at, .. }
            | QsoState::WaitingForReport { started_at, .. }
            | QsoState::SendingReport { started_at, .. }
            | QsoState::WaitingForConfirmation { started_at, .. }
            | QsoState::SendingConfirmation { started_at, .. } => Some(*started_at),
            QsoState::Contest(ContestState::ExchangingInfo { started_at, .. }) => Some(*started_at),
            _ => None,
        };

        start_time.map(|start| now - start)
    }
}

/// A read-only, role-aware display ladder for an in-progress QSO.
///
/// Derived from a [`QsoState`] plus the [`CallInitiation`] of the QSO. The
/// ladder shows the canonical FT8 exchange sequence as a row of rungs, which
/// rungs are ours to transmit, where we currently are, and human-readable
/// "now"/"next" lines. Intended purely for the UI; carries no QSO-engine
/// semantics over the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QsoLadderView {
    /// Rung labels, left-to-right.
    pub labels: Vec<&'static str>,
    /// Per-rung flag: `true` if the message at that rung is one WE transmit.
    pub ours: Vec<bool>,
    /// Index of the current rung (where we are right now).
    pub index: usize,
    /// What we're doing this moment (e.g. "sending R-15").
    pub now: String,
    /// What we expect next (e.g. "expect their RR73").
    pub next: String,
}

impl QsoState {
    /// Derive a [`QsoLadderView`] for this state given the QSO's [`QsoRole`].
    /// Returns `None` for terminal states (Completed/Failed), Idle, and
    /// Contest.
    ///
    /// The middle states (`WaitingForReport`, `SendingReport`,
    /// `WaitingForConfirmation`) are shared by both roles but ride DIFFERENT
    /// ladders — a CQer in `WaitingForReport` has already sent CQ and our
    /// report, and is waiting for the caller's R-report; a Caller in
    /// `WaitingForReport` has sent its grid and is waiting for the CQer's
    /// report. The `role` argument disambiguates so the panel shows the right
    /// rungs and now/next lines for each side.
    pub fn ladder_view(&self, role: QsoRole) -> Option<QsoLadderView> {
        // CQer ladder: we called CQ. Rungs: CQ → Grid(theirs) → Rpt(ours) →
        // R-Rpt(theirs) → RR73(ours).
        const CQER_LABELS: [&str; 5] = ["CQ", "Grid", "Rpt", "R-Rpt", "RR73"];
        const CQER_OURS: [bool; 5] = [true, false, true, false, true];
        // Caller ladder: we answered/called them. Rungs: Grid(ours) →
        // Rpt(theirs) → R-Rpt(ours) → RR73(theirs) → 73(ours).
        const CALLER_LABELS: [&str; 5] = ["Grid", "Rpt", "R-Rpt", "RR73", "73"];
        const CALLER_OURS: [bool; 5] = [true, false, true, false, true];

        let cqer = matches!(role, QsoRole::Cqer);

        match self {
            QsoState::CallingCq { .. } => Some(QsoLadderView {
                labels: CQER_LABELS.to_vec(),
                ours: CQER_OURS.to_vec(),
                index: 0,
                now: "calling CQ".to_string(),
                next: "expect a caller".to_string(),
            }),
            QsoState::SendingConfirmation { .. } => Some(QsoLadderView {
                labels: CQER_LABELS.to_vec(),
                ours: CQER_OURS.to_vec(),
                index: 4,
                now: "sending RR73".to_string(),
                next: "their 73 — QSO logged".to_string(),
            }),
            QsoState::RespondingToCq { .. } => Some(QsoLadderView {
                labels: CALLER_LABELS.to_vec(),
                ours: CALLER_OURS.to_vec(),
                index: 0,
                now: "sending our grid/call".to_string(),
                next: "expect their report".to_string(),
            }),
            // CQer: caller answered (our CQ → their grid), we now wait to send
            // our report. Caller: we sent grid, we wait for their report.
            QsoState::WaitingForReport { .. } if cqer => Some(QsoLadderView {
                labels: CQER_LABELS.to_vec(),
                ours: CQER_OURS.to_vec(),
                index: 1,
                now: "caller answered".to_string(),
                next: "we send their report".to_string(),
            }),
            QsoState::WaitingForReport { .. } => Some(QsoLadderView {
                labels: CALLER_LABELS.to_vec(),
                ours: CALLER_OURS.to_vec(),
                index: 1,
                now: "waiting".to_string(),
                next: "their signal report".to_string(),
            }),
            // CQer: sending the caller their report; expect their R-report.
            QsoState::SendingReport { our_report, .. } if cqer => Some(QsoLadderView {
                labels: CQER_LABELS.to_vec(),
                ours: CQER_OURS.to_vec(),
                index: 2,
                now: format!("sending {our_report:+}"),
                next: "expect their R-report".to_string(),
            }),
            QsoState::SendingReport { our_report, .. } => Some(QsoLadderView {
                labels: CALLER_LABELS.to_vec(),
                ours: CALLER_OURS.to_vec(),
                index: 2,
                now: format!("sending R{our_report:+}"),
                next: "expect their RR73".to_string(),
            }),
            // CQer: got the caller's R-report, we now send RR73 to close.
            QsoState::WaitingForConfirmation { .. } if cqer => Some(QsoLadderView {
                labels: CQER_LABELS.to_vec(),
                ours: CQER_OURS.to_vec(),
                index: 4,
                now: "sending RR73".to_string(),
                next: "their 73 — QSO logged".to_string(),
            }),
            QsoState::WaitingForConfirmation { .. } => Some(QsoLadderView {
                labels: CALLER_LABELS.to_vec(),
                ours: CALLER_OURS.to_vec(),
                index: 3,
                now: "waiting".to_string(),
                next: "their RR73 — we log + send 73".to_string(),
            }),
            QsoState::Idle
            | QsoState::Completed { .. }
            | QsoState::Failed { .. }
            | QsoState::Contest(_) => None,
        }
    }
}

impl MessageType {
    /// Check if this message type is addressed to a specific station
    pub fn is_addressed_to(&self, callsign: &str) -> bool {
        match self {
            MessageType::CqResponse {
                calling_station, ..
            } => calling_station == callsign,
            MessageType::SignalReport { to_station, .. }
            | MessageType::ReportAck { to_station, .. }
            | MessageType::FinalConfirmation { to_station, .. }
            | MessageType::SeventyThree { to_station, .. }
            | MessageType::ContestExchange { to_station, .. }
            | MessageType::ContestReply { to_station, .. } => to_station == callsign,
            _ => false,
        }
    }

    /// The sender's displayed callsign, if this message type carries one.
    ///
    /// Used by the compound-callsign equivalence logic (catalog C18): when the
    /// DX's displayed call changes compound↔base mid-QSO, we keep the
    /// most-complete form (the compound carries DX/portable info) for logging
    /// while still matching the partner via `callsigns_match`. Returns `None`
    /// for message types with no single sender field (e.g. `NonStandard`).
    pub fn sender_callsign(&self) -> Option<&str> {
        match self {
            MessageType::Cq { callsign, .. } => Some(callsign),
            MessageType::CqResponse {
                responding_station, ..
            } => Some(responding_station),
            MessageType::SignalReport { from_station, .. }
            | MessageType::ReportAck { from_station, .. }
            | MessageType::FinalConfirmation { from_station, .. }
            | MessageType::SeventyThree { from_station, .. }
            | MessageType::ContestExchange { from_station, .. }
            | MessageType::ContestReply { from_station, .. } => Some(from_station),
            MessageType::NonStandard { .. } => None,
        }
    }

    /// The decoded addressee callsign, when this message carries one.
    pub fn addressee_callsign(&self) -> Option<&str> {
        match self {
            MessageType::CqResponse {
                calling_station, ..
            } => Some(calling_station),
            MessageType::SignalReport { to_station, .. }
            | MessageType::ReportAck { to_station, .. }
            | MessageType::FinalConfirmation { to_station, .. }
            | MessageType::SeventyThree { to_station, .. }
            | MessageType::ContestExchange { to_station, .. }
            | MessageType::ContestReply { to_station, .. } => Some(to_station),
            MessageType::Cq { .. } | MessageType::NonStandard { .. } => None,
        }
    }

    /// Check if this message type is from a specific station
    pub fn is_from(&self, callsign: &str) -> bool {
        match self {
            MessageType::Cq { callsign: call, .. } => call == callsign,
            MessageType::CqResponse {
                responding_station, ..
            } => responding_station == callsign,
            MessageType::SignalReport { from_station, .. }
            | MessageType::ReportAck { from_station, .. }
            | MessageType::FinalConfirmation { from_station, .. }
            | MessageType::SeventyThree { from_station, .. }
            | MessageType::ContestExchange { from_station, .. }
            | MessageType::ContestReply { from_station, .. } => from_station == callsign,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PAN-72 final review (finding 4): `set_frequency` is the mutable
    /// sibling of `frequency()` for ACTIVE states only. Terminal states hold
    /// the historical record of where the QSO actually happened and must not
    /// be rewritten by a late TX-offset action.
    #[test]
    fn set_frequency_writes_active_states_and_refuses_terminal_ones() {
        let mut calling = QsoState::CallingCq {
            frequency: 1000.0,
            started_at: UtcTimestamp::now(),
            call_count: 1,
        };
        assert!(calling.set_frequency(1750.0));
        assert_eq!(calling.frequency(), Some(1750.0));

        // `Completed` is readable through `frequency()` but deliberately not
        // writable -- rewriting it would falsify the logged QSO.
        let mut completed = QsoState::Completed {
            their_callsign: "K1DEF".to_string(),
            frequency: 1000.0,
            completed_at: UtcTimestamp::now(),
            our_report: -10,
            their_report: -12,
            grid_square: None,
            duration_seconds: 60,
        };
        assert!(!completed.set_frequency(1750.0));
        assert_eq!(
            completed.frequency(),
            Some(1000.0),
            "a completed QSO's logged frequency must be immutable here"
        );

        // `Idle` carries no frequency at all.
        let mut idle = QsoState::Idle;
        assert!(!idle.set_frequency(1750.0));
        assert_eq!(idle.frequency(), None);
    }

    /// A minimal, fully-populated `QsoMetadata` for serde round-trip tests.
    fn test_metadata(their_callsign: &str) -> QsoMetadata {
        QsoMetadata {
            cq_modifier: None,
            qso_id: Uuid::new_v4(),
            our_callsign: "K5ARH".to_string(),
            their_callsign: Some(their_callsign.to_string()),
            frequency: 14_074_000.0,
            completed_rf_frequency_hz: None,
            mode: "FT8".to_string(),
            first_answer_at: None,
            start_time: UtcTimestamp::now(),
            end_time: None,
            reports: SignalReports::default(),
            grids: GridSquares::default(),
            their_state: None,
            contest_info: None,
            tags: HashMap::new(),
            adif_field_types: HashMap::new(),
            notes: None,
            tx_parity: None,
            tx_parity_provisional: false,
            initiated_by: CallInitiation::default(),
            role: QsoRole::default(),
            call_count: 0,
            first_call_at: None,
            last_call_at: None,
            progressed_this_cycle: false,
            stall_cycles: 0,
            last_known_good_offset_hz: None,
            advance_generation: 0,
            pre_switch_offset: None,
            hound: false,
            partner_freq: None,
            pending_freq_drift: None,
            hound_qsyed: false,
            fox: false,
            remote_origin: false,
            remote_client_key_id: None,
        }
    }

    #[test]
    fn qso_metadata_deserializes_without_their_state() {
        // Back-compat: rows written before PAN-85 have no `their_state` key.
        let json = serde_json::to_value(test_metadata("W5ABC")).unwrap();
        let mut obj = json.as_object().unwrap().clone();
        obj.remove("their_state");
        let back: QsoMetadata = serde_json::from_value(obj.into()).unwrap();
        assert!(back.their_state.is_none());
    }

    /// PAN-50: a `ContestInfo` row written before the scoring stamp existed
    /// (key absent) deserializes through the custom row deserializer with
    /// `scoring: None`, and a stamped row round-trips.
    #[test]
    fn contest_info_deserializes_without_and_with_scoring_stamp() {
        let stamped = ContestInfo {
            contest_name: "us-state-qso-party".to_string(),
            category: String::new(),
            serials: ContestSerials {
                sent: None,
                received: None,
            },
            points: 0,
            multiplier: None,
            adif_contest_id: None,
            scoring: Some(crate::contest::scoring::ContestScoringStamp {
                instance_id: "KSQP-2026-K5ARH".to_string(),
                rules_id: crate::contest::scoring::KSQP_FT_2026.to_string(),
            }),
        };
        let json = serde_json::to_string(&stamped).unwrap();
        let round: ContestInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(round.scoring, stamped.scoring);

        // Pre-PAN-50 row: no `scoring` key at all.
        let mut obj = serde_json::to_value(&stamped)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        obj.remove("scoring");
        let legacy: ContestInfo = serde_json::from_value(obj.into()).unwrap();
        assert!(legacy.scoring.is_none());
        assert_eq!(legacy.contest_name, "us-state-qso-party");
    }

    /// PAN-214: a QSO pancetta logs itself carries no type indicators, and its
    /// stored JSON stays exactly as it was before the field existed.
    #[test]
    fn metadata_without_field_types_serializes_as_before() {
        let metadata = test_metadata("W5ABC");
        assert!(metadata.adif_field_types.is_empty());

        let json = serde_json::to_string(&metadata).unwrap();

        assert!(!json.contains("adif_field_types"), "{json}");
    }

    #[test]
    fn rejection_reason_classify_maps_each_verification_outcome() {
        use RejectionReason as R;
        assert_eq!(R::classify(true, true), None);
        assert_eq!(R::classify(false, true), Some(R::SenderNotPartner));
        assert_eq!(R::classify(true, false), Some(R::AddresseeNotUs));
        assert_eq!(
            R::classify(false, false),
            Some(R::SenderAndAddresseeMismatch)
        );
    }

    #[test]
    fn rejection_reason_as_str_is_stable_and_distinct() {
        use RejectionReason as R;
        let all = [
            R::SenderNotPartner,
            R::AddresseeNotUs,
            R::SenderAndAddresseeMismatch,
            R::UnsafeCompoundUpgrade,
        ];
        assert_eq!(R::SenderNotPartner.as_str(), "sender-not-partner");
        assert_eq!(R::AddresseeNotUs.as_str(), "addressee-not-us");
        assert_eq!(
            R::SenderAndAddresseeMismatch.as_str(),
            "sender-and-addressee-mismatch"
        );
        assert_eq!(R::UnsafeCompoundUpgrade.as_str(), "unsafe-compound-upgrade");
        let unique: std::collections::HashSet<_> = all.iter().map(|r| r.as_str()).collect();
        assert_eq!(unique.len(), all.len(), "as_str() must be injective");
    }

    #[test]
    fn rejection_reason_round_trips_through_serde() {
        let r = RejectionReason::SenderNotPartner;
        let json = serde_json::to_string(&r).expect("serialize");
        let back: RejectionReason = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(r, back);
    }

    #[test]
    fn test_qso_state_terminal() {
        let completed = QsoState::Completed {
            their_callsign: "W1ABC".to_string(),
            their_report: -15,
            our_report: -10,
            frequency: 14074000.0,
            grid_square: Some("FN42".to_string()),
            completed_at: UtcTimestamp::now(),
            duration_seconds: 120,
        };
        assert!(completed.is_terminal());
        assert!(!completed.is_active());

        let active = QsoState::WaitingForReport {
            their_callsign: "W1ABC".to_string(),
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
            their_grid: None,
            our_report: -10,
        };
        assert!(!active.is_terminal());
        assert!(active.is_active());

        let idle = QsoState::Idle;
        assert!(!idle.is_terminal());
        assert!(!idle.is_active());
    }

    #[test]
    fn test_ladder_view_caller_flow() {
        let resp = QsoState::RespondingToCq {
            target_callsign: "W1ABC".to_string(),
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
        };
        let v = resp.ladder_view(QsoRole::Caller).unwrap();
        assert_eq!(v.index, 0);
        assert_eq!(v.ours, vec![true, false, true, false, true]);
        assert_eq!(v.labels, vec!["Grid", "Rpt", "R-Rpt", "RR73", "73"]);
        assert!(v.now.contains("grid"));
        assert!(!v.next.is_empty());

        let wait_rpt = QsoState::WaitingForReport {
            their_callsign: "W1ABC".to_string(),
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
            their_grid: None,
            our_report: -10,
        };
        let v = wait_rpt.ladder_view(QsoRole::Caller).unwrap();
        assert_eq!(v.index, 1);
        assert!(v.now.contains("waiting"));
        assert!(v.next.contains("report"));

        let send_rpt = QsoState::SendingReport {
            their_callsign: "W1ABC".to_string(),
            their_report: Some(-12),
            our_report: -15,
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
        };
        let v = send_rpt.ladder_view(QsoRole::Caller).unwrap();
        assert_eq!(v.index, 2);
        assert!(
            v.now.contains("-15"),
            "now-string should contain signed report: {}",
            v.now
        );
        assert!(!v.next.is_empty());

        let send_rpt_pos = QsoState::SendingReport {
            their_callsign: "W1ABC".to_string(),
            their_report: None,
            our_report: 5,
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
        };
        let v = send_rpt_pos.ladder_view(QsoRole::Caller).unwrap();
        assert!(
            v.now.contains("+5"),
            "now-string should contain signed report: {}",
            v.now
        );

        let wait_conf = QsoState::WaitingForConfirmation {
            their_callsign: "W1ABC".to_string(),
            their_report: -10,
            our_report: -15,
            frequency: 14074000.0,
            grid_square: None,
            started_at: UtcTimestamp::now(),
        };
        let v = wait_conf.ladder_view(QsoRole::Caller).unwrap();
        assert_eq!(v.index, 3);
        assert!(v.now.contains("waiting"));
        assert!(!v.next.is_empty());
    }

    #[test]
    fn test_ladder_view_cqer_role_shared_states() {
        // The middle states ride the CQer ladder when role == Cqer.
        let wait_rpt = QsoState::WaitingForReport {
            their_callsign: "W1ABC".to_string(),
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
            their_grid: None,
            our_report: -10,
        };
        let v = wait_rpt.ladder_view(QsoRole::Cqer).unwrap();
        assert_eq!(v.labels, vec!["CQ", "Grid", "Rpt", "R-Rpt", "RR73"]);
        assert_eq!(v.index, 1);

        let send_rpt = QsoState::SendingReport {
            their_callsign: "W1ABC".to_string(),
            their_report: None,
            our_report: -7,
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
        };
        let v = send_rpt.ladder_view(QsoRole::Cqer).unwrap();
        assert_eq!(v.labels, vec!["CQ", "Grid", "Rpt", "R-Rpt", "RR73"]);
        assert_eq!(v.index, 2);
        assert!(v.now.contains("-7"), "cqer now: {}", v.now);

        let wait_conf = QsoState::WaitingForConfirmation {
            their_callsign: "W1ABC".to_string(),
            their_report: -10,
            our_report: -15,
            frequency: 14074000.0,
            grid_square: None,
            started_at: UtcTimestamp::now(),
        };
        let v = wait_conf.ladder_view(QsoRole::Cqer).unwrap();
        assert_eq!(v.labels, vec!["CQ", "Grid", "Rpt", "R-Rpt", "RR73"]);
        assert_eq!(v.index, 4);
        assert!(v.now.contains("RR73"));
    }

    #[test]
    fn test_ladder_view_cqer_flow() {
        let cq = QsoState::CallingCq {
            frequency: 14074000.0,
            started_at: UtcTimestamp::now(),
            call_count: 1,
        };
        let v = cq.ladder_view(QsoRole::Cqer).unwrap();
        assert_eq!(v.index, 0);
        assert_eq!(v.labels, vec!["CQ", "Grid", "Rpt", "R-Rpt", "RR73"]);
        assert_eq!(v.ours, vec![true, false, true, false, true]);
        assert!(v.now.contains("CQ"));
        assert!(!v.next.is_empty());

        let send_conf = QsoState::SendingConfirmation {
            their_callsign: "W1ABC".to_string(),
            their_report: -10,
            our_report: -15,
            frequency: 14074000.0,
            grid_square: None,
            started_at: UtcTimestamp::now(),
        };
        let v = send_conf.ladder_view(QsoRole::Cqer).unwrap();
        assert_eq!(v.index, 4);
        assert!(v.now.contains("RR73"));
        assert!(!v.next.is_empty());
    }

    #[test]
    fn test_ladder_view_terminal_none() {
        let completed = QsoState::Completed {
            their_callsign: "W1ABC".to_string(),
            their_report: -15,
            our_report: -10,
            frequency: 14074000.0,
            grid_square: None,
            completed_at: UtcTimestamp::now(),
            duration_seconds: 120,
        };
        assert!(completed.ladder_view(QsoRole::Caller).is_none());

        let failed = QsoState::Failed {
            reason: QsoFailureReason::UserCancelled,
            failed_at: UtcTimestamp::now(),
            last_state: Box::new(QsoState::Idle),
        };
        assert!(failed.ladder_view(QsoRole::Caller).is_none());

        assert!(QsoState::Idle.ladder_view(QsoRole::Caller).is_none());
    }

    #[test]
    fn test_message_addressing() {
        let msg = MessageType::SignalReport {
            to_station: "W1ABC".to_string(),
            from_station: "K1DEF".to_string(),
            report: -15,
        };

        assert!(msg.is_addressed_to("W1ABC"));
        assert!(!msg.is_addressed_to("K1DEF"));
        assert!(msg.is_from("K1DEF"));
        assert!(!msg.is_from("W1ABC"));
    }

    #[test]
    fn supervisor_restart_is_a_qso_failure_reason() {
        // Mirrors the other QsoFailureReason variants' coverage: PartialEq
        // (compared elsewhere via assert_eq! on emitted QsoFailed events)
        // and that it round-trips through the Failed state exactly like
        // every other reason (see test_ladder_view_terminal_none above).
        let reason = QsoFailureReason::SupervisorRestart;
        assert_eq!(reason, QsoFailureReason::SupervisorRestart);
        assert_ne!(reason, QsoFailureReason::Timeout);

        let failed = QsoState::Failed {
            reason: QsoFailureReason::SupervisorRestart,
            failed_at: UtcTimestamp::now(),
            last_state: Box::new(QsoState::Idle),
        };
        assert!(failed.ladder_view(QsoRole::Caller).is_none());
    }

    #[test]
    fn component_crash_is_a_distinct_qso_failure_reason() {
        let reason = QsoFailureReason::ComponentCrash("Hamlib".to_string());
        assert_ne!(reason, QsoFailureReason::SupervisorRestart);

        let failed = QsoState::Failed {
            reason: reason.clone(),
            failed_at: UtcTimestamp::now(),
            last_state: Box::new(QsoState::Idle),
        };
        assert!(matches!(
            &failed,
            QsoState::Failed {
                reason: failed_reason,
                last_state,
                ..
            } if failed_reason == &reason && **last_state == QsoState::Idle
        ));
        assert!(failed.ladder_view(QsoRole::Caller).is_none());
    }

    #[test]
    fn contest_reply_is_addressed_to_the_to_station() {
        let msg = MessageType::ContestReply {
            to_station: "K5ARH".to_string(),
            from_station: "K5TD".to_string(),
            grid: "EM40".to_string(),
            is_ack: true,
        };
        assert!(msg.is_addressed_to("K5ARH"));
        assert!(!msg.is_addressed_to("K5TD"));
    }

    #[test]
    fn contest_reply_sender_and_addressee_callsigns() {
        let msg = MessageType::ContestReply {
            to_station: "K5ARH".to_string(),
            from_station: "K5TD".to_string(),
            grid: "EM40".to_string(),
            is_ack: true,
        };
        assert_eq!(msg.sender_callsign(), Some("K5TD"));
        assert_eq!(msg.addressee_callsign(), Some("K5ARH"));
        assert!(msg.is_from("K5TD"));
        assert!(!msg.is_from("K5ARH"));
    }
}
