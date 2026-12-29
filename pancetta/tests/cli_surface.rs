//! PAN-334 and PAN-377: CLI flags, build identity and shell completions.
//! Every flag `pancetta --help` (or a subcommand's `--help`) lists
//! does what it says. JSON logs are real; dead flags and stubs are gone and
//! fail at parse time instead of being silently ignored.

use assert_cmd::Command;
use pancetta_core::time::UtcTimestamp;
use predicates::prelude::*;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

const DEMO_WAV: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../assets/demo-wav/170923_082000.wav"
);

struct Scratch {
    home: TempDir,
    cwd: TempDir,
}

impl Scratch {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            cwd: tempfile::tempdir().unwrap(),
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

    /// Every line of every daily log file under the scratch home.
    fn log_file_lines(&self) -> Vec<String> {
        let dir = self.home.path().join(".pancetta").join("logs");
        let mut lines = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("pancetta.log") {
                lines.extend(read_lines(&path));
            }
        }
        lines
    }

    fn write_config(&self, body: &str) -> PathBuf {
        let path = self.cwd.path().join("station.toml");
        std::fs::write(&path, body).unwrap();
        path
    }
}

fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// One JSON object with a string `level`, a string `target` and a `fields`
/// object holding the string `message` (tracing-subscriber's JSON layout).
fn assert_json_log_line(line: &str) -> serde_json::Value {
    let value: serde_json::Value =
        serde_json::from_str(line).unwrap_or_else(|e| panic!("not a JSON object ({e}): {line}"));
    assert!(value["level"].is_string(), "no level: {line}");
    assert!(value["target"].is_string(), "no target: {line}");
    assert!(value["fields"].is_object(), "no fields: {line}");
    assert!(
        value["fields"]["message"].is_string(),
        "no fields.message: {line}"
    );
    value
}

#[test]
fn json_log_format_writes_one_object_per_line_to_stderr_and_the_log_file() {
    let scratch = Scratch::new();
    let out = scratch
        .command()
        .args(["--headless", "--log-format", "json", "--wav", DEMO_WAV])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let stderr = String::from_utf8(out.stderr).unwrap();
    let console: Vec<_> = stderr.lines().map(assert_json_log_line).collect();
    assert!(!console.is_empty(), "no JSON log lines on stderr");
    assert!(
        console.iter().any(|v| v["fields"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Starting Pancetta")),
        "startup line missing from stderr"
    );

    let file = scratch.log_file_lines();
    assert!(!file.is_empty(), "log file is empty");
    for line in &file {
        assert_json_log_line(line);
    }

    // Logs leave stdout to command output (here, the --wav decode lines).
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.lines().all(|l| !l.trim_start().starts_with('{')),
        "JSON log line leaked to stdout: {stdout}"
    );
}

#[test]
fn text_log_format_is_unchanged() {
    let scratch = Scratch::new();
    let out = scratch
        .command()
        .args(["--headless", "--wav", DEMO_WAV])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Starting Pancetta"), "{stdout}");
    assert!(out.stderr.is_empty(), "text mode wrote to stderr");
    let file = scratch.log_file_lines();
    assert!(!file.is_empty());
    assert!(
        file.iter().all(|l| !l.starts_with('{')),
        "text file has JSON"
    );
}

#[test]
fn json_log_format_keeps_config_warnings_as_json() {
    let scratch = Scratch::new();
    let config =
        scratch.write_config("[station]\ncallsign = \"K5ARH\"\ngrid = \"EM10\"\nbogus_key = 1\n");
    let out = scratch
        .command()
        .arg("--config")
        .arg(&config)
        .args(["--headless", "--log-format", "json", "--wav", DEMO_WAV])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    let console: Vec<_> = stderr.lines().map(assert_json_log_line).collect();
    assert!(
        console.iter().any(|v| {
            v["level"] == "WARN"
                && v["fields"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("bogus_key")
        }),
        "unknown-key warning missing from the JSON stream: {stderr}"
    );

    // Text mode still prints the plain warning for a person at a terminal.
    scratch
        .command()
        .arg("--config")
        .arg(&config)
        .args(["--headless", "--wav", DEMO_WAV])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "WARNING: Unknown config key `bogus_key`",
        ));
}

#[test]
fn metrics_flags_are_gone() {
    let scratch = Scratch::new();
    let help = scratch.command().arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(!help.contains("--metrics"), "{help}");

    // `--wav` makes the pre-fix binary exit by itself instead of running on.
    for args in [
        vec!["--headless", "--metrics", "--wav", DEMO_WAV],
        vec!["--headless", "--metrics-port", "9090", "--wav", DEMO_WAV],
    ] {
        Scratch::new()
            .command()
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("unexpected argument"));
    }
}

/// Subcommand names as `pancetta --help` lists them.
fn subcommands(scratch: &Scratch) -> Vec<String> {
    let out = scratch.command().arg("--help").output().unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    help.lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_help_screen_lists_a_removed_flag_or_subcommand() {
    let scratch = Scratch::new();
    let names = subcommands(&scratch);
    assert!(names.iter().any(|n| n == "test-audio"), "{names:?}");
    assert!(!names.iter().any(|n| n == "benchmark"), "{names:?}");

    let mut screens = vec![(String::new(), vec!["--help".to_owned()])];
    for name in &names {
        screens.push((name.clone(), vec![name.clone(), "--help".to_owned()]));
    }
    for (name, args) in screens {
        let out = scratch.command().args(&args).output().unwrap();
        assert!(out.status.success(), "{args:?}");
        let help = String::from_utf8(out.stdout).unwrap();
        for flag in [
            "--metrics",
            "--metrics-port",
            "--frequency",
            "--power",
            "--device",
            "--duration",
        ] {
            let listed = help
                .split(|c: char| c.is_whitespace() || c == ',')
                .any(|word| word == flag);
            assert!(!listed, "`{name} --help` still lists {flag}");
        }
        if name != "export" {
            // `export --callsign` is a real filter; nothing else has one.
            assert!(
                !help.contains("--callsign"),
                "`{name} --help` lists --callsign"
            );
        }
        assert!(!help.contains("not yet implemented"), "`{name} --help`");
    }
}

#[test]
fn removed_flags_and_subcommands_fail_at_parse_time() {
    for args in [
        vec!["export", "--database", "qso.db"],
        vec![
            "run",
            "--callsign",
            "K1ZZZ",
            "--headless",
            "--wav",
            DEMO_WAV,
        ],
        vec![
            "run",
            "--frequency",
            "14074000",
            "--headless",
            "--wav",
            DEMO_WAV,
        ],
        vec!["run", "--power", "5", "--headless", "--wav", DEMO_WAV],
        vec!["test-audio", "--device", "foo"],
        vec!["test-audio", "--duration", "3"],
        vec!["benchmark"],
        vec!["benchmark-decode", DEMO_WAV, "--format", "josn"],
    ] {
        Scratch::new()
            .command()
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("not yet implemented").not());
    }
}

#[test]
fn receiving_service_flags_are_rejected_on_other_subcommands() {
    for (args, flag) in [
        (vec!["info", "--wav", "x.wav"], "--wav"),
        (vec!["info", "--replay", "dir"], "--replay"),
        (vec!["info", "--test-tx", "N0CALL N0CALL 73"], "--test-tx"),
        (vec!["doctor", "--audio-device", "foo"], "--audio-device"),
        (vec!["config", "--show", "--no-audio"], "--no-audio"),
        (vec!["info", "--test-tx-offset", "900"], "--test-tx"),
        // PAN-571: the plain front end is a receiving-service front end too.
        (vec!["info", "--plain"], "--plain"),
    ] {
        Scratch::new()
            .command()
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains(flag));
    }
}

/// `--test-tx` and `--test-tx-offset` are both global, so either may sit on
/// either side of `run`; only an offset with no `--test-tx` anywhere fails.
#[test]
fn test_tx_offset_needs_test_tx_on_either_side_of_run() {
    for args in [
        vec![
            "--test-tx",
            "N0CALL N0CALL 73",
            "run",
            "--test-tx-offset",
            "900",
        ],
        vec![
            "--test-tx-offset",
            "900",
            "run",
            "--test-tx",
            "N0CALL N0CALL 73",
        ],
    ] {
        Scratch::new()
            .command()
            .args(&args)
            .args(["--headless", "--wav", DEMO_WAV])
            .assert()
            .success();
    }
    for args in [
        vec!["--test-tx-offset", "900"],
        vec!["run", "--test-tx-offset", "900"],
    ] {
        Scratch::new()
            .command()
            .args(&args)
            .args(["--headless", "--wav", DEMO_WAV])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(
                "--test-tx-offset requires --test-tx",
            ));
    }
}

#[test]
fn test_audio_lists_devices_with_or_without_list() {
    for args in [vec!["test-audio"], vec!["test-audio", "--list"]] {
        Scratch::new()
            .command()
            .args(&args)
            .assert()
            .success()
            .stdout(predicate::str::contains("Audio input devices:"))
            .stdout(predicate::str::contains("Audio output devices:"));
    }
}

#[test]
fn run_subcommand_still_starts_the_station() {
    let scratch = Scratch::new();
    let (version, sha, date, target) = version_fields(&scratch);
    scratch
        .command()
        .args(["run", "--headless", "--wav", DEMO_WAV])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "Starting Pancetta v{version} ({sha} {date} {target}) - "
        )));
}

/// No CLI path may print "not yet implemented" (`test-rig --ptt` with CAT PTT
/// did, and its serial-port test cannot be driven without a rig).
#[test]
fn the_cli_source_has_no_not_yet_implemented_stub() {
    let main_rs = include_str!("../src/main.rs");
    assert!(!main_rs.contains("not yet implemented"));
}

#[test]
fn confirmation_help_and_receiving_service_refusal() {
    Scratch::new()
        .command()
        .args(["import-confirmations", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("<FILE>"));
    Scratch::new()
        .command()
        .args(["import-confirmations", "report.adi", "--wav", "x.wav"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "--wav applies only to the receiving service",
        ));
}

fn trust_fixture() -> (Scratch, PathBuf, PathBuf) {
    let s = Scratch::new();
    let key = s.cwd.path().join("device.pub");
    std::fs::write(&key, [0x22; 32]).unwrap();
    let key_dir = s.cwd.path().join("keys");
    let config = s.write_config(&format!(
        "[network.station_agent]\nkey_dir = {:?}\n",
        key_dir.to_str().unwrap()
    ));
    (s, key, config)
}

#[test]
fn trust_client_writes_client_pub_with_mode_0600() {
    let (s, key, config) = trust_fixture();
    let output = s
        .command()
        .arg("--config")
        .arg(&config)
        .args(["trust-client", "k1", "--key-file"])
        .arg(&key)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    assert_eq!(
        text.lines()
            .find(|l| l.starts_with("Device-key words:"))
            .unwrap()
            .split_whitespace()
            .count(),
        14
    );
    let dir = s.cwd.path().join("keys/clients");
    assert_eq!(std::fs::read(dir.join("k1.pub")).unwrap(), [0x22; 32]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(dir.join("k1.pub"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    // The command accepts both text formats as well as raw bytes.
    use base64::Engine as _;
    for engine in [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        std::fs::write(&key, engine.encode([0xfb; 32])).unwrap();
        s.command()
            .arg("--config")
            .arg(&config)
            .args(["trust-client", "k2", "--force", "--key-file"])
            .arg(&key)
            .assert()
            .success();
        assert_eq!(std::fs::read(dir.join("k2.pub")).unwrap(), [0xfb; 32]);
    }
}
#[test]
fn trust_client_rejects_unsafe_key_id() {
    let (s, key, config) = trust_fixture();
    s.command()
        .arg("--config")
        .arg(config)
        .args(["trust-client", "bad/id", "--key-file"])
        .arg(key)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("outside [A-Za-z0-9_-]"));
}
#[test]
fn trust_client_rejects_non_key_material() {
    let (s, key, config) = trust_fixture();
    std::fs::write(&key, "notes, not a public key").unwrap();
    s.command()
        .arg("--config")
        .arg(config)
        .args(["trust-client", "k1", "--key-file"])
        .arg(key)
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "does not hold a raw 32-byte or base64/base64url",
        ));
}
#[test]
fn trust_client_force_replaces() {
    let (s, key, config) = trust_fixture();
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["trust-client", "k1", "--key-file"])
        .arg(&key)
        .assert()
        .success();
    std::fs::write(&key, [0x33; 32]).unwrap();
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["trust-client", "k1", "--key-file"])
        .arg(&key)
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "already exists; re-run with --force",
        ));
    assert_eq!(
        std::fs::read(s.cwd.path().join("keys/clients/k1.pub")).unwrap(),
        [0x22; 32]
    );
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["trust-client", "k1", "--force", "--key-file"])
        .arg(&key)
        .assert()
        .success();
    assert_eq!(
        std::fs::read(s.cwd.path().join("keys/clients/k1.pub")).unwrap(),
        [0x33; 32]
    );
}
#[test]
fn untrust_client_removes_pub_file() {
    let (s, key, config) = trust_fixture();
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["trust-client", "k1", "--key-file"])
        .arg(&key)
        .assert()
        .success();
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["untrust-client", "k1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed:  clients/k1.pub"));
    assert!(!s.cwd.path().join("keys/clients/k1.pub").exists());
}
#[test]
fn untrust_client_is_idempotent_when_absent() {
    let (s, _, config) = trust_fixture();
    s.command()
        .arg("--config")
        .arg(config)
        .args(["untrust-client", "k1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("nothing to remove"));
}

#[test]
fn trust_commands_accept_key_ids_starting_with_hyphen() {
    let (s, key, config) = trust_fixture();
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["trust-client", "-k1", "--key-file"])
        .arg(&key)
        .assert()
        .success();
    assert!(s.cwd.path().join("keys/clients/-k1.pub").exists());
    s.command()
        .arg("--config")
        .arg(&config)
        .args(["untrust-client", "-k1"])
        .assert()
        .success();
    assert!(!s.cwd.path().join("keys/clients/-k1.pub").exists());
}

// PAN-377: version identity and generated shell completions.
fn version_fields(scratch: &Scratch) -> (String, String, String, String) {
    let out = scratch.command().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let line = String::from_utf8(out.stdout).unwrap();
    assert_eq!(line.lines().count(), 1);
    let fields = line.trim().strip_prefix("pancetta ").unwrap();
    let (version, rest) = fields.split_once(" (").unwrap();
    let parts: Vec<_> = rest.strip_suffix(')').unwrap().split(' ').collect();
    assert_eq!(parts.len(), 3);
    let sha = parts[0];
    assert!(
        sha == "unknown"
            || ((7..=64).contains(&sha.len())
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    );
    let date = jiff::civil::Date::strptime("%Y-%m-%d", parts[1]).unwrap();
    assert!(date <= UtcTimestamp::now().to_civil().date());
    assert!(parts[2].starts_with(&format!("{}-", std::env::consts::ARCH)));
    let os_fragment = match std::env::consts::OS {
        "macos" => "apple-darwin",
        "windows" => "windows",
        _ => "linux",
    };
    assert!(parts[2].contains(os_fragment));
    (version.into(), sha.into(), parts[1].into(), parts[2].into())
}
#[test]
fn version_line_names_commit_date_and_target() {
    let scratch = Scratch::new();
    let (version, sha, date, target) = version_fields(&scratch);
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let short = scratch.command().arg("-V").output().unwrap();
    assert!(short.status.success());
    assert!(short.stderr.is_empty());
    assert_eq!(
        String::from_utf8(short.stdout).unwrap(),
        format!("pancetta {version} ({sha} {date} {target})\n")
    );
    let git = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .output()
        .unwrap();
    if git.status.success() {
        assert_ne!(sha, "unknown");
        let verified = std::process::Command::new("git")
            .args(["rev-parse", "--verify", &format!("{sha}^{{commit}}")])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_PREFIX")
            .output()
            .unwrap();
        assert!(verified.status.success());
        assert_eq!(verified.stdout, git.stdout);
    } else {
        assert_eq!(sha, "unknown");
    }
    assert_eq!(std::fs::read_dir(scratch.home.path()).unwrap().count(), 0);
}
#[test]
fn info_shows_the_build_identity() {
    let scratch = Scratch::new();
    let (version, sha, date, target) = version_fields(&scratch);
    let out = scratch.command().arg("info").output().unwrap();
    assert!(out.status.success());
    let body = String::from_utf8(out.stdout).unwrap();
    for expected in [
        format!("Version: {version}"),
        format!("Commit: {sha}"),
        format!("Build date: {date}"),
        format!("Target: {target}"),
        "ft8_lib C decoder: ".into(),
    ] {
        assert!(body.contains(&expected), "missing {expected}");
    }
}

/// PAN-588: a development build says so in its startup log and in `info`;
/// a release build logs nothing about its profile.
#[test]
fn startup_log_and_info_name_the_build_profile() {
    const WARNING: &str = "Development build: decode yield is reduced. Run the release build: cargo build --release -p pancetta";
    let scratch = Scratch::new();
    let out = scratch
        .command()
        .args(["--headless", "--wav", DEMO_WAV])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let file = scratch.log_file_lines();
    assert!(!file.is_empty(), "log file is empty");
    let development = cfg!(debug_assertions);
    if development {
        let warned = |line: &str| line.contains("WARN") && line.contains(WARNING);
        assert_eq!(stdout.lines().filter(|l| warned(l)).count(), 1, "{stdout}");
        assert_eq!(file.iter().filter(|l| warned(l)).count(), 1, "{file:#?}");
        // Logged directly after the data directory line.
        let lines: Vec<&str> = stdout.lines().collect();
        let at = lines.iter().position(|l| warned(l)).unwrap();
        assert!(
            at > 0 && lines[at - 1].contains("Data directory:"),
            "{stdout}"
        );
    } else {
        assert!(!stdout.contains("Development build"), "{stdout}");
        assert!(
            file.iter().all(|l| !l.contains("Development build")),
            "{file:#?}"
        );
    }

    let out = scratch.command().arg("info").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let body = String::from_utf8(out.stdout).unwrap();
    let expected = if development {
        "Build profile: development"
    } else {
        "Build profile: release"
    };
    let lines: Vec<&str> = body.lines().collect();
    let target = lines
        .iter()
        .position(|l| l.starts_with("Target: "))
        .unwrap_or_else(|| panic!("no Target line: {body}"));
    assert_eq!(lines.get(target + 1).copied(), Some(expected), "{body}");
}

#[test]
fn completions_print_a_script_and_touch_nothing_for_each_shell() {
    for (shell, first_line, registration) in [
        ("zsh", "#compdef pancetta\n", "compdef _pancetta pancetta"),
        (
            "bash",
            "# bash completion for pancetta\n",
            "complete -o default -F _pancetta pancetta",
        ),
        (
            "powershell",
            "# PowerShell completion for pancetta\n",
            "Register-ArgumentCompleter -Native -CommandName pancetta",
        ),
    ] {
        let scratch = Scratch::new();
        let out = scratch
            .command()
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}");
        assert!(out.stderr.is_empty(), "{shell}");
        let script = String::from_utf8(out.stdout).unwrap();
        assert!(script.starts_with(first_line), "{shell}");
        assert!(script.contains(registration), "{shell}");
        assert!(!script.contains('\x1b'), "{shell}");
        assert_eq!(std::fs::read_dir(scratch.home.path()).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(scratch.cwd.path()).unwrap().count(), 0);
    }
}
#[test]
fn completions_zsh_script_passes_zsh_checks() {
    let scratch = Scratch::new();
    let out = scratch
        .command()
        .args(["completions", "zsh"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let path = scratch.cwd.path().join("_pancetta");
    std::fs::write(&path, out.stdout).unwrap();
    if std::process::Command::new("zsh")
        .arg("--version")
        .output()
        .is_err()
    {
        if std::env::var_os("PANCETTA_REQUIRE_ZSH").is_some() {
            panic!("zsh required");
        }
        eprintln!("skipping: zsh not found");
        return;
    }
    assert!(std::process::Command::new("zsh")
        .arg("-n")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let status = std::process::Command::new("zsh").args(["-f", "-c", "autoload -U compinit && compinit -u -D && source \"$1\" && [[ ${_comps[pancetta]} == _pancetta ]] && (( $+functions[_pancetta_commands] ))", "zsh"]).arg(&path).env("HOME", scratch.home.path()).status().unwrap();
    if !status.success() && std::env::var_os("PANCETTA_REQUIRE_ZSH").is_none() {
        let modules = std::process::Command::new("zsh")
            .args(["-f", "-c", "zmodload zsh/parameter"])
            .status()
            .unwrap();
        if !modules.success() {
            eprintln!("skipping: zsh modules unavailable");
            return;
        }
    }
    assert!(status.success());
}
// PAN-620: source the script in bash and drive `_pancetta` the way readline does.
#[test]
fn completions_bash_script_passes_bash_checks() {
    let scratch = Scratch::new();
    let out = scratch
        .command()
        .args(["completions", "bash"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let path = scratch.cwd.path().join("pancetta.bash");
    std::fs::write(&path, out.stdout).unwrap();
    if std::process::Command::new("bash")
        .arg("--version")
        .output()
        .is_err()
    {
        if std::env::var_os("PANCETTA_REQUIRE_BASH").is_some() {
            panic!("bash required");
        }
        eprintln!("skipping: bash not found");
        return;
    }
    assert!(std::process::Command::new("bash")
        .arg("-n")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    // `text` is readline's $2: the text Tab replaces, which can differ from the last piece.
    let complete_text = |line: &str, text: &str, words: &[&str]| -> Vec<String> {
        let driver = r#"script="$1"; COMP_LINE="$2"; text="$3"; shift 3
source "$script" || exit 3
[[ "$(complete -p pancetta)" == "complete -o default -F _pancetta pancetta" ]] || exit 4
COMP_WORDS=("$@"); COMP_CWORD=$(( $# - 1 )); COMPREPLY=()
_pancetta pancetta "$text" "${COMP_WORDS[COMP_CWORD-1]}"
printf '%s\n' "${COMPREPLY[@]}""#;
        let out = std::process::Command::new("bash")
            .args(["--norc", "--noprofile", "-c", driver, "bash"])
            .arg(&path)
            .arg(line)
            .arg(text)
            .args(words)
            .env("HOME", scratch.home.path())
            .current_dir(scratch.cwd.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{words:?}: {out:?}");
        assert!(out.stderr.is_empty(), "{words:?}: {out:?}");
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let complete_line =
        |line: &str, words: &[&str]| complete_text(line, words[words.len() - 1], words);
    let complete = |words: &[&str]| complete_line(&words.join(" "), words);
    assert_eq!(complete(&["pancetta", "do"]), ["doctor"]);
    assert!(complete(&["pancetta", "--head"]).contains(&"--headless".to_owned()));
    assert_eq!(
        complete(&["pancetta", "completions", ""]),
        ["zsh", "bash", "powershell"]
    );
    assert_eq!(complete(&["pancetta", "completions", "z"]), ["zsh"]);
    assert_eq!(
        complete(&["pancetta", "--log-format", "", "completions", "p"]),
        ["powershell"]
    );
    assert!(complete(&["pancetta", "doctor", "--j"]).contains(&"--json".to_owned()));
    for doctor in ["'doctor'", "\"doctor\""] {
        assert_eq!(complete(&["pancetta", doctor, "--j"]), ["--json"]);
    }
    assert!(complete(&["pancetta", "--config", "x.toml", "doc"]).contains(&"doctor".to_owned()));
    assert_eq!(
        complete_line(
            "pancetta --config=x.toml doc",
            &["pancetta", "--config", "=", "x.toml", "doc"],
        ),
        ["doctor"]
    );

    for name in [
        "[a].toml",
        "a.toml",
        "[a] with space.toml",
        "station=backup.toml",
        "station:backup.toml",
        "a@b.com",
    ] {
        std::fs::write(scratch.cwd.path().join(name), "").unwrap();
    }
    let mut files = complete(&["pancetta", "--config", "["]);
    files.sort();
    assert_eq!(files, ["[a] with space.toml", "[a].toml"]);

    assert_eq!(
        complete_line(
            "pancetta --config station:backup.toml doctor --j",
            &[
                "pancetta",
                "--config",
                "station",
                ":",
                "backup.toml",
                "doctor",
                "--j"
            ],
        ),
        ["--json"]
    );
    assert_eq!(
        complete_line(
            "pancetta --config=station:backup=1.toml doctor --j",
            &[
                "pancetta", "--config", "=", "station", ":", "backup", "=", "1.toml", "doctor",
                "--j",
            ],
        ),
        ["--json"]
    );
    assert_eq!(
        complete_line(
            "pancetta --config station=back",
            &["pancetta", "--config", "station", "=", "back"],
        ),
        ["backup.toml"]
    );
    assert!(complete_line(
        "pancetta --config station : backup doctor --j",
        &["pancetta", "--config", "station", ":", "backup", "doctor", "--j"],
    )
    .is_empty());

    // PAN-660: readline splits argument fragments at '@', ':' and '='.
    for value in [["a", "@", "b.com"], ["a", "@:", "b"]] {
        let line = format!("pancetta --config {} doctor --j", value.concat());
        let mut words = vec!["pancetta", "--config"];
        words.extend(value);
        words.extend(["doctor", "--j"]);
        assert_eq!(complete_line(&line, &words), ["--json"], "{line}");
    }
    for (line, words) in [
        (
            "pancetta doctor>out --j",
            vec!["pancetta", "doctor", ">", "out", "--j"],
        ),
        (
            "pancetta > out.txt doctor --j",
            vec!["pancetta", ">", "out.txt", "doctor", "--j"],
        ),
        (
            "pancetta --config a>b.toml doctor --j",
            vec!["pancetta", "--config", "a", ">", "b.toml", "doctor", "--j"],
        ),
        (
            "pancetta --config a<b.toml doctor --j",
            vec!["pancetta", "--config", "a", "<", "b.toml", "doctor", "--j"],
        ),
        (
            "pancetta --config >out station.toml doctor --j",
            vec![
                "pancetta",
                "--config",
                ">",
                "out",
                "station.toml",
                "doctor",
                "--j",
            ],
        ),
        (
            "pancetta doctor>out:log<in --j",
            vec![
                "pancetta", "doctor", ">", "out", ":", "log", "<", "in", "--j",
            ],
        ),
        (
            "pancetta doctor>2>out --j",
            vec!["pancetta", "doctor", ">", "2", ">", "out", "--j"],
        ),
        (
            "pancetta 2>>=log doctor --j",
            vec!["pancetta", "2", ">>=", "log", "doctor", "--j"],
        ),
        (
            "pancetta --config a@>out doctor --j",
            vec!["pancetta", "--config", "a", "@>", "out", "doctor", "--j"],
        ),
        (
            "pancetta --config '2'>out doctor --j",
            vec!["pancetta", "--config", "'2'", ">", "out", "doctor", "--j"],
        ),
        // Only a whole word of digits is an fd: bash passes `x:2` and `hw:1`
        // as arguments, even though readline's last piece is all digits.
        (
            "pancetta --config x:2>out doctor --j",
            vec![
                "pancetta", "--config", "x", ":", "2", ">", "out", "doctor", "--j",
            ],
        ),
        (
            "pancetta --config x=2>out doctor --j",
            vec![
                "pancetta", "--config", "x", "=", "2", ">", "out", "doctor", "--j",
            ],
        ),
        (
            "pancetta --audio-device hw:1>out.log doctor --j",
            vec![
                "pancetta",
                "--audio-device",
                "hw",
                ":",
                "1",
                ">",
                "out.log",
                "doctor",
                "--j",
            ],
        ),
        (
            "pancetta --config '>' doctor --j",
            vec!["pancetta", "--config", "'>'", "doctor", "--j"],
        ),
        (
            "pancetta --config a\\>b doctor --j",
            vec!["pancetta", "--config", "a\\>b", "doctor", "--j"],
        ),
    ] {
        assert_eq!(complete_line(line, &words), ["--json"], "{line}");
    }
    assert!(complete_text(
        "pancetta doctor > --j",
        "--j",
        &["pancetta", "doctor", ">", "--j"]
    )
    .is_empty());
    assert!(complete_text("pancetta doctor>", "", &["pancetta", "doctor", ">", ""]).is_empty());
    // bash keeps an '@' in the text readline replaces, so candidates keep it too.
    assert_eq!(
        complete_text(
            "pancetta --config a@b",
            "@b",
            &["pancetta", "--config", "a", "@", "b"],
        ),
        ["@b.com"]
    );
    assert_eq!(
        complete_text(
            "pancetta --config a@",
            "@",
            &["pancetta", "--config", "a", "@"],
        ),
        ["@b.com"]
    );
    // After a trailing ':' readline replaces the empty text after it.
    assert_eq!(
        complete_text(
            "pancetta --config station:",
            "",
            &["pancetta", "--config", "station", ":"],
        ),
        ["backup.toml"]
    );
    // Tab with the cursor inside a word: $2 stops at the cursor but COMP_WORDS
    // holds the whole word, so the prefix must not come from $2.
    assert_eq!(
        complete_text(
            "pancetta --config station=backup.toml",
            "back",
            &["pancetta", "--config", "station", "=", "backup.toml"],
        ),
        ["backup.toml"]
    );
    assert_eq!(
        complete_text("pancetta doctor", "", &["pancetta", "doctor"]),
        ["doctor"]
    );
}
#[test]
fn completions_rejects_unknown_shells_and_run_only_flags() {
    let scratch = Scratch::new();
    for (args, expected) in [
        (
            vec!["completions", "fish"],
            "[possible values: zsh, bash, powershell]",
        ),
        (vec!["completions"], "<SHELL>"),
        (
            vec!["completions", "zsh", "--wav", "x"],
            "--wav applies only",
        ),
    ] {
        let out = scratch.command().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8(out.stderr).unwrap().contains(expected));
    }
}
#[test]
fn completions_tolerates_a_closed_stdout() {
    for shell in ["zsh", "bash", "powershell"] {
        let scratch = Scratch::new();
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = std::process::Command::new(assert_cmd::cargo::cargo_bin!("pancetta"))
            .args(["completions", shell])
            .env("HOME", scratch.home.path())
            .current_dir(scratch.cwd.path())
            .stdout(writer)
            .stderr(std::process::Stdio::piped())
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}");
        assert!(out.stderr.is_empty(), "{shell}");
    }
}
