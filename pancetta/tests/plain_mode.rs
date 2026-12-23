//! PAN-571: `pancetta --plain`, the line-by-line front end for screen-reader
//! operators, run as the real binary with a scripted stdin and a captured
//! stdout. The station runs with `--no-audio` and no rig.

use assert_cmd::Command;
use predicates::prelude::*;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;

const BANNER: &str = "pancetta plain mode. Type help for the list of commands.";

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
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("PANCETTA_") {
                cmd.env_remove(key);
            }
        }
        cmd.env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env("XDG_DATA_HOME", self.home.path().join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.path().join(".cache"))
            .env_remove("RUST_LOG")
            .current_dir(self.cwd.path())
            .timeout(Duration::from_secs(60));
        cmd
    }

    /// A receive-only station: a callsign and grid, and no rig.
    fn write_config(&self) -> PathBuf {
        let path = self.cwd.path().join("station.toml");
        std::fs::write(
            &path,
            "[station]\ncallsign = \"K5ARH\"\ngrid_square = \"EM12\"\n\
             [rig.interface]\nenabled = false\n",
        )
        .unwrap();
        path
    }
}

/// Every byte is printable ASCII or a newline: no escape codes, no carriage
/// return that would overwrite a line, no BEL, no UTF-8 glyphs.
fn assert_plain_ascii(stdout: &[u8]) {
    if let Some((at, byte)) = stdout
        .iter()
        .enumerate()
        .find(|(_, b)| !(0x20..=0x7E).contains(*b) && **b != b'\n')
    {
        panic!(
            "byte {byte:#04x} at offset {at} is not printable ASCII:\n{}",
            String::from_utf8_lossy(stdout)
        );
    }
}

#[test]
fn plain_help_and_status_then_eof_exit_zero_with_ascii_only_stdout() {
    let scratch = Scratch::new();
    let config = scratch.write_config();
    let output = scratch
        .command()
        .arg("--config")
        .arg(&config)
        .args(["--plain", "--no-audio"])
        // `write_stdin` closes stdin after these lines: end of input.
        .write_stdin("help\nstatus\n")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<&str> = stdout.lines().collect();
    for expected in [
        BANNER,
        "help: read this list.",
        "end of input",
        "transmit stopped",
        "exiting",
    ] {
        assert!(
            lines.contains(&expected),
            "missing line {expected:?}:\n{stdout}"
        );
    }
    assert!(
        lines.iter().any(|l| l.starts_with("band ")),
        "no band line:\n{stdout}"
    );
    let eof = lines.iter().position(|l| *l == "end of input").unwrap();
    assert_eq!(
        &lines[eof..eof + 2],
        ["end of input", "transmit stopped"],
        "{stdout}"
    );
    assert!(
        lines[eof + 2..].contains(&"exiting"),
        "no exiting after end of input:\n{stdout}"
    );
    assert_plain_ascii(&output.stdout);
}

#[test]
fn plain_conflicts_with_headless_and_wav() {
    for args in [
        vec!["--plain", "--headless"],
        vec!["--headless", "--plain"],
        vec!["--plain", "--wav", "x.wav"],
        vec!["run", "--plain", "--headless"],
    ] {
        Scratch::new()
            .command()
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("--plain"));
    }
}

/// The stdin reader is a detached thread: a station whose stdin stays open
/// (a terminal nobody types into) still exits on SIGTERM.
#[cfg(unix)]
#[test]
fn plain_exits_on_sigterm_while_stdin_stays_open() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Instant;

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let scratch = Scratch::new();
    let config = scratch.write_config();
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin!("pancetta"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("PANCETTA_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", scratch.home.path())
        .env("USERPROFILE", scratch.home.path())
        .env("XDG_CONFIG_HOME", scratch.home.path().join(".config"))
        .env("XDG_DATA_HOME", scratch.home.path().join(".local/share"))
        .env("XDG_CACHE_HOME", scratch.home.path().join(".cache"))
        .env_remove("RUST_LOG")
        .current_dir(scratch.cwd.path())
        .arg("--config")
        .arg(&config)
        .args(["--plain", "--no-audio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = ChildGuard(command.spawn().unwrap());
    // Held open (never written, never closed) until the child is reaped.
    let _stdin = child.0.stdin.take().unwrap();
    let stdout = child.0.stdout.take().unwrap();

    // Drain stdout on a thread so a full pipe never stalls the child.
    let (banner_tx, banner_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line == BANNER {
                let _ = banner_tx.send(());
            }
            seen.push(line);
        }
        seen
    });
    banner_rx
        .recv_timeout(Duration::from_secs(45))
        .expect("the plain front end never printed its banner");

    let pid = libc::pid_t::try_from(child.0.id()).unwrap();
    // SAFETY: this is our live, unreaped child PID, never a process group.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        status.and_then(|s| s.code()),
        Some(0),
        "SIGTERM with stdin open must exit 0 within 10 s: {status:?}"
    );
    let lines = reader.join().unwrap();
    assert!(lines.iter().any(|l| l == "exiting"), "{lines:#?}");
}
