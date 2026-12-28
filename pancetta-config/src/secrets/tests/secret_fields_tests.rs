//! The one secret-field list (PAN-568): `secret_values()` lists every
//! sentinel, `redacted()` serializes none of them, and `Debug` prints none
//! of them — including the webhook URL, the ntfy topic and credentialed
//! ntfy server the PAN-363 impls did not cover yet.

use crate::network::{CustomAuthConfig, CustomServiceConfig};
use crate::Config;
use serde_json::json;
use std::collections::HashMap;

/// A distinct sentinel in every secret slot, so a missing field shows up as
/// a leaked value rather than an equal `<redacted>`.
fn config_with_every_secret() -> Config {
    let mut config = Config::default();
    config.network.clublog.password = "clublog-pass".into();
    config.network.clublog.api_key = "clublog-key".into();
    config.network.qrz_logbook.api_key = "qrzlb-key".into();
    config.network.lotw.password = "lotw-pass".into();
    // The eQSL password carries the JSON-escape stress characters: a `"` and
    // a `\` serialize differently in TOML, JSON and Debug.
    config.network.eqsl.password = "eqsl\"pass\\word".into();
    config.network.wavelog.token = "wl2-token".into();
    config.network.qrz_xml.password = "qrzxml-pass".into();
    config.network.remote_gateway.auth_token = Some("gw-token".into());
    config.network.cqdx.token = Some("cqdx-token".into());
    config.network.custom_services.insert(
        "svc".into(),
        CustomServiceConfig {
            name: "svc".into(),
            url: "https://svc.example".into(),
            service_type: "rest".into(),
            auth: Some(CustomAuthConfig {
                auth_type: "bearer".into(),
                parameters: HashMap::from([("ap".into(), "auth-param".into())]),
                credentials: HashMap::from([("cred".into(), "cred-value".into())]),
            }),
            headers: HashMap::from([("h".into(), "hdr-value".into())]),
            parameters: HashMap::from([("p".into(), json!({"leaf": "prm-value"}))]),
            enabled: true,
        },
    );
    config.alerts.webhook.url = "https://hook.example/web".into();
    config.alerts.ntfy.topic = "ntfy-topic".into();
    config.alerts.ntfy.server = "https://user:ntfy-pass@ntfy.example/sse".into();
    config
}

fn every_sentinel() -> Vec<&'static str> {
    vec![
        "clublog-pass",
        "clublog-key",
        "qrzlb-key",
        "lotw-pass",
        "eqsl\"pass\\word",
        "wl2-token",
        "qrzxml-pass",
        "gw-token",
        "cqdx-token",
        "hdr-value",
        "prm-value",
        "auth-param",
        "cred-value",
        "https://hook.example/web",
        "ntfy-topic",
        "https://user:ntfy-pass@ntfy.example/sse",
    ]
}

#[test]
fn every_secret_field_is_listed_redacted_and_hidden_from_debug() {
    let config = config_with_every_secret();
    let values = config.secret_values();
    for sentinel in every_sentinel() {
        assert!(
            values.iter().any(|value| value == sentinel),
            "secret_values() missed {sentinel:?}"
        );
    }

    let redacted = config.redacted();
    let toml_text = toml::to_string(&redacted).expect("redacted config serializes");
    for sentinel in every_sentinel() {
        assert!(
            !toml_text.contains(sentinel),
            "redacted TOML carries {sentinel:?}"
        );
    }
    assert!(toml_text.contains("<redacted>"));
    // The ClubLog password specifically reads as redacted under its table.
    assert!(toml_text.contains("password = \"<redacted>\""));

    // `Debug` (both the single-line and pretty forms) hides every sentinel:
    // the PAN-363 impls cover the upload-service credentials, and PAN-568
    // adds the webhook URL, the ntfy topic and the credentialed ntfy server.
    let debug_text = format!("{config:?}");
    let pretty_debug = format!("{config:#?}");
    for sentinel in every_sentinel() {
        assert!(!debug_text.contains(sentinel), "Debug carries {sentinel:?}");
        assert!(
            !pretty_debug.contains(sentinel),
            "pretty Debug carries {sentinel:?}"
        );
    }

    // The redacted config is otherwise the same config.
    assert_eq!(config.station.callsign, redacted.station.callsign);
}

#[test]
fn empty_secrets_stay_empty_and_plain_ntfy_server_stays() {
    let mut config = Config::default();
    config.alerts.ntfy.server = "https://ntfy.sh".into();
    // No secret anywhere: the value set is empty, the redacted copy keeps
    // every unset secret `""` so a reader can tell "not set" from "set",
    // and the plain ntfy server is not a secret and stays visible.
    assert!(config.secret_values().is_empty());
    let redacted = config.redacted();
    assert_eq!(redacted.network.clublog.password, "");
    assert_eq!(redacted.network.eqsl.password, "");
    assert_eq!(redacted.network.wavelog.token, "");
    assert_eq!(redacted.alerts.webhook.url, "");
    assert_eq!(redacted.alerts.ntfy.topic, "");
    assert_eq!(redacted.alerts.ntfy.server, "https://ntfy.sh");
    assert_eq!(redacted.network.cqdx.token, None);
    assert_eq!(redacted.network.remote_gateway.auth_token, None);

    // A credentialed ntfy server, by contrast, is both collected and
    // redacted, in `redacted()` and in `Debug`.
    config.alerts.ntfy.server = "https://user:ntfy-pass@ntfy.example/sse".into();
    config.alerts.ntfy.topic = "topic".into();
    let values = config.secret_values();
    assert!(
        values
            .iter()
            .any(|value| value == "https://user:ntfy-pass@ntfy.example/sse"),
        "credentialed ntfy server missing from secret_values()"
    );
    let redacted = config.redacted();
    assert_eq!(redacted.alerts.ntfy.server, "<redacted>");
    assert!(!format!("{config:?}").contains("ntfy-pass"));
}
