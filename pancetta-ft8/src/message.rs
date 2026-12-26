//! FT8 message types and parsing
//!
//! This module handles the FT8 protocol message structure:
//! - 77-bit information payload
//! - 14-bit CRC checksum
//! - LDPC error correction
//! - Message type detection and parsing
//! - Callsign and grid square validation

// rationale: bit-packing loops index the 77-bit payload / codeword arrays by
// position; the index is load-bearing for the protocol bit layout.
#![allow(clippy::needless_range_loop)]
// rationale: plain-data message structs built field-by-field in tests; sequential
// assignment reads clearer than a struct-update splat.
#![allow(clippy::field_reassign_with_default)]

use crate::{Ft8Error, Ft8Result};
use bitvec::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::{Duration, SystemTime};

/// Number of bits in FT8 information payload
pub const PAYLOAD_BITS: usize = 77;

/// Number of bits in CRC checksum
pub const CRC_BITS: usize = 14;

/// Total FT8 message bits (payload + CRC)
pub const TOTAL_MESSAGE_BITS: usize = PAYLOAD_BITS + CRC_BITS;

/// Number of symbols in FT8 transmission (79 symbols)
pub const NUM_SYMBOLS: usize = 79;

/// FT8 message types based on protocol specification
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    /// i3=1,2: Standard messages with callsigns and grid/report
    Standard,
    /// i3=1: Extended callsign support with prefix/suffix
    Extended,
    /// i3=2: EU VHF contest
    Contest,
    /// i3=0 n3=3,4: ARRL Field Day messages
    FieldDay,
    /// i3=0 n3=5: Telemetry (18 hex digits)
    Telemetry,
    /// i3=0 n3=0: Free text messages (13 chars base-42)
    FreeText,
    /// i3=0 n3=1: DXpedition mode
    DXpedition,
    /// i3=3: ARRL RTTY Roundup
    RTTYRoundup,
    /// i3=4: Nonstandard callsigns (12-bit hash + 58-bit call)
    NonStdCall,
    /// Unknown/invalid message type
    Unknown,
}

/// Standard message subtypes (Type 0)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandardMessageType {
    /// "CQ [DX] <callsign> <grid>"
    Cq,
    /// "<to_call> <from_call> <grid>"
    Reply,
    /// "<to_call> <from_call> R <grid>"
    ReplyWithR,
    /// "<to_call> <from_call> <report>"
    Report,
    /// "<to_call> <from_call> R <report>"
    ReportWithR,
    /// "<to_call> <from_call> RRR"
    Rrr,
    /// "<to_call> <from_call> 73"
    Final73,
    /// "<to_call> <from_call> RR73"
    RR73,
}

impl fmt::Display for MessageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MessageType::Standard => write!(f, "Standard"),
            MessageType::Extended => write!(f, "Extended"),
            MessageType::Contest => write!(f, "Contest"),
            MessageType::FieldDay => write!(f, "Field Day"),
            MessageType::Telemetry => write!(f, "Telemetry"),
            MessageType::FreeText => write!(f, "Free Text"),
            MessageType::DXpedition => write!(f, "DXpedition"),
            MessageType::RTTYRoundup => write!(f, "RTTY Roundup"),
            MessageType::NonStdCall => write!(f, "Non-Std Call"),
            MessageType::Unknown => write!(f, "Unknown"),
        }
    }
}

/// Result of unpacking a 28-bit callsign field
#[derive(Debug, Clone)]
enum CallsignField {
    /// Standard callsign (e.g. "W1ABC")
    Callsign(String),
    /// CQ with optional modifier (e.g. CQ, CQ DX, CQ 123)
    Cq(Option<String>),
    /// Special token (DE, QRZ)
    Token(String),
    /// Hash-based callsign (value only, no lookup available)
    Hash(u32),
}

impl CallsignField {
    /// Convert to Option<String> for use in Ft8Message fields
    fn to_callsign(&self) -> Option<String> {
        match self {
            CallsignField::Callsign(s) => Some(s.clone()),
            CallsignField::Token(s) => Some(s.clone()),
            CallsignField::Cq(Some(m)) => Some(format!("CQ {}", m)),
            CallsignField::Cq(None) => Some("CQ".to_string()),
            CallsignField::Hash(h) => Some(format!("<...{}>", h & 0xFFF)),
        }
    }
}

/// Parsed FT8 message content
#[derive(Debug, Clone)]
pub struct Ft8Message {
    /// Message type
    pub message_type: MessageType,
    /// Standard message subtype (for Type 0 messages)
    pub standard_type: Option<StandardMessageType>,
    /// Calling station callsign
    pub from_callsign: Option<String>,
    /// Called station callsign  
    pub to_callsign: Option<String>,
    /// Grid square (4 or 6 character)
    pub grid_square: Option<String>,
    /// Signal report in dB
    pub signal_report: Option<i8>,
    /// Free text content
    pub text: Option<String>,
    /// Contest exchange (serial number, etc.)
    pub contest_exchange: Option<String>,
    /// Special operation (DX, /P, /M, etc.)
    pub special_operation: Option<String>,
    /// Raw 77-bit payload
    pub payload_bits: BitVec,
    /// CRC checksum
    pub crc: u16,
    /// Whether CRC is valid
    pub crc_valid: bool,
    /// Indicates if callsigns are from hash table
    pub uses_hash_calls: bool,
    /// Both contacts of a DXpedition (i3=0 n3=1) Fox frame, present only for
    /// that message type (PAN-259). One physical decode carries two logical
    /// contacts: RR73 to one Hound and a report to another.
    pub dxpedition: Option<DxpeditionContacts>,
}

/// The two contacts a WSJT-X Fox packs into one DXpedition (i3=0 n3=1)
/// frame, e.g. `K1ABC RR73; W9XYZ <KH1/KH7Z> -08` (PAN-259).
///
/// Wire layout (WSJT-X `packjt77.f90` `pack77_01`): `c28 c28 h10 r5 n3 i3`.
/// The first call receives RR73, the second receives the report, and `h10`
/// is the Fox's own 10-bit call hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxpeditionContacts {
    /// Hound that receives RR73 (bits 0..28).
    pub rr73_to: String,
    /// Hound that receives the signal report (bits 28..56).
    pub report_to: String,
    /// The Fox's raw 10-bit call hash (bits 56..66).
    pub fox_hash10: u16,
    /// The Fox's callsign when the hash resolves unambiguously in the
    /// receiver's hash table; `None` when unknown or collided.
    pub fox_call: Option<String>,
    /// Report sent to `report_to`, `2*r5 - 30` dB (bits 66..71).
    pub report_db: i8,
}

impl DxpeditionContacts {
    /// Canonical WSJT-X text, e.g. `K1ABC RR73; W9XYZ <KH1/KH7Z> -08`, or
    /// `<...>` for the Fox when its hash does not resolve.
    pub fn text(&self) -> String {
        format!(
            "{} RR73; {} <{}> {:+03}",
            self.rr73_to,
            self.report_to,
            self.fox_call.as_deref().unwrap_or("..."),
            self.report_db
        )
    }
}

/// Quantize a report to the 5-bit DXpedition field the way WSJT-X's
/// `pack77_01` does: `n5 = (report + 30) / 2` with integer division
/// truncating toward zero, then clamped to 0..=31.
pub fn dxpedition_report_to_r5(report_db: i8) -> u8 {
    ((report_db as i32 + 30) / 2).clamp(0, 31) as u8
}

/// Decode a 5-bit DXpedition report field: `2*r5 - 30` dB.
pub fn dxpedition_r5_to_report(r5: u8) -> i8 {
    (2 * (r5 & 0x1F) as i32 - 30) as i8
}

impl Default for Ft8Message {
    fn default() -> Self {
        Self {
            message_type: MessageType::Unknown,
            standard_type: None,
            from_callsign: None,
            to_callsign: None,
            grid_square: None,
            signal_report: None,
            text: None,
            contest_exchange: None,
            special_operation: None,
            payload_bits: BitVec::new(),
            crc: 0,
            crc_valid: false,
            uses_hash_calls: false,
            dxpedition: None,
        }
    }
}

impl fmt::Display for Ft8Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.message_type {
            MessageType::Standard => match self.standard_type {
                Some(StandardMessageType::Cq) => {
                    write!(f, "CQ")?;
                    if let Some(ref op) = self.special_operation {
                        write!(f, " {}", op)?;
                    }
                    if let Some(ref call) = self.from_callsign {
                        write!(f, " {}", call)?;
                    }
                    if let Some(ref grid) = self.grid_square {
                        write!(f, " {}", grid)?;
                    }
                }
                Some(StandardMessageType::Reply) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    if let Some(ref grid) = self.grid_square {
                        write!(f, " {}", grid)?;
                    }
                }
                Some(StandardMessageType::ReplyWithR) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    write!(f, " R")?;
                    if let Some(ref grid) = self.grid_square {
                        write!(f, " {}", grid)?;
                    }
                }
                Some(StandardMessageType::Report) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    if let Some(report) = self.signal_report {
                        write!(f, " {:+03}", report)?;
                    }
                }
                Some(StandardMessageType::ReportWithR) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    // WSJT-X / ft8_lib convention: "K1ABC W9XYZ R-12" — the
                    // sign-prefixed report is appended directly to the `R`
                    // with no separating space.
                    write!(f, " R")?;
                    if let Some(report) = self.signal_report {
                        write!(f, "{:+03}", report)?;
                    }
                }
                Some(StandardMessageType::Rrr) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    write!(f, " RRR")?;
                }
                Some(StandardMessageType::Final73) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    write!(f, " 73")?;
                }
                Some(StandardMessageType::RR73) => {
                    if let Some(ref to) = self.to_callsign {
                        write!(f, "{}", to)?;
                    }
                    if let Some(ref from) = self.from_callsign {
                        write!(f, " {}", from)?;
                    }
                    write!(f, " RR73")?;
                }
                None => write!(f, "<Unknown Standard>")?,
            },
            MessageType::Contest => {
                if let Some(ref to) = self.to_callsign {
                    write!(f, "{}", to)?;
                }
                if let Some(ref from) = self.from_callsign {
                    write!(f, " {}", from)?;
                }
                if let Some(ref exchange) = self.contest_exchange {
                    write!(f, " {}", exchange)?;
                }
            }
            MessageType::FreeText => {
                if let Some(ref text) = self.text {
                    write!(f, "{}", text)?;
                }
            }
            MessageType::FieldDay => {
                if let Some(ref to) = self.to_callsign {
                    write!(f, "{}", to)?;
                }
                if let Some(ref from) = self.from_callsign {
                    write!(f, " {}", from)?;
                }
                if let Some(ref exchange) = self.contest_exchange {
                    write!(f, " {}", exchange)?;
                }
            }
            MessageType::Telemetry => {
                if let Some(ref text) = self.text {
                    write!(f, "{}", text)?;
                } else {
                    write!(f, "<Telemetry>")?;
                }
            }
            MessageType::NonStdCall => {
                // i3=4: one callsign is full, one is hashed
                if let Some(ref to) = self.to_callsign {
                    write!(f, "{}", to)?;
                }
                if let Some(ref from) = self.from_callsign {
                    write!(f, " {}", from)?;
                }
                if let Some(ref exchange) = self.contest_exchange {
                    write!(f, " {}", exchange)?;
                }
            }
            MessageType::DXpedition if self.dxpedition.is_some() => {
                if let Some(ref contacts) = self.dxpedition {
                    write!(f, "{}", contacts.text())?;
                }
            }
            MessageType::Extended | MessageType::DXpedition | MessageType::RTTYRoundup => {
                // Format extended/special messages
                if let Some(ref to) = self.to_callsign {
                    write!(f, "{}", to)?;
                }
                if let Some(ref from) = self.from_callsign {
                    write!(f, " {}", from)?;
                }
                if let Some(ref exchange) = self.contest_exchange {
                    write!(f, " {}", exchange)?;
                }
                if let Some(ref grid) = self.grid_square {
                    write!(f, " {}", grid)?;
                }
            }
            MessageType::Unknown => {
                write!(f, "<Unknown>")?;
            }
        }
        Ok(())
    }
}

impl Ft8Message {
    /// Check whether a decoded message looks like a plausible FT8 transmission.
    ///
    /// OSD-2 produces many CRC-14 false positives (random noise that happens to
    /// pass the 1-in-16384 CRC check). This method rejects decoded payloads that
    /// parse into structurally invalid messages: unknown type, missing callsigns,
    /// or text that contains no callsign-like token.
    pub fn is_plausible(&self) -> bool {
        match self.message_type {
            MessageType::Unknown => false,
            MessageType::FreeText => {
                // Free text messages are rare on-air and are a common source
                // of CRC false positives. The previous structural filter
                // (multi-word with one alphabetic word ≥2 chars) was too
                // lenient: Batch 32 Diagnostic Y found 16 FreeText emissions
                // per hard-200 cleared the structural gate but were 100% FP
                // by jt9 baseline (zero TPs). The autonomous-station profile
                // doesn't generate or expect free-text traffic; reject
                // unconditionally. (Future: an opt-in `accept_freetext`
                // config field could re-enable when needed.)
                false
            }
            MessageType::Telemetry => {
                // Telemetry is not used by pancetta and is the #1 source of
                // CRC-14 false positives: random 71-bit noise payloads with
                // i3=0/n3=5 produce valid-looking hex strings ~14% of the time.
                // Reject unconditionally.
                false
            }
            // hb-058: contest-only message types pancetta never operates —
            // ARRL RTTY Roundup (i3=3), ARRL Field Day (i3=0/n3=3,4), and
            // the EU VHF contest (i3=2). Like Telemetry, they are a
            // disproportionate CRC-14 false-positive source: on the curated
            // hard-200 corpus they account for 433 novel (FP-likely) decodes
            // and ZERO jt9-matched recoveries. pancetta is a general / DX
            // station, not a contest logger, so rejecting them is pure
            // precision with no recall cost.
            //
            // Batch 32 Diagnostic Y revisited the original "DXpedition is
            // deliberately not rejected" stance: on K5ARH's full hard-200
            // corpus, 69 DXpedition-typed emissions are 100% FP with 0 jt9
            // truths matching. The original rationale (real DXpeditions are
            // a high-value target) holds in principle, but K5ARH's eval
            // corpus contains no active DXpedition windows. Reject by
            // default; reintroduce as an opt-in mode when an operator is
            // explicitly hunting active DXpeditions. (Future: a
            // `Ft8Config::accept_dxpedition: bool` field could re-enable.)
            //
            // Same applies to FreeText: even after the structural multi-
            // word/alphabetic-word check above (which already rejects most
            // garbage), 16 emissions per hard-200 cleared the structural
            // gate but were FPs. Reject unconditionally for the autonomous-
            // station profile.
            MessageType::Contest
            | MessageType::FieldDay
            | MessageType::RTTYRoundup
            | MessageType::DXpedition => false,
            // PAN-17 round 2 (Codex review #248, finding 2): i3=4
            // (NonStdCall) does NOT use pack28's packed encoding at all —
            // one callsign is an up-to-11-char base-38 exact pack (e.g.
            // "YS/WE9G", "3E40CDW"; see `pancetta_ft8::encoder`), the
            // other is a 12-bit hash render ("<K5ARH>" resolved, "<...>"
            // unresolved — see `parse_nonstd_call` below). The Standard-
            // type `looks_like_callsign` shape check (3-6 chars, single
            // digit-position pattern) is the WRONG rule for either of
            // those forms — it rejected real, correctly-decoded compound
            // callsigns, meaning a compound-callsign station's reply could
            // be decoded but never reached the QSO engine (the "TX-only,
            // not a working QSO" gap). NonStdCall gets its own shape check.
            MessageType::NonStdCall => {
                let calls: Vec<&str> = [&self.from_callsign, &self.to_callsign]
                    .iter()
                    .filter_map(|opt| opt.as_deref())
                    .collect();
                if calls.is_empty() {
                    return false;
                }
                calls
                    .iter()
                    .all(|call| Self::looks_like_nonstandard_callsign(call))
            }
            MessageType::Standard | MessageType::Extended => {
                // ALL present callsigns must look valid.
                let calls: Vec<&str> = [&self.from_callsign, &self.to_callsign]
                    .iter()
                    .filter_map(|opt| opt.as_deref())
                    .collect();

                if calls.is_empty() {
                    return false;
                }

                if !calls.iter().all(|call| Self::looks_like_callsign(call)) {
                    return false;
                }

                // Both callsigns having /R suffix is extremely rare in real
                // traffic but common in CRC-14 collisions on noise (the
                // packed encoding makes /R a low-cost bit pattern).
                // PAN-529: a `/` inside a hash render (`<VP2V/WE9G>`) is
                // part of the resolved compound call, not a packed portable
                // suffix; only a suffix outside the brackets counts.
                if calls.len() == 2 {
                    let packed_portable = |c: &&str| match c.strip_prefix('<') {
                        Some(hashed) => {
                            hashed.split_once('>').is_some_and(|(_, s)| s.contains('/'))
                        }
                        None => c.contains('/'),
                    };
                    let both_portable = calls.iter().all(packed_portable);
                    if both_portable {
                        return false;
                    }
                }

                // Validate fields THAT ARE PRESENT — don't require absent
                // fields. CRC-collision noise lands wrong by either
                // wrapping a signal_report into impossible territory or by
                // setting grid_square to a malformed string. The protocol
                // also defines a legitimate "empty exchange" code
                // (MAXGRID4+1) which produces a Reply with no grid, used
                // as a bare callsign-pair acknowledgement; we accept it as
                // long as the calls themselves look valid.
                if !self.has_plausible_payload() {
                    return false;
                }

                true
            }
        }
    }

    /// Validate the SOMETHING field for Standard messages.
    ///
    /// Approach: validate fields that ARE PRESENT against protocol rules.
    /// Reject only when a present field is malformed or out of range.
    /// Don't require fields that the protocol allows to be absent.
    ///
    /// CRC-collision noise lands as either a wrapped-i8 signal_report
    /// (e.g., +83 dB, impossible) or as a malformed grid string. Both
    /// are caught here.
    ///
    /// The legitimate "empty exchange" protocol code (MAXGRID4+1)
    /// produces a Reply with no grid — used as a bare callsign-pair
    /// ack. We accept it; the both-calls-valid gate above already
    /// filters the noise patterns most likely to land here.
    fn has_plausible_payload(&self) -> bool {
        // Non-Standard formats that survive to here (DXpedition,
        // NonStdCall, Extended) carry their own format-specific fields
        // (contest_exchange, etc.) and don't use standard_type. Accept
        // them once both calls have already been validated by the caller.
        // (The contest types RTTYRoundup / Contest / FieldDay are rejected
        // outright by is_plausible before reaching this helper — hb-058.)
        if !matches!(self.message_type, MessageType::Standard) {
            return true;
        }

        // CQ messages: parser sets to_callsign = None and from_callsign
        // = the calling station, so the "two calls present" gate above
        // sees only one call. They're identified by standard_type = Cq.
        // (Some early text-path parses leave standard_type unset and
        // mark to_callsign = "CQ" instead — accept that form too.)
        if let Some(ref to) = self.to_callsign {
            if to == "CQ" || to.starts_with("CQ ") {
                return true;
            }
        }

        let Some(stype) = self.standard_type else {
            // Standard message with no recognized subtype = parser
            // couldn't classify the payload. Reject as uninterpretable.
            return false;
        };

        match stype {
            // hb-072: validate the CQ modifier (special_operation) against
            // a whitelist of known FT8 conventions. The fp_format_audit
            // (hb-058 instrument) showed 55 hard-200 novels with "CQ
            // <something>" where the modifier was garbage (CRC-14
            // collision noise); the corresponding 77 real "CQ <modifier>"
            // decodes all use modifiers in the whitelist below. None when
            // bare CQ (no modifier) — accept.
            StandardMessageType::Cq => match self.special_operation.as_deref() {
                None => true,
                Some(m) => Self::is_valid_cq_modifier(m),
            },

            // Token-based exchanges: protocol-defined, no field-level
            // validation needed beyond what the parser already enforced.
            StandardMessageType::Rrr | StandardMessageType::RR73 | StandardMessageType::Final73 => {
                true
            }

            // Reply / ReplyWithR: grid is optional (the "empty exchange"
            // protocol code lands here with grid = None — a valid bare
            // callsign-pair ack). When grid IS present, it must be a
            // valid 4-char Maidenhead — a malformed grid string means
            // the unpacker landed on garbage from a CRC collision.
            StandardMessageType::Reply | StandardMessageType::ReplyWithR => {
                match self.grid_square.as_deref() {
                    Some(g) => Self::is_valid_4char_maidenhead(g),
                    None => true,
                }
            }

            // Report / ReportWithR: signal_report must be in the valid FT8
            // range. The protocol packs reports as `igrid4 - MAXGRID4 - 35`
            // cast to i8, so unallocated igrid4 values wrap to nonsense
            // numbers (e.g., +83 dB). Accept only physically possible
            // values; -50..+49 is generous (real-world FT8 reports are
            // -30..+20, but allow margin for intentionally extreme tests).
            StandardMessageType::Report | StandardMessageType::ReportWithR => {
                match self.signal_report {
                    Some(r) if self.uses_hash_calls => (-50..=50).contains(&r),
                    Some(r) => (-50..=49).contains(&r),
                    None => false,
                }
            }
        }
    }

    /// Check that `g` is a valid 4-character Maidenhead grid (e.g., FN42).
    /// First two chars in A-R, next two in 0-9. Used to filter wrap-induced
    /// "grid" strings that pass mixed-radix bounds but aren't real locators.
    fn is_valid_4char_maidenhead(g: &str) -> bool {
        let chars: Vec<char> = g.chars().collect();
        if chars.len() != 4 {
            return false;
        }
        ('A'..='R').contains(&chars[0])
            && ('A'..='R').contains(&chars[1])
            && chars[2].is_ascii_digit()
            && chars[3].is_ascii_digit()
    }

    /// Heuristic suspicion score (0 = normal, higher = more suspicious).
    ///
    /// Used for progressive validation: messages with low confidence AND
    /// high suspicion are rejected, while either alone is acceptable.
    pub fn suspicion_score(&self) -> u32 {
        let mut score = 0u32;

        let calls: Vec<&str> = [&self.from_callsign, &self.to_callsign]
            .iter()
            .filter_map(|opt| opt.as_deref())
            .collect();

        // Both callsigns exactly 6 characters (packed space-fill) — common
        // in CRC collisions, uncommon in real QSOs
        if calls.len() == 2 && calls.iter().all(|c| c.replace('/', "").len() == 6) {
            score += 1;
        }

        // Any callsign has a portable suffix (/R, /P, etc.)
        if calls.iter().any(|c| c.contains('/')) {
            score += 1;
        }

        // CQ with non-standard modifier (not DX, NA, EU, RU, AS, AF, etc.)
        if let Some(ref op) = self.special_operation {
            let known = [
                "DX", "NA", "EU", "AS", "AF", "SA", "OC", "AN", "RU", "POTA", "SOTA", "QRP", "FD",
                "TU", "TEST",
            ];
            let is_numeric = op.chars().all(|c| c.is_ascii_digit());
            if !known.contains(&op.as_str()) && !is_numeric {
                score += 2;
            }
        }

        score
    }

    /// Check if a callsign prefix matches a valid ITU allocation.
    ///
    /// Extracts the 1-2 character prefix from a callsign and checks it against
    /// known ITU prefix allocations. This eliminates OSD false positives like
    /// "QY3HUG", "XO4XKQ", "H63SII" which have structurally valid callsign
    /// formats but use prefixes never allocated by the ITU.
    ///
    /// Prefix extraction:
    /// - Starts with digit: prefix is first 2 chars (e.g., "3B8ABC" -> "3B")
    /// - Starts with letter + digit: prefix is first letter (e.g., "W1ABC" -> "W")
    /// - Starts with two letters: prefix is first 2 letters (e.g., "VE3XYZ" -> "VE")
    fn is_valid_itu_prefix(callsign: &str) -> bool {
        let chars: Vec<char> = callsign.chars().collect();
        if chars.len() < 3 {
            return false;
        }

        // Extract prefix based on pattern
        if chars[0].is_ascii_digit() {
            // Starts with digit: prefix is 2 chars (e.g., 3B, 4X, 9A)
            if chars.len() < 2 {
                return false;
            }
            let prefix: String = chars[..2].iter().collect();
            return Self::is_allocated_prefix_2char_numeric(&prefix);
        }

        if chars[0].is_ascii_alphabetic() && chars.len() > 1 && chars[1].is_ascii_digit() {
            // Could be single letter prefix (e.g., W1ABC -> W) or
            // letter+digit prefix (e.g., A71A -> A7, H44ABC -> H4)
            if Self::is_allocated_prefix_1char(chars[0]) {
                return true;
            }
            // Check letter+digit as a 2-char prefix
            let prefix: String = chars[..2].iter().collect();
            return Self::is_allocated_prefix_letter_digit(&prefix);
        }

        if chars[0].is_ascii_alphabetic() && chars.len() > 1 && chars[1].is_ascii_alphabetic() {
            // Two letter prefix (e.g., VE, JA, EA, DL)
            let prefix: String = chars[..2].iter().collect();
            return Self::is_allocated_prefix_2char_alpha(&prefix);
        }

        false
    }

    /// Check single-letter ITU prefix allocations.
    ///
    /// Only letters that are used as standalone single-char prefixes (letter+digit)
    /// return true. Letters like H, L, O, X always require a second letter to form
    /// a valid prefix (e.g., HA, HB, not H3). This is important for rejecting
    /// false positives like "H63SII".
    fn is_allocated_prefix_1char(c: char) -> bool {
        // These letters are allocated as standalone single-letter prefixes:
        // B (China: B1-B9), C (various), D (Germany: D1-D9 via DA-DR block),
        // E (various), F (France), G (UK), I (Italy), J (Japan: JA block covers J1-J9),
        // K (USA), M (UK), N (USA), R (Russia), S (Sweden/Poland), T (various),
        // U (Russia/Ukraine/etc), V (various), W (USA), Y (various), Z (various)
        //
        // NOT standalone: A (always 2-char like AA, AP), H (always HA, HB, etc.),
        // L (always LA, LU, etc.), O (always OA, OE, etc.), P (always PA, PY, etc.),
        // Q (reserved for Q-codes), X (always XE, XU, etc.)
        matches!(
            c,
            'B' | 'C'
                | 'D'
                | 'E'
                | 'F'
                | 'G'
                | 'I'
                | 'J'
                | 'K'
                | 'M'
                | 'N'
                | 'R'
                | 'S'
                | 'T'
                | 'U'
                | 'V'
                | 'W'
                | 'Y'
                | 'Z'
        )
    }

    /// Check 2-char alphabetic prefix allocations (letter+letter).
    /// Covers the major ITU allocations. When in doubt, accept.
    fn is_allocated_prefix_2char_alpha(prefix: &str) -> bool {
        let bytes = prefix.as_bytes();
        if bytes.len() != 2 {
            return false;
        }
        let first = bytes[0];
        let second = bytes[1];
        match first {
            // A: AA-AL=USA, AP=Pakistan, A2=Botswana, A3=Tonga, A4=Oman,
            //    A5=Bhutan, A6=UAE, A7=Qatar, A9=Bahrain
            b'A' => matches!(second, b'A'..=b'L' | b'M'..=b'P' | b'R'..=b'Z'),
            // B: BA-BZ=China (BA-BT), BV=Taiwan, BY=China
            b'B' => true, // All B? allocated
            // C: CA-CE=Chile, CF-CK=Canada, CM-CO=Cuba, CP=Bolivia,
            //    CQ-CU=Portugal, CV-CX=Uruguay, CY-CZ=Canada, CN=Morocco
            b'C' => true, // All C? allocated
            // D: DA-DR=Germany, DS-DT=South Korea, DU-DZ=Philippines
            b'D' => true, // All D? allocated
            // E: EA-EH=Spain, EI=Ireland, EK=Armenia, EL=Liberia,
            //    EP-EQ=Iran, ER=Moldova, ES=Estonia, ET=Ethiopia, EU-EW=Belarus, EX=Kyrgyzstan, EY=Tajikistan, EZ=Turkmenistan
            b'E' => true, // All E? allocated
            // F: FA-FZ=France
            b'F' => true,
            // G: GA-GZ=UK
            b'G' => true,
            // H: HA-HB=Hungary/Switzerland, HC-HD=Ecuador, HE=Switzerland,
            //    HF=Poland, HH=Haiti, HI=Dominican Republic, HJ-HK=Colombia,
            //    HL=South Korea, HM=North Korea, HP=Panama, HQ=Honduras,
            //    HR=Honduras, HS=Thailand, HT=Nicaragua, HU=El Salvador, HV=Vatican, HZ=Saudi Arabia
            b'H' => second.is_ascii_uppercase(),
            // I: IA-IZ=Italy
            b'I' => true,
            // J: JA-JS=Japan, JT-JV=Mongolia, JW-JX=Norway, JY=Jordan, JZ=Indonesia
            //    JD=Ogasawara/Minami Torishima
            b'J' => true, // All J? allocated
            // K: KA-KZ=USA
            b'K' => true,
            // L: LA-LN=Norway, LO-LW=Argentina, LX=Luxembourg, LY=Lithuania, LZ=Bulgaria
            b'L' => matches!(second, b'A'..=b'N' | b'O'..=b'W' | b'X' | b'Y' | b'Z'),
            // M: MA-MZ=UK
            b'M' => true,
            // N: NA-NZ=USA
            b'N' => true,
            // O: OA-OC=Peru, OD=Lebanon, OE=Austria, OF-OJ=Finland, OK-OL=Czech,
            //    OM=Slovakia, ON-OT=Belgium, OU-OZ=Denmark
            b'O' => true, // All O? allocated
            // P: PA-PI=Netherlands, PJ=Netherlands Antilles, PK-PO=Indonesia,
            //    PP-PY=Brazil, PZ=Suriname
            b'P' => true, // All P? allocated
            // Q: QA-QZ reserved for Q-codes, NOT valid callsign prefixes
            b'Q' => false,
            // R: RA-RZ=Russia
            b'R' => true,
            // S: SA-SM=Sweden, SN-SR=Poland, SS-SM=Egypt, ST=Sudan, SU=Egypt,
            //    SV-SZ=Greece
            b'S' => true, // All S? allocated
            // T: TA-TC=Turkey, TD=Guatemala, TE=Costa Rica, TF=Iceland,
            //    TG=Guatemala, TI=Costa Rica, TJ=Cameroon, TK=Corsica,
            //    TL=Central Africa, TN=Congo, TO-TQ=France overseas, TR=Gabon,
            //    TS=Tunisia, TT=Chad, TU=Ivory Coast, TY=Benin, TZ=Mali
            b'T' => matches!(second, b'A'..=b'U' | b'Y' | b'Z'),
            // U: UA-UI=Russia, UJ-UM=Uzbekistan, UN-UQ=Kazakhstan, UR-UZ=Ukraine
            b'U' => second.is_ascii_uppercase(),
            // V: VA-VG=Canada, VH-VN=Australia, VO=Canada, VP-VQ=UK overseas,
            //    VR=Hong Kong, VS=UK overseas, VU=India, VV-VW=unassigned?, VX-VY=Canada, VZ=Australia
            b'V' => {
                matches!(second, b'A'..=b'G' | b'H'..=b'N' | b'O' | b'P'..=b'Q' | b'R' | b'S' | b'U' | b'X'..=b'Z')
            }
            // W: WA-WZ=USA
            b'W' => true,
            // X: XA-XI=Mexico, XJ-XO=Canada, XP=Denmark(Greenland), XQ-XR=Chile,
            //    XS=China, XT=Burkina Faso, XU=Cambodia, XV=Vietnam, XW=Laos,
            //    XX=Macao, XY-XZ=Myanmar
            b'X' => {
                matches!(second, b'A'..=b'I' | b'J'..=b'O' | b'P' | b'Q'..=b'R' | b'S' | b'T' | b'U' | b'V' | b'W' | b'X' | b'Y'..=b'Z')
            }
            // Y: YA=Afghanistan, YB-YH=Indonesia, YI=Iraq, YJ=Vanuatu,
            //    YK=Syria, YL=Latvia, YM=Turkey, YN=Nicaragua, YO=Romania,
            //    YS=El Salvador, YT-YU=Serbia, YV-YY=Venezuela, YZ=Serbia
            // NOT: YP, YQ, YR are Romania
            b'Y' => second.is_ascii_uppercase(),
            // Z: ZA=Albania, ZB-ZJ=UK overseas, ZK-ZM=New Zealand, ZN-ZO=UK overseas,
            //    ZP=Paraguay, ZR-ZU=South Africa, ZV-ZZ=Brazil
            b'Z' => matches!(second, b'A'..=b'U' | b'V'..=b'Z'),
            _ => false,
        }
    }

    /// Check letter+digit 2-char prefix allocations (e.g., A7=Qatar, H4=Solomon Islands).
    /// These are prefixes where the first character is a letter and second is a digit,
    /// but the letter alone is NOT a standalone prefix.
    fn is_allocated_prefix_letter_digit(prefix: &str) -> bool {
        let bytes = prefix.as_bytes();
        if bytes.len() != 2 || !bytes[0].is_ascii_alphabetic() || !bytes[1].is_ascii_digit() {
            return false;
        }
        // ITU allocated letter+digit prefixes (non-exhaustive, covering major ones)
        matches!(
            prefix,
            // A: A2=Botswana, A3=Tonga, A4=Oman, A5=Bhutan, A6=UAE, A7=Qatar, A9=Bahrain
            "A2" | "A3" | "A4" | "A5" | "A6" | "A7" | "A9" |
            // H: H4=Solomon Islands, H4 is the only H+digit allocation
            "H4" |
            // L: L2-L9=Argentina (LU block)
            "L2" | "L3" | "L4" | "L5" | "L6" | "L7" | "L8" | "L9" |
            // O: no standalone O+digit
            // P: P2=Papua New Guinea, P4=Aruba, P5=North Korea
            "P2" | "P4" | "P5" |
            // X: no standalone X+digit
            // A catch-all for any we might have missed: be permissive for common ones
            "O2" | "O3" | "O4" | "O5" | "O6" | "O7" | "O8" | "O9"
        )
    }

    /// Check 2-char prefix starting with a digit (e.g., 3B, 4X, 9A).
    fn is_allocated_prefix_2char_numeric(prefix: &str) -> bool {
        let bytes = prefix.as_bytes();
        if bytes.len() != 2 || !bytes[1].is_ascii_alphabetic() {
            return false;
        }
        let first = bytes[0];
        let second = bytes[1].to_ascii_uppercase();
        match first {
            // 2: 2D-2M=UK, 2E=UK
            b'2' => matches!(second, b'D' | b'E' | b'I' | b'J' | b'M' | b'W'),
            // 3: 3A=Monaco, 3B=Mauritius, 3C=Equatorial Guinea, 3D=Eswatini/Fiji,
            //    3G=Chile, 3V=Tunisia, 3W=Vietnam, 3X=Guinea, 3Y=Bouvet, 3Z=Poland
            b'3' => matches!(
                second,
                b'A' | b'B' | b'C' | b'D' | b'G' | b'V' | b'W' | b'X' | b'Y' | b'Z'
            ),
            // 4: 4J-4K=Azerbaijan, 4L=Georgia, 4M=Venezuela, 4O=Montenegro,
            //    4S=Sri Lanka, 4U=UN, 4V=Haiti, 4W=Timor-Leste, 4X=Israel, 4Z=Israel
            b'4' => matches!(
                second,
                b'J' | b'K' | b'L' | b'M' | b'O' | b'S' | b'U' | b'V' | b'W' | b'X' | b'Z'
            ),
            // 5: 5A=Libya, 5B=Cyprus, 5C=Morocco, 5H-5I=Tanzania, 5N-5O=Nigeria,
            //    5R-5S=Madagascar, 5T=Mauritania, 5U=Niger, 5V=Togo, 5W=Samoa,
            //    5X=Uganda, 5Y-5Z=Kenya
            b'5' => matches!(
                second,
                b'A' | b'B'
                    | b'C'
                    | b'H'
                    | b'I'
                    | b'N'
                    | b'O'
                    | b'R'
                    | b'S'
                    | b'T'
                    | b'U'
                    | b'V'
                    | b'W'
                    | b'X'
                    | b'Y'
                    | b'Z'
            ),
            // 6: 6K-6N=South Korea, 6O=Somalia, 6V-6W=Senegal, 6Y=Jamaica
            b'6' => matches!(second, b'K'..=b'N' | b'O' | b'V' | b'W' | b'Y'),
            // 7: 7J-7N=Japan, 7O=Yemen, 7P=Lesotho, 7Q=Malawi, 7R=Algeria,
            //    7S=Sweden, 7T-7Y=Algeria, 7X=Algeria, 7Z=Saudi Arabia
            b'7' => {
                matches!(second, b'J'..=b'N' | b'O' | b'P' | b'Q' | b'R' | b'S' | b'T'..=b'Y' | b'Z')
            }
            // 8: 8P=Barbados, 8Q=Maldives, 8R=Guyana, 8S=Sweden, 8J-8N=Japan
            b'8' => matches!(second, b'J'..=b'N' | b'P' | b'Q' | b'R' | b'S'),
            // 9: 9A=Croatia, 9G=Ghana, 9H=Malta, 9I-9J=Zambia, 9K=Kuwait,
            //    9L=Sierra Leone, 9M=Malaysia, 9N=Nepal, 9O-9T=Congo (DRC),
            //    9U=Burundi, 9V=Singapore, 9W=Malaysia, 9X=Rwanda, 9Y-9Z=Trinidad
            b'9' => matches!(
                second,
                b'A' | b'G' | b'H' | b'I' | b'J' | b'K' | b'L' | b'M' | b'N' | b'O'
                    ..=b'T' | b'U' | b'V' | b'W' | b'X' | b'Y' | b'Z'
            ),
            _ => false,
        }
    }

    /// Check if a string looks like a ham radio callsign.
    ///
    /// Uses the FT8 packed callsign format constraints. The 28-bit encoding
    /// packs calls as: c0(37) * c1(36) * c2(10) * c3(27) * c4(27) * c5(27).
    /// Position c2 is always a digit (0-9), c3-c5 are letters or space,
    /// c0 is space/digit/letter, c1 is digit/letter. This means the third
    /// hb-072: validate a CQ message's modifier (`special_operation`)
    /// against the known FT8 conventions. Real `CQ <modifier>` traffic on
    /// the hard-200 corpus uses one of: a continent / propagation
    /// indicator (DX, NA, SA, EU, AS, AF, OC), a power class (QRP), a
    /// program tag (POTA, SOTA, FD, RU, TEST), an all-digit CQ-zone /
    /// numeric exchange (≤ 3 digits), or a short alpha prefix /
    /// state code (≤ 3 letters, e.g. K, W, JA, NY). CRC-14 collision
    /// noise typically lands on garbage tokens outside this set — the
    /// fp_format_audit (hb-058) found 55 hard-200 novels here vs 77
    /// real, and the real ones all match this whitelist.
    fn is_valid_cq_modifier(modifier: &str) -> bool {
        // PAN-330: delegates to the shared core *decoded* policy. Absence
        // (an empty modifier) remains a caller decision that this validator
        // accepts as "no modifier present".
        modifier.is_empty() || pancetta_core::ft8_tokens::is_decoded_cq_modifier(modifier)
    }

    /// character is always a digit, and chars 4-6 are always letters/space.
    ///
    /// Valid examples: W1AW, KA7RLM, R9AA, 4X1RF, 3DA0WW, 9A1A.
    /// Rejects: 817ZOH (positions 0-2 all digits), Q8JCE (no digit at pos 2).
    fn looks_like_callsign(s: &str) -> bool {
        // Hash-based callsigns like <...nnn> are OK
        if s.starts_with('<') {
            return true;
        }
        // Strip /R, /P, /MM etc. portable suffixes for validation
        let base = s.split('/').next().unwrap_or(s);
        let chars: Vec<char> = base.chars().collect();
        let len = chars.len();
        // Packed callsigns are always 6 chars (space-padded), but after
        // trimming they're 3-6 chars.
        if !(3..=6).contains(&len) {
            return false;
        }
        if !chars.iter().all(|c| c.is_ascii_alphanumeric()) {
            return false;
        }

        // The FT8 encoding guarantees: in the 6-char packed representation,
        // position 2 (0-indexed) is always a digit. For trimmed calls shorter
        // than 3 chars at the front, position 2 in the PACKED form maps to
        // different positions in the trimmed form. But since unpack_basecall
        // already validated the encoding, we just need to check the structural
        // pattern: there must be exactly one digit "separator" with letters
        // after it (the suffix).
        //
        // Find the last digit — suffix letters come after it.
        let last_digit_pos = chars.iter().rposition(|c| c.is_ascii_digit());
        match last_digit_pos {
            Some(pos) => {
                // Must have at least 1 suffix letter after the last digit
                let suffix_len = len - pos - 1;
                if suffix_len < 1 {
                    return false;
                }
                // Suffix must be all letters
                if !chars[pos + 1..].iter().all(|c| c.is_ascii_alphabetic()) {
                    return false;
                }
                // The last digit should be at position 0, 1, or 2
                // (corresponding to the c2 digit in the 6-char packed form).
                // Position 3+ would mean digits in the suffix region.
                if pos > 2 {
                    return false;
                }
                // Count total digits — at most 2 (e.g., 4V2, 3D0)
                let digit_count = chars.iter().filter(|c| c.is_ascii_digit()).count();
                if digit_count > 2 {
                    return false;
                }
                // Check ITU prefix validity to reject OSD false positives
                // with structurally valid but unallocated prefixes (e.g., QY, XO, H6)
                if !Self::is_valid_itu_prefix(base) {
                    return false;
                }
                true
            }
            None => false, // no digits at all
        }
    }

    /// Plausibility check for a callsign field inside an i3=4
    /// (`NonStdCall`) message — PAN-17 round 2 (Codex review #248, finding
    /// 2). `looks_like_callsign` enforces `pack28`'s packed-encoding shape
    /// (3-6 chars, exactly one digit "block" in the first 3 positions),
    /// which is simply the wrong rule here: i3=4 doesn't use that encoding
    /// at all. A field is plausible if it's one of:
    ///   - `"CQ"` — the addressee-less token `parse_nonstd_call`'s icq
    ///     branch uses,
    ///   - a hash-render form, `"<K5ARH>"` (resolved 12-bit hash) or
    ///     `"<...>"` (unresolved hash-miss placeholder) — anything
    ///     bracketed is accepted here; a *resolved* one is exactly as
    ///     trustworthy as any other decoded callsign, and an *unresolved*
    ///     one still identifies a real (if unknown) callsign occupying the
    ///     OTHER slot, so the surrounding message (report/RR73/73) can
    ///     still plausibly be a real frame — downstream identity checks
    ///     (`pancetta_core::callsign::callsigns_match`) refuse to actually
    ///     match `<...>` against anything, so accepting the SHAPE here
    ///     doesn't relax who a message can be treated as addressed to,
    ///   - the exact 58-bit base-38 form: up to 11 characters, all from
    ///     the hash-callsign charset (`encoder::HASH_CALL_CHARSET`), with
    ///     both a digit and a letter present (the same coarse "is this
    ///     shaped like a real callsign" sanity check the ENCODE side uses,
    ///     `encoder::looks_like_callsign` — keeping the two in agreement).
    ///
    /// PAN-22 (round 3+ finding): `unpack58` already trims leading/trailing
    /// padding before this is called, so any space still present here is
    /// INTERIOR (e.g. `"A1 B"`) — that can never occur in a real callsign,
    /// only in a CRC-valid noise decode. Reject it rather than accepting it
    /// alongside the wire charset, which would weaken false-positive
    /// rejection of such decodes.
    fn looks_like_nonstandard_callsign(s: &str) -> bool {
        if s == "CQ" {
            return true;
        }
        if s.starts_with('<') && s.ends_with('>') && s.len() >= 2 {
            return true;
        }
        let len = s.chars().count();
        if !(3..=11).contains(&len) {
            return false;
        }
        if !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '/') {
            return false;
        }
        s.chars().any(|c| c.is_ascii_digit()) && s.chars().any(|c| c.is_ascii_alphabetic())
    }
}

/// "Is this token shaped like a real (possibly compound) callsign" check.
///
/// Originally lived in `encoder.rs` (guarding the i3=4 nonstandard-callsign
/// TX path against being triggered by arbitrary free text) but was moved
/// here — PAN-27 round 5 (Codex round-2 review of PR #305, finding 2) needs
/// the DECODER's type-4 hash-seeding loop (`Ft8Decoder`'s
/// `add_callsign` learning step in decoder.rs) to apply this exact
/// same strict shape check before learning a type-4 exact field into the
/// callsign hash table — `looks_like_nonstandard_callsign` above is
/// deliberately looser (any alphanumeric run with a digit and a letter) and
/// was letting free-text-shaped CRC-valid garbage (e.g. `"ABC1D"`) get
/// learned as a "real" callsign, so a LATER frame sharing its 12-bit hash
/// rendered as that bogus identity instead of resolving correctly.
/// Living here gives one function for the encoder and the decoder, so the
/// decoder never duplicates a second, possibly-diverging check (PAN-331
/// compiles the encoder in every build; the single home still holds).
///
/// PAN-17 round 2 (Codex review): the original version of this check (≥3
/// chars, has a digit AND a letter, in any position) was too loose —
/// `"HELLO1 WORLD2"` is valid 13-char free text, but both tokens pass that
/// check and fit the 58-bit hash-callsign field, so `encode_message` would
/// silently transmit a WRONG type-4 frame instead of the requested free
/// text. Real callsigns (including compound forms) always have their digit
/// "block" with letters on BOTH sides — a prefix before it and a suffix
/// after it (`K1ABC`, `WE9G`, `8G81PA`, `3E40CDW`) — never a bare trailing
/// digit with no suffix letters (`HELLO1`, `WORLD2`). This mirrors this
/// module's own `looks_like_callsign` (the Standard-type shape rule), so
/// the two paths agree on what a plausible callsign looks like.
///
/// PAN-22 (round 3+ finding): a trailing `/<digits>` is the call-area
/// reassignment convention (`K1ABC/4`, `W1AW/8`) — `pack28` only special-
/// cases `/P`/`/R`, so this genuinely needs the i3=4 fallback, and
/// `pancetta-qso::exchange::validate_callsign` already treats it as a valid
/// compound form. Strip it and validate the base call underneath.
///
/// PAN-27 (round 4 finding): the suffix-after-digit rule alone still
/// misclassifies ordinary words like `"ABC1D"`/`"EFG2H"` as callsign-shaped
/// (they satisfy it too). Real callsign/DXCC prefixes are at most 2 letters
/// before the first digit (`K1`, `W1`, `AB1`), or a digit-led international
/// form with none at all (`8G8...`, `3E4...`) — a longer all-letter run
/// before the first digit is an ordinary word, not a prefix.
pub(crate) fn looks_like_compound_callsign(s: &str) -> bool {
    if s.len() < 3 {
        return false;
    }
    if let Some(slash_pos) = s.rfind('/') {
        let base = &s[..slash_pos];
        let suffix = &s[slash_pos + 1..];
        if base.is_empty() {
            return false;
        }
        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            return looks_like_compound_callsign(base);
        }
        // Compound prefix/homecall form (e.g. "YS/WE9G", "PJ4/KA1ABC"):
        // validate the shape of the final component; earlier components
        // (the DXCC prefix) just need to be present.
        return looks_like_compound_callsign_shape(suffix.as_bytes());
    }
    looks_like_compound_callsign_shape(s.as_bytes())
}

/// Digit/letter shape check shared by `looks_like_compound_callsign`'s
/// branches — see that function's doc for the rationale of each rule.
fn looks_like_compound_callsign_shape(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    let Some(last_digit_pos) = bytes.iter().rposition(u8::is_ascii_digit) else {
        return false; // no digit at all
    };
    // At least one suffix letter after the last digit.
    if last_digit_pos + 1 >= bytes.len()
        || !bytes[last_digit_pos + 1..]
            .iter()
            .all(u8::is_ascii_alphabetic)
    {
        return false;
    }
    // The prefix before the FIRST digit must be a plausible callsign/DXCC
    // prefix: at most 2 letters (or none, for a digit-led form).
    let first_digit_pos = bytes.iter().position(u8::is_ascii_digit).unwrap();
    let prefix = &bytes[..first_digit_pos];
    if prefix.is_empty() {
        // Digit-led form (e.g. "8G81PA", "3E40CDW"): a genuine digit-led
        // DXCC prefix always has a letter immediately after that leading
        // digit ("8G...", "3E..."). Free text that merely starts with a
        // digit run — "1234A" — has another digit right after the first
        // one, not a letter, so it must NOT satisfy this shape check
        // (PAN-27 round 5 / Codex round-2 finding 1: an empty prefix
        // previously passed unconditionally, misclassifying free text like
        // "1234A 5678B" as a compound-callsign exchange and transmitting a
        // bogus i3=4 frame instead of the requested free text).
        return first_digit_pos + 1 < bytes.len()
            && bytes[first_digit_pos + 1].is_ascii_alphabetic();
    }
    prefix.len() <= 2 && prefix.iter().all(u8::is_ascii_alphabetic)
}

/// Decoded FT8 message with metadata
#[derive(Debug, Clone)]
pub struct DecodedMessage {
    /// Parsed message content
    pub message: Ft8Message,
    /// Plain text representation
    pub text: String,
    /// Signal-to-noise ratio in dB
    pub snr_db: f32,
    /// Decoding confidence (0.0 - 1.0)
    pub confidence: f32,
    /// Frequency offset in Hz
    pub frequency_offset: f64,
    /// Time offset in seconds
    pub time_offset: f64,
    /// PAN-153 round-9 finding 1/3: the fractional `time_step` offset
    /// (same units/convention as `CostasCandidate::time_refinement`,
    /// `0.0` = integer-bin alignment) the sync candidate that produced
    /// this decode carried, when known. `DecodedMessage::time_offset`
    /// is the coarse integer-grid time in seconds and does NOT encode
    /// this — reconstructing it from `time_offset`'s rounding remainder
    /// (the round-8 fix) degenerates to floating-point noise whenever
    /// `time_offset` was itself built from an integer-only `time_step`
    /// grid, which is true on the dominant decode path
    /// (`par_decode_candidate`'s primary spectrogram-based extraction).
    /// Set explicitly at construction sites that have the originating
    /// candidate in scope; `0.0` elsewhere (FFI import, template
    /// constructors, test scaffolding) — the same default `reverse_
    /// derive_candidate` always produced before this field existed, so
    /// every such caller is an exact no-op.
    pub time_refinement: f64,
    /// Decode timestamp
    pub timestamp: SystemTime,
    /// Number of error corrections applied
    pub error_corrections: u8,
    /// Tone symbols (79 values, 0-7) for signal reconstruction in multi-pass subtraction.
    /// None if symbols were not preserved during decoding.
    pub tone_symbols: Option<Vec<u8>>,
    /// AP (A Priori) level used for this decode: 0 = no AP, 1-4 = AP level used.
    pub ap_level: u8,
    /// Parity of the FT8 slot whose audio produced this decode. `None` until
    /// the coordinator's decoder dispatch tags it (which it does for every
    /// message routed to TUI / QSO / autonomous). Constructors leave it
    /// unset because they don't have access to the slot timing.
    pub slot_parity: Option<pancetta_core::slot::SlotParity>,
    /// PAN-67: dial frequency (Hz) the audio window that produced this
    /// decode was captured on. `None` until the coordinator's decoder
    /// dispatch tags it (same stamping site as `slot_parity`, for every
    /// message routed to TUI / QSO / autonomous / PSKReporter).
    /// Constructors leave it unset because they don't have access to the
    /// DSP pipeline's dial capture. Consumers that need "what band was
    /// this decode heard on" MUST prefer this field over re-reading a
    /// live "current dial" value — decoding is real CPU work with a
    /// wall-clock gap after window-close, so a live re-read at process
    /// time can race a since-happened band switch and mislabel the
    /// decode under the wrong band.
    pub captured_dial_hz: Option<u64>,
    /// hb-129: Time elapsed from window-start until this decode passed CRC
    /// and became available (presentation-time, not arrival-time).
    /// `None` for decodes produced by external paths (ft8_lib FFI) or
    /// for unit-test scaffolding where the decode pipeline doesn't run.
    /// Used by the research harness to compute Time-To-First-Decode (TTFD)
    /// per WAV — see `research/ideation/2026-06-01-metric.md` M1.
    pub decode_time_into_window: Option<Duration>,
    /// hb-237 Session 2: provenance marker for the cross-sequence A7 consumer.
    /// `true` when this decode was emitted by
    /// [`crate::decoder::Ft8Decoder::try_cross_sequence_decodes`]; `false`
    /// for every other code path (standard pipeline, ft8_lib FFI, within-slot
    /// a7, etc.). Used downstream by the coordinator's log/FP-filter path
    /// to tell A7 decodes apart. Inspired by spec ref
    /// `research/specs/spec-wsjtr-cross-sequence-a7.md` §12 ("output marking").
    pub via_cross_sequence_a7: bool,
    /// FDR Session 1: per-decode confidence telemetry from the BP/OSD
    /// pipeline. `Some(_)` when the native pancetta-ft8 pipeline produced
    /// the decode and the new feature-tracking API was used; `None` for
    /// older code paths (ft8_lib FFI, scaffolding constructors, AP
    /// injection paths that don't run the BP/OSD telemetry path).
    /// Inputs to the FDR per-message-type confidence gate (Sessions 2-4);
    /// also a useful diagnostic for hb-103 content scoring and tier-aware
    /// behaviors. Inspired by spec ref `spec-wsjtx-improved-fdr.md`.
    pub confidence_features: Option<ConfidenceFeatures>,
    /// W2.1: signal-domain acceptance metric (soft distance + hard-error
    /// count + optional coherence) computed against the channel LLRs that
    /// produced this codeword. See [`crate::acceptance`] for how this is
    /// computed. `Some(_)` when the native LDPC decode path had `score()`
    /// called on it; `None` for paths that don't run a CRC-verified LDPC
    /// decode at all (e.g. the a7 cross-sequence template-match path,
    /// which never runs BP/OSD), for ft8_lib FFI decodes, and for
    /// hand-built test scaffolding. **Bit-exact task**: nothing in the
    /// decode pipeline reads this field to accept or reject a decode yet —
    /// it is purely descriptive telemetry for the W2.1 calibration run and
    /// later gating tasks (W2.2-W2.5).
    pub acceptance: Option<crate::acceptance::AcceptanceScore>,
}

/// FDR per-decode confidence features captured by the BP/OSD path.
/// All fields are `Option<_>` so individual telemetry sources can be
/// missing without forcing the others to be absent. Inspired by spec
/// ref `spec-wsjtx-improved-fdr.md` §"Inputs".
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ConfidenceFeatures {
    /// Number of BP iterations the decoder ran before convergence
    /// (LDPC syndrome cleared). Bounded by `Ft8Config::ldpc_iterations`,
    /// so `0..=255` is safe in a `u8`. `None` when BP didn't run or
    /// the code path doesn't report it.
    pub bp_iterations_used: Option<u8>,
    /// OSD depth at which the decoder accepted the codeword. `None`
    /// when BP converged without OSD, or when the code path doesn't
    /// report it. Range `0..=4`.
    pub osd_depth_used: Option<u8>,
    /// Number of hard-decision bit errors OSD corrected on top of the
    /// failing BP output. Higher = OSD did more work, which (per FDR
    /// theory) maps to lower confidence in the result.
    pub nharderrs: Option<u8>,
    /// Smallest LLR magnitude across the converged codeword's 174
    /// bits. Higher = more confident; below ~1.0 in log-base-e LLR
    /// units signals "this bit was nearly a coin-flip."
    pub min_llr_magnitude: Option<f32>,
    /// hb-247: deterministic ordinal recording which pipeline stage
    /// produced this decode. Higher = more aggressive recovery, which
    /// correlates with FP risk (Batches 79-80 measured the wall-clock
    /// proxy at +0.03 AUC; this replaces it run-stably).
    /// 0 = primary standard pass (pass 0)
    /// 1 = later standard pass (pass >= 1)
    /// 2 = cross-cycle averaging (hb-056)
    /// 3 = coherent-multipass residual round
    /// 4 = joint-pair retry (hb-086)
    /// 5 = a7-family recovery: the a7 template cross-correlation pass
    ///     (hb-048) and the extra standard pass it triggers
    ///     (fourth_pass_after_a7)
    /// 6 = sync-relaxation hook
    /// 7 = hb-252 BICM-ID SOMAP rescue (Batch 98) — iterative
    ///     demodulation rescue of a CRC-failed primary-pass candidate.
    ///     NOTE: the shipped hb-103 v3 content gate maps
    ///     `lateness_frac = origin/6` clamped to `[0, 1]`, so 7
    ///     intentionally saturates at the maximum lateness penalty.
    /// `None` = decode predates stamping or came from a path that
    /// doesn't stamp (FFI, tests constructing messages directly).
    #[cfg_attr(feature = "serde", serde(default))]
    pub decode_origin: Option<u8>,
}

impl DecodedMessage {
    /// Create a new decoded message
    pub fn new(
        message: Ft8Message,
        snr_db: f32,
        confidence: f32,
        frequency_offset: f64,
        time_offset: f64,
    ) -> Self {
        let text = message.to_string();
        Self {
            message,
            text,
            snr_db,
            confidence,
            frequency_offset,
            time_offset,
            time_refinement: 0.0,
            timestamp: SystemTime::now(),
            error_corrections: 0,
            tone_symbols: None,
            ap_level: 0,
            slot_parity: None,
            captured_dial_hz: None,
            decode_time_into_window: None,
            via_cross_sequence_a7: false,
            confidence_features: None,
            acceptance: None,
        }
    }

    /// Create a DecodedMessage from ft8_lib FFI output.
    ///
    /// Parses the text string into an Ft8Message with best-effort field
    /// extraction.  The SNR comes from ft8_lib's `status.time` field
    /// (which is actually the SNR estimate in the C code), and frequency
    /// from `status.freq`.
    pub fn from_ft8lib(text: &str, freq_hz: f32, snr: f32, ldpc_errors: i32) -> Self {
        let message = Ft8Message::from_text(text);
        Self {
            text: text.to_string(),
            message,
            snr_db: snr,
            confidence: if ldpc_errors == 0 { 1.0 } else { 0.8 },
            frequency_offset: freq_hz as f64,
            time_offset: 0.0,
            time_refinement: 0.0,
            timestamp: SystemTime::now(),
            error_corrections: ldpc_errors.clamp(0, 255) as u8,
            tone_symbols: None,
            ap_level: 0,
            slot_parity: None,
            captured_dial_hz: None,
            decode_time_into_window: None,
            via_cross_sequence_a7: false,
            confidence_features: None,
            acceptance: None,
        }
    }

    /// Stamp the decode-origin ordinal if not already set (hb-247).
    ///
    /// Idempotent like the `decode_time_into_window` stamp: the first
    /// aggregation site to see this message wins, so later passes can't
    /// overwrite earlier provenance. Creates a default
    /// [`ConfidenceFeatures`] (all other telemetry `None`) when the
    /// message doesn't carry one yet.
    pub fn stamp_decode_origin(&mut self, origin: u8) {
        let features = self
            .confidence_features
            .get_or_insert_with(Default::default);
        if features.decode_origin.is_none() {
            features.decode_origin = Some(origin);
        }
    }
}

impl Ft8Message {
    /// Parse an FT8 message from its text representation.
    ///
    /// Handles common formats produced by ft8_lib / WSJT-X:
    /// - `CQ [DX|NA|...] <call> <grid>`
    /// - `<to> <from> <grid>`
    /// - `<to> <from> [R] <report>`
    /// - `<to> <from> RR73|RRR|73`
    pub fn from_text(text: &str) -> Self {
        let parts: Vec<&str> = text.split_whitespace().collect();
        let mut msg = Ft8Message::default();
        msg.message_type = MessageType::Standard;

        if parts.is_empty() {
            msg.message_type = MessageType::FreeText;
            msg.text = Some(text.to_string());
            return msg;
        }

        if parts[0] == "CQ" {
            msg.standard_type = Some(StandardMessageType::Cq);
            let mut idx = 1;
            // Check for CQ modifier (DX, NA, POTA, etc.)
            if idx < parts.len()
                && !Self::text_looks_like_callsign(parts[idx])
                && !Self::text_looks_like_grid(parts[idx])
            {
                msg.special_operation = Some(parts[idx].to_string());
                idx += 1;
            }
            if idx < parts.len() {
                msg.from_callsign = Some(parts[idx].to_string());
                idx += 1;
            }
            if idx < parts.len() && Self::text_looks_like_grid(parts[idx]) {
                msg.grid_square = Some(parts[idx].to_string());
            }
            return msg;
        }

        // Two-callsign messages: <to> <from> <suffix>
        if parts.len() >= 2 {
            msg.to_callsign = Some(parts[0].to_string());
            msg.from_callsign = Some(parts[1].to_string());

            if parts.len() == 2 {
                // Bare exchange — treat as reply
                msg.standard_type = Some(StandardMessageType::Reply);
                return msg;
            }

            let rest = &parts[2..];
            match rest {
                ["RR73"] => msg.standard_type = Some(StandardMessageType::RR73),
                ["RRR"] => msg.standard_type = Some(StandardMessageType::Rrr),
                ["73"] => msg.standard_type = Some(StandardMessageType::Final73),
                ["R", grid] if Self::text_looks_like_grid(grid) => {
                    msg.standard_type = Some(StandardMessageType::ReplyWithR);
                    msg.grid_square = Some(grid.to_string());
                }
                ["R", report] if Self::text_looks_like_report(report) => {
                    msg.standard_type = Some(StandardMessageType::ReportWithR);
                    msg.signal_report = Self::text_parse_report(report);
                }
                // Standard wire form: "R"+report as ONE token (no space),
                // e.g. "R-12" -- distinct from the two-token ["R", report]
                // arm above. Missing this arm made every combined-token
                // report ack fall through to the `_` catch-all below and get
                // misclassified as a gridless Reply, dropping the report
                // (PR #344 round-1 review).
                [tok]
                    if tok.len() > 1
                        && tok.starts_with('R')
                        && Self::text_looks_like_report(&tok[1..]) =>
                {
                    msg.standard_type = Some(StandardMessageType::ReportWithR);
                    msg.signal_report = Self::text_parse_report(&tok[1..]);
                }
                [grid] if Self::text_looks_like_grid(grid) => {
                    msg.standard_type = Some(StandardMessageType::Reply);
                    msg.grid_square = Some(grid.to_string());
                }
                [report] if Self::text_looks_like_report(report) => {
                    msg.standard_type = Some(StandardMessageType::Report);
                    msg.signal_report = Self::text_parse_report(report);
                }
                _ => {
                    // Unrecognized suffix (PR #344 round-2 Codex P1): do NOT
                    // guess Reply for arbitrary text -- e.g. "K5ARH W1AW X"
                    // is two valid-looking callsigns with a junk suffix, and
                    // silently treating it as a blank-exchange Reply lets an
                    // unroutable free-text frame masquerade as a real
                    // CqResponse. None correctly signals "not one of the
                    // eight standard shapes", which ft8_message_to_qso_type
                    // routes through the real validated text parser.
                    msg.standard_type = None;
                }
            }
            return msg;
        }

        // Fallback: free text
        msg.message_type = MessageType::FreeText;
        msg.text = Some(text.to_string());
        msg
    }

    fn text_looks_like_callsign(s: &str) -> bool {
        // Text parsing retains its 10-byte limit; core owns token shape.
        s.len() <= 10 && pancetta_core::callsign::is_callsign_token(s)
    }

    fn text_looks_like_grid(s: &str) -> bool {
        // PAN-330: core Maidenhead semantics with the text parser's
        // 4-character precision (case normalized by the core validator).
        s.len() == 4 && pancetta_core::gridsquare::validate_grid(s).is_ok()
    }

    fn text_looks_like_report(s: &str) -> bool {
        if s.len() < 2 {
            return false;
        }
        let first = s.as_bytes()[0];
        (first == b'+' || first == b'-') && s[1..].chars().all(|c| c.is_ascii_digit())
    }

    fn text_parse_report(s: &str) -> Option<i8> {
        s.parse::<i8>().ok()
    }
}

impl fmt::Display for DecodedMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:6.1} {:4.1} {:4.0} {:.1} {}",
            self.time_offset, self.snr_db, self.frequency_offset, self.confidence, self.text
        )
    }
}

/// Most learned callsigns the decoder's hash table keeps, by most recent
/// decode (PAN-610). Pinned callsigns (the station callsign, active QSO
/// partners and engaged Foxes) resolve regardless of this bound. See
/// `docs/DECISIONS/2026-12-25-hashed-callsign-retention.md`.
pub const LEARNED_CALLSIGN_LIMIT: usize = 512;

/// The three callsign-hash widths FT8 carries (PAN-610).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HashWidth {
    /// 10-bit DXpedition Fox signature (n22 >> 12).
    Bits10,
    /// 12-bit i3=4 hashed callsign (n22 >> 10).
    Bits12,
    /// 22-bit hashed callsign in standard fields (n22).
    Bits22,
}

impl HashWidth {
    const ALL: [HashWidth; 3] = [HashWidth::Bits10, HashWidth::Bits12, HashWidth::Bits22];

    fn of_n22(self, n22: u32) -> u32 {
        match self {
            HashWidth::Bits10 => n22 >> 12,
            HashWidth::Bits12 => n22 >> 10,
            HashWidth::Bits22 => n22,
        }
    }
}

/// Callsign hash table for 10/12/22-bit hashed callsigns (PAN-610).
///
/// Learned callsigns are bounded to the [`LEARNED_CALLSIGN_LIMIT`] most
/// recently learned ones; the oldest is dropped when a new one would exceed
/// the bound, which frees its buckets. A bucket resolves from learned
/// callsigns only when exactly one retained callsign hashes to it: two
/// retained callsigns in one bucket stay ambiguous (`None`, rendered
/// `<...>`), so a bucket is never relabelled by whichever was learned last
/// (PAN-26 finding 1), but an ambiguity ends once one of them ages out.
///
/// Pinned callsigns win their bucket over learned ones. In the 12- and
/// 22-bit tables the station callsign ranks first and active QSO partners
/// second; in the 10-bit table (read only for Fox signatures) only engaged
/// Foxes are pinned. Two different callsigns of the same rank in one bucket
/// stay ambiguous and do not fall through to the learned callsigns.
struct HashTable {
    /// Learned (canonical) callsign -> its recency stamp.
    learned: HashMap<String, u64>,
    /// Recency stamp -> learned callsign, oldest first.
    recency: BTreeMap<u64, String>,
    /// Next recency stamp; only increases (a logical clock, no wall time).
    next_stamp: u64,
    /// Retained learned callsigns per 10-bit bucket.
    learned_10bit: HashMap<u32, Vec<String>>,
    /// Retained learned callsigns per 12-bit bucket.
    learned_12bit: HashMap<u32, Vec<String>>,
    /// Retained learned callsigns per 22-bit bucket.
    learned_22bit: HashMap<u32, Vec<String>>,
    /// Pinned station callsign (12/22-bit, rank 0).
    station: Option<String>,
    /// Pinned active QSO partners (12/22-bit, rank 1), sorted and deduplicated.
    partners: Vec<String>,
    /// Pinned engaged Foxes (10-bit only), sorted and deduplicated.
    foxes: Vec<String>,
}

impl HashTable {
    pub fn new() -> Self {
        Self {
            learned: HashMap::new(),
            recency: BTreeMap::new(),
            next_stamp: 0,
            learned_10bit: HashMap::new(),
            learned_12bit: HashMap::new(),
            learned_22bit: HashMap::new(),
            station: None,
            partners: Vec::new(),
            foxes: Vec::new(),
        }
    }

    fn buckets(&self, width: HashWidth) -> &HashMap<u32, Vec<String>> {
        match width {
            HashWidth::Bits10 => &self.learned_10bit,
            HashWidth::Bits12 => &self.learned_12bit,
            HashWidth::Bits22 => &self.learned_22bit,
        }
    }

    fn buckets_mut(&mut self, width: HashWidth) -> &mut HashMap<u32, Vec<String>> {
        match width {
            HashWidth::Bits10 => &mut self.learned_10bit,
            HashWidth::Bits12 => &mut self.learned_12bit,
            HashWidth::Bits22 => &mut self.learned_22bit,
        }
    }

    /// Learn a callsign and mark it the most recently heard (PAN-610).
    ///
    /// PAN-22 finding 2 (Codex round-1 review of PR #305): canonicalize to
    /// uppercase FIRST, before either hashing or storing, so a station
    /// configured with a lowercase callsign and later decoded in uppercase is
    /// one learned callsign, never a false self-collision.
    ///
    /// When learning a new callsign takes the table above
    /// [`LEARNED_CALLSIGN_LIMIT`], the least recently learned callsign is
    /// dropped from every bucket it occupied.
    pub fn add_callsign(&mut self, callsign: &str) {
        let callsign = callsign.to_ascii_uppercase();
        let stamp = self.next_stamp;
        self.next_stamp += 1;
        if let Some(previous) = self.learned.insert(callsign.clone(), stamp) {
            self.recency.remove(&previous);
        } else {
            let n22 = Self::calculate_n22(&callsign);
            for width in HashWidth::ALL {
                self.buckets_mut(width)
                    .entry(width.of_n22(n22))
                    .or_default()
                    .push(callsign.clone());
            }
        }
        self.recency.insert(stamp, callsign);
        while self.learned.len() > LEARNED_CALLSIGN_LIMIT {
            let Some((_, oldest)) = self.recency.pop_first() else {
                break;
            };
            self.learned.remove(&oldest);
            let n22 = Self::calculate_n22(&oldest);
            for width in HashWidth::ALL {
                let hash = width.of_n22(n22);
                let buckets = self.buckets_mut(width);
                if let Some(bucket) = buckets.get_mut(&hash) {
                    bucket.retain(|c| c != &oldest);
                    if bucket.is_empty() {
                        buckets.remove(&hash);
                    }
                }
            }
        }
    }

    /// Uppercase, trim, drop empty, sort and dedupe a pin list.
    fn canonical_pins(callsigns: &[String]) -> Vec<String> {
        let mut pins: Vec<String> = callsigns
            .iter()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect();
        pins.sort();
        pins.dedup();
        pins
    }

    /// Pin the station callsign (12/22-bit rank 0), replacing any earlier
    /// one, and learn it. An empty or whitespace callsign clears the pin.
    pub fn set_station_callsign(&mut self, callsign: &str) {
        let callsign = callsign.trim().to_ascii_uppercase();
        if callsign.is_empty() {
            self.station = None;
            return;
        }
        self.add_callsign(&callsign);
        self.station = Some(callsign);
    }

    /// Replace the pinned active QSO partners (12/22-bit rank 1) and learn each.
    pub fn set_partners(&mut self, partners: &[String]) {
        let partners = Self::canonical_pins(partners);
        for partner in &partners {
            self.add_callsign(partner);
        }
        self.partners = partners;
    }

    /// Replace the pinned engaged Foxes (10-bit only) and learn each.
    pub fn set_foxes(&mut self, foxes: &[String]) {
        let foxes = Self::canonical_pins(foxes);
        for fox in &foxes {
            self.add_callsign(fox);
        }
        self.foxes = foxes;
    }

    /// The pinned callsign of one rank at `hash`: `Ok(Some)` when exactly one
    /// pin matches, `Err(())` when two or more do (ambiguous, stop), and
    /// `Ok(None)` when none does (fall through to the next rank).
    fn resolve_pins<'a>(
        pins: impl Iterator<Item = &'a String>,
        width: HashWidth,
        hash: u32,
    ) -> Result<Option<String>, ()> {
        let mut found: Option<&String> = None;
        for pin in pins {
            if width.of_n22(Self::calculate_n22(pin)) != hash {
                continue;
            }
            match found {
                Some(existing) if existing != pin => return Err(()),
                _ => found = Some(pin),
            }
        }
        Ok(found.cloned())
    }

    /// Resolve `hash` in one table width: pins by rank, then the learned
    /// bucket only when it holds exactly one retained callsign.
    fn resolve(&self, width: HashWidth, hash: u32) -> Option<String> {
        let ranks: [&[String]; 2] = match width {
            HashWidth::Bits10 => [self.foxes.as_slice(), &[]],
            HashWidth::Bits12 | HashWidth::Bits22 => {
                [self.station.as_slice(), self.partners.as_slice()]
            }
        };
        for pins in ranks {
            match Self::resolve_pins(pins.iter(), width, hash) {
                Ok(Some(call)) => return Some(call),
                Ok(None) => {}
                Err(()) => return None,
            }
        }
        match self.buckets(width).get(&hash).map(Vec::as_slice) {
            Some([only]) => Some(only.clone()),
            _ => None,
        }
    }

    /// Lookup 10-bit hash
    pub fn lookup_10bit_hash(&self, hash: u32) -> Option<String> {
        self.resolve(HashWidth::Bits10, hash)
    }

    /// Lookup 12-bit hash
    pub fn lookup_12bit_hash(&self, hash: u32) -> Option<String> {
        self.resolve(HashWidth::Bits12, hash)
    }

    /// Lookup 22-bit hash
    pub fn lookup_22bit_hash(&self, hash: u32) -> Option<String> {
        self.resolve(HashWidth::Bits22, hash)
    }

    /// The retained learned callsigns, oldest first, at most
    /// [`LEARNED_CALLSIGN_LIMIT`] (PAN-610).
    ///
    /// Replaying this list in order through [`Self::add_callsign`] on a fresh
    /// table reproduces the same learned set, the same recency order and the
    /// same learned-bucket resolution, including which buckets are ambiguous
    /// (PAN-22 finding 3, PAN-27 finding 2). Pins are not part of the export;
    /// their sources re-supply them on the new table.
    pub fn learned_callsigns(&self) -> Vec<String> {
        self.recency.values().cloned().collect()
    }

    /// Calculate the 22-bit hash for a callsign, matching ft8_lib's `save_callsign()`.
    ///
    /// Algorithm: encode callsign as base-38 in 11-char field (space-padded),
    /// then n22 = (47055833459 * n58) >> (64-22) & 0x3FFFFF.
    fn calculate_n22(callsign: &str) -> u32 {
        // FT8_CHAR_TABLE_ALPHANUM_SPACE_SLASH: " 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/"
        const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";

        let upper = callsign.to_ascii_uppercase();
        let bytes = upper.as_bytes();
        let mut n58: u64 = 0;
        let mut count = 0;
        for &b in bytes.iter().take(11) {
            let j = CHARSET.iter().position(|&c| c == b).unwrap_or(0);
            n58 = n58 * 38 + j as u64;
            count += 1;
        }
        // Pad with spaces (index 0) to 11 characters
        while count < 11 {
            n58 *= 38;
            count += 1;
        }

        let n22 = ((47055833459u64.wrapping_mul(n58)) >> (64 - 22)) & 0x3FFFFF;
        n22 as u32
    }

    /// 22-bit hash
    fn calculate_hash_22bit(&self, callsign: &str) -> u32 {
        Self::calculate_n22(callsign)
    }

    /// 12-bit hash = n22 >> 10
    fn calculate_hash_12bit(&self, callsign: &str) -> u32 {
        Self::calculate_n22(callsign) >> 10
    }

    /// 10-bit hash = n22 >> 12
    fn calculate_hash_10bit(&self, callsign: &str) -> u32 {
        Self::calculate_n22(callsign) >> 12
    }
}

impl Default for HashTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Character set for the i3=4 nonstandard-callsign 58-bit "exact" field and
/// the underlying hash (mirrors `HashTable::calculate_n22`'s local table).
/// " 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/" (38 chars). Exposed so
/// `encoder.rs` can pack the TX-side counterpart of [`MessageParser::unpack58`]
/// / [`HashTable::calculate_hash_12bit`] without duplicating the charset.
pub(crate) const HASH_CALL_CHARSET: &[u8; 38] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";

/// Pack a callsign into the 58-bit base-38 "exact" field used by i3=4
/// nonstandard-callsign messages — the encode-side mirror of
/// [`MessageParser::unpack58`]. Returns `None` if the callsign is too long
/// (>11 chars) or contains a character outside [`HASH_CALL_CHARSET`]; such a
/// callsign cannot occupy this field (it can still go in the 12-bit hash
/// field via [`hash12`], which accepts any string).
pub(crate) fn pack58(callsign: &str) -> Option<u64> {
    let upper = callsign.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    if bytes.len() > 11 {
        return None;
    }
    let mut n58: u64 = 0;
    for &b in bytes {
        let j = HASH_CALL_CHARSET.iter().position(|&c| c == b)?;
        n58 = n58 * 38 + j as u64;
    }
    Some(n58)
}

/// Compute the 12-bit hash of a callsign for the i3=4 "hashed" field —
/// the encode-side mirror of `HashTable::calculate_hash_12bit`. Unlike
/// [`pack58`] this never fails: any string hashes, the same way real FT8
/// traffic can hash a callsign the receiver's table has never seen (the
/// receiver just can't reverse it back to text — it renders `<...>`).
pub(crate) fn hash12(callsign: &str) -> u32 {
    HashTable::calculate_n22(callsign) >> 10
}

/// Full 22-bit callsign hash for a directed standard frame.
pub(crate) fn hash22(callsign: &str) -> u32 {
    HashTable::calculate_n22(callsign)
}

/// Compute the 10-bit hash of a callsign (WSJT-X `ihashcall(c, 10)`), the
/// Fox signature carried in DXpedition (i3=0 n3=1) frames — the encode-side
/// mirror of `HashTable::calculate_hash_10bit` (PAN-259).
pub(crate) fn hash10(callsign: &str) -> u32 {
    HashTable::calculate_n22(callsign) >> 12
}

/// FT8 message parser
pub struct MessageParser {
    /// Hash table for worked stations (10/12/22-bit hashes)
    hash_table: HashTable,
    active_hound: bool,
}

impl MessageParser {
    /// Create a new message parser
    pub fn new() -> Self {
        Self {
            hash_table: HashTable::new(),
            active_hound: false,
        }
    }

    /// Replace the per-window Hound policy and the pinned engaged Foxes
    /// (PAN-610). Each Fox is also learned. An engaged Fox wins its 10-bit
    /// bucket over learned callsigns; two engaged Foxes sharing a 10-bit hash
    /// stay ambiguous. The call replaces the previous Fox set, so a Fox no
    /// longer engaged is unpinned (its learned entry ages out normally).
    pub fn set_hound_foxes(&mut self, foxes: &[String]) {
        self.active_hound = !foxes.is_empty();
        self.hash_table.set_foxes(foxes);
    }

    /// Pin the station's own callsign so it wins its 12- and 22-bit buckets
    /// over any learned callsign (PAN-610), and learn it. Replaces the
    /// previous station pin; an empty callsign clears it.
    pub fn set_station_callsign(&mut self, callsign: &str) {
        self.hash_table.set_station_callsign(callsign);
    }

    /// Replace the pinned active QSO partners (PAN-610). A partner wins its
    /// 12- and 22-bit buckets over learned callsigns, ranks below the station
    /// callsign, and two partners sharing a bucket stay ambiguous. Each
    /// partner is also learned.
    pub fn set_active_partners(&mut self, partners: &[String]) {
        self.hash_table.set_partners(partners);
    }

    /// Shared acceptance policy for every native decoder path.
    /// An unresolved Fox may be displayed, but downstream identity checks
    /// must not turn it into a QSO action.
    pub fn is_plausible(&self, message: &Ft8Message) -> bool {
        if message.message_type != MessageType::DXpedition {
            return message.is_plausible();
        }
        self.active_hound
            && message.dxpedition.as_ref().is_some_and(|c| {
                Ft8Message::looks_like_callsign(&c.rr73_to)
                    && Ft8Message::looks_like_callsign(&c.report_to)
                    && c.fox_hash10 < 1024
                    && (-30..=32).contains(&c.report_db)
                    && c.report_db % 2 == 0
            })
    }

    /// Learn a callsign into the hash table and mark it the most recently
    /// heard. Above [`LEARNED_CALLSIGN_LIMIT`] the least recently learned
    /// callsign is dropped (PAN-610).
    pub fn add_callsign(&mut self, callsign: &str) {
        self.hash_table.add_callsign(callsign);
    }

    /// The retained learned callsigns, oldest first, at most
    /// [`LEARNED_CALLSIGN_LIMIT`]. Replaying them in order through
    /// [`Self::add_callsign`] reproduces the learned state; pins are not
    /// included (PAN-27 finding 2, PAN-610).
    pub fn learned_callsigns(&self) -> Vec<String> {
        self.hash_table.learned_callsigns()
    }

    /// Parse 77-bit payload into FT8 message
    ///
    /// FT8 payload layout:
    /// - i3 field (message type) is in the LAST 3 bits (74-76)
    /// - For i3=0: n3 sub-type is in bits 71-73
    /// - For i3=1,2: standard message layout
    pub fn parse_payload(&self, payload: &BitSlice) -> Ft8Result<Ft8Message> {
        if payload.len() != PAYLOAD_BITS {
            return Err(Ft8Error::MessageDecodingError(format!(
                "Invalid payload length: {} bits",
                payload.len()
            )));
        }

        let mut message = Ft8Message::default();
        message.payload_bits = payload.to_bitvec();

        // Read i3 from the LAST 3 bits (74-76)
        let i3 = bits_to_u32(&payload[74..77]);

        match i3 {
            0 => {
                // i3=0: sub-type determined by n3 field (bits 71-73)
                let n3 = bits_to_u32(&payload[71..74]);
                match n3 {
                    0 => {
                        // Free text: 71 bits encode 13 chars in base-42
                        message.message_type = MessageType::FreeText;
                        self.parse_freetext_type0(&payload[0..71], &mut message)?;
                    }
                    5 => {
                        // Telemetry: 71 bits → 18 hex digits
                        message.message_type = MessageType::Telemetry;
                        self.parse_telemetry_type0(&payload[0..71], &mut message)?;
                    }
                    1 => {
                        // DXpedition (Fox/Hound): c28 + c28 + h10 + r5 (WSJT-X pack77_01)
                        message.message_type = MessageType::DXpedition;
                        self.parse_dxpedition_type0(&payload[0..71], &mut message)?;
                    }
                    2 => {
                        // EU VHF Contest: call1(28) + call2(28) + R(1) + grid6/rpt(15)
                        message.message_type = MessageType::Contest;
                        self.parse_eu_vhf_type0(&payload[0..71], &mut message)?;
                    }
                    3 | 4 => {
                        // ARRL Field Day: call1(28) + R(1) + call2(28) + class(4) + section(7)
                        message.message_type = MessageType::FieldDay;
                        self.parse_field_day_type0(&payload[0..71], n3, &mut message)?;
                    }
                    _ => {
                        message.message_type = MessageType::Unknown;
                    }
                }
            }
            1 | 2 => {
                // Standard message: n29a(29) + n29b(29) + ir(1) + igrid4(15) + i3(3)
                message.message_type = MessageType::Standard;
                self.parse_type1_standard(payload, &mut message)?;
            }
            3 => {
                // ARRL RTTY Roundup: TU(1) + n29a(29) + n29b(29) + R(1) + nexch(3) + nrpt(13) + i3(3)
                message.message_type = MessageType::RTTYRoundup;
                self.parse_rtty_roundup(payload, &mut message)?;
            }
            4 => {
                // Nonstandard callsign: n12(12) + n58(58) + iflip(1) + nrpt(2) + icq(1) + i3(3)
                message.message_type = MessageType::NonStdCall;
                self.parse_nonstd_call(payload, &mut message)?;
            }
            _ => {
                message.message_type = MessageType::Unknown;
            }
        }

        Ok(message)
    }

    /// Parse i3=1/2 standard message from 77-bit payload.
    ///
    /// Bit layout: n29a(29) + n29b(29) + ir(1) + igrid4(15) + i3(3) = 77 bits
    fn parse_type1_standard(&self, payload: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        // Extract fields from bit positions
        let n29a = bits_to_u32(&payload[0..29]);
        let n29b = bits_to_u32(&payload[29..58]);
        let ir = payload[58] as u8;
        let igrid4 = bits_to_u32(&payload[59..74]) as u16;

        // Split callsign + suffix flag
        let n28a = n29a >> 1;
        let ipa = (n29a & 1) as u8;
        let n28b = n29b >> 1;
        let ipb = (n29b & 1) as u8;
        message.uses_hash_calls = (2_063_592..2_063_592 + 4_194_304).contains(&n28a)
            || (2_063_592..2_063_592 + 4_194_304).contains(&n28b);

        // Decode callsigns, appending /P suffix when ip=1
        let call_a = self.unpack28_standard(n28a);
        let call_b = self.unpack28_standard(n28b);

        // Helper to apply suffix: ip=1 means /R or /P — indistinguishable
        // in protocol bits. Batch 35 (hb-219): default to /P. jt9's
        // convention is /P; pancetta previously hardcoded /R, mismatching
        // jt9 on 16 hard-200 /P truths (Diagnostic B). Real /R contest
        // rovers are rare in the autonomous-personal-station profile;
        // /P portable ops are common. Render as /P so the displayed text
        // matches jt9's truth format and so the noise-emergent ip=1 FPs
        // get caught by the callsign-continuity filter (the Batch 30 /R
        // pattern reject becomes a no-op for these decodes but remains in
        // place as defense-in-depth against any actual /R emissions).
        let apply_suffix = |call: Option<String>, ip: u8| -> Option<String> {
            match (call, ip) {
                (Some(c), 1)
                    if !c.starts_with("CQ") && !c.starts_with("DE") && !c.starts_with("QRZ") =>
                {
                    Some(format!("{}/P", c))
                }
                (c, _) => c,
            }
        };

        // Decode grid/report/token
        let (grid, mut report, token) = Self::unpackgrid(igrid4, ir);
        // pack77_1 folds reports -50..-31 into the otherwise unused
        // +51..+70 range. Keep the legacy two-exact-call interpretation.
        if message.uses_hash_calls {
            if let Some(value) = report.as_mut() {
                if *value > 50 && *value <= 70 {
                    *value -= 101;
                }
            }
        }

        // Determine message subtype and populate fields
        let is_cq = matches!(&call_a, CallsignField::Cq(..));

        // Pre-compute callsign strings with suffixes applied
        let call_a_str = apply_suffix(call_a.to_callsign(), ipa);
        let call_b_str = apply_suffix(call_b.to_callsign(), ipb);

        // RR73 collision (hb-217, Batch 34): the Maidenhead grid at
        // igrid4=32373 unpacks to the visual string "RR73" — colliding
        // with the QSO-completion TOKEN at igrid4=32403. Real FT8 traffic
        // uses igrid4=32373 to encode RR73 (Batch 33 audit: 99.6% of jt9-
        // truth RR73 messages on hard-200 land at this igrid4). The
        // previous code filtered the "RR73"-shaped grid out and never
        // promoted it to a token, producing blank-exchange Reply decodes
        // missing the trailing "RR73". Treat both igrid4=32373 and
        // igrid4=32403 as the RR73 token.
        let (filtered_grid, rr73_from_grid) = match grid.as_ref() {
            Some(g) if g.as_str() == "RR73" => (None, true),
            _ => (grid.clone(), false),
        };
        // Promote: if the grid was RR73-shaped, synthesize the token so
        // the downstream branch picks it up correctly.
        let token = if rr73_from_grid && token.is_none() {
            Some("RR73".to_string())
        } else {
            token
        };

        if is_cq {
            message.standard_type = Some(StandardMessageType::Cq);
            if let CallsignField::Cq(Some(m)) = &call_a {
                message.special_operation = Some(m.clone());
            }
            message.from_callsign = call_b_str;
            message.grid_square = filtered_grid;
        } else if let Some(tok) = token {
            // Special tokens: RRR, RR73, 73
            match tok.as_str() {
                "RRR" => message.standard_type = Some(StandardMessageType::Rrr),
                "RR73" => message.standard_type = Some(StandardMessageType::RR73),
                "73" => message.standard_type = Some(StandardMessageType::Final73),
                _ => message.standard_type = Some(StandardMessageType::Reply),
            }
            message.to_callsign = call_a_str;
            message.from_callsign = call_b_str;
        } else if let Some(rpt) = report {
            message.signal_report = Some(rpt);
            if ir != 0 {
                message.standard_type = Some(StandardMessageType::ReportWithR);
            } else {
                message.standard_type = Some(StandardMessageType::Report);
            }
            message.to_callsign = call_a_str;
            message.from_callsign = call_b_str;
        } else if grid.is_some() {
            // Non-CQ with grid — reply carrying a grid locator
            if ir != 0 {
                message.standard_type = Some(StandardMessageType::ReplyWithR);
            } else {
                message.standard_type = Some(StandardMessageType::Reply);
            }
            message.to_callsign = call_a_str;
            message.from_callsign = call_b_str;
            message.grid_square = filtered_grid;
        } else {
            // No grid, no report, no token — blank exchange
            message.standard_type = Some(StandardMessageType::Reply);
            message.to_callsign = call_a_str;
            message.from_callsign = call_b_str;
        }

        Ok(())
    }

    /// Parse free text from i3=0, n3=0 payload (first 71 bits).
    ///
    /// Encoding: 71 bits (left-shifted big-endian) → base-42 → 13 characters.
    /// Reverse of encoder's `encode_free_text()`.
    fn parse_freetext_type0(&self, bits71: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        const FREETEXT_CHARS: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?";

        // Convert 71 bits to a big integer (stored as bytes)
        // The encoder left-shifts by 1 bit, so we right-shift to recover b71
        let mut b71 = [0u8; 9];
        for i in 0..71 {
            if bits71[i] {
                b71[i / 8] |= 0x80u8 >> (i % 8);
            }
        }

        // Right-shift b71 by 1 bit (reverse of encoder's left-shift)
        let mut carry: u8 = 0;
        for byte in b71.iter_mut() {
            let new_carry = *byte & 1;
            *byte = (*byte >> 1) | (carry << 7);
            carry = new_carry;
        }

        // Decode base-42: divide by 42 repeatedly to extract 13 characters
        let mut chars = [b' '; 13];
        for i in (0..13).rev() {
            // Divide b71 by 42, remainder is the character index
            let mut rem = 0u16;
            for byte in b71.iter_mut() {
                rem = (rem << 8) | (*byte as u16);
                *byte = (rem / 42) as u8;
                rem %= 42;
            }
            let idx = rem as usize;
            if idx < FREETEXT_CHARS.len() {
                chars[i] = FREETEXT_CHARS[idx];
            }
        }

        let text = String::from_utf8_lossy(&chars).trim_end().to_string();
        if !text.is_empty() {
            message.text = Some(text);
        }

        Ok(())
    }

    /// Parse i3=0, n3=5 telemetry payload (first 71 bits → 18 hex digits).
    ///
    /// Same bit layout as free text (right-shift by 1 to get b71),
    /// but interpreted as raw bytes → hex string instead of base-42.
    fn parse_telemetry_type0(&self, bits71: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        // Convert 71 bits to bytes, then right-shift by 1 (same as free text)
        let mut b71 = [0u8; 9];
        for i in 0..71 {
            if bits71[i] {
                b71[i / 8] |= 0x80u8 >> (i % 8);
            }
        }

        // Right-shift by 1 bit
        let mut carry: u8 = 0;
        for byte in b71.iter_mut() {
            let new_carry = *byte & 1;
            *byte = (*byte >> 1) | (carry << 7);
            carry = new_carry;
        }

        // Convert to 18 hex digits (72 bits, but we only have 71 usable)
        let mut hex = String::with_capacity(18);
        for i in 0..9 {
            hex.push_str(&format!("{:02X}", b71[i]));
        }

        message.text = Some(hex);
        Ok(())
    }

    /// Parse i3=4 nonstandard callsign message.
    ///
    /// Bit layout: n12(12) + n58(58) + iflip(1) + nrpt(2) + icq(1) + i3(3) = 77 bits
    ///
    /// One callsign is encoded as 58-bit base-38 (up to 11 chars), the other as a
    /// 12-bit hash. The `iflip` bit determines which is which.
    fn parse_nonstd_call(&self, payload: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        let n12 = bits_to_u32(&payload[0..12]) as u16;
        let n58 = bits_to_u64(&payload[12..70]);
        let iflip = payload[70] as u8;
        let nrpt = bits_to_u32(&payload[71..73]) as u8;
        let icq = payload[73] as u8;

        // Decode the 58-bit callsign (base-38, 11 chars, space-padded)
        let call_decoded = Self::unpack58(n58);

        // Look up the 12-bit hashed callsign
        let call_hashed = self
            .hash_table
            .lookup_12bit_hash(n12 as u32)
            .map(|c| format!("<{}>", c))
            .unwrap_or_else(|| "<...>".to_string());

        // iflip determines which call is which
        let (call_1, call_2) = if iflip != 0 {
            (call_decoded.clone(), call_hashed)
        } else {
            (call_hashed, call_decoded.clone())
        };

        if icq != 0 {
            // CQ message with nonstandard callsign
            message.to_callsign = Some("CQ".to_string());
            message.from_callsign = Some(call_decoded);
        } else {
            message.to_callsign = Some(call_1);
            message.from_callsign = Some(call_2);

            // Decode report token
            match nrpt {
                1 => {
                    message.contest_exchange = Some("RRR".to_string());
                }
                2 => {
                    message.contest_exchange = Some("RR73".to_string());
                }
                3 => {
                    message.contest_exchange = Some("73".to_string());
                }
                _ => {}
            }
        }

        // Save decoded callsign to hash table for future lookups
        // (hash_table is immutable here, but the decoder accumulates hashes
        // across decode cycles via add_callsign)

        Ok(())
    }

    /// Decode a 58-bit base-38 encoded callsign (up to 11 characters).
    ///
    /// Character set: " 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/" (38 chars)
    fn unpack58(mut n58: u64) -> String {
        const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";

        let mut c11 = [b' '; 11];
        for i in (0..11).rev() {
            c11[i] = CHARSET[(n58 % 38) as usize];
            n58 /= 38;
        }

        String::from_utf8_lossy(&c11).trim().to_string()
    }

    /// Parse i3=3 ARRL RTTY Roundup message.
    ///
    /// Bit layout: TU(1) + n28a(28) + ipa(1) + n28b(28) + ipb(1) + R(1) + nexch(3) + nrpt(13) + i3(3) = 77 bits
    ///
    /// Note: ft8_lib doesn't decode this type, but WSJT-X does. We implement basic decoding.
    fn parse_rtty_roundup(&self, payload: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        let tu = payload[0] as u8;
        let n28a = bits_to_u32(&payload[1..29]);
        let _ipa = payload[29] as u8;
        let n28b = bits_to_u32(&payload[30..58]);
        let _ipb = payload[58] as u8;
        let r_flag = payload[59] as u8;
        let _nexch = bits_to_u32(&payload[60..63]) as u8;
        let nrpt = bits_to_u32(&payload[63..74]) as u16;

        let call_a = self.unpack28(n28a);
        let call_b = self.unpack28(n28b);

        if tu != 0 {
            message.special_operation = Some("TU".to_string());
        }

        message.to_callsign = call_a.to_callsign();
        message.from_callsign = call_b.to_callsign();

        // nrpt encodes RST (3 digits) and state/province (13-bit combined)
        // For now, just show the raw exchange value
        let rst = 519 + (nrpt & 0x1FFF) / 84; // approximate RST
        let state_idx = (nrpt & 0x1FFF) % 84;

        let mut exchange = String::new();
        if r_flag != 0 {
            exchange.push_str("R ");
        }
        exchange.push_str(&format!("{} {}", rst, state_idx));

        message.contest_exchange = Some(exchange);

        Ok(())
    }

    /// Unpack a 28-bit callsign field value into a CallsignField.
    ///
    /// Matches the encoder's `pack28()` encoding:
    /// - 0: DE, 1: QRZ, 2: CQ (no modifier)
    /// - 3..NTOKENS: CQ with modifier
    /// - NTOKENS..NTOKENS+MAX22: hash-based callsign
    /// - NTOKENS+MAX22 and above: standard callsign (mixed-radix)
    fn unpack28(&self, n28: u32) -> CallsignField {
        const NTOKENS: u32 = 2_063_592;
        const MAX22: u32 = 4_194_304;

        match n28 {
            0 => CallsignField::Token("DE".to_string()),
            1 => CallsignField::Token("QRZ".to_string()),
            2 => CallsignField::Cq(None),
            3..=2_063_591 => {
                // CQ modifier: 3..NTOKENS
                let mod_val = n28 - 3;
                if mod_val < 1000 {
                    // CQ nnn (frequency)
                    CallsignField::Cq(Some(format!("{:03}", mod_val)))
                } else {
                    // CQ ABCD (directed CQ) — decode base-27 with digits 1..26
                    // Reverse of: m = 27 * m + ((ch - 'A') + 1)
                    let mut v = mod_val - 1000;
                    let mut chars = Vec::new();
                    while v > 0 {
                        let r = (v % 27) as u8;
                        if r == 0 {
                            break;
                        }
                        chars.push(b'A' + r - 1);
                        v /= 27;
                    }
                    chars.reverse();
                    let s = String::from_utf8_lossy(&chars).trim().to_string();
                    CallsignField::Cq(if s.is_empty() { None } else { Some(s) })
                }
            }
            _ if n28 < NTOKENS + MAX22 => {
                // Hash-based callsign — can't decode without lookup table
                CallsignField::Hash(n28 - NTOKENS)
            }
            _ => {
                // Standard callsign via mixed-radix decoding
                let basecall_val = n28 - NTOKENS - MAX22;
                match Self::unpack_basecall(basecall_val) {
                    Some(call) => CallsignField::Callsign(call),
                    None => CallsignField::Hash(n28), // fallback
                }
            }
        }
    }

    /// Resolve hash22 only for standard type 1/2 fields. Other message
    /// formats sharing unpack28 retain their existing interpretation.
    fn unpack28_standard(&self, n28: u32) -> CallsignField {
        const NTOKENS: u32 = 2_063_592;
        const MAX22: u32 = 4_194_304;
        if (NTOKENS..NTOKENS + MAX22).contains(&n28) {
            if let Some(call) = self.hash_table.lookup_22bit_hash(n28 - NTOKENS) {
                return CallsignField::Callsign(format!("<{call}>"));
            }
        }
        self.unpack28(n28)
    }

    /// Decode a standard callsign from its mixed-radix value.
    ///
    /// Reverse of encoder's `pack_basecall()`:
    /// Radix order: 37 × 36 × 10 × 27 × 27 × 27
    fn unpack_basecall(mut n: u32) -> Option<String> {
        const C0: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"; // 37
        const C1: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"; // 36
        const C2: &[u8] = b"0123456789"; // 10
        const C3: &[u8] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ"; // 27

        let i5 = (n % 27) as usize;
        n /= 27;
        let i4 = (n % 27) as usize;
        n /= 27;
        let i3 = (n % 27) as usize;
        n /= 27;
        let i2 = (n % 10) as usize;
        n /= 10;
        let i1 = (n % 36) as usize;
        n /= 36;
        let i0 = n as usize;

        if i0 >= C0.len()
            || i1 >= C1.len()
            || i2 >= C2.len()
            || i3 >= C3.len()
            || i4 >= C3.len()
            || i5 >= C3.len()
        {
            return None;
        }

        let mut call = String::with_capacity(6);
        call.push(C0[i0] as char);
        call.push(C1[i1] as char);
        call.push(C2[i2] as char);
        call.push(C3[i3] as char);
        call.push(C3[i4] as char);
        call.push(C3[i5] as char);

        let call = call.trim().to_string();
        if call.is_empty() {
            None
        } else {
            Some(call)
        }
    }

    /// Decode the 15-bit grid/report/token field.
    ///
    /// Reverse of encoder's `packgrid()`.
    /// Returns (grid, report, token).
    fn unpackgrid(igrid4: u16, ir: u8) -> (Option<String>, Option<i8>, Option<String>) {
        use crate::encoder::MAXGRID4;

        if igrid4 < MAXGRID4 {
            // Grid square: mixed-radix 18 × 18 × 10 × 10
            let mut g = igrid4;
            let d3 = (g % 10) as u8;
            g /= 10;
            let d2 = (g % 10) as u8;
            g /= 10;
            let d1 = (g % 18) as u8;
            g /= 18;
            let d0 = g as u8;

            if d0 < 18 && d1 < 18 && d2 < 10 && d3 < 10 {
                let grid = format!(
                    "{}{}{}{}",
                    (b'A' + d0) as char,
                    (b'A' + d1) as char,
                    (b'0' + d2) as char,
                    (b'0' + d3) as char,
                );
                return (Some(grid), None, None);
            }
        }

        match igrid4 {
            x if x == MAXGRID4 + 1 => (None, None, None), // empty
            x if x == MAXGRID4 + 2 => (None, None, Some("RRR".to_string())),
            x if x == MAXGRID4 + 3 => (None, None, Some("RR73".to_string())),
            x if x == MAXGRID4 + 4 => (None, None, Some("73".to_string())),
            _ => {
                // Signal report: igrid4 = MAXGRID4 + 35 + dd
                let report_val = (igrid4 as i16) - (MAXGRID4 as i16) - 35;
                let report = report_val as i8;
                // ir bit is handled by the caller to set Report vs ReportWithR
                let _ = ir;
                (None, Some(report), None)
            }
        }
    }

    // =========================================================================
    // i3=0 sub-type parsers (n3 field determines format)
    // =========================================================================

    /// Parse i3=0 n3=1: DXpedition (Fox/Hound) mode (PAN-259).
    ///
    /// WSJT-X layout (`packjt77.f90` `pack77_01`, 71 bits excluding n3/i3):
    ///   c28 (Hound that gets RR73) + c28 (Hound that gets the report)
    ///   + h10 (the Fox's 10-bit call hash) + r5 (report = 2*r5 - 30 dB)
    ///
    /// Example text: `K1ABC RR73; W9XYZ <KH1/KH7Z> -08`. The physical sender
    /// is the Fox, set only when `h10` resolves unambiguously in the hash
    /// table; an unknown or collided hash renders `<...>` and leaves
    /// `from_callsign` empty. The second Hound is never the sender. Both
    /// Hound fields must be standard callsigns (WSJT-X refuses tokens such as
    /// CQ/DE/QRZ there); anything else is a decode error, so a malformed frame
    /// yields no message at all.
    fn parse_dxpedition_type0(&self, bits: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        let n28a = bits_to_u32(&bits[0..28]);
        let n28b = bits_to_u32(&bits[28..56]);
        let h10 = bits_to_u32(&bits[56..66]);
        let r5 = bits_to_u32(&bits[66..71]) as u8;

        let hound = |n28: u32, which: &str| -> Ft8Result<String> {
            match self.unpack28(n28) {
                CallsignField::Callsign(call) => Ok(call),
                other => Err(Ft8Error::MessageDecodingError(format!(
                    "DXpedition {which} Hound is not a standard callsign: {other:?}"
                ))),
            }
        };
        let rr73_to = hound(n28a, "RR73")?;
        let report_to = hound(n28b, "report")?;

        let contacts = DxpeditionContacts {
            rr73_to,
            report_to,
            fox_hash10: h10 as u16,
            fox_call: self.hash_table.lookup_10bit_hash(h10),
            report_db: dxpedition_r5_to_report(r5),
        };

        message.from_callsign = contacts.fox_call.clone();
        message.to_callsign = None;
        message.signal_report = Some(contacts.report_db);
        message.uses_hash_calls = true;
        message.text = Some(contacts.text());
        message.dxpedition = Some(contacts);

        Ok(())
    }

    /// Parse i3=0 n3=2: EU VHF Contest
    ///
    /// Bit layout (71 bits):
    ///   call1(28) + call2(28) + R(1) + rpt_or_loc(14)
    ///
    /// rpt_or_loc encodes either:
    ///   - A 4-character grid (JO65) for initial exchange
    ///   - An R+report for signal report exchange
    ///   - RRR/RR73/73 tokens
    fn parse_eu_vhf_type0(&self, bits: &BitSlice, message: &mut Ft8Message) -> Ft8Result<()> {
        let n28a = bits_to_u32(&bits[0..28]);
        let n28b = bits_to_u32(&bits[28..56]);
        let ir = bits[56];
        let irpt = bits_to_u32(&bits[57..71]);

        let call_a = self.unpack28(n28a);
        let call_b = self.unpack28(n28b);

        message.to_callsign = call_a.to_callsign();
        message.from_callsign = call_b.to_callsign();

        let r_prefix = if ir { "R " } else { "" };

        // EU VHF uses 14-bit field for grid or report
        // Grid squares: 4-char Maidenhead (e.g., JO65) encoded as (lon*180+lat) base-18*18
        if irpt < 16200 {
            // 4-character grid: AA00 through RR99 = 18*18*10*10 = 32400 combos
            // But EU VHF uses a compressed 14-bit encoding (max 16384)
            let lon = irpt / 900; // 0-17 → A-R
            let remainder = irpt % 900;
            let lat = remainder / 50; // 0-17 → A-R
            let lon_digit = (remainder % 50) / 5; // 0-9
            let lat_digit = remainder % 5; // Only 0-4 precision

            let grid = format!(
                "{}{}{}{}",
                (b'A' + lon as u8) as char,
                (b'A' + lat as u8) as char,
                lon_digit,
                lat_digit * 2 // Approximate
            );
            message.grid_square = Some(grid.clone());
            message.text = Some(format!(
                "{} {} {}{}",
                message.to_callsign.as_deref().unwrap_or("?"),
                message.from_callsign.as_deref().unwrap_or("?"),
                r_prefix,
                grid
            ));
        } else {
            // Signal report or tokens
            let rpt_val = irpt - 16200;
            if rpt_val == 1 {
                message.text = Some(format!(
                    "{} {} {}RRR",
                    message.to_callsign.as_deref().unwrap_or("?"),
                    message.from_callsign.as_deref().unwrap_or("?"),
                    r_prefix
                ));
            } else if rpt_val == 2 {
                message.text = Some(format!(
                    "{} {} {}RR73",
                    message.to_callsign.as_deref().unwrap_or("?"),
                    message.from_callsign.as_deref().unwrap_or("?"),
                    r_prefix
                ));
            } else if rpt_val == 3 {
                message.text = Some(format!(
                    "{} {} {}73",
                    message.to_callsign.as_deref().unwrap_or("?"),
                    message.from_callsign.as_deref().unwrap_or("?"),
                    r_prefix
                ));
            } else {
                // Signal report: rpt_val maps to dB value
                let report = rpt_val as i32 - 35;
                message.signal_report = Some(report as i8);
                message.text = Some(format!(
                    "{} {} {}{:+03}",
                    message.to_callsign.as_deref().unwrap_or("?"),
                    message.from_callsign.as_deref().unwrap_or("?"),
                    r_prefix,
                    report
                ));
            }
        }

        Ok(())
    }

    /// Parse i3=0 n3=3,4: ARRL Field Day
    ///
    /// Bit layout (71 bits):
    ///   n3=3: call1(28) + call2(28) + R(1) + n_class(4) + n_section(7) + pad(3)
    ///   n3=4: Same as n3=3, used for alternate exchange ordering
    ///
    /// Class: 1A through 33F (4 bits for count 1-32, encoded as 0-15 then letter)
    /// Section: ARRL/RAC section code (7 bits = 0-83)
    fn parse_field_day_type0(
        &self,
        bits: &BitSlice,
        _n3: u32,
        message: &mut Ft8Message,
    ) -> Ft8Result<()> {
        let n28a = bits_to_u32(&bits[0..28]);
        let n28b = bits_to_u32(&bits[28..56]);
        let ir = bits[56];
        let n_class_section = bits_to_u32(&bits[57..71]);

        let call_a = self.unpack28(n28a);
        let call_b = self.unpack28(n28b);

        message.to_callsign = call_a.to_callsign();
        message.from_callsign = call_b.to_callsign();

        // Decode Field Day exchange
        // n_class_section packs: n_transmitters(5) * n_class_letter(6) + n_section(7)
        // Actually per WSJT-X: the 14-bit field = n_class_section
        // Where class = floor(n_class_section / NSEC), section = n_class_section % NSEC
        // NSEC = 84 (number of ARRL/RAC sections)
        const NSEC: u32 = 84;
        let class_code = n_class_section / NSEC;
        let section_code = n_class_section % NSEC;

        // Class: encoded as (n_tx - 1) * 6 + letter_index
        // letter_index: A=0, B=1, C=2, D=3, E=4, F=5
        let n_tx = (class_code / 6) + 1;
        let class_letter_idx = class_code % 6;
        let class_letter = (b'A' + class_letter_idx as u8) as char;

        let section = self.decode_arrl_section(section_code as u8)?;

        let r_prefix = if ir { "R " } else { "" };

        message.contest_exchange = Some(format!("{}{} {}", n_tx, class_letter, section));
        message.text = Some(format!(
            "{} {} {}{}{} {}",
            message.to_callsign.as_deref().unwrap_or("?"),
            message.from_callsign.as_deref().unwrap_or("?"),
            r_prefix,
            n_tx,
            class_letter,
            section
        ));

        Ok(())
    }

    /// Decode grid square from 15-bit field using Maidenhead system
    fn decode_grid_square_15bit(&self, grid_value: u32) -> Ft8Result<Option<String>> {
        // Delegate to unpackgrid — only returns the grid component
        let (grid, _, _) = Self::unpackgrid(grid_value as u16, 0);
        Ok(grid)
    }

    /// Decode free text using 6-bit character encoding
    fn decode_text_6bit(&self, bits: &BitSlice) -> Ft8Result<Option<String>> {
        let mut text = String::new();

        // Decode 6-bit characters (max 13 characters)
        for chunk in bits.chunks(6) {
            if chunk.len() < 6 {
                break; // Incomplete character
            }

            let char_value = bits_to_u32(chunk) as u8;
            let ch = self.decode_6bit_character(char_value)?;

            if ch == '\0' {
                break; // Null terminator
            }

            text.push(ch);

            if text.len() >= 13 {
                break; // Maximum length
            }
        }

        if text.is_empty() {
            Ok(None)
        } else {
            Ok(Some(text.trim_end().to_string()))
        }
    }

    /// Decode 6-bit character value (WSJT-X character set)
    fn decode_6bit_character(&self, value: u8) -> Ft8Result<char> {
        // WSJT-X 6-bit character encoding
        const CHAR_SET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?";

        if (value as usize) < CHAR_SET.len() {
            Ok(CHAR_SET[value as usize] as char)
        } else {
            Ok('\0') // Invalid/null character
        }
    }

    /// Decode ARRL/RAC section code (84 sections, matching WSJT-X)
    fn decode_arrl_section(&self, code: u8) -> Ft8Result<String> {
        const SECTIONS: [&str; 84] = [
            // New England (0-6)
            "CT", "EMA", "ME", "NH", "RI", "VT", "WMA", // Atlantic (7-12)
            "ENY", "NLI", "NNJ", "NNY", "SNJ", "WNY", // Mid-Atlantic (13-16)
            "DE", "EPA", "MDC", "WPA", // Southeast (17-24)
            "AL", "GA", "KY", "NC", "NFL", "SC", "SFL", "WCF", // Tennessee (25)
            "TN",  // Virginia (26-27)
            "VA", "PR", // Great Lakes (28-32)
            "MI", "OH", "WV", "IL", "IN", // Wisconsin (33)
            "WI", // Midwest (34-38)
            "AR", "LA", "MS", "NM", "OK",  // North Texas (39)
            "NTX", // South Texas (40)
            "STX", // West Texas (41)
            "WTX", // Central (42-47)
            "CO", "IA", "KS", "MN", "MO", "NE", // North Dakota/South Dakota (48-49)
            "ND", "SD", // Northwest (50-54)
            "OR", "EWA", "WWA", "ID", "MT", // Wyoming (55)
            "WY", // Pacific (56-58)
            "AK", "HI", "PAC", // Southwest (59-63)
            "AZ", "EBay", "LAX", "ORG", "SB",
            // San Diego/Santa Clara/San Francisco/San Joaquin (64-67)
            "SDG", "SCV", "SF", "SJV", // Sierra/Nevada/Utah (68-70)
            "SV", "NV", "UT", // Canada (71-83)
            "AB", "BC", "GH", "MB", "NB", "NL", "NS", "NT", "ON", "PE", "QC", "SK", "YT",
        ];

        if (code as usize) < SECTIONS.len() {
            Ok(SECTIONS[code as usize].to_string())
        } else {
            Ok(format!("S{:02}", code))
        }
    }

    /// Decode state/province code for RTTY Roundup (US states + Canadian provinces + DC/DX)
    fn decode_state_code(&self, code: u8) -> Ft8Result<String> {
        const STATES: [&str; 63] = [
            // US States (0-49)
            "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "FL", "GA", "HI", "ID", "IL", "IN",
            "IA", "KS", "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV",
            "NH", "NJ", "NM", "NY", "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN",
            "TX", "UT", "VT", "VA", "WA", "WV", "WI", "WY", // DC (50)
            "DC", // Canadian provinces (51-62)
            "AB", "BC", "MB", "NB", "NL", "NS", "NT", "NU", "ON", "PE", "QC", "SK",
        ];

        if (code as usize) < STATES.len() {
            Ok(STATES[code as usize].to_string())
        } else {
            Ok("DX".to_string())
        }
    }

    /// Decode prefix code for extended callsigns
    fn decode_prefix_code(&self, code: u32) -> Ft8Result<String> {
        // Common prefixes based on ITU regions and special operations
        match code {
            0..=99 => Ok(format!("K{}", code)),           // US regions
            100..=199 => Ok(format!("VE{}", code - 100)), // Canada
            200..=299 => Ok(format!("JA{}", code - 200)), // Japan
            // ... more prefix mappings
            _ => Ok(format!("PX{}", code)),
        }
    }
}

impl Default for MessageParser {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert bit slice to u32 value
fn bits_to_u32(bits: &BitSlice) -> u32 {
    let mut value = 0u32;
    for (i, bit) in bits.iter().enumerate() {
        if *bit {
            value |= 1 << (bits.len() - 1 - i);
        }
    }
    value
}

/// Convert bit slice to u64 value (for fields wider than 32 bits, e.g. 58-bit nonstandard callsign)
fn bits_to_u64(bits: &BitSlice) -> u64 {
    let mut value = 0u64;
    for (i, bit) in bits.iter().enumerate() {
        if *bit {
            value |= 1u64 << (bits.len() - 1 - i);
        }
    }
    value
}

/// CRC-14 checksum calculation for FT8 (polynomial 0x2757)
///
/// Direct port of ft8_lib's `ftx_compute_crc()` + `ftx_add_crc()`.
/// The CRC is computed over the 77-bit payload zero-extended to 82 bits,
/// as specified by the FT8 protocol: `num_bits = 96 - 14 = 82`.
pub fn calculate_crc14(payload: &BitSlice) -> u16 {
    const CRC_WIDTH: u32 = 14;
    const POLY: u16 = 0x2757;
    const TOPBIT: u16 = 1u16 << (CRC_WIDTH - 1); // 0x2000
    const NUM_BITS: usize = 82; // 77 payload + 5 zero padding

    // Pack payload bits into bytes (MSB first), zero-extending to 82 bits
    let _num_bytes = NUM_BITS.div_ceil(8); // 11 bytes
    let mut bytes = [0u8; 11];
    for (i, bit) in payload.iter().enumerate() {
        if *bit {
            bytes[i / 8] |= 0x80u8 >> (i % 8);
        }
    }
    // Ensure bits 77-79 in byte 9 are zero (they already are from init),
    // and byte 10 is zero. This matches ft8_lib's: a91[9] &= 0xF8; a91[10] = 0;
    bytes[9] &= 0xF8;

    // Exact port of ftx_compute_crc()
    let mut remainder: u16 = 0;
    let mut idx_byte: usize = 0;

    for idx_bit in 0..NUM_BITS {
        if idx_bit % 8 == 0 {
            remainder ^= (bytes[idx_byte] as u16) << (CRC_WIDTH - 8);
            idx_byte += 1;
        }

        if remainder & TOPBIT != 0 {
            remainder = (remainder << 1) ^ POLY;
        } else {
            remainder <<= 1;
        }
    }

    remainder & ((TOPBIT << 1) - 1) // mask to 14 bits
}

/// Verify CRC-14 checksum for complete 91-bit message
pub fn verify_crc14(message_bits: &BitSlice) -> bool {
    if message_bits.len() != TOTAL_MESSAGE_BITS {
        return false;
    }

    let payload = &message_bits[0..PAYLOAD_BITS];
    let received_crc = bits_to_u32(&message_bits[PAYLOAD_BITS..]) as u16;
    let calculated_crc = calculate_crc14(payload);

    received_crc == calculated_crc
}

#[cfg(test)]
#[path = "message/tests/compound_hash22_tests.rs"]
mod compound_hash22_tests;

#[cfg(test)]
#[path = "message/tests/hash_retention_tests.rs"]
mod hash_retention_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// PAN-330 AC7: the decoded-text CQ-modifier rule is unchanged after
    /// the move to the shared core decoded policy (whitelist + 1-3
    /// letters/digits, case-folded; absence accepted by this validator).
    #[test]
    fn cq_modifier_decoded_policy_table() {
        for ok in [
            "", "DX", "dx", "Dx", "NA", "QRP", "POTA", "SOTA", "FD", "RU", "TEST", "AB", "A", "12",
            "123", "eu",
        ] {
            assert!(
                Ft8Message::is_valid_cq_modifier(ok),
                "expected decoded: {ok:?}"
            );
        }
        for bad in ["ABCDE", "1234", "AB1", "AB CD", "POTAA", "Δ", "D-X"] {
            assert!(
                !Ft8Message::is_valid_cq_modifier(bad),
                "expected rejected: {bad:?}"
            );
        }
    }

    /// AC7: text calls use core token policy with the local 10-byte limit.
    #[test]
    fn text_callsign_token_table() {
        for token in ["K5ARH", "k5arh", "EA8/K5ARH", "K5ARH/P", "AB1CDEFGHI"] {
            assert!(Ft8Message::text_looks_like_callsign(token), "{token:?}");
        }
        for token in [
            "DX",
            "dx",
            "QRP",
            "POTA",
            "ABCD",
            "12",
            "123",
            "1234",
            "",
            "FN42",
            "fn42",
            "/K1ABC",
            "K1ABC/",
            "K1//ABC",
            "K1ÄBC",
            "K1-ABC",
            "AB1CDEFGHIJ",
        ] {
            assert!(!Ft8Message::text_looks_like_callsign(token), "{token:?}");
        }
    }

    #[test]
    fn text_cq_token_extraction_table() {
        for modifier in [
            None,
            Some("DX"),
            Some("dx"),
            Some("QRP"),
            Some("POTA"),
            Some("12"),
            Some("123"),
        ] {
            for call in ["K5ARH", "k5arh", "EA8/K5ARH", "K5ARH/P"] {
                let text = match modifier {
                    Some(token) => format!("CQ {token} {call} FN42"),
                    None => format!("CQ {call} FN42"),
                };
                let message = Ft8Message::from_text(&text);
                assert_eq!(message.special_operation.as_deref(), modifier, "{text}");
                assert_eq!(message.from_callsign.as_deref(), Some(call), "{text}");
                assert_eq!(message.grid_square.as_deref(), Some("FN42"), "{text}");
                assert_eq!(message.standard_type, Some(StandardMessageType::Cq));
            }
        }
    }

    /// PAN-330 AC6: text-grid recognition uses core Maidenhead semantics
    /// with the text parser's 4-character precision.
    #[test]
    fn text_locator_policy_table() {
        for ok in ["FN42", "fn42", "EM00", "RR73"] {
            assert!(
                Ft8Message::text_looks_like_grid(ok),
                "expected grid: {ok:?}"
            );
        }
        for bad in [
            "ZZ99", "FN42YY", "FN42X", "FN4212", "FN42AB", "", "FN4", "1234", "FN42€",
        ] {
            assert!(
                !Ft8Message::text_looks_like_grid(bad),
                "expected rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn test_message_type_display() {
        assert_eq!(MessageType::Standard.to_string(), "Standard");
        assert_eq!(MessageType::Contest.to_string(), "Contest");
        assert_eq!(MessageType::FreeText.to_string(), "Free Text");
        assert_eq!(MessageType::NonStdCall.to_string(), "Non-Std Call");
    }

    #[test]
    fn test_bits_to_u32() {
        let bits = bitvec![1, 0, 1, 1];
        assert_eq!(bits_to_u32(&bits), 0b1011);
    }

    #[test]
    fn test_6bit_character_decoding() {
        let parser = MessageParser::new();
        assert_eq!(parser.decode_6bit_character(0).unwrap(), ' ');
        assert_eq!(parser.decode_6bit_character(1).unwrap(), '0');
        assert_eq!(parser.decode_6bit_character(11).unwrap(), 'A');
        assert_eq!(parser.decode_6bit_character(37).unwrap(), '+');
    }

    #[test]
    fn test_grid_square_decoding() {
        // Test FN42 encoding — matches encoder's packgrid()
        // F=5, N=13, 4=4, 2=2 → 5*1800 + 13*100 + 4*10 + 2 = 10342
        let fn42_value = 5 * 1800 + 13 * 100 + 4 * 10 + 2;
        let (grid, _, _) = MessageParser::unpackgrid(fn42_value as u16, 0);
        assert_eq!(grid, Some("FN42".to_string()));

        // Test special tokens
        let (_, _, tok) = MessageParser::unpackgrid(32402, 0);
        assert_eq!(tok, Some("RRR".to_string()));
        let (_, _, tok) = MessageParser::unpackgrid(32403, 0);
        assert_eq!(tok, Some("RR73".to_string()));
        let (_, _, tok) = MessageParser::unpackgrid(32404, 0);
        assert_eq!(tok, Some("73".to_string()));

        // Test signal report: -12 dB → igrid4 = 32400 + 35 + (-12) = 32423
        let (_, rpt, _) = MessageParser::unpackgrid(32423, 0);
        assert_eq!(rpt, Some(-12));
    }

    #[test]
    fn test_standard_cq_message_display() {
        let mut message = Ft8Message::default();
        message.message_type = MessageType::Standard;
        message.standard_type = Some(StandardMessageType::Cq);
        message.from_callsign = Some("W1ABC".to_string());
        message.grid_square = Some("FN42".to_string());

        let display = message.to_string();
        assert!(display.contains("CQ"));
        assert!(display.contains("W1ABC"));
        assert!(display.contains("FN42"));
    }

    // ----- hb-029: exact-format Display assertions for every
    // StandardMessageType variant. These guard against regressions of the
    // hb-023 type (where ReportWithR was emitting "R -12" with a stray
    // space). Each test builds a minimal Ft8Message for the variant and
    // asserts `to_string()` exactly equals the WSJT-X / ft8_lib reference
    // format.

    #[test]
    fn test_cq_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Cq);
        m.from_callsign = Some("W1ABC".to_string());
        m.grid_square = Some("FN42".to_string());
        assert_eq!(m.to_string(), "CQ W1ABC FN42");
    }

    #[test]
    fn test_cq_with_modifier_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Cq);
        m.special_operation = Some("DX".to_string());
        m.from_callsign = Some("W1ABC".to_string());
        m.grid_square = Some("FN42".to_string());
        assert_eq!(m.to_string(), "CQ DX W1ABC FN42");
    }

    #[test]
    fn test_reply_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Reply);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        m.grid_square = Some("EM48".to_string());
        assert_eq!(m.to_string(), "K1ABC W9XYZ EM48");
    }

    #[test]
    fn test_reply_with_r_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::ReplyWithR);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        m.grid_square = Some("EM48".to_string());
        // ft8_lib unpackgrid (vendor/ft8_lib/ft8/message.c:1104) writes
        // "R " (with trailing space) before the grid in the ir=1 case.
        assert_eq!(m.to_string(), "K1ABC W9XYZ R EM48");
    }

    #[test]
    fn test_report_negative_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Report);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        m.signal_report = Some(-10);
        assert_eq!(m.to_string(), "K1ABC W9XYZ -10");
    }

    #[test]
    fn test_report_positive_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Report);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        m.signal_report = Some(5);
        assert_eq!(m.to_string(), "K1ABC W9XYZ +05");
    }

    #[test]
    fn test_rrr_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Rrr);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        assert_eq!(m.to_string(), "K1ABC W9XYZ RRR");
    }

    #[test]
    fn test_final73_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Final73);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        assert_eq!(m.to_string(), "K1ABC W9XYZ 73");
    }

    #[test]
    fn test_rr73_exact_format() {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::RR73);
        m.to_callsign = Some("K1ABC".to_string());
        m.from_callsign = Some("W9XYZ".to_string());
        assert_eq!(m.to_string(), "K1ABC W9XYZ RR73");
    }

    #[test]
    fn test_report_with_r_display_no_space_before_report() {
        // hb-023: WSJT-X / ft8_lib format the Roger+report response as
        // "K1ABC W9XYZ R-12" — the `R` is immediately followed by the
        // signed report with no separating space. The decoder must
        // produce text that matches this convention so that round-tripped
        // messages compare equal to their source text (and the synth
        // corpus eval can recognize them).
        let mut message = Ft8Message::default();
        message.message_type = MessageType::Standard;
        message.standard_type = Some(StandardMessageType::ReportWithR);
        message.to_callsign = Some("K1ABC".to_string());
        message.from_callsign = Some("W9XYZ".to_string());
        message.signal_report = Some(-12);

        let display = message.to_string();
        assert_eq!(display, "K1ABC W9XYZ R-12");
    }

    #[test]
    fn test_report_with_r_display_positive_report() {
        let mut message = Ft8Message::default();
        message.message_type = MessageType::Standard;
        message.standard_type = Some(StandardMessageType::ReportWithR);
        message.to_callsign = Some("K1ABC".to_string());
        message.from_callsign = Some("W9XYZ".to_string());
        message.signal_report = Some(5);

        let display = message.to_string();
        assert_eq!(display, "K1ABC W9XYZ R+05");
    }

    #[test]
    fn from_text_parses_single_token_r_report_negative() {
        // PR #344 round-1 Codex P1: from_text (the parser `from_ft8lib`
        // feeds every primary/FFI-sourced decode through) did not recognize
        // this exact wire form -- the same one test_report_with_r_display_
        // no_space_before_report above proves this codebase's own Display
        // emits -- and silently misclassified it as a gridless Reply,
        // dropping the report entirely.
        let msg = Ft8Message::from_text("K1ABC W9XYZ R-12");
        assert_eq!(msg.standard_type, Some(StandardMessageType::ReportWithR));
        assert_eq!(msg.to_callsign, Some("K1ABC".to_string()));
        assert_eq!(msg.from_callsign, Some("W9XYZ".to_string()));
        assert_eq!(msg.signal_report, Some(-12));
    }

    #[test]
    fn from_text_parses_single_token_r_report_positive() {
        let msg = Ft8Message::from_text("K1ABC W9XYZ R+05");
        assert_eq!(msg.standard_type, Some(StandardMessageType::ReportWithR));
        assert_eq!(msg.signal_report, Some(5));
    }

    #[test]
    fn from_text_still_parses_two_token_r_grid_as_reply_with_r() {
        // Regression guard: the new single-token arm must not shadow the
        // pre-existing two-token "R"+grid case (a distinct wire shape).
        let msg = Ft8Message::from_text("K1ABC W9XYZ R EN37");
        assert_eq!(msg.standard_type, Some(StandardMessageType::ReplyWithR));
        assert_eq!(msg.grid_square, Some("EN37".to_string()));
        assert_eq!(msg.signal_report, None);
    }

    #[test]
    fn from_text_unrecognized_suffix_is_none_not_guessed_reply() {
        // PR #344 round-2 Codex P1: "K5ARH W1AW X" is two valid-looking
        // callsigns with a junk third token that matches no known shape.
        // The old catch-all silently guessed Reply (turning free text into
        // a fake CqResponse); this must be None so
        // ft8_message_to_qso_type routes it through real text validation
        // instead of trusting a guess.
        let msg = Ft8Message::from_text("K5ARH W1AW X");
        assert_eq!(msg.standard_type, None);
    }

    #[test]
    fn from_text_bare_two_token_exchange_still_reply() {
        // Regression guard: the legitimate blank-exchange shape (no
        // suffix at all -- a real i3=1/2 "no grid, no report, no token"
        // decode) must still classify as Reply, not None.
        let msg = Ft8Message::from_text("K5ARH W1AW");
        assert_eq!(msg.standard_type, Some(StandardMessageType::Reply));
    }

    #[test]
    fn test_decoded_message_creation() {
        let ft8_msg = Ft8Message::default();
        let decoded = DecodedMessage::new(ft8_msg, -15.5, 0.85, 1523.4, 2.1);

        assert_eq!(decoded.snr_db, -15.5);
        assert_eq!(decoded.confidence, 0.85);
        assert_eq!(decoded.frequency_offset, 1523.4);
        assert_eq!(decoded.time_offset, 2.1);
    }

    #[test]
    fn decoded_message_default_slot_parity_is_none() {
        let ft8_msg = Ft8Message::default();
        let decoded = DecodedMessage::new(ft8_msg, -10.0, 0.9, 1500.0, 0.0);
        assert_eq!(decoded.slot_parity, None);
    }

    #[test]
    fn test_callsign_unpack28_round_trip() {
        let parser = MessageParser::new();

        // Test unpack28 for known callsign values
        // CQ = 2
        let cq = parser.unpack28(2);
        assert!(matches!(cq, CallsignField::Cq(None)));

        // Standard callsigns via unpack_basecall
        // W1ABC: known from encoder tests
        let w1abc_basecall = {
            // Pack W1ABC manually using mixed-radix
            // " W1ABC" → c6 = [' ', 'W', '1', 'A', 'B', 'C']
            let i0: u32 = 0; // space
            let i1: u32 = 32; // W in "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
            let i2: u32 = 1; // 1
            let i3: u32 = 1; // A in " ABCDEFGHIJKLMNOPQRSTUVWXYZ"
            let i4: u32 = 2; // B
            let i5: u32 = 3; // C
            ((((i0 * 36 + i1) * 10 + i2) * 27 + i3) * 27 + i4) * 27 + i5
        };
        const NTOKENS: u32 = 2_063_592;
        const MAX22: u32 = 4_194_304;
        let call = parser.unpack28(NTOKENS + MAX22 + w1abc_basecall);
        assert_eq!(call.to_callsign(), Some("W1ABC".to_string()));
    }

    #[test]
    fn test_hash_table_operations() {
        let mut hash_table = HashTable::new();

        // Add test callsign
        hash_table.add_callsign("K1ABC");

        // Test hash lookups
        let hash_10 = hash_table.calculate_hash_10bit("K1ABC");
        let lookup_10 = hash_table.lookup_10bit_hash(hash_10);
        assert_eq!(lookup_10, Some("K1ABC".to_string()));
    }

    /// PAN-26 finding 1 (round 4 review): "K0AAA" and "K0BAP" are a
    /// confirmed 12-bit hash collision (both hash to 1699). Before the
    /// fix, seeding both unconditionally overwrote the earlier entry, so a
    /// later i3=4 frame from whichever station was seeded FIRST silently
    /// rendered as the OTHER (colliding) callsign. The fix must instead
    /// leave the bucket unresolved once the collision is detected.
    #[test]
    fn test_hash_table_collision_renders_unresolved_not_silently_overwritten() {
        let mut hash_table = HashTable::new();

        let hash_a = hash_table.calculate_hash_12bit("K0AAA");
        let hash_b = hash_table.calculate_hash_12bit("K0BAP");
        assert_eq!(
            hash_a, hash_b,
            "K0AAA and K0BAP must be a confirmed 12-bit hash collision \
             for this test to exercise the right code path"
        );
        assert_eq!(hash_a, 1699, "confirmed collision bucket");

        hash_table.add_callsign("K0AAA");
        assert_eq!(
            hash_table.lookup_12bit_hash(hash_a),
            Some("K0AAA".to_string())
        );

        // Seeding the SECOND, DIFFERENT callsign at the same bucket must
        // NOT silently overwrite the first -- it must render unresolved.
        hash_table.add_callsign("K0BAP");
        assert_eq!(
            hash_table.lookup_12bit_hash(hash_a),
            None,
            "a known collision must render unresolved, not silently pick \
             whichever callsign was seeded last"
        );

        // Once collided, re-seeding EITHER callsign again must not
        // resurrect a (now ambiguous) resolution.
        hash_table.add_callsign("K0AAA");
        assert_eq!(hash_table.lookup_12bit_hash(hash_a), None);
    }

    /// PAN-22 finding 2 (Codex round-1 review of PR #305): a
    /// lowercase-configured station callsign (`StationConfig` accepts
    /// either case) must not falsely "collide" with its own uppercase
    /// decoded spelling. Before the fix, `add_callsign` stored whatever
    /// case the caller passed, so seeding "k5arh" (config-seed) followed by
    /// learning "K5ARH" (decode-learned) at the SAME hash bucket looked
    /// like two DIFFERENT stations to `seed()`'s raw string comparison,
    /// evicting the bucket into "collided" and leaving it permanently
    /// unresolved for a single real station.
    #[test]
    fn test_hash_table_canonicalizes_case_no_false_self_collision() {
        let mut hash_table = HashTable::new();

        // Simulates `Ft8Decoder::seed_hash_callsign` at construction time
        // with a lowercase-configured station callsign.
        hash_table.add_callsign("k5arh");
        // Simulates a later standard decode learning the SAME station's
        // canonical (uppercase) spelling.
        hash_table.add_callsign("K5ARH");

        let hash_10 = hash_table.calculate_hash_10bit("K5ARH");
        let hash_12 = hash_table.calculate_hash_12bit("K5ARH");
        let hash_22 = hash_table.calculate_hash_22bit("K5ARH");

        assert_eq!(
            hash_table.lookup_10bit_hash(hash_10),
            Some("K5ARH".to_string()),
            "lowercase-then-uppercase re-seed of the SAME station must not \
             collide"
        );
        assert_eq!(
            hash_table.lookup_12bit_hash(hash_12),
            Some("K5ARH".to_string())
        );
        assert_eq!(
            hash_table.lookup_22bit_hash(hash_22),
            Some("K5ARH".to_string())
        );

        // The stored spelling itself must be canonicalized to uppercase,
        // and `learned_callsigns()` must reflect that single canonical
        // entry -- not two entries, and not the lowercase spelling.
        let learned = hash_table.learned_callsigns();
        assert_eq!(
            learned,
            vec!["K5ARH".to_string()],
            "expected exactly one canonical (uppercase) learned callsign, got {:?}",
            learned
        );
    }

    /// PAN-22 finding 3 (Codex round-1 review of PR #305): collision state
    /// must survive a `learned_callsigns()` round-trip into a freshly
    /// rebuilt decoder's table — the scenario `coordinator/ft8.rs`'s
    /// decoder-rebuild path exercises for real. Before the fix,
    /// `learned_callsigns()` unioned only the three maps' resolvable
    /// VALUES; a callsign that had lost a collision (evicted into
    /// `collided_12bit`) was silently absent from that export, so a
    /// rebuilt table replayed from it would "forget" that station existed
    /// at all — and if the OTHER, still-real colliding station were then
    /// re-learned, the bucket would resolve unambiguously (and wrongly) to
    /// just that one callsign.
    #[test]
    fn test_learned_callsigns_survives_collision_across_simulated_rebuild() {
        // K0AAA and K0BAP are a confirmed 12-bit hash collision (see
        // `test_hash_table_collision_renders_unresolved_not_silently_overwritten`).
        let mut old_table = HashTable::new();
        let hash_12 = old_table.calculate_hash_12bit("K0AAA");
        assert_eq!(hash_12, old_table.calculate_hash_12bit("K0BAP"));

        old_table.add_callsign("K0AAA");
        old_table.add_callsign("K0BAP");
        // Confirm the collision actually landed as intended before we rely
        // on it: the bucket is unresolved, but BOTH callsigns are still
        // present in the learned-so-far export.
        assert_eq!(old_table.lookup_12bit_hash(hash_12), None);
        let mut learned = old_table.learned_callsigns();
        learned.sort();
        assert_eq!(
            learned,
            vec!["K0AAA".to_string(), "K0BAP".to_string()],
            "both colliding callsigns must still be exported, not just the \
             resolvable map values"
        );

        // Simulate a decoder rebuild: a brand-new, empty table replayed
        // from ONLY what the old table's `learned_callsigns()` exported —
        // exactly what `coordinator/ft8.rs`'s rebuild arm does via
        // `Ft8Decoder::seed_hash_callsign` in a loop.
        let mut new_table = HashTable::new();
        for call in old_table.learned_callsigns() {
            new_table.add_callsign(&call);
        }

        // The collision must be preserved: the bucket is still unresolved
        // on the rebuilt table...
        assert_eq!(
            new_table.lookup_12bit_hash(hash_12),
            None,
            "collision must survive the learned_callsigns() round-trip \
             into a rebuilt table, not silently resolve to one station"
        );
        // ...and if K0AAA alone is then heard again post-rebuild (e.g. via
        // a standard decode), it must NOT resolve the shared bucket to
        // K0AAA alone -- that would mean K0BAP's frames get silently
        // mislabeled as K0AAA's.
        new_table.add_callsign("K0AAA");
        assert_eq!(
            new_table.lookup_12bit_hash(hash_12),
            None,
            "re-hearing one of the two colliding stations after rebuild \
             must not resurrect a false single-station resolution"
        );
    }

    #[test]
    fn test_bits_to_u64() {
        let bits = bitvec![
            1, 0, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1,
            0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1
        ];
        assert_eq!(bits_to_u64(&bits), 0xB0F0AAAA0001u64);
    }

    #[test]
    fn test_unpack58_callsign() {
        // Pack "PJ4/KA1ABC" the same way ft8_lib does: base-38, 11 chars, space-padded
        const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
        let call = "PJ4/KA1ABC";
        let mut n58: u64 = 0;
        for &b in call.as_bytes() {
            let j = CHARSET.iter().position(|&c| c == b).unwrap();
            n58 = n58 * 38 + j as u64;
        }
        // Pad remaining chars with space (index 0)
        for _ in call.len()..11 {
            n58 *= 38;
        }

        let decoded = MessageParser::unpack58(n58);
        assert_eq!(decoded, "PJ4/KA1ABC");
    }

    #[test]
    fn test_nonstd_call_parse() {
        // Build a 77-bit i3=4 payload: CQ PJ4/KA1ABC
        // Format: n12(12) + n58(58) + iflip(1) + nrpt(2) + icq(1) + i3(3)
        const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
        let call = "PJ4/KA1ABC";
        let mut n58: u64 = 0;
        for &b in call.as_bytes() {
            let j = CHARSET.iter().position(|&c| c == b).unwrap();
            n58 = n58 * 38 + j as u64;
        }
        for _ in call.len()..11 {
            n58 *= 38;
        }

        let n12: u16 = 0; // not used for CQ
        let iflip: u8 = 0;
        let nrpt: u8 = 0;
        let icq: u8 = 1; // CQ message
        let i3: u8 = 4;

        let mut payload = BitVec::with_capacity(77);
        // n12: 12 bits
        for i in (0..12).rev() {
            payload.push((n12 >> i) & 1 != 0);
        }
        // n58: 58 bits
        for i in (0..58).rev() {
            payload.push((n58 >> i) & 1 != 0);
        }
        // iflip: 1 bit
        payload.push(iflip != 0);
        // nrpt: 2 bits
        for i in (0..2).rev() {
            payload.push((nrpt >> i) & 1 != 0);
        }
        // icq: 1 bit
        payload.push(icq != 0);
        // i3: 3 bits
        for i in (0..3).rev() {
            payload.push((i3 >> i) & 1 != 0);
        }

        assert_eq!(payload.len(), 77);

        let parser = MessageParser::new();
        let msg = parser.parse_payload(&payload).unwrap();
        assert_eq!(msg.message_type, MessageType::NonStdCall);
        assert_eq!(msg.to_callsign, Some("CQ".to_string()));
        assert_eq!(msg.from_callsign, Some("PJ4/KA1ABC".to_string()));
    }

    #[test]
    fn test_rr73_via_igrid4_32373_collision() {
        // hb-217 (Batch 34): the i3=1 Standard message with igrid4=32373
        // unpacks as visual grid "RR73" — colliding with the RR73 token at
        // igrid4=32403. Real FT8 traffic uses igrid4=32373 to encode RR73
        // on hard-200 (Batch 33 audit: 99.6% of jt9-truth RR73 land at
        // this value). The parser must promote the RR73-shaped grid to a
        // token, producing a properly-displayed "K1ABC W9XYZ RR73" message.
        //
        // Build the 77-bit payload for "K1ABC W9XYZ RR73" via igrid4=32373:
        //   n29a(29) + n29b(29) + ir(1) + igrid4(15) + i3(3) = 77
        // (Callsign packing not used here — we set call_a/call_b to junk
        //  hashes and only verify that the post-parse standard_type and
        //  to_string output include RR73.)
        // Use the encoder's pack28 to get valid non-CQ callsign codes.
        // Use n28 values in the "standard callsign" range (≥ NTOKENS+MAX22
        // = 6_257_896) so they're not interpreted as CQ-special.
        let n28a: u32 = 7_000_000;
        let n28b: u32 = 7_500_000;
        let n29a = n28a << 1;
        let n29b = n28b << 1;
        let ir: u8 = 0;
        let igrid4: u16 = 32373; // the RR73-collision grid
        let i3: u8 = 1;

        let mut payload = BitVec::with_capacity(77);
        for i in (0..29).rev() {
            payload.push((n29a >> i) & 1 != 0);
        }
        for i in (0..29).rev() {
            payload.push((n29b >> i) & 1 != 0);
        }
        payload.push(ir != 0);
        for i in (0..15).rev() {
            payload.push((igrid4 >> i) & 1 != 0);
        }
        for i in (0..3).rev() {
            payload.push((i3 >> i) & 1 != 0);
        }
        assert_eq!(payload.len(), 77);

        let parser = MessageParser::new();
        let msg = parser.parse_payload(&payload).unwrap();
        assert_eq!(msg.message_type, MessageType::Standard);
        assert_eq!(
            msg.standard_type,
            Some(StandardMessageType::RR73),
            "igrid4=32373 must parse as RR73 token (hb-217)"
        );
        assert!(
            msg.to_string().ends_with(" RR73"),
            "rendered message must end in RR73 — got: {}",
            msg
        );
        assert!(
            msg.grid_square.is_none(),
            "RR73 must not leak as a grid_square"
        );
    }

    #[test]
    fn test_rr73_via_igrid4_32403_canonical_still_works() {
        // hb-217: also verify the canonical RR73 path (igrid4=32403) still
        // works after the 32373 promotion. Don't regress the original
        // token-decoding flow.
        // Use n28 values in the "standard callsign" range (≥ NTOKENS+MAX22
        // = 6_257_896) so they're not interpreted as CQ-special.
        let n28a: u32 = 7_000_000;
        let n28b: u32 = 7_500_000;
        let n29a = n28a << 1;
        let n29b = n28b << 1;
        let ir: u8 = 0;
        let igrid4: u16 = 32403; // canonical RR73 token
        let i3: u8 = 1;

        let mut payload = BitVec::with_capacity(77);
        for i in (0..29).rev() {
            payload.push((n29a >> i) & 1 != 0);
        }
        for i in (0..29).rev() {
            payload.push((n29b >> i) & 1 != 0);
        }
        payload.push(ir != 0);
        for i in (0..15).rev() {
            payload.push((igrid4 >> i) & 1 != 0);
        }
        for i in (0..3).rev() {
            payload.push((i3 >> i) & 1 != 0);
        }

        let parser = MessageParser::new();
        let msg = parser.parse_payload(&payload).unwrap();
        assert_eq!(msg.standard_type, Some(StandardMessageType::RR73));
    }

    // Pre-existing gap found while verifying Task 1 of
    // docs/superpowers/plans/2026-07-25-ap-content-decoding.md: this test
    // calls `crate::encoder::pack28`, which was once feature-gated while
    // this module was not (the encoder is in every build since PAN-331).
    #[test]
    fn test_ip_flag_renders_as_slash_p_not_slash_r() {
        // Batch 35 (hb-219): a Standard message with ip=1 must render
        // its callsign with "/P" suffix (not "/R"). The protocol uses
        // ip=1 for both /P portable and /R contest rover; jt9's
        // convention is /P, and Diagnostic B (Batch 35) found pancetta
        // previously rendered every ip=1 as /R, missing 16 /P truths
        // on hard-200.
        //
        // Build a Standard message with ip-flag set on the first
        // callsign; verify the rendered text ends in "/P".
        let (n28a, _) = crate::encoder::pack28("K1ABC").expect("pack K1ABC");
        let (n28b, _) = crate::encoder::pack28("W9XYZ").expect("pack W9XYZ");
        let n29a = (n28a << 1) | 1; // ip=1 on call_a
        let n29b = n28b << 1;
        let ir: u8 = 0;
        // Use a real grid (FN42 → some valid igrid4) so the message
        // parses as ReplyWithGrid not blank.
        // FN42: F=5, N=13, 4, 2 → igrid4 = 5*1800 + 13*100 + 4*10 + 2 = 10342
        let igrid4: u16 = 10342;
        let i3: u8 = 1;

        let mut payload = BitVec::with_capacity(77);
        for i in (0..29).rev() {
            payload.push((n29a >> i) & 1 != 0);
        }
        for i in (0..29).rev() {
            payload.push((n29b >> i) & 1 != 0);
        }
        payload.push(ir != 0);
        for i in (0..15).rev() {
            payload.push((igrid4 >> i) & 1 != 0);
        }
        for i in (0..3).rev() {
            payload.push((i3 >> i) & 1 != 0);
        }

        let parser = MessageParser::new();
        let msg = parser.parse_payload(&payload).unwrap();
        let rendered = msg.to_string();
        // The ip=1 callsign must end in /P, not /R.
        assert!(
            rendered.contains("/P"),
            "rendered message must contain /P (hb-219); got: {rendered}"
        );
        assert!(
            !rendered.contains("/R"),
            "rendered message must NOT contain /R (hb-219); got: {rendered}"
        );
    }

    #[test]
    fn test_nonstd_call_with_report() {
        // Build: <...> PJ4/KA1ABC RR73 (iflip=0, nrpt=2, icq=0)
        const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
        let call = "PJ4/KA1ABC";
        let mut n58: u64 = 0;
        for &b in call.as_bytes() {
            let j = CHARSET.iter().position(|&c| c == b).unwrap();
            n58 = n58 * 38 + j as u64;
        }
        for _ in call.len()..11 {
            n58 *= 38;
        }

        let n12: u16 = 42; // some hash
        let iflip: u8 = 0;
        let nrpt: u8 = 2; // RR73
        let icq: u8 = 0;
        let i3: u8 = 4;

        let mut payload = BitVec::with_capacity(77);
        for i in (0..12).rev() {
            payload.push((n12 >> i) & 1 != 0);
        }
        for i in (0..58).rev() {
            payload.push((n58 >> i) & 1 != 0);
        }
        payload.push(iflip != 0);
        for i in (0..2).rev() {
            payload.push((nrpt >> i) & 1 != 0);
        }
        payload.push(icq != 0);
        for i in (0..3).rev() {
            payload.push((i3 >> i) & 1 != 0);
        }

        let parser = MessageParser::new();
        let msg = parser.parse_payload(&payload).unwrap();
        assert_eq!(msg.message_type, MessageType::NonStdCall);
        assert_eq!(msg.to_callsign, Some("<...>".to_string())); // hash not in table
        assert_eq!(msg.from_callsign, Some("PJ4/KA1ABC".to_string()));
        assert_eq!(msg.contest_exchange, Some("RR73".to_string()));
    }

    #[test]
    fn test_telemetry_parse() {
        // Build i3=0, n3=5 telemetry payload
        // The telemetry is 71 bits: the raw bytes left-shifted by 1 bit, then n3=5 in bits 71-73, i3=0 in 74-76
        let test_bytes: [u8; 9] = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x12];

        // Left-shift by 1 bit to create the b71 encoding
        let mut shifted = [0u8; 9];
        for i in 0..9 {
            shifted[i] = test_bytes[i] << 1;
            if i < 8 {
                shifted[i] |= test_bytes[i + 1] >> 7;
            }
        }

        // Build 77-bit payload: shifted bytes (71 bits) + n3=5 (bits 71-73) + i3=0 (bits 74-76)
        let mut payload = BitVec::with_capacity(77);
        for i in 0..71 {
            payload.push((shifted[i / 8] >> (7 - (i % 8))) & 1 != 0);
        }
        // n3 = 5 = 0b101
        payload.push(true);
        payload.push(false);
        payload.push(true);
        // i3 = 0 = 0b000
        payload.push(false);
        payload.push(false);
        payload.push(false);

        assert_eq!(payload.len(), 77);

        let parser = MessageParser::new();
        let msg = parser.parse_payload(&payload).unwrap();
        assert_eq!(msg.message_type, MessageType::Telemetry);
        // Should decode back to the original hex
        assert_eq!(msg.text, Some("123456789ABCDEF012".to_string()));
    }

    #[test]
    fn test_hash_table_ft8lib_compatible() {
        // Verify our hash matches ft8_lib's algorithm
        let mut ht = HashTable::new();
        ht.add_callsign("K1ABC");

        // The hash should be deterministic
        let n22 = HashTable::calculate_n22("K1ABC");
        assert!(n22 < 0x400000); // 22 bits
        let n12 = n22 >> 10;
        assert!(n12 < 0x1000); // 12 bits
        let n10 = n22 >> 12;
        assert!(n10 < 0x400); // 10 bits

        // Verify lookup works
        assert_eq!(ht.lookup_22bit_hash(n22), Some("K1ABC".to_string()));
        assert_eq!(ht.lookup_12bit_hash(n12), Some("K1ABC".to_string()));
        assert_eq!(ht.lookup_10bit_hash(n10), Some("K1ABC".to_string()));
    }

    #[test]
    fn test_itu_prefix_validation() {
        // Valid callsigns that should pass
        assert!(Ft8Message::is_valid_itu_prefix("W1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("K1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("VE3XYZ"));
        assert!(Ft8Message::is_valid_itu_prefix("JA1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("DL1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("R9AA"));
        assert!(Ft8Message::is_valid_itu_prefix("4X1RF"));
        assert!(Ft8Message::is_valid_itu_prefix("3B8ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("9A1A"));
        assert!(Ft8Message::is_valid_itu_prefix("F5ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("G3XYZ"));
        assert!(Ft8Message::is_valid_itu_prefix("HL1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("ZL1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("VK2ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("PY1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("LU1ABC"));
        assert!(Ft8Message::is_valid_itu_prefix("5N1ABC"));

        // Known OSD false positives that should FAIL
        assert!(
            !Ft8Message::is_valid_itu_prefix("QY3HUG"),
            "QY is not allocated (Q reserved for Q-codes)"
        );
        // XO is technically allocated to Canada (XJ-XO), so it passes ITU check.
        // H6 is not an allocated prefix (H requires 2-letter like HA, HB, or H4)
        assert!(
            !Ft8Message::is_valid_itu_prefix("H63SII"),
            "H6 is not an allocated prefix"
        );

        // Letter+digit prefixes (not standalone letter, but valid 2-char)
        assert!(Ft8Message::is_valid_itu_prefix("A71A"), "A7 = Qatar");
        assert!(Ft8Message::is_valid_itu_prefix("A61ABC"), "A6 = UAE");
        assert!(Ft8Message::is_valid_itu_prefix("P49ABC"), "P4 = Aruba");
        assert!(
            Ft8Message::is_valid_itu_prefix("H44ABC"),
            "H4 = Solomon Islands"
        );

        // Edge cases
        assert!(!Ft8Message::is_valid_itu_prefix("AB"), "Too short");
    }

    #[test]
    fn test_looks_like_callsign_with_itu() {
        // Valid callsigns pass both structural and ITU checks
        assert!(Ft8Message::looks_like_callsign("W1ABC"));
        assert!(Ft8Message::looks_like_callsign("K1ABC"));
        assert!(Ft8Message::looks_like_callsign("VE3XYZ"));
        assert!(Ft8Message::looks_like_callsign("JA1ABC"));
        assert!(Ft8Message::looks_like_callsign("9A1A"));
        assert!(Ft8Message::looks_like_callsign("4X1RF"));

        // OSD false positives should now be rejected
        assert!(!Ft8Message::looks_like_callsign("QY3HUG"));
    }

    #[test]
    fn test_crc14_calculation() {
        // Test with known payload (77 bits for FT8)
        let pattern = vec![1u8, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0];
        let mut payload = BitVec::new();
        for _ in 0..(77 / 16) {
            for &bit in &pattern {
                payload.push(bit != 0);
            }
        }
        // Add remaining bits to reach 77
        for i in 0..(77 % 16) {
            payload.push(pattern[i] != 0);
        }

        let crc = calculate_crc14(&payload);
        assert!(crc <= 0x3FFF); // 14-bit value

        // Test CRC verification with proper 91-bit message
        let mut full_message = payload.clone();
        let crc_bits = (0..14)
            .map(|i| (crc >> (13 - i)) & 1 != 0)
            .collect::<BitVec>();
        full_message.extend(crc_bits);

        assert_eq!(full_message.len(), TOTAL_MESSAGE_BITS);
        assert!(verify_crc14(&full_message));
    }

    // -------- has_plausible_payload / is_plausible: SOMETHING gate --------

    fn standard_msg_with_grid(grid: &str) -> Ft8Message {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Reply);
        m.from_callsign = Some("K1ABC".to_string());
        m.to_callsign = Some("W1AW".to_string());
        m.grid_square = Some(grid.to_string());
        m
    }

    fn standard_msg_with_report(rpt: i8) -> Ft8Message {
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Report);
        m.from_callsign = Some("K1ABC".to_string());
        m.to_callsign = Some("W1AW".to_string());
        m.signal_report = Some(rpt);
        m
    }

    #[test]
    fn plausible_reply_with_real_grid_passes() {
        let m = standard_msg_with_grid("FN42");
        assert!(m.is_plausible(), "real grid should pass");
    }

    #[test]
    fn plausible_reply_with_invalid_grid_letters_rejects() {
        // Grids only allow A-R for the first two chars.
        let m = standard_msg_with_grid("ZZ42");
        assert!(!m.is_plausible(), "out-of-range grid letters must reject");
    }

    #[test]
    fn plausible_reply_with_no_grid_passes() {
        // The protocol "empty exchange" code (MAXGRID4+1) produces a
        // Reply with grid = None — a bare callsign-pair ack. Legitimate.
        let mut m = standard_msg_with_grid("FN42");
        m.grid_square = None;
        assert!(
            m.is_plausible(),
            "Reply with no grid is the empty-exchange code"
        );
    }

    #[test]
    fn contest_only_types_rejected() {
        // hb-058 (Batch 31 + 32): contest-only and DXpedition message
        // types are rejected outright. Batch 32 Diagnostic Y revisited
        // the original "DXpedition is highest-value hunt target" stance
        // — on K5ARH's hard-200 corpus 69/69 DXpedition emissions were
        // FP at 0% truth. Reject all four types unconditionally. A
        // future opt-in `accept_dxpedition` config can re-enable when
        // the operator is explicitly hunting an active DXpedition.
        for ty in [
            MessageType::RTTYRoundup,
            MessageType::FieldDay,
            MessageType::Contest,
            MessageType::DXpedition,
        ] {
            let mut m = Ft8Message::default();
            m.message_type = ty;
            m.standard_type = None;
            m.from_callsign = Some("K1ABC".to_string());
            m.to_callsign = Some("W1AW".to_string());
            assert!(
                !m.is_plausible(),
                "{ty:?} must be rejected (hb-058 Batch 32)"
            );
        }
    }

    #[test]
    fn freetext_rejected_unconditionally_batch_32() {
        // Batch 32: FreeText is now rejected by is_plausible. Previously
        // we passed FreeText messages that cleared a structural multi-
        // word/alphabetic-word check, but those messages were 16/16 FP
        // on hard-200. The autonomous-station profile doesn't generate
        // or expect free-text.
        let mut m = Ft8Message::default();
        m.message_type = MessageType::FreeText;
        m.text = Some("CQ DE K1ABC".to_string());
        assert!(!m.is_plausible(), "FreeText must be rejected (Batch 32)");

        let mut m2 = Ft8Message::default();
        m2.message_type = MessageType::FreeText;
        m2.text = Some("TNX 73 K1ABC".to_string());
        assert!(
            !m2.is_plausible(),
            "FreeText must be rejected even with sensible words"
        );
    }

    /// PAN-22 finding 2 (round 4 review): `unpack58` already trims
    /// leading/trailing padding before `looks_like_nonstandard_callsign`
    /// ever sees the field, so any space still present is INTERIOR (e.g. a
    /// CRC-valid noise decode unpacking to `"A1 B"`) and can never occur in
    /// a real callsign. Must be rejected, not accepted alongside the wire
    /// charset.
    #[test]
    fn looks_like_nonstandard_callsign_rejects_interior_space() {
        assert!(!Ft8Message::looks_like_nonstandard_callsign("A1 B"));
        assert!(!Ft8Message::looks_like_nonstandard_callsign("K1 ABC"));
        // Sanity: genuine (space-free) exact-field values still pass.
        assert!(Ft8Message::looks_like_nonstandard_callsign("YS/WE9G"));
        assert!(Ft8Message::looks_like_nonstandard_callsign("K1ABC"));
    }

    #[test]
    fn nonstdcall_with_interior_space_field_is_not_plausible() {
        // Simulates a CRC-valid type-4 noise decode whose exact field
        // unpacks to a value with an interior space -- must be rejected
        // by is_plausible, not treated as a plausible NonStdCall frame.
        let mut m = Ft8Message::default();
        m.message_type = MessageType::NonStdCall;
        m.to_callsign = Some("CQ".to_string());
        m.from_callsign = Some("A1 B".to_string());
        assert!(
            !m.is_plausible(),
            "a NonStdCall exact field with an interior space must not be plausible"
        );
    }

    #[test]
    fn cq_modifier_whitelist() {
        // hb-072: validate the CQ modifier whitelist on real and garbage tokens.
        // Modern-parser CQ messages have to_callsign = None and the calling
        // station in from_callsign; the legacy "to_callsign = CQ" path is a
        // separate early-return in has_plausible_payload (doesn't hit the
        // modifier check).
        let mk = |modifier: Option<&str>| -> Ft8Message {
            let mut m = Ft8Message::default();
            m.message_type = MessageType::Standard;
            m.standard_type = Some(StandardMessageType::Cq);
            m.from_callsign = Some("K1ABC".to_string());
            m.to_callsign = None;
            m.grid_square = Some("FN42".to_string());
            m.special_operation = modifier.map(|s| s.to_string());
            m
        };
        // Real-traffic modifiers must pass.
        for ok in [
            "DX", "NA", "SA", "EU", "AS", "AF", "OC", "QRP", "POTA", "SOTA", "FD", "RU", "TEST",
            "K", "W", "JA", "VK", "NY", "MA", "5", "13", "100",
        ] {
            assert!(
                mk(Some(ok)).is_plausible(),
                "real modifier {ok:?} must pass"
            );
        }
        // Bare CQ (no modifier) must pass.
        assert!(mk(None).is_plausible(), "bare CQ must pass");
        // Garbage tokens typical of CRC-14 collisions must fail.
        for bad in [
            "ABCD",  // 4 letters — too long for short-prefix path
            "12345", // 5 digits — too long for zone path
            "K1ABC", // looks like a callsign, not a modifier
            "A1",    // alpha+digit — neither pure-digit nor pure-alpha
            "?!?",   // garbage
            "VERY",  // 4 letters
        ] {
            assert!(
                !mk(Some(bad)).is_plausible(),
                "garbage modifier {bad:?} must reject"
            );
        }
    }

    #[test]
    fn plausible_report_in_range_passes() {
        for rpt in [-30i8, -10, 0, 5, 20] {
            let m = standard_msg_with_report(rpt);
            assert!(m.is_plausible(), "report {} should pass", rpt);
        }
    }

    #[test]
    fn plausible_report_out_of_range_rejects() {
        // i8 wrap from corrupt unpackgrid lands as e.g. +83 or -89.
        for rpt in [83i8, -89, 100, -100] {
            let m = standard_msg_with_report(rpt);
            assert!(!m.is_plausible(), "out-of-range report {} must reject", rpt);
        }
    }

    #[test]
    fn plausible_token_messages_pass() {
        for stype in [
            StandardMessageType::Rrr,
            StandardMessageType::RR73,
            StandardMessageType::Final73,
        ] {
            let mut m = Ft8Message::default();
            m.message_type = MessageType::Standard;
            m.standard_type = Some(stype);
            m.from_callsign = Some("K1ABC".to_string());
            m.to_callsign = Some("W1AW".to_string());
            assert!(m.is_plausible(), "token msg {:?} should pass", stype);
        }
    }

    #[test]
    fn plausible_standard_with_no_subtype_rejects() {
        // Parser couldn't classify the payload — uninterpretable, must reject.
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = None;
        m.from_callsign = Some("K1ABC".to_string());
        m.to_callsign = Some("W1AW".to_string());
        assert!(
            !m.is_plausible(),
            "Standard message with no recognized subtype must reject"
        );
    }

    #[test]
    fn plausible_cq_passes_even_without_grid() {
        // Real parsed CQ messages have standard_type = Cq, from_callsign set,
        // to_callsign = None (the "CQ" lives in the standard_type, not as a
        // call-shaped string in to_callsign). Some CQ messages omit the grid.
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Cq);
        m.from_callsign = Some("K1ABC".to_string());
        // no to_callsign, no grid_square
        assert!(m.is_plausible(), "bare CQ should pass plausibility");
    }

    #[test]
    fn plausible_cq_with_grid_passes() {
        // The standard form: CQ K1ABC FN42.
        let mut m = Ft8Message::default();
        m.message_type = MessageType::Standard;
        m.standard_type = Some(StandardMessageType::Cq);
        m.from_callsign = Some("K1ABC".to_string());
        m.grid_square = Some("FN42".to_string());
        assert!(m.is_plausible(), "CQ + grid should pass plausibility");
    }

    // FDR Session 1: ConfidenceFeatures scaffolding tests.
    // ----------------------------------------------------
    // Sessions 2-4 will populate fields from the BP/OSD path. Session 1
    // ships the type + Default impl + DecodedMessage attachment. These
    // tests pin the shape so future sessions know what they're hitting.

    #[test]
    fn confidence_features_default_is_all_none() {
        let cf = ConfidenceFeatures::default();
        assert!(cf.bp_iterations_used.is_none());
        assert!(cf.osd_depth_used.is_none());
        assert!(cf.nharderrs.is_none());
        assert!(cf.min_llr_magnitude.is_none());
    }

    #[test]
    fn confidence_features_copy_is_byte_identical() {
        let cf = ConfidenceFeatures {
            bp_iterations_used: Some(17),
            osd_depth_used: Some(2),
            nharderrs: Some(3),
            min_llr_magnitude: Some(0.42),
            decode_origin: Some(5),
        };
        let copy = cf;
        assert_eq!(cf, copy);
    }

    #[test]
    fn decoded_message_new_has_no_confidence_features() {
        // The basic ctor path leaves features unset; Sessions 2-4 will
        // populate via a `with_confidence_features` builder or the
        // upcoming `decode_soft_with_features` LDPC variant.
        let m = Ft8Message::default();
        let d = DecodedMessage::new(m, -10.0, 1.0, 1500.0, 0.0);
        assert!(d.confidence_features.is_none());
    }

    #[test]
    fn decoded_message_from_ft8lib_has_no_confidence_features() {
        // FFI-sourced decodes never have native ConfidenceFeatures (the
        // ft8_lib path doesn't return BP iteration counts). This is the
        // permanent contract for the FFI bridge.
        let d = DecodedMessage::from_ft8lib("CQ K1ABC FN42", 1500.0, -10.0, 0);
        assert!(d.confidence_features.is_none());
    }

    // ---------------------------------------------------------------------
    // PAN-259: DXpedition (i3=0 n3=1) type 0.1, WSJT-X `c28 c28 h10 r5`.
    // The reference bits come from tests/fixtures/gen_dxpedition_type01.py,
    // an independent re-implementation of WSJT-X `pack77_01` that shares no
    // code with pancetta's encoder.
    // ---------------------------------------------------------------------

    const DXPEDITION_REFERENCE_BITS: &str =
        "00001001101111011110001101010000110000101001001110111000001100100101011001000";

    fn dxpedition_bits(bits: &str) -> BitVec {
        bits.chars().map(|c| c == '1').collect()
    }

    fn dxpedition_payload(n28a: u32, n28b: u32, h10: u32, r5: u32) -> BitVec {
        let mut bits = String::new();
        for (value, width) in [(n28a, 28), (n28b, 28), (h10, 10), (r5, 5), (1, 3), (0, 3)] {
            bits.push_str(&format!("{:0width$b}", value, width = width));
        }
        dxpedition_bits(&bits)
    }

    #[test]
    fn dxpedition_reference_fields_sit_at_wsjtx_positions() {
        let bits = dxpedition_bits(DXPEDITION_REFERENCE_BITS);
        assert_eq!(bits.len(), PAYLOAD_BITS);
        assert_eq!(bits_to_u32(&bits[0..28]), 10_214_965, "c28 K1ABC");
        assert_eq!(bits_to_u32(&bits[28..56]), 12_751_800, "c28 W9XYZ");
        assert_eq!(bits_to_u32(&bits[56..66]), 201, "h10 of KH1/KH7Z");
        assert_eq!(bits_to_u32(&bits[66..71]), 11, "r5 for -08");
        assert_eq!(bits_to_u32(&bits[71..74]), 1, "n3");
        assert_eq!(bits_to_u32(&bits[74..77]), 0, "i3");
        assert_eq!(hash10("KH1/KH7Z"), 201);
    }

    #[test]
    fn dxpedition_reference_decodes_both_contacts_with_resolved_fox() {
        let mut parser = MessageParser::new();
        parser.add_callsign("KH1/KH7Z");
        let msg = parser
            .parse_payload(&dxpedition_bits(DXPEDITION_REFERENCE_BITS))
            .unwrap();
        assert_eq!(msg.message_type, MessageType::DXpedition);
        let contacts = msg.dxpedition.clone().expect("type 0.1 contacts");
        assert_eq!(contacts.rr73_to, "K1ABC");
        assert_eq!(contacts.report_to, "W9XYZ");
        assert_eq!(contacts.fox_hash10, 201);
        assert_eq!(contacts.fox_call.as_deref(), Some("KH1/KH7Z"));
        assert_eq!(contacts.report_db, -8);
        assert_eq!(msg.from_callsign.as_deref(), Some("KH1/KH7Z"));
        assert_ne!(msg.from_callsign.as_deref(), Some("W9XYZ"));
        assert_eq!(msg.signal_report, Some(-8));
        assert_eq!(
            msg.text.as_deref(),
            Some("K1ABC RR73; W9XYZ <KH1/KH7Z> -08")
        );
        assert_eq!(msg.to_string(), "K1ABC RR73; W9XYZ <KH1/KH7Z> -08");
    }

    #[test]
    fn dxpedition_unknown_fox_hash_stays_unresolved() {
        let parser = MessageParser::new();
        let msg = parser
            .parse_payload(&dxpedition_bits(DXPEDITION_REFERENCE_BITS))
            .unwrap();
        let contacts = msg.dxpedition.clone().unwrap();
        assert_eq!(contacts.fox_call, None);
        assert_eq!(contacts.fox_hash10, 201);
        assert_eq!(msg.from_callsign, None, "no invented sender");
        assert_eq!(msg.text.as_deref(), Some("K1ABC RR73; W9XYZ <...> -08"));
    }

    #[test]
    fn dxpedition_collided_fox_hash_stays_unresolved() {
        // Find a second call that shares KH1/KH7Z's 10-bit hash.
        let target = hash10("KH1/KH7Z");
        let other = (0..26u32 * 26 * 10)
            .map(|i| {
                format!(
                    "K{}{}{}",
                    i % 10,
                    (b'A' + (i / 10 % 26) as u8) as char,
                    (b'A' + (i / 260 % 26) as u8) as char
                )
            })
            .chain((0..100_000u32).map(|i| format!("W{}X{}", i % 10, i)))
            .find(|c| hash10(c) == target && c != "KH1/KH7Z")
            .expect("a 10-bit collision exists in the search space");
        let mut parser = MessageParser::new();
        parser.add_callsign("KH1/KH7Z");
        parser.add_callsign(&other);
        let msg = parser
            .parse_payload(&dxpedition_bits(DXPEDITION_REFERENCE_BITS))
            .unwrap();
        assert_eq!(msg.dxpedition.unwrap().fox_call, None);
        assert_eq!(msg.from_callsign, None);
    }

    #[test]
    fn dxpedition_report_extremes_and_quantization() {
        assert_eq!(dxpedition_r5_to_report(0), -30);
        assert_eq!(dxpedition_r5_to_report(31), 32);
        assert_eq!(dxpedition_report_to_r5(-8), 11);
        assert_eq!(dxpedition_report_to_r5(-7), 11, "odd report quantizes");
        assert_eq!(dxpedition_report_to_r5(-9), 10);
        assert_eq!(dxpedition_report_to_r5(1), 15);
        assert_eq!(dxpedition_report_to_r5(-30), 0);
        assert_eq!(dxpedition_report_to_r5(-31), 0, "Fortran truncation");
        assert_eq!(dxpedition_report_to_r5(-50), 0, "saturates low");
        assert_eq!(dxpedition_report_to_r5(32), 31);
        assert_eq!(dxpedition_report_to_r5(33), 31, "saturates high");
        assert_eq!(dxpedition_report_to_r5(i8::MAX), 31);
        assert_eq!(dxpedition_report_to_r5(i8::MIN), 0);

        let parser = MessageParser::new();
        for (r5, text) in [(0, "-30"), (15, "+00"), (31, "+32")] {
            let msg = parser
                .parse_payload(&dxpedition_payload(10_214_965, 12_751_800, 201, r5))
                .unwrap();
            assert!(msg.text.unwrap().ends_with(text), "r5={r5}");
        }
    }

    #[test]
    fn dxpedition_invalid_hound_tokens_are_rejected() {
        let parser = MessageParser::new();
        // n28 = 2 is CQ, 0 is DE, 1 is QRZ: never a Hound.
        for bad in [0u32, 1, 2, 1000] {
            assert!(parser
                .parse_payload(&dxpedition_payload(bad, 12_751_800, 201, 11))
                .is_err());
            assert!(parser
                .parse_payload(&dxpedition_payload(10_214_965, bad, 201, 11))
                .is_err());
        }
    }

    #[test]
    fn dxpedition_frames_stay_implausible_without_hound_context() {
        let mut parser = MessageParser::new();
        parser.add_callsign("KH1/KH7Z");
        let msg = parser
            .parse_payload(&dxpedition_bits(DXPEDITION_REFERENCE_BITS))
            .unwrap();
        assert!(!msg.is_plausible());
    }
}

/// hb-247: tests for the decode-origin ordinal stamping helper.
#[cfg(test)]
mod decode_origin_tests {
    use super::*;

    fn fresh_message() -> DecodedMessage {
        DecodedMessage::new(Ft8Message::default(), -10.0, 1.0, 1500.0, 0.0)
    }

    #[test]
    fn stamp_decode_origin_sets_when_absent() {
        let mut d = fresh_message();
        assert!(d.confidence_features.is_none());
        d.stamp_decode_origin(3);
        assert_eq!(
            d.confidence_features
                .expect("stamping must create features when absent")
                .decode_origin,
            Some(3)
        );
    }

    #[test]
    fn stamp_decode_origin_does_not_overwrite() {
        let mut d = fresh_message();
        d.stamp_decode_origin(0);
        d.stamp_decode_origin(3);
        assert_eq!(
            d.confidence_features.unwrap().decode_origin,
            Some(0),
            "first stamp wins — later aggregation passes must not overwrite provenance"
        );
    }

    #[test]
    fn stamp_decode_origin_preserves_existing_features() {
        let mut d = fresh_message();
        d.confidence_features = Some(ConfidenceFeatures {
            bp_iterations_used: Some(7),
            osd_depth_used: None,
            nharderrs: None,
            min_llr_magnitude: None,
            decode_origin: None,
        });
        d.stamp_decode_origin(1);
        let cf = d.confidence_features.unwrap();
        assert_eq!(cf.bp_iterations_used, Some(7));
        assert_eq!(cf.decode_origin, Some(1));
    }

    #[test]
    fn confidence_features_default_has_no_decode_origin() {
        assert!(ConfidenceFeatures::default().decode_origin.is_none());
    }
}
