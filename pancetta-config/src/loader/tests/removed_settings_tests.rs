use super::{Config, ConfigLoader, REMOVED_SETTINGS};

const OLD_DEFAULTS: &str = include_str!("fixtures/pre_pan410_defaults.toml");
const PRE_PAN524_DEFAULTS: &str = include_str!("fixtures/pre_pan524_defaults.toml");

/// The PAN-524 removals, written out independently of `REMOVED_SETTINGS`.
const PAN524_REMOVED: [&str; 24] = [
    "audio.noise_reduction.spectral_subtraction.overlap",
    "audio.noise_reduction.strength",
    "audio.processing.lowpass_cutoff",
    "audio.recording.format",
    "audio.recording.sample_rate",
    "network.dx_cluster.filtering.dxcc_filters",
    "rig.interface.termination",
    "rig.power_control.protection.max_power_watts",
    "rig.power_control.ramping.curve",
    "ui.animations.easing.fade",
    "ui.colors.primary.contrast",
    "ui.colors.primary.dark",
    "ui.colors.primary.light",
    "ui.colors.secondary.contrast",
    "ui.colors.secondary.dark",
    "ui.colors.secondary.light",
    "ui.colors.status.disconnected",
    "ui.colors.text.link",
    "ui.colors.text.placeholder",
    "ui.panels.docking.sensitivity",
    "ui.spectrum.averaging",
    "ui.spectrum.waterfall.contrast",
    "ui.typography.font_weights.heavy",
    "ui.typography.font_weights.light",
];

fn table_at<'a>(root: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    let mut parts = path.split('.');
    let mut value = root.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

fn old_defaults_warning() -> String {
    let raw: toml::Table = OLD_DEFAULTS.parse().unwrap();
    let mut entries: Vec<String> = REMOVED_SETTINGS
        .iter()
        .map(|path| {
            let value =
                table_at(&raw, path).unwrap_or_else(|| panic!("missing fixture path: {path}"));
            if value.is_table() {
                format!("[{path}]")
            } else {
                (*path).to_string()
            }
        })
        .collect();
    entries.sort();
    assert_eq!(entries.len(), 153);
    format!(
        "153 settings in your config no longer exist and have no effect. Remove them: {}",
        entries.join(", ")
    )
}

#[test]
fn pre_pan410_generated_config_loads_with_one_warning() {
    let loader = ConfigLoader::new().unwrap();
    let config = loader.parse_toml(OLD_DEFAULTS).unwrap();
    config.validate().unwrap();
    assert_eq!(loader.load_warnings(), vec![old_defaults_warning()]);
}

#[test]
fn pre_pan410_generated_config_as_json_loads_with_one_warning() {
    let raw: toml::Table = OLD_DEFAULTS.parse().unwrap();
    let loader = ConfigLoader::new().unwrap();
    let config = loader
        .parse_json(&serde_json::to_string(&raw).unwrap())
        .unwrap();
    config.validate().unwrap();
    assert_eq!(loader.load_warnings(), vec![old_defaults_warning()]);
}

#[test]
fn one_removed_setting_uses_the_singular_sentence() {
    let loader = ConfigLoader::new().unwrap();
    loader
        .parse_toml("[audio]\nbit_depth = \"float32\"\n")
        .unwrap();
    assert_eq!(
        loader.load_warnings(),
        vec![
        "1 setting in your config no longer exists and has no effect. Remove it: audio.bit_depth"
    ]
    );
}

#[test]
fn current_generated_config_has_no_load_warnings() {
    let loader = ConfigLoader::new().unwrap();
    loader.parse_toml(&Config::defaults_toml()).unwrap();
    assert!(loader.load_warnings().is_empty());
}

#[test]
fn removed_settings_are_not_in_the_schema() {
    let current: toml::Table = Config::defaults_toml().parse().unwrap();
    let unique: std::collections::BTreeSet<_> = REMOVED_SETTINGS.iter().collect();
    assert_eq!(unique.len(), REMOVED_SETTINGS.len());
    for path in REMOVED_SETTINGS {
        assert!(
            table_at(&current, path).is_none(),
            "still in schema: {path}"
        );
    }
}

#[test]
fn pan524_candidates_leave_schema_and_join_removed_settings() {
    let snapshot: toml::Table = PRE_PAN524_DEFAULTS.parse().unwrap();
    let current: toml::Table = Config::defaults_toml().parse().unwrap();
    let mut sorted = PAN524_REMOVED;
    sorted.sort();
    assert_eq!(sorted, PAN524_REMOVED, "keep the PAN-524 list sorted");
    for path in PAN524_REMOVED {
        assert!(
            table_at(&snapshot, path).is_some_and(|value| !value.is_table()),
            "not a leaf in the pre-PAN-524 snapshot: {path}"
        );
        assert_eq!(
            REMOVED_SETTINGS.iter().filter(|p| **p == path).count(),
            1,
            "listed once in REMOVED_SETTINGS: {path}"
        );
        assert!(
            table_at(&current, path).is_none(),
            "still in schema: {path}"
        );
    }
}

/// PAN-624: deleting `pancetta-dsp`'s dead `FilterConfig` left this key
/// with no runtime reference; it never had an effect.
const PAN624_REMOVED: [&str; 1] = ["audio.processing.bandwidth.filter_type"];

#[test]
fn pan624_removal_leaves_schema_and_joins_removed_settings() {
    let snapshot: toml::Table = PRE_PAN524_DEFAULTS.parse().unwrap();
    let current: toml::Table = Config::defaults_toml().parse().unwrap();
    for path in PAN624_REMOVED {
        assert!(
            table_at(&snapshot, path).is_some_and(|value| !value.is_table()),
            "not a leaf in the pre-PAN-524 snapshot: {path}"
        );
        assert_eq!(
            REMOVED_SETTINGS.iter().filter(|p| **p == path).count(),
            1,
            "listed once in REMOVED_SETTINGS: {path}"
        );
        assert!(
            table_at(&current, path).is_none(),
            "still in schema: {path}"
        );
    }
}

#[test]
fn removed_filter_type_loads_with_the_singular_warning() {
    let loader = ConfigLoader::new().unwrap();
    loader
        .parse_toml("[audio.processing.bandwidth]\nfilter_type = \"butterworth\"\n")
        .unwrap();
    assert_eq!(
        loader.load_warnings(),
        vec!["1 setting in your config no longer exists and has no effect. Remove it: audio.processing.bandwidth.filter_type"]
    );
}

fn pre_pan524_warning() -> String {
    let mut entries: Vec<&str> = PAN524_REMOVED
        .iter()
        .chain(&PAN624_REMOVED)
        .copied()
        .collect();
    entries.sort();
    format!(
        "{} settings in your config no longer exist and have no effect. Remove them: {}",
        entries.len(),
        entries.join(", ")
    )
}

fn load_pre_pan524(file_name: &str, contents: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file_name);
    std::fs::write(&path, contents).unwrap();
    let (config, report) = Config::load_from_file_with_report(&path).unwrap();
    config.validate().unwrap();
    assert_eq!(report.warnings, vec![pre_pan524_warning()]);
}

#[test]
fn pre_pan524_generated_config_loads_with_one_warning() {
    load_pre_pan524("pre_pan524.toml", PRE_PAN524_DEFAULTS);
}

#[test]
fn pre_pan524_generated_config_as_json_loads_with_one_warning() {
    let raw: toml::Table = PRE_PAN524_DEFAULTS.parse().unwrap();
    load_pre_pan524("pre_pan524.json", &serde_json::to_string(&raw).unwrap());
}
