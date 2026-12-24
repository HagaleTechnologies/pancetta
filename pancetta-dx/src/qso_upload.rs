//! Per-QSO log upload clients for ClubLog and QRZ Logbook.
//!
//! Each completed QSO can be uploaded as a single ADIF record to the operator's
//! online logbooks. Both integrations are opt-in (default disabled) and keep all
//! credentials local on the pancetta host; **no credential value is ever placed
//! in an error message or log line**.
//!
//! - [`ClubLogClient`] posts to ClubLog's real-time endpoint
//!   (`https://clublog.org/realtime.php`). Form fields: `email`, `password`,
//!   `callsign`, `api`, `adif`. HTTP 200 = accepted (including the
//!   "QSO Duplicate" case, which ClubLog still returns as 200); any non-2xx
//!   status is mapped to a descriptive error (status + body, no secrets).
//!   See <https://clublog.freshdesk.com/support/solutions/articles/54906-how-to-upload-qsos-in-real-time>.
//!
//! - [`QrzLogbookClient`] posts to the QRZ Logbook API
//!   (`https://logbook.qrz.com/api`). Form fields: `KEY`, `ACTION=INSERT`,
//!   `ADIF`, and optional `OPTION`. The response is an
//!   `application/x-www-form-urlencoded`-style `k=v&k=v` string with a `RESULT`
//!   field: `OK` (inserted), `REPLACE` (duplicate overwritten via
//!   `OPTION=REPLACE`), `FAIL` (not inserted; `REASON` describes why —
//!   a plain duplicate without `OPTION=REPLACE` surfaces here with a REASON
//!   mentioning "duplicate"), or `AUTH` (bad/insufficient key). Parsed
//!   defensively (case-insensitive keys). A duplicate is a **non-fatal**
//!   outcome, not an error. See
//!   <https://www.qrz.com/docs/logbook/QRZLogbookAPI.html>.
//!
//! - [`EqslClient`] posts a rendered ADIF record to eQSL.cc's ADIF import
//!   endpoint (`https://www.eqsl.cc/qslcard/importADIF.cfm`). eQSL takes the
//!   account credentials and (optional) QTH nickname as ADIF *header* fields
//!   prepended to the record (`<EQSL_USER:..>`/`<EQSL_PSWD:..>`/`<EQSL_QTHNICKNAME:..>`),
//!   followed by `<EOH>` and the one `<EOR>`-terminated record. The response is
//!   a short HTML/text page: a success contains "Result: 1 out of 1 ... Added";
//!   an already-uploaded record contains "Duplicate"; a bad login contains
//!   "bad" / "error" referencing the user/password. A duplicate is a
//!   **non-fatal** outcome. See
//!   <https://www.eqsl.cc/qslcard/ImportADIF.txt>.
//!
//! - [`LotwClient`] does NOT raw-POST: LoTW requires every record to be
//!   digitally signed with the operator's TQSL certificate. This client shells
//!   out (`tokio::process::Command`) to the operator's installed `tqsl` CLI,
//!   which signs the temp ADIF and uploads the resulting `.tq8` to LoTW. The
//!   invocation is tested with fake tqsl, including duplicate exits 8/9 and
//!   optional certificate passwords. Live-account qualification is pending.
//!   A missing/failing/hanging `tqsl` never panics — it maps to a failed
//!   [`QsoUploadOutcome`] (a bounded timeout kills a hung invocation).
//!
//! - [`WavelogClient`] posts one ADIF record as JSON to the operator's own
//!   Wavelog server (`<base>/index.php/api/v2/qso`, Bearer token, Wavelog
//!   3.1.0 or later, PAN-570). It never follows a redirect. A `skipped`
//!   duplicate with no error message is a **non-fatal** outcome. See
//!   <https://docs.wavelog.org/developer/api-v2/qso/>.
//!
//! **Failure classes (PAN-57).** The ClubLog, QRZ Logbook and eQSL clients
//! return a [`DxError`] containing [`DxErrorInner::Upload`] for a refusal, carrying an
//! [`UploadFailureClass`]: `Transient` (5xx, 408/425/429, and — via
//! [`DxError::upload_failure_class`] — timeouts, connection errors and
//! unrecognised responses), `LoginRejected` (401/403, QRZ `RESULT=AUTH`, an
//! eQSL bad login) or `RecordRejected` (any other 4xx, QRZ `RESULT=FAIL`, an
//! oversized 2xx body). The coordinator's pending-upload queue uses the class
//! to decide between retrying, holding the record and warning the operator.
//! Error text retains the service status and class while redacting client credentials.

use crate::{body, DxError, DxErrorInner, NetworkError, Result};
use reqwest::Client;
use std::time::Duration;
use tracing::{debug, warn};

/// Default request timeout for log uploads (seconds).
const UPLOAD_TIMEOUT_SECS: u64 = 30;

/// Most bytes read from a 2xx upload response: `k=v` strings and short pages.
const UPLOAD_MAX_BODY_BYTES: usize = 64 * 1024;

/// Whether a failed upload is worth retrying (PAN-57).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UploadFailureClass {
    /// 5xx, 408/425/429, timeout, connection failure, unrecognised response.
    Transient,
    /// The service refused the account: every upload fails until the
    /// credentials change.
    LoginRejected,
    /// The service refused this record.
    RecordRejected,
}

/// Classify a non-2xx HTTP status from an upload endpoint.
pub fn upload_failure_class_for_status(status: u16) -> UploadFailureClass {
    match status {
        401 | 403 => UploadFailureClass::LoginRejected,
        408 | 425 | 429 => UploadFailureClass::Transient,
        400..=499 => UploadFailureClass::RecordRejected,
        _ => UploadFailureClass::Transient,
    }
}

fn sanitized(body: &str, secrets: &[&str]) -> String {
    // Pass the body untrimmed: the sanitizer matches secrets first, so a
    // credential echo keeps the edge whitespace its spellings match on, and
    // trims before its clip, so padding does not spend the display budget.
    pancetta_core::error_redaction::sanitize_error_body(body, secrets)
}

fn html_spelling(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn form_spellings(value: &str) -> Vec<String> {
    vec![
        value.to_string(),
        url::form_urlencoded::byte_serialize(value.as_bytes()).collect(),
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("x", value)
            .finish()
            .trim_start_matches("x=")
            .to_string(),
        html_spelling(value),
    ]
}

/// The error for a non-2xx upload response: today's message text, plus the
/// status class.
fn http_failure(
    service: &str,
    status: reqwest::StatusCode,
    body: &str,
    secrets: &[&str],
) -> DxError {
    DxError::from(DxErrorInner::Upload {
        class: upload_failure_class_for_status(status.as_u16()),
        message: format!(
            "{} upload failed: HTTP {} — {}",
            service,
            status,
            sanitized(body, secrets)
        ),
    })
}

fn http_builder() -> reqwest::ClientBuilder {
    Client::builder().timeout(Duration::from_secs(UPLOAD_TIMEOUT_SECS))
}

fn build_client() -> Client {
    http_builder().build().unwrap_or_else(|_| Client::new())
}

/// Outcome of a single per-QSO upload to a service that distinguishes a fresh
/// insert from a re-upload of an already-logged QSO.
///
/// A [`Duplicate`](QsoUploadOutcome::Duplicate) is a normal, **non-fatal**
/// result — it means the QSO was already in the logbook. Used by the eQSL and
/// LoTW clients (ClubLog/QRZ keep their own service-specific outcome types).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QsoUploadOutcome {
    /// The QSO was accepted/added by the service.
    Logged,
    /// The QSO already existed in the logbook. Non-fatal.
    Duplicate,
}

// ---------------------------------------------------------------------------
// ClubLog
// ---------------------------------------------------------------------------

/// Client for ClubLog real-time per-QSO uploads.
///
/// Construct from the operator's local config and call [`upload_adif`] once per
/// completed QSO with exactly one ADIF record (terminated by `<EOR>`).
///
/// [`upload_adif`]: ClubLogClient::upload_adif
pub struct ClubLogClient {
    email: String,
    password: String,
    callsign: String,
    api_key: String,
    endpoint: String,
    client: Client,
}

impl ClubLogClient {
    /// ClubLog real-time upload endpoint.
    const ENDPOINT: &'static str = "https://clublog.org/realtime.php";

    /// Build a new client. `callsign` is the station call the log is uploaded
    /// into (the coordinator passes its `our_callsign` fallback when the
    /// configured value is empty).
    pub fn new(
        email: impl Into<String>,
        password: impl Into<String>,
        callsign: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            email: email.into(),
            password: password.into(),
            callsign: callsign.into(),
            api_key: api_key.into(),
            endpoint: Self::ENDPOINT.to_string(),
            client: build_client(),
        }
    }

    /// Override the endpoint (used only by tests / mock servers).
    #[cfg(test)]
    fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Upload a single ADIF record to ClubLog.
    ///
    /// HTTP 200 is treated as success (ClubLog returns 200 even for the
    /// "QSO Duplicate" case, which is harmless). Any non-success status is
    /// mapped to a classified [`DxErrorInner::Upload`] carrying the status code and
    /// response body. **No credential value is included in the error.**
    pub async fn upload_adif(&self, adif_record: &str) -> Result<()> {
        let params = [
            ("email", self.email.as_str()),
            ("password", self.password.as_str()),
            ("callsign", self.callsign.as_str()),
            ("api", self.api_key.as_str()),
            ("adif", adif_record),
        ];

        let response = self
            .client
            .post(&self.endpoint)
            .form(&params)
            .send()
            .await?;

        let status = response.status();
        // Error responses can echo the posted form. Read only a complete bounded
        // body, then redact its credentials before storing the error.
        let body = body::error_text(response).await.unwrap_or_default();

        if status.is_success() {
            debug!(target: "qso.upload", "ClubLog accepted QSO (HTTP {})", status);
            Ok(())
        } else {
            let spellings: Vec<String> = [&self.password, &self.api_key]
                .iter()
                .flat_map(|v| form_spellings(v))
                .collect();
            let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
            Err(http_failure("ClubLog", status, &body, &refs))
        }
    }
}

// ---------------------------------------------------------------------------
// QRZ Logbook
// ---------------------------------------------------------------------------

/// Outcome of a QRZ Logbook INSERT.
///
/// A [`Duplicate`](QrzInsertOutcome::Duplicate) is a normal, non-fatal result:
/// QRZ rejects re-inserts of an existing QSO, which is expected when a record
/// has already been uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrzInsertOutcome {
    /// The QSO was inserted (`RESULT=OK`), optionally with the assigned LOGID.
    Inserted { logid: Option<String> },
    /// The QSO already existed (either `RESULT=REPLACE`, or `RESULT=FAIL` with a
    /// REASON mentioning a duplicate). Non-fatal.
    Duplicate { reason: Option<String> },
}

/// Client for QRZ Logbook per-QSO uploads (`ACTION=INSERT`).
pub struct QrzLogbookClient {
    api_key: String,
    endpoint: String,
    client: Client,
}

impl QrzLogbookClient {
    /// QRZ Logbook API endpoint.
    const ENDPOINT: &'static str = "https://logbook.qrz.com/api";

    /// Build a new client from the per-logbook API access key.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            endpoint: Self::ENDPOINT.to_string(),
            client: build_client(),
        }
    }

    /// Override the endpoint (used only by tests / mock servers).
    #[cfg(test)]
    fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Upload a single ADIF record to QRZ Logbook via `ACTION=INSERT`.
    ///
    /// Returns a [`QrzInsertOutcome`] distinguishing inserted vs. duplicate.
    /// `RESULT=FAIL` for a non-duplicate reason, `RESULT=AUTH`, an HTTP error,
    /// or any unrecognised response is mapped to [`DxError`] with a redacted
    /// response diagnostic.
    pub async fn upload_adif(&self, adif_record: &str) -> Result<QrzInsertOutcome> {
        let params = [
            ("KEY", self.api_key.as_str()),
            ("ACTION", "INSERT"),
            ("ADIF", adif_record),
        ];

        let response = self
            .client
            .post(&self.endpoint)
            .form(&params)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = body::error_text(response).await?;
            let spellings = form_spellings(&self.api_key);
            let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
            return Err(http_failure("QRZ Logbook", status, &body, &refs));
        }

        let body = body::text_within(response, UPLOAD_MAX_BODY_BYTES).await?;
        let spellings = form_spellings(&self.api_key);
        let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
        parse_qrz_response_inner(&body, &refs)
    }
}

/// Parse a QRZ Logbook `k=v&k=v` response into an outcome.
///
/// Defensive: keys are matched case-insensitively and URL-decoded, and the
/// `RESULT`/`STATUS` field is tolerated under either name. A `FAIL` whose
/// `REASON` mentions a duplicate is reclassified as a (non-fatal) duplicate.
/// Anything else is an [`Err`] carrying a bounded, redacted response.
pub fn parse_qrz_response(body: &str) -> Result<QrzInsertOutcome> {
    parse_qrz_response_inner(body, &[])
}

fn parse_qrz_response_inner(body: &str, secrets: &[&str]) -> Result<QrzInsertOutcome> {
    let mut result: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut logid: Option<String> = None;

    // No whole-body trim before splitting: it would strip the edge whitespace
    // of the final pair's value, which a credential echo can match on. Keys
    // are trimmed below; structural values trim at their decode sites.
    for pair in body.split('&') {
        let mut it = pair.splitn(2, '=');
        let key = it.next().unwrap_or("").trim();
        if key.is_empty() {
            continue;
        }
        let raw_value = it.next().unwrap_or("");
        match key.to_ascii_uppercase().as_str() {
            // Accept either RESULT (documented) or STATUS (defensive alias).
            "RESULT" | "STATUS" => result = Some(url_decode(raw_value.trim())),
            // The REASON feeds redacted error text: decode it untrimmed so an
            // unencoded echo of a whitespace-bearing key keeps the whitespace
            // its spellings match on.
            "REASON" => reason = Some(url_decode(raw_value)),
            // Documented as LOGID; LOGIDS is the multi-record variant.
            "LOGID" | "LOGIDS" => logid = Some(url_decode(raw_value.trim())),
            _ => {}
        }
    }

    let result_upper = result.as_deref().unwrap_or("").to_ascii_uppercase();
    let reason_is_dupe = reason
        .as_deref()
        .map(|r| r.to_ascii_lowercase().contains("dup"))
        .unwrap_or(false);

    match result_upper.as_str() {
        "OK" => Ok(QrzInsertOutcome::Inserted { logid }),
        // REPLACE = duplicate that was overwritten (only when OPTION=REPLACE).
        "REPLACE" => Ok(QrzInsertOutcome::Duplicate {
            reason: reason.map(|r| r.trim().to_string()),
        }),
        // A plain duplicate without OPTION=REPLACE comes back as FAIL with a
        // REASON mentioning "duplicate"; treat that as non-fatal.
        "FAIL" if reason_is_dupe => Ok(QrzInsertOutcome::Duplicate {
            reason: reason.map(|r| r.trim().to_string()),
        }),
        "FAIL" => Err(DxError::from(DxErrorInner::Upload {
            class: UploadFailureClass::RecordRejected,
            message: format!(
                "QRZ Logbook insert failed: {}",
                sanitized(
                    &reason.unwrap_or_else(|| "unknown reason".to_string()),
                    secrets
                )
            ),
        })),
        "AUTH" => Err(DxError::from(DxErrorInner::Upload {
            class: UploadFailureClass::LoginRejected,
            message: "QRZ Logbook insert rejected: invalid or insufficient API key (RESULT=AUTH)"
                .to_string(),
        })),
        _ => Err(DxError::from(DxErrorInner::Parse(format!(
            "Unrecognised QRZ Logbook response: {}",
            sanitized(body, secrets)
        )))),
    }
}

/// Minimal `application/x-www-form-urlencoded` value decoder (`%XX` + `+`).
///
/// QRZ REASON text can contain spaces/percent-escapes; this keeps the message
/// readable without pulling in a new dependency.
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi * 16 + lo) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// eQSL.cc
// ---------------------------------------------------------------------------

/// Client for eQSL.cc per-QSO uploads via the ADIF import endpoint.
///
/// Construct from the operator's local config and call [`upload_adif`] once per
/// completed QSO with exactly one `<EOR>`-terminated ADIF record. The eQSL
/// account credentials are sent as ADIF header fields prepended to the record;
/// they are **never logged**.
///
/// [`upload_adif`]: EqslClient::upload_adif
pub struct EqslClient {
    username: String,
    password: String,
    /// Optional QTH nickname (eQSL "Profile" name) when the account has more
    /// than one location configured.
    qth_nickname: Option<String>,
    endpoint: String,
    client: Client,
}

impl EqslClient {
    /// eQSL.cc ADIF import endpoint.
    const ENDPOINT: &'static str = "https://www.eqsl.cc/qslcard/importADIF.cfm";

    /// Build a new client from the operator's eQSL username/password and an
    /// optional QTH nickname.
    pub fn new(
        username: impl Into<String>,
        password: impl Into<String>,
        qth_nickname: Option<String>,
    ) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
            qth_nickname: qth_nickname.filter(|s| !s.is_empty()),
            endpoint: Self::ENDPOINT.to_string(),
            client: build_client(),
        }
    }

    /// Override the endpoint (used only by tests / mock servers).
    #[cfg(test)]
    fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Render the ADIF payload eQSL expects: an ADIF header carrying the
    /// account credentials (and optional QTH nickname), `<EOH>`, then the one
    /// QSO record.
    ///
    // OPERATOR-CONFIRM: eQSL documents passing EQSL_USER / EQSL_PSWD as ADIF
    // header fields embedded in the uploaded file. This is the standard,
    // documented mechanism (see ImportADIF.txt); some integrations additionally
    // send them as multipart form fields. We use the documented header-field
    // approach. The exact field names/casing should be confirmed against a live
    // eQSL account before relying on it in production.
    fn build_payload(&self, adif_record: &str) -> String {
        let mut header = String::new();
        header.push_str(&adif_field("EQSL_USER", &self.username));
        header.push_str(&adif_field("EQSL_PSWD", &self.password));
        if let Some(nick) = &self.qth_nickname {
            header.push_str(&adif_field("EQSL_QTHNICKNAME", nick));
        }
        header.push_str("<EOH>\n");
        header.push_str(adif_record.trim_start());
        header
    }

    /// Upload a single ADIF record to eQSL.cc.
    ///
    /// Returns [`QsoUploadOutcome::Logged`] for a fresh add, or
    /// [`QsoUploadOutcome::Duplicate`] when eQSL reports the QSO already exists.
    /// A bad login, an HTTP error, or an unrecognised response is mapped to a
    /// [`DxError`]. **No credential value is included in the error.**
    pub async fn upload_adif(&self, adif_record: &str) -> Result<QsoUploadOutcome> {
        let payload = self.build_payload(adif_record);

        // OPERATOR-CONFIRM: eQSL's importADIF.cfm accepts the ADIF file either
        // as a raw POST body or as a multipart "Filename"/"ADIFData" field. We
        // POST the rendered ADIF as the request body; confirm the field
        // plumbing against a live account if eQSL rejects this form.
        let response = self
            .client
            .post(&self.endpoint)
            .header(reqwest::header::CONTENT_TYPE, "text/plain")
            .body(payload)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = body::error_text(response).await.unwrap_or_default();
            let spellings: Vec<String> = [&self.username, &self.password]
                .iter()
                .flat_map(|v| form_spellings(v))
                .collect();
            let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
            return Err(http_failure("eQSL", status, &body, &refs));
        }

        let body = body::text_within(response, UPLOAD_MAX_BODY_BYTES).await?;
        let spellings: Vec<String> = [&self.username, &self.password]
            .iter()
            .flat_map(|v| form_spellings(v))
            .collect();
        let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
        parse_eqsl_response_inner(&body, &refs)
    }
}

/// Parse an eQSL.cc importADIF.cfm response into an outcome.
///
/// eQSL returns a short HTML/text page. Defensive, case-insensitive matching:
/// "duplicate" → [`QsoUploadOutcome::Duplicate`]; an "added" / "result: N out
/// of N" success → [`QsoUploadOutcome::Logged`]; a body mentioning a bad
/// user/password → [`DxError`]; anything else is an error carrying the body.
pub fn parse_eqsl_response(body: &str) -> Result<QsoUploadOutcome> {
    parse_eqsl_response_inner(body, &[])
}

fn parse_eqsl_response_inner(body: &str, secrets: &[&str]) -> Result<QsoUploadOutcome> {
    let lower = body.to_lowercase();

    // Order matters: a duplicate page can also say "Result: ...", so check the
    // duplicate marker first.
    if lower.contains("duplicate") {
        return Ok(QsoUploadOutcome::Duplicate);
    }

    // Authentication failure: eQSL surfaces a "bad" user/password message.
    if (lower.contains("bad") || lower.contains("error") || lower.contains("invalid"))
        && (lower.contains("user") || lower.contains("password") || lower.contains("login"))
    {
        return Err(DxError::from(DxErrorInner::Upload {
            class: UploadFailureClass::LoginRejected,
            message: format!(
                "eQSL upload rejected (authentication): {}",
                sanitized(body, secrets)
            ),
        }));
    }

    // Success: "Result: 1 out of 1 ... Added" (or any "added" acknowledgement).
    if lower.contains("added") || (lower.contains("result:") && lower.contains("out of")) {
        return Ok(QsoUploadOutcome::Logged);
    }

    Err(DxError::from(DxErrorInner::Parse(format!(
        "Unrecognised eQSL response: {}",
        sanitized(body, secrets)
    ))))
}

/// Render one ADIF field (`<TAG:len>value`) — used to build the eQSL header.
fn adif_field(tag: &str, value: &str) -> String {
    format!("<{}:{}>{}", tag, value.len(), value)
}

// ---------------------------------------------------------------------------
// LoTW (TQSL-signed upload)
// ---------------------------------------------------------------------------

/// Client for LoTW per-QSO uploads via the operator's installed TQSL CLI.
///
/// LoTW requires every record to be digitally signed with the operator's
/// certificate, so we cannot raw-POST an ADIF record the way ClubLog/QRZ/eQSL
/// do. Instead, [`upload_adif`] writes the rendered ADIF record to a temp file
/// and shells out to `tqsl` to sign + upload it.
///
/// [`upload_adif`]: LotwClient::upload_adif
pub struct LotwClient {
    /// Path to the operator's `tqsl` binary.
    tqsl_path: String,
    /// The TQSL "Station Location" name the operator configured in TQSL.
    station_location: String,
    password: String,
}

impl LotwClient {
    /// Build a new client from the operator's `tqsl` path and configured TQSL
    /// Station Location name.
    pub fn new(tqsl_path: impl Into<String>, station_location: impl Into<String>) -> Self {
        Self {
            tqsl_path: tqsl_path.into(),
            station_location: station_location.into(),
            password: String::new(),
        }
    }

    /// Supply an optional Callsign Certificate password.
    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = password.into();
        self
    }

    // Use compliant signing, suppress date prompts, upload and exit in batch mode.
    // Never log these arguments: -p may contain a certificate password.
    fn build_args(&self, adif_path: &str) -> Vec<String> {
        let mut args = vec![
            "-a".into(),
            "compliant".into(),
            "-d".into(),
            "-x".into(),
            "-u".into(),
            "-l".into(),
            self.station_location.clone(),
        ];
        if !self.password.is_empty() {
            args.extend(["-p".into(), self.password.clone()]);
        }
        args.push(adif_path.into());
        args
    }

    /// Write `adif_record` to a temp file, invoke `tqsl` to sign + upload it,
    /// and map the result to a [`QsoUploadOutcome`].
    ///
    /// Best-effort: a missing/erroring/hung `tqsl`, a non-zero exit, or an I/O
    /// error returns a [`DxError`] (logged by the caller) rather than
    /// panicking. A hung invocation is killed after [`UPLOAD_TIMEOUT_SECS`]
    /// rather than left to accumulate. The temp file is removed regardless of
    /// outcome. Never blocks the pipeline.
    pub async fn upload_adif(&self, adif_record: &str) -> Result<QsoUploadOutcome> {
        use tokio::process::Command;

        // Write the single record to a uniquely-named temp file. We avoid a new
        // crate dependency: a PID + nanosecond-timestamp name in the system temp
        // dir is collision-safe for our once-per-QSO cadence.
        let mut path = std::env::temp_dir();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        path.push(format!(
            "pancetta-lotw-{}-{}.adi",
            std::process::id(),
            stamp
        ));

        // Render a minimal ADIF file (header + the one record) so tqsl has a
        // well-formed input.
        let mut file_body = String::new();
        file_body.push_str("<ADIF_VER:5>3.1.4\n<PROGRAMID:8>Pancetta\n<EOH>\n");
        file_body.push_str(adif_record.trim_start());
        if !file_body.ends_with('\n') {
            file_body.push('\n');
        }

        // Create the temp file EXCLUSIVELY (O_EXCL) so a co-tenant who
        // pre-planted a symlink at this guessable /tmp path can't have our
        // rendered ADIF written through it, and owner-only (0600) on Unix. It's
        // a tiny, once-per-QSO write, so synchronous I/O here is fine.
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&path).map_err(DxError::from)?;
            f.write_all(file_body.as_bytes()).map_err(DxError::from)?;
        }

        let path_str = path.to_string_lossy().to_string();
        let args = self.build_args(&path_str);

        // Spawn (rather than `.output()`) so a hung/wedged tqsl can be killed
        // on timeout instead of leaving an orphaned process behind — the
        // exact failure mode that motivated this timeout (PAN-65: tqsl
        // windows accumulating unbounded across a session). `kill_on_drop`
        // kills the child if the timeout below drops its future.
        let spawned = Command::new(&self.tqsl_path)
            .args(&args)
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();

        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                let _ = tokio::fs::remove_file(&path).await;
                // tqsl missing / not executable — non-fatal, best-effort.
                warn!(
                    target: "qso.upload",
                    "LoTW: failed to invoke tqsl ({}): {}", self.tqsl_path, e
                );
                return Err(DxError::from(DxErrorInner::ExternalService(format!(
                    "LoTW: tqsl invocation failed ({}): {}",
                    self.tqsl_path, e
                ))));
            }
        };

        // Wait via `child.wait()` (borrows, doesn't consume) rather than
        // `child.wait_with_output()` so a timeout still leaves us holding
        // `child`: on the timeout path below we explicitly kill *and reap*
        // it before touching the temp file. Dropping a consumed
        // `wait_with_output` future on timeout only *initiates*
        // `kill_on_drop` without waiting for exit — on Windows, `remove_file`
        // running immediately after can then hit a sharing violation while
        // tqsl still holds the file open, silently leaking a QSO-data temp
        // file on every such timeout (PAN-65 review). tqsl's stdout/stderr
        // are a few short status lines (observed <2KB live), well under a
        // pipe buffer, so reading them after `wait()` rather than
        // concurrently with it doesn't risk the classic full-pipe deadlock.
        let wait_result =
            tokio::time::timeout(Duration::from_secs(UPLOAD_TIMEOUT_SECS), child.wait()).await;

        let output = match wait_result {
            Ok(Ok(_status)) => match child.wait_with_output().await {
                Ok(o) => o,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&path).await;
                    warn!(
                        target: "qso.upload",
                        "LoTW: failed to invoke tqsl ({}): {}", self.tqsl_path, e
                    );
                    return Err(DxError::from(DxErrorInner::ExternalService(format!(
                        "LoTW: tqsl invocation failed ({}): {}",
                        self.tqsl_path, e
                    ))));
                }
            },
            Ok(Err(e)) => {
                let _ = tokio::fs::remove_file(&path).await;
                warn!(
                    target: "qso.upload",
                    "LoTW: failed to invoke tqsl ({}): {}", self.tqsl_path, e
                );
                return Err(DxError::from(DxErrorInner::ExternalService(format!(
                    "LoTW: tqsl invocation failed ({}): {}",
                    self.tqsl_path, e
                ))));
            }
            Err(_elapsed) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = tokio::fs::remove_file(&path).await;
                warn!(
                    target: "qso.upload",
                    "LoTW: tqsl ({}) timed out after {}s — killed",
                    self.tqsl_path, UPLOAD_TIMEOUT_SECS
                );
                return Err(DxError::from(DxErrorInner::ExternalService(format!(
                    "LoTW: tqsl ({}) timed out after {}s",
                    self.tqsl_path, UPLOAD_TIMEOUT_SECS
                ))));
            }
        };

        // Always attempt cleanup on the success path, ignoring errors.
        let _ = tokio::fs::remove_file(&path).await;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // tqsl exit code 0 = success. A combined-output mention of "duplicate"
        // is treated as a non-fatal duplicate (we pass -a compliant, but surface it).
        if matches!(output.status.code(), Some(8 | 9)) {
            Ok(QsoUploadOutcome::Duplicate)
        } else if output.status.success() {
            let combined = format!("{} {}", stdout, stderr).to_lowercase();
            if combined.contains("duplicate") {
                Ok(QsoUploadOutcome::Duplicate)
            } else {
                Ok(QsoUploadOutcome::Logged)
            }
        } else {
            Err(DxError::from(DxErrorInner::ExternalService(format!(
                "LoTW: tqsl exited with {}",
                output.status
            ))))
        }
    }
}

// ---------------------------------------------------------------------------
// Wavelog (API v2, PAN-570)
// ---------------------------------------------------------------------------

/// The Wavelog API v2 QSO endpoint, below the install's base URL.
const WAVELOG_QSO_PATH: &str = "/index.php/api/v2/qso";
/// The Wavelog API v2 token-introspection endpoint.
const WAVELOG_TOKEN_PATH: &str = "/index.php/api/v2/token";

/// Client for the operator's own Wavelog server (API v2, Wavelog 3.1.0 or
/// later, PAN-570).
///
/// One `POST <base>/index.php/api/v2/qso` per contact with
/// `Authorization: Bearer <token>` and body
/// `{"import_type":"adif","station_profile_id":N,"adif":"<record>"}`.
///
/// Redirects are never followed: [`WavelogClient::new`] turns them off on the
/// caller's builder, so the token never reaches another host and a redirect
/// to a login page is never mistaken for an accepted upload. The token never
/// appears in an error text. No `Debug`: the token must not be printable.
pub struct WavelogClient {
    token: String,
    station_profile_id: u32,
    qso_endpoint: String,
    token_endpoint: String,
    endpoint_label: String,
    client: Client,
}

/// What `GET /index.php/api/v2/token` says about the configured token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavelogTokenInfo {
    /// Granted scopes, e.g. `qso:write`.
    pub scopes: Vec<String>,
    /// Expiry as Wavelog prints it; `None` for a token that never expires.
    pub expires_at: Option<String>,
}

/// The answer to a dry-run import (`"dryrun": true`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavelogDryRun {
    /// 200 with `data.dryrun`: the record parsed and nothing was imported.
    Parsed(u64),
    /// The server imported the record anyway (201, or `imported >= 1`).
    Imported,
}

/// Why a Wavelog settings probe (`token_info`, `dry_run`) failed. Never holds
/// the token or the URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WavelogProbeError {
    /// A non-2xx answer (3xx included): the status and the error envelope's
    /// `error.code`, when there was one.
    Status {
        /// HTTP status code.
        status: u16,
        /// `error.code`, e.g. `invalid_token`.
        code: Option<String>,
    },
    /// No answer: `timed out`, `connection failed`, or another short reason.
    Unreachable(String),
    /// A 2xx that is not the documented API v2 envelope.
    Unrecognised(String),
}

impl std::fmt::Display for WavelogProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status { status, code } => match code {
                Some(code) => write!(f, "HTTP {status} {code}"),
                None => write!(f, "HTTP {status}"),
            },
            Self::Unreachable(reason) => write!(f, "unreachable ({reason})"),
            Self::Unrecognised(reason) => write!(f, "unrecognised answer ({reason})"),
        }
    }
}

impl std::error::Error for WavelogProbeError {}

#[derive(serde::Deserialize)]
struct WavelogEnvelope<T> {
    data: T,
}

#[derive(serde::Deserialize)]
struct WavelogImport {
    #[serde(default)]
    parsed: u64,
    imported: u64,
    #[serde(default)]
    skipped: u64,
    #[serde(default)]
    messages: Vec<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct WavelogDryRunData {
    #[serde(default)]
    dryrun: bool,
    #[serde(default)]
    parsed: u64,
    #[serde(default)]
    imported: u64,
    #[serde(default)]
    skipped: u64,
}

/// Whether a send failed because the PAN-361 resolve-time guard refused
/// every address the server name resolved to.
fn resolver_refused(error: &reqwest::Error) -> bool {
    let mut source = std::error::Error::source(error);
    while let Some(s) = source {
        if s.to_string().contains("no public address") {
            return true;
        }
        source = s.source();
    }
    false
}

#[derive(serde::Deserialize)]
struct WavelogTokenData {
    scopes: Vec<String>,
    #[serde(default)]
    expires_at: Option<String>,
}

#[derive(serde::Deserialize)]
struct WavelogErrorEnvelope {
    error: WavelogErrorBody,
}

#[derive(serde::Deserialize)]
struct WavelogErrorBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn wavelog_message_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => map
            .get("message")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string()),
        other => other.to_string(),
    }
}

impl WavelogClient {
    /// Build a client for the Wavelog install at `base_url` (`http` or
    /// `https`, optional sub-path). `builder` may carry a resolver (the
    /// PAN-361 private-target guard); the timeout and the no-redirect policy
    /// are set here and override anything the caller set.
    pub fn new(
        base_url: &str,
        token: String,
        station_profile_id: u32,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self> {
        let refused = || {
            DxError::from(DxErrorInner::Configuration(
                "Wavelog URL must be an http or https address with a host".to_string(),
            ))
        };
        let parsed = url::Url::parse(base_url.trim()).map_err(|_| refused())?;
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(refused)?;
        // A user name or password in the URL would become a second
        // `Authorization` header next to the bearer token.
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(refused());
        }
        let port = parsed.port_or_known_default().ok_or_else(refused)?;
        let endpoint_label = format!("{host}:{port}");
        let base = parsed.as_str().trim_end_matches('/').to_string();
        let client = builder
            .timeout(Duration::from_secs(UPLOAD_TIMEOUT_SECS))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(DxError::from)?;
        Ok(Self {
            token,
            station_profile_id,
            qso_endpoint: format!("{base}{WAVELOG_QSO_PATH}"),
            token_endpoint: format!("{base}{WAVELOG_TOKEN_PATH}"),
            endpoint_label,
            client,
        })
    }

    /// `host:port` of the configured server, for operator-facing text.
    pub fn endpoint_label(&self) -> String {
        self.endpoint_label.clone()
    }

    fn secrets(&self) -> Vec<String> {
        if self.token.is_empty() {
            Vec::new()
        } else {
            form_spellings(&self.token)
        }
    }

    fn scrub(&self, text: &str) -> String {
        let spellings = self.secrets();
        let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
        sanitized(text, &refs)
    }

    fn import_body(&self, adif_record: &str, dryrun: bool) -> String {
        let mut body = serde_json::json!({
            "import_type": "adif",
            "station_profile_id": self.station_profile_id,
            "adif": adif_record,
        });
        if dryrun {
            body["dryrun"] = serde_json::Value::Bool(true);
        }
        body.to_string()
    }

    async fn post_import(
        &self,
        adif_record: &str,
        dryrun: bool,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        self.client
            .post(&self.qso_endpoint)
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(self.import_body(adif_record, dryrun))
            .send()
            .await
    }

    /// `code: message` from an API v2 error envelope, else the scrubbed body.
    fn error_detail(&self, body: &str) -> String {
        match serde_json::from_str::<WavelogErrorEnvelope>(body) {
            Ok(envelope) => {
                let code = envelope.error.code.unwrap_or_default();
                let message = envelope.error.message.unwrap_or_default();
                let text = match (code.is_empty(), message.is_empty()) {
                    (false, false) => format!("{code}: {message}"),
                    (false, true) => code,
                    (true, false) => message,
                    (true, true) => body.to_string(),
                };
                self.scrub(&text)
            }
            Err(_) => self.scrub(body),
        }
    }

    /// Upload one ADIF record. `Logged` when Wavelog imported it, `Duplicate`
    /// when it skipped it with no error message. A refusal carries its
    /// [`UploadFailureClass`]; a redirect, 401/403 and 404/405 are
    /// `LoginRejected` (fixing them needs a config change), a non-envelope
    /// 2xx is `Transient`. **The token is in no error.**
    pub async fn upload_adif(&self, adif_record: &str) -> Result<QsoUploadOutcome> {
        let response = match self.post_import(adif_record, false).await {
            Ok(response) => response,
            // The PAN-361 resolve-time guard refused every address: retrying
            // cannot help until the operator changes the config.
            Err(e) if resolver_refused(&e) => {
                return Err(DxError::from(DxErrorInner::Upload {
                    class: UploadFailureClass::LoginRejected,
                    message: "Wavelog upload refused: the server name resolved to no public address; set network.wavelog.allow_private_targets = true to accept it".to_string(),
                }));
            }
            Err(e) => return Err(NetworkError::from(e).into()),
        };
        let status = response.status();
        let upload =
            |class, message: String| Err(DxError::from(DxErrorInner::Upload { class, message }));
        if status.is_redirection() {
            return upload(
                UploadFailureClass::LoginRejected,
                format!(
                    "Wavelog upload redirected the request (HTTP {status}); set network.wavelog.url to the address the server redirects to"
                ),
            );
        }
        if !status.is_success() {
            let body = body::error_text(response).await.unwrap_or_default();
            let detail = self.error_detail(&body);
            return match status.as_u16() {
                401 => upload(
                    UploadFailureClass::LoginRejected,
                    format!("Wavelog authentication failed: HTTP {status} — {detail}"),
                ),
                403 => upload(
                    UploadFailureClass::LoginRejected,
                    format!("Wavelog refused the token: HTTP {status} — {detail}"),
                ),
                404 | 405 => upload(
                    UploadFailureClass::LoginRejected,
                    format!(
                        "Wavelog API v2 not found: HTTP {status} — {detail}; check network.wavelog.url (Wavelog 3.1.0 or later is needed)"
                    ),
                ),
                code => upload(
                    upload_failure_class_for_status(code),
                    format!("Wavelog upload failed: HTTP {status} — {detail}"),
                ),
            };
        }
        let body = body::text_within(response, UPLOAD_MAX_BODY_BYTES).await?;
        self.parse_import(&body)
    }

    fn parse_import(&self, body: &str) -> Result<QsoUploadOutcome> {
        let Ok(envelope) = serde_json::from_str::<WavelogEnvelope<WavelogImport>>(body) else {
            return Err(DxError::from(DxErrorInner::Upload {
                class: UploadFailureClass::Transient,
                message: format!(
                    "Wavelog upload failed: the answer is not a Wavelog API v2 result — {}",
                    self.scrub(body)
                ),
            }));
        };
        let data = envelope.data;
        if data.imported >= 1 {
            debug!("Wavelog upload accepted");
            return Ok(QsoUploadOutcome::Logged);
        }
        if data.skipped >= 1 && data.messages.is_empty() {
            debug!("Wavelog upload skipped as a duplicate");
            return Ok(QsoUploadOutcome::Duplicate);
        }
        let first = data
            .messages
            .first()
            .map(wavelog_message_text)
            .unwrap_or_else(|| "no message".to_string());
        warn!("Wavelog imported nothing from the uploaded record");
        Err(DxError::from(DxErrorInner::Upload {
            class: UploadFailureClass::RecordRejected,
            message: format!(
                "Wavelog imported nothing (parsed {}, skipped {}): {}",
                data.parsed,
                data.skipped,
                self.scrub(&first)
            ),
        }))
    }

    fn unreachable(&self, error: reqwest::Error) -> WavelogProbeError {
        if error.is_timeout() {
            return WavelogProbeError::Unreachable("timed out".to_string());
        }
        if resolver_refused(&error) {
            return WavelogProbeError::Unreachable(
                "host resolved to no public address".to_string(),
            );
        }
        if error.is_connect() {
            return WavelogProbeError::Unreachable("connection failed".to_string());
        }
        WavelogProbeError::Unreachable(self.scrub(&NetworkError::from(error).to_string()))
    }

    /// A safe `error.code`: a short identifier that is not the token.
    fn probe_code(&self, body: &str) -> Option<String> {
        let code = serde_json::from_str::<WavelogErrorEnvelope>(body)
            .ok()?
            .error
            .code?;
        let plain = !code.is_empty()
            && code.len() <= 64
            && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let leaks = !self.token.is_empty()
            && (code.contains(&self.token) || (code.len() > 8 && self.token.contains(&code)));
        (plain && !leaks).then_some(code)
    }

    async fn probe_answer(
        &self,
        response: reqwest::Response,
    ) -> std::result::Result<(u16, String), WavelogProbeError> {
        let status = response.status();
        if !status.is_success() {
            let code = if status.is_redirection() {
                None
            } else {
                body::error_text(response)
                    .await
                    .ok()
                    .and_then(|b| self.probe_code(&b))
            };
            return Err(WavelogProbeError::Status {
                status: status.as_u16(),
                code,
            });
        }
        let body = body::text_within(response, UPLOAD_MAX_BODY_BYTES)
            .await
            .map_err(|e| WavelogProbeError::Unrecognised(self.scrub(&e.to_string())))?;
        Ok((status.as_u16(), body))
    }

    /// `GET /index.php/api/v2/token`: the token's scopes and expiry. Creates
    /// nothing.
    pub async fn token_info(&self) -> std::result::Result<WavelogTokenInfo, WavelogProbeError> {
        let response = self
            .client
            .get(&self.token_endpoint)
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| self.unreachable(e))?;
        let (_, body) = self.probe_answer(response).await?;
        let envelope = serde_json::from_str::<WavelogEnvelope<WavelogTokenData>>(&body)
            .map_err(|_| WavelogProbeError::Unrecognised(self.scrub(&body)))?;
        Ok(WavelogTokenInfo {
            scopes: envelope.data.scopes,
            expires_at: envelope.data.expires_at,
        })
    }

    /// `POST /index.php/api/v2/qso` with `"dryrun": true`: proves the token,
    /// its scope, the station profile and ADIF parsing without importing.
    pub async fn dry_run(
        &self,
        adif_record: &str,
    ) -> std::result::Result<WavelogDryRun, WavelogProbeError> {
        let response = self
            .post_import(adif_record, true)
            .await
            .map_err(|e| self.unreachable(e))?;
        let (status, body) = self.probe_answer(response).await?;
        if status == 201 {
            return Ok(WavelogDryRun::Imported);
        }
        let data = serde_json::from_str::<WavelogEnvelope<WavelogDryRunData>>(&body)
            .map_err(|_| WavelogProbeError::Unrecognised(self.scrub(&body)))?
            .data;
        // A server that ignores `dryrun` imports the test record, or skips it
        // as a duplicate of one an earlier check imported.
        if data.imported >= 1 || (!data.dryrun && data.skipped >= 1) {
            Ok(WavelogDryRun::Imported)
        } else if data.dryrun {
            Ok(WavelogDryRun::Parsed(data.parsed))
        } else {
            Err(WavelogProbeError::Unrecognised(self.scrub(&body)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clublog_client_constructs() {
        let c = ClubLogClient::new("op@example.com", "secret", "K5ARH", "appkey")
            .with_endpoint("http://127.0.0.1:0/realtime.php");
        assert_eq!(c.email, "op@example.com");
        assert_eq!(c.callsign, "K5ARH");
        assert!(c.endpoint.ends_with("/realtime.php"));
    }

    #[test]
    fn qrz_client_constructs() {
        let c = QrzLogbookClient::new("qrzkey").with_endpoint("http://127.0.0.1:0/api");
        assert_eq!(c.api_key, "qrzkey");
        assert!(c.endpoint.ends_with("/api"));
    }

    #[test]
    fn parse_qrz_ok_with_logid() {
        let out = parse_qrz_response("RESULT=OK&LOGID=130877825&COUNT=1").unwrap();
        assert_eq!(
            out,
            QrzInsertOutcome::Inserted {
                logid: Some("130877825".to_string())
            }
        );
    }

    #[test]
    fn parse_qrz_ok_without_logid() {
        let out = parse_qrz_response("RESULT=OK").unwrap();
        assert_eq!(out, QrzInsertOutcome::Inserted { logid: None });
    }

    #[test]
    fn parse_qrz_replace_is_duplicate() {
        let out = parse_qrz_response("RESULT=REPLACE&COUNT=1&LOGID=42").unwrap();
        assert_eq!(out, QrzInsertOutcome::Duplicate { reason: None });
    }

    #[test]
    fn parse_qrz_fail_duplicate_is_nonfatal() {
        // Plain duplicate without OPTION=REPLACE: FAIL + REASON mentioning dup.
        let out = parse_qrz_response(
            "RESULT=FAIL&REASON=Unable+to+add+QSO+to+database%3A+duplicate&COUNT=0",
        )
        .unwrap();
        match out {
            QrzInsertOutcome::Duplicate { reason } => {
                assert!(reason.unwrap().to_lowercase().contains("duplicate"));
            }
            other => panic!("expected Duplicate, got {other:?}"),
        }
    }

    #[test]
    fn parse_qrz_fail_other_is_error() {
        let err = parse_qrz_response("RESULT=FAIL&REASON=Missing+band").unwrap_err();
        let msg = err.to_string();
        assert!(msg.to_lowercase().contains("missing band"), "msg: {msg}");
    }

    #[test]
    fn parse_qrz_auth_is_error() {
        let err = parse_qrz_response("RESULT=AUTH").unwrap_err();
        assert!(err.to_string().to_uppercase().contains("AUTH"));
    }

    #[test]
    fn parse_qrz_unknown_is_error() {
        let err = parse_qrz_response("FOO=BAR").unwrap_err();
        assert!(matches!(err.kind(), DxErrorInner::Parse(_)));
    }

    #[test]
    fn parse_qrz_status_alias_ok() {
        // Defensive: tolerate STATUS as an alias for RESULT.
        let out = parse_qrz_response("STATUS=OK&LOGID=7").unwrap();
        assert_eq!(
            out,
            QrzInsertOutcome::Inserted {
                logid: Some("7".to_string())
            }
        );
    }

    #[test]
    fn parse_qrz_case_insensitive_keys() {
        let out = parse_qrz_response("result=ok&logid=99").unwrap();
        assert_eq!(
            out,
            QrzInsertOutcome::Inserted {
                logid: Some("99".to_string())
            }
        );
    }

    #[test]
    fn url_decode_handles_percent_and_plus() {
        assert_eq!(url_decode("a+b%3Ac"), "a b:c");
        assert_eq!(url_decode("plain"), "plain");
        // Malformed escape is passed through, not panicked on.
        assert_eq!(url_decode("100%"), "100%");
    }

    // --- eQSL ---

    #[test]
    fn eqsl_client_constructs() {
        let c = EqslClient::new("K5ARH", "secret", Some("HOME".to_string()))
            .with_endpoint("http://127.0.0.1:0/importADIF.cfm");
        assert_eq!(c.username, "K5ARH");
        assert_eq!(c.qth_nickname.as_deref(), Some("HOME"));
        assert!(c.endpoint.ends_with("/importADIF.cfm"));
    }

    #[test]
    fn eqsl_empty_qth_nickname_is_none() {
        let c = EqslClient::new("K5ARH", "secret", Some(String::new()));
        assert!(c.qth_nickname.is_none());
    }

    #[test]
    fn eqsl_payload_embeds_credentials_in_header() {
        let c = EqslClient::new("K5ARH", "pw123", Some("HOME".to_string()));
        let payload = c.build_payload("<CALL:5>JA1AB<EOR>\n");
        assert!(payload.contains("<EQSL_USER:5>K5ARH"));
        assert!(payload.contains("<EQSL_PSWD:5>pw123"));
        assert!(payload.contains("<EQSL_QTHNICKNAME:4>HOME"));
        assert!(payload.contains("<EOH>"));
        // The record follows the header.
        assert!(payload.contains("<CALL:5>JA1AB<EOR>"));
        let eoh = payload.find("<EOH>").unwrap();
        let call = payload.find("<CALL").unwrap();
        assert!(eoh < call, "record must come after <EOH>");
    }

    #[test]
    fn eqsl_payload_omits_nickname_when_absent() {
        let c = EqslClient::new("K5ARH", "pw", None);
        let payload = c.build_payload("<CALL:5>JA1AB<EOR>");
        assert!(!payload.contains("EQSL_QTHNICKNAME"));
    }

    #[test]
    fn parse_eqsl_added_is_logged() {
        let out = parse_eqsl_response("Result: 1 out of 1 records added").unwrap();
        assert_eq!(out, QsoUploadOutcome::Logged);
    }

    #[test]
    fn parse_eqsl_duplicate_is_nonfatal() {
        let out =
            parse_eqsl_response("Result: 1 out of 1 records: Duplicate, marked as such").unwrap();
        assert_eq!(out, QsoUploadOutcome::Duplicate);
    }

    #[test]
    fn parse_eqsl_bad_login_is_error() {
        let err = parse_eqsl_response("Error: Bad username/password").unwrap_err();
        assert!(matches!(
            err.kind(),
            DxErrorInner::Upload {
                class: UploadFailureClass::LoginRejected,
                ..
            }
        ));
    }

    #[test]
    fn parse_eqsl_unknown_is_error() {
        let err = parse_eqsl_response("<html>something unexpected</html>").unwrap_err();
        assert!(matches!(err.kind(), DxErrorInner::Parse(_)));
    }

    #[test]
    fn adif_field_renders_length() {
        assert_eq!(adif_field("EQSL_USER", "K5ARH"), "<EQSL_USER:5>K5ARH");
        assert_eq!(adif_field("X", ""), "<X:0>");
    }

    // --- LoTW (command-line construction only; this test suite never
    // executes tqsl — the invocation itself was verified live against a
    // real TQSL 2.8.6 install/certificate, see build_args' doc comment) ---

    #[test]
    fn lotw_client_constructs() {
        let c = LotwClient::new("/usr/bin/tqsl", "Home Station");
        assert_eq!(c.tqsl_path, "/usr/bin/tqsl");
        assert_eq!(c.station_location, "Home Station");
    }

    #[test]
    fn lotw_build_args_matches_expected_invocation() {
        let c = LotwClient::new("/usr/bin/tqsl", "Home Station");
        let args = c.build_args("/tmp/x.adi");
        // tqsl -a all -d -x -u -l "Home Station" /tmp/x.adi
        assert_eq!(
            args,
            vec![
                "-a".to_string(),
                "compliant".to_string(),
                "-d".to_string(),
                "-x".to_string(),
                "-u".to_string(),
                "-l".to_string(),
                "Home Station".to_string(),
                "/tmp/x.adi".to_string(),
            ]
        );
    }

    #[test]
    fn lotw_build_args_includes_batch_exit_flag() {
        // PAN-65: `-x` is the flag that makes tqsl exit after processing
        // instead of starting its interactive GUI — its absence was the
        // root cause of orphaned tqsl windows accumulating per QSO.
        let c = LotwClient::new("/usr/bin/tqsl", "Home Station");
        let args = c.build_args("/tmp/x.adi");
        assert!(args.contains(&"-x".to_string()));
    }

    #[test]
    fn lotw_build_args_preserves_station_location_spaces() {
        let c = LotwClient::new("tqsl", "My Multi Word Location");
        let args = c.build_args("/tmp/y.adi");
        // The station location is passed as a single argv element (no shell
        // splitting), so embedded spaces are preserved.
        assert!(args.contains(&"My Multi Word Location".to_string()));
    }

    // ----- Byte budget: bodies are read only up to their budget. -------------

    use crate::body::MAX_ERROR_BODY_BYTES;
    use crate::test_support::{serve_chunked, served};

    const MIB: usize = 1024 * 1024;
    const STATUS_500: &str = "HTTP/1.1 500 Internal Server Error";
    const STATUS_200: &str = "HTTP/1.1 200 OK";

    fn clublog_at(addr: std::net::SocketAddr) -> ClubLogClient {
        ClubLogClient::new("op@example.com", "secret", "K5ARH", "appkey")
            .with_endpoint(format!("http://{addr}/realtime.php"))
    }

    fn qrz_logbook_at(addr: std::net::SocketAddr) -> QrzLogbookClient {
        QrzLogbookClient::new("qrzkey").with_endpoint(format!("http://{addr}/api"))
    }

    fn eqsl_at(addr: std::net::SocketAddr) -> EqslClient {
        EqslClient::new("K5ARH", "secret", None).with_endpoint(format!("http://{addr}/import"))
    }

    const RECORD: &str = "<CALL:5>K1ABC<BAND:3>20m<MODE:3>FT8<EOR>";

    #[tokio::test]
    async fn clublog_error_body_is_bounded() {
        let (addr, h) = serve_chunked(STATUS_500, b"", 64 * MIB);
        let err = clublog_at(addr).upload_adif(RECORD).await.unwrap_err();
        let DxErrorInner::Upload { message: msg, .. } = err.kind() else {
            panic!("expected ExternalService, got {err:?}");
        };
        assert!(msg.starts_with("ClubLog upload failed: HTTP 500"), "{msg}");
        assert!(msg.len() < MAX_ERROR_BODY_BYTES + 64, "len {}", msg.len());
        let s = served(h).await;
        assert!(!s.completed && s.written < 32 * MIB, "wrote {}", s.written);
    }

    #[tokio::test]
    async fn qrz_logbook_success_body_over_budget_is_refused() {
        let (addr, h) = serve_chunked(STATUS_200, b"RESULT=OK&LOGID=1", 64 * MIB);
        let err = qrz_logbook_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert!(
            matches!(err.kind(), DxErrorInner::ResponseTooLarge { limit } if *limit == UPLOAD_MAX_BODY_BYTES),
            "got {err:?}"
        );
        let s = served(h).await;
        assert!(!s.completed && s.written < 32 * MIB, "wrote {}", s.written);
    }

    #[tokio::test]
    async fn qrz_logbook_error_body_is_bounded() {
        let (addr, h) = serve_chunked(STATUS_500, b"", 64 * MIB);
        let err = qrz_logbook_at(addr).upload_adif(RECORD).await.unwrap_err();
        let DxErrorInner::Upload { message: msg, .. } = err.kind() else {
            panic!("expected ExternalService, got {err:?}");
        };
        assert!(
            msg.starts_with("QRZ Logbook upload failed: HTTP 500"),
            "{msg}"
        );
        assert!(msg.len() < MAX_ERROR_BODY_BYTES + 64, "len {}", msg.len());
        let s = served(h).await;
        assert!(!s.completed && s.written < 32 * MIB, "wrote {}", s.written);
    }

    #[tokio::test]
    async fn qrz_logbook_chunked_ok_still_parses() {
        let (addr, h) = serve_chunked(STATUS_200, b"RESULT=OK&LOGID=123", 0);
        let outcome = qrz_logbook_at(addr).upload_adif(RECORD).await.unwrap();
        assert_eq!(
            outcome,
            QrzInsertOutcome::Inserted {
                logid: Some("123".to_string())
            }
        );
        assert!(served(h).await.completed);
    }

    #[tokio::test]
    async fn eqsl_success_body_over_budget_is_refused() {
        let (addr, h) = serve_chunked(STATUS_200, b"Result: 1 out of 1 records added", 64 * MIB);
        let err = eqsl_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert!(
            matches!(err.kind(), DxErrorInner::ResponseTooLarge { limit } if *limit == UPLOAD_MAX_BODY_BYTES),
            "got {err:?}"
        );
        let s = served(h).await;
        assert!(!s.completed && s.written < 32 * MIB, "wrote {}", s.written);
    }

    #[tokio::test]
    async fn eqsl_error_body_is_bounded() {
        let (addr, h) = serve_chunked(STATUS_500, b"", 64 * MIB);
        let err = eqsl_at(addr).upload_adif(RECORD).await.unwrap_err();
        let DxErrorInner::Upload { message: msg, .. } = err.kind() else {
            panic!("expected ExternalService, got {err:?}");
        };
        assert!(msg.starts_with("eQSL upload failed: HTTP 500"), "{msg}");
        assert!(msg.len() < MAX_ERROR_BODY_BYTES + 64, "len {}", msg.len());
        let s = served(h).await;
        assert!(!s.completed && s.written < 32 * MIB, "wrote {}", s.written);
    }

    // ----- PAN-57: failure classes. -------------------------------------------

    use crate::test_support::{serve_raw, STATUS_503};

    fn status_response(code: u16, reason: &str) -> String {
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    #[test]
    fn status_classes_follow_the_retry_table() {
        use UploadFailureClass::*;
        for (s, want) in [
            (500, Transient),
            (502, Transient),
            (503, Transient),
            (504, Transient),
            (408, Transient),
            (425, Transient),
            (429, Transient),
            (401, LoginRejected),
            (403, LoginRejected),
            (400, RecordRejected),
            (404, RecordRejected),
            (405, RecordRejected),
            (409, RecordRejected),
            (413, RecordRejected),
            (422, RecordRejected),
            (302, Transient),
            (100, Transient),
        ] {
            assert_eq!(upload_failure_class_for_status(s), want, "status {s}");
        }
    }

    #[tokio::test]
    async fn clublog_503_is_transient_and_reads_as_before() {
        let addr = serve_raw(1, STATUS_503);
        let err = clublog_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert_eq!(err.upload_failure_class(), UploadFailureClass::Transient);
        assert_eq!(
            err.to_string(),
            "External service error: ClubLog upload failed: HTTP 503 Service Unavailable — "
        );
    }

    #[tokio::test]
    async fn clublog_401_is_login_rejected() {
        let addr = serve_raw(1, status_response(401, "Unauthorized"));
        let err = clublog_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::LoginRejected
        );
    }

    #[tokio::test]
    async fn clublog_400_is_record_rejected() {
        let addr = serve_raw(1, status_response(400, "Bad Request"));
        let err = clublog_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::RecordRejected
        );
    }

    #[tokio::test]
    async fn qrz_logbook_429_is_transient() {
        let addr = serve_raw(1, status_response(429, "Too Many Requests"));
        let err = qrz_logbook_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert_eq!(err.upload_failure_class(), UploadFailureClass::Transient);
        assert!(err.to_string().contains("HTTP 429"), "{err}");
    }

    #[tokio::test]
    async fn eqsl_403_is_login_rejected() {
        let addr = serve_raw(1, status_response(403, "Forbidden"));
        let err = eqsl_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::LoginRejected
        );
    }

    #[test]
    fn parse_qrz_auth_is_login_rejected() {
        let err = parse_qrz_response("RESULT=AUTH").unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::LoginRejected
        );
        assert!(matches!(err.kind(), DxErrorInner::Upload { .. }));
    }

    #[test]
    fn parse_qrz_fail_other_is_record_rejected() {
        let err = parse_qrz_response("RESULT=FAIL&REASON=Missing+band").unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::RecordRejected
        );
    }

    #[test]
    fn parse_eqsl_bad_login_is_login_rejected() {
        let err = parse_eqsl_response("Error: Bad username/password").unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::LoginRejected
        );
    }

    #[test]
    fn unrecognised_responses_are_transient() {
        let qrz = parse_qrz_response("FOO=BAR").unwrap_err();
        assert!(matches!(qrz.kind(), DxErrorInner::Parse(_)));
        assert_eq!(qrz.upload_failure_class(), UploadFailureClass::Transient);
        let eqsl = parse_eqsl_response("<html>maintenance</html>").unwrap_err();
        assert!(matches!(eqsl.kind(), DxErrorInner::Parse(_)));
        assert_eq!(eqsl.upload_failure_class(), UploadFailureClass::Transient);
    }

    #[tokio::test]
    async fn connection_refused_is_transient() {
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let err = clublog_at(dead).upload_adif(RECORD).await.unwrap_err();
        assert!(matches!(err.kind(), DxErrorInner::Network(_)), "{err:?}");
        assert_eq!(err.upload_failure_class(), UploadFailureClass::Transient);
    }

    #[tokio::test]
    async fn oversized_success_body_is_record_rejected() {
        let (addr, h) = serve_chunked(STATUS_200, b"RESULT=OK", 64 * MIB);
        let err = qrz_logbook_at(addr).upload_adif(RECORD).await.unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::RecordRejected
        );
        let _ = served(h).await;
    }

    #[tokio::test]
    async fn classified_errors_never_carry_credentials() {
        let errs = [
            clublog_at(serve_raw(1, status_response(401, "Unauthorized")))
                .upload_adif(RECORD)
                .await
                .unwrap_err(),
            qrz_logbook_at(serve_raw(1, status_response(401, "Unauthorized")))
                .upload_adif(RECORD)
                .await
                .unwrap_err(),
            eqsl_at(serve_raw(1, status_response(401, "Unauthorized")))
                .upload_adif(RECORD)
                .await
                .unwrap_err(),
        ];
        for err in errs {
            assert_eq!(
                err.upload_failure_class(),
                UploadFailureClass::LoginRejected
            );
            let shown = format!("{err} {err:?} {}", err.upload_failure_text());
            for secret in ["secret", "appkey", "qrzkey", "op@example.com"] {
                assert!(!shown.contains(secret), "{secret} leaked: {shown}");
            }
        }
    }

    #[test]
    fn upload_failure_text_drops_the_variant_prefix() {
        let err = DxError::from(DxErrorInner::Upload {
            class: UploadFailureClass::RecordRejected,
            message: "ClubLog upload failed: HTTP 400 Bad Request — nope".to_string(),
        });
        assert_eq!(
            err.upload_failure_text(),
            "ClubLog upload failed: HTTP 400 Bad Request — nope"
        );
        let parse = DxError::from(DxErrorInner::Parse("x".to_string()));
        assert_eq!(parse.upload_failure_text(), parse.to_string());
    }
}

#[cfg(test)]
#[path = "qso_upload/tests/tls_security_tests.rs"]
mod tls_security_tests;

#[cfg(test)]
#[path = "qso_upload/tests/error_redaction_tests.rs"]
mod error_redaction_tests;

#[cfg(test)]
#[path = "qso_upload/tests/wavelog_client_tests.rs"]
mod wavelog_client_tests;
