//! LoTW user activity: ARRL's weekly public file, as a compact sorted table
//! (PAN-575).
//!
//! ARRL publishes `https://lotw.arrl.org/lotw-user-activity.csv` — one
//! headerless `call,date,time` row per callsign that uploaded to Logbook of
//! the World, refreshed about weekly. Pancetta uses it to mark stations
//! whose newest upload is recent, so an operator can favour contacts that
//! are likely to be confirmed. WSJT-X and GridTracker show the same signal.
//!
//! Rules this module holds, so no caller can break them:
//! - **Display only.** The table answers "did this call upload recently";
//!   nothing here feeds priority scoring, QSO admission or the bus.
//! - **Every row is validated.** Parsing rejects empty input, wrong field
//!   counts, malformed callsigns, bad dates or times, and later rows as
//!   well as the first, so an HTML error page can never be installed.
//! - **Bounded reads.** The HTTP body and the saved copy are each capped at
//!   [`MAX_CSV_BYTES`] (16 MiB; the real file measures 6.4 MB).
//! - **Atomic install.** A refresh writes a unique temp file in the
//!   destination directory, syncs it, and only then renames it over the
//!   saved copy, so a crash leaves the old file or the new one, never a
//!   partial one. Validation happens before any disk write.
//! - **HTTPS only, no redirects, no credentials.** The production client
//!   talks to the fixed ARRL URL; test clients are refused anything but a
//!   loopback HTTP address, and errors never contain the URL.
//!
//! The table is a call-byte blob with row offsets plus a parallel array of
//! signed 32-bit UTC day numbers (about 3.3 MB for the real file), searched
//! by binary search. The exact callsign wins; a `/P` or `/M` call falls
//! back to its base call only when the exact form is absent.

use crate::{body, DxError, DxErrorInner, Result};
use pancetta_core::callsign::{base_callsign, resolve_hash_render};
use pancetta_core::time::UtcTimestamp;
use reqwest::Client;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Most bytes accepted from ARRL or read from the saved copy. The real
/// file measured 6,408,257 bytes (2026-12-27), so 16 MiB bounds memory
/// with growth headroom.
pub const MAX_CSV_BYTES: usize = 16 * 1024 * 1024;

/// The public activity file. No account, no credentials.
const ACTIVITY_URL: &str = "https://lotw.arrl.org/lotw-user-activity.csv";

/// Whole-request timeout of the production client.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Whole-request timeout of the loopback test client.
#[cfg(any(test, feature = "lotw-activity-test-support"))]
const MOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// The User-Agent pancetta sends.
const USER_AGENT: &str = concat!("pancetta/", env!("CARGO_PKG_VERSION"));

/// The saved activity file's name inside the data directory.
pub const CSV_FILE_NAME: &str = "lotw-user-activity.csv";

/// The attempt stamp's name inside the data directory. Its mtime records
/// when the last GET was sent, across restarts.
pub const ATTEMPT_FILE_NAME: &str = "lotw-user-activity.last-attempt";

/// The saved CSV's path inside `data_dir`.
pub fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CSV_FILE_NAME)
}

/// The attempt stamp's path inside `data_dir`.
pub fn attempt_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ATTEMPT_FILE_NAME)
}

// ---------------------------------------------------------------------------
// Day numbers
// ---------------------------------------------------------------------------

/// The UTC day number of a civil date (proleptic Gregorian, day 0 =
/// 1970-01-01). Days before 1970 are negative.
pub fn day_number(year: i32, month: u32, day: u32) -> i32 {
    // Howard Hinnant's `days_from_civil`.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let doy =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) as i32 + 2) / 5 + day as i32 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// The civil date of a UTC day number, the inverse of [`day_number`].
pub fn civil_from_day(day: i32) -> (i32, u32, u32) {
    // Howard Hinnant's `civil_from_days`.
    let z = day + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The UTC day number of the date `ts` falls on.
pub fn day_of_utc(ts: UtcTimestamp) -> i32 {
    (ts.as_second() / 86_400) as i32
}

/// The UTC day number of today.
pub fn today_utc() -> i32 {
    day_of_utc(UtcTimestamp::now())
}

/// Days in `month` of `year`.
fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// The compact table
// ---------------------------------------------------------------------------

/// The parsed activity file: one sorted, deduplicated row per callsign.
///
/// Row `i`'s callsign is `calls[offsets[i]..offsets[i + 1]]` (the offset
/// array ends with a sentinel) and its newest upload is UTC day
/// `days[i]`. Callsign bytes and fixed-width day numbers, no per-row
/// allocations, so the real file's 239,355 rows take about 3.3 MB.
#[derive(Debug)]
pub struct ActivityTable {
    calls: Vec<u8>,
    offsets: Vec<u32>,
    days: Vec<i32>,
}

impl ActivityTable {
    /// Parse and pack a complete activity file.
    ///
    /// Input must be nonempty, every row must be three well-formed fields
    /// (see [`Self::parse`]'s row rules), and LF or CRLF endings are
    /// accepted. Duplicate callsigns keep their latest upload day; the
    /// packed rows are sorted by callsign bytes whatever order the input
    /// used.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut rows = parse_rows(bytes)?;
        // The shipped file is sorted and duplicate-free, but this is an
        // external file: never trust the order, build it.
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        // Reduce duplicate calls to one row with their latest day.
        let mut deduped: Vec<(String, i32)> = Vec::with_capacity(rows.len());
        for (call, day) in rows {
            match deduped.last_mut() {
                Some(last) if last.0 == call => last.1 = last.1.max(day),
                _ => deduped.push((call, day)),
            }
        }
        Ok(Self::pack(deduped))
    }

    /// Pack sorted, deduplicated `(call, day)` rows into the compact form.
    fn pack(rows: Vec<(String, i32)>) -> Self {
        let total: usize = rows.iter().map(|(c, _)| c.len()).sum();
        let mut calls = Vec::with_capacity(total);
        let mut offsets = Vec::with_capacity(rows.len() + 1);
        let mut days = Vec::with_capacity(rows.len());
        offsets.push(0);
        for (call, day) in rows {
            calls.extend_from_slice(call.as_bytes());
            offsets.push(calls.len() as u32);
            days.push(day);
        }
        Self {
            calls,
            offsets,
            days,
        }
    }

    /// The row count (one per distinct callsign).
    pub fn len(&self) -> usize {
        self.days.len()
    }

    /// Whether the table holds no rows.
    pub fn is_empty(&self) -> bool {
        self.days.is_empty()
    }

    /// The callsign of row `i`, for tests.
    #[cfg(any(test, feature = "lotw-activity-test-support"))]
    pub fn row_call(&self, i: usize) -> &str {
        std::str::from_utf8(&self.calls[self.offsets[i] as usize..self.offsets[i + 1] as usize])
            .unwrap()
    }

    /// The UTC day of `call`'s most recent LoTW upload, or `None` when the
    /// table has no verdict for it.
    ///
    /// The exact callsign wins, whatever its age. A callsign ending in
    /// `/P` or `/M` with no exact row falls back to its base callsign,
    /// searched as its own row — never to another decorated row. An
    /// unresolved hash render (`<...>`) never matches.
    pub fn last_upload_day(&self, call: &str) -> Option<i32> {
        let call = resolve_hash_render(call)?.to_ascii_uppercase();
        if let Some(day) = self.find_day(&call) {
            return Some(day);
        }
        if call.ends_with("/P") || call.ends_with("/M") {
            let base = base_callsign(&call);
            if base != call {
                return self.find_day(&base);
            }
        }
        None
    }

    /// Whether `call`'s most recent upload is no older than `max_age_days`
    /// UTC calendar days from `today`, inclusive.
    ///
    /// An upload dated today (age 0) or exactly `max_age_days` days ago
    /// counts; one day older, or any future-dated row, does not.
    pub fn is_recent(&self, call: &str, today: i32, max_age_days: u32) -> bool {
        match self.last_upload_day(call) {
            Some(day) => day <= today && (today - day) <= max_age_days as i32,
            None => false,
        }
    }

    /// Binary-search `call` and return its day.
    fn find_day(&self, call: &str) -> Option<i32> {
        let bytes = call.as_bytes();
        let (mut lo, mut hi) = (0usize, self.days.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let row = &self.calls[self.offsets[mid] as usize..self.offsets[mid + 1] as usize];
            match row.cmp(bytes) {
                std::cmp::Ordering::Equal => return self.days.get(mid).copied(),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }
}

/// Parse every row: `(uppercase call, UTC day number)`.
fn parse_rows(bytes: &[u8]) -> Result<Vec<(String, i32)>> {
    if bytes.is_empty() {
        return Err(DxError::from(DxErrorInner::Parse(
            "LoTW activity file is empty".into(),
        )));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        DxError::from(DxErrorInner::Parse(
            "LoTW activity file is not UTF-8".into(),
        ))
    })?;
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            // A trailing final newline ends the last row, not a new one.
            continue;
        }
        rows.push(parse_row(line)?);
    }
    if rows.is_empty() {
        return Err(DxError::from(DxErrorInner::Parse(
            "LoTW activity file has no rows".into(),
        )));
    }
    Ok(rows)
}

/// Parse one `call,date,time` row.
fn parse_row(line: &str) -> Result<(String, i32)> {
    let bad = |what: &str| {
        DxError::from(DxErrorInner::Parse(format!(
            "LoTW activity row is malformed: {what}"
        )))
    };
    let Some((call, date, time)) = split_three(line) else {
        return Err(bad("expected call,date,time"));
    };
    let call = normalize_call(call).ok_or_else(|| bad("callsign"))?;
    let day = parse_day(date).ok_or_else(|| bad("date"))?;
    parse_time(time).ok_or_else(|| bad("time"))?;
    Ok((call, day))
}

/// Split a line into exactly three comma-separated fields.
fn split_three(line: &str) -> Option<(&str, &str, &str)> {
    let (a, rest) = line.split_once(',')?;
    let (b, c) = rest.split_once(',')?;
    if c.contains(',') {
        return None;
    }
    Some((a, b, c))
}

/// Uppercase and check a callsign: nonempty components of `A-Z`/`0-9`
/// separated by single slashes, at most 15 characters.
fn normalize_call(raw: &str) -> Option<String> {
    let call = raw.trim().to_ascii_uppercase();
    let valid = !call.is_empty()
        && call.len() <= 15
        && call
            .split('/')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()));
    valid.then_some(call)
}

/// Parse `YYYY-MM-DD` into a UTC day number.
fn parse_day(date: &str) -> Option<i32> {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i32> {
        let slice = &bytes[range];
        if slice.iter().any(|b| !b.is_ascii_digit()) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    let year = num(0..4)?;
    let month = num(5..7)? as u32;
    let day = num(8..10)? as u32;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(day_number(year, month, day))
}

/// Parse `HH:MM:SS` as a valid UTC time (the day is already known; only
/// validity is checked).
fn parse_time(time: &str) -> Option<()> {
    let bytes = time.as_bytes();
    if bytes.len() != 8 || bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<u32> {
        let slice = &bytes[range];
        if slice.iter().any(|b| !b.is_ascii_digit()) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    let hour = num(0..2)?;
    let minute = num(3..5)?;
    let second = num(6..8)?;
    (hour <= 23 && minute <= 59 && second <= 59).then_some(())
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// Downloads the activity file from ARRL, or a loopback test server.
pub struct LotwActivityClient {
    client: Client,
    url: String,
}

impl LotwActivityClient {
    /// The production HTTP settings: HTTPS only, a 30 s timeout, the
    /// pancetta User-Agent, and no redirects, so a `Location` header can
    /// never send the request anywhere else.
    fn http_builder() -> reqwest::ClientBuilder {
        Client::builder()
            .https_only(true)
            .timeout(TIMEOUT)
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
    }

    /// A client for the fixed public ARRL URL.
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Self::http_builder().build()?,
            url: ACTIVITY_URL.to_string(),
        })
    }

    /// A client for a loopback HTTP test server, with a 2 s timeout. Any
    /// other URL is refused.
    #[cfg(any(test, feature = "lotw-activity-test-support"))]
    #[doc(hidden)]
    pub fn with_mock_base_url(url: &str) -> Result<Self> {
        let refused = || {
            DxError::from(DxErrorInner::Configuration(
                "LoTW activity mock URL must be loopback HTTP".into(),
            ))
        };
        let parsed = reqwest::Url::parse(url).map_err(|_| refused())?;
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
            url: url.to_string(),
        })
    }

    /// Fetch the whole activity file, capped at [`MAX_CSV_BYTES`]. The
    /// error names no URL.
    pub async fn fetch(&self) -> Result<Vec<u8>> {
        let resp = self.client.get(&self.url).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(DxError::from(DxErrorInner::ExternalService(format!(
                "LoTW activity download answered HTTP {status}"
            ))));
        }
        body::bytes_within(resp, MAX_CSV_BYTES).await
    }
}

// ---------------------------------------------------------------------------
// Cache reads, installs and refresh
// ---------------------------------------------------------------------------

/// Read the saved copy, bounded by [`MAX_CSV_BYTES`] even after the
/// metadata check.
pub fn read_saved(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_CSV_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CSV_BYTES {
        return Err(DxError::from(DxErrorInner::Parse(format!(
            "saved LoTW activity file exceeds {MAX_CSV_BYTES} bytes"
        ))));
    }
    Ok(bytes)
}

/// Parse the saved copy in `data_dir` into a table. A missing file is an
/// error; the caller decides whether that matters.
pub fn load_saved(data_dir: &Path) -> Result<Arc<ActivityTable>> {
    let bytes = read_saved(&cache_path(data_dir))?;
    Ok(Arc::new(ActivityTable::parse(&bytes)?))
}

/// Write `bytes` to `path` atomically: a unique exclusively-created temp
/// file in the same directory, written and synced, then renamed over the
/// destination (which works on Windows too), then the directory synced.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|e| DxError::from(DxErrorInner::Io(e.error)))?;
    if let Some(err) = sync_dir(dir).err() {
        // The rename already committed the new contents; report the
        // durability error but keep them.
        tracing::debug!(target: "lotw.activity", "directory sync after install failed: {err}");
    }
    Ok(())
}

/// Sync a directory (Unix); a no-op elsewhere.
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Record a GET attempt: an empty file whose mtime survives restarts.
/// Written atomically immediately before the request is sent.
pub async fn write_attempt_stamp(data_dir: &Path) -> Result<()> {
    let path = attempt_path(data_dir);
    tokio::task::spawn_blocking(move || write_atomic(&path, b"")).await?
}

/// Validate, pack and atomically install the capped bytes returned by
/// [`LotwActivityClient::fetch`] on a blocking thread.
pub async fn install_download(data_dir: &Path, bytes: Vec<u8>) -> Result<Arc<ActivityTable>> {
    if bytes.len() > MAX_CSV_BYTES {
        return Err(DxError::from(DxErrorInner::Parse(format!(
            "LoTW activity download exceeds {MAX_CSV_BYTES} bytes"
        ))));
    }
    let path = cache_path(data_dir);
    tokio::task::spawn_blocking(move || {
        let table = Arc::new(ActivityTable::parse(&bytes)?);
        write_atomic(&path, &bytes)?;
        Ok(table)
    })
    .await?
}

/// Fetch, validate and atomically install a fresh copy of the activity
/// file into `data_dir`, returning the new table.
///
/// Validation and packing happen before anything is written, so a
/// rejected download (size, status, body read, malformed CSV) leaves the
/// saved copy untouched. For the CSV, the rename is the commit point.
pub async fn refresh(client: &LotwActivityClient, data_dir: &Path) -> Result<Arc<ActivityTable>> {
    let bytes = client.fetch().await?;
    install_download(data_dir, bytes).await
}

#[cfg(test)]
#[path = "lotw_activity/tests/table_tests.rs"]
mod table_tests;

#[cfg(test)]
#[path = "lotw_activity/tests/refresh_tests.rs"]
mod refresh_tests;
