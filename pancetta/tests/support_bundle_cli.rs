//! `pancetta support-bundle` end to end (PAN-568): the real binary in a
//! scratch home, the archive read back through flate2 and tar.

use assert_cmd::Command;
use flate2::read::GzDecoder;
use pancetta_core::time::UtcTimestamp;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

struct Scratch {
    home: TempDir,
    cwd: TempDir,
    out: TempDir,
}

impl Scratch {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            cwd: tempfile::tempdir().unwrap(),
            out: tempfile::tempdir().unwrap(),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("pancetta"));
        cmd.env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env("XDG_DATA_HOME", self.home.path().join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.path().join(".cache"))
            .env_remove("PANCETTA_CALLSIGN")
            .env_remove("RUST_LOG")
            .current_dir(self.cwd.path())
            .timeout(Duration::from_secs(60));
        cmd
    }

    fn output_path(&self) -> PathBuf {
        self.out.path().join("p.tar.gz")
    }
}

fn valid_config_body() -> String {
    "[station]\ncallsign = \"K1ABC\"\ngrid_square = \"FN42\"\n\n\
         [network.clublog]\nenabled = true\nemail = \"op@example.org\"\n\
         password = \"hunter2-test\"\napi_key = \"clublog-key\"\n\n\
         [network.eqsl]\nenabled = true\nusername = \"K1ABC\"\npassword = \"eq\\\"sl\\\\pass\"\n"
        .to_string()
}

fn iso_date(days_ago: u64) -> String {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .saturating_sub(days_ago * 86400);
    let stamp = UtcTimestamp::from_parts(secs as i64, 0).unwrap();
    stamp.to_rfc3339_z()[..10].to_string()
}

/// Write a log file and set its age, so the selection rule sees it.
fn write_log(scratch: &Scratch, name: &str, days_old: u64, body: &str) {
    let dir = scratch.home.path().join(".pancetta").join("logs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mtime = SystemTime::now()
        .checked_sub(Duration::from_secs(days_old * 3600))
        .unwrap();
    std::fs::File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

/// The archive's members, decompressed, in order.
fn read_archive(path: &Path) -> Vec<(String, Vec<u8>)> {
    let file = std::fs::File::open(path).unwrap();
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    let mut members = Vec::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        members.push((entry.path().unwrap().display().to_string(), bytes));
    }
    members
}

fn member(members: &[(String, Vec<u8>)], name: &str) -> Vec<u8> {
    members
        .iter()
        .find(|(member_name, _)| member_name == name)
        .unwrap_or_else(|| {
            panic!(
                "member {name} missing: {:?}",
                members.iter().map(|(n, _)| n).collect::<Vec<_>>()
            )
        })
        .1
        .clone()
}

fn manifest_value(members: &[(String, Vec<u8>)]) -> serde_json::Value {
    serde_json::from_slice(&member(members, "manifest.json")).unwrap()
}

/// A recursive listing of path, size and mtime, for the writes-only-its-
/// output-file check.
fn tree_listing(root: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut listing = BTreeMap::new();
    fn walk(dir: &Path, listing: &mut BTreeMap<PathBuf, (u64, SystemTime)>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                walk(&path, listing);
            } else {
                listing.insert(path.clone(), (metadata.len(), metadata.modified().unwrap()));
            }
        }
    }
    walk(root, &mut listing);
    listing
}

#[test]
fn bundle_holds_doctor_config_version_logs_and_manifest() {
    let scratch = Scratch::new();
    let config_dir = scratch.home.path().join(".pancetta");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("pancetta.toml"), valid_config_body()).unwrap();
    let today = iso_date(0);
    let yesterday = iso_date(1);
    let week = iso_date(8);
    write_log(
        &scratch,
        &format!("pancetta.log.{today}"),
        1,
        "today log line\n",
    );
    write_log(
        &scratch,
        &format!("pancetta.log.{yesterday}"),
        6,
        "yesterday log line\n",
    );
    // 8 days ago by name, but modified 48 hours ago: recent by mtime, old
    // by name is irrelevant — the age rule uses the modification time.
    write_log(
        &scratch,
        &format!("pancetta.log.{week}"),
        48,
        "week log line\n",
    );

    let output = scratch.output_path();
    let assert = scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(
        stdout.starts_with(&format!("Wrote {}:", output.display())),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("Nothing was uploaded."));

    let members = read_archive(&output);
    let names: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "manifest.json",
            "version.txt",
            "doctor.json",
            "config.toml",
            &format!("logs/pancetta.log.{today}"),
            &format!("logs/pancetta.log.{yesterday}"),
        ]
    );

    // The manifest names every member except itself, with exact sizes, and
    // the old log is omitted as older than 24 hours (the age rule looks at
    // the modification time, so the 48-hour-old file is the omitted one).
    let manifest = manifest_value(&members);
    let files: Vec<(&str, usize)> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["name"].as_str().unwrap(),
                entry["bytes"].as_u64().unwrap() as usize,
            )
        })
        .collect();
    for (name, bytes) in &files {
        assert_ne!(*name, "manifest.json");
        assert_eq!(member(&members, name).len(), *bytes, "size of {name}");
    }
    let omitted: Vec<&str> = manifest["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        omitted,
        vec![&format!("logs/pancetta.log.{week}")],
        "omitted: {omitted:?}"
    );
    let reason = manifest["omitted"][0]["reason"].as_str().unwrap();
    assert_eq!(reason, "older than 24 hours");

    // doctor.json: the same keys and 11 check names as `doctor --json`.
    let doctor: serde_json::Value =
        serde_json::from_slice(&member(&members, "doctor.json")).unwrap();
    for key in ["verdict", "exit_code", "config_path", "checks"] {
        assert!(doctor.get(key).is_some(), "doctor.json missing {key}");
    }
    let check_names: Vec<&str> = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        check_names,
        vec![
            "config",
            "system clock",
            "audio input device",
            "audio level (2 s)",
            "ft8_lib decoder",
            "rig / rigctld",
            "ft8_lib submodule",
            "network services",
            "log disk space",
            "microphone permission",
            "wavelog upload",
        ]
    );

    // version.txt's first line equals `pancetta --version`.
    let version_stdout = scratch
        .command()
        .arg("--version")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let version_line = String::from_utf8_lossy(&version_stdout).trim().to_string();
    let version_txt = String::from_utf8_lossy(&member(&members, "version.txt")).into_owned();
    assert_eq!(version_txt.lines().next().unwrap(), version_line);

    // config.toml holds the effective, redacted configuration.
    let config_text = String::from_utf8_lossy(&member(&members, "config.toml")).into_owned();
    assert!(config_text.contains("callsign = \"K1ABC\""));
    assert!(config_text.contains("password = \"<redacted>\""));
}

#[test]
fn no_member_contains_a_secret() {
    let scratch = Scratch::new();
    let config_dir = scratch.home.path().join(".pancetta");
    std::fs::create_dir_all(&config_dir).unwrap();
    // A distinct sentinel in every secret field.
    // A TOML literal string in the file; the value carries `"` and `\`.
    let eqsl_sentinel = "eq\"sl\\pass";
    std::fs::write(
        config_dir.join("pancetta.toml"),
        "[station]\ncallsign = \"K1ABC\"\n\n\
             [network.clublog]\npassword = \"hunter2-test\"\napi_key = \"clublog-key\"\n\n\
             [network.qrz_logbook]\napi_key = \"qrzlb-key\"\n\n\
             [network.lotw]\npassword = \"lotw-pass\"\n\n\
             [network.eqsl]\npassword = 'eq\"sl\\pass'\n\n\
             [network.wavelog]\ntoken = \"wl2-token\"\n\n\
             [network.qrz_xml]\npassword = \"qrzxml-pass\"\n\n\
             [network.remote_gateway]\nauth_token = \"gw-token\"\n\n\
             [network.cqdx]\ntoken = \"cqdx-token\"\n\n\
             [alerts.webhook]\nurl = \"https://hook.example/web\"\n\n\
             [alerts.ntfy]\ntopic = \"ntfy-topic\"\nserver = \"https://user:ntfy-pass@ntfy.example/sse\"\n",
    )
    .unwrap();
    let today = iso_date(0);
    write_log(
        &scratch,
        &format!("pancetta.log.{today}"),
        1,
        "plain hunter2-test line\njson \"eq\\\"sl\\\\pass\" line\n",
    );

    let output = scratch.output_path();
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let members = read_archive(&output);
    let sentinels = [
        "hunter2-test",
        "clublog-key",
        "qrzlb-key",
        "lotw-pass",
        eqsl_sentinel,
        "eq\\\"sl\\\\pass",
        "wl2-token",
        "qrzxml-pass",
        "gw-token",
        "cqdx-token",
        "https://hook.example/web",
        "ntfy-topic",
        "ntfy-pass",
    ];
    for (name, bytes) in &members {
        let text = String::from_utf8_lossy(bytes);
        for sentinel in sentinels {
            assert!(
                !text.contains(sentinel),
                "member {name} carries {sentinel:?}"
            );
        }
    }
    // The ClubLog password reads as redacted under its table.
    let config_text = String::from_utf8_lossy(&member(&members, "config.toml")).into_owned();
    assert!(config_text.contains("password = \"<redacted>\""));
    let clublog_section = config_text
        .split("[network.clublog]")
        .nth(1)
        .unwrap()
        .split('\n')
        .take(4)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        clublog_section.contains("password = \"<redacted>\""),
        "clublog: {clublog_section}"
    );
}

#[test]
fn home_directory_is_removed() {
    let scratch = Scratch::new();
    let config_dir = scratch.home.path().join(".pancetta");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("pancetta.toml"), valid_config_body()).unwrap();
    let today = iso_date(0);
    let home_line = format!(
        "Data directory: {}",
        scratch.home.path().join(".pancetta").display()
    );
    write_log(
        &scratch,
        &format!("pancetta.log.{today}"),
        1,
        &format!("{home_line}\n"),
    );

    let output = scratch.output_path();
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let members = read_archive(&output);
    let home = scratch.home.path().display().to_string();
    let home_name = scratch.home.path().file_name().unwrap().to_string_lossy();
    for (name, bytes) in &members {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(&home), "member {name} carries the home path");
        assert!(
            !text.contains(home_name.as_ref()),
            "member {name} carries the home name"
        );
    }
    let manifest = manifest_value(&members);
    assert_eq!(manifest["data_dir"], "~/.pancetta");
    let version_txt = String::from_utf8_lossy(&member(&members, "version.txt")).into_owned();
    assert!(version_txt.contains("Data directory: ~/.pancetta"));
}

#[test]
fn broken_config_still_gives_a_bundle_without_its_text_or_logs() {
    let scratch = Scratch::new();
    let config_dir = scratch.home.path().join(".pancetta");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("pancetta.toml"),
        "[station]\ncallsign = \"K1ABC\"\ngrid_square = \"FN42\"\n\npassword = \"hunter2-test\n",
    )
    .unwrap();
    let today = iso_date(0);
    write_log(
        &scratch,
        &format!("pancetta.log.{today}"),
        1,
        "a line with hunter2-test\n",
    );

    let output = scratch.output_path();
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let members = read_archive(&output);
    let names: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, vec!["manifest.json", "version.txt", "doctor.json"]);

    let manifest = manifest_value(&members);
    assert_eq!(manifest["config"]["status"], "unparsed");
    let note = manifest["config"]["note"].as_str().unwrap();
    assert!(
        note.contains("could not be parsed (TOML, line 5)"),
        "note: {note}"
    );
    let omitted: Vec<&str> = manifest["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(omitted.contains(&"config.toml"));
    assert!(omitted.iter().any(|name| name.contains(&today)));

    let doctor: serde_json::Value =
        serde_json::from_slice(&member(&members, "doctor.json")).unwrap();
    let config_row = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == "config")
        .unwrap();
    assert_eq!(config_row["status"], "FAIL");
    assert_eq!(
        config_row["detail"],
        "does not load/validate: could not be parsed (TOML, line 5)"
    );

    for (_, bytes) in &members {
        assert!(
            !String::from_utf8_lossy(bytes).contains("hunter2-test"),
            "a member carries the secret"
        );
    }
}

#[test]
fn existing_output_is_never_replaced() {
    let scratch = Scratch::new();
    let output = scratch.output_path();
    std::fs::write(&output, b"previous bytes").unwrap();
    let before = std::fs::metadata(&output).unwrap().modified().unwrap();

    let assert = scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(stderr.contains("already exists"), "stderr: {stderr}");
    assert_eq!(std::fs::read(&output).unwrap(), b"previous bytes");
    assert_eq!(
        std::fs::metadata(&output).unwrap().modified().unwrap(),
        before
    );

    // A dangling symlink at the output path also refuses, and nothing is
    // created at the symlink's target.
    #[cfg(unix)]
    {
        let link = scratch.out.path().join("link.tar.gz");
        let target = scratch.out.path().join("target.tar.gz");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        scratch
            .command()
            .arg("support-bundle")
            .arg("--output")
            .arg(&link)
            .assert()
            .failure();
        assert!(!target.exists(), "the symlink target was created");
    }
}

#[test]
#[cfg(unix)]
fn bundle_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let output = scratch.output_path();
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .success();
    let mode = std::fs::metadata(&output).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "mode is {:o}", mode & 0o777);
}

#[test]
#[cfg(unix)]
fn bundle_contacts_no_network_service_or_rigctld() {
    let scratch = Scratch::new();
    // A fake rigctld that exits 0, on PATH for this command only.
    let bin_dir = tempfile::tempdir().unwrap();
    let fake = bin_dir.path().join("rigctld");
    std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A listener that must never be connected to.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();

    let config_dir = scratch.home.path().join(".pancetta");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("pancetta.toml"),
        format!(
            "[station]\ncallsign = \"K1ABC\"\n\n\
             [rig]\nmodel = \"FTdx10\"\n\n[rig.interface]\nenabled = true\n\n\
             [network.cqdx]\nenabled = true\nbase_url = \"http://127.0.0.1:{port}\"\n\n\
             [network.wavelog]\nenabled = true\nurl = \"http://127.0.0.1:{port}\"\ntoken = \"wl2-x\"\n"
        ),
    )
    .unwrap();

    let output = scratch.output_path();
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.path().display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("RIGCTLD_HOST", "127.0.0.1")
        .env("RIGCTLD_PORT", port.to_string())
        .assert()
        .success();

    // No connection was made.
    assert!(listener.accept().is_err());
    let members = read_archive(&output);
    let doctor: serde_json::Value =
        serde_json::from_slice(&member(&members, "doctor.json")).unwrap();
    let rig_row = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == "rig / rigctld")
        .unwrap();
    let detail = rig_row["detail"].as_str().unwrap();
    assert!(
        detail.contains("not contacted") && detail.contains(&port.to_string()),
        "rig detail: {detail}"
    );
    let manifest = manifest_value(&members);
    assert_eq!(manifest["doctor"]["rigctld_contacted"], false);
    assert_eq!(manifest["doctor"]["mode"], "offline");
}

#[test]
fn bundle_writes_only_its_output_file() {
    let scratch = Scratch::new();
    let config_dir = scratch.home.path().join(".pancetta");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("pancetta.toml"), valid_config_body()).unwrap();
    let today = iso_date(0);
    write_log(&scratch, &format!("pancetta.log.{today}"), 1, "line\n");

    let before_home = tree_listing(scratch.home.path());
    let before_cwd = tree_listing(scratch.cwd.path());
    let output = scratch.output_path();
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg(&output)
        .assert()
        .success();

    let after_home = tree_listing(scratch.home.path());
    let after_cwd = tree_listing(scratch.cwd.path());
    assert_eq!(before_home, after_home, "the scratch home changed");
    assert_eq!(before_cwd, after_cwd, "the working directory changed");
}

#[test]
fn help_lists_support_bundle_and_output_is_required() {
    let scratch = Scratch::new();
    let help = scratch
        .command()
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8_lossy(&help).into_owned();
    assert!(help.contains("support-bundle"), "help: {help}");
    assert!(
        help.contains(
            "Write one redacted .tar.gz for a bug report: doctor report, config, version and recent logs"
        ),
        "help: {help}"
    );

    let sub_help = scratch
        .command()
        .arg("support-bundle")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let sub_help = String::from_utf8_lossy(&sub_help).into_owned();
    assert!(sub_help
        .contains("Where to write the bundle (.tar.gz). An existing file is never replaced"));

    // Without --output: clap's missing-required-argument exit.
    scratch
        .command()
        .arg("support-bundle")
        .assert()
        .failure()
        .stderr(predicates::str::contains("--output <FILE>"));

    // `--wav` is refused with the existing message.
    scratch
        .command()
        .arg("support-bundle")
        .arg("--output")
        .arg("p.tar.gz")
        .arg("--wav")
        .arg("x.wav")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "--wav applies only to the receiving service",
        ));
}
