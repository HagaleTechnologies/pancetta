//! Opt-in decode alerts. Tier names follow the shared DX scorer vocabulary.
use crate::{ConfigError, ConfigResult, ConfigSection};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DxTier {
    #[default]
    Atno,
    PerBandDxccNew,
    SpecialStation,
    PerBandGridNew,
    Standard,
    Suspect,
}

impl std::fmt::Display for DxTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Atno => "atno",
            Self::PerBandDxccNew => "per_band_dxcc_new",
            Self::SpecialStation => "special_station",
            Self::PerBandGridNew => "per_band_grid_new",
            Self::Standard => "standard",
            Self::Suspect => "suspect",
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BellAlertConfig {
    pub enabled: bool,
    pub min_tier: DxTier,
    /// PAN-563: also ring when a decode is addressed to `[station].callsign`.
    pub on_called: bool,
    /// PAN-563: also ring once when a contact is logged.
    pub on_logged: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NtfyAlertConfig {
    pub enabled: bool,
    pub min_tier: DxTier,
    pub server: String,
    pub topic: String,
    /// PAN-563: also notify when a decode is addressed to `[station].callsign`.
    pub on_called: bool,
    /// PAN-563: also notify once when a contact is logged.
    pub on_logged: bool,
    /// PAN-564: also send station health alerts (lost and recovered) here.
    pub on_health: bool,
}
impl Default for NtfyAlertConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_tier: DxTier::Atno,
            server: "https://ntfy.sh".into(),
            topic: String::new(),
            on_called: false,
            on_logged: false,
            on_health: false,
        }
    }
}

// PAN-568: the topic is secret, and the server value is secret when it
// carries a user name or password, so `Debug` hides both exactly when
// `Config::secret_values()`/`redacted()` treat them as secrets. The impl
// destructures exhaustively, so a field added later fails to compile until
// its Debug line is written (the PAN-363 rule).
impl std::fmt::Debug for NtfyAlertConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            enabled,
            min_tier,
            server,
            topic: _,
            on_called,
            on_logged,
            on_health,
        } = self;
        let server_display = if crate::secrets::ntfy_server_is_credentialed(server) {
            crate::secrets::REDACTED.to_string()
        } else {
            server.clone()
        };
        f.debug_struct("NtfyAlertConfig")
            .field("enabled", enabled)
            .field("min_tier", min_tier)
            .field("server", &server_display)
            .field("topic", &crate::secrets::REDACTED)
            .field("on_called", on_called)
            .field("on_logged", on_logged)
            .field("on_health", on_health)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebhookAlertConfig {
    pub enabled: bool,
    pub min_tier: DxTier,
    pub url: String,
    /// PAN-361: accept a plain `http://` URL, a loopback, private, link-local,
    /// CGNAT, unspecified or broadcast address, or a special-use local name
    /// (`localhost`, `.local`, `.home.arpa`, `.internal`, single-label) as the
    /// webhook target. Off by default, so a webhook cannot be pointed at the
    /// station's own network or a cloud metadata endpoint by accident.
    pub allow_private_targets: bool,
    /// PAN-361: webhook POSTs allowed in any rolling 60 s, summaries included
    /// (1 to 600). Alerts over the cap are held and sent as one summary.
    pub max_per_minute: u32,
    /// PAN-563: also post a `called_me_alert` when a decode is addressed to
    /// `[station].callsign`.
    pub on_called: bool,
    /// PAN-563: also post one `qso_logged_alert` per logged contact.
    pub on_logged: bool,
    /// PAN-564: also POST station health alerts (lost and recovered) here.
    pub on_health: bool,
}
impl Default for WebhookAlertConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_tier: DxTier::Atno,
            url: String::new(),
            allow_private_targets: false,
            max_per_minute: 10,
            on_called: false,
            on_logged: false,
            on_health: false,
        }
    }
}

// PAN-568: the webhook URL is secret, so `Debug` hides it exactly when
// `Config::secret_values()`/`redacted()` treat it as a secret. The impl
// destructures exhaustively (the PAN-363 rule).
impl std::fmt::Debug for WebhookAlertConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            enabled,
            min_tier,
            url: _,
            allow_private_targets,
            max_per_minute,
            on_called,
            on_logged,
            on_health,
        } = self;
        f.debug_struct("WebhookAlertConfig")
            .field("enabled", enabled)
            .field("min_tier", min_tier)
            .field("url", &crate::secrets::REDACTED)
            .field("allow_private_targets", allow_private_targets)
            .field("max_per_minute", max_per_minute)
            .field("on_called", on_called)
            .field("on_logged", on_logged)
            .field("on_health", on_health)
            .finish()
    }
}

const TARGET_LOOPBACK: &str = "names a loopback host";
const TARGET_LINK_LOCAL: &str = "names a link-local host";
const TARGET_PRIVATE: &str = "names a private-network host";
const TARGET_UNSPECIFIED: &str = "names an unspecified or broadcast address";
const TARGET_PLAINTEXT: &str = "is not an https URL";
const TARGET_INVALID: &str = "is not a valid http or https URL";

impl WebhookAlertConfig {
    /// PAN-361: why `url` is not an https URL on a public host, or `None`
    /// when it is. See [`restricted_url`], which this delegates to.
    ///
    /// It does not read `allow_private_targets`; the validator and the alert
    /// dispatcher each apply the opt-in themselves.
    pub fn restricted_target(&self) -> Option<&'static str> {
        restricted_url(&self.url)
    }
}

/// PAN-361 / PAN-570: why `url` is not an https URL on a public host, or
/// `None` when it is. The one host classifier for every operator-written
/// target (alert webhooks, the Wavelog upload address). The host is judged
/// before the scheme, so `http://169.254.169.254/` reports link-local rather
/// than plaintext. A URL that does not parse, is not http(s) or has no host
/// returns `is not a valid http or https URL`, so callers fail closed.
///
/// This judges the parsed URL only and never resolves a name. The guarded
/// clients apply [`restricted_ip`] to every address a name resolves to, so a
/// public name that resolves to a private address is refused at connect time
/// instead.
pub fn restricted_url(url: &str) -> Option<&'static str> {
    let Ok(url) = url::Url::parse(url) else {
        return Some(TARGET_INVALID);
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Some(TARGET_INVALID);
    }
    let host_class = match url.host() {
        None => return Some(TARGET_INVALID),
        Some(url::Host::Domain(name)) => domain_class(name),
        Some(url::Host::Ipv4(ip)) => ipv4_class(ip),
        Some(url::Host::Ipv6(ip)) => ipv6_class(ip),
    };
    host_class.or_else(|| (url.scheme() != "https").then_some(TARGET_PLAINTEXT))
}

/// PAN-361: why a resolved webhook address is not a public unicast address,
/// or `None` when it is. The rules are the ones [`restricted_url`]
/// applies to an address written in the URL, so IPv4 carried inside IPv6
/// (mapped, compatible, NAT64, 6to4) is judged by its IPv4 address.
pub fn restricted_ip(ip: std::net::IpAddr) -> Option<&'static str> {
    match ip {
        std::net::IpAddr::V4(v4) => ipv4_class(v4),
        std::net::IpAddr::V6(v6) => ipv6_class(v6),
    }
}

/// Special-use names that only ever resolve inside the operator's own
/// network: `localhost` (RFC 6761), `.local` (RFC 6762), `.home.arpa`
/// (RFC 8375), `.internal` (ICANN private use) and single-label names.
fn domain_class(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    let under = |suffix: &str| name == suffix || name.ends_with(&format!(".{suffix}"));
    if under("localhost") {
        Some(TARGET_LOOPBACK)
    } else if under("local") || under("home.arpa") || under("internal") || !name.contains('.') {
        Some(TARGET_PRIVATE)
    } else {
        None
    }
}

fn ipv4_class(ip: std::net::Ipv4Addr) -> Option<&'static str> {
    let [a, b, _, _] = ip.octets();
    if ip.is_loopback() {
        Some(TARGET_LOOPBACK)
    } else if ip.is_link_local() {
        Some(TARGET_LINK_LOCAL)
    } else if a == 0 || a >= 224 {
        // 0.0.0.0/8, multicast 224.0.0.0/4, reserved 240.0.0.0/4 and the
        // limited broadcast address: none is a unicast webhook host.
        Some(TARGET_UNSPECIFIED)
    } else if ip.is_private() || (a == 100 && (b & 0xc0) == 64) {
        // RFC 1918 and RFC 6598 carrier-grade NAT (100.64.0.0/10).
        Some(TARGET_PRIVATE)
    } else {
        None
    }
}

fn ipv6_class(ip: std::net::Ipv6Addr) -> Option<&'static str> {
    let segments = ip.segments();
    let first = segments[0];
    let embedded =
        |high: u16, low: u16| std::net::Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
    if ip.is_loopback() {
        Some(TARGET_LOOPBACK)
    } else if ip.is_unspecified() || ip.is_multicast() {
        Some(TARGET_UNSPECIFIED)
    } else if let Some(v4) = ip.to_ipv4() {
        // `::ffff:a.b.c.d` (mapped) and `::a.b.c.d` (compatible) carry an
        // IPv4 target; `to_canonical()` would miss the compatible form.
        ipv4_class(v4)
    } else if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052): a translator
        // forwards to the IPv4 address in the low 32 bits.
        ipv4_class(embedded(segments[6], segments[7]))
    } else if segments[..3] == [0x64, 0xff9b, 0x1] {
        // Local-use NAT64 prefix 64:ff9b:1::/48 (RFC 8215).
        Some(TARGET_PRIVATE)
    } else if first == 0x2002 {
        // 6to4 2002::/16 (RFC 3056) carries its IPv4 relay target in bits 16-47.
        ipv4_class(embedded(segments[1], segments[2]))
    } else if (first & 0xffc0) == 0xfe80 {
        Some(TARGET_LINK_LOCAL)
    } else if (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfec0 {
        // Unique-local fc00::/7 and deprecated site-local fec0::/10.
        Some(TARGET_PRIVATE)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub dedupe_secs: u64,
    pub bell: BellAlertConfig,
    pub ntfy: NtfyAlertConfig,
    pub webhook: WebhookAlertConfig,
}
impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            dedupe_secs: 300,
            bell: BellAlertConfig::default(),
            ntfy: NtfyAlertConfig::default(),
            webhook: WebhookAlertConfig::default(),
        }
    }
}
impl ConfigSection for AlertsConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        if self.dedupe_secs == 0 {
            return Err(ConfigError::InvalidValue {
                field: "alerts.dedupe_secs".into(),
                value: "0".into(),
            });
        }
        if !(1..=600).contains(&self.webhook.max_per_minute) {
            return Err(ConfigError::Validation(format!(
                "alerts.webhook.max_per_minute must be between 1 and 600, got {}",
                self.webhook.max_per_minute
            )));
        }
        if self.ntfy.enabled && self.ntfy.topic.trim().is_empty() {
            return Err(ConfigError::MissingRequired("alerts.ntfy.topic".into()));
        }
        for (enabled, value, field) in [
            (
                self.webhook.enabled,
                &self.webhook.url,
                "alerts.webhook.url",
            ),
            (self.ntfy.enabled, &self.ntfy.server, "alerts.ntfy.server"),
        ] {
            if enabled
                && !url::Url::parse(value).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                })
            {
                // PAN-361: never echo the URL; webhook and ntfy URLs can
                // carry credentials.
                return Err(ConfigError::Validation(format!(
                    "{field} must be an http or https URL with a host"
                )));
            }
        }
        if self.webhook.enabled && !self.webhook.allow_private_targets {
            if let Some(reason) = self.webhook.restricted_target() {
                return Err(ConfigError::Validation(format!(
                    "alerts.webhook.url {reason}; use an https URL on a public host, or set alerts.webhook.allow_private_targets = true to accept it"
                )));
            }
        }
        Ok(())
    }
    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

#[cfg(test)]
#[path = "alerts/tests/webhook_target_tests.rs"]
mod webhook_target_tests;
