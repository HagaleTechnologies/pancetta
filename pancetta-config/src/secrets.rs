//! One list of every secret-bearing configuration field (PAN-568): the same
//! list drives `Config::secret_values()` (value redaction over every bundle
//! member), `Config::redacted()` (the serialized config the bundle holds)
//! and the redacting `Debug` impls (PAN-363), so a field added to any
//! secret-bearing struct fails to compile until it is classified here and
//! in its `Debug` impl.
//!
//! [`describe_load_failure`] turns a config load error into one line that
//! quotes none of the file's text: TOML errors quote the source line and
//! type errors quote the value, so neither message is safe to copy into a
//! support bundle.

use crate::alerts::{AlertsConfig, NtfyAlertConfig, WebhookAlertConfig};
use crate::network::{
    ClubLogConfig, CqdxConfig, CustomAuthConfig, CustomServiceConfig, EqslConfig, LotwUploadConfig,
    NetworkConfig, QrzLogbookConfig, QrzXmlConfig, RemoteGatewayConfig, WavelogConfig,
};
use crate::{Config, ConfigError};
use serde_json::Value as JsonValue;
use std::path::Path;

/// Marker substituted for every known secret field and value (PAN-363,
/// PAN-568).
pub(crate) const REDACTED: &str = "<redacted>";

impl Config {
    /// Every loaded secret value: raw, non-empty, deduplicated, longest
    /// first, so a value that contains another is searched before it
    /// (PAN-568). There is no minimum length: a one-character secret is
    /// still removed everywhere.
    pub fn secret_values(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_config(self, &mut out);
        out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        out.dedup();
        out
    }

    /// A copy of the configuration with every secret replaced by
    /// [`REDACTED`], ready to serialize for a support bundle. An unset
    /// secret stays `""`, so a reader can tell "not set" from "set"
    /// (PAN-568).
    pub fn redacted(&self) -> Config {
        let mut copy = self.clone();
        redact_config(&mut copy);
        copy
    }
}

/// One line describing why the config at `path` could not be loaded, for a
/// support bundle's manifest and doctor row (PAN-568): the kind of failure
/// and, where the parser knows it, the line number — never the snippet, the
/// message or any config text. Accepts both the bare error
/// [`Config::load_from_file`](crate::Config::load_from_file) returns and the
/// [`ConfigError::FileLoad`] the discovery loader wraps it in.
pub fn describe_load_failure(path: &Path, err: &ConfigError) -> String {
    match err {
        ConfigError::FileLoad { reason, .. } => describe_config_error(path, reason),
        other => describe_config_error(path, other),
    }
}

fn describe_config_error(path: &Path, err: &ConfigError) -> String {
    match err {
        ConfigError::Toml(e) => match e.span() {
            Some(span) => format!(
                "could not be parsed (TOML, line {})",
                toml_error_line(path, span.start)
            ),
            None => "could not be parsed (TOML)".to_string(),
        },
        ConfigError::Json(e) => format!("could not be parsed (JSON, line {})", e.line()),
        ConfigError::Io(e) => format!("could not be read ({})", e.kind()),
        _ => "could not be loaded".to_string(),
    }
}

/// The line the byte offset falls on, counting the text the parser actually
/// saw — the file content after the same `~` expansion `parse_toml` applies
/// before parsing.
fn toml_error_line(path: &Path, offset: usize) -> usize {
    let text = std::fs::read_to_string(path)
        .map(|content| shellexpand::tilde(&content).into_owned())
        .unwrap_or_default();
    let offset = offset.min(text.len());
    1 + text.as_bytes()[..offset]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
}

// ---------------------------------------------------------------------------
// Collect: every secret value, raw, for whole-text value redaction.
// ---------------------------------------------------------------------------

fn collect_config(config: &Config, out: &mut Vec<String>) {
    let Config {
        network, alerts, ..
    } = config;
    collect_network(network, out);
    collect_alerts(alerts, out);
}

fn collect_network(n: &NetworkConfig, out: &mut Vec<String>) {
    let NetworkConfig {
        psk_reporter: _,
        dx_cluster: _,
        reliability: _,
        cqdx,
        clublog,
        qrz_logbook,
        lotw,
        lotw_activity: _,
        eqsl,
        wavelog,
        qrz_xml,
        remote_gateway,
        station_agent: _,
        wsjtx_udp: _,
        custom_services,
    } = n;
    collect_clublog(clublog, out);
    collect_qrz_logbook(qrz_logbook, out);
    collect_lotw(lotw, out);
    collect_eqsl(eqsl, out);
    collect_wavelog(wavelog, out);
    collect_qrz_xml(qrz_xml, out);
    collect_remote_gateway(remote_gateway, out);
    collect_cqdx(cqdx, out);
    for service in custom_services.values() {
        collect_custom_service(service, out);
    }
}

fn collect_alerts(alerts: &AlertsConfig, out: &mut Vec<String>) {
    let AlertsConfig {
        dedupe_secs: _,
        bell: _,
        ntfy,
        webhook,
    } = alerts;
    collect_ntfy(ntfy, out);
    collect_webhook(webhook, out);
}

fn collect_clublog(c: &ClubLogConfig, out: &mut Vec<String>) {
    let ClubLogConfig {
        enabled: _,
        email: _,
        password,
        callsign: _,
        api_key,
    } = c;
    push(password, out);
    push(api_key, out);
}

fn collect_qrz_logbook(c: &QrzLogbookConfig, out: &mut Vec<String>) {
    let QrzLogbookConfig {
        enabled: _,
        api_key,
    } = c;
    push(api_key, out);
}

fn collect_lotw(c: &LotwUploadConfig, out: &mut Vec<String>) {
    let LotwUploadConfig {
        enabled: _,
        tqsl_path: _,
        station_location: _,
        password,
    } = c;
    push(password, out);
}

fn collect_eqsl(c: &EqslConfig, out: &mut Vec<String>) {
    let EqslConfig {
        enabled: _,
        username: _,
        password,
        qth_nickname: _,
    } = c;
    push(password, out);
}

fn collect_wavelog(c: &WavelogConfig, out: &mut Vec<String>) {
    let WavelogConfig {
        enabled: _,
        url: _,
        token,
        station_profile_id: _,
        allow_private_targets: _,
    } = c;
    push(token, out);
}

fn collect_qrz_xml(c: &QrzXmlConfig, out: &mut Vec<String>) {
    let QrzXmlConfig {
        enabled: _,
        username: _,
        password,
    } = c;
    push(password, out);
}

fn collect_remote_gateway(c: &RemoteGatewayConfig, out: &mut Vec<String>) {
    let RemoteGatewayConfig {
        enabled: _,
        bind_addr: _,
        auth_token,
        allowed_origins: _,
        allow_network_exposure: _,
    } = c;
    if let Some(token) = auth_token {
        push(token, out);
    }
}

fn collect_cqdx(c: &CqdxConfig, out: &mut Vec<String>) {
    let CqdxConfig {
        enabled: _,
        base_url: _,
        token,
        poll_interval_secs: _,
        authorizations_poll_interval_secs: _,
    } = c;
    if let Some(token) = token {
        push(token, out);
    }
}

fn collect_custom_service(s: &CustomServiceConfig, out: &mut Vec<String>) {
    let CustomServiceConfig {
        name: _,
        url: _,
        service_type: _,
        auth,
        headers,
        parameters,
        enabled: _,
    } = s;
    // Free-form maps cannot be classified by key name, so every value is a
    // secret (the rule the redacting `Debug` impls use, PAN-363).
    for value in headers.values() {
        push(value, out);
    }
    collect_json_values(parameters.values(), out);
    if let Some(auth) = auth {
        collect_custom_auth(auth, out);
    }
}

fn collect_custom_auth(a: &CustomAuthConfig, out: &mut Vec<String>) {
    let CustomAuthConfig {
        auth_type: _,
        parameters,
        credentials,
    } = a;
    for value in parameters.values() {
        push(value, out);
    }
    for value in credentials.values() {
        push(value, out);
    }
}

/// Custom-service `parameters` values are JSON: each value counts whole,
/// its string leaves and scalar text included.
fn collect_json_values<'a>(values: impl Iterator<Item = &'a JsonValue>, out: &mut Vec<String>) {
    for value in values {
        match value {
            JsonValue::String(s) => push(s, out),
            JsonValue::Array(items) => collect_json_values(items.iter(), out),
            JsonValue::Object(map) => collect_json_values(map.values(), out),
            JsonValue::Number(n) => out.push(n.to_string()),
            JsonValue::Bool(b) => out.push(b.to_string()),
            JsonValue::Null => {}
        }
    }
}

fn collect_ntfy(n: &NtfyAlertConfig, out: &mut Vec<String>) {
    let NtfyAlertConfig {
        enabled: _,
        min_tier: _,
        server,
        topic,
        on_called: _,
        on_logged: _,
        on_health: _,
    } = n;
    push(topic, out);
    if ntfy_server_is_credentialed(server) {
        push(server, out);
    }
}

fn collect_webhook(w: &WebhookAlertConfig, out: &mut Vec<String>) {
    let WebhookAlertConfig {
        enabled: _,
        min_tier: _,
        url,
        allow_private_targets: _,
        max_per_minute: _,
        on_called: _,
        on_logged: _,
        on_health: _,
    } = w;
    push(url, out);
}

/// A user name or password in the URL makes the whole ntfy server value
/// secret (`https://user:pass@ntfy.sh`); a plain one (`https://ntfy.sh`)
/// is not a secret and stays visible.
pub(crate) fn ntfy_server_is_credentialed(server: &str) -> bool {
    let Some(scheme_end) = server.find("://") else {
        return false;
    };
    let rest = &server[scheme_end + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    rest[..authority_end].contains('@')
}

fn push(value: &str, out: &mut Vec<String>) {
    if !value.is_empty() {
        out.push(value.to_string());
    }
}

// ---------------------------------------------------------------------------
// Redact: the same fields, replaced by the marker, for serialization.
// ---------------------------------------------------------------------------

fn redact_config(config: &mut Config) {
    let Config {
        network, alerts, ..
    } = config;
    redact_network(network);
    redact_alerts(alerts);
}

fn redact_network(n: &mut NetworkConfig) {
    redact_clublog(&mut n.clublog);
    redact_qrz_logbook(&mut n.qrz_logbook);
    redact_lotw(&mut n.lotw);
    redact_eqsl(&mut n.eqsl);
    redact_wavelog(&mut n.wavelog);
    redact_qrz_xml(&mut n.qrz_xml);
    redact_remote_gateway(&mut n.remote_gateway);
    redact_cqdx(&mut n.cqdx);
    for service in n.custom_services.values_mut() {
        redact_custom_service(service);
    }
}

fn redact_alerts(alerts: &mut AlertsConfig) {
    redact_ntfy(&mut alerts.ntfy);
    redact_webhook(&mut alerts.webhook);
}

fn redact_clublog(c: &mut ClubLogConfig) {
    let ClubLogConfig {
        enabled: _,
        email: _,
        password,
        callsign: _,
        api_key,
    } = c;
    redact_secret(password);
    redact_secret(api_key);
}

fn redact_qrz_logbook(c: &mut QrzLogbookConfig) {
    let QrzLogbookConfig {
        enabled: _,
        api_key,
    } = c;
    redact_secret(api_key);
}

fn redact_lotw(c: &mut LotwUploadConfig) {
    let LotwUploadConfig {
        enabled: _,
        tqsl_path: _,
        station_location: _,
        password,
    } = c;
    redact_secret(password);
}

fn redact_eqsl(c: &mut EqslConfig) {
    let EqslConfig {
        enabled: _,
        username: _,
        password,
        qth_nickname: _,
    } = c;
    redact_secret(password);
}

fn redact_wavelog(c: &mut WavelogConfig) {
    let WavelogConfig {
        enabled: _,
        url: _,
        token,
        station_profile_id: _,
        allow_private_targets: _,
    } = c;
    redact_secret(token);
}

fn redact_qrz_xml(c: &mut QrzXmlConfig) {
    let QrzXmlConfig {
        enabled: _,
        username: _,
        password,
    } = c;
    redact_secret(password);
}

fn redact_remote_gateway(c: &mut RemoteGatewayConfig) {
    let RemoteGatewayConfig {
        enabled: _,
        bind_addr: _,
        auth_token,
        allowed_origins: _,
        allow_network_exposure: _,
    } = c;
    redact_optional(auth_token);
}

fn redact_cqdx(c: &mut CqdxConfig) {
    let CqdxConfig {
        enabled: _,
        base_url: _,
        token,
        poll_interval_secs: _,
        authorizations_poll_interval_secs: _,
    } = c;
    redact_optional(token);
}

fn redact_custom_service(s: &mut CustomServiceConfig) {
    let CustomServiceConfig {
        name: _,
        url: _,
        service_type: _,
        auth,
        headers,
        parameters,
        enabled: _,
    } = s;
    for value in headers.values_mut() {
        redact_secret(value);
    }
    for value in parameters.values_mut() {
        redact_json_value(value);
    }
    if let Some(auth) = auth {
        redact_custom_auth(auth);
    }
}

fn redact_custom_auth(a: &mut CustomAuthConfig) {
    let CustomAuthConfig {
        auth_type: _,
        parameters,
        credentials,
    } = a;
    for value in parameters.values_mut() {
        redact_secret(value);
    }
    for value in credentials.values_mut() {
        redact_secret(value);
    }
}

fn redact_json_value(value: &mut JsonValue) {
    match value {
        JsonValue::String(s) => redact_secret(s),
        JsonValue::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        JsonValue::Object(map) => {
            for item in map.values_mut() {
                redact_json_value(item);
            }
        }
        _ => {}
    }
}

fn redact_ntfy(n: &mut NtfyAlertConfig) {
    let NtfyAlertConfig {
        enabled: _,
        min_tier: _,
        server,
        topic,
        on_called: _,
        on_logged: _,
        on_health: _,
    } = n;
    redact_secret(topic);
    if ntfy_server_is_credentialed(server) {
        *server = REDACTED.to_string();
    }
}

fn redact_webhook(w: &mut WebhookAlertConfig) {
    let WebhookAlertConfig {
        enabled: _,
        min_tier: _,
        url,
        allow_private_targets: _,
        max_per_minute: _,
        on_called: _,
        on_logged: _,
        on_health: _,
    } = w;
    redact_secret(url);
}

fn redact_secret(value: &mut String) {
    if !value.is_empty() {
        *value = REDACTED.to_string();
    }
}

fn redact_optional(value: &mut Option<String>) {
    if let Some(inner) = value {
        redact_secret(inner);
    }
}

#[cfg(test)]
#[path = "secrets/tests/secret_fields_tests.rs"]
mod secret_fields_tests;

#[cfg(test)]
#[path = "secrets/tests/load_failure_tests.rs"]
mod load_failure_tests;
