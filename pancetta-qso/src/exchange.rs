//! Message exchange logic for FT8 QSO operations
//!
//! This module handles the parsing and generation of FT8 messages
//! according to the standard protocol and contest variations.

use crate::states::*;
use lazy_static::lazy_static;
use pancetta_core::time::UtcTimestamp;
use regex::Regex;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Message parsing and generation errors
#[derive(Debug, Error)]
pub enum ExchangeError {
    #[error("Invalid message format: {message}")]
    InvalidFormat { message: String },

    #[error("Invalid callsign: {callsign}")]
    InvalidCallsign { callsign: String },

    #[error("Invalid grid square: {grid}")]
    InvalidGrid { grid: String },

    #[error("Invalid signal report: {report}")]
    InvalidReport { report: String },

    #[error("Unsupported message type")]
    UnsupportedType,

    #[error("Message parsing error: {details}")]
    ParseError { details: String },

    #[error("Missing capture group {group} in message: {message}")]
    MissingCapture { group: usize, message: String },

    /// PAN-305: persisting the next contest serial failed. The destination
    /// still holds the last successfully saved value (the write is atomic);
    /// no contest response was produced for an unpersisted serial.
    #[error("Failed to persist contest serial at {}: {source}", path.display())]
    SerialPersistence {
        path: PathBuf,
        #[source]
        source: pancetta_config::ConfigError,
    },
}

/// FT8 message exchange handler
pub struct MessageExchange {
    /// Our callsign for message validation
    our_callsign: String,

    /// Contest mode configuration
    contest_mode: Option<ContestExchangeConfig>,

    /// Next contest serial number (incremented on each use)
    contest_serial: std::sync::atomic::AtomicU32,

    /// Path for persisting the contest serial number across restarts
    serial_persist_path: Option<PathBuf>,
}

/// Contest exchange configuration
#[derive(Debug, Clone)]
pub struct ContestExchangeConfig {
    /// Contest name
    pub contest_name: String,

    /// Exchange format (e.g., "RST + Serial", "RST + State")
    pub exchange_format: ExchangeFormat,

    /// Our contest exchange
    pub our_exchange: String,
}

/// Contest exchange formats
#[derive(Debug, Clone, PartialEq)]
pub enum ExchangeFormat {
    /// RST + Serial number
    RstSerial,

    /// RST + State/Province
    RstState,

    /// RST + Grid square
    RstGrid,

    /// Custom format
    Custom(String),
}

lazy_static! {
    /// Callsign validation regex
    static ref CALLSIGN_REGEX: Regex = Regex::new(
        r"^[A-Z0-9]{1,3}[0-9][A-Z0-9]{0,3}[A-Z]$|^[A-Z]{1,2}[0-9][A-Z0-9]{0,4}$"
    ).unwrap();

    /// A callsign TOKEN as it can appear inside a decoded FT8 message's
    /// rendered text: either a normal (possibly compound) callsign, or an
    /// i3=4 hash-rendered callsign — `"<K5ARH>"` (resolved 12-bit hash) or
    /// `"<...>"` (unresolved hash-miss placeholder), exactly as
    /// `Ft8Message`'s `Display` impl (pancetta-ft8/src/message.rs) renders
    /// them. PAN-17 round 2 (Codex review #248, finding 2): without the
    /// bracketed alternative, a reply FROM a compound-callsign station
    /// whose OTHER call renders as a hash never matched any pattern below,
    /// fell through to `NonStandard`, and never reached the QSO state
    /// machine.
    static ref CALL_TOKEN: &'static str = r"(?:[A-Z0-9/]+|<[.A-Z0-9/]*>)";

    /// CQ message patterns
    static ref CQ_PATTERNS: Vec<Regex> = vec![
        Regex::new(&format!(r"^CQ\s+({t})(?:\s+([A-R]{{2}}[0-9]{{2}}(?:[A-X]{{2}})?))?$", t = *CALL_TOKEN)).unwrap(),
        Regex::new(&format!(r"^CQ\s+([A-Z]+|[0-9]{{3}})\s+({t})(?:\s+([A-R]{{2}}[0-9]{{2}}(?:[A-X]{{2}})?))?$", t = *CALL_TOKEN)).unwrap(),
    ];

    /// Standard QSO message patterns
    static ref QSO_PATTERNS: Vec<Regex> = vec![
        // Response to CQ: "W1ABC K1DEF FN31"
        Regex::new(&format!(r"^({t})\s+({t})(?:\s+([A-R]{{2}}[0-9]{{2}}(?:[A-X]{{2}})?))?$", t = *CALL_TOKEN)).unwrap(),
        // Signal report: "K1DEF W1ABC -15" or "K1DEF W1ABC R-12"
        Regex::new(&format!(r"^({t})\s+({t})\s+(R? ?[+-]?\d{{1,2}})$", t = *CALL_TOKEN)).unwrap(),
        // Final confirmation: "W1ABC K1DEF RR73" / "W1ABC K1DEF RRR" / "W1ABC K1DEF 73"
        Regex::new(&format!(r"^({t})\s+({t})\s+(RR73|RRR|73)$", t = *CALL_TOKEN)).unwrap(),
        // Contest exchange: "W1ABC K1DEF 599 001"
        Regex::new(&format!(r"^({t})\s+({t})\s+(\d{{3}})\s+(\d{{3,4}})$", t = *CALL_TOKEN)).unwrap(),
    ];
}

// `base_callsign`/`callsigns_match` moved to `pancetta-core` (shared by the
// QSO engine and the TUI); re-exported here so every existing pancetta-qso
// caller and test keeps compiling unchanged.
pub use pancetta_core::callsign::{base_callsign, callsigns_match};

/// Uppercase 4/6-character Maidenhead grid check — the exchange wire
/// format's grid policy, backed by core semantic validation instead of a
/// private regex (PAN-330). Field letters A–R, square digits, optional
/// subsquare letters A–X, all uppercase (`FN42`, `FN42AB`).
fn is_exchange_grid(grid: &str) -> bool {
    matches!(grid.len(), 4 | 6)
        && grid
            .chars()
            .all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase())
        && pancetta_core::gridsquare::validate_grid(grid).is_ok()
}

/// Split a (possibly compound) callsign into its base and the *extra*
/// (non-base) `/`-separated tokens, uppercased.
///
/// Returns `(base, extras)` where `base` is [`base_callsign`] and `extras`
/// is every other non-empty component in original order. A bare call yields
/// an empty `extras` vector.
fn split_compound(callsign: &str) -> (String, Vec<String>) {
    let upper = callsign.trim().to_uppercase();
    let base = base_callsign(&upper);
    let extras: Vec<String> = upper
        .split('/')
        .filter(|c| !c.is_empty() && *c != base)
        .map(|c| c.to_string())
        .collect();
    (base, extras)
}

/// Is `token` a recognized compound prefix/suffix token?
///
/// Reuses the SAME rule [`MessageExchange::validate_callsign`] applies to the
/// non-base components of a compound call: a short (1–4 char) purely
/// alphanumeric token. This covers country prefixes (`EA8`, `VK9`), portable
/// suffixes (`P`, `M`, `MM`, `R`, `QRP`), and a single reassignment digit
/// (`4`). Anything longer or containing punctuation (the kind of arbitrary
/// junk an RF attacker would wrap around a known base, e.g. `BOGUS9`) is
/// rejected.
fn is_recognized_affix_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 4 && token.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Normalize a callsign token as it appears in decoded FT8 message text.
///
/// A RESOLVED i3=4 hash render (`"<K5ARH>"` — see `Ft8Message`'s Display
/// impl, pancetta-ft8/src/message.rs) is unwrapped to the plain callsign it
/// represents (`"K5ARH"`) so it flows into `MessageType` — and from there
/// into latched QSO state (`their_callsign`), sender verification, and
/// outgoing message generation — exactly like any other decoded callsign.
///
/// PAN-17 round 3 (Codex re-review of PR #248, finding 3): without this,
/// the STILL-bracketed literal got latched as `their_callsign`. The
/// round-2 unencodable-message watchdog
/// (`pancetta-qso::qso_manager::callsign_is_wire_representable`) correctly
/// treats `<`/`>` as outside the wire charset — so a resolved hash
/// callsign was self-sabotaging its own QSO via that very watchdog.
///
/// The UNRESOLVED hash-miss placeholder `"<...>"` is left untouched — there
/// is no real callsign to normalize it to; callers still route/validate it
/// via the bracket-shape branch (`MessageExchange::validate_callsign`), and
/// `pancetta_core::callsign::callsigns_match` still refuses to match it
/// against anything.
fn normalize_callsign_token(token: &str) -> String {
    match token.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        Some(inner) if !inner.is_empty() && !inner.bytes().all(|b| b == b'.') => inner.to_string(),
        _ => token.to_string(),
    }
}

/// Decide whether `candidate` may safely *upgrade* the latched logged
/// callsign `latched` to a more-complete compound form.
///
/// This guards the ADIF-logged `their_callsign` against an RF attacker who,
/// knowing a partner's on-air base call, signs a state-appropriate frame with
/// an ARBITRARY prefix/suffix wrapped around that base (e.g.
/// `BOGUS9/G8BCG/MM`) to rewrite the logged callsign to a call of their
/// choosing. We accept the upgrade ONLY when ALL of:
///   - `candidate` is strictly longer than `latched` (the upgrade is a
///     lengthening, never a downgrade), AND
///   - both share the same [`base_callsign`] (same station per
///     [`callsigns_match`]), AND
///   - every extra (non-base) token in `candidate` is a recognized
///     prefix/suffix token ([`is_recognized_affix_token`]) — no junk, AND
///   - the upgrade only ADDS affix tokens: every extra token already present
///     on `latched` is still present on `candidate` (so a *different*
///     prefix/suffix never silently replaces the latched one — that is a
///     suspicious substitution, not a completion).
///
/// The motivating legitimate case — latched bare base `G8BCG`, later seen as
/// the single standard compound `EA8/G8BCG` — is accepted (latched has no
/// extras, candidate adds one recognized prefix). An attacker's
/// `BOGUS9/G8BCG` is rejected (`BOGUS9` is not a recognized token), and a
/// prefix swap on an already-compound latched call (`EA8/G8BCG` → `FR/G8BCG`)
/// is rejected (the latched `EA8` token is missing from the candidate).
pub fn is_safe_compound_upgrade(latched: &str, candidate: &str) -> bool {
    let lu = latched.trim().to_uppercase();
    let cu = candidate.trim().to_uppercase();

    // Must be a strict lengthening of the same station.
    if cu.len() <= lu.len() || !callsigns_match(&lu, &cu) {
        return false;
    }

    let (_l_base, l_extras) = split_compound(&lu);
    let (_c_base, c_extras) = split_compound(&cu);

    // Every extra token on the candidate must be a recognized affix token —
    // reject arbitrary junk wrapped around the known base.
    if !c_extras.iter().all(|t| is_recognized_affix_token(t)) {
        return false;
    }

    // The upgrade may only ADD affix tokens, never replace a latched one with
    // a different value. Every token already latched must survive.
    if !l_extras.iter().all(|t| c_extras.contains(t)) {
        return false;
    }

    true
}

impl MessageExchange {
    /// Create a new message exchange handler.
    ///
    /// The contest serial number is loaded from `<data-dir>/contest_serial.txt`
    /// (PAN-376: `--data-dir`, else `~/.pancetta`) if that file exists, so it
    /// persists across restarts.
    pub fn new(our_callsign: String) -> Self {
        let serial_persist_path: Option<PathBuf> =
            pancetta_core::data_dir::try_current().map(|d| d.join("contest_serial.txt"));

        let starting_serial = serial_persist_path
            .as_deref()
            .map(Self::load_serial)
            .unwrap_or(1);

        Self {
            our_callsign,
            contest_mode: None,
            contest_serial: std::sync::atomic::AtomicU32::new(starting_serial),
            serial_persist_path,
        }
    }

    /// Save the next contest serial number to the persistence file.
    ///
    /// The write goes through [`pancetta_config::Config::write_secure_atomic`]
    /// (PAN-305): a synced temporary sibling is atomically renamed over the
    /// destination, so a crash mid-write can never truncate the previous
    /// value and reset numbering to 001. Failures are returned to the caller
    /// — an unpersisted serial must not silently produce a contest response.
    fn save_serial(&self, serial: u32) -> Result<(), ExchangeError> {
        if let Some(ref path) = self.serial_persist_path {
            pancetta_config::Config::write_secure_atomic(path, &serial.to_string()).map_err(
                |source| ExchangeError::SerialPersistence {
                    path: path.clone(),
                    source,
                },
            )?;
        }
        Ok(())
    }

    /// Load a contest serial number from `path`.
    ///
    /// Returns 1 if the file does not exist or cannot be parsed.
    fn load_serial(path: &Path) -> u32 {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(1)
    }

    /// Enable contest mode
    pub fn set_contest_mode(&mut self, config: ContestExchangeConfig) {
        self.contest_mode = Some(config);
    }

    /// Disable contest mode
    pub fn disable_contest_mode(&mut self) {
        self.contest_mode = None;
    }

    /// Parse an incoming FT8 message
    pub fn parse_message(&self, message: &str) -> Result<MessageType, ExchangeError> {
        let message = message.trim().to_uppercase();

        // Try CQ patterns first
        if message.starts_with("CQ") {
            return self.parse_cq_message(&message);
        }

        // Try standard QSO patterns
        for pattern in QSO_PATTERNS.iter() {
            if let Some(captures) = pattern.captures(&message) {
                return self.parse_qso_message(&message, captures);
            }
        }

        // Handle non-standard messages
        Ok(MessageType::NonStandard { text: message })
    }

    /// Generate an outgoing FT8 message
    pub fn generate_message(&self, message_type: &MessageType) -> Result<String, ExchangeError> {
        match message_type {
            // PAN-573: one builder for our own CQ, shared with the autonomous
            // operator; a plain CQ renders byte-identically to before.
            MessageType::Cq {
                callsign,
                grid,
                modifier,
            } => Ok(pancetta_core::ft8_tokens::cq_text(
                modifier.as_deref(),
                callsign,
                grid.as_deref(),
            )),

            MessageType::CqResponse {
                calling_station,
                responding_station,
                grid,
            } => match outbound_grid_field(grid.as_deref()) {
                Some(grid) => Ok(format!(
                    "{} {} {}",
                    calling_station, responding_station, grid
                )),
                None => Ok(format!("{} {}", calling_station, responding_station)),
            },

            MessageType::SignalReport {
                to_station,
                from_station,
                report,
            } => Ok(format!("{} {} {:+}", to_station, from_station, report)),

            MessageType::ReportAck {
                to_station,
                from_station,
                report,
            } => Ok(format!("{} {} R{:+}", to_station, from_station, report)),

            MessageType::FinalConfirmation {
                to_station,
                from_station,
            } => Ok(format!("{} {} RR73", to_station, from_station)),

            MessageType::SeventyThree {
                to_station,
                from_station,
            } => Ok(format!("{} {} 73", to_station, from_station)),

            MessageType::ContestExchange {
                to_station,
                from_station,
                report,
                serial,
            } => Ok(format!(
                "{} {} {:03} {:03}",
                to_station,
                from_station,
                (report + 35) as u32,
                serial
            )),

            MessageType::ContestReply {
                to_station,
                from_station,
                grid,
                is_ack,
            } => {
                if *is_ack {
                    Ok(format!("{} {} R {}", to_station, from_station, grid))
                } else {
                    Ok(format!("{} {} {}", to_station, from_station, grid))
                }
            }

            MessageType::NonStandard { text } => Ok(text.clone()),
        }
    }

    /// Validate a callsign format, accepting compound (portable) forms.
    ///
    /// A plain callsign must match [`CALLSIGN_REGEX`]. A *compound* callsign
    /// (catalog C18 / peer D4) — `EA8/G8BCG`, `G8BCG/P`, `K1ABC/R`, `K1ABC/4`,
    /// `VK9/W1XYZ/MM` — is accepted when:
    ///   - its [`base_callsign`] component is itself a valid plain callsign, AND
    ///   - every other `/`-separated component is a short (1–4 char)
    ///     alphanumeric token (a country prefix like `EA8`/`VK9`, or a portable
    ///     suffix like `P`/`MM`/`R`/`QRP`/a single reassignment digit).
    ///
    /// This lets the QSO parser route compound-call frames (which previously
    /// errored at `validate_callsign` and fell out of the pipeline, stalling the
    /// QSO) while still rejecting genuine garbage (`ABC123`, `1ABC`, empty).
    pub fn validate_callsign(&self, callsign: &str) -> Result<(), ExchangeError> {
        let upper = callsign.trim().to_uppercase();
        if upper.is_empty() {
            return Err(ExchangeError::InvalidCallsign {
                callsign: callsign.to_string(),
            });
        }

        // Fast path: a plain callsign.
        if CALLSIGN_REGEX.is_match(&upper) {
            return Ok(());
        }

        // i3=4 hash-rendered callsign (PAN-17 round 2, Codex review #248
        // finding 2): "<K5ARH>" (resolved 12-bit hash) or "<...>"
        // (unresolved hash-miss placeholder), exactly as `Ft8Message`'s
        // Display renders them (pancetta-ft8/src/message.rs). These aren't
        // real callsign text — they're inherently unverifiable
        // placeholders — but the QSO engine still needs to route the
        // surrounding message (report/RR73/73) instead of dropping it to
        // `NonStandard`. Higher-level sender verification
        // (`pancetta_core::callsign::callsigns_match`) is what actually
        // decides whether a hash render may be treated as matching a
        // specific station; this just accepts the shape so parsing doesn't
        // reject it outright.
        if upper.starts_with('<') && upper.ends_with('>') && upper.len() >= 2 {
            return Ok(());
        }

        // Compound path: require a valid base plus plausible prefix/suffix
        // tokens. The base is the callsign-shaped component (`base_callsign`);
        // it must pass the plain-callsign regex, and every other component must
        // be a short alphanumeric token.
        if upper.contains('/') {
            let base = base_callsign(&upper);
            let base_ok = CALLSIGN_REGEX.is_match(&base);
            let parts_ok = upper.split('/').filter(|c| !c.is_empty()).all(|c| {
                if c == base {
                    true
                } else {
                    c.len() <= 4 && c.bytes().all(|b| b.is_ascii_alphanumeric())
                }
            });
            if base_ok && parts_ok {
                return Ok(());
            }
        }

        Err(ExchangeError::InvalidCallsign {
            callsign: callsign.to_string(),
        })
    }

    /// Validate a grid square format
    pub fn validate_grid(&self, grid: &str) -> Result<(), ExchangeError> {
        if !is_exchange_grid(grid) {
            return Err(ExchangeError::InvalidGrid {
                grid: grid.to_string(),
            });
        }
        Ok(())
    }

    /// Validate a signal report
    pub fn validate_report(&self, report: i8) -> Result<(), ExchangeError> {
        if !(-50..=50).contains(&report) {
            return Err(ExchangeError::InvalidReport {
                report: report.to_string(),
            });
        }
        Ok(())
    }

    /// Generate appropriate response message based on QSO state
    ///
    /// `snr` is the measured signal-to-noise ratio of the received signal,
    /// used to compute the signal report we send back.
    pub fn generate_response(
        &self,
        current_state: &QsoState,
        received_message: &MessageType,
        snr: Option<f32>,
    ) -> Result<Option<MessageType>, ExchangeError> {
        // Compute signal report from SNR, defaulting to -10 if unavailable
        let computed_report = snr.map(|s| (s.round() as i8).clamp(-30, 50)).unwrap_or(-10);

        match (current_state, received_message) {
            // Received response to our CQ
            (
                QsoState::CallingCq { .. },
                MessageType::CqResponse {
                    responding_station, ..
                },
            ) => Ok(Some(MessageType::SignalReport {
                to_station: responding_station.clone(),
                from_station: self.our_callsign.clone(),
                report: computed_report,
            })),

            // A4 (CQer flow — caller skipped the grid): a station answered our
            // CQ with a bare signal report ("<us> <them> -NN"). They already
            // have our copy; the state machine advances us CallingCq →
            // WaitingForReport for the same pair, so we reply with OUR report to
            // them (identical to the CqResponse arm above). Keyed on the report
            // frame instead of a grid frame.
            (QsoState::CallingCq { .. }, MessageType::SignalReport { from_station, .. }) => {
                Ok(Some(MessageType::SignalReport {
                    to_station: from_station.clone(),
                    from_station: self.our_callsign.clone(),
                    report: computed_report,
                }))
            }

            // A5 (CQer flow — caller closed early): from WaitingForReport the
            // caller fired RR73 / 73 instead of an R-report. The state machine
            // completes the QSO; we answer the close with our 73 (the standard
            // CQer sign-off). Mirrors the (WaitingForConfirmation, 73/RR73) and
            // FIX-2 (SendingReport, RR73) close arms.
            (
                QsoState::WaitingForReport { their_callsign, .. },
                MessageType::FinalConfirmation { .. } | MessageType::SeventyThree { .. },
            ) => Ok(Some(MessageType::SeventyThree {
                to_station: their_callsign.clone(),
                from_station: self.our_callsign.clone(),
            })),

            // Received signal report, send acknowledgment
            (
                QsoState::RespondingToCq {
                    target_callsign, ..
                },
                MessageType::SignalReport { .. },
            ) => Ok(Some(MessageType::ReportAck {
                to_station: target_callsign.clone(),
                from_station: self.our_callsign.clone(),
                report: computed_report,
            })),

            // STUCK-AT-GRID FIX: we answered the CQer with our grid and the DX
            // returned our call (a bare "<us> <DX>" or "<us> <DX> <grid>"
            // CqResponse to us, no report). They heard us — step forward and
            // send THEM a signal report (the state machine advances us to
            // SendingReport for the same pair). This is the reply that used to
            // be missing: we re-looped our grid every slot instead of advancing.
            (
                QsoState::RespondingToCq {
                    target_callsign, ..
                },
                MessageType::CqResponse { .. },
            ) => Ok(Some(MessageType::SignalReport {
                to_station: target_callsign.clone(),
                from_station: self.our_callsign.clone(),
                report: computed_report,
            })),

            // Phase-5 skip-rung: the DX skipped the plain-report rung and sent an
            // R-report (ReportAck) directly while we are still at grid
            // (RespondingToCq). Close with RR73 — the state machine advances us to
            // WaitingForConfirmation and the (WaitingForConfirmation, 73/RR73)
            // path completes + logs. Mirrors the (WaitingForReport, ReportAck)
            // close arm below for the CQer role.
            (
                QsoState::RespondingToCq {
                    target_callsign, ..
                },
                MessageType::ReportAck { .. },
            ) => Ok(Some(MessageType::FinalConfirmation {
                to_station: target_callsign.clone(),
                from_station: self.our_callsign.clone(),
            })),

            // qso-state-machine-analysis GAP-1: the DX skips both remaining
            // rungs and closes directly from our opening grid (RespondingToCq)
            // with RR73 — answer our 73 to close, mirroring FIX-2's
            // (SendingReport, FinalConfirmation) arm below.
            (
                QsoState::RespondingToCq {
                    target_callsign, ..
                },
                MessageType::FinalConfirmation { .. },
            ) => Ok(Some(MessageType::SeventyThree {
                to_station: target_callsign.clone(),
                from_station: self.our_callsign.clone(),
            })),

            // GAP-1: the DX closed with a plain 73 (not RR73) directly from
            // our opening grid. The QSO is already complete from their side;
            // do NOT re-send a 73 (matches the SendingReport+73 arm below —
            // re-sending only adds QRM once they've already said 73).
            (QsoState::RespondingToCq { .. }, MessageType::SeventyThree { .. }) => Ok(None),

            // Received report acknowledgment, send final confirmation
            (QsoState::SendingReport { their_callsign, .. }, MessageType::ReportAck { .. }) => {
                Ok(Some(MessageType::FinalConfirmation {
                    to_station: their_callsign.clone(),
                    from_station: self.our_callsign.clone(),
                }))
            }

            // CQer flow: we called CQ, sent our report (landing in
            // WaitingForReport), and the caller rogered with their R-report
            // (ReportAck). Close with RR73 — the state machine advances us to
            // WaitingForConfirmation and the (WaitingForConfirmation, 73/RR73)
            // path completes + logs.
            (QsoState::WaitingForReport { their_callsign, .. }, MessageType::ReportAck { .. }) => {
                Ok(Some(MessageType::FinalConfirmation {
                    to_station: their_callsign.clone(),
                    from_station: self.our_callsign.clone(),
                }))
            }

            // FIX 2: the DX rogered our R-report directly with RR73 — answer
            // our 73 to close (then the QSO completes and logs).
            (
                QsoState::SendingReport { their_callsign, .. },
                MessageType::FinalConfirmation { .. },
            ) => Ok(Some(MessageType::SeventyThree {
                to_station: their_callsign.clone(),
                from_station: self.our_callsign.clone(),
            })),

            // FIX 2: the DX closed with a plain 73 (not RR73). The QSO is
            // already complete from their side; we log it and do NOT re-send
            // a 73 (they are done — re-sending only adds QRM).
            (QsoState::SendingReport { .. }, MessageType::SeventyThree { .. }) => Ok(None),

            // Received final confirmation, send 73
            (
                QsoState::WaitingForConfirmation { their_callsign, .. },
                MessageType::FinalConfirmation { .. },
            ) => Ok(Some(MessageType::SeventyThree {
                to_station: their_callsign.clone(),
                from_station: self.our_callsign.clone(),
            })),

            // PAN-630: the partner repeated its R-report from WaitingForConfirmation,
            // so it never copied our RR73. Send RR73 again.
            (
                QsoState::WaitingForConfirmation { their_callsign, .. },
                MessageType::ReportAck { .. },
            ) => Ok(Some(MessageType::FinalConfirmation {
                to_station: their_callsign.clone(),
                from_station: self.our_callsign.clone(),
            })),

            // STATE REGRESSION (manual QSOs): we sent RR73 but the DX is still
            // sending us their report — they never copied our R. The state
            // machine has just regressed us to SendingReport; re-send our
            // R-report so the DX can advance. Mirrors the
            // (RespondingToCq, SignalReport) arm above.
            (
                QsoState::WaitingForConfirmation { their_callsign, .. },
                MessageType::SignalReport { .. },
            ) => Ok(Some(MessageType::ReportAck {
                to_station: their_callsign.clone(),
                from_station: self.our_callsign.clone(),
                report: computed_report,
            })),

            // STATE REGRESSION (manual QSOs): we sent RR73 but the DX re-sent
            // their original grid/call (CqResponse) — they restarted the
            // exchange. The state machine has regressed us to RespondingToCq;
            // re-send our grid/call (CqResponse) so the DX can re-sync.
            (
                QsoState::WaitingForConfirmation { their_callsign, .. },
                MessageType::CqResponse { .. },
            ) => Ok(Some(MessageType::CqResponse {
                calling_station: their_callsign.clone(),
                responding_station: self.our_callsign.clone(),
                grid: None,
            })),

            // Contest mode responses
            _ if self.contest_mode.is_some() => {
                self.generate_contest_response(current_state, received_message, computed_report)
            }

            // No response needed
            _ => Ok(None),
        }
    }

    /// Calculate signal report from signal strength
    pub fn calculate_signal_report(&self, signal_strength: f32, noise_floor: f32) -> SignalReport {
        let snr = signal_strength - noise_floor;

        // Convert SNR to FT8 report scale
        let report = (snr.round() as i8).clamp(-30, 50);

        // Round to nearest 3 dB for FT8 convention
        ((report + 1) / 3) * 3
    }

    /// Extract frequency information from message
    pub fn extract_frequency_info(&self, _message: &str) -> Option<f64> {
        // FT8 messages don't typically contain frequency information
        // This would be determined by the receive frequency
        None
    }

    /// Check if message is a duplicate
    pub fn is_duplicate_message(
        &self,
        message: &MessageType,
        previous_messages: &[QsoMessage],
    ) -> bool {
        previous_messages.iter().any(|prev| {
            std::mem::discriminant(&prev.message_type) == std::mem::discriminant(message)
                && prev.message_type == *message
        })
    }

    // Private helper methods

    fn parse_cq_message(&self, message: &str) -> Result<MessageType, ExchangeError> {
        for (pattern_index, pattern) in CQ_PATTERNS.iter().enumerate() {
            if let Some(captures) = pattern.captures(message) {
                // PAN-573: the second pattern is a directed CQ
                // (`CQ <modifier> <call> [grid]`). Its first capture is the
                // modifier, accepted only under the packable policy, and the
                // callsign is the capture after it.
                let (modifier, call_index) = if pattern_index == 1 {
                    let token = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
                    if !pancetta_core::ft8_tokens::is_packable_cq_modifier(token) {
                        return Err(ExchangeError::InvalidFormat {
                            message: message.to_string(),
                        });
                    }
                    (Some(token.to_string()), 2)
                } else {
                    (None, 1)
                };
                // See parse_qso_message's matching comment: normalize a
                // resolved hash render before it flows into MessageType.
                // (In practice a CQ's callsign is always the i3=4 exact
                // 58-bit form, never hashed — `parse_nonstd_call`'s icq
                // branch only ever sets `from_callsign` to the decoded
                // exact form — but normalizing defensively costs nothing
                // and keeps this path consistent with parse_qso_message.)
                let callsign = normalize_callsign_token(
                    captures
                        .get(call_index)
                        .ok_or_else(|| ExchangeError::ParseError {
                            details: "Missing callsign in CQ".to_string(),
                        })?
                        .as_str(),
                );

                self.validate_callsign(&callsign)?;

                let grid = if captures.len() > call_index + 1 {
                    captures.get(captures.len() - 1).and_then(|m| {
                        let grid_str = m.as_str();
                        if self.validate_grid(grid_str).is_ok() {
                            Some(grid_str.to_string())
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };

                return Ok(MessageType::Cq {
                    callsign,
                    grid,
                    modifier,
                });
            }
        }

        Err(ExchangeError::InvalidFormat {
            message: message.to_string(),
        })
    }

    fn parse_qso_message(
        &self,
        message: &str,
        captures: regex::Captures,
    ) -> Result<MessageType, ExchangeError> {
        // PAN-17 round 3 (Codex re-review of #248, finding 3): normalize a
        // RESOLVED i3=4 hash render ("<K5ARH>") to the plain callsign it
        // represents ("K5ARH") right here, at parse time — before it flows
        // into `MessageType` and from there into latched QSO state
        // (`their_callsign`) and outgoing message generation. Without this,
        // the still-bracketed literal got latched, which the round-2
        // unencodable-message watchdog (correctly) flags as containing
        // invalid characters — self-sabotaging a QSO whose hash resolved
        // just fine. The UNRESOLVED placeholder "<...>" is left as-is (no
        // real callsign to normalize it to); `validate_callsign`'s
        // bracket-shape branch still accepts it.
        let station1 = normalize_callsign_token(
            captures
                .get(1)
                .ok_or_else(|| ExchangeError::ParseError {
                    details: "Missing first callsign".to_string(),
                })?
                .as_str(),
        );

        let station2 = normalize_callsign_token(
            captures
                .get(2)
                .ok_or_else(|| ExchangeError::ParseError {
                    details: "Missing second callsign".to_string(),
                })?
                .as_str(),
        );

        self.validate_callsign(&station1)?;
        self.validate_callsign(&station2)?;

        // Determine message type based on pattern. NOTE: `captures.len()`
        // counts capture GROUPS (+1 for group 0), not *matched* groups — for
        // the "call call (grid)?" pattern it is always 4 because the grid is an
        // optional group, present or not. A bare two-callsign answer
        // ("<us> <DX>") therefore lands in the `== 4` branch with group(3)
        // absent. That is the DX's grid-less acknowledgment of our grid — the
        // STUCK-AT-GRID answer shape — so it must classify as a grid-less
        // CqResponse, NOT error out (it previously fell through to a
        // MissingCapture error → NonStandard → no routing → the QSO stalled at
        // grid forever).
        if captures.len() == 3 || (captures.len() == 4 && captures.get(3).is_none()) {
            // Response to CQ / bare-call acknowledgment with no grid.
            Ok(MessageType::CqResponse {
                calling_station: station1,
                responding_station: station2,
                grid: None,
            })
        } else if captures.len() == 4 {
            let third_field = captures
                .get(3)
                .ok_or_else(|| ExchangeError::MissingCapture {
                    group: 3,
                    message: message.to_string(),
                })?
                .as_str();

            // Check for the protocol close tokens FIRST. "RR73" is a
            // syntactically valid Maidenhead grid (field RR, square 73), so it
            // ALSO matches is_exchange_grid — if we tested the grid first, a DX's
            // closing "DX K5ARH RR73" would be misclassified as a CqResponse
            // carrying grid "RR73", the FinalConfirmation arm would never fire,
            // and the QSO would stall one message short of completion (the DX's
            // RR73 ignored, our 73 never sent, nothing logged). This was the
            // NP4VA/T46FCR stall. The FT8 convention is unambiguous: "RR73" /
            // "73" in the third field after two callsigns is always the close,
            // never a grid.
            if third_field == "RR73" || third_field == "RRR" {
                // RRR is the plain roger ("all received"); RR73 folds in the 73.
                // Both are closes from our state machine's perspective — they
                // advance us to completion and the reply emitter answers 73.
                // (RRR has no digits so it never collides with the grid regex,
                // but it must still be matched before the grid branch for
                // symmetry with RR73 and to keep the close-token logic in one
                // place.)
                Ok(MessageType::FinalConfirmation {
                    to_station: station1,
                    from_station: station2,
                })
            } else if third_field == "73" {
                Ok(MessageType::SeventyThree {
                    to_station: station1,
                    from_station: station2,
                })
            }
            // Check if it's a grid square
            else if is_exchange_grid(third_field) {
                Ok(MessageType::CqResponse {
                    calling_station: station1,
                    responding_station: station2,
                    grid: Some(third_field.to_string()),
                })
            }
            // Check if it's a signal report
            else if let Ok(report) = third_field.trim_start_matches('R').trim().parse::<i8>() {
                self.validate_report(report)?;

                if third_field.starts_with('R') {
                    Ok(MessageType::ReportAck {
                        to_station: station1,
                        from_station: station2,
                        report,
                    })
                } else {
                    Ok(MessageType::SignalReport {
                        to_station: station1,
                        from_station: station2,
                        report,
                    })
                }
            } else {
                Err(ExchangeError::InvalidFormat {
                    message: message.to_string(),
                })
            }
        } else if captures.len() == 5 {
            // Contest exchange format
            let report_str = captures
                .get(3)
                .ok_or_else(|| ExchangeError::MissingCapture {
                    group: 3,
                    message: message.to_string(),
                })?
                .as_str();
            let serial_str = captures
                .get(4)
                .ok_or_else(|| ExchangeError::MissingCapture {
                    group: 4,
                    message: message.to_string(),
                })?
                .as_str();

            let report = (report_str
                .parse::<u32>()
                .map_err(|_| ExchangeError::InvalidReport {
                    report: report_str.to_string(),
                })? as i8)
                - 35; // Convert from 599 format to dB

            let serial =
                serial_str
                    .parse::<SerialNumber>()
                    .map_err(|_| ExchangeError::ParseError {
                        details: format!("Invalid serial number: {}", serial_str),
                    })?;

            Ok(MessageType::ContestExchange {
                to_station: station1,
                from_station: station2,
                report,
                serial,
            })
        } else {
            Err(ExchangeError::InvalidFormat {
                message: message.to_string(),
            })
        }
    }

    fn generate_contest_response(
        &self,
        current_state: &QsoState,
        received_message: &MessageType,
        computed_report: i8,
    ) -> Result<Option<MessageType>, ExchangeError> {
        let _contest_config = self
            .contest_mode
            .as_ref()
            .ok_or(ExchangeError::InvalidFormat {
                message: "contest mode not configured".to_string(),
            })?;

        match (current_state, received_message) {
            // Received contest exchange, send our exchange
            (
                QsoState::RespondingToCq {
                    target_callsign, ..
                },
                MessageType::ContestExchange { .. },
            ) => {
                let serial = self
                    .contest_serial
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // Persist the next serial (serial + 1) so a restart picks up
                // where we left off, BEFORE the response exists: a caller
                // only ever receives a serial that was actually saved
                // (PAN-305). The allocation is NOT rolled back on failure —
                // reusing an allocation risks handing two QSOs the same
                // serial; a restart reloads the last successfully saved
                // value instead.
                self.save_serial(serial + 1)?;
                Ok(Some(MessageType::ContestExchange {
                    to_station: target_callsign.clone(),
                    from_station: self.our_callsign.clone(),
                    report: computed_report,
                    serial,
                }))
            }

            _ => Ok(None),
        }
    }
}

/// Normalize a configured grid square into the field carried by a standard
/// FT8 type-1 "call call grid" message.
///
/// The standard message only carries a **4-character** Maidenhead grid.
/// Passing a 6-character grid (e.g. `"EM10ch"`) to the FT8 encoder silently
/// drops the grid (it is not a valid 4-char locator, so `packgrid` falls back
/// to the no-grid token) — the transmission degrades to a bare callsign. To
/// avoid that, we truncate to the first 4 characters and uppercase them here,
/// at the single message-generation boundary, so a 6-char configured grid is
/// still displayed in full elsewhere but the transmitted standard message
/// uses the proper 4-char form.
///
/// Returns:
/// - `Some(grid4)` — uppercased, first 4 chars — when a non-empty grid is set
/// - `None` — when the grid is `None` or empty (CQ / call without grid)
fn outbound_grid_field(grid: Option<&str>) -> Option<String> {
    let grid = grid?.trim();
    if grid.is_empty() {
        return None;
    }
    // First 4 chars (the 4-char Maidenhead field), uppercased. `chars` so a
    // non-ASCII grid never panics on a byte-slice boundary; real grids are
    // ASCII so this matches `[..4]` for them.
    Some(grid.chars().take(4).collect::<String>().to_uppercase())
}

/// Message validation result
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationResult {
    /// Message is valid
    Valid,

    /// Message has warnings but is usable
    Warning(String),

    /// Message is invalid
    Invalid(String),
}

/// Validate a complete message exchange sequence
pub fn validate_exchange_sequence(messages: &[MessageType]) -> ValidationResult {
    if messages.is_empty() {
        return ValidationResult::Invalid("Empty message sequence".to_string());
    }

    // Check for proper QSO flow
    let mut state = QsoSequenceState::Initial;

    for message in messages {
        match (&state, message) {
            (QsoSequenceState::Initial, MessageType::Cq { .. }) => {
                state = QsoSequenceState::CqSent;
            }

            (QsoSequenceState::CqSent, MessageType::CqResponse { .. }) => {
                state = QsoSequenceState::ResponseReceived;
            }

            (QsoSequenceState::ResponseReceived, MessageType::SignalReport { .. }) => {
                state = QsoSequenceState::ReportSent;
            }

            (QsoSequenceState::ReportSent, MessageType::ReportAck { .. }) => {
                state = QsoSequenceState::ReportAckReceived;
            }

            (QsoSequenceState::ReportAckReceived, MessageType::FinalConfirmation { .. }) => {
                state = QsoSequenceState::ConfirmationSent;
            }

            (QsoSequenceState::ConfirmationSent, MessageType::SeventyThree { .. }) => {
                state = QsoSequenceState::Complete;
            }

            _ => {
                return ValidationResult::Warning(format!(
                    "Unexpected message in sequence: {:?}",
                    message
                ));
            }
        }
    }

    match state {
        QsoSequenceState::Complete => ValidationResult::Valid,
        _ => ValidationResult::Warning("Incomplete QSO sequence".to_string()),
    }
}

/// QSO sequence state for validation
#[derive(Debug, Clone, PartialEq)]
enum QsoSequenceState {
    Initial,
    CqSent,
    ResponseReceived,
    ReportSent,
    ReportAckReceived,
    ConfirmationSent,
    Complete,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PAN-330 AC6: exchange grid validation delegates to core Maidenhead
    /// semantics with an uppercase 4/6-character adapter (the old
    /// `GRID_REGEX` contract, one owner).
    #[test]
    fn exchange_grid_policy_table() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        for ok in ["FN42", "FN42AB", "EM00", "RR73"] {
            assert!(exchange.validate_grid(ok).is_ok(), "expected valid: {ok:?}");
        }
        for bad in [
            "fn42", // exchange wire format is uppercase-only
            "fn42ab", "FN42ab",   // mixed case rejected at this boundary
            "ZZ99",     // field letters outside A–R
            "FN42YY",   // subsquare letters outside A–X
            "FN42X",    // odd length
            "FN4212",   // wrong character classes
            "FN42AB12", // 8 chars: beyond exchange's 4/6 precision
            "", "   ",
        ] {
            assert!(
                exchange.validate_grid(bad).is_err(),
                "expected invalid: {bad:?}"
            );
        }
    }

    // --- Fix 1 (security): safe compound-callsign upgrade gate ----------

    #[test]
    fn safe_upgrade_bare_base_to_standard_compound() {
        // Legitimate C18 case: bare base later seen as a single standard
        // compound (recognized country prefix / portable suffix).
        assert!(is_safe_compound_upgrade("G8BCG", "EA8/G8BCG"));
        assert!(is_safe_compound_upgrade("G8BCG", "G8BCG/P"));
        assert!(is_safe_compound_upgrade("K1ABC", "K1ABC/4"));
        assert!(is_safe_compound_upgrade("W1XYZ", "W1XYZ/MM"));
    }

    #[test]
    fn safe_upgrade_rejects_bogus_affix_token() {
        // Attacker wraps an arbitrary (>4 char) junk token around a known base.
        assert!(!is_safe_compound_upgrade("G8BCG", "BOGUS9/G8BCG"));
        assert!(!is_safe_compound_upgrade("G8BCG", "BOGUS9/G8BCG/MM"));
        // Punctuation in the affix is also rejected.
        assert!(!is_safe_compound_upgrade("G8BCG", "E-8/G8BCG"));
    }

    #[test]
    fn safe_upgrade_rejects_different_prefix_substitution() {
        // Already-compound latched call; a frame swaps the prefix to a
        // different recognized token (substitution, not completion).
        assert!(!is_safe_compound_upgrade("EA8/G8BCG", "FR/G8BCG/P"));
        // Adding a suffix while keeping the latched prefix IS a completion.
        assert!(is_safe_compound_upgrade("EA8/G8BCG", "EA8/G8BCG/P"));
    }

    #[test]
    fn safe_upgrade_requires_strict_lengthening_same_base() {
        // Same length / shorter never upgrades.
        assert!(!is_safe_compound_upgrade("G8BCG/P", "G8BCG"));
        assert!(!is_safe_compound_upgrade("G8BCG", "G8BCG"));
        // Different base never matches → never upgrades.
        assert!(!is_safe_compound_upgrade("G8BCG", "EA8/G8BCH"));
    }

    /// PAN-573: the text parser reads a directed CQ's modifier instead of
    /// mistaking it for the callsign.
    #[test]
    fn parse_reads_a_directed_cq() {
        let exchange = MessageExchange::new("W1ABC".to_string());
        assert_eq!(
            exchange.parse_message("CQ DX K5TEST EM10").unwrap(),
            MessageType::Cq {
                callsign: "K5TEST".to_string(),
                grid: Some("EM10".to_string()),
                modifier: Some("DX".to_string()),
            }
        );
        assert_eq!(
            exchange.parse_message("CQ 123 K9ZZ EM48").unwrap(),
            MessageType::Cq {
                callsign: "K9ZZ".to_string(),
                grid: Some("EM48".to_string()),
                modifier: Some("123".to_string()),
            }
        );
        assert_eq!(
            exchange.parse_message("CQ K5TEST EM10").unwrap(),
            MessageType::Cq {
                callsign: "K5TEST".to_string(),
                grid: Some("EM10".to_string()),
                modifier: None,
            }
        );
    }

    /// PAN-573: `parse(generate(m)) == m` for every modifier shape.
    #[test]
    fn parse_generate_round_trip_keeps_the_modifier() {
        let exchange = MessageExchange::new("W1ABC".to_string());
        for modifier in [Some("DX"), Some("POTA"), Some("123"), None] {
            let message = MessageType::Cq {
                callsign: "K5TEST".to_string(),
                grid: Some("EM10".to_string()),
                modifier: modifier.map(str::to_string),
            };
            let text = exchange.generate_message(&message).unwrap();
            assert_eq!(exchange.parse_message(&text).unwrap(), message, "{text}");
        }
    }

    #[test]
    fn plain_cq_formats_each_grid_once() {
        let exchange = MessageExchange::new("W1ABC".to_string());
        let message = MessageType::Cq {
            callsign: "W1ABC".to_string(),
            grid: Some("AAßZ".to_string()),
            modifier: None,
        };
        assert_eq!(
            exchange.generate_message(&message).unwrap(),
            "CQ W1ABC AASSZ"
        );
    }

    #[test]
    fn test_parse_cq_message() {
        let exchange = MessageExchange::new("W1ABC".to_string());

        let result = exchange.parse_message("CQ W1ABC FN42").unwrap();
        if let MessageType::Cq { callsign, grid, .. } = result {
            assert_eq!(callsign, "W1ABC");
            assert_eq!(grid, Some("FN42".to_string()));
        } else {
            panic!("Expected CQ message");
        }
    }

    #[test]
    fn test_parse_signal_report() {
        let exchange = MessageExchange::new("W1ABC".to_string());

        let result = exchange.parse_message("K1DEF W1ABC -15").unwrap();
        if let MessageType::SignalReport {
            to_station,
            from_station,
            report,
        } = result
        {
            assert_eq!(to_station, "K1DEF");
            assert_eq!(from_station, "W1ABC");
            assert_eq!(report, -15);
        } else {
            panic!("Expected signal report message");
        }
    }

    #[test]
    fn test_parse_rr73_is_final_confirmation_not_grid() {
        // Regression: "RR73" is a syntactically valid Maidenhead grid (RR + 73)
        // and also matches the CqResponse grid pattern. The parser must treat
        // it as the protocol close, not a grid — otherwise the DX's RR73 is
        // swallowed as a CqResponse and the QSO never completes (NP4VA stall).
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange.parse_message("K5ARH NP4VA RR73").unwrap();
        match result {
            MessageType::FinalConfirmation {
                to_station,
                from_station,
            } => {
                assert_eq!(to_station, "K5ARH");
                assert_eq!(from_station, "NP4VA");
            }
            other => panic!("Expected FinalConfirmation for RR73, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rrr_is_final_confirmation() {
        // Regression: "RRR" (plain roger) is a valid FT8 close token. It was
        // unhandled (fell through to NonStandard) so a DX that rogered with RRR
        // instead of RR73 left the QSO stalled (K9HJZ on-air, 2026-06-14).
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange.parse_message("K5ARH K9HJZ RRR").unwrap();
        match result {
            MessageType::FinalConfirmation {
                to_station,
                from_station,
            } => {
                assert_eq!(to_station, "K5ARH");
                assert_eq!(from_station, "K9HJZ");
            }
            other => panic!("Expected FinalConfirmation for RRR, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_bare_73_is_seventy_three() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange.parse_message("K5ARH NP4VA 73").unwrap();
        assert!(
            matches!(result, MessageType::SeventyThree { .. }),
            "Expected SeventyThree for bare 73, got {result:?}"
        );
    }

    #[test]
    fn test_parse_bare_two_call_is_cqresponse_no_grid() {
        // STUCK-AT-GRID regression: a bare two-callsign answer "<us> <DX>"
        // (the DX acknowledging our grid with no grid of their own) must parse
        // as a grid-less CqResponse, not error out to NonStandard. Previously
        // `captures.len()` was always 4 for the optional-grid pattern, so the
        // absent grid hit a MissingCapture error → NonStandard → the message
        // never routed and the QSO stalled at grid forever.
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange.parse_message("K5ARH N8ME").unwrap();
        match result {
            MessageType::CqResponse {
                calling_station,
                responding_station,
                grid,
            } => {
                assert_eq!(calling_station, "K5ARH");
                assert_eq!(responding_station, "N8ME");
                assert_eq!(grid, None);
            }
            other => panic!("Expected grid-less CqResponse for bare two-call, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_real_grid_still_cqresponse() {
        // A genuine grid in the third field must still parse as a CqResponse —
        // the RR73/73 close check must not over-capture ordinary grids.
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange.parse_message("K5ARH NP4VA FN42").unwrap();
        match result {
            MessageType::CqResponse {
                calling_station,
                responding_station,
                grid,
            } => {
                assert_eq!(calling_station, "K5ARH");
                assert_eq!(responding_station, "NP4VA");
                assert_eq!(grid.as_deref(), Some("FN42"));
            }
            other => panic!("Expected CqResponse with grid, got {other:?}"),
        }
    }

    #[test]
    fn test_generate_cq_message() {
        let exchange = MessageExchange::new("W1ABC".to_string());

        let message = MessageType::Cq {
            callsign: "W1ABC".to_string(),
            grid: Some("FN42".to_string()),
            modifier: None,
        };

        let result = exchange.generate_message(&message).unwrap();
        assert_eq!(result, "CQ W1ABC FN42");
    }

    #[test]
    fn test_callsign_validation() {
        let exchange = MessageExchange::new("W1ABC".to_string());

        assert!(exchange.validate_callsign("W1ABC").is_ok());
        assert!(exchange.validate_callsign("K1DEF").is_ok());
        assert!(exchange.validate_callsign("VE3XYZ").is_ok());
        assert!(exchange.validate_callsign("G0ABC").is_ok());

        assert!(exchange.validate_callsign("ABC123").is_err());
        assert!(exchange.validate_callsign("1ABC").is_err());
        assert!(exchange.validate_callsign("").is_err());
    }

    #[test]
    fn test_signal_report_calculation() {
        let exchange = MessageExchange::new("W1ABC".to_string());

        let report = exchange.calculate_signal_report(-10.0, -25.0);
        assert_eq!(report, 15); // SNR of 15 dB

        let report = exchange.calculate_signal_report(-20.0, -25.0);
        assert_eq!(report, 6); // SNR of 5 dB, rounded to 6
    }

    // --- FIX 1: 4-char grid in standard messages -----------------------

    /// A 6-char configured grid (e.g. EM10ch) must produce a *standard*
    /// "DX K5ARH EM10" call/grid message — 4-char, uppercased — not a
    /// free-text-mangled bare callsign.
    #[test]
    fn cq_response_truncates_six_char_grid_to_four() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        let msg = MessageType::CqResponse {
            calling_station: "PY2GIG".to_string(),
            responding_station: "K5ARH".to_string(),
            grid: Some("EM10ch".to_string()),
        };
        let text = exchange.generate_message(&msg).unwrap();
        assert_eq!(text, "PY2GIG K5ARH EM10");
        // Three fields, the third a 4-char Maidenhead grid → encodes as a
        // standard FT8 type-1 message (not free-text-mangled). Full standard
        // encodability is asserted end-to-end in the loopback integration test
        // (pancetta crate, which depends on the FT8 encoder).
        let fields: Vec<&str> = text.split_whitespace().collect();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[2].len(), 4, "grid field must be 4-char: {:?}", text);
    }

    /// CQ with a 6-char grid is likewise truncated to 4 chars.
    #[test]
    fn cq_truncates_six_char_grid_to_four() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        let msg = MessageType::Cq {
            callsign: "K5ARH".to_string(),
            grid: Some("EM10ch".to_string()),
            modifier: None,
        };
        assert_eq!(exchange.generate_message(&msg).unwrap(), "CQ K5ARH EM10");
    }

    /// An already-4-char grid is passed through unchanged (uppercased).
    #[test]
    fn four_char_grid_unchanged() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        let msg = MessageType::CqResponse {
            calling_station: "PY2GIG".to_string(),
            responding_station: "K5ARH".to_string(),
            grid: Some("EM10".to_string()),
        };
        assert_eq!(
            exchange.generate_message(&msg).unwrap(),
            "PY2GIG K5ARH EM10"
        );
    }

    /// Empty/absent grid still produces a CQ/call without grid (today's
    /// behavior — must not regress).
    #[test]
    fn empty_or_absent_grid_omits_grid_field() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        let none = MessageType::CqResponse {
            calling_station: "PY2GIG".to_string(),
            responding_station: "K5ARH".to_string(),
            grid: None,
        };
        assert_eq!(exchange.generate_message(&none).unwrap(), "PY2GIG K5ARH");
        let empty = MessageType::CqResponse {
            calling_station: "PY2GIG".to_string(),
            responding_station: "K5ARH".to_string(),
            grid: Some(String::new()),
        };
        assert_eq!(exchange.generate_message(&empty).unwrap(), "PY2GIG K5ARH");
    }

    #[test]
    fn generate_message_renders_contest_reply_as_r_grid() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        let msg = MessageType::ContestReply {
            to_station: "K5ARH".to_string(),
            from_station: "K5TD".to_string(),
            grid: "EM40".to_string(),
            is_ack: true,
        };
        let text = exchange.generate_message(&msg).unwrap();
        assert_eq!(text, "K5ARH K5TD R EM40");
    }

    // ========================================================================
    // PAN-17 round 2 (Codex review #248, finding 2): i3=4 hash-render
    // routing — a decoded reply from a compound-callsign station whose
    // OTHER call renders as a hash ("<K5ARH>"/"<...>") must still parse
    // into a real MessageType, not fall through to NonStandard.
    // ========================================================================

    #[test]
    fn validate_callsign_accepts_hash_render_forms() {
        let exchange = MessageExchange::new("K5ARH".to_string());
        assert!(exchange.validate_callsign("<K5ARH>").is_ok());
        assert!(exchange.validate_callsign("<...>").is_ok());
        assert!(exchange.validate_callsign("<k5arh>").is_ok());
    }

    #[test]
    fn parse_message_routes_resolved_hash_reply_with_report() {
        // "<K5ARH> YS/WE9G -12" -- a compound-call DX sending us a report,
        // with OUR callsign rendered via a resolved hash (the wire form
        // this produces when the DX's decoder has previously seen our
        // plain-text callsign).
        //
        // PAN-17 round 3 (Codex re-review of #248, finding 3): the parsed
        // `to_station` must be the NORMALIZED plain callsign ("K5ARH"), not
        // the still-bracketed literal ("<K5ARH>") -- the bracketed form
        // would otherwise flow into latched QSO state and self-sabotage via
        // the unencodable-message watchdog (`<`/`>` are outside the wire
        // charset).
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange
            .parse_message("<K5ARH> YS/WE9G -12")
            .expect("must parse, not error");
        match result {
            MessageType::SignalReport {
                to_station,
                from_station,
                report,
            } => {
                assert_eq!(to_station, "K5ARH");
                assert_eq!(from_station, "YS/WE9G");
                assert_eq!(report, -12);
            }
            other => panic!("expected SignalReport, got {:?}", other),
        }
    }

    #[test]
    fn normalize_callsign_token_unwraps_resolved_hash_only() {
        assert_eq!(normalize_callsign_token("<K5ARH>"), "K5ARH");
        assert_eq!(normalize_callsign_token("<k5arh>"), "k5arh"); // case preserved; caller uppercases
                                                                  // Unresolved hash-miss placeholder: no real callsign, left as-is.
        assert_eq!(normalize_callsign_token("<...>"), "<...>");
        // Plain / compound callsigns: unaffected.
        assert_eq!(normalize_callsign_token("K5ARH"), "K5ARH");
        assert_eq!(normalize_callsign_token("YS/WE9G"), "YS/WE9G");
        // Degenerate empty-bracket form: nothing to normalize to, left as-is.
        assert_eq!(normalize_callsign_token("<>"), "<>");
    }

    #[test]
    fn parse_message_routes_unresolved_hash_reply_with_rr73() {
        // "<...> YS/WE9G RR73" -- the hash-miss placeholder for whichever
        // call occupies the hashed slot; the surrounding message shape
        // must still parse as a real FinalConfirmation, not NonStandard.
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange
            .parse_message("<...> YS/WE9G RR73")
            .expect("must parse, not error");
        assert!(matches!(result, MessageType::FinalConfirmation { .. }));
    }

    #[test]
    fn parse_message_routes_compound_call_cq_response_no_hash_needed() {
        // The exact 58-bit compound form ("YS/WE9G") was already accepted
        // by the pre-existing [A-Z0-9/]+ character class -- this is a
        // baseline sanity check that the CALL_TOKEN change didn't disturb
        // the non-hash path.
        let exchange = MessageExchange::new("K5ARH".to_string());
        let result = exchange
            .parse_message("YS/WE9G K5ARH EM10")
            .expect("must parse");
        match result {
            MessageType::CqResponse {
                calling_station,
                responding_station,
                grid,
            } => {
                assert_eq!(calling_station, "YS/WE9G");
                assert_eq!(responding_station, "K5ARH");
                assert_eq!(grid, Some("EM10".to_string()));
            }
            other => panic!("expected CqResponse, got {:?}", other),
        }
    }

    // ========================================================================
    // PAN-305: crash-safe contest serial persistence. Tests in this module
    // may construct MessageExchange directly so the private counter and
    // persistence path are under test control (no HOME mutation, no writes
    // to the operator's files).
    // ========================================================================

    /// A contest-mode exchange whose serial counter starts at `start` and
    /// persists to `persist` (None models "no home directory").
    fn contest_exchange_with_serial(
        start: u32,
        persist: Option<std::path::PathBuf>,
    ) -> MessageExchange {
        MessageExchange {
            our_callsign: "K5ARH".to_string(),
            contest_mode: Some(ContestExchangeConfig {
                contest_name: "PAN-305 TEST".to_string(),
                exchange_format: ExchangeFormat::RstSerial,
                our_exchange: "599 001".to_string(),
            }),
            contest_serial: std::sync::atomic::AtomicU32::new(start),
            serial_persist_path: persist,
        }
    }

    fn responding_to_k5td() -> QsoState {
        QsoState::RespondingToCq {
            target_callsign: "K5TD".to_string(),
            frequency: 14_074_000.0,
            started_at: UtcTimestamp::now(),
        }
    }

    fn incoming_contest_exchange() -> MessageType {
        MessageType::ContestExchange {
            to_station: "K5ARH".to_string(),
            from_station: "K5TD".to_string(),
            report: -10,
            serial: 7,
        }
    }

    /// AC1/AC3: a successful contest response carries the allocated serial
    /// (42) and persists its successor (43); a restart reloads the last
    /// successfully saved value, so the next response allocates 43 and
    /// persists 44.
    #[test]
    fn contest_serial_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("contest_serial.txt");

        let exchange = contest_exchange_with_serial(42, Some(path.clone()));
        match exchange
            .generate_response(&responding_to_k5td(), &incoming_contest_exchange(), None)
            .expect("a successful save must produce a contest response")
        {
            Some(MessageType::ContestExchange { serial, .. }) => {
                assert_eq!(serial, 42, "the response carries the allocated serial");
            }
            other => panic!("expected a contest exchange response, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "43",
            "the successor must be persisted through the public call"
        );

        // A restart reloads the last successfully saved value.
        let restarted =
            contest_exchange_with_serial(MessageExchange::load_serial(&path), Some(path.clone()));
        match restarted
            .generate_response(&responding_to_k5td(), &incoming_contest_exchange(), None)
            .expect("the restarted exchange must answer")
        {
            Some(MessageType::ContestExchange { serial, .. }) => {
                assert_eq!(serial, 43, "the restart must allocate the saved successor");
            }
            other => panic!("expected a contest exchange response, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "44");
    }

    /// AC2: a persistence failure is returned through the public
    /// `generate_response` call as `SerialPersistence` (path + source) and
    /// produces no contest response. A regular file used as the would-be
    /// parent fails deterministically (ENOTDIR) even when tests run as root.
    #[test]
    fn contest_serial_write_failure_is_returned() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let unreachable = blocker.join("contest_serial.txt");

        let exchange = contest_exchange_with_serial(42, Some(unreachable.clone()));
        let err = exchange
            .generate_response(&responding_to_k5td(), &incoming_contest_exchange(), None)
            .expect_err("a failed serial save must not produce a contest response");
        match &err {
            ExchangeError::SerialPersistence { path, source } => {
                assert_eq!(
                    path, &unreachable,
                    "the error must name the persistence path"
                );
                assert!(
                    matches!(source, pancetta_config::ConfigError::Io(_)),
                    "the error must carry the underlying write failure, got {source:?}"
                );
            }
            other => panic!("expected SerialPersistence, got {other:?}"),
        }
        assert!(
            err.to_string()
                .starts_with("Failed to persist contest serial at "),
            "unexpected error text: {err}"
        );
    }

    /// AC3: after a failed allocation the in-memory counter stays advanced
    /// (no rollback — an allocation must never be reused); repairing the
    /// path lets the next call persist its own successor and return its
    /// allocated number.
    #[test]
    fn contest_serial_retry_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let bad = blocker.join("contest_serial.txt");
        let good = dir.path().join("contest_serial.txt");

        let mut exchange = contest_exchange_with_serial(42, Some(bad));
        let err = exchange
            .generate_response(&responding_to_k5td(), &incoming_contest_exchange(), None)
            .expect_err("the blocked path must fail");
        assert!(matches!(err, ExchangeError::SerialPersistence { .. }));
        assert!(!good.exists(), "nothing was persisted yet");

        // The failed call consumed 42: the retry returns 43 and persists 44.
        exchange.serial_persist_path = Some(good.clone());
        match exchange
            .generate_response(&responding_to_k5td(), &incoming_contest_exchange(), None)
            .expect("the repaired path must succeed")
        {
            Some(MessageType::ContestExchange { serial, .. }) => {
                assert_eq!(
                    serial, 43,
                    "the failed call's allocation must stay consumed"
                );
            }
            other => panic!("expected a contest exchange response, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&good).unwrap(),
            "44",
            "the retry must persist its own successor"
        );
    }

    /// AC3: with no persistence path (no home directory), contest responses
    /// succeed exactly as before and nothing is written.
    #[test]
    fn contest_serial_without_persist_path() {
        let exchange = contest_exchange_with_serial(42, None);
        match exchange
            .generate_response(&responding_to_k5td(), &incoming_contest_exchange(), None)
            .expect("no persistence path must not fail the response")
        {
            Some(MessageType::ContestExchange { serial, .. }) => {
                assert_eq!(serial, 42);
            }
            other => panic!("expected a contest exchange response, got {other:?}"),
        }
    }
}
