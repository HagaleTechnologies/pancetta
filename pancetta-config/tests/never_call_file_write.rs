//! PAN-565 (AC8): `Config::set_never_call_in_file` persists the never-call
//! list so an edit survives a restart.
use pancetta_config::Config;

#[test]
fn set_never_call_in_file_round_trips_and_keeps_comments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "# station note\n[station]\ncallsign = 'K1ABC' # keep\n[never_call]\ncalls = ['X9*'] # blocked\n",
    )
    .unwrap();
    let cfg = Config::default();
    cfg.set_never_call_in_file(&path, &["X9*".into(), "dl1abc".into()])
        .unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("# station note") && text.contains("# keep"));
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.station.callsign, "K1ABC");
    assert_eq!(loaded.never_call.calls, ["X9*", "DL1ABC"]);

    cfg.set_never_call_in_file(&path, &["X9*".into()]).unwrap();
    assert_eq!(
        Config::load_from_file(&path).unwrap().never_call.calls,
        ["X9*"]
    );
}

#[test]
fn creates_the_section_when_absent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[station]\ncallsign = 'K1ABC'\n").unwrap();
    let cfg = Config::default();
    cfg.set_never_call_in_file(&path, &["DL1ABC".into()])
        .unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("[never_call]"), "{text}");
    let loaded = Config::load_from_file(&path).unwrap();
    assert_eq!(loaded.station.callsign, "K1ABC");
    assert_eq!(loaded.never_call.calls, ["DL1ABC"]);

    // A missing file is created with just the section.
    let fresh = dir.path().join("fresh.toml");
    cfg.set_never_call_in_file(&fresh, &["DL1ABC".into()])
        .unwrap();
    assert_eq!(
        Config::load_from_file(&fresh).unwrap().never_call.calls,
        ["DL1ABC"]
    );
}

#[test]
fn malformed_entry_is_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "[never_call]\ncalls = ['DL1ABC']\n";
    std::fs::write(&path, original).unwrap();
    let cfg = Config::default();
    assert!(cfg
        .set_never_call_in_file(&path, &["DL1ABC".into(), "X*9".into()])
        .is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}
