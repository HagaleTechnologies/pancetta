//! PAN-589: the `Shift+E` config-file writer appends one never-call entry
//! to the file's own `[never_call] calls` array and never replaces it.

use pancetta_config::{Config, ConfigError};

#[test]
fn appends_and_keeps_comments_and_other_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // The file holds an entry (X9*) the running list may lack; it must stay.
    std::fs::write(
        &path,
        "# station note\n[station]\ncallsign = 'K1ABC' # keep\n\
         [never_call]\n# blocked stations\ncalls = [\"X9*\", # prefix block\n  \"K2XYZ\"]\n",
    )
    .unwrap();

    assert!(Config::add_never_call_in_file(&path, "dl1abc").unwrap());

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("# station note"), "{text}");
    assert!(text.contains("# keep"), "{text}");
    assert!(text.contains("# blocked stations"), "{text}");
    assert!(text.contains("# prefix block"), "{text}");
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.station.callsign, "K1ABC");
    assert_eq!(loaded.never_call.calls, ["X9*", "K2XYZ", "DL1ABC"]);
}

#[test]
fn creates_the_section_and_file_when_absent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(!path.exists());

    assert!(Config::add_never_call_in_file(&path, "DL1ABC").unwrap());
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.never_call.calls, ["DL1ABC"]);

    // An existing file with no `[never_call]` section gains one.
    std::fs::write(&path, "[station]\ncallsign = 'K1ABC'\n").unwrap();
    assert!(Config::add_never_call_in_file(&path, "x9*").unwrap());
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.station.callsign, "K1ABC");
    assert_eq!(loaded.never_call.calls, ["X9*"]);
}

#[test]
fn existing_entry_is_not_duplicated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "[never_call]\ncalls = [\"dl1abc\"] # lower case in the file\n";
    std::fs::write(&path, original).unwrap();

    assert!(!Config::add_never_call_in_file(&path, "DL1ABC").unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn rejects_a_malformed_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "[never_call]\ncalls = [\"K1ABC\"]\n";
    std::fs::write(&path, original).unwrap();

    for bad in ["X*9", "", "*", "DL 1ABC"] {
        let err = Config::add_never_call_in_file(&path, bad).unwrap_err();
        assert!(
            matches!(err, ConfigError::InvalidValue { ref field, .. } if field == "never_call.calls"),
            "{bad:?}: {err}"
        );
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

    // A malformed entry never creates the file either.
    let missing = dir.path().join("absent.toml");
    assert!(Config::add_never_call_in_file(&missing, "X*9").is_err());
    assert!(!missing.exists());
}

#[test]
fn rejects_calls_that_is_not_a_string_array() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for original in [
        "[never_call]\ncalls = \"DL1ABC\"\n",
        "[never_call]\ncalls = [\"K1ABC\", 7]\n",
    ] {
        std::fs::write(&path, original).unwrap();
        let err = Config::add_never_call_in_file(&path, "DL1ABC").unwrap_err();
        assert!(
            matches!(err, ConfigError::Validation(ref msg) if msg.contains("never_call.calls")),
            "{original:?}: {err}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
}
