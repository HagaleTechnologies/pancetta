use pancetta_config::{Config, DxTier};

#[test]
fn pan261_config_tiers_defaults_and_validation() {
    for (name, tier) in [
        ("atno", DxTier::Atno),
        ("per_band_dxcc_new", DxTier::PerBandDxccNew),
        ("special_station", DxTier::SpecialStation),
        ("per_band_grid_new", DxTier::PerBandGridNew),
        ("standard", DxTier::Standard),
        ("suspect", DxTier::Suspect),
    ] {
        let cfg: Config =
            toml::from_str(&format!("[autonomous]\npounce_min_tier = '{name}'")).unwrap();
        assert_eq!(cfg.autonomous.pounce_min_tier, Some(tier));
        assert_eq!(tier.to_string(), name);
    }
    assert!(toml::from_str::<Config>("[autonomous]\npounce_min_tier = 'unknown'").is_err());
    let cfg: Config = toml::from_str("").unwrap();
    assert_eq!(cfg.autonomous.pounce_min_tier, None);
    assert_eq!(cfg.watchlist.ttl_secs, 150);
    assert!(cfg.watchlist.pinned.is_empty());
    assert_eq!(cfg.alerts.dedupe_secs, 300);
    assert!(!cfg.alerts.bell.enabled && !cfg.alerts.ntfy.enabled && !cfg.alerts.webhook.enabled);
    assert_eq!(cfg.alerts.ntfy.server, "https://ntfy.sh");
    assert_eq!(cfg.alerts.webhook.min_tier, DxTier::Atno);
    for (text, field) in [
        ("[alerts.ntfy]\nenabled = true", "alerts.ntfy.topic"),
        (
            "[alerts.webhook]\nenabled = true\nurl = 'ftp://host'",
            "alerts.webhook.url",
        ),
        ("[alerts]\ndedupe_secs = 0", "alerts.dedupe_secs"),
        ("[watchlist]\nttl_secs = 0", "watchlist.ttl_secs"),
    ] {
        let cfg: Config = toml::from_str(text).unwrap();
        assert!(cfg.validate().unwrap_err().to_string().contains(field));
    }
}

#[test]
fn pan261_watchlist_persistence_preserves_comments_and_replaces_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let cfg = Config::default();
    cfg.set_watchlist_pinned_in_file(&path, &["VP8PJ".into()])
        .unwrap();
    assert_eq!(
        Config::load_from_file(&path).unwrap().watchlist.pinned,
        ["VP8PJ"]
    );
    std::fs::write(&path, "# station note\n[station]\ncallsign = 'K1ABC' # keep\n[watchlist]\nttl_secs = 42\npinned = ['VP8PJ']\n").unwrap();
    cfg.set_watchlist_pinned_in_file(&path, &["T88AA".into()])
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("# station note") && text.contains("# keep"));
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.station.callsign, "K1ABC");
    assert_eq!(loaded.watchlist.ttl_secs, 42);
    assert_eq!(loaded.watchlist.pinned, ["T88AA"]);
    cfg.set_watchlist_pinned_in_file(&path, &[]).unwrap();
    assert!(Config::load_from_file(&path)
        .unwrap()
        .watchlist
        .pinned
        .is_empty());
}

#[test]
fn pan261_every_config_field_parses_and_merges() {
    let source: Config = toml::from_str(
        r#"
[autonomous]
pounce_min_tier = "special_station"
[watchlist]
ttl_secs = 200
pinned = ["VP8PJ"]
[alerts]
dedupe_secs = 123
[alerts.bell]
enabled = true
min_tier = "standard"
[alerts.ntfy]
enabled = true
min_tier = "per_band_grid_new"
server = "https://example.com"
topic = "dx"
[alerts.webhook]
enabled = true
min_tier = "per_band_dxcc_new"
url = "http://localhost/hook"
allow_private_targets = true
max_per_minute = 30
"#,
    )
    .unwrap();
    source.validate().unwrap();
    let mut merged = Config::default();
    merged.merge_with(source);
    assert_eq!(
        merged.autonomous.pounce_min_tier,
        Some(DxTier::SpecialStation)
    );
    assert_eq!(merged.watchlist.ttl_secs, 200);
    assert_eq!(merged.watchlist.pinned, ["VP8PJ"]);
    assert_eq!(merged.alerts.dedupe_secs, 123);
    assert!(merged.alerts.bell.enabled);
    assert_eq!(merged.alerts.bell.min_tier, DxTier::Standard);
    assert!(merged.alerts.ntfy.enabled);
    assert_eq!(merged.alerts.ntfy.min_tier, DxTier::PerBandGridNew);
    assert_eq!(merged.alerts.ntfy.server, "https://example.com");
    assert_eq!(merged.alerts.ntfy.topic, "dx");
    assert!(merged.alerts.webhook.enabled);
    assert_eq!(merged.alerts.webhook.min_tier, DxTier::PerBandDxccNew);
    assert_eq!(merged.alerts.webhook.url, "http://localhost/hook");
    assert!(merged.alerts.webhook.allow_private_targets);
    assert_eq!(merged.alerts.webhook.max_per_minute, 30);
}

/// PAN-563 (AC10): an `[alerts]` section written before the called-me and
/// logged-contact triggers existed keeps both off on every target.
const PAN563_PRE_CHANGE_ALERTS: &str = r#"
[alerts]
dedupe_secs = 300
[alerts.bell]
enabled = true
min_tier = "atno"
[alerts.ntfy]
enabled = true
server = "https://ntfy.sh"
topic = "dx"
min_tier = "atno"
[alerts.webhook]
enabled = true
url = "https://hooks.example.org/pancetta"
min_tier = "atno"
allow_private_targets = false
max_per_minute = 10
"#;

#[test]
fn pan563_pre_change_alerts_section_keeps_new_triggers_off() {
    let cfg: Config = toml::from_str(PAN563_PRE_CHANGE_ALERTS).unwrap();
    cfg.validate().unwrap();
    let a = &cfg.alerts;
    assert!(a.bell.enabled && a.ntfy.enabled && a.webhook.enabled);
    assert!(!a.bell.on_called && !a.bell.on_logged);
    assert!(!a.ntfy.on_called && !a.ntfy.on_logged);
    assert!(!a.webhook.on_called && !a.webhook.on_logged);
}

/// PAN-563 (AC16): the six trigger keys default off, parse, validate and
/// survive `Config::merge_with`.
#[test]
fn pan563_new_trigger_keys_default_off_parse_and_merge() {
    let empty: Config = toml::from_str("").unwrap();
    let a = &empty.alerts;
    for flag in [
        a.bell.on_called,
        a.bell.on_logged,
        a.ntfy.on_called,
        a.ntfy.on_logged,
        a.webhook.on_called,
        a.webhook.on_logged,
    ] {
        assert!(!flag);
    }
    let source: Config = toml::from_str(
        r#"
[alerts.bell]
enabled = true
on_called = true
on_logged = true
[alerts.ntfy]
enabled = true
topic = "dx"
on_called = true
on_logged = true
[alerts.webhook]
enabled = true
url = "https://hooks.example.org/pancetta"
on_called = true
on_logged = true
"#,
    )
    .unwrap();
    source.validate().unwrap();
    let mut merged = Config::default();
    merged.merge_with(source);
    let a = &merged.alerts;
    for flag in [
        a.bell.on_called,
        a.bell.on_logged,
        a.ntfy.on_called,
        a.ntfy.on_logged,
        a.webhook.on_called,
        a.webhook.on_logged,
    ] {
        assert!(flag);
    }
}

/// PAN-564: an `[alerts]` section written before `on_health` existed keeps
/// health alerts off on both targets and still validates.
#[test]
fn pan564_pre_change_alerts_section_keeps_on_health_off() {
    let cfg: Config = toml::from_str(
        r#"
[alerts]
dedupe_secs = 300
[alerts.bell]
enabled = true
min_tier = "atno"
[alerts.ntfy]
enabled = true
server = "https://ntfy.sh"
topic = "dx"
min_tier = "atno"
[alerts.webhook]
enabled = true
url = "https://hooks.example.org/pancetta"
min_tier = "atno"
allow_private_targets = false
max_per_minute = 10
"#,
    )
    .unwrap();
    assert!(!cfg.alerts.ntfy.on_health && !cfg.alerts.webhook.on_health);
    assert!(cfg.validate().is_ok());
}

/// PAN-564: `on_health` defaults off, loads from a file with no unknown-key
/// warning, validates and survives `merge_with`.
#[test]
fn pan564_on_health_defaults_off_parses_and_merges() {
    let cfg: Config = toml::from_str("").unwrap();
    assert!(!cfg.alerts.ntfy.on_health && !cfg.alerts.webhook.on_health);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(
        &path,
        r#"
[alerts.ntfy]
enabled = true
topic = "x"
on_health = true
[alerts.webhook]
enabled = true
url = "https://hooks.example.org/p"
on_health = true
"#,
    )
    .unwrap();
    let (loaded, warnings) = Config::load_from_file_with_warnings(&path).unwrap();
    assert!(
        warnings.iter().all(|w| !w.contains("on_health")),
        "{warnings:?}"
    );
    assert!(loaded.alerts.ntfy.on_health && loaded.alerts.webhook.on_health);
    loaded.validate().unwrap();
    let mut merged = Config::default();
    merged.merge_with(loaded);
    assert!(merged.alerts.ntfy.on_health && merged.alerts.webhook.on_health);
}
