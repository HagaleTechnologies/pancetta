//! Load failures are described for a support bundle as the failure kind and
//! line only (PAN-568): TOML and JSON errors quote the source line and type
//! errors quote the value, so none of their own text is safe to copy.

use crate::{describe_load_failure, Config, ConfigError};
use std::path::Path;

fn write_fixture(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("fixture writes");
    path
}

#[test]
fn load_failure_names_kind_and_line_only() {
    let dir = tempfile::tempdir().expect("tempdir");

    // The ticket's broken config: an unterminated basic string on line 5.
    let broken = write_fixture(
        dir.path(),
        "broken.toml",
        "[station]\ncallsign = \"K1ABC\"\ngrid_square = \"FN42\"\n\npassword = \"hunter2-test\n",
    );
    let err = Config::load_from_file(&broken).expect_err("unterminated string fails");
    assert!(
        !err.to_string().is_empty(),
        "the live doctor still prints the full error"
    );
    let described = describe_load_failure(&broken, &err);
    assert_eq!(described, "could not be parsed (TOML, line 5)");
    assert!(!described.contains("hunter2-test"));

    // The same error, wrapped in `FileLoad` the way the discovery loader
    // returns it, describes identically.
    let wrapped = ConfigError::FileLoad {
        path: broken.clone(),
        reason: Box::new(match &err {
            ConfigError::Toml(e) => ConfigError::Toml(e.clone()),
            other => panic!("expected a TOML error, got {other:?}"),
        }),
    };
    assert_eq!(
        describe_load_failure(&broken, &wrapped),
        "could not be parsed (TOML, line 5)"
    );

    // A type error quotes the offending value in its own message; the
    // description names only the kind and line.
    let type_error = write_fixture(
        dir.path(),
        "type.toml",
        "[network.wavelog]\nstation_profile_id = \"hunter2-test\"\n",
    );
    let err = Config::load_from_file(&type_error).expect_err("type error fails");
    assert!(err.to_string().contains("hunter2-test"));
    let described = describe_load_failure(&type_error, &err);
    assert_eq!(described, "could not be parsed (TOML, line 2)");
    assert!(!described.contains("hunter2-test"));

    // A JSON file names the JSON kind and line.
    let json = write_fixture(
        dir.path(),
        "config.json",
        "{\"station\": {\n\"callsign\":\n",
    );
    let err = Config::load_from_file(&json).expect_err("broken JSON fails");
    let described = describe_load_failure(&json, &err);
    assert!(
        described.starts_with("could not be parsed (JSON, line "),
        "got: {described}"
    );
    assert!(!described.contains("callsign"));

    // A file that cannot be read at all names the io error kind.
    let unreadable = write_fixture(dir.path(), "unreadable.toml", "[station]\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000))
            .expect("chmod");
    }
    let err = Config::load_from_file(&unreadable).expect_err("unreadable file fails");
    let described = describe_load_failure(&unreadable, &err);
    assert!(
        described.starts_with("could not be read ("),
        "got: {described}"
    );
    #[cfg(unix)]
    assert_eq!(described, "could not be read (permission denied)");
    // Restore so the tempdir can be removed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644));
    }
}
