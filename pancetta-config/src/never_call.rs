//! Stations pancetta never calls or answers (PAN-565).
use crate::{ConfigError, ConfigResult, ConfigSection, WatchlistConfig};
use pancetta_core::never_call::{normalize_entry, NeverCallList};
use serde::{Deserialize, Deserializer, Serialize};

/// `[never_call]`: stations, or prefixes ending in `*`, that pancetta never
/// calls or answers. An exact call also covers its portable forms. A contact
/// the station has already answered finishes. Default: empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NeverCallConfig {
    /// Entries, trimmed and uppercased on load (`DL1ABC`, `X9*`).
    #[serde(deserialize_with = "deserialize_calls")]
    pub calls: Vec<String>,
}

/// Trim and uppercase every entry as it loads, so the running config and
/// the matcher agree. Shape errors are left for validation to name.
fn deserialize_calls<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Vec::<String>::deserialize(deserializer)?;
    Ok(raw.into_iter().map(|c| c.trim().to_uppercase()).collect())
}

impl NeverCallConfig {
    /// The matcher for this section's entries.
    pub fn list(&self) -> NeverCallList {
        NeverCallList::from_entries(&self.calls)
    }

    /// One warning per `[watchlist] pinned` call that is also on this list:
    /// never-call wins, so pancetta alerts on it but never calls it.
    pub fn watchlist_overlap_warnings(&self, watchlist: &WatchlistConfig) -> Vec<String> {
        let list = self.list();
        if list.is_empty() {
            return Vec::new();
        }
        watchlist
            .pinned
            .iter()
            .filter_map(|pinned| {
                let call = pinned.trim().to_uppercase();
                let entry = list.covering_entry(&call)?;
                Some(if entry == call {
                    format!(
                        "[never_call] {call} is also pinned in [watchlist]: never-call wins, \
                         so pancetta alerts on it but never calls it"
                    )
                } else {
                    format!(
                        "[never_call] {call} is also pinned in [watchlist] (matched by {entry}): \
                         never-call wins, so pancetta alerts on it but never calls it"
                    )
                })
            })
            .collect()
    }

    /// The pinned calls that are also covered by this list, in pinned order.
    pub fn watchlist_overlap(&self, watchlist: &WatchlistConfig) -> Vec<String> {
        let list = self.list();
        watchlist
            .pinned
            .iter()
            .map(|p| p.trim().to_uppercase())
            .filter(|call| list.covering_entry(call).is_some())
            .collect()
    }
}

impl ConfigSection for NeverCallConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        for entry in &self.calls {
            if normalize_entry(entry).is_err() {
                return Err(ConfigError::InvalidValue {
                    field: "never_call.calls".into(),
                    value: entry.clone(),
                });
            }
        }
        Ok(())
    }
    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

#[cfg(test)]
#[path = "never_call/tests/never_call_config_tests.rs"]
mod never_call_config_tests;
