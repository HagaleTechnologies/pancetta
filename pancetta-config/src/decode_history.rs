//! Decode history configuration (PAN-567).
//!
//! Corresponds to the `[decode_history]` section in the TOML config file.
//! The station appends every native decode and every transmitted frame to a
//! monthly WSJT-X style `YYYY-MM-ALL.TXT` file, and deletes files older than
//! the retention period. This is unrelated to
//! `[autonomous].decode_history_cycles`, which sizes an in-memory window.

use crate::{ConfigResult, ConfigSection};
use serde::{Deserialize, Serialize};

/// Decode history settings. All three keys are restart-required.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecodeHistoryConfig {
    /// Append every decode and every transmitted frame to a monthly WSJT-X
    /// style ALL.TXT file. `false` writes nothing and deletes nothing.
    pub enabled: bool,
    /// Directory for the `YYYY-MM-ALL.TXT` files. A relative path is inside
    /// the data directory, an absolute path is used as is, and `~/` means
    /// the home directory. Must not be blank.
    pub directory: String,
    /// Delete history files more than this many months older than the
    /// current UTC month, at startup and at each new UTC month. `0` keeps
    /// every file.
    pub retention_months: u32,
}

impl Default for DecodeHistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            directory: "history".into(),
            retention_months: 12,
        }
    }
}

impl ConfigSection for DecodeHistoryConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        if self.directory.trim().is_empty() {
            return Err(crate::ConfigError::Validation(
                "decode_history.directory must not be blank".into(),
            ));
        }
        Ok(())
    }

    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

#[cfg(test)]
#[path = "decode_history/tests/section_tests.rs"]
mod section_tests;
