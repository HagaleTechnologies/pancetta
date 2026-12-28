//! PAN-574: read-only logbook counts for `pancetta stats`.
//! Entities come from the bundled DXCC table. Confirmations are QSL or LoTW Y/V.

use crate::adif::{AdifParse, AdifProcessor, AdifQso};
use crate::adif_export::{read_qsos, ExportFilter};
use crate::adif_import::{band_of, UnreadableRecord};
use crate::async_database::is_confirmed_qsl_value;
use pancetta_core::dxcc::{
    canonical_entity, entity_for_callsign, is_us_related_entity, normalize_us_state,
};
use pancetta_core::gridsquare::GridSquare;
use pancetta_core::Band;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Count {
    pub worked: usize,
    pub confirmed: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub qsos: usize,
    pub calls: usize,
    pub entities: Count,
    pub grids: Count,
    pub states: Count,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BandTally {
    pub band: String,
    #[serde(flatten)]
    pub tally: Tally,
}

#[derive(Debug, Default, Serialize)]
pub struct LogStats {
    pub since: Option<jiff::civil::Date>,
    #[serde(serialize_with = "count_of")]
    pub unreadable: Vec<UnreadableRecord>,
    pub total: Tally,
    pub unknown_band_qsos: usize,
    pub bands: Vec<BandTally>,
}

fn count_of<S: serde::Serializer>(
    items: &[UnreadableRecord],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(items.len() as u64)
}

#[derive(Default)]
struct Seen {
    qsos: usize,
    calls: BTreeSet<String>,
    entities: BTreeMap<String, bool>,
    grids: BTreeMap<String, bool>,
    states: BTreeMap<String, bool>,
}

impl Seen {
    fn add(&mut self, q: &AdifQso) {
        self.qsos += 1;
        let call = q.call.trim().to_uppercase();
        self.calls.insert(call.clone());
        let confirmed = q.qsl_rcvd.as_deref().is_some_and(is_confirmed_qsl_value)
            || q.additional_fields
                .get("LOTW_QSL_RCVD")
                .is_some_and(|v| is_confirmed_qsl_value(v));
        let entity = entity_for_callsign(&call).map(canonical_entity);
        if let Some(entity) = entity {
            *self.entities.entry(entity.to_string()).or_default() |= confirmed;
            if is_us_related_entity(entity) {
                if let Some(state) = q.state.as_deref().and_then(normalize_us_state) {
                    *self.states.entry(state.to_string()).or_default() |= confirmed;
                }
            }
        }
        if let Some(grid) = q.gridsquare.as_deref().filter(|g| g.len() >= 4) {
            if GridSquare::new(grid).is_ok() {
                *self
                    .grids
                    .entry(grid[..4].to_ascii_uppercase())
                    .or_default() |= confirmed;
            }
        }
    }

    fn tally(&self) -> Tally {
        fn count(map: &BTreeMap<String, bool>) -> Count {
            Count {
                worked: map.len(),
                confirmed: map.values().filter(|v| **v).count(),
            }
        }
        Tally {
            qsos: self.qsos,
            calls: self.calls.len(),
            entities: count(&self.entities),
            grids: count(&self.grids),
            states: count(&self.states),
        }
    }
}

pub fn log_stats(
    processor: &AdifProcessor,
    parsed: &AdifParse,
    since: Option<jiff::civil::Date>,
) -> LogStats {
    let (qsos, unreadable) = read_qsos(processor, parsed);
    let filter = ExportFilter {
        since,
        ..Default::default()
    };
    let mut total = Seen::default();
    let mut bands: BTreeMap<(usize, String), Seen> = BTreeMap::new();
    let mut unknown_band_qsos = 0;
    for q in qsos.iter().filter(|q| filter.matches(q)) {
        total.add(q);
        if let Some(band) = band_of(q) {
            let band = band.to_ascii_lowercase();
            let order = Band::all()
                .iter()
                .position(|b| b.to_string().eq_ignore_ascii_case(&band))
                .unwrap_or(usize::MAX);
            bands.entry((order, band)).or_default().add(q);
        } else {
            unknown_band_qsos += 1;
        }
    }
    LogStats {
        since,
        unreadable,
        total: total.tally(),
        unknown_band_qsos,
        bands: bands
            .into_iter()
            .map(|((_, band), seen)| BandTally {
                band,
                tally: seen.tally(),
            })
            .collect(),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl LogStats {
    pub fn text_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(date) = self.since {
            lines.push(format!("Since: {date}"));
        }
        for row in &self.bands {
            let t = &row.tally;
            lines.push(format!(
                "{}: {}, {}, {} ({} confirmed), {} ({} confirmed), {} ({} confirmed)",
                row.band,
                plural(t.qsos, "QSO", "QSOs"),
                plural(t.calls, "call", "calls"),
                plural(t.entities.worked, "entity", "entities"),
                t.entities.confirmed,
                plural(t.grids.worked, "grid", "grids"),
                t.grids.confirmed,
                plural(t.states.worked, "state", "states"),
                t.states.confirmed
            ));
        }
        if self.unknown_band_qsos > 0 {
            lines.push(format!(
                "{} {} no known band; counted in the total only.",
                plural(self.unknown_band_qsos, "QSO", "QSOs"),
                if self.unknown_band_qsos == 1 {
                    "has"
                } else {
                    "have"
                }
            ));
        }
        lines.push(format!(
            "Total: {}, {}",
            plural(self.total.qsos, "QSO", "QSOs"),
            plural(self.total.calls, "call", "calls")
        ));
        for (name, count) in [
            ("Entities", self.total.entities),
            ("Grids", self.total.grids),
            ("States", self.total.states),
        ] {
            lines.push(format!(
                "{name}: {} worked, {} confirmed",
                count.worked, count.confirmed
            ));
        }
        lines
    }
}

#[cfg(test)]
#[path = "statistics/tests/log_stats_tests.rs"]
mod log_stats_tests;
