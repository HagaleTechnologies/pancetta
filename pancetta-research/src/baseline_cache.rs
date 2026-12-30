//! Shared schema for the jt9 baseline decode cache (`research/baselines/<mode>/<sha>.json`),
//! parsed by `jt9_output` and written by `bin/baseline.rs` and read by `bin/eval.rs` and [`crate::curated`]'s preflight.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BaselineDecode {
    pub message: String,
    /// jt9 AP and low-confidence tokens (`aN`, `?`), separated since PAN-607.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<String>,
    pub freq_hz: f64,
    pub dt_s: f64,
    pub snr_db: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BaselineCache {
    pub schema_version: u32,
    pub wav_path: String,
    pub wav_sha256: String,
    pub decoder_identity: String,
    pub decodes: Vec<BaselineDecode>,
    pub elapsed_seconds: f64,
}

impl BaselineCache {
    /// Schema 2 stores jt9 annotations apart from message text.
    pub const CURRENT_SCHEMA_VERSION: u32 = 2;

    pub fn is_current(path: &std::path::Path) -> bool {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .is_some_and(|cache| cache.schema_version == Self::CURRENT_SCHEMA_VERSION)
    }
}

#[cfg(test)]
#[path = "baseline_cache/tests/schema_tests.rs"]
mod schema_tests;
