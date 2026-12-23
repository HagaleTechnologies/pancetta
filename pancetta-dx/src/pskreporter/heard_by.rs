//! Who heard us: a client for PSKReporter's reception-report query
//! interface (PAN-569).
//!
//! [`HeardByClient::query`] asks `retrieve.pskreporter.info` which stations
//! reported our own callsign in the last 30 minutes and parses the XML
//! `receptionReport` elements it answers with
//! (<https://pskreporter.info/pskdev.html>).
//!
//! Rules this client holds itself, so no caller can break them:
//! - **Five-minute floor.** PSKReporter asks for at most one query every
//!   five minutes. The client checks and stamps its last attempt under one
//!   lock before any I/O, and a failed attempt (HTTP error, timeout, parse
//!   failure) starts the floor too. The clock is monotonic, so a wall-clock
//!   step cannot reopen it. No non-test API changes the floor or the clock.
//! - **Callsign only.** The request carries `senderCallsign` and three fixed
//!   flags, nothing else: no email address, no grid, no `appcontact`.
//! - **Bounded, hostile-safe reply.** The body is read through
//!   [`crate::body::text_within`] with a 1 MiB budget. A record whose
//!   receiver callsign fails [`sanitize_receiver_callsign`] is dropped, not
//!   stripped, because quick-xml decodes `&#27;` into a real ESC. Free-text
//!   attributes such as `receiverRegion` are never read. At most
//!   [`MAX_REPORTS`] reports are kept, the newest.
//! - **URL-free errors.** Errors never contain the request URL, the
//!   `senderCallsign` parameter or the callsign.
//!
//! The reports are for display only (invariant I47): nothing in pancetta
//! feeds them to scoring, power or autonomous choices.

use crate::{body, DxError, DxErrorInner, Result};
use pancetta_core::time::UtcTimestamp;
use pancetta_core::Band;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use reqwest::Client;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// PSKReporter's published limit: at most one query every five minutes.
pub const MIN_QUERY_INTERVAL: Duration = Duration::from_secs(300);

/// How far back each query asks for reports (`flowStartSeconds=-1800`).
pub const QUERY_WINDOW_SECS: i64 = 1800;

/// Most bytes read from one reply. An hour of reports for a busy station
/// measured 164 KB, so 1 MiB leaves room without trusting the server.
pub const HEARD_BY_MAX_BODY_BYTES: usize = 1024 * 1024;

/// Most reports kept from one reply, the newest.
pub const MAX_REPORTS: usize = 500;

/// Longest receiver callsign accepted, in characters.
pub const RECEIVER_CALLSIGN_MAX: usize = 20;

/// The reception-report query endpoint.
const BASE_URL: &str = "https://retrieve.pskreporter.info/query";

/// Whole-request timeout of the production client.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Whole-request timeout of the loopback test client.
#[cfg(any(test, feature = "pskreporter-test-support"))]
const MOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// The User-Agent pancetta sends.
const USER_AGENT: &str = concat!("pancetta/", env!("CARGO_PKG_VERSION"));

/// SNR values outside this range are treated as unknown.
const SNR_RANGE_DB: RangeInclusive<i32> = -60..=60;

/// One station that reported our signal.
#[derive(Debug, Clone, PartialEq)]
pub struct HeardByReport {
    /// The receiver's callsign, already checked by
    /// [`sanitize_receiver_callsign`].
    pub receiver_callsign: String,
    /// The receiver's locator as sent (ASCII letters and digits only, at
    /// most 10 characters); its grid validity is not checked here.
    pub receiver_locator: Option<String>,
    /// The frequency the receiver heard us on, in Hz.
    pub frequency_hz: u64,
    /// The SNR the receiver measured, when present and within -60..=60 dB.
    pub snr_db: Option<i32>,
    /// When the receiver heard us (`flowStartSeconds`).
    pub heard_at: UtcTimestamp,
}

/// The parsed reply: one report per receiver and band, newest first.
#[derive(Debug, Clone, PartialEq)]
pub struct HeardByReply {
    /// At most [`MAX_REPORTS`] reports, newest first.
    pub reports: Vec<HeardByReport>,
    /// Distinct valid (receiver, band) reports in the reply, before the cap.
    pub total: usize,
}

/// What one [`HeardByClient::query`] call did.
#[derive(Debug)]
pub enum QueryOutcome {
    /// The query was sent and answered with reception reports.
    Reports(HeardByReply),
    /// Refused without sending: the previous attempt was less than
    /// [`MIN_QUERY_INTERVAL`] ago.
    TooSoon {
        /// How long until the next attempt is allowed.
        retry_in: Duration,
    },
    /// The query was sent and failed (network, HTTP status, size, parse).
    /// The error names no URL and no callsign.
    Unavailable(DxError),
}

/// Trim and upper-case a receiver callsign, then accept it only when it is
/// 1 to [`RECEIVER_CALLSIGN_MAX`] characters of `A-Z`, `0-9`, `/` and `-`.
///
/// A failing value is rejected, never stripped: stripping
/// `EVIL\u{1b}[31m` would invent the call `EVIL31M`.
pub fn sanitize_receiver_callsign(raw: &str) -> Option<String> {
    let call = raw.trim().to_ascii_uppercase();
    let valid = !call.is_empty()
        && call.len() <= RECEIVER_CALLSIGN_MAX
        && call
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'/' || b == b'-');
    valid.then_some(call)
}

/// Parse a reception-report reply for reports of `sender`.
///
/// The document must contain a `receptionReports` element; anything else
/// (an HTML error page, plain text) is an error, never an empty list. A
/// record is skipped when an attribute is malformed, the sender differs,
/// the frequency or timestamp is missing, or the receiver callsign fails
/// [`sanitize_receiver_callsign`]. A receiver that reported us more than
/// once on one band keeps its newest report there. Reports on different
/// bands are all kept, so a newer report on another band never hides the
/// one on the band the rig is on.
pub(crate) fn parse_reply(xml: &str, sender: &str) -> Result<HeardByReply> {
    let sender = sender.trim();
    let mut reader = Reader::from_str(xml);
    let mut in_reports = false;
    let mut saw_reports = false;
    let mut newest: HashMap<(String, Option<Band>), HeardByReport> = HashMap::new();
    loop {
        match reader.read_event()? {
            Event::Start(e) if e.local_name().as_ref() == "receptionReports" => {
                in_reports = true;
                saw_reports = true;
            }
            Event::Empty(e) if e.local_name().as_ref() == "receptionReports" => {
                saw_reports = true;
            }
            Event::End(e) if e.local_name().as_ref() == "receptionReports" => {
                in_reports = false;
            }
            Event::Start(e) | Event::Empty(e)
                if in_reports && e.local_name().as_ref() == "receptionReport" =>
            {
                let Some(report) = report_from(&e, sender) else {
                    continue;
                };
                let key = (
                    report.receiver_callsign.clone(),
                    Band::from_frequency(report.frequency_hz),
                );
                match newest.entry(key) {
                    Entry::Occupied(mut kept) => {
                        if report.heard_at > kept.get().heard_at {
                            kept.insert(report);
                        }
                    }
                    Entry::Vacant(slot) => {
                        slot.insert(report);
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_reports {
        return Err(DxError::from(DxErrorInner::Parse(
            "PSKReporter reply has no receptionReports element".into(),
        )));
    }
    let total = newest.len();
    let mut reports: Vec<HeardByReport> = newest.into_values().collect();
    reports.sort_by(|a, b| {
        b.heard_at
            .cmp(&a.heard_at)
            .then_with(|| a.receiver_callsign.cmp(&b.receiver_callsign))
            .then_with(|| a.frequency_hz.cmp(&b.frequency_hz))
    });
    reports.truncate(MAX_REPORTS);
    Ok(HeardByReply { reports, total })
}

/// One `receptionReport` element as a report, or `None` to skip it.
fn report_from(e: &BytesStart<'_>, sender: &str) -> Option<HeardByReport> {
    let mut receiver = None;
    let mut locator = None;
    let mut sender_call = None;
    let mut frequency = None;
    let mut flow_start = None;
    let mut snr = None;
    for attr in e.attributes() {
        let attr = attr.ok()?;
        let slot = match attr.key.as_ref() {
            "receiverCallsign" => &mut receiver,
            "receiverLocator" => &mut locator,
            "senderCallsign" => &mut sender_call,
            "frequency" => &mut frequency,
            "flowStartSeconds" => &mut flow_start,
            "sNR" => &mut snr,
            // receiverRegion, receiverDXCC and the rest are never decoded.
            _ => continue,
        };
        *slot = Some(
            attr.normalized_value(XmlVersion::Implicit1_0)
                .ok()?
                .into_owned(),
        );
    }
    if !sender_call?.trim().eq_ignore_ascii_case(sender) {
        return None;
    }
    let receiver_callsign = sanitize_receiver_callsign(&receiver?)?;
    let frequency_hz = frequency?.trim().parse::<u64>().ok().filter(|hz| *hz > 0)?;
    let heard_at = UtcTimestamp::from_second(flow_start?.trim().parse::<i64>().ok()?)?;
    let snr_db = snr
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|db| SNR_RANGE_DB.contains(db));
    let receiver_locator = locator
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && l.len() <= 10 && l.bytes().all(|b| b.is_ascii_alphanumeric()));
    Some(HeardByReport {
        receiver_callsign,
        receiver_locator,
        frequency_hz,
        snr_db,
        heard_at,
    })
}

/// Asks PSKReporter which stations reported our signal, at most once every
/// [`MIN_QUERY_INTERVAL`].
pub struct HeardByClient {
    client: Client,
    base_url: String,
    /// When the last query was attempted, successful or not.
    last_attempt: Mutex<Option<Instant>>,
    /// A test clock; `None` reads [`Instant::now`].
    clock: Option<Arc<Mutex<Instant>>>,
}

impl HeardByClient {
    /// The production HTTP settings: HTTPS only, a 30 s timeout, the
    /// pancetta User-Agent, and no redirects, so the callsign in the query
    /// never follows a `Location` header to another host (a 3xx is an
    /// unavailable reply).
    pub(crate) fn http_builder() -> reqwest::ClientBuilder {
        Client::builder()
            .https_only(true)
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
    }

    /// A client for `https://retrieve.pskreporter.info/query`.
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Self::http_builder().build()?,
            base_url: BASE_URL.to_string(),
            last_attempt: Mutex::new(None),
            clock: None,
        })
    }

    /// A client for a loopback HTTP test server, with a 2 s timeout. Any
    /// other URL is refused.
    #[cfg(any(test, feature = "pskreporter-test-support"))]
    #[doc(hidden)]
    pub fn with_mock_base_url(base_url: &str) -> Result<Self> {
        let refused = || {
            DxError::from(DxErrorInner::Configuration(
                "PSKReporter mock URL must be loopback HTTP".into(),
            ))
        };
        let parsed = reqwest::Url::parse(base_url).map_err(|_| refused())?;
        let loopback = match parsed.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
            None => false,
        };
        if parsed.scheme() != "http" || !loopback {
            return Err(refused());
        }
        Ok(Self {
            client: Client::builder()
                .timeout(MOCK_TIMEOUT)
                .user_agent(USER_AGENT)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base_url: base_url.to_string(),
            last_attempt: Mutex::new(None),
            clock: None,
        })
    }

    /// Read "now" from `clock` instead of [`Instant::now`] (tests only).
    #[cfg(any(test, feature = "pskreporter-test-support"))]
    #[doc(hidden)]
    pub fn with_clock(self, clock: Arc<Mutex<Instant>>) -> Self {
        Self {
            clock: Some(clock),
            ..self
        }
    }

    fn now(&self) -> Instant {
        match &self.clock {
            Some(clock) => *clock.lock().unwrap_or_else(PoisonError::into_inner),
            None => Instant::now(),
        }
    }

    /// Claim the next attempt, or say how long until one is allowed.
    fn claim_attempt(&self) -> std::result::Result<(), Duration> {
        let now = self.now();
        let mut last = self
            .last_attempt
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = *last {
            let elapsed = now.saturating_duration_since(previous);
            if elapsed < MIN_QUERY_INTERVAL {
                return Err(MIN_QUERY_INTERVAL - elapsed);
            }
        }
        *last = Some(now);
        Ok(())
    }

    /// Ask which stations reported `sender_callsign` in the last 30 minutes.
    ///
    /// Refused with [`QueryOutcome::TooSoon`], without sending anything,
    /// within [`MIN_QUERY_INTERVAL`] of the previous attempt. An invalid
    /// callsign is [`QueryOutcome::Unavailable`] and sends nothing.
    pub async fn query(&self, sender_callsign: &str) -> QueryOutcome {
        let Some(sender) = sanitize_receiver_callsign(sender_callsign) else {
            return QueryOutcome::Unavailable(DxError::from(DxErrorInner::Configuration(
                "PSKReporter heard-by needs a valid station callsign".into(),
            )));
        };
        if let Err(retry_in) = self.claim_attempt() {
            return QueryOutcome::TooSoon { retry_in };
        }
        match self.fetch(&sender).await {
            Ok(reply) => QueryOutcome::Reports(reply),
            Err(err) => QueryOutcome::Unavailable(err),
        }
    }

    async fn fetch(&self, sender: &str) -> Result<HeardByReply> {
        let window = format!("-{QUERY_WINDOW_SECS}");
        let resp = self
            .client
            .get(&self.base_url)
            .query(&[
                ("senderCallsign", sender),
                ("flowStartSeconds", window.as_str()),
                ("rronly", "1"),
                ("noactive", "1"),
            ])
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(DxError::from(DxErrorInner::ExternalService(format!(
                "PSKReporter answered HTTP {status}"
            ))));
        }
        let text = body::text_within(resp, HEARD_BY_MAX_BODY_BYTES).await?;
        parse_reply(&text, sender)
    }
}

#[cfg(test)]
#[path = "heard_by/tests/reply_parse_tests.rs"]
mod reply_parse_tests;

#[cfg(test)]
#[path = "heard_by/tests/query_floor_tests.rs"]
mod query_floor_tests;
