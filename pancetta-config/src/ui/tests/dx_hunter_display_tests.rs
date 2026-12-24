// PAN-590. `[ui.dx_hunter] show_network_spots`: off by default, parsed from
// TOML, and replaced wholesale by a higher layer like `[ui.waterfall]`.
use super::*;
use crate::{Config, ConfigSection};

fn load(toml: &str) -> (Config, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pancetta.toml");
    std::fs::write(&path, toml).unwrap();
    Config::load_from_file_with_warnings(&path).unwrap_or_else(|e| panic!("load failed: {e}"))
}

#[test]
fn show_network_spots_defaults_off() {
    assert!(!DxHunterDisplayConfig::default().show_network_spots);
    assert!(!UiConfig::default().dx_hunter.show_network_spots);
    assert!(!Config::default().ui.dx_hunter.show_network_spots);
}

#[test]
fn show_network_spots_parses_from_toml() {
    let (config, warnings) = load("[ui.dx_hunter]\nshow_network_spots = true\n");
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert!(config.ui.dx_hunter.show_network_spots);

    let (config, warnings) = load("[ui]\ntheme = \"default\"\n");
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert!(
        !config.ui.dx_hunter.show_network_spots,
        "a file without [ui.dx_hunter] keeps network-only rows hidden"
    );
}

#[test]
fn merge_takes_the_higher_layers_dx_hunter() {
    let mut base = UiConfig::default();
    base.dx_hunter.show_network_spots = true;
    let higher = UiConfig::default();
    base.merge_with(higher);
    assert!(
        !base.dx_hunter.show_network_spots,
        "replace semantics: the higher layer's value wins"
    );

    let mut base = UiConfig::default();
    let mut higher = UiConfig::default();
    higher.dx_hunter.show_network_spots = true;
    base.merge_with(higher);
    assert!(base.dx_hunter.show_network_spots);
}
