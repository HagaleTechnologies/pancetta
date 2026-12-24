//! PAN-570: the `[network.wavelog]` example in docs/CONFIG.md parses with
//! no load warnings and validates.

use super::ConfigLoader;

#[test]
fn docs_wavelog_example_parses_without_warnings() {
    // PAN-570: the [network.wavelog] example is read from CONFIG.md
    // itself, so the doc and the parser cannot drift.
    const CONFIG_MD: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/CONFIG.md"));
    let start_marker = "```toml\n[network.wavelog]\nenabled               = true";
    let start = CONFIG_MD
        .find(start_marker)
        .expect("CONFIG.md has the [network.wavelog] example block")
        + "```toml\n".len();
    let len = CONFIG_MD[start..]
        .find("```")
        .expect("the example block is closed");
    let block = &CONFIG_MD[start..start + len];

    let loader = ConfigLoader::new().unwrap();
    let toml_content = format!("[station]\ncallsign = \"W1AW\"\ngrid_square = \"FN31\"\n\n{block}");
    let parsed = loader.parse_toml(&toml_content).unwrap();
    assert!(
        loader.load_warnings().is_empty(),
        "wavelog section name/fields must be recognized, not warned-about: {:?}",
        loader.load_warnings()
    );
    let wavelog = &parsed.network.wavelog;
    assert!(wavelog.enabled);
    assert_eq!(wavelog.station_profile_id, 1);
    assert!(wavelog.allow_private_targets);
    parsed
        .validate()
        .expect("the CONFIG.md wavelog example validates");
}
