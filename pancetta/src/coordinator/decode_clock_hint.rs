//! PAN-578 / I51: display-only clock or audio-delay evidence from live FT8 decodes.
//! This table cannot change the clock, slot timing, or transmit gate.
//! Native AP decodes without confidence telemetry can read one symbol (0.16 s)
//! low because origin detection uses `confidence_features.is_none()`. The
//! per-station and cross-station medians reduce that uncertainty.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pancetta_core::slot_clock::ClockEvent;
use pancetta_ft8::{DecodedMessage, Protocol};
use tokio::sync::watch;

const HINT_WINDOW: Duration = Duration::from_secs(300);
const HINT_MIN_STATIONS: usize = 8;
const HINT_RAISE_S: f64 = 0.6;
const HINT_CLEAR_S: f64 = 0.5;
const FT8_TX_START_S: f64 = 0.5;
const FT8_SYMBOL_PERIOD_S: f64 = 0.16;
const MAX_SIGHTINGS_PER_STATION: usize = 16;
const MAX_STATIONS: usize = 512;

pub(crate) type SharedDecodeClockHint = Arc<Mutex<DecodeClockHint>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowContext {
    pub dial_hz: u64,
    pub protocol: Protocol,
    pub audio_input_generation: u64,
    pub clock_epoch: u64,
}

pub(crate) fn window_context(
    dial_hz: u64,
    protocol: Protocol,
    audio_input_generation: &AtomicU64,
    clock_events: &watch::Receiver<Option<ClockEvent>>,
) -> WindowContext {
    WindowContext {
        dial_hz,
        protocol,
        audio_input_generation: audio_input_generation.load(Ordering::Acquire),
        clock_epoch: clock_events
            .borrow()
            .as_ref()
            .map_or(0, |event| event.epoch),
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ClockHintEstimate {
    pub offset_s: f64,
    pub stations: usize,
}

/// Pancetta's corrected DT is relative to the slot boundary. Native decodes
/// include the 0.5 s FT8 start; ft8_lib adds one 0.16 s symbol as well.
pub(crate) fn wsjtx_scale_dt_s(decode: &DecodedMessage) -> f64 {
    decode.time_offset
        - FT8_TX_START_S
        - if decode.confidence_features.is_none() {
            FT8_SYMBOL_PERIOD_S
        } else {
            0.0
        }
}

fn station_key(decode: &DecodedMessage) -> Option<String> {
    if decode.via_cross_sequence_a7 {
        return None;
    }
    let call = decode.message.from_callsign.as_deref()?.trim();
    let call = call.strip_prefix('<').unwrap_or(call);
    let call = call.strip_suffix('>').unwrap_or(call);
    if call.is_empty() || call == "..." {
        None
    } else {
        Some(call.to_ascii_uppercase())
    }
}

#[derive(Default)]
pub(crate) struct DecodeClockHint {
    stations: HashMap<String, VecDeque<(Instant, f64)>>,
    context: Option<WindowContext>,
    raised: bool,
}

impl DecodeClockHint {
    pub(crate) fn observe_window(
        &mut self,
        ctx: WindowContext,
        decodes: &[DecodedMessage],
        now: Instant,
    ) {
        let reset = self.context.is_some_and(|old| {
            old.protocol != ctx.protocol
                || super::is_band_change(old.dial_hz, ctx.dial_hz)
                || old.audio_input_generation != ctx.audio_input_generation
                || old.clock_epoch != ctx.clock_epoch
        });
        if reset {
            self.clear();
        }
        self.context = Some(ctx);
        if reset || ctx.protocol != Protocol::Ft8 {
            return;
        }
        for decode in decodes {
            if let Some(station) = station_key(decode) {
                self.record_sighting(&station, wsjtx_scale_dt_s(decode), now);
            }
        }
    }

    pub(crate) fn record_sighting(&mut self, station: &str, dt_s: f64, now: Instant) {
        if !dt_s.is_finite() || station.is_empty() {
            return;
        }
        self.prune(now);
        if !self.stations.contains_key(station) && self.stations.len() == MAX_STATIONS {
            if let Some(oldest) = self
                .stations
                .iter()
                .min_by_key(|(_, values)| values.back().map(|(t, _)| *t))
                .map(|(key, _)| key.clone())
            {
                self.stations.remove(&oldest);
            }
        }
        let values = self.stations.entry(station.to_owned()).or_default();
        values.push_back((now, dt_s));
        if values.len() > MAX_SIGHTINGS_PER_STATION {
            values.pop_front();
        }
    }

    fn prune(&mut self, now: Instant) {
        self.stations.retain(|_, values| {
            while values
                .front()
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) > HINT_WINDOW)
            {
                values.pop_front();
            }
            !values.is_empty()
        });
    }

    pub(crate) fn evaluate(&mut self, now: Instant) -> Option<ClockHintEstimate> {
        self.prune(now);
        if self.stations.len() < HINT_MIN_STATIONS {
            self.raised = false;
            return None;
        }
        let medians: Vec<f64> = self
            .stations
            .values()
            .filter_map(|values| median(values.iter().map(|(_, dt)| *dt).collect()))
            .collect();
        let offset_s = median(medians)?;
        if offset_s.abs()
            <= if self.raised {
                HINT_CLEAR_S
            } else {
                HINT_RAISE_S
            }
        {
            self.raised = false;
            return None;
        }
        self.raised = true;
        Some(ClockHintEstimate {
            offset_s,
            stations: self.stations.len(),
        })
    }

    pub(crate) fn clear(&mut self) {
        self.stations.clear();
        self.raised = false;
    }
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    })
}

#[cfg(test)]
#[path = "decode_clock_hint/tests/scenario_tests.rs"]
mod scenario_tests;

#[cfg(test)]
#[path = "decode_clock_hint/tests/conversion_tests.rs"]
mod conversion_tests;
#[cfg(test)]
#[path = "decode_clock_hint/tests/display_only_guard_tests.rs"]
mod display_only_guard_tests;
#[cfg(test)]
#[path = "decode_clock_hint/tests/reset_tests.rs"]
mod reset_tests;

#[cfg(test)]
#[path = "decode_clock_hint/tests/known_timing_tests.rs"]
mod known_timing_tests;

#[cfg(test)]
#[path = "decode_clock_hint/tests/replay_gate_tests.rs"]
mod replay_gate_tests;

#[cfg(test)]
#[path = "decode_clock_hint/tests/audio_recovery_reset_tests.rs"]
mod audio_recovery_reset_tests;
