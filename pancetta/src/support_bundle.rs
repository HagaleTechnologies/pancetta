//! `pancetta support-bundle` (PAN-568): one redacted `.tar.gz` for a bug
//! report. The bundle holds an offline `doctor --json` report, the
//! effective configuration with every secret replaced by `<redacted>`,
//! version details, the `pancetta.log` files changed in the last 24 hours
//! (at most 20 MiB in all) and a manifest listing every other file, what
//! was left out and why.
//!
//! Redaction runs in two passes: by field (the one secret-field list in
//! `pancetta-config`, which also drives the PAN-363 `Debug` redaction), then
//! by value — every loaded secret value, raw and JSON- and TOML-escaped,
//! plus the home directory path and name — over every member. The command
//! writes only its `--output` file: no network socket, no rigctld
//! connection, no audio device, no instance lock, no log appends. An
//! existing file is never replaced, and the file is created exclusive with
//! owner-only permissions on Unix.

use anyhow::Context;
use flate2::write::GzEncoder;
use pancetta_config::Config;
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use toml_edit::visit_mut::{self, VisitMut};

/// Total uncompressed size cap across all bundle members (PAN-568).
pub const MAX_TOTAL_BYTES: usize = 20 * 1024 * 1024;

/// A log file older than this (relative to the bundle's creation time) is
/// left out (PAN-568).
pub const MAX_LOG_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Reserve for the manifest inside the size cap, so the fixed members and
/// their own listing always fit.
const MANIFEST_RESERVE: usize = 64 * 1024;

/// What the collector needs. `effective` is the effective-configuration
/// load the command already performed (`load_config_report`): its `Ok`
/// carries the merged config and the load report naming every source file,
/// its `Err` the load failure that leaves the config text and the logs out.
pub struct Request {
    pub data_dir: PathBuf,
    pub config_override: Option<PathBuf>,
    pub effective: Result<(Config, pancetta_config::LoadReport), pancetta_config::ConfigError>,
    pub home: Option<PathBuf>,
    pub now: SystemTime,
    pub version_line: String,
    pub max_total_bytes: usize,
    pub max_log_age: Duration,
}

/// One archive member, redacted and final.
pub(crate) struct Member {
    name: String,
    description: &'static str,
    contents: String,
    redactions: usize,
    truncated: bool,
    is_log: bool,
}

/// The collected, fully redacted bundle: members in archive order
/// (`manifest.json` first) plus what [`summary`] needs.
pub struct Bundle {
    members: Vec<Member>,
    secret_values: usize,
    home_redacted: bool,
    unparsed_note: Option<String>,
    created_unix: u64,
    max_total_bytes: usize,
    max_log_age_hours: u64,
}

/// Where every loaded secret value and the operator's home directory are
/// removed from text, in one pass.
struct Scrubber {
    values: Vec<String>,
    home: Option<HomeForms>,
}

/// Every textual form of the home directory the members can carry: the path
/// as displayed and the same path with its separators JSON-escaped.
struct HomeForms {
    path_forms: Vec<String>,
    name: Option<String>,
}

impl HomeForms {
    fn new(home: &Path) -> Self {
        // `HOME=/home/al/` is legal: a kept trailing separator would leave the
        // user name empty and miss `/home/al` at the end of a path.
        let displayed = home.display().to_string();
        let displayed = displayed.trim_end_matches(['/', '\\']).to_string();
        if displayed.is_empty() {
            return Self {
                path_forms: Vec::new(),
                name: None,
            };
        }
        let mut path_forms = vec![displayed.clone()];
        let escaped = displayed.replace('\\', "\\\\");
        if escaped != displayed {
            path_forms.push(escaped);
        }
        let name = displayed
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        Self { path_forms, name }
    }
}

impl Scrubber {
    /// Values already collected (merged config, doctor's config, each
    /// source file on its own) plus doctor's own config, normalized. Each
    /// non-empty value is searched raw, JSON-escaped and TOML-escaped, so a
    /// secret carrying `"`, `\` or a control character is removed from JSON
    /// log lines and TOML text too (PAN-568).
    fn from_values(
        mut values: Vec<String>,
        doctor_config: Option<&Config>,
        home: Option<&Path>,
    ) -> Self {
        if let Some(doctor_config) = doctor_config {
            values.extend(doctor_config.secret_values());
        }
        let mut escaped = Vec::with_capacity(values.len() * 2);
        for value in &values {
            if value.is_empty() {
                continue;
            }
            if let Ok(json) = serde_json::to_string(value) {
                escaped.push(json[1..json.len() - 1].to_string());
            }
            let toml_text = toml::Value::String(value.clone()).to_string();
            escaped.push(toml_text[1..toml_text.len() - 1].to_string());
        }
        values.extend(escaped);
        values.retain(|value| !value.is_empty());
        values.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        values.dedup();
        Self {
            values,
            home: home.map(HomeForms::new),
        }
    }

    /// Redact `text` and return it with the number of spans replaced.
    fn scrub(&self, text: &str) -> (String, usize) {
        let refs: Vec<&str> = self.values.iter().map(String::as_str).collect();
        let (mut text, mut count) = pancetta_core::error_redaction::redact_all(text, &refs);
        if let Some(home) = &self.home {
            for form in &home.path_forms {
                let (redacted, replaced) = replace_followed_by(&text, form, "~");
                text = redacted;
                count += replaced;
            }
            if let Some(name) = &home.name {
                let (redacted, replaced) =
                    replace_whole_word_case_insensitive(&text, name, "<home>");
                text = redacted;
                count += replaced;
            }
        }
        (text, count)
    }

    fn json(&self, report: &impl Serialize) -> String {
        serde_json::to_value(report)
            .and_then(|mut value| {
                self.scrub_json(&mut value);
                serde_json::to_string_pretty(&value)
            })
            .unwrap_or_else(|_| "{}".into())
    }

    /// JSON report keys are fixed schema. A redacted scalar becomes a string
    /// so the marker can never break JSON syntax.
    fn scrub_json(&self, value: &mut serde_json::Value) {
        use serde_json::Value;
        match value {
            Value::Object(fields) => {
                for field in fields.values_mut() {
                    self.scrub_json(field);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.scrub_json(item);
                }
            }
            Value::String(text) => *text = self.scrub(text).0,
            scalar => {
                let (redacted, count) = self.scrub(&scalar.to_string());
                if count != 0 {
                    *scalar = Value::String(redacted);
                }
            }
        }
    }
}

/// Drop the `null`s a JSON config can hold in a custom service's free-form
/// parameters. TOML has no null, so one would fail the whole `config.toml`.
fn drop_json_nulls(config: &mut Config) {
    fn clean(value: &mut serde_json::Value) {
        use serde_json::Value;
        match value {
            Value::Object(fields) => {
                fields.retain(|_, field| !field.is_null());
                fields.values_mut().for_each(clean);
            }
            Value::Array(items) => {
                items.retain(|item| !item.is_null());
                items.iter_mut().for_each(clean);
            }
            _ => {}
        }
    }
    for service in config.network.custom_services.values_mut() {
        service.parameters.retain(|_, value| !value.is_null());
        service.parameters.values_mut().for_each(clean);
    }
}

/// Edit parsed TOML values while retaining the config serializer's field order.
struct TomlScrubber<'a>(&'a Scrubber);

impl VisitMut for TomlScrubber<'_> {
    fn visit_table_like_mut(&mut self, table: &mut dyn toml_edit::TableLike) {
        // Custom service names and parameter keys can be user-supplied.
        let mut renames = Vec::new();
        for (key, field) in table.iter_mut() {
            self.visit_item_mut(field);
            let (redacted, count) = self.0.scrub(key.get());
            if count != 0 {
                renames.push((key.get().to_owned(), redacted));
            }
        }
        for (key, mut redacted) in renames {
            if let Some(field) = table.remove(&key) {
                while table.contains_key(&redacted) {
                    redacted.push('_');
                }
                table.insert(&redacted, field);
            }
        }
    }

    fn visit_value_mut(&mut self, value: &mut toml_edit::Value) {
        use toml_edit::Value;
        let scalar = match value {
            Value::String(text) => std::borrow::Cow::Borrowed(text.value().as_str()),
            Value::Integer(number) => number.display_repr(),
            Value::Float(number) => number.display_repr(),
            Value::Boolean(boolean) => boolean.display_repr(),
            Value::Datetime(datetime) => datetime.display_repr(),
            Value::Array(_) | Value::InlineTable(_) => {
                visit_mut::visit_value_mut(self, value);
                return;
            }
        };
        let (redacted, count) = self.0.scrub(&scalar);
        if count != 0 {
            let mut replacement = Value::from(redacted);
            std::mem::swap(replacement.decor_mut(), value.decor_mut());
            *value = replacement;
        }
    }
}

/// Replace every occurrence of `needle` with `marker` where the next byte
/// is not an ASCII letter, digit or `_`, so a home `/home/al` leaves
/// `/home/alice` alone (PAN-568).
fn replace_followed_by(text: &str, needle: &str, marker: &str) -> (String, usize) {
    if needle.is_empty() {
        return (text.to_string(), 0);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    let mut copied = 0usize;
    while let Some(offset) = text[copied..].find(needle) {
        let start = copied + offset;
        let end = start + needle.len();
        out.push_str(&text[copied..start]);
        let followed_by_word_byte =
            end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if followed_by_word_byte {
            out.push_str(&text[start..end]);
        } else {
            out.push_str(marker);
            count += 1;
        }
        copied = end;
    }
    out.push_str(&text[copied..]);
    (out, count)
}

/// Replace every whole-word occurrence of `needle` (both neighbours not an
/// ASCII letter, digit or `_`) with `marker`, ignoring ASCII case, so a
/// home named `ed` leaves `decoded` alone (PAN-568).
fn replace_whole_word_case_insensitive(text: &str, needle: &str, marker: &str) -> (String, usize) {
    if needle.is_empty() {
        return (text.to_string(), 0);
    }
    let lower: Vec<u8> = needle.as_bytes().to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    let mut copied = 0usize;
    let mut i = 0usize;
    while i + lower.len() <= bytes.len() {
        if !text.is_char_boundary(i)
            || !text.is_char_boundary(i + lower.len())
            || !bytes[i..i + lower.len()]
                .to_ascii_lowercase()
                .eq_ignore_ascii_case(&lower)
        {
            i += 1;
            continue;
        }
        let prev_is_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let end = i + lower.len();
        let next_is_word =
            end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if prev_is_word || next_is_word {
            i += 1;
            continue;
        }
        out.push_str(&text[copied..i]);
        out.push_str(marker);
        count += 1;
        copied = end;
        i = end;
    }
    out.push_str(&text[copied..]);
    (out, count)
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct Manifest {
    format: u32,
    created_utc: String,
    pancetta: String,
    data_dir: String,
    files: Vec<ManifestFile>,
    omitted: Vec<OmittedFile>,
    config: ConfigSection,
    doctor: DoctorSection,
    redaction: RedactionSection,
    limits: LimitsSection,
}

#[derive(Serialize)]
struct ManifestFile {
    name: String,
    bytes: usize,
    contents: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    redactions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
}

#[derive(Clone, Serialize)]
struct OmittedFile {
    name: String,
    reason: String,
}

#[derive(Serialize)]
struct ConfigSection {
    status: &'static str,
    sources: Vec<String>,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Serialize)]
struct DoctorSection {
    mode: &'static str,
    not_checked: Vec<&'static str>,
    rigctld_contacted: bool,
}

#[derive(Serialize)]
struct RedactionSection {
    secret_values: usize,
    home_directory: bool,
    marker: &'static str,
}

#[derive(Serialize)]
struct LimitsSection {
    max_total_bytes: usize,
    max_log_age_hours: u64,
}

// ---------------------------------------------------------------------------
// Collect
// ---------------------------------------------------------------------------

/// Collect and redact every member of the bundle. Opens no socket, device
/// or rig; reads only the config files and the allowlisted log files.
pub fn collect(request: &Request) -> Bundle {
    let created_unix = request
        .now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let created_utc = pancetta_core::time::UtcTimestamp::from_parts(
        created_unix as i64,
        request
            .now
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0),
    )
    .map(|t| t.to_rfc3339_z())
    .unwrap_or_default();

    // The path the doctor context (and the unparsed note) name.
    let config_path = request
        .config_override
        .clone()
        .unwrap_or_else(|| request.data_dir.join("pancetta.toml"));

    // The offline doctor report: the same 11 rows and schema as
    // `doctor --json`, with the rows that would reach outside the machine
    // marked "not checked". A load failure is described without its text.
    let ctx = crate::doctor::build_ctx_for_bundle(Some(config_path.clone()));
    let report = crate::doctor::DoctorReport::collect_offline(&ctx);

    // Config state drives the config member, the note and whether logs may
    // be read at all: an unparsed config's secrets cannot be read, so logs
    // that may hold them are left out.
    let mut unparsed_note = None;
    let mut config_status = "included";
    let mut sources = Vec::new();
    let mut warnings = Vec::new();
    let mut config_member = None;
    let mut secret_values = Vec::new();
    let mut allow_logs = true;

    match &request.effective {
        Ok((config, load_report)) => {
            sources = load_report
                .files
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            warnings = load_report.warnings.clone();
            secret_values.extend(config.secret_values());
            if let Some(doctor_config) = &ctx.config {
                secret_values.extend(doctor_config.secret_values());
            }
            // A value overridden by a later file can still sit in older logs.
            for file in &load_report.files {
                if let Ok(file_config) = Config::load_from_file(file) {
                    secret_values.extend(file_config.secret_values());
                }
            }
            if sources.is_empty() {
                // The station runs on built-in defaults: no config text to
                // show and none to hide.
                config_status = "not_found";
                allow_logs = true;
            } else {
                config_member = Some(config.redacted());
            }
        }
        Err(error) => {
            config_status = "unparsed";
            allow_logs = false;
            let path = match error {
                pancetta_config::ConfigError::FileLoad { path, .. } => path.display().to_string(),
                _ => config_path.display().to_string(),
            };
            let described = pancetta_config::describe_load_failure(&PathBuf::from(&path), error);
            unparsed_note = Some(format!(
                "The config file {path} {described}, so the config and the logs are left out. \
                 `pancetta config --validate` shows the error; fix it and run support-bundle \
                 again to include them."
            ));
        }
    }

    let scrubber =
        Scrubber::from_values(secret_values, ctx.config.as_ref(), request.home.as_deref());

    // Fixed members first; the logs get what remains of the cap.
    let mut members: Vec<Member> = Vec::new();
    let mut omitted: Vec<OmittedFile> = Vec::new();

    let version_txt = version_txt(request, created_utc.clone());
    let (version_txt, _) = scrubber.scrub(&version_txt);
    let doctor_json = scrubber.json(&report);
    let config_toml = config_member.and_then(|mut config: Config| {
        drop_json_nulls(&mut config);
        let document = toml::to_string_pretty(&config)
            .ok()
            .and_then(|text| text.parse::<toml_edit::DocumentMut>().ok());
        let Some(mut document) = document else {
            config_status = "unserializable";
            return None;
        };
        TomlScrubber(&scrubber).visit_document_mut(&mut document);
        let (heading, _) = scrubber.scrub(
            "pancetta support bundle: the configuration pancetta loads, with every secret replaced by \"<redacted>\".",
        );
        let (source, _) = scrubber.scrub(&format!("Read from: {}", sources.join(", ")));
        Some(format!("# {heading}\n# {}\n\n{document}", source.escape_debug()))
    });

    let fixed_bytes: usize =
        version_txt.len() + doctor_json.len() + config_toml.as_ref().map_or(0, |text| text.len());
    // The manifest reserve yields to a cap smaller than itself, so a test
    // with a 4 KiB cap still admits logs.
    let reserve = MANIFEST_RESERVE.min(request.max_total_bytes / 8);
    let log_budget = request
        .max_total_bytes
        .saturating_sub(fixed_bytes + reserve);

    let logs = if allow_logs {
        collect_logs(request, log_budget, &scrubber, &mut omitted)
    } else {
        for entry in log_candidates(request) {
            omitted.push(OmittedFile {
                name: format!("logs/{}", entry.name),
                reason: "the config could not be parsed, so secrets could not be removed from logs"
                    .to_string(),
            });
        }
        Vec::new()
    };
    if config_status == "unparsed" {
        omitted.push(OmittedFile {
            name: "config.toml".to_string(),
            reason: "the config could not be parsed".to_string(),
        });
    }
    if config_status == "unserializable" {
        omitted.push(OmittedFile {
            name: "config.toml".to_string(),
            reason: "the config could not be written as TOML".to_string(),
        });
    }

    members.push(Member {
        name: "version.txt".into(),
        description: "build and system details",
        contents: version_txt,
        redactions: 0,
        truncated: false,
        is_log: false,
    });
    members.push(Member {
        name: "doctor.json".into(),
        description: "pancetta doctor --json, run offline",
        contents: doctor_json,
        redactions: 0,
        truncated: false,
        is_log: false,
    });
    if let Some(config_toml) = config_toml {
        members.push(Member {
            name: "config.toml".into(),
            description: "effective configuration, secrets replaced by <redacted>",
            contents: config_toml,
            redactions: 0,
            truncated: false,
            is_log: false,
        });
    }
    members.extend(logs);

    // The manifest is built last (it needs the other sizes) and passes
    // through the same redaction pass as every member.
    let mut manifest_json = build_manifest_json(
        &scrubber,
        &members,
        &report,
        created_utc.clone(),
        &omitted,
        &request.version_line,
        &request.data_dir,
        &sources,
        &warnings,
        config_status,
        unparsed_note.as_deref(),
        scrubber.values.len(),
        request.home.is_some(),
        request.max_total_bytes,
        request.max_log_age.as_secs() / 3600,
    );

    // The cap covers every member including the manifest itself: if the
    // sum is over, whole lines are cut from the front of the newest log
    // (it keeps its newest lines) and the manifest is rebuilt — removing
    // content can only shrink it, so one pass lands at or under the cap.
    if members.iter().any(|member| member.is_log) {
        let mut guard = 0;
        while member_total(&members) + manifest_json.len() > request.max_total_bytes && guard < 64 {
            guard += 1;
            let overage = member_total(&members) + manifest_json.len() - request.max_total_bytes;
            if !shave_newest_log(&mut members, overage, &mut omitted) {
                break;
            }
            manifest_json = build_manifest_json(
                &scrubber,
                &members,
                &report,
                created_utc.clone(),
                &omitted,
                &request.version_line,
                &request.data_dir,
                &sources,
                &warnings,
                config_status,
                unparsed_note.as_deref(),
                scrubber.values.len(),
                request.home.is_some(),
                request.max_total_bytes,
                request.max_log_age.as_secs() / 3600,
            );
        }
    }

    members.insert(
        0,
        Member {
            name: "manifest.json".into(),
            description: "what is in this bundle and what was left out",
            contents: manifest_json,
            redactions: 0,
            truncated: false,
            is_log: false,
        },
    );

    Bundle {
        members,
        secret_values: scrubber.values.len(),
        home_redacted: request.home.is_some(),
        unparsed_note,
        created_unix,
        max_total_bytes: request.max_total_bytes,
        max_log_age_hours: request.max_log_age.as_secs() / 3600,
    }
}

/// Uncompressed size of every member except the manifest, which is sized
/// separately while the cap is enforced.
fn member_total(members: &[Member]) -> usize {
    members.iter().map(|member| member.contents.len()).sum()
}

/// Serialize the manifest for the members as they stand now. `omitted`
/// entries are carried in by the collector through `omitted` above; the
/// manifest's `files` list names every member except itself.
#[allow(clippy::too_many_arguments)]
fn build_manifest_json(
    scrubber: &Scrubber,
    members: &[Member],
    report: &crate::doctor::DoctorReport,
    created_utc: String,
    omitted: &[OmittedFile],
    version_line: &str,
    data_dir: &Path,
    sources: &[String],
    warnings: &[String],
    config_status: &'static str,
    unparsed_note: Option<&str>,
    secret_values: usize,
    home_directory: bool,
    max_total_bytes: usize,
    max_log_age_hours: u64,
) -> String {
    let files: Vec<ManifestFile> = members
        .iter()
        .map(|member| ManifestFile {
            name: member.name.clone(),
            bytes: member.contents.len(),
            contents: member.description,
            redactions: member.is_log.then_some(member.redactions),
            truncated: member.truncated.then_some(true),
        })
        .collect();
    let manifest = Manifest {
        format: 1,
        created_utc,
        pancetta: version_line.to_string(),
        data_dir: data_dir.display().to_string(),
        files,
        omitted: omitted.to_vec(),
        config: ConfigSection {
            status: config_status,
            sources: sources.to_vec(),
            warnings: warnings.to_vec(),
            note: unparsed_note.map(str::to_string),
        },
        doctor: DoctorSection {
            mode: "offline",
            not_checked: report.not_checked(),
            rigctld_contacted: false,
        },
        redaction: RedactionSection {
            secret_values,
            home_directory,
            marker: "<redacted>",
        },
        limits: LimitsSection {
            max_total_bytes,
            max_log_age_hours,
        },
    };
    scrubber.json(&manifest)
}

/// Cut whole lines from the front of the newest log member until at least
/// `overage` bytes are gone. Returns false when nothing could be cut.
fn shave_newest_log(
    members: &mut Vec<Member>,
    overage: usize,
    omitted: &mut Vec<OmittedFile>,
) -> bool {
    let newest = members
        .iter()
        .filter(|member| member.is_log)
        .max_by(|a, b| b.name.cmp(&a.name))
        .map(|member| member.name.clone());
    let Some(newest_name) = newest else {
        return false;
    };
    let Some(index) = members.iter().position(|member| member.name == newest_name) else {
        return false;
    };
    let member = &mut members[index];
    let target = member.contents.len().saturating_sub(overage);
    let mut cut = 0usize;
    while member.contents.len() - cut > target {
        let Some(newline) = member.contents[cut..].find('\n') else {
            cut = member.contents.len();
            break;
        };
        cut += newline + 1;
    }
    if cut == 0 {
        return false;
    }
    member.contents = member.contents[cut..].to_string();
    member.truncated = true;
    if member.contents.is_empty() {
        let name = member.name.clone();
        members.remove(index);
        omitted.push(OmittedFile {
            name,
            reason: "size limit".to_string(),
        });
    }
    true
}

/// version.txt: build and system details, newest first (PAN-568).
fn version_txt(request: &Request, created_utc: String) -> String {
    let decoder = if pancetta_ft8::ft8lib_is_available() {
        "native-C"
    } else {
        "STUB"
    };
    format!(
        "pancetta {}\nBuild profile: {}\nOS: {}\nArchitecture: {}\nCPU cores: {}\nft8_lib C decoder: {}\npancetta-dsp: {}\nData directory: {}\nBundle created: {}\n",
        request.version_line,
        pancetta_lib::build_profile::profile_label(pancetta_lib::build_profile::BUILD_PROFILE),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        decoder,
        pancetta_dsp::VERSION,
        request.data_dir.display(),
        created_utc,
    )
}

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

/// One candidate log file found in `<data-dir>/logs`.
struct LogCandidate {
    name: String,
    path: PathBuf,
    modified: SystemTime,
    /// False for a symlink, directory or other non-regular entry, which is
    /// listed in `omitted` and never followed (PAN-568).
    regular: bool,
}

/// Only `pancetta.log` and `pancetta.log.YYYY-MM-DD` regular files are
/// candidates: `qsos.adi`, `qso.db`, `pancetta.log.bak`, a subdirectory, a
/// recording and a symlink named like today's log are never read or listed
/// as members (PAN-568).
fn log_candidates(request: &Request) -> Vec<LogCandidate> {
    let logs_dir = request.data_dir.join("logs");
    let Ok(entries) = std::fs::read_dir(&logs_dir) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_candidate_name = name == "pancetta.log"
            || (name.starts_with("pancetta.log.")
                && name["pancetta.log.".len()..].len() == 10
                && name["pancetta.log.".len()..]
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| match i {
                        4 | 7 => b == b'-',
                        _ => b.is_ascii_digit(),
                    }));
        if !is_candidate_name {
            continue;
        }
        // symlink_metadata: a symlink is never followed, in or out.
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let regular = metadata.is_file();
        let Some(modified) = metadata.modified().ok() else {
            continue;
        };
        candidates.push(LogCandidate {
            name,
            path: entry.path(),
            modified,
            regular,
        });
    }
    candidates
}

/// Read the recent logs newest first, within `budget` uncompressed bytes,
/// redacting each. Every log that is left out lands in `omitted`.
fn collect_logs(
    request: &Request,
    budget: usize,
    scrubber: &Scrubber,
    omitted: &mut Vec<OmittedFile>,
) -> Vec<Member> {
    let mut candidates = log_candidates(request);
    // Newest first; ties broken by name for determinism.
    candidates.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut members = Vec::new();
    let mut used = 0usize;
    for candidate in candidates {
        if !candidate.regular {
            omitted.push(OmittedFile {
                name: format!("logs/{}", candidate.name),
                reason: "not a regular file".to_string(),
            });
            continue;
        }
        let age = match request.now.duration_since(candidate.modified) {
            // A future modification time counts as recent.
            Ok(age) => age,
            Err(_) => Duration::ZERO,
        };
        if age > request.max_log_age {
            omitted.push(OmittedFile {
                name: format!("logs/{}", candidate.name),
                reason: "older than 24 hours".to_string(),
            });
            continue;
        }
        let remaining = budget.saturating_sub(used);
        if remaining == 0 {
            omitted.push(OmittedFile {
                name: format!("logs/{}", candidate.name),
                reason: "size limit".to_string(),
            });
            continue;
        }
        let (raw, cut_at_read) = match read_log_tail(&candidate.path, remaining) {
            Some(read) => read,
            None => {
                omitted.push(OmittedFile {
                    name: format!("logs/{}", candidate.name),
                    reason: "could not be read".to_string(),
                });
                continue;
            }
        };

        let text = String::from_utf8_lossy(&raw).into_owned();
        let (mut text, redactions) = scrubber.scrub(&text);
        let mut truncated = cut_at_read;
        // Redaction can grow the text past the budget: cut further from the
        // front, at a line boundary, keeping the newest lines.
        while text.len() > remaining {
            if let Some((_, tail)) = text.split_once('\n') {
                text = tail.to_string();
            } else {
                text.clear();
            }
            truncated = true;
        }
        if text.is_empty() {
            omitted.push(OmittedFile {
                name: format!("logs/{}", candidate.name),
                reason: "size limit".to_string(),
            });
            continue;
        }
        used += text.len();
        members.push(Member {
            name: format!("logs/{}", candidate.name),
            description: "log file changed in the last 24 hours",
            contents: text,
            redactions,
            truncated,
            is_log: true,
        });
    }
    members
}

/// Read up to `budget` bytes from the end of the file, starting after the
/// first newline when cut, and whether the read was cut. `None` when the
/// file cannot be read.
fn read_log_tail(path: &Path, budget: usize) -> Option<(Vec<u8>, bool)> {
    let metadata = std::fs::metadata(path).ok()?;
    let size = metadata.len() as usize;
    if size <= budget {
        return std::fs::read(path).ok().map(|bytes| (bytes, false));
    }
    let start = size - budget;
    let mut file = std::fs::File::open(path).ok()?;
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(start as u64)).ok()?;
    let mut buffer = Vec::with_capacity(budget);
    file.take(budget as u64).read_to_end(&mut buffer).ok()?;
    let slice = match buffer.iter().position(|byte| *byte == b'\n') {
        Some(newline) => buffer[newline + 1..].to_vec(),
        // Without a newline, the entire buffer could start inside a secret.
        None => Vec::new(),
    };
    Some((slice, true))
}

// ---------------------------------------------------------------------------
// Write
// ---------------------------------------------------------------------------

/// Write the bundle to `path` as a `.tar.gz`. An existing entry at the path
/// (a dangling symlink included) is never replaced, and the file is created
/// exclusive with owner-only permissions on Unix. On any failure the file
/// this call created is removed; a file that existed before is never
/// removed.
pub fn write(path: &Path, bundle: &Bundle) -> anyhow::Result<()> {
    write_with(path, bundle, |builder| write_members(builder, bundle))
}

/// [`write`] with the member-writing step as a closure, so a test can make
/// the write fail after the file was created (PAN-568).
pub(crate) fn write_with(
    path: &Path,
    _bundle: &Bundle,
    write_members: impl FnOnce(&mut tar::Builder<GzEncoder<std::fs::File>>) -> std::io::Result<()>,
) -> anyhow::Result<()> {
    if path.symlink_metadata().is_ok() {
        anyhow::bail!(
            "{} already exists; support-bundle never replaces a file. Choose another --output path.",
            path.display()
        );
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;

    let outcome = encode_bundle(&mut file, write_members);
    if let Err(error) = outcome {
        // Ours: created exclusively above.
        let _ = std::fs::remove_file(path);
        return Err(anyhow::Error::new(error).context(format!("cannot write {}", path.display())));
    }
    if let Err(error) = file.flush().and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(path);
        return Err(anyhow::Error::new(error).context(format!("cannot write {}", path.display())));
    }
    Ok(())
}

fn encode_bundle(
    file: &mut std::fs::File,
    write_members: impl FnOnce(&mut tar::Builder<GzEncoder<std::fs::File>>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // No file name in the gzip header and mtime 0: the archive itself
    // carries nothing personal.
    let gz = flate2::GzBuilder::new()
        .mtime(0)
        .write(file.try_clone()?, flate2::Compression::default());
    let mut builder = tar::Builder::new(gz);
    write_members(&mut builder)?;
    let gz = builder.into_inner()?;
    gz.finish()?;
    Ok(())
}

/// Every member is a regular file with mode `0600`, uid and gid 0, empty
/// user and group names and the bundle's creation time (PAN-568).
fn write_members(
    builder: &mut tar::Builder<GzEncoder<std::fs::File>>,
    bundle: &Bundle,
) -> std::io::Result<()> {
    for member in &bundle.members {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(member.contents.len() as u64);
        header.set_mode(0o600);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(bundle.created_unix);
        builder.append_data(
            &mut header,
            member.name.as_str(),
            member.contents.as_bytes(),
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Summary
// ---------------------------------------------------------------------------

/// The command's stdout: what was written, how big it was before
/// compression and what was removed, ending with the reminder that nothing
/// was uploaded (PAN-568).
pub fn summary(bundle: &Bundle, output: &Path) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    writeln!(text, "Wrote {}:", output.display()).unwrap();

    let logs = bundle.members.iter().filter(|member| member.is_log).count();
    let mut names: Vec<String> = bundle
        .members
        .iter()
        .filter(|member| !member.is_log && member.name != "manifest.json")
        .map(|member| member.name.clone())
        .collect();
    if logs > 0 {
        names.push(format!(
            "{logs} log file{} from the last 24 hours",
            if logs == 1 { "" } else { "s" }
        ));
    }
    if names.is_empty() {
        names.push("no other files".to_string());
    }
    writeln!(text, "  {}", names.join(", ")).unwrap();

    let total: usize = bundle
        .members
        .iter()
        .map(|member| member.contents.len())
        .sum();
    let mut removed: Vec<String> = Vec::new();
    if bundle.secret_values > 0 {
        removed.push(format!(
            "{} secret value{}",
            bundle.secret_values,
            if bundle.secret_values == 1 { "" } else { "s" }
        ));
    }
    if bundle.home_redacted {
        removed.push("your home directory".to_string());
    }
    let removed = if removed.is_empty() {
        "no secret values".to_string()
    } else {
        removed.join(" and ")
    };
    writeln!(
        text,
        "  {} KiB before compression; removed {}",
        total / 1024,
        removed
    )
    .unwrap();

    if let Some(note) = &bundle.unparsed_note {
        writeln!(text, "{note}").unwrap();
    }
    writeln!(
        text,
        "Nothing was uploaded. Look through it before you attach it to a bug report."
    )
    .unwrap();
    text
}

#[cfg(test)]
#[path = "support_bundle/tests/redaction_tests.rs"]
mod redaction_tests;

#[cfg(test)]
#[path = "support_bundle/tests/log_selection_tests.rs"]
mod log_selection_tests;

#[cfg(test)]
#[path = "support_bundle/tests/archive_tests.rs"]
mod archive_tests;

#[cfg(test)]
#[path = "support_bundle/tests/manifest_tests.rs"]
mod manifest_tests;
