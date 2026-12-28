//! Bounds and per-peer pacing for remote rig retunes (PAN-613).
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use pancetta_config::{BandPlanConfig, FrequencyConfig};

pub(super) const RETUNE_BURST: u32 = 2;
pub(super) const RETUNE_REFILL: Duration =
    Duration::from_millis(pancetta_core::types::band::FREQ_COMMAND_SETTLE_MS);

#[derive(Debug, Clone)]
pub(super) struct RetuneLimits {
    min_hz: u64,
    max_hz: u64,
    band_plan: BandPlanConfig,
}

impl RetuneLimits {
    pub(super) fn from_config(freq: &FrequencyConfig) -> Self {
        Self {
            // Zero denotes simplex and is never a usable RX or split TX dial.
            min_hz: freq.limits.min_frequency.max(1),
            max_hz: freq.limits.max_frequency,
            band_plan: freq.band_plan.clone(),
        }
    }

    pub(super) fn usable_dial(&self, what: &str, hz: f64) -> Result<u64, String> {
        if !hz.is_finite() || hz.fract() != 0.0 {
            return Err(format!("{what} {hz} Hz is not a whole number of hertz"));
        }
        if hz < self.min_hz as f64 || hz > self.max_hz as f64 || hz >= u64::MAX as f64 {
            return Err(format!(
                "{what} {hz} Hz is outside this station's tunable range ({}-{} Hz)",
                self.min_hz, self.max_hz
            ));
        }
        Ok(hz as u64)
    }

    pub(super) fn usable_split_tx(&self, hz: f64) -> Result<u64, String> {
        let tx = self.usable_dial("TX frequency", hz)?;
        if pancetta_tui::app::tx_rf_out_of_band_plan(tx, &self.band_plan) {
            return Err(format!(
                "TX frequency {tx} Hz is outside the configured amateur band plan"
            ));
        }
        Ok(tx)
    }
}

impl Default for RetuneLimits {
    fn default() -> Self {
        Self::from_config(&FrequencyConfig::default())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RetuneVerdict {
    Allowed,
    Limited {
        retry_after: Duration,
        first_in_run: bool,
    },
}

#[derive(Debug, Default)]
struct RetuneBucket {
    tat: Option<Instant>,
    refused_in_run: u32,
}

impl RetuneBucket {
    fn take(&mut self, now: Instant) -> RetuneVerdict {
        let tau = RETUNE_REFILL * (RETUNE_BURST - 1);
        let tat = self.tat.map_or(now, |t| t.max(now));
        let ahead = tat.saturating_duration_since(now);
        if ahead > tau {
            self.refused_in_run = self.refused_in_run.saturating_add(1);
            return RetuneVerdict::Limited {
                retry_after: ahead - tau,
                first_in_run: self.refused_in_run == 1,
            };
        }
        self.tat = Some(tat + RETUNE_REFILL);
        self.refused_in_run = 0;
        RetuneVerdict::Allowed
    }
}

#[derive(Debug, Default)]
pub(super) struct RetuneThrottle {
    buckets: HashMap<String, RetuneBucket>,
}

impl RetuneThrottle {
    pub(super) fn take(&mut self, peer: &str, now: Instant) -> RetuneVerdict {
        self.buckets.entry(peer.to_owned()).or_default().take(now)
    }

    pub(super) fn retain_admitted(&mut self, admitted: &HashSet<String>) {
        self.buckets.retain(|peer, _| admitted.contains(peer));
    }

    #[cfg(test)]
    pub(super) fn tracks(&self, peer: &str) -> bool {
        self.buckets.contains_key(peer)
    }
}
