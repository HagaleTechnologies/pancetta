//! Never-call list matcher (PAN-565).
//!
//! One matcher decides whether a station is on the operator's never-call
//! list. Every path that can open a contact (the autonomous pounce, the
//! automatic answer, manual and remote calls, the `CallingCq` latch and the
//! rearm pass) asks it, so the rule lives in exactly one place.
//!
//! Entries come in two shapes:
//!   - an exact call (`DL1ABC`), matched through
//!     [`callsigns_match`](crate::callsign::callsigns_match), so it also covers
//!     the portable forms `DL1ABC/P` and `W1/DL1ABC` and the resolved hash
//!     render `<DL1ABC>`;
//!   - a prefix ending in `*` (`X9*`), which matches when the uppercased call
//!     (after hash resolution) or its base call starts with the prefix.
//!
//! The unresolved hash placeholder `<...>` never matches: it carries no
//! identity. The list only removes transmissions; it never relaxes a gate.

use std::fmt;
use std::sync::{Arc, RwLock};

use crate::callsign::{base_callsign, callsigns_match, resolve_hash_render};

/// The entry reported when the shared list's lock is poisoned. A poisoned
/// lock fails closed: every call is treated as listed.
pub const UNAVAILABLE_ENTRY: &str = "(never-call list unavailable)";

/// A never-call match: the entry that covered the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeverCallHit {
    /// The list entry that matched, as stored (`DL1ABC` or `X9*`).
    pub entry: String,
}

/// Why a raw entry is not a valid never-call entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeverCallEntryError {
    /// The entry as given, trimmed.
    pub entry: String,
}

impl fmt::Display for NeverCallEntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Not a callsign or prefix*: {} (a * may only end the entry)",
            self.entry
        )
    }
}

impl std::error::Error for NeverCallEntryError {}

/// Normalize one raw entry: trim, uppercase, and check its shape.
///
/// Letters, digits and `/` are allowed, plus one `*` at the end. An empty
/// entry, a bare `*`, a `*` anywhere but the end, or any other character is
/// rejected.
pub fn normalize_entry(raw: &str) -> Result<String, NeverCallEntryError> {
    let upper = raw.trim().to_uppercase();
    let err = || NeverCallEntryError {
        entry: raw.trim().to_string(),
    };
    let body = upper.strip_suffix('*').unwrap_or(&upper);
    if body.is_empty() {
        return Err(err());
    }
    if !body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'/') {
        return Err(err());
    }
    Ok(upper)
}

/// The never-call list: normalized entries, in insertion order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NeverCallList {
    entries: Vec<String>,
}

impl NeverCallList {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a list from raw entries, normalizing each. Malformed entries
    /// are skipped here; config validation rejects them before this runs.
    pub fn from_entries<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut list = Self::new();
        for raw in entries {
            if let Ok(entry) = normalize_entry(raw.as_ref()) {
                list.insert_normalized(entry);
            }
        }
        list
    }

    /// The entries, in insertion order.
    pub fn entries(&self) -> Vec<String> {
        self.entries.clone()
    }

    /// True when the list has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Add one raw entry. Returns `Ok(true)` when it was added and
    /// `Ok(false)` when it was already present.
    pub fn insert(&mut self, raw: &str) -> Result<bool, NeverCallEntryError> {
        let entry = normalize_entry(raw)?;
        Ok(self.insert_normalized(entry))
    }

    fn insert_normalized(&mut self, entry: String) -> bool {
        if self.entries.contains(&entry) {
            return false;
        }
        self.entries.push(entry);
        true
    }

    /// Remove one entry, matched exactly after normalization. Returns true
    /// when an entry was removed.
    pub fn remove(&mut self, raw: &str) -> bool {
        let Ok(entry) = normalize_entry(raw) else {
            return false;
        };
        let before = self.entries.len();
        self.entries.retain(|e| e != &entry);
        self.entries.len() != before
    }

    /// The entry that covers `call`, if any.
    pub fn covering_entry(&self, call: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry_matches(entry, call))
            .map(String::as_str)
    }

    /// Is `call` on the list? Returns the covering entry.
    pub fn check(&self, call: &str) -> Option<NeverCallHit> {
        self.covering_entry(call).map(|entry| NeverCallHit {
            entry: entry.to_string(),
        })
    }
}

/// Does one normalized entry cover `call`?
fn entry_matches(entry: &str, call: &str) -> bool {
    let upper = call.trim().to_uppercase();
    if upper.is_empty() {
        return false;
    }
    match entry.strip_suffix('*') {
        Some(prefix) => {
            let Some(resolved) = resolve_hash_render(&upper) else {
                return false;
            };
            resolved.starts_with(prefix) || base_callsign(resolved).starts_with(prefix)
        }
        None => callsigns_match(entry, &upper),
    }
}

/// The never-call list shared between the coordinator and its components.
pub type SharedNeverCallList = Arc<RwLock<NeverCallList>>;

/// A fresh shared list holding `list`.
pub fn shared(list: NeverCallList) -> SharedNeverCallList {
    Arc::new(RwLock::new(list))
}

/// Check `call` against a shared list. A poisoned lock fails closed and
/// returns a hit whose entry is [`UNAVAILABLE_ENTRY`].
pub fn shared_check(list: &SharedNeverCallList, call: &str) -> Option<NeverCallHit> {
    match list.read() {
        Ok(guard) => guard.check(call),
        Err(_) => Some(NeverCallHit {
            entry: UNAVAILABLE_ENTRY.to_string(),
        }),
    }
}

/// The operator-facing refusal text: `"DL1ABC is on the never-call list"`,
/// plus ` (X9*)` when the covering entry is not the call itself.
pub fn status_text(call: &str, hit: &NeverCallHit) -> String {
    let upper = call.trim().to_uppercase();
    if hit.entry == upper {
        format!("{upper} is on the never-call list")
    } else {
        format!("{upper} is on the never-call list ({})", hit.entry)
    }
}

#[cfg(test)]
#[path = "never_call/tests/matcher_tests.rs"]
mod matcher_tests;
