//! PAN-569: the "heard by" model. Which stations PSKReporter says heard our
//! signal, as the coordinator's heard-by task last saw them.
//!
//! Display only (I46): nothing here feeds scoring, power, band or offset
//! choice, or any autonomous decision. The coordinator relays a
//! [`HeardBySnapshot`] over `TuiMessage::HeardBy`; this module turns it into
//! the rows, status line and TX-strip summary the renderer draws. Remote text
//! is the receiver callsign alone, and [`sanitize_receiver_callsign`] checks
//! it again here before anything is stored or drawn.
use pancetta_core::time::UtcTimestamp;
use pancetta_core::Band;

/// Reports older than this, at draw time, are dropped from the list and the
/// summary.
pub const HEARD_BY_WINDOW_SECS: i64 = 1800;

/// Longest receiver callsign kept.
pub const RECEIVER_CALLSIGN_MAX: usize = 20;

/// Status-line and strip text for a failed query.
pub const UNAVAILABLE_TEXT: &str = "PSKReporter unavailable";

/// One station that reported our signal.
#[derive(Debug, Clone, PartialEq)]
pub struct HeardByRow {
    /// Receiver callsign, already checked by [`sanitize_receiver_callsign`].
    pub callsign: String,
    /// The SNR the receiver measured, in dB, when it sent one.
    pub snr_db: Option<i32>,
    /// Great-circle distance from our grid, when both grids are known.
    pub distance_km: Option<u32>,
    /// The RF frequency the receiver heard us on.
    pub frequency_hz: u64,
    /// When the receiver heard us.
    pub heard_at: UtcTimestamp,
}

/// The last reply the coordinator received.
#[derive(Debug, Clone, PartialEq)]
pub struct HeardByReply {
    /// When the query that produced this reply was answered.
    pub checked_at: UtcTimestamp,
    /// At most 500 rows, one per receiver and band.
    pub rows: Vec<HeardByRow>,
    /// Distinct (receiver, band) reports in the reply before the 500-row cap.
    pub total: usize,
}

/// What the coordinator knows about who hears us.
#[derive(Debug, Clone, PartialEq)]
pub struct HeardBySnapshot {
    /// The last successful reply, kept across failures.
    pub last_good: Option<HeardByReply>,
    /// Set when the last attempt failed; cleared by the next good reply.
    pub unavailable_since: Option<UtcTimestamp>,
    /// Whether pancetta keyed up within the last 30 minutes.
    pub transmitted_recently: bool,
}

/// Trim, upper-case and accept 1-20 characters of `A-Z`, `0-9`, `/` and
/// `-`. Anything else drops the record: stripping would invent a callsign
/// (`EVIL\u{1b}[31m` would become `EVIL31M`). The same rule as
/// `pancetta_dx::pskreporter::heard_by::sanitize_receiver_callsign`,
/// repeated here because neither crate depends on the other.
pub fn sanitize_receiver_callsign(raw: &str) -> Option<String> {
    let call = raw.trim().to_ascii_uppercase();
    if call.is_empty() || call.chars().count() > RECEIVER_CALLSIGN_MAX {
        return None;
    }
    if call
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '/' || c == '-')
    {
        Some(call)
    } else {
        None
    }
}

/// Seconds from `earlier` to `now`; a future `earlier` counts as 0.
fn age_secs(earlier: UtcTimestamp, now: UtcTimestamp) -> i64 {
    now.duration_since(earlier).as_secs().max(0)
}

fn in_window(row: &HeardByRow, now: UtcTimestamp) -> bool {
    age_secs(row.heard_at, now) <= HEARD_BY_WINDOW_SECS
}

/// Whole km with a comma separator (`10,354 km`), or `—`.
pub fn format_km(distance_km: Option<u32>) -> String {
    let Some(km) = distance_km else {
        return "—".to_string();
    };
    let digits = km.to_string();
    let mut out = String::with_capacity(digits.len() + 4);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(" km");
    out
}

/// `<1 min` under 60 s (a future time included), else `{n} min`.
pub fn format_age(heard_at: UtcTimestamp, now: UtcTimestamp) -> String {
    let secs = age_secs(heard_at, now);
    if secs < 60 {
        "<1 min".to_string()
    } else {
        format!("{} min", secs / 60)
    }
}

/// `just now` under 60 s, else `{n} min ago`.
fn format_checked_age(checked_at: UtcTimestamp, now: UtcTimestamp) -> String {
    let secs = age_secs(checked_at, now);
    if secs < 60 {
        "just now".to_string()
    } else {
        format!("{} min ago", secs / 60)
    }
}

/// The SNR column: integer dB, or `—`.
pub fn format_snr(snr_db: Option<i32>) -> String {
    snr_db.map_or_else(|| "—".to_string(), |s| s.to_string())
}

/// The list header, in the row layout.
pub fn header_line() -> String {
    format!(
        " {:<20}  {:>4}  {:>10}  {:>7}",
        "Call", "SNR", "Distance", "Heard"
    )
}

/// One list row: ` {call:<20}  {snr:>4}  {distance:>10}  {age:>7}`.
pub fn row_line(row: &HeardByRow, now: UtcTimestamp) -> String {
    format!(
        " {:<20}  {:>4}  {:>10}  {:>7}",
        row.callsign,
        format_snr(row.snr_db),
        format_km(row.distance_km),
        format_age(row.heard_at, now)
    )
}

/// The rows to draw: in the window, on the dial band, farthest first.
#[derive(Debug, Clone, PartialEq)]
pub struct HeardByView {
    /// Rows heard within 30 minutes on the dial band (every band when the
    /// dial is unknown), by distance descending, unknown distance last,
    /// then newest, then callsign.
    pub rows_on_band: Vec<HeardByRow>,
    /// Rows within 30 minutes on another band. Always 0 for an unknown dial.
    pub other_band_count: usize,
    /// The dial band's name (`20m`), `None` when the dial is unknown.
    pub band_name: Option<&'static str>,
}

impl HeardByView {
    /// Build the list from the last good reply. Fails open on an unknown
    /// dial, the way I26 treats decodes: every band is listed.
    pub fn build(snapshot: &HeardBySnapshot, dial_hz: Option<u64>, now: UtcTimestamp) -> Self {
        let dial_band = dial_hz.and_then(Band::from_frequency);
        let mut rows_on_band = Vec::new();
        let mut other_band_count = 0;
        if let Some(reply) = &snapshot.last_good {
            for row in reply.rows.iter().filter(|r| in_window(r, now)) {
                match dial_band {
                    Some(band) if Band::from_frequency(row.frequency_hz) != Some(band) => {
                        other_band_count += 1;
                    }
                    _ => rows_on_band.push(row.clone()),
                }
            }
        }
        sort_rows(&mut rows_on_band);
        Self {
            rows_on_band,
            other_band_count,
            band_name: dial_band.map(|b| b.name()),
        }
    }
}

/// Distance descending, unknown distance last, then newest, then callsign.
pub fn sort_rows(rows: &mut [HeardByRow]) {
    rows.sort_by(|a, b| {
        let by_distance = match (a.distance_km, b.distance_km) {
            (Some(x), Some(y)) => y.cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        by_distance
            .then_with(|| b.heard_at.cmp(&a.heard_at))
            .then_with(|| a.callsign.cmp(&b.callsign))
    });
}

/// The text shown while heard-by is off (no snapshot ever received).
pub const OFF_TEXT: [&str; 6] = [
    "Heard-by is off. To see who hears you, set",
    "  [network.psk_reporter.heard_by]",
    "  enabled = true",
    "and restart. pancetta then sends your callsign (and nothing else) to",
    "retrieve.pskreporter.info, at most once every 5 minutes, and only",
    "within 30 minutes of a transmission.",
];

/// The status line (one or two lines; six for the off text) for every
/// state in the PAN-569 design table. `band_name` comes from
/// [`HeardByView::build`]; `None` leaves the ` · {band}` part out.
pub fn status_line(
    snapshot: Option<&HeardBySnapshot>,
    band_name: Option<&str>,
    now: UtcTimestamp,
) -> Vec<String> {
    let Some(snapshot) = snapshot else {
        return OFF_TEXT.iter().map(|s| (*s).to_string()).collect();
    };
    if snapshot.unavailable_since.is_some() {
        return vec![match &snapshot.last_good {
            Some(reply) => format!(
                "{UNAVAILABLE_TEXT} · showing the reply from {} ({} UTC)",
                format_checked_age(reply.checked_at, now),
                reply.checked_at.strftime("%H:%M")
            ),
            None => format!("{UNAVAILABLE_TEXT} · no reports yet"),
        }];
    }
    match &snapshot.last_good {
        Some(reply) => {
            let band = band_name.map(|b| format!(" · {b}")).unwrap_or_default();
            let tail = if snapshot.transmitted_recently {
                "last 30 min"
            } else {
                "paused until you transmit"
            };
            vec![format!(
                "Checked {} ({} UTC){band} · {tail}",
                format_checked_age(reply.checked_at, now),
                reply.checked_at.strftime("%H:%M")
            )]
        }
        None if snapshot.transmitted_recently => {
            vec![
                "Waiting for the first PSKReporter reply (at most one query per 5 min)."
                    .to_string(),
            ]
        }
        None => vec![
            "No transmission in the last 30 min, so pancetta has not asked".to_string(),
            "PSKReporter. Transmit, then open this view again.".to_string(),
        ],
    }
}

/// The list's empty-state line.
pub fn empty_line(band_name: Option<&str>) -> String {
    match band_name {
        Some(band) => format!("Nobody has reported your signal on {band} in the last 30 min."),
        None => "Nobody has reported your signal in the last 30 min.".to_string(),
    }
}

/// The footer on the box's last inner row.
pub fn footer_line(other_band_count: usize) -> String {
    if other_band_count > 0 {
        format!(" +{other_band_count} on other bands · reports from pskreporter.info, display only")
    } else {
        " Reports from pskreporter.info. Display only: nothing here changes TX.".to_string()
    }
}

/// The TX-strip summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripSummary {
    /// `heard by N, best X km`, `heard by N`, or `PSKReporter unavailable`.
    pub text: String,
    /// Drawn in the `warning` token when true, else `info`.
    pub unavailable: bool,
}

/// The one-line TX-strip summary, or `None` when the strip should show
/// nothing: heard-by off, no reply yet, or no transmission in 30 minutes
/// and no report in the window left. Counts distinct receivers on the dial
/// band (every band for an unknown dial) heard within 30 minutes.
pub fn summary(
    snapshot: Option<&HeardBySnapshot>,
    dial_hz: Option<u64>,
    now: UtcTimestamp,
) -> Option<StripSummary> {
    let snapshot = snapshot?;
    if snapshot.unavailable_since.is_some() && snapshot.transmitted_recently {
        return Some(StripSummary {
            text: UNAVAILABLE_TEXT.to_string(),
            unavailable: true,
        });
    }
    snapshot.last_good.as_ref()?;
    let view = HeardByView::build(snapshot, dial_hz, now);
    if !snapshot.transmitted_recently && view.rows_on_band.is_empty() {
        return None;
    }
    let mut calls: Vec<&str> = view
        .rows_on_band
        .iter()
        .map(|r| r.callsign.as_str())
        .collect();
    calls.sort_unstable();
    calls.dedup();
    let best = view.rows_on_band.iter().filter_map(|r| r.distance_km).max();
    let text = match best {
        Some(km) => format!("heard by {}, best {}", calls.len(), format_km(Some(km))),
        None => format!("heard by {}", calls.len()),
    };
    Some(StripSummary {
        text,
        unavailable: false,
    })
}

#[cfg(test)]
#[path = "heard_by/tests/heard_by_model_tests.rs"]
mod heard_by_model_tests;
