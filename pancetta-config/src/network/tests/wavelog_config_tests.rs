//! PAN-570: the `[network.wavelog]` section. Defaults, the PAN-361
//! private-target rule (ticket scenario 5), and every other refusal of an
//! enabled section; no refusal ever carries the URL or the token.

use super::*;
use crate::Config;

const TOKEN: &str = "wl2_0123456789abcdef";

fn wavelog_config(body: &str) -> Config {
    toml::from_str(&format!(
        "[station]\ncallsign = \"W1AW\"\ngrid_square = \"FN31\"\n\n[network.wavelog]\n{body}"
    ))
    .expect("wavelog config parses")
}

fn enabled_section(url: &str, extra: &str) -> Config {
    wavelog_config(&format!(
        "enabled = true\nurl = \"{url}\"\ntoken = \"{TOKEN}\"\nstation_profile_id = 1\n{extra}"
    ))
}

fn validation_error(config: &Config) -> String {
    config
        .validate()
        .expect_err("config should fail validation")
        .to_string()
}

fn assert_no_secret(error: &str, url: &str) {
    assert!(!error.contains(TOKEN), "token leaked: {error}");
    assert!(!error.contains(url), "url leaked: {error}");
}

#[test]
fn pan570_private_http_url_needs_the_opt_in() {
    let url = "http://192.168.1.20";
    let refused = enabled_section(url, "");
    let error = validation_error(&refused);
    assert!(error.contains("network.wavelog.url"), "{error}");
    assert!(error.contains("names a private-network host"), "{error}");
    assert!(
        error.contains("network.wavelog.allow_private_targets"),
        "{error}"
    );
    assert_eq!(
        error,
        "Validation error: network.wavelog.url names a private-network host; use an https URL on a public host, or set network.wavelog.allow_private_targets = true to accept it"
    );
    assert_no_secret(&error, url);
    assert_no_secret(&error, "192.168.1.20");

    let opted_in = enabled_section(url, "allow_private_targets = true\n");
    opted_in.validate().expect("the opt-in accepts it");

    let disabled = wavelog_config(&format!(
        "enabled = false\nurl = \"{url}\"\ntoken = \"{TOKEN}\"\nstation_profile_id = 1\n"
    ));
    disabled
        .validate()
        .expect("a disabled section is not checked");
}

#[test]
fn pan570_defaults_and_refusals() {
    // Defaults.
    let defaults = WavelogConfig::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.url, "");
    assert_eq!(defaults.token, "");
    assert_eq!(defaults.station_profile_id, 0);
    assert!(!defaults.allow_private_targets);
    assert_eq!(NetworkConfig::default().wavelog, defaults);
    assert_eq!(defaults.validation_error(), None);

    // A disabled section with junk values passes.
    let junk = wavelog_config(
        "enabled = false\nurl = \"ftp://user:pw@x/index.php?q#f\"\ntoken = \"\"\nstation_profile_id = 0\n",
    );
    junk.validate().expect("disabled section with junk values");

    // A public https URL with a sub-path passes.
    enabled_section("https://example.org/wavelog", "")
        .validate()
        .expect("public https sub-path");
    enabled_section("https://log.example.org/", "")
        .validate()
        .expect("public https with trailing slash");

    // URL shape refusals (checked before the private-target rule).
    let shape = "Validation error: network.wavelog.url must be the http or https address of your Wavelog server, without a user name, query, fragment or /index.php path";
    for url in [
        "https://op:secret@log.example.org",
        "https://op@log.example.org",
        "https://log.example.org/?key=1",
        "https://log.example.org/#top",
        "https://log.example.org/index.php",
        "https://log.example.org/wavelog/index.php/api/v2/qso",
        "https://log.example.org/api/v2",
        "ftp://log.example.org",
        "not a url",
        "",
    ] {
        let error = validation_error(&enabled_section(url, "allow_private_targets = true\n"));
        assert_eq!(error, shape, "{url}");
        if !url.is_empty() {
            assert_no_secret(&error, url);
        }
    }

    // Plain http on a public host needs the opt-in too.
    let error = validation_error(&enabled_section("http://log.example.org", ""));
    assert_eq!(
        error,
        "Validation error: network.wavelog.url is not an https URL; use an https URL on a public host, or set network.wavelog.allow_private_targets = true to accept it"
    );
    for (url, reason) in [
        ("https://localhost", "names a loopback host"),
        ("https://127.0.0.1", "names a loopback host"),
        ("https://wavelog.local", "names a private-network host"),
        ("https://wavelog", "names a private-network host"),
        ("https://169.254.1.1", "names a link-local host"),
    ] {
        let error = validation_error(&enabled_section(url, ""));
        assert!(error.contains(reason), "{url}: {error}");
        assert!(
            error.contains("network.wavelog.allow_private_targets"),
            "{error}"
        );
    }

    // Token and station profile.
    let no_token = wavelog_config(
        "enabled = true\nurl = \"https://log.example.org\"\ntoken = \"  \"\nstation_profile_id = 1\n",
    );
    assert_eq!(
        validation_error(&no_token),
        "Validation error: network.wavelog.token is empty; create a Wavelog API v2 token with the qso:write scope"
    );
    let no_profile = wavelog_config(&format!(
        "enabled = true\nurl = \"https://log.example.org\"\ntoken = \"{TOKEN}\"\n"
    ));
    let error = validation_error(&no_profile);
    assert_eq!(
        error,
        "Validation error: network.wavelog.station_profile_id must be the id of a Wavelog station location (1 or more)"
    );
    assert_no_secret(&error, "https://log.example.org");

    // A token without the wl2_ prefix is not refused at load.
    let other_format = wavelog_config(
        "enabled = true\nurl = \"https://log.example.org\"\ntoken = \"future-format\"\nstation_profile_id = 3\n",
    );
    other_format
        .validate()
        .expect("token format is not checked");

    // merge_with carries the section by replacement.
    let mut base = NetworkConfig::default();
    let mut other = NetworkConfig::default();
    other.wavelog = enabled_section("https://log.example.org", "")
        .network
        .wavelog;
    base.merge_with(other.clone());
    assert_eq!(base.wavelog, other.wavelog);
}
