//! Network services configuration module
//!
//! This module handles configuration for external network services including
//! PSKReporter, DX cluster, cqdx.io, and other amateur radio web services.

use crate::{ConfigError, ConfigResult, ConfigSection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Network services configuration
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
// Container-level serde default: omitted fields fall back to defaults rather
// than failing to deserialize a partial config.
#[serde(default)]
pub struct NetworkConfig {
    /// PSKReporter service configuration
    pub psk_reporter: PskReporterConfig,

    /// DX cluster configuration
    pub dx_cluster: DxClusterConfig,

    /// Retry and timeout settings
    pub reliability: ReliabilityConfig,

    /// cqdx.io integration configuration
    pub cqdx: CqdxConfig,

    /// ClubLog real-time QSO upload configuration (opt-in; default disabled)
    #[serde(default)]
    pub clublog: ClubLogConfig,

    /// QRZ Logbook QSO upload configuration (opt-in; default disabled)
    #[serde(default)]
    pub qrz_logbook: QrzLogbookConfig,

    /// LoTW (TQSL-signed) QSO upload configuration (opt-in; default disabled)
    #[serde(default)]
    pub lotw: LotwUploadConfig,

    /// LoTW user-activity marker configuration (opt-in; default disabled;
    /// PAN-575). Independent of the upload setting above.
    #[serde(default)]
    pub lotw_activity: LotwActivityConfig,

    /// eQSL.cc QSO upload configuration (opt-in; default disabled)
    #[serde(default)]
    pub eqsl: EqslConfig,

    /// Wavelog (self-hosted log, API v2) QSO upload configuration (opt-in;
    /// default disabled; PAN-570)
    #[serde(default)]
    pub wavelog: WavelogConfig,

    /// QRZ.com paid XML callsign-lookup configuration (opt-in; default disabled)
    #[serde(default)]
    pub qrz_xml: QrzXmlConfig,

    /// Token-gated read-only remote view for the Panino client (opt-in; default disabled)
    #[serde(default)]
    pub remote_gateway: RemoteGatewayConfig,

    /// Station agent — remote-TX arm/consent gate (opt-in; default OFF).
    #[serde(default)]
    pub station_agent: StationAgentConfig,

    /// WSJT-X UDP companion-protocol settings (opt-in; default disabled)
    #[serde(default)]
    pub wsjtx_udp: WsjtxUdpConfig,

    /// Custom service integrations
    #[serde(default)]
    pub custom_services: HashMap<String, CustomServiceConfig>,
}

/// ClubLog real-time QSO upload configuration.
///
/// When [`enabled`](Self::enabled) is `true`, each completed QSO is POSTed as
/// a single ADIF record to ClubLog's `realtime.php` endpoint. All credentials
/// stay on the operator's machine (keep the config file `chmod 600`) and are
/// never logged.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClubLogConfig {
    /// Enable per-QSO uploads to ClubLog.
    #[serde(default)]
    pub enabled: bool,

    /// Registered ClubLog account email address (NOT a callsign).
    #[serde(default)]
    pub email: String,

    /// ClubLog account password (an Application Password is recommended).
    #[serde(default)]
    pub password: String,

    /// Station callsign the log is uploaded into. When empty, the caller
    /// falls back to the QSO's own (`our_callsign`) value.
    #[serde(default)]
    pub callsign: String,

    /// ClubLog application API key (per-application, from the ClubLog API
    /// page). ClubLog issues this per *application*, not per operator, so
    /// most operators shouldn't need to register one: an official release
    /// binary has Pancetta's own key baked in at build time (`build.rs`
    /// pins a rebuild to `CLUBLOG_API_KEY`; local `cargo build` never has it
    /// set, so a source build falls back to empty here). Leaving this field
    /// absent from your config file uses that baked-in default.
    ///
    /// Deliberately a PLAIN `#[serde(default)]` (empty), not a per-field
    /// default resolving to the compiled key: an earlier version of this
    /// fix applied the compiled key during TOML deserialization, which
    /// meant loading a config, then saving it back out (every setup-wizard
    /// path does this) *materialized* the compiled key into the file as an
    /// explicit value — permanently pinning that operator to whichever
    /// binary they last ran setup with, and defeating the whole point of
    /// omitting the field (Codex review, PR #325: "Avoid persisting the
    /// compiled ClubLog key"). Resolving it only at the point of use
    /// ([`default_clublog_api_key`], called from `validate` and from the
    /// coordinator's `ClubLogClient` construction) keeps this field's
    /// on-disk value exactly what the operator put there, forever — a
    /// rotated compiled key is picked up immediately with no file changes,
    /// and a config resave never freezes anything.
    #[serde(default)]
    pub api_key: String,
}

/// Pancetta's own ClubLog application key, embedded only in official release
/// builds via a `CLUBLOG_API_KEY` build-time env var (release.yml). Absent
/// (empty) in every local/source build.
///
/// Call this ONLY at the point of use (validation, client construction) —
/// never during config (de)serialization or from `Config::default()`. See
/// [`ClubLogConfig::api_key`]'s doc comment for why: resolving it earlier
/// lets a config resave freeze in a stale key and defeats key rotation.
pub fn default_clublog_api_key() -> String {
    option_env!("CLUBLOG_API_KEY").unwrap_or("").to_string()
}

/// QRZ Logbook QSO upload configuration.
///
/// When [`enabled`](Self::enabled) is `true`, each completed QSO is POSTed as
/// a single ADIF record to the QRZ Logbook API (`logbook.qrz.com/api`). The
/// API key is per-logbook (from the logbook's Settings page) and is never
/// logged. Keep the config file `chmod 600`.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QrzLogbookConfig {
    /// Enable per-QSO uploads to QRZ Logbook.
    #[serde(default)]
    pub enabled: bool,

    /// Per-logbook API access key (from the QRZ logbook Settings page).
    #[serde(default)]
    pub api_key: String,
}

/// LoTW (Logbook of the World) per-QSO upload configuration.
///
/// LoTW requires every record to be digitally signed with the operator's TQSL
/// certificate, so pancetta shells out to the operator's installed `tqsl` CLI
/// rather than raw-POSTing ADIF. When [`enabled`](Self::enabled) is `true`,
/// each completed QSO is signed + uploaded via `tqsl`. No credential value is
/// ever logged; the certificate lives in the operator's TQSL install.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LotwUploadConfig {
    /// Enable per-QSO signed uploads to LoTW.
    #[serde(default)]
    pub enabled: bool,

    /// Path to the operator's `tqsl` binary (e.g. `/usr/bin/tqsl`,
    /// `C:\\Program Files (x86)\\TrustedQSL\\tqsl.exe`).
    #[serde(default)]
    pub tqsl_path: String,

    /// The TQSL "Station Location" name the operator configured in TQSL. TQSL
    /// uses this to select the certificate + station details for signing.
    #[serde(default)]
    pub station_location: String,
    /// Optional TQSL Callsign Certificate password, stored only in local config.
    #[serde(default)]
    pub password: String,
}
impl std::fmt::Debug for LotwUploadConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LotwUploadConfig")
            .field("enabled", &self.enabled)
            .field("tqsl_path", &self.tqsl_path)
            .field("station_location", &self.station_location)
            .field("password", &REDACTED)
            .finish()
    }
}

/// `[network.lotw_activity]`: mark stations that recently uploaded to
/// ARRL's Logbook of the World (PAN-575).
///
/// Off by default because turning it on downloads a public file from
/// ARRL (one request, at most weekly). The request carries no credentials
/// and no station data. The marker is display only: it never changes
/// scoring, calling or logging, and says nothing about whether a
/// particular QSO will be confirmed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LotwActivityConfig {
    /// Download ARRL's LoTW user-activity file and mark recent uploaders.
    /// Full-screen TUI only; restart required.
    pub enabled: bool,
    /// How recent (UTC calendar days, inclusive) an upload must be for a
    /// station to carry the marker.
    pub max_age_days: u32,
}

impl Default for LotwActivityConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_age_days: 365,
        }
    }
}

impl std::fmt::Debug for LotwActivityConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LotwActivityConfig")
            .field("enabled", &self.enabled)
            .field("max_age_days", &self.max_age_days)
            .finish()
    }
}

/// eQSL.cc per-QSO upload configuration.
///
/// When [`enabled`](Self::enabled) is `true`, each completed QSO is POSTed as
/// a single ADIF record to eQSL.cc's `importADIF.cfm` endpoint. The account
/// credentials stay on the operator's machine (keep the config file
/// `chmod 600`) and are never logged.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EqslConfig {
    /// Enable per-QSO uploads to eQSL.cc.
    #[serde(default)]
    pub enabled: bool,

    /// eQSL.cc account username.
    #[serde(default)]
    pub username: String,

    /// eQSL.cc account password.
    #[serde(default)]
    pub password: String,

    /// Optional QTH nickname (eQSL "Profile" name) when the account has more
    /// than one location configured. Left empty for single-location accounts.
    #[serde(default)]
    pub qth_nickname: String,
}

/// Wavelog per-QSO upload configuration (PAN-570).
///
/// When [`enabled`](Self::enabled) is `true`, each completed QSO is POSTed as
/// a single ADIF record to the operator's own Wavelog server through its API
/// v2 (`<url>/index.php/api/v2/qso`, Wavelog 3.1.0 or later). The token stays
/// on the operator's machine (keep the config file `chmod 600`), is never
/// logged and is never written to the upload queue.
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WavelogConfig {
    /// Enable per-QSO uploads to Wavelog.
    #[serde(default)]
    pub enabled: bool,

    /// Base address of the Wavelog install (`https://log.example.org` or
    /// `https://example.org/wavelog`); pancetta adds `/index.php/api/v2/qso`.
    #[serde(default)]
    pub url: String,

    /// Wavelog API v2 token (`wl2_…`) with the `qso:write` scope.
    #[serde(default)]
    pub token: String,

    /// The numeric id of the Wavelog station location contacts are filed
    /// under; it must belong to the token's user.
    #[serde(default)]
    pub station_profile_id: u32,

    /// Accept a loopback, private, link-local or plain `http` address (the
    /// PAN-361 rule shared with `[alerts.webhook]`). Default `false`.
    #[serde(default)]
    pub allow_private_targets: bool,
}

impl WavelogConfig {
    /// PAN-361: why `url` is not an https URL on a public host, or `None`
    /// when it is. Does not read `allow_private_targets`.
    pub fn restricted_target(&self) -> Option<&'static str> {
        crate::alerts::restricted_url(&self.url)
    }

    /// The operator-facing reason an enabled section is refused, or `None`
    /// when it is disabled or valid. Checks, in order: URL shape, private
    /// target (unless `allow_private_targets`), token, station profile. The
    /// text names the setting and never carries the URL or the token.
    pub fn validation_error(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if !wavelog_url_shape_ok(&self.url) {
            return Some(
                "network.wavelog.url must be the http or https address of your Wavelog server, \
                 without a user name, query, fragment or /index.php path"
                    .to_string(),
            );
        }
        if !self.allow_private_targets {
            if let Some(reason) = self.restricted_target() {
                return Some(format!(
                    "network.wavelog.url {reason}; use an https URL on a public host, or set network.wavelog.allow_private_targets = true to accept it"
                ));
            }
        }
        if self.token.trim().is_empty() {
            return Some(
                "network.wavelog.token is empty; create a Wavelog API v2 token with the qso:write scope"
                    .to_string(),
            );
        }
        if self.station_profile_id == 0 {
            return Some(
                "network.wavelog.station_profile_id must be the id of a Wavelog station location (1 or more)"
                    .to_string(),
            );
        }
        None
    }
}

/// A Wavelog base address: http(s) with a host, no user name or password, no
/// query or fragment, and no `/index.php` or `/api/` part (pancetta adds the
/// API path itself).
fn wavelog_url_shape_ok(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value.trim()) else {
        return false;
    };
    let path = url.path().to_ascii_lowercase();
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && !path.contains("/index.php")
        && !path.contains("/api/")
        && !path.ends_with("/api")
}

/// QRZ.com paid XML callsign-lookup configuration.
///
/// When [`enabled`](Self::enabled) is `true`, pancetta may use the operator's
/// paid QRZ XML subscription to look up callsign metadata (name, grid, DXCC,
/// country, state) for read-side enrichment. This is a **credentialed,
/// per-operator paid subscription** that cannot be proxied through cqdx.io, so
/// the credentials stay on the operator's machine (keep the config file
/// `chmod 600`) and are never logged.
///
/// The client ([`QrzXmlClient`](../../pancetta_dx/struct.QrzXmlClient.html)) is
/// a scaffold: it is not yet wired into the decode/priority hot path (a later
/// operator decision).
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QrzXmlConfig {
    /// Enable QRZ XML callsign lookups.
    #[serde(default)]
    pub enabled: bool,

    /// QRZ.com account username (callsign or login).
    #[serde(default)]
    pub username: String,

    /// QRZ.com account password.
    #[serde(default)]
    pub password: String,
}

/// WSJT-X-compatible UDP companion-protocol settings (GridTracker, JTAlert,
/// loggers). See docs/superpowers/specs/2026-07-13-wsjtx-udp-design.md.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WsjtxUdpConfig {
    /// Companion-broadcast switch (pancetta in the WSJT-X role). Off ⇒ that
    /// socket is not bound and nothing is emitted. The decode listener has its
    /// own switch, `accept_decodes`.
    pub enabled: bool,
    /// Destination `host:port` — unicast (e.g. "192.168.1.20:2237") or a
    /// multicast group (e.g. "224.0.0.73:2237").
    pub destination: String,
    /// Local interface IP to send multicast from ("" = OS default). Only
    /// used when `destination` is a multicast group.
    pub multicast_interface: String,
    /// Multicast TTL (GridTracker uses 3). Only used for multicast.
    pub multicast_ttl: u32,
    /// The protocol `Id` field. Companion apps route by it.
    pub instance_id: String,
    /// Master switch for processing ANY inbound request (Reply/HaltTx/...).
    pub accept_udp_requests: bool,
    /// Reply(4) may initiate a QSO. Also seeds THIS channel's own remote-TX
    /// consent bit in the shared arm (with `enabled`), which TX for a
    /// Reply-initiated QSO requires on top of a live arm. It never satisfies
    /// the station-agent channel's consent and never arms anything — see the
    /// design spec's security model. Fail-closed everywhere.
    pub allow_tx_initiation: bool,
    /// For multicast destinations: hosts allowed to send requests. Empty ⇒
    /// all requests refused (and logged). Unicast infers the peer host.
    pub allowed_request_hosts: Vec<String>,
    /// Listen on `decode_listen` for a same-host WSJT-X's Decode/Status
    /// datagrams; display and scoring only, never transmit. Independent of
    /// `enabled`. Restart required. (PAN-381)
    pub accept_decodes: bool,
    /// Loopback `address:port` WSJT-X's UDP Server is pointed at. (PAN-381)
    pub decode_listen: String,
}

impl Default for WsjtxUdpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            destination: "127.0.0.1:2237".to_string(),
            multicast_interface: String::new(),
            multicast_ttl: 3,
            instance_id: "WSJT-X - pancetta".to_string(),
            accept_udp_requests: false,
            allow_tx_initiation: false,
            allowed_request_hosts: Vec::new(),
            accept_decodes: false,
            decode_listen: "127.0.0.1:2238".to_string(),
        }
    }
}

impl ConfigSection for WsjtxUdpConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        if self.enabled {
            self.destination
                .parse::<std::net::SocketAddr>()
                .map_err(|_| ConfigError::InvalidValue {
                    field: "network.wsjtx_udp.destination".to_string(),
                    value: self.destination.clone(),
                })?;
            if self.instance_id.trim().is_empty() {
                return Err(ConfigError::InvalidValue {
                    field: "network.wsjtx_udp.instance_id".to_string(),
                    value: self.instance_id.clone(),
                });
            }
        }
        // PAN-381 decode listener: independent of `enabled`, validated only
        // when it will bind.
        if self.accept_decodes {
            let listen = self
                .decode_listen
                .parse::<std::net::SocketAddr>()
                .map_err(|_| ConfigError::InvalidValue {
                    field: "network.wsjtx_udp.decode_listen".to_string(),
                    value: self.decode_listen.clone(),
                })?;
            if !listen.ip().to_canonical().is_loopback() {
                return Err(ConfigError::Validation(format!(
                    "network.wsjtx_udp.decode_listen {listen} is not a loopback address; the decode listener accepts only a same-host WSJT-X, so bind to 127.0.0.1 or [::1]"
                )));
            }
            if listen.port() == 0 {
                return Err(ConfigError::Validation(
                    "network.wsjtx_udp.decode_listen needs a fixed port (got 0) so WSJT-X can be pointed at it".to_string(),
                ));
            }
            if let Ok(destination) = self.destination.parse::<std::net::SocketAddr>() {
                if destination == listen {
                    return Err(ConfigError::Validation(format!(
                        "network.wsjtx_udp.decode_listen must differ from network.wsjtx_udp.destination ({destination}), or pancetta would receive its own datagrams"
                    )));
                }
            }
        }
        Ok(())
    }

    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

/// Token-gated read-only local view for Panino. Default OFF; loopback unless explicitly exposed.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteGatewayConfig {
    /// Enable the read-only gateway.
    #[serde(default)]
    pub enabled: bool,
    /// IP-literal bind address and port. Defaults to loopback only.
    #[serde(default = "default_gateway_bind")]
    pub bind_addr: String,
    /// Shared secret clients present as `hello.gatewayToken`. Required when enabled;
    /// at least [`Self::MIN_AUTH_TOKEN_LEN`] characters, without whitespace or controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
    /// Bare browser origins allowed to connect. Empty means no browser pages.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Permit a non-loopback bind, serving station data over unencrypted ws://
    /// to clients that can reach the address and hold the token.
    #[serde(default)]
    pub allow_network_exposure: bool,
}

fn default_gateway_bind() -> String {
    "127.0.0.1:4080".to_string()
}

impl Default for RemoteGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: default_gateway_bind(),
            auth_token: None,
            allowed_origins: Vec::new(),
            allow_network_exposure: false,
        }
    }
}

impl RemoteGatewayConfig {
    /// Minimum shared-secret length in characters.
    pub const MIN_AUTH_TOKEN_LEN: usize = 32;

    /// Parse the bind address without consulting DNS.
    pub fn socket_addr(&self) -> ConfigResult<std::net::SocketAddr> {
        self.bind_addr.parse().map_err(|_| ConfigError::Validation(format!(
            "network.remote_gateway.bind_addr {:?} must be an IP address and port, e.g. \"127.0.0.1:4080\" or \"[::1]:4080\"",
            self.bind_addr
        )))
    }

    /// Refuses a non-loopback `addr` unless `allow_network_exposure` is set.
    /// Config validation and the gateway's bind path both call this, so the
    /// opt-in and its refusal text live in one place (PAN-99, PAN-524).
    pub fn check_bind_exposure(&self, addr: std::net::SocketAddr) -> ConfigResult<()> {
        if !addr.ip().is_loopback() && !self.allow_network_exposure {
            return Err(ConfigError::Validation(format!("network.remote_gateway.bind_addr {addr} is not a loopback address, so station and contact data would be served unencrypted to the network; bind to 127.0.0.1 or [::1], or set network.remote_gateway.allow_network_exposure = true to accept that")));
        }
        Ok(())
    }

    /// Checks one `allowed_origins` entry against what a browser actually
    /// sends. Returns `Ok(())` for an entry that is already a canonical
    /// `http://` or `https://` origin (ASCII case aside, since matching is
    /// case-insensitive), and otherwise `Err(hint)`, where `hint` is the
    /// canonical origin a browser would send instead, if there is one.
    ///
    /// The entry is parsed with the WHATWG URL parser and compared with its
    /// serialized origin, so an entry no browser `Origin` header can ever
    /// equal is refused instead of passing validation and then 403ing every
    /// connection: a default port (`http://localhost:80`), a host the parser
    /// rewrites (`http://foo\bar`, `http://127.1`, `http://[0::1]`) or a
    /// host it rejects (`http://exa[mple.com`).
    fn check_origin(origin: &str) -> Result<(), Option<String>> {
        let lower = origin.to_ascii_lowercase();
        if origin != origin.trim()
            || !(lower.starts_with("http://") || lower.starts_with("https://"))
        {
            return Err(None);
        }
        let url = url::Url::parse(origin).map_err(|_| None)?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || url.port() == Some(0)
        {
            return Err(None);
        }
        let canonical = url.origin().ascii_serialization();
        if canonical == lower {
            Ok(())
        } else {
            Err(Some(canonical))
        }
    }
}

impl ConfigSection for RemoteGatewayConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let addr = self.socket_addr()?;
        if !self.auth_token.as_deref().is_some_and(|token| {
            token.chars().count() >= Self::MIN_AUTH_TOKEN_LEN
                && !token.chars().any(|c| c.is_whitespace() || c.is_control())
        }) {
            return Err(ConfigError::Validation("network.remote_gateway.auth_token must be set to a secret of at least 32 characters with no whitespace when the gateway is enabled (generate one with: openssl rand -hex 32)".into()));
        }
        self.check_bind_exposure(addr)?;
        for origin in &self.allowed_origins {
            if let Err(hint) = Self::check_origin(origin) {
                let hint = hint
                    .map(|canonical| format!(" (a browser sends this origin as {canonical:?})"))
                    .unwrap_or_default();
                return Err(ConfigError::Validation(format!("network.remote_gateway.allowed_origins entry {origin:?} must be a bare browser origin: http:// or https:// followed by a host and optional port, with no path, query or trailing slash{hint}")));
            }
        }
        Ok(())
    }

    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

/// Station agent configuration — the remote-TX arm/consent gate.
///
/// Default OFF on every field. This section governs the offline safety core
/// of the station agent (P0–P2): [`enabled`](Self::enabled) gates the
/// remote-control transport, and
/// [`remote_tx_enabled`](Self::remote_tx_enabled) is the station-agent
/// channel's LOCAL operator consent gate, seeded into the coordinator's
/// `ArmState` at startup as that channel's own consent bit. Consent is tracked
/// per channel: while it is `false`, a station-agent `txArm` is refused, a
/// station-agent `txRequest` is refused, and no station-agent-originated TX
/// can key PTT. `[network.wsjtx_udp].allow_tx_initiation` never satisfies it.
/// Because only the station-agent channel can arm, with it `false` nothing
/// can arm, so WSJT-X-UDP-originated TX cannot key PTT either (that channel
/// is additionally gated by its own settings).
///
/// With [`enabled`](Self::enabled) on, both [`relay_url`](Self::relay_url) and
/// [`pairing_api_url`](Self::pairing_api_url) set, the agent paired, and either a
/// non-empty [`tx_allow_list`](Self::tx_allow_list) or cqdx.io auto-populate on, the
/// station agent dials [`relay_url`](Self::relay_url). The
/// [`tx_allow_list`](Self::tx_allow_list) field doc says who may connect and who may
/// arm TX.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StationAgentConfig {
    /// Enable the station-agent remote-control transport: the relay session and its
    /// trust refresh. Turning it off is live and disarms remote TX; turning it on
    /// needs a restart. Default OFF.
    #[serde(default)]
    pub enabled: bool,

    /// LOCAL operator consent gate for TX over the station-agent channel.
    /// When `false` (default), the station-agent channel can neither arm nor
    /// request TX, and none of its frames can key PTT — this is the operator's
    /// local, physical-presence consent to remote keying over this channel.
    /// Independent of `[network.wsjtx_udp].allow_tx_initiation`: neither
    /// channel's consent satisfies the other's.
    #[serde(default)]
    pub remote_tx_enabled: bool,

    /// Optional path for the station-agent audit log. `None` (default) uses the
    /// crate default location.
    #[serde(default)]
    pub audit_log_path: Option<String>,

    /// Relay WebSocket URL (e.g. `wss://relay.example/…`) the agent connects to
    /// for remote control. `None` (default) → the component stays inert. Required
    /// when [`enabled`](Self::enabled) is `true`.
    /// Requires `wss://`; `ws://` is allowed only for localhost or a loopback IP,
    /// with an unencrypted-link warning. Supplied URLs are checked even when disabled.
    #[serde(default)]
    pub relay_url: Option<String>,

    /// Base URL for the pairing HTTP POSTs (device pairing / capability fetch).
    /// `None` (default) → the agent cannot pair. Required when
    /// [`enabled`](Self::enabled) is `true`.
    ///
    /// Requires `https://`; `http://` is allowed only for localhost or a loopback IP,
    /// with an unencrypted-link warning. Checked even when disabled and for CLI overrides.
    ///
    /// This **MUST include the API base path** (e.g. `https://host/api/v1`)
    /// because the pairing client posts *relative* `/pair/*` paths onto it
    /// (`{pairing_api_url}/pair/agent`, `…/pair/agent/complete`). Omitting the
    /// `/api/v1` suffix makes the pairing POSTs hit the SPA fallback and get
    /// HTML back instead of JSON, so pairing fails. The `/api/v1` prefix is
    /// carried by this base URL — it is deliberately not hardcoded in the
    /// client.
    #[serde(default)]
    pub pairing_api_url: Option<String>,

    /// Optional CSRF `Origin` header value sent on mutating pairing POSTs
    /// (e.g. `"https://cqdx.io"`). `None` (default) → **no `Origin` header is
    /// sent**, which is the correct production posture once cqdx ships the
    /// Bearer/API-key CSRF exemption.
    ///
    /// This is a **staging CSRF workaround**: cqdx's staging web currently
    /// rejects mutating POSTs that lack an `Origin: https://cqdx.io` header, so
    /// staging operators set this to `"https://cqdx.io"` until the API-key CSRF
    /// exemption lands. Discovered during live-staging enrollment.
    #[serde(default)]
    pub pairing_origin: Option<String>,

    /// Directory holding the agent's identity keys ([`crate`]-adjacent
    /// `AgentIdentity`) and `PairedState`. `None` (default) → the crate default
    /// (`~/.pancetta/agent`).
    #[serde(default)]
    pub key_dir: Option<String>,

    /// Static admission list of client `keyId`s for the station agent.
    ///
    /// The station agent has two trust roots.
    ///
    /// - TX is rooted on the station. A client can arm TX only when the
    ///   operator stored its device key with `pancetta trust-client`
    ///   (`<key_dir>/clients/<keyId>.pub`), the keyId is TX-eligible, the arm
    ///   carries the client's signature and a TX-enabled capability token, and
    ///   [`remote_tx_enabled`](Self::remote_tx_enabled) is `true`. TX-eligible
    ///   means `localTrust ∩ owner edges` with cqdx.io auto-populate and
    ///   `localTrust ∩ tx_allow_list` without it. Cloud data alone cannot arm TX.
    /// - Connection and non-TX control are rooted in cqdx.io under
    ///   auto-populate (`[network.cqdx]` enabled with a token). Every
    ///   successful authorization poll replaces the admission set with the
    ///   keyIds cqdx.io lists for this station, delegated guests included, so
    ///   this list is the admission set only until the first successful poll.
    ///   Removing an entry here evicts the peer at once, but the next poll
    ///   re-admits it while cqdx.io still lists it. In both modes the hello
    ///   token that sets a peer's `status` or `qsy` scope is signed by the
    ///   cqdx.io key pinned at pairing.
    ///
    /// Without auto-populate this list is the whole admission set and cqdx.io
    /// alone cannot add a peer. Empty (default) admits no client, so an enabled
    /// transport never dials the relay.
    ///
    /// Residual under auto-populate, accepted 2026-11-07: whoever can add an
    /// authorization for this station on cqdx.io, a compromised cqdx.io
    /// included, can connect a key it holds, read the display feed, retune or
    /// re-split the rig while it is unkeyed and no station-run QSO is active,
    /// stop a CQ, and take control from the operator's own remote client,
    /// which disarms that client. While `remote_tx_enabled` is on, the key it
    /// connected can also queue QSO requests, which cannot transmit without an
    /// arm. It cannot arm TX. See
    /// `docs/DECISIONS/remote-operation.md`, "Two trust roots (PAN-362)".
    #[serde(default)]
    pub tx_allow_list: Vec<String>,
}

impl StationAgentConfig {
    /// Validate a pairing endpoint before identity creation or enrollment.
    ///
    /// Plain HTTP is permitted only on loopback and emits a transport warning.
    pub fn validate_pairing_api_url(value: &str) -> ConfigResult<()> {
        validate_station_agent_url(value, "pairing_api_url", "https", "http")
    }
}

/// Parse before comparing schemes or hosts; never use DNS to grant loopback access.
fn validate_station_agent_url(
    value: &str,
    field: &str,
    secure: &str,
    plaintext: &str,
) -> ConfigResult<()> {
    let invalid_url = || {
        ConfigError::Validation(format!(
            "network.station_agent.{field} must be a valid absolute URL with a host"
        ))
    };
    if value != value.trim() {
        return Err(invalid_url());
    }
    let parsed = url::Url::parse(value).map_err(|_| invalid_url())?;
    let host = parsed.host().ok_or_else(invalid_url)?;
    if parsed.scheme() == secure {
        return Ok(());
    }
    let loopback = match host {
        url::Host::Domain(name) => name == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    if parsed.scheme() != plaintext || !loopback {
        return Err(ConfigError::Validation(format!(
            "network.station_agent.{field} must use {secure}://; {plaintext}:// is allowed only for loopback hosts"
        )));
    }
    tracing::warn!(
        target: "config.station_agent",
        "network.station_agent.{field} uses an unencrypted loopback link; use {secure}:// for encrypted transport"
    );
    Ok(())
}

/// PSKReporter service configuration
///
/// `#[serde(default)]` is at the CONTAINER level (not per-field): a missing
/// field falls back to the value in THIS struct's own `Default::default()`
/// (which has real, non-trivial values — the real server URL, a 300s
/// interval, etc.) — not to the field's bare type default (`""`, `0`).
/// Field-level `#[serde(default)]` would silently produce the latter,
/// wrong, behavior for any field whose sensible default isn't its type's
/// zero value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PskReporterConfig {
    /// Enable PSKReporter uploads
    pub enabled: bool,

    /// Upload interval in seconds
    pub upload_interval_seconds: u64,

    /// Most reception reports held for upload while PSKReporter cannot be
    /// reached; the oldest is dropped first (PAN-285). At least 1.
    pub max_pending_reports: u32,

    /// Reporter identification
    pub reporter_info: ReporterInfo,

    /// Filter settings
    pub filters: PskReporterFilters,

    /// Who hears us: the opt-in PSKReporter query behind the Shift+Y view
    /// (PAN-569). Independent of `enabled` (uploads).
    pub heard_by: HeardByConfig,
}

/// `[network.psk_reporter.heard_by]`: ask pskreporter.info which stations
/// reported our signal (PAN-569, I49).
///
/// Off by default because turning it on sends `[station].callsign` to a third
/// party. It sends the callsign and nothing else (no email address, no grid),
/// at most once every 5 minutes and only within 30 minutes of a
/// transmission. The reports are display only. Uploads (`enabled` on the
/// parent table) and this query are separate consents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeardByConfig {
    /// Query PSKReporter for reports of our own signal. Restart required.
    pub enabled: bool,
}

/// Reporter identification information
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReporterInfo {
    /// Software name
    pub software_name: String,

    /// Software version
    pub software_version: String,

    /// Antenna information
    pub antenna_info: Option<String>,

    /// Additional comments
    pub comments: Option<String>,
}

impl Default for ReporterInfo {
    fn default() -> Self {
        Self {
            software_name: "Pancetta".to_string(),
            software_version: env!("CARGO_PKG_VERSION").to_string(),
            antenna_info: None,
            comments: None,
        }
    }
}

/// PSKReporter filtering configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PskReporterFilters {
    /// Enabled modes for reporting
    pub enabled_modes: Vec<String>,

    /// Minimum frequency in Hz
    pub min_frequency: Option<u64>,

    /// Maximum frequency in Hz
    pub max_frequency: Option<u64>,
}

/// DX Cluster configuration
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DxClusterConfig {
    /// Enable DX cluster connection
    pub enabled: bool,

    /// Cluster servers
    pub servers: Vec<ClusterServer>,

    /// Connection settings
    pub connection: ClusterConnectionConfig,

    /// Filtering settings
    pub filtering: ClusterFilteringConfig,
}

/// DX cluster server definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterServer {
    /// Server name
    pub name: String,

    /// Server hostname
    pub hostname: String,

    /// Server port
    pub port: u16,

    /// Server type
    pub server_type: ClusterType,

    /// Authentication required
    pub auth_required: bool,

    /// Username
    pub username: Option<String>,

    /// Server priority
    pub priority: u8,
}

/// DX cluster types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterType {
    DxSpider,
    CC,
    ArCluster,
    Packet,
    Websocket,
}

/// Cluster connection configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClusterConnectionConfig {
    /// Reconnection delay in seconds
    pub reconnect_delay_seconds: u64,

    /// Connection timeout
    pub timeout_seconds: u32,
}

/// Cluster filtering configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClusterFilteringConfig {
    /// Band filters
    pub bands: Vec<String>,

    /// Mode filters
    pub modes: Vec<String>,

    /// Minimum frequency
    pub min_frequency: Option<u64>,

    /// Maximum frequency
    pub max_frequency: Option<u64>,

    /// Duplicate filtering
    pub duplicate_window_minutes: u32,
}

/// Reliability configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct ReliabilityConfig {
    /// Retry configuration
    pub retry: RetryConfig,

    /// Circuit breaker settings
    pub circuit_breaker: CircuitBreakerConfig,

    /// Health check settings
    pub health_check: HealthCheckConfig,
}

/// Quick-retry schedule for per-QSO logbook uploads (ClubLog, QRZ Logbook,
/// eQSL, cqdx.io — PAN-57). After `max_attempts` tries a failing destination
/// moves to a slow lane that retries every 5 minutes; queued uploads survive a
/// restart in `~/.pancetta/upload_outbox.json`. Restart-required.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RetryConfig {
    /// Tries in the quick burst, counting the first (>= 1).
    pub max_attempts: u32,

    /// Wait after the first failure, in milliseconds.
    pub base_delay_ms: u64,

    /// Cap on any quick-retry wait, in milliseconds (>= `base_delay_ms`).
    pub max_delay_ms: u64,

    /// Each wait is the previous one times this (finite, >= 1.0).
    pub backoff_multiplier: f32,

    /// Each wait varies by ± this fraction (finite, 0.0–1.0).
    pub jitter_factor: f32,
}

/// Circuit breaker configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CircuitBreakerConfig {
    /// Enable circuit breaker
    pub enabled: bool,

    /// Timeout in milliseconds
    pub timeout_ms: u64,
}

/// Health check configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HealthCheckConfig {
    /// Enable health checks
    pub enabled: bool,

    /// Health check timeout
    pub timeout_seconds: u32,
}

/// Custom service configuration
///
/// `Debug` is hand-written (see the redacting block below): every value in
/// `headers` and `parameters` prints as `<redacted>`.
#[derive(Clone, Serialize, Deserialize)]
pub struct CustomServiceConfig {
    /// Service name
    pub name: String,

    /// Service URL
    pub url: String,

    /// Service type
    pub service_type: String,

    /// Authentication configuration
    pub auth: Option<CustomAuthConfig>,

    /// Custom headers
    pub headers: HashMap<String, String>,

    /// Custom parameters
    pub parameters: HashMap<String, serde_json::Value>,

    /// Service enabled
    pub enabled: bool,
}

/// Custom authentication configuration
///
/// `Debug` is hand-written (see the redacting block below): every value in
/// `parameters` and `credentials` prints as `<redacted>`.
#[derive(Clone, Serialize, Deserialize)]
pub struct CustomAuthConfig {
    /// Authentication type
    pub auth_type: String,

    /// Authentication parameters
    pub parameters: HashMap<String, String>,

    /// Encrypted credentials
    pub credentials: HashMap<String, String>,
}

impl Default for PskReporterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            upload_interval_seconds: 300,
            max_pending_reports: 2000,
            reporter_info: ReporterInfo::default(),
            filters: PskReporterFilters::default(),
            heard_by: HeardByConfig::default(),
        }
    }
}

impl Default for PskReporterFilters {
    fn default() -> Self {
        Self {
            enabled_modes: vec![
                "PSK31".to_string(),
                "PSK63".to_string(),
                "FT8".to_string(),
                "FT4".to_string(),
                "JS8".to_string(),
            ],
            min_frequency: None,
            max_frequency: None,
        }
    }
}

/// cqdx.io integration configuration
///
/// `#[serde(default)]` at the container level (see `PskReporterConfig`'s
/// doc comment for why): a missing field falls back to this struct's own
/// `Default::default()` (e.g. `poll_interval_secs: 30`), not to `0`.
///
/// `Debug` is hand-written (see the redacting block below): a set `token`
/// prints as `Some("<redacted>")`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CqdxConfig {
    /// Enable cqdx.io integration
    pub enabled: bool,

    /// cqdx.io base URL
    pub base_url: String,

    /// Personal Access Token for authentication
    pub token: Option<String>,

    /// Priority spot poll interval in seconds
    pub poll_interval_secs: u64,

    /// Station-agent trust refresh interval, in seconds (dispensa Q-0043). With
    /// cqdx.io enabled and a token, each tick fetches the cqdx.io authorizations that
    /// replace the station agent's admission set and owner edges. In both modes each
    /// tick rereads the local `clients/<keyId>.pub` keys; with cqdx.io this starts
    /// after the first successful fetch. Separate from
    /// `poll_interval_secs` (the priority-spot poll). Minimum 10, checked even with
    /// cqdx.io disabled.
    pub authorizations_poll_interval_secs: u64,
}

impl Default for CqdxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: "https://cqdx.io".to_string(),
            token: None,
            poll_interval_secs: 30,
            authorizations_poll_interval_secs: 45,
        }
    }
}

impl Default for ClusterConnectionConfig {
    fn default() -> Self {
        Self {
            reconnect_delay_seconds: 30,
            timeout_seconds: 30,
        }
    }
}

impl Default for ClusterFilteringConfig {
    fn default() -> Self {
        Self {
            bands: vec![],
            modes: vec![],
            min_frequency: None,
            max_frequency: None,
            duplicate_window_minutes: 10,
        }
    }
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 10000,
            backoff_multiplier: 2.0,
            jitter_factor: 0.1,
        }
    }
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_ms: 60000,
        }
    }
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_seconds: 10,
        }
    }
}

impl ConfigSection for NetworkConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        // PAN-57: the upload retry schedule is live, so nonsense is refused
        // whether or not an upload target is enabled.
        let r = &self.reliability.retry;
        if r.max_attempts == 0 {
            return Err(ConfigError::InvalidValue {
                field: "reliability.retry.max_attempts".to_string(),
                value: r.max_attempts.to_string(),
            });
        }
        if !r.backoff_multiplier.is_finite() || r.backoff_multiplier < 1.0 {
            return Err(ConfigError::InvalidValue {
                field: "reliability.retry.backoff_multiplier".to_string(),
                value: r.backoff_multiplier.to_string(),
            });
        }
        if !r.jitter_factor.is_finite() || !(0.0..=1.0).contains(&r.jitter_factor) {
            return Err(ConfigError::InvalidValue {
                field: "reliability.retry.jitter_factor".to_string(),
                value: r.jitter_factor.to_string(),
            });
        }
        if r.base_delay_ms > r.max_delay_ms {
            return Err(ConfigError::Validation(format!(
                "reliability.retry.base_delay_ms ({}) must not exceed max_delay_ms ({})",
                r.base_delay_ms, r.max_delay_ms
            )));
        }

        // Validate PSKReporter settings
        if self.psk_reporter.enabled {
            if self.psk_reporter.upload_interval_seconds == 0 {
                return Err(ConfigError::InvalidValue {
                    field: "psk_reporter.upload_interval_seconds".to_string(),
                    value: self.psk_reporter.upload_interval_seconds.to_string(),
                });
            }

            if self.psk_reporter.max_pending_reports == 0 {
                return Err(ConfigError::InvalidValue {
                    field: "psk_reporter.max_pending_reports".to_string(),
                    value: self.psk_reporter.max_pending_reports.to_string(),
                });
            }
        }

        // PAN-575: an age limit of zero days marks nothing, so an explicit
        // zero is rejected rather than silently disabling every marker.
        if self.lotw_activity.max_age_days == 0 {
            return Err(ConfigError::Validation(
                "network.lotw_activity.max_age_days must be at least 1".to_string(),
            ));
        }

        // cqdx.io validation
        if self.cqdx.enabled {
            if self.cqdx.token.is_none() || self.cqdx.token.as_ref().is_none_or(|t| t.is_empty()) {
                return Err(ConfigError::Validation(
                    "cqdx.io integration enabled but no PAT token configured".to_string(),
                ));
            }
            if self.cqdx.poll_interval_secs < 10 {
                return Err(ConfigError::Validation(
                    "cqdx.io poll interval must be at least 10 seconds".to_string(),
                ));
            }
        }
        // PAN-309: validated even with cqdx disabled, because static mode
        // (station agent without cqdx) drives its local trust refresh from
        // this same knob — an unvalidated 0 here would spin the refresh loop
        // with no delay.
        if self.cqdx.authorizations_poll_interval_secs < 10 {
            return Err(ConfigError::Validation(
                "cqdx.io authorizations poll interval must be at least 10 seconds".to_string(),
            ));
        }

        // ClubLog upload validation — enabling requires the credentials the
        // realtime.php POST needs (email, password, api_key). The callsign may
        // be left empty (the coordinator falls back to the QSO's own call).
        if self.clublog.enabled {
            if self.clublog.email.is_empty() {
                return Err(ConfigError::Validation(
                    "ClubLog upload enabled but no email configured".to_string(),
                ));
            }
            if self.clublog.password.is_empty() {
                return Err(ConfigError::Validation(
                    "ClubLog upload enabled but no password configured".to_string(),
                ));
            }
            // An empty api_key is fine IF the running binary has a compiled-in
            // key to fall back on at point of use (see default_clublog_api_key's
            // doc comment) — only reject when NEITHER the file nor the binary
            // can supply one.
            if self.clublog.api_key.is_empty() && default_clublog_api_key().is_empty() {
                return Err(ConfigError::Validation(
                    "ClubLog upload enabled but no api_key configured".to_string(),
                ));
            }
        }

        // QRZ Logbook upload validation — enabling requires the per-logbook API key.
        if self.qrz_logbook.enabled && self.qrz_logbook.api_key.is_empty() {
            return Err(ConfigError::Validation(
                "QRZ Logbook upload enabled but no api_key configured".to_string(),
            ));
        }

        // LoTW upload validation — signing requires the tqsl binary path AND
        // the TQSL Station Location name.
        if self.lotw.enabled {
            if self.lotw.tqsl_path.is_empty() {
                return Err(ConfigError::Validation(
                    "LoTW upload enabled but no tqsl_path configured".to_string(),
                ));
            }
            if self.lotw.station_location.is_empty() {
                return Err(ConfigError::Validation(
                    "LoTW upload enabled but no station_location configured".to_string(),
                ));
            }
        }

        // eQSL upload validation — enabling requires the account credentials.
        if self.eqsl.enabled {
            if self.eqsl.username.is_empty() {
                return Err(ConfigError::Validation(
                    "eQSL upload enabled but no username configured".to_string(),
                ));
            }
            if self.eqsl.password.is_empty() {
                return Err(ConfigError::Validation(
                    "eQSL upload enabled but no password configured".to_string(),
                ));
            }
        }

        // QRZ XML lookup validation — enabling requires the paid subscription
        // username + password.
        if self.qrz_xml.enabled {
            if self.qrz_xml.username.is_empty() {
                return Err(ConfigError::Validation(
                    "QRZ XML lookup enabled but no username configured".to_string(),
                ));
            }
            if self.qrz_xml.password.is_empty() {
                return Err(ConfigError::Validation(
                    "QRZ XML lookup enabled but no password configured".to_string(),
                ));
            }
        }

        // Station-agent validation.
        // Reject an empty `audit_log_path` string (should be `None`, not "").
        if let Some(path) = self.station_agent.audit_log_path.as_ref() {
            if path.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "station_agent.audit_log_path is set but empty".to_string(),
                ));
            }
        }

        // When the station agent is enabled, the remote transport needs both the
        // relay endpoint and the pairing API endpoint — without them the
        // component cannot connect or pair, so an `enabled = true` config that
        // omits either is a misconfiguration.
        if self.station_agent.enabled {
            if self
                .station_agent
                .relay_url
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err(ConfigError::Validation(
                    "station_agent.enabled = true requires a non-empty relay_url".to_string(),
                ));
            }
            if self
                .station_agent
                .pairing_api_url
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err(ConfigError::Validation(
                    "station_agent.enabled = true requires a non-empty pairing_api_url".to_string(),
                ));
            }
        }

        // Optional-but-present URLs must be non-empty when supplied (even with
        // the agent disabled), so a partial config isn't silently accepted.
        for (name, val) in [
            ("relay_url", &self.station_agent.relay_url),
            ("pairing_api_url", &self.station_agent.pairing_api_url),
            ("key_dir", &self.station_agent.key_dir),
        ] {
            if let Some(v) = val {
                if v.trim().is_empty() {
                    return Err(ConfigError::Validation(format!(
                        "station_agent.{name} is set but empty"
                    )));
                }
            }
        }

        if let Some(value) = &self.station_agent.relay_url {
            validate_station_agent_url(value, "relay_url", "wss", "ws")?;
        }
        if let Some(value) = &self.station_agent.pairing_api_url {
            StationAgentConfig::validate_pairing_api_url(value)?;
        }

        // An empty `tx_allow_list` is NOT a hard error. Without cqdx.io auto-populate
        // no client can connect, so an enabled transport never dials the relay. With
        // auto-populate an empty static list is normal: cqdx.io supplies admission,
        // and arming TX still needs an owner edge plus a key stored by
        // `pancetta trust-client` (PAN-309, PAN-362).
        if self.station_agent.tx_allow_list.is_empty() {
            if self.station_agent.enabled && !self.cqdx.enabled {
                tracing::warn!(
                    target: "config.station_agent",
                    "station_agent.enabled = true but tx_allow_list is empty and cqdx auto-populate \
                     is disabled — no client keyId to admit; add the client's keyId to \
                     station_agent.tx_allow_list, or enable cqdx.io integration (dispensa Q-0043) \
                     so it populates automatically, which lets cqdx.io decide who may connect and \
                     use non-TX control"
                );
            } else if self.station_agent.remote_tx_enabled {
                tracing::warn!(
                    target: "config.station_agent",
                    "remote_tx_enabled = true but tx_allow_list is empty. Without cqdx.io auto-populate \
                     no client can arm remote TX; with it, a client can arm only after it has an owner \
                     edge on cqdx.io and its device key is stored with `pancetta trust-client` \
                     (fail-closed)"
                );
            }
        }

        // PAN-570: an enabled Wavelog section needs a usable, non-private
        // address (PAN-361 rule), a token and a station profile.
        if let Some(message) = self.wavelog.validation_error() {
            return Err(ConfigError::Validation(message));
        }

        // WSJT-X UDP validation
        self.wsjtx_udp.validate_section()?;
        self.remote_gateway.validate_section()?;

        Ok(())
    }

    fn merge_with(&mut self, other: Self) {
        // Merge service configurations unconditionally so that
        // user configs can disable services enabled by the system config.
        self.psk_reporter = other.psk_reporter;
        self.dx_cluster = other.dx_cluster;
        self.reliability = other.reliability;
        self.cqdx = other.cqdx;
        self.clublog = other.clublog;
        self.qrz_logbook = other.qrz_logbook;
        self.lotw = other.lotw;
        self.lotw_activity = other.lotw_activity;
        self.eqsl = other.eqsl;
        self.wavelog = other.wavelog;
        self.qrz_xml = other.qrz_xml;
        self.remote_gateway.merge_with(other.remote_gateway);
        self.station_agent = other.station_agent;
        self.wsjtx_udp.merge_with(other.wsjtx_udp);

        // Merge custom services
        self.custom_services.extend(other.custom_services);
    }
}

// ---------------------------------------------------------------------------
// Redacting Debug for credential-bearing configs (security review §3.1).
// These structs hold plaintext secrets; `#[derive(Debug)]` was removed so a
// stray `debug!("{:?}", cfg)` or a panic that formats one can never dump a
// password / api_key / cert secret. Non-secret fields are still shown.
//
// PAN-363 adds the cqdx Personal Access Token and the custom-service maps
// (`headers`, `parameters`, auth `parameters`, `credentials`). Free-form maps
// cannot be classified by key name, so they print every key with every value
// `<redacted>`. These newer impls destructure `Self` exhaustively, so a field
// added later fails to compile until its Debug line is written.
// PAN-568: the marker's single definition lives in [`crate::secrets`], so
// the support bundle's field and value redaction use the same string.
// ---------------------------------------------------------------------------
use crate::secrets::REDACTED;

/// Debug view of a map that shows its keys, in sorted order for
/// deterministic output, and prints every value as [`REDACTED`].
struct RedactedValues<'a, V>(&'a HashMap<String, V>);

impl<V> std::fmt::Debug for RedactedValues<'_, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut keys: Vec<&String> = self.0.keys().collect();
        keys.sort_unstable();
        f.debug_map()
            .entries(keys.into_iter().map(|key| (key, REDACTED)))
            .finish()
    }
}

impl std::fmt::Debug for RemoteGatewayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteGatewayConfig")
            .field("enabled", &self.enabled)
            .field("bind_addr", &self.bind_addr)
            .field("auth_token", &self.auth_token.as_ref().map(|_| REDACTED))
            .field("allowed_origins", &self.allowed_origins)
            .field("allow_network_exposure", &self.allow_network_exposure)
            .finish()
    }
}

impl std::fmt::Debug for CqdxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            enabled,
            base_url,
            token,
            poll_interval_secs,
            authorizations_poll_interval_secs,
        } = self;
        f.debug_struct("CqdxConfig")
            .field("enabled", enabled)
            .field("base_url", base_url)
            .field("token", &token.as_ref().map(|_| REDACTED))
            .field("poll_interval_secs", poll_interval_secs)
            .field(
                "authorizations_poll_interval_secs",
                authorizations_poll_interval_secs,
            )
            .finish()
    }
}

impl std::fmt::Debug for CustomServiceConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            url,
            service_type,
            auth,
            headers,
            parameters,
            enabled,
        } = self;
        f.debug_struct("CustomServiceConfig")
            .field("name", name)
            .field("url", url)
            .field("service_type", service_type)
            .field("auth", auth)
            .field("headers", &RedactedValues(headers))
            .field("parameters", &RedactedValues(parameters))
            .field("enabled", enabled)
            .finish()
    }
}

impl std::fmt::Debug for CustomAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            auth_type,
            parameters,
            credentials,
        } = self;
        f.debug_struct("CustomAuthConfig")
            .field("auth_type", auth_type)
            .field("parameters", &RedactedValues(parameters))
            .field("credentials", &RedactedValues(credentials))
            .finish()
    }
}

impl std::fmt::Debug for ClubLogConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClubLogConfig")
            .field("enabled", &self.enabled)
            .field("email", &self.email)
            .field("password", &REDACTED)
            .field("callsign", &self.callsign)
            .field("api_key", &REDACTED)
            .finish()
    }
}

impl std::fmt::Debug for QrzLogbookConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QrzLogbookConfig")
            .field("enabled", &self.enabled)
            .field("api_key", &REDACTED)
            .finish()
    }
}

impl std::fmt::Debug for EqslConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EqslConfig")
            .field("enabled", &self.enabled)
            .field("username", &self.username)
            .field("password", &REDACTED)
            .field("qth_nickname", &self.qth_nickname)
            .finish()
    }
}

impl std::fmt::Debug for WavelogConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            enabled,
            url,
            token: _,
            station_profile_id,
            allow_private_targets,
        } = self;
        f.debug_struct("WavelogConfig")
            .field("enabled", enabled)
            .field("url", url)
            .field("token", &REDACTED)
            .field("station_profile_id", station_profile_id)
            .field("allow_private_targets", allow_private_targets)
            .finish()
    }
}

impl std::fmt::Debug for QrzXmlConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QrzXmlConfig")
            .field("enabled", &self.enabled)
            .field("username", &self.username)
            .field("password", &REDACTED)
            .finish()
    }
}

#[cfg(test)]
// rationale: test builders assign credential fields after default() for
// readability; sequential assignment reads clearer than a struct-update splat
// (mirrors pancetta-hamlib mock.rs).
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    // ----- PAN-57: upload retry schedule validation. ------------------------

    fn with_retry(f: impl FnOnce(&mut RetryConfig)) -> ConfigResult<()> {
        let mut cfg = NetworkConfig::default();
        f(&mut cfg.reliability.retry);
        cfg.validate_section()
    }

    #[test]
    fn default_retry_config_validates() {
        assert!(with_retry(|_| {}).is_ok());
        let r = RetryConfig::default();
        assert_eq!(
            (
                r.max_attempts,
                r.base_delay_ms,
                r.max_delay_ms,
                r.backoff_multiplier,
                r.jitter_factor
            ),
            (3, 1000, 10_000, 2.0, 0.1)
        );
    }

    #[test]
    fn retry_max_attempts_zero_is_rejected() {
        match with_retry(|r| r.max_attempts = 0) {
            Err(ConfigError::InvalidValue { field, value }) => {
                assert_eq!(field, "reliability.retry.max_attempts");
                assert_eq!(value, "0");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    #[test]
    fn retry_multiplier_below_one_is_rejected() {
        for bad in [0.5, f32::NAN, f32::INFINITY] {
            match with_retry(|r| r.backoff_multiplier = bad) {
                Err(ConfigError::InvalidValue { field, .. }) => {
                    assert_eq!(field, "reliability.retry.backoff_multiplier")
                }
                other => panic!("{bad}: expected InvalidValue, got {other:?}"),
            }
        }
        assert!(with_retry(|r| r.backoff_multiplier = 1.0).is_ok());
    }

    #[test]
    fn retry_jitter_outside_unit_interval_is_rejected() {
        for bad in [3.0, -0.1, f32::NAN] {
            match with_retry(|r| r.jitter_factor = bad) {
                Err(ConfigError::InvalidValue { field, .. }) => {
                    assert_eq!(field, "reliability.retry.jitter_factor")
                }
                other => panic!("{bad}: expected InvalidValue, got {other:?}"),
            }
        }
        assert!(with_retry(|r| r.jitter_factor = 0.0).is_ok());
        assert!(with_retry(|r| r.jitter_factor = 1.0).is_ok());
    }

    #[test]
    fn retry_base_above_max_is_rejected() {
        match with_retry(|r| {
            r.base_delay_ms = 20_000;
            r.max_delay_ms = 10;
        }) {
            Err(ConfigError::Validation(msg)) => assert_eq!(
                msg,
                "reliability.retry.base_delay_ms (20000) must not exceed max_delay_ms (10)"
            ),
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    const GOOD_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn gw(enabled: bool, bind: &str, token: Option<&str>) -> RemoteGatewayConfig {
        RemoteGatewayConfig {
            enabled,
            bind_addr: bind.into(),
            auth_token: token.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn remote_gateway_enabled_requires_auth_token() {
        for token in [
            None,
            Some(String::new()),
            Some("x".repeat(31)),
            Some(format!("{} y", "x".repeat(31))),
            Some(format!("{}\0", "x".repeat(32))),
        ] {
            let err = gw(true, "127.0.0.1:4080", token.as_deref())
                .validate_section()
                .unwrap_err()
                .to_string();
            assert!(err.contains("network.remote_gateway.auth_token"));
            assert!(err.contains("openssl rand -hex 32"));
            if let Some(token) = token.filter(|t| !t.is_empty()) {
                assert!(!err.contains(&token));
            }
        }
        assert!(gw(true, "127.0.0.1:4080", Some(GOOD_TOKEN))
            .validate_section()
            .is_ok());
    }

    #[test]
    fn remote_gateway_loopback_bind_needs_no_opt_in() {
        for bind in ["127.0.0.1:4080", "127.0.0.2:4080", "[::1]:4080"] {
            assert!(gw(true, bind, Some(GOOD_TOKEN)).validate_section().is_ok());
        }
    }

    #[test]
    fn remote_gateway_non_loopback_bind_requires_explicit_opt_in() {
        for bind in [
            "0.0.0.0:4080",
            "192.168.1.50:4080",
            "[::]:4080",
            "[::ffff:127.0.0.1]:4080",
        ] {
            let mut cfg = gw(true, bind, Some(GOOD_TOKEN));
            let err = cfg.validate_section().unwrap_err().to_string();
            assert!(err.contains("is not a loopback address"));
            assert!(err.contains("allow_network_exposure = true"));
            cfg.allow_network_exposure = true;
            assert!(cfg.validate_section().is_ok());
            cfg.auth_token = None;
            assert!(cfg.validate_section().is_err());
        }
    }

    #[test]
    fn remote_gateway_bind_addr_must_be_ip_and_port() {
        for bind in ["localhost:4080", "not-an-address", "127.0.0.1"] {
            assert!(gw(true, bind, Some(GOOD_TOKEN))
                .validate_section()
                .unwrap_err()
                .to_string()
                .contains("must be an IP address and port"));
        }
    }

    #[test]
    fn remote_gateway_allowed_origins_must_be_bare_origins() {
        let mut cfg = gw(true, "127.0.0.1:4080", Some(GOOD_TOKEN));
        for origins in [
            vec![],
            vec!["http://localhost:8081"],
            vec!["https://cqdx.io", "http://127.0.0.1:19006"],
        ] {
            cfg.allowed_origins = origins.into_iter().map(str::to_owned).collect();
            assert!(cfg.validate_section().is_ok());
        }
        for origin in [
            "",
            "*",
            "null",
            "cqdx.io",
            "https://cqdx.io/",
            "https://cqdx.io/app",
            "https://cqdx.io?x=1",
            "ftp://cqdx.io",
            " https://cqdx.io",
            "https://user@cqdx.io",
            "https://cqdx.io#f",
        ] {
            cfg.allowed_origins = vec![origin.into()];
            assert!(cfg
                .validate_section()
                .unwrap_err()
                .to_string()
                .contains("allowed_origins entry"));
        }
    }

    #[test]
    fn remote_gateway_allowed_origins_reject_malformed_authorities() {
        let mut cfg = gw(true, "127.0.0.1:4080", Some(GOOD_TOKEN));
        for origin in [
            // No host.
            "http://:8081",
            // Port not numeric / empty / out of range.
            "http://localhost:notaport",
            "http://localhost:99999",
            "http://localhost:",
            "http://localhost:+80",
            // Unbracketed IPv6, unclosed bracket, non-address bracket content.
            "http://::1:8080",
            "http://[::1",
            "http://[not-an-ipv6]:8081",
            "http://[::1]:8081:extra",
        ] {
            cfg.allowed_origins = vec![origin.into()];
            assert!(
                cfg.validate_section().is_err(),
                "allowed_origins entry {origin:?} should be rejected"
            );
        }
        for origin in [
            "http://localhost:8081",
            "http://localhost:65535",
            "https://cqdx.io",
            "http://[::1]",
            "http://[::1]:8081",
            "HTTP://LocalHost:8081",
        ] {
            cfg.allowed_origins = vec![origin.into()];
            assert!(
                cfg.validate_section().is_ok(),
                "allowed_origins entry {origin:?} should be accepted"
            );
        }
    }

    #[test]
    fn remote_gateway_allowed_origins_reject_entries_no_browser_sends() {
        let mut cfg = gw(true, "127.0.0.1:4080", Some(GOOD_TOKEN));
        for (origin, canonical) in [
            // Default ports are omitted from a browser's Origin.
            ("http://localhost:80", Some("http://localhost")),
            ("https://cqdx.io:443", Some("https://cqdx.io")),
            // Hosts the URL parser rewrites.
            ("http://foo\\bar", None),
            ("http://127.1", Some("http://127.0.0.1")),
            ("http://[0:0::1]", Some("http://[::1]")),
            // Hosts the URL parser refuses, and port 0.
            ("http://exa[mple.com", None),
            ("http://localhost:0", None),
        ] {
            cfg.allowed_origins = vec![origin.into()];
            let err = cfg.validate_section().unwrap_err().to_string();
            assert!(err.contains("allowed_origins entry"), "{origin:?}: {err}");
            match canonical {
                Some(c) => assert!(err.contains(&format!("{c:?}")), "{origin:?}: {err}"),
                None => assert!(!err.contains("a browser sends"), "{origin:?}: {err}"),
            }
        }
    }

    #[test]
    fn remote_gateway_disabled_is_not_validated() {
        let mut cfg = gw(false, "garbage", None);
        cfg.allowed_origins = vec!["*".into()];
        assert!(cfg.validate_section().is_ok());
        assert!(crate::Config::default().validate().is_ok());
    }

    #[test]
    fn network_validation_covers_remote_gateway() {
        let network = NetworkConfig {
            remote_gateway: gw(true, "127.0.0.1:4080", None),
            ..Default::default()
        };
        assert!(network.validate_section().is_err());
        assert!(crate::Config {
            network,
            ..Default::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn credential_debug_is_redacted() {
        let gateway = gw(true, "127.0.0.1:4080", Some(GOOD_TOKEN));
        let debug = format!("{gateway:?}");
        assert!(!debug.contains(GOOD_TOKEN));
        assert!(debug.contains("<redacted>"));
        let network = NetworkConfig {
            remote_gateway: gateway,
            ..Default::default()
        };
        let debug = format!("{network:?}");
        assert!(!debug.contains(GOOD_TOKEN));
        assert!(debug.contains("<redacted>"));
        // A secret must never appear in Debug output (defense-in-depth: a stray
        // debug!("{:?}", cfg) or a panic that formats config can't leak it).
        let mut cl = ClubLogConfig::default();
        cl.password = "hunter2SECRET".into();
        cl.api_key = "clubKEY_abc".into();
        let s = format!("{cl:?}");
        assert!(!s.contains("hunter2SECRET"), "ClubLog password leaked: {s}");
        assert!(!s.contains("clubKEY_abc"), "ClubLog api_key leaked: {s}");
        assert!(s.contains("<redacted>"));

        let mut eq = EqslConfig::default();
        eq.password = "eqslPW_xyz".into();
        assert!(!format!("{eq:?}").contains("eqslPW_xyz"));

        let mut qx = QrzXmlConfig::default();
        qx.password = "qrzPW_123".into();
        assert!(!format!("{qx:?}").contains("qrzPW_123"));

        let mut qb = QrzLogbookConfig::default();
        qb.api_key = "qrzLogbookKEY".into();
        assert!(!format!("{qb:?}").contains("qrzLogbookKEY"));

        // PAN-363: the cqdx Personal Access Token, alone and inside the
        // network config.
        let mut cqdx = CqdxConfig::default();
        cqdx.token = Some("pat_cqdxSECRET".into());
        let s = format!("{cqdx:?}");
        assert!(!s.contains("pat_cqdxSECRET"), "cqdx token leaked: {s}");
        assert!(s.contains("<redacted>"), "cqdx token not redacted: {s}");
        let network = NetworkConfig {
            cqdx,
            ..Default::default()
        };
        let s = format!("{network:?}");
        assert!(!s.contains("pat_cqdxSECRET"), "cqdx token leaked: {s}");
        assert!(s.contains("<redacted>"), "cqdx token not redacted: {s}");

        // PAN-363: LoTW uses the shared `<redacted>` marker.
        let mut lotw = LotwUploadConfig::default();
        lotw.password = "lotwPW_SECRET".into();
        let s = format!("{lotw:?}");
        assert!(!s.contains("lotwPW_SECRET"), "LoTW password leaked: {s}");
        assert!(
            s.contains(r#"password: "<redacted>""#),
            "LoTW password not redacted with the shared marker: {s}"
        );
    }

    #[test]
    fn test_default_network_config() {
        let config = NetworkConfig::default();
        assert!(!config.psk_reporter.enabled);
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_psk_reporter_validation() {
        let mut config = NetworkConfig::default();
        config.psk_reporter.enabled = true;

        // Valid configuration
        assert!(config.validate_section().is_ok());

        // Invalid upload interval
        config.psk_reporter.upload_interval_seconds = 0;
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn psk_reporter_max_pending_reports_defaults_to_2000_and_rejects_zero_when_enabled() {
        let mut config = NetworkConfig::default();
        assert_eq!(config.psk_reporter.max_pending_reports, 2000);
        config.psk_reporter.max_pending_reports = 0;
        assert!(
            config.validate_section().is_ok(),
            "a disabled section is not validated"
        );
        config.psk_reporter.enabled = true;
        match config.validate_section() {
            Err(ConfigError::InvalidValue { field, value }) => {
                assert_eq!(field, "psk_reporter.max_pending_reports");
                assert_eq!(value, "0");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    #[test]
    fn test_psk_reporter_filters() {
        let filters = PskReporterFilters::default();
        assert!(filters.enabled_modes.contains(&"FT8".to_string()));
    }

    #[test]
    fn test_dx_cluster_server() {
        let server = ClusterServer {
            name: "Test Cluster".to_string(),
            hostname: "cluster.example.com".to_string(),
            port: 7300,
            server_type: ClusterType::DxSpider,
            auth_required: false,
            username: None,
            priority: 1,
        };

        assert_eq!(server.port, 7300);
        assert!(!server.auth_required);
    }

    #[test]
    fn test_cqdx_defaults() {
        let config = CqdxConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.base_url, "https://cqdx.io");
        assert!(config.token.is_none());
        assert_eq!(config.poll_interval_secs, 30);
    }

    #[test]
    fn test_cqdx_validation_enabled_without_token() {
        let mut config = NetworkConfig::default();
        config.cqdx.enabled = true;
        config.cqdx.token = None;
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn test_cqdx_validation_enabled_with_token() {
        let mut config = NetworkConfig::default();
        config.cqdx.enabled = true;
        config.cqdx.token = Some("pat_abc123".to_string());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_cqdx_validation_disabled_no_token_ok() {
        let config = NetworkConfig::default();
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_cqdx_validation_poll_interval_bounds() {
        let mut config = NetworkConfig::default();
        config.cqdx.enabled = true;
        config.cqdx.token = Some("pat_abc123".to_string());
        config.cqdx.poll_interval_secs = 5; // too low
        assert!(config.validate_section().is_err());

        config.cqdx.poll_interval_secs = 30;
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_cqdx_validation_authorizations_poll_interval_too_low() {
        let mut config = NetworkConfig::default();
        config.cqdx.enabled = true;
        config.cqdx.token = Some("pat_abc123".to_string());
        config.cqdx.authorizations_poll_interval_secs = 5; // too low
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn test_cqdx_validation_authorizations_poll_interval_ok() {
        let mut config = NetworkConfig::default();
        config.cqdx.enabled = true;
        config.cqdx.token = Some("pat_abc123".to_string());
        config.cqdx.authorizations_poll_interval_secs = 45;
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_cqdx_validation_authorizations_poll_interval_too_low_without_cqdx() {
        // PAN-309: static mode (station agent without cqdx) drives its trust
        // refresh from the same knob, so the 10 s minimum must hold even when
        // cqdx integration is disabled — otherwise 0 is accepted and the
        // refresh loop spins with no delay.
        let mut config = NetworkConfig::default();
        config.cqdx.enabled = false;
        config.cqdx.authorizations_poll_interval_secs = 0;
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn test_clublog_defaults_disabled() {
        let config = NetworkConfig::default();
        assert!(!config.clublog.enabled);
        assert!(config.clublog.email.is_empty());
        assert!(config.clublog.password.is_empty());
        assert!(config.clublog.callsign.is_empty());
        assert!(config.clublog.api_key.is_empty());
        // Disabled with empty creds must validate cleanly.
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_qrz_logbook_defaults_disabled() {
        let config = NetworkConfig::default();
        assert!(!config.qrz_logbook.enabled);
        assert!(config.qrz_logbook.api_key.is_empty());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_clublog_validation_enabled_without_creds_fails() {
        // Whether a bare "email + password, no api_key" config is valid
        // depends on whether this binary has a compiled-in fallback key —
        // conditional so `CLUBLOG_API_KEY=... cargo test` (the official
        // release build mode) exercises real assertions instead of failing
        // on a hardcoded no-compiled-key assumption (Codex review, PR #325).
        let has_compiled_key = !default_clublog_api_key().is_empty();

        let mut config = NetworkConfig::default();
        config.clublog.enabled = true;
        // No creds at all — always invalid regardless of compiled key
        // (email/password are never supplied by the compiled fallback).
        assert!(config.validate_section().is_err());

        // Email only — still missing password.
        config.clublog.email = "op@example.com".to_string();
        assert!(config.validate_section().is_err());

        // Email + password, no api_key — valid iff a compiled key exists.
        config.clublog.password = "secret".to_string();
        if has_compiled_key {
            assert!(config.validate_section().is_ok());
        } else {
            assert!(config.validate_section().is_err());
        }

        // All required creds present explicitly — always valid.
        config.clublog.api_key = "appkey123".to_string();
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_qrz_logbook_validation_enabled_without_key_fails() {
        let mut config = NetworkConfig::default();
        config.qrz_logbook.enabled = true;
        assert!(config.validate_section().is_err());

        config.qrz_logbook.api_key = "qrzkey123".to_string();
        assert!(config.validate_section().is_ok());
    }

    /// Regression for the real-world bug where an operator's `[network.qrz_logbook]`
    /// (and clublog/lotw/eqsl/qrz_xml/cqdx/reliability/
    /// remote_gateway/station_agent) settings, correctly present in their config
    /// file, were silently discarded during multi-source merging: `merge_with`
    /// only ever copied `psk_reporter`/`dx_cluster`
    /// from `other`, so every later-added integration always reverted to its
    /// compiled-in (disabled) default regardless of what the file said.
    #[test]
    fn merge_with_carries_over_every_opt_in_integration() {
        let mut base = NetworkConfig::default();

        let mut file_cfg = NetworkConfig::default();
        file_cfg.qrz_logbook.enabled = true;
        file_cfg.qrz_logbook.api_key = "qrzkey123".to_string();
        file_cfg.clublog.enabled = true;
        file_cfg.clublog.email = "op@example.com".to_string();
        file_cfg.clublog.password = "secret".to_string();
        file_cfg.clublog.api_key = "appkey123".to_string();
        file_cfg.lotw.enabled = true;
        file_cfg.lotw.tqsl_path = "/usr/bin/tqsl".to_string();
        file_cfg.lotw.station_location = "Home".to_string();
        file_cfg.eqsl.enabled = true;
        file_cfg.eqsl.username = "opcall".to_string();
        file_cfg.eqsl.password = "eqslpw".to_string();
        file_cfg.qrz_xml.enabled = true;
        file_cfg.qrz_xml.username = "opcall".to_string();
        file_cfg.qrz_xml.password = "qrzxmlpw".to_string();
        file_cfg.cqdx.enabled = true;
        file_cfg.cqdx.token = Some("pat_abc".to_string());
        file_cfg.remote_gateway.enabled = true;
        file_cfg.remote_gateway.bind_addr = "0.0.0.0:4080".into();
        file_cfg.remote_gateway.auth_token = Some(GOOD_TOKEN.into());
        file_cfg.remote_gateway.allowed_origins = vec!["http://localhost:8081".into()];
        file_cfg.remote_gateway.allow_network_exposure = true;
        file_cfg.station_agent.enabled = false; // exercised via bool identity below

        base.merge_with(file_cfg);

        assert!(
            base.qrz_logbook.enabled,
            "qrz_logbook.enabled must survive merge"
        );
        assert_eq!(base.qrz_logbook.api_key, "qrzkey123");
        assert!(base.clublog.enabled, "clublog.enabled must survive merge");
        assert_eq!(base.clublog.api_key, "appkey123");
        assert!(base.lotw.enabled, "lotw.enabled must survive merge");
        assert_eq!(base.lotw.station_location, "Home");
        assert!(base.eqsl.enabled, "eqsl.enabled must survive merge");
        assert!(base.qrz_xml.enabled, "qrz_xml.enabled must survive merge");
        assert!(base.cqdx.enabled, "cqdx.enabled must survive merge");
        assert_eq!(base.cqdx.token.as_deref(), Some("pat_abc"));
        assert_eq!(base.remote_gateway.bind_addr, "0.0.0.0:4080");
        assert_eq!(base.remote_gateway.auth_token.as_deref(), Some(GOOD_TOKEN));
        assert_eq!(
            base.remote_gateway.allowed_origins,
            ["http://localhost:8081"]
        );
        assert!(base.remote_gateway.allow_network_exposure);
        assert!(
            base.remote_gateway.enabled,
            "remote_gateway.enabled must survive merge"
        );
    }

    #[test]
    fn pan300_lotw_password_defaults_roundtrip_merge_and_debug() {
        let legacy: LotwUploadConfig = toml::from_str("enabled = false").unwrap();
        assert!(legacy.password.is_empty());
        let mut cfg = NetworkConfig::default();
        cfg.lotw.password = "certificate secret with spaces".into();
        let encoded = toml::to_string(&cfg).unwrap();
        let restored: NetworkConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(restored.lotw.password, cfg.lotw.password);
        assert!(!format!("{:?}", restored).contains(&cfg.lotw.password));
        let mut base = NetworkConfig::default();
        base.merge_with(restored);
        assert_eq!(base.lotw.password, cfg.lotw.password);
    }

    #[test]
    fn test_lotw_defaults_disabled() {
        let config = NetworkConfig::default();
        assert!(!config.lotw.enabled);
        assert!(config.lotw.tqsl_path.is_empty());
        assert!(config.lotw.station_location.is_empty());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_qrz_xml_defaults_disabled() {
        let config = NetworkConfig::default();
        assert!(!config.qrz_xml.enabled);
        assert!(config.qrz_xml.username.is_empty());
        assert!(config.qrz_xml.password.is_empty());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_lotw_validation_enabled_without_creds_fails() {
        let mut config = NetworkConfig::default();
        config.lotw.enabled = true;
        // No tqsl_path / station_location.
        assert!(config.validate_section().is_err());

        // tqsl_path only — still missing station_location.
        config.lotw.tqsl_path = "/usr/bin/tqsl".to_string();
        assert!(config.validate_section().is_err());

        // Both present.
        config.lotw.station_location = "Home Station".to_string();
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_eqsl_defaults_disabled() {
        let config = NetworkConfig::default();
        assert!(!config.eqsl.enabled);
        assert!(config.eqsl.username.is_empty());
        assert!(config.eqsl.password.is_empty());
        assert!(config.eqsl.qth_nickname.is_empty());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_eqsl_validation_enabled_without_creds_fails() {
        let mut config = NetworkConfig::default();
        config.eqsl.enabled = true;
        // No creds.
        assert!(config.validate_section().is_err());

        // Username only — still missing password.
        config.eqsl.username = "K5ARH".to_string();
        assert!(config.validate_section().is_err());

        // Both present (qth_nickname may stay empty).
        config.eqsl.password = "secret".to_string();
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_qrz_xml_validation_enabled_without_creds_fails() {
        let mut config = NetworkConfig::default();
        config.qrz_xml.enabled = true;
        // No creds at all.
        assert!(config.validate_section().is_err());

        // Username only — still missing password.
        config.qrz_xml.username = "K5ARH".to_string();
        assert!(config.validate_section().is_err());

        // Both present — valid.
        config.qrz_xml.password = "secret".to_string();
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_remote_gateway_defaults_when_section_absent() {
        // Deserializing a TOML string with NO [network.remote_gateway] section
        // must yield the default: disabled + localhost bind.
        let toml_str = "[network]\n";
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .unwrap_or(toml::Value::Table(Default::default()))
            .try_into()
            .expect("valid NetworkConfig");
        assert!(!net.remote_gateway.enabled);
        assert_eq!(net.remote_gateway.bind_addr, "127.0.0.1:4080");
        assert!(net.remote_gateway.auth_token.is_none());
        assert!(net.remote_gateway.allowed_origins.is_empty());
        assert!(!net.remote_gateway.allow_network_exposure);
    }

    #[test]
    fn test_station_agent_defaults_when_section_absent() {
        // Deserializing a TOML string with NO [network.station_agent] section
        // must yield the default: everything OFF / None.
        let toml_str = "[network]\n";
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .unwrap_or(toml::Value::Table(Default::default()))
            .try_into()
            .expect("valid NetworkConfig");
        assert!(!net.station_agent.enabled);
        assert!(!net.station_agent.remote_tx_enabled);
        assert!(net.station_agent.audit_log_path.is_none());
    }

    #[test]
    fn test_station_agent_default_impl() {
        let cfg = StationAgentConfig::default();
        assert!(!cfg.enabled);
        assert!(!cfg.remote_tx_enabled);
        assert!(cfg.audit_log_path.is_none());
    }

    #[test]
    fn test_station_agent_roundtrip() {
        let toml_str = r#"
[network.station_agent]
enabled = true
remote_tx_enabled = true
audit_log_path = "/tmp/agent-audit.jsonl"
"#;
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .unwrap()
            .try_into()
            .expect("valid NetworkConfig");
        assert!(net.station_agent.enabled);
        assert!(net.station_agent.remote_tx_enabled);
        assert_eq!(
            net.station_agent.audit_log_path.as_deref(),
            Some("/tmp/agent-audit.jsonl")
        );

        // Re-serialize and read back — round-trips.
        let ser = toml::to_string(&net).expect("serialize NetworkConfig");
        let reparsed: NetworkConfig = toml::from_str(&ser).expect("reparse");
        assert!(reparsed.station_agent.enabled);
        assert!(reparsed.station_agent.remote_tx_enabled);
        assert_eq!(
            reparsed.station_agent.audit_log_path.as_deref(),
            Some("/tmp/agent-audit.jsonl")
        );
    }

    #[test]
    fn test_station_agent_validation_ok_by_default() {
        let config = NetworkConfig::default();
        assert!(config.validate_section().is_ok());

        // As of P3.4, enabling the agent requires relay_url + pairing_api_url
        // (the transport can't connect/pair without them).
        let mut config = NetworkConfig::default();
        config.station_agent.enabled = true;
        config.station_agent.remote_tx_enabled = true;
        config.station_agent.relay_url = Some("wss://relay.example/ws".to_string());
        config.station_agent.pairing_api_url = Some("https://pair.example/api".to_string());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_station_agent_rejects_empty_audit_path() {
        let mut config = NetworkConfig::default();
        config.station_agent.audit_log_path = Some(String::new());
        assert!(config.validate_section().is_err());

        config.station_agent.audit_log_path = Some("   ".to_string());
        assert!(config.validate_section().is_err());

        config.station_agent.audit_log_path = Some("/tmp/a.jsonl".to_string());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_station_agent_p34_defaults_are_inert() {
        // The P3.4 URL/allow-list fields default to None / empty, agent off.
        let cfg = StationAgentConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.relay_url.is_none());
        assert!(cfg.pairing_api_url.is_none());
        assert!(cfg.key_dir.is_none());
        assert!(cfg.tx_allow_list.is_empty());

        // Absent section from TOML yields the same inert defaults.
        let toml_str = "[network]\n";
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .unwrap_or(toml::Value::Table(Default::default()))
            .try_into()
            .expect("valid NetworkConfig");
        assert!(net.station_agent.relay_url.is_none());
        assert!(net.station_agent.pairing_api_url.is_none());
        assert!(net.station_agent.key_dir.is_none());
        assert!(net.station_agent.tx_allow_list.is_empty());
    }

    #[test]
    fn test_station_agent_pairing_origin_default_and_roundtrip() {
        // Production default: no CSRF Origin header.
        let cfg = StationAgentConfig::default();
        assert!(cfg.pairing_origin.is_none());

        // Absent from TOML → still None.
        let toml_str = "[network]\n";
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .unwrap_or(toml::Value::Table(Default::default()))
            .try_into()
            .expect("valid NetworkConfig");
        assert!(net.station_agent.pairing_origin.is_none());

        // A configured staging value round-trips through TOML.
        let toml_str = "[network.station_agent]\npairing_origin = \"https://cqdx.io\"\n";
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .expect("network table")
            .try_into()
            .expect("valid NetworkConfig");
        assert_eq!(
            net.station_agent.pairing_origin.as_deref(),
            Some("https://cqdx.io")
        );
    }

    #[test]
    fn test_station_agent_enabled_requires_urls() {
        // enabled with no URLs → error.
        let mut config = NetworkConfig::default();
        config.station_agent.enabled = true;
        let err = config.validate_section().unwrap_err().to_string();
        assert!(err.contains("relay_url"), "got: {err}");

        // relay_url present but pairing_api_url missing → error.
        config.station_agent.relay_url = Some("wss://relay.example/ws".to_string());
        let err = config.validate_section().unwrap_err().to_string();
        assert!(err.contains("pairing_api_url"), "got: {err}");

        // both present → ok.
        config.station_agent.pairing_api_url = Some("https://pair.example/api".to_string());
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_station_agent_rejects_empty_urls() {
        let mut config = NetworkConfig::default();
        // Disabled but partial: empty relay_url string is rejected.
        config.station_agent.relay_url = Some(String::new());
        assert!(config.validate_section().is_err());

        config.station_agent.relay_url = None;
        config.station_agent.key_dir = Some("   ".to_string());
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn test_station_agent_remote_tx_empty_allow_list_is_not_error() {
        // remote_tx_enabled with an empty allow-list is a warn, NOT a hard error.
        let mut config = NetworkConfig::default();
        config.station_agent.remote_tx_enabled = true;
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_station_agent_p34_roundtrip() {
        let toml_str = r#"
[network.station_agent]
enabled = true
remote_tx_enabled = true
relay_url = "wss://relay.example/ws"
pairing_api_url = "https://pair.example/api"
key_dir = "/home/op/.pancetta/agent"
tx_allow_list = ["client-key-1", "client-key-2"]
"#;
        let outer: toml::Value = toml::from_str(toml_str).expect("valid toml");
        let net: NetworkConfig = outer
            .get("network")
            .cloned()
            .unwrap()
            .try_into()
            .expect("valid NetworkConfig");
        assert!(net.station_agent.enabled);
        assert_eq!(
            net.station_agent.relay_url.as_deref(),
            Some("wss://relay.example/ws")
        );
        assert_eq!(
            net.station_agent.pairing_api_url.as_deref(),
            Some("https://pair.example/api")
        );
        assert_eq!(
            net.station_agent.key_dir.as_deref(),
            Some("/home/op/.pancetta/agent")
        );
        assert_eq!(
            net.station_agent.tx_allow_list,
            vec!["client-key-1".to_string(), "client-key-2".to_string()]
        );
        assert!(net.validate_section().is_ok());

        // Round-trips through serialize/deserialize.
        let ser = toml::to_string(&net).expect("serialize");
        let reparsed: NetworkConfig = toml::from_str(&ser).expect("reparse");
        assert_eq!(reparsed.station_agent.tx_allow_list.len(), 2);
        assert_eq!(
            reparsed.station_agent.relay_url.as_deref(),
            Some("wss://relay.example/ws")
        );
    }

    #[test]
    fn clublog_api_key_never_materializes_from_deserialization() {
        // Config::default() must NEVER carry the compiled key -- it would
        // leak into pancetta-config/defaults.toml via defaults_drift's
        // render_defaults_toml().
        assert_eq!(ClubLogConfig::default().api_key, "");

        // A TOML fragment that omits api_key must deserialize to an empty
        // field, NOT the compiled default -- an earlier version of this fix
        // applied the compiled key here, which meant load-then-resave (every
        // setup-wizard path) permanently froze in whatever key the binary
        // that last ran setup happened to have compiled in, defeating
        // "omit to follow the current binary" and key rotation (Codex
        // review, PR #325). The compiled key is resolved ONLY at point of
        // use: validate() below, and the coordinator's ClubLogClient
        // construction (pancetta/src/coordinator/qso.rs) -- never here.
        let cfg: ClubLogConfig =
            toml::from_str("enabled = true\nemail = \"a@b.com\"\npassword = \"x\"\n").unwrap();
        assert_eq!(cfg.api_key, "");

        // Round-tripping (deserialize, then reserialize, as every save does)
        // must never introduce a value that wasn't there originally.
        let reserialized = toml::to_string(&cfg).unwrap();
        let reparsed: ClubLogConfig = toml::from_str(&reserialized).unwrap();
        assert_eq!(reparsed.api_key, "");
    }

    #[test]
    fn clublog_validate_resolves_empty_api_key_against_compiled_default() {
        // An empty api_key is valid iff a compiled fallback key exists —
        // exercised in whichever mode this binary was actually built in
        // (`CLUBLOG_API_KEY=... cargo test` for the official release build
        // mode, unset for a normal source build), rather than assuming one
        // mode and failing the other (Codex review, PR #325).
        let mut net = NetworkConfig::default();
        net.clublog.enabled = true;
        net.clublog.email = "a@b.com".to_string();
        net.clublog.password = "x".to_string();
        net.clublog.api_key = String::new();

        if default_clublog_api_key().is_empty() {
            assert!(
                net.validate_section().is_err(),
                "empty api_key with no compiled fallback must fail validation"
            );
        } else {
            assert!(
                net.validate_section().is_ok(),
                "empty api_key must validate OK when a compiled fallback key exists"
            );
        }
    }
}

#[cfg(test)]
#[path = "network/tests/wsjtx_decode_ingest_tests.rs"]
mod wsjtx_decode_ingest_tests;

#[cfg(test)]
#[path = "network/tests/heard_by_config_tests.rs"]
mod heard_by_config_tests;

#[cfg(test)]
#[path = "network/tests/lotw_activity_config_tests.rs"]
mod lotw_activity_config_tests;

#[cfg(test)]
#[path = "network/tests/debug_redaction_tests.rs"]
mod debug_redaction_tests;

#[cfg(test)]
#[path = "network/tests/wavelog_config_tests.rs"]
mod wavelog_config_tests;

#[cfg(test)]
#[path = "network/tests/remote_gateway_exposure_tests.rs"]
mod remote_gateway_exposure_tests;
