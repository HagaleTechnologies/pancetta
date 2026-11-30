use super::{Config, ConfigLoader, REMOVED_SETTINGS};

const OLD_DEFAULTS: &str = include_str!("fixtures/pre_pan410_defaults.toml");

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
    assert_eq!(entries.len(), 128);
    format!(
        "128 settings in your config no longer exist and have no effect. Remove them: {}",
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
