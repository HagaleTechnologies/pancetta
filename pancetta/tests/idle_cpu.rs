//! PAN-583: an idle station must use a small fraction of one core. Before
//! the fix the autonomous task polled its bus inbox and yielded in a loop, so
//! the process kept one to two cores busy whether or not anything was
//! decoded. This guard starts the real binary headless with no audio, waits
//! for its one-time startup work to finish, lets it settle, and bounds the
//! CPU time (user plus system, not wall time) it uses over 10 s. CPU time of
//! an idle process does not grow with runner load, so the bound holds on a
//! busy CI host while a spinning build stays far above it.
//!
//! The ticket's Raspberry Pi 5 figure and the scenario's own 70 s replay
//! live in `docs/measurements/PAN-583-idle-cpu.md`.
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Whole-process CPU allowed over the measured window. The fixed build idles
/// near 0.2 s; the spinning build used about 15 s.
const MAX_CPU_SECONDS: f64 = 2.0;
const MEASURE: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_secs(3);
/// Startup, including the hardware-tier probe, must finish within this.
const STARTUP: Duration = Duration::from_secs(120);

/// Each line ends the startup hardware-tier decision (`coordinator/tier.rs`).
/// The scratch data directory has no `tier_cache.json`, so on a host whose
/// 1-minute load is at or below its core count pancetta measures its tier
/// at startup: 11 decodes of a busy window on a blocking thread. That is
/// several seconds of CPU, and it ends after `Entering main application
/// loop`; on a 4-vCPU CI runner it overlapped the measured window, which
/// then read 4.36 s. A loaded host defers the probe instead. The window
/// measures the station after this one-time work, whichever way it went.
const TIER_SETTLED: [&str; 4] = [
    "tier: cache hit",
    "tier probe deferred",
    "tier probe: applied",
    "tier probe: failed",
];

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Also reap on assertion failure or a startup/shutdown timeout.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// User plus system CPU seconds of `pid` so far, from `/proc/<pid>/stat`.
fn cpu_seconds(pid: u32) -> f64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // The command name in field 2 may hold spaces; fields after the last
    // `)` start at field 3, so utime and stime (fields 14 and 15) are the
    // 12th and 13th there.
    let after_name = &stat[stat.rfind(')').unwrap() + 1..];
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    let utime: u64 = fields[11].parse().unwrap();
    let stime: u64 = fields[12].parse().unwrap();
    // SAFETY: sysconf only reads a system constant; it has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    assert!(ticks > 0, "sysconf(_SC_CLK_TCK) failed");
    (utime + stime) as f64 / ticks as f64
}

#[test]
fn an_idle_headless_station_uses_a_small_fraction_of_one_core() {
    let scratch = tempfile::tempdir().unwrap();
    // The config sits in its own directory: the config watcher reloads on
    // any write beside it, and the captured output is written all the time.
    let config_dir = scratch.path().join("cfg");
    fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("pancetta.toml");
    fs::write(
        &config,
        "[station]\ncallsign = \"K5ARH\"\ngrid_square = \"EM12\"\n",
    )
    .unwrap();
    // Regular files cannot fill a pipe and stall the child.
    let output_path = scratch.path().join("output.log");
    let output = File::create(&output_path).unwrap();
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("pancetta"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("PANCETTA_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(scratch.path())
        .env("HOME", scratch.path())
        .env("USERPROFILE", scratch.path())
        .env("XDG_CONFIG_HOME", scratch.path().join(".config"))
        .env("XDG_DATA_HOME", scratch.path().join(".local/share"))
        .env("XDG_CACHE_HOME", scratch.path().join(".cache"))
        .env("RUST_LOG", "info")
        .arg("--config")
        .arg(&config)
        .arg("--data-dir")
        .arg(scratch.path().join("data"))
        .args(["--headless", "--no-audio"])
        .stdin(Stdio::null())
        .stdout(output.try_clone().unwrap())
        .stderr(output);
    let read_logs = || fs::read_to_string(&output_path).unwrap_or_default();

    let mut child = ChildGuard(command.spawn().unwrap());
    let pid = child.0.id();
    let startup_deadline = Instant::now() + STARTUP;
    loop {
        let logs = read_logs();
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "child exited before readiness:\n{logs}"
        );
        let main_loop = logs.contains("Entering main application loop");
        let tier_settled = TIER_SETTLED.iter().any(|line| logs.contains(line));
        if main_loop && tier_settled {
            break;
        }
        assert!(
            Instant::now() < startup_deadline,
            "startup timeout (main loop entered: {main_loop}, tier decision \
             settled: {tier_settled}):\n{logs}"
        );
        thread::sleep(Duration::from_millis(20));
    }

    thread::sleep(SETTLE);
    let cpu_before = cpu_seconds(pid);
    let started = Instant::now();
    thread::sleep(MEASURE);
    let cpu = cpu_seconds(pid) - cpu_before;
    let wall = started.elapsed().as_secs_f64();
    let cores = cpu / wall;

    let raw_pid = libc::pid_t::try_from(pid).unwrap();
    // SAFETY: this is our live, unreaped child PID, never a process group.
    assert_eq!(unsafe { libc::kill(raw_pid, libc::SIGINT) }, 0);

    eprintln!("idle station: {cpu:.2} s CPU in {wall:.1} s ({cores:.3} cores)");
    assert!(
        cpu <= MAX_CPU_SECONDS,
        "an idle station used {cpu:.2} s of CPU in {wall:.1} s ({cores:.3} cores); \
         the bound is {MAX_CPU_SECONDS} s"
    );
    let status = wait_for_exit(&mut child.0, Duration::from_secs(30));
    assert_eq!(
        status.and_then(|s| s.code()),
        Some(0),
        "{status:?}:\n{}",
        read_logs()
    );
}
