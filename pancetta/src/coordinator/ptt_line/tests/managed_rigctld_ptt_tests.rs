//! PAN-476: `cm108`, `serial_dtr` and `serial_rts` on the CAT port key
//! through the rigctld pancetta spawns with `-P`/`-p`, and refuse key-downs
//! when the rigctld pancetta talks to is not that child.
//!
//! The real Hamlib start spawns a stand-in `rigctld` (a shell script on
//! `PATH` that records its argv), and a fake daemon binds `RIGCTLD_PORT`
//! only once that script ran, so the start's presence probe finds nothing.
//! Every test changes `PATH`, `RIGCTLD_PORT` and `RIGCTLD_HOST`, so each runs
//! its body in a child process of the test binary.

use super::ptt_line_tests::{FakeLines, LineEvent};
use super::*;
use crate::coordinator::ApplicationCoordinator;
use crate::message_bus::{ComponentId, ComponentMessage, MessageType, TxOrigin};
use pancetta_config::Config;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

const CHILD: &str = "PAN476_MANAGED_RIGCTLD_CHILD";
const CAT: &str = "/dev/ttyUSB0";

/// In the parent, re-run test `name` in a child process with [`CHILD`] set,
/// assert it passed, and return `true` (the caller returns). In the child,
/// return `false` so the caller runs the body.
fn ran_in_child(name: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("coordinator::ptt_line::managed_rigctld_ptt_tests::{name}"),
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

/// A stand-in `rigctld` on `PATH` that appends its argv to `args_file` and
/// sleeps, plus a free `RIGCTLD_PORT` on 127.0.0.1.
struct StandIn {
    _dir: tempfile::TempDir,
    args_file: PathBuf,
    port: u16,
}

impl StandIn {
    fn install() -> Self {
        Self::install_running("exec sleep 120")
    }

    /// PAN-541: a stand-in that records its argv, then runs `tail` (a shell
    /// line), so a test can choose when the managed child exits.
    fn install_running(tail: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("rigctld");
        let args_file = dir.path().join("args");
        std::fs::write(
            &shim,
            format!("#!/bin/sh\necho \"$@\" >> \"$PAN476_ARGS_FILE\"\n{tail}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut paths = vec![dir.path().to_path_buf()];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        std::env::set_var("PAN476_ARGS_FILE", &args_file);
        std::env::remove_var("PANCETTA_MOCK_RIG");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        std::env::set_var("RIGCTLD_PORT", port.to_string());
        std::env::set_var("RIGCTLD_HOST", "127.0.0.1");
        Self {
            _dir: dir,
            args_file,
            port,
        }
    }

    /// One line per spawn of the stand-in.
    fn spawns(&self) -> Vec<String> {
        std::fs::read_to_string(&self.args_file)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// A fake rigctld: answers the reads the Hamlib loop and TX worker make and
/// records every command.
#[derive(Clone, Default)]
struct FakeRigctld {
    commands: Arc<Mutex<Vec<String>>>,
    keyed: Arc<AtomicBool>,
    /// PAN-540: answer the first `f` ever received with `RPRT -5` (the rig
    /// was off when pancetta started).
    rig_off_first_f: Arc<AtomicBool>,
}

impl FakeRigctld {
    /// Binds `port` once the stand-in wrote `args_file`, then serves. Runs
    /// `on_spawn` first, at the moment the stand-in is seen to have run.
    fn after_spawn(
        args_file: PathBuf,
        port: u16,
        on_spawn: impl FnOnce() + Send + 'static,
    ) -> Self {
        let fake = Self::default();
        let server = fake.clone();
        std::thread::spawn(move || {
            while !std::fs::read_to_string(&args_file).is_ok_and(|s| s.ends_with('\n')) {
                std::thread::sleep(Duration::from_millis(5));
            }
            on_spawn();
            let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            server.serve(listener);
        });
        fake
    }

    /// Binds `port` at once: a rigctld pancetta did not start.
    fn listening_now(port: u16) -> Self {
        let fake = Self::default();
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let server = fake.clone();
        std::thread::spawn(move || server.serve(listener));
        fake
    }

    fn serve(&self, listener: std::net::TcpListener) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let server = self.clone();
            std::thread::spawn(move || server.connection(stream));
        }
    }

    fn connection(&self, stream: std::net::TcpStream) {
        let mut writer = stream.try_clone().unwrap();
        let reader = std::io::BufReader::new(stream);
        for line in reader.lines() {
            let Ok(line) = line else { return };
            let reply = self.reply(&line);
            if writer.write_all(reply.as_bytes()).is_err() {
                return;
            }
        }
    }

    /// Records `line` as a command and returns the daemon's reply.
    fn reply(&self, line: &str) -> String {
        let command = line.trim().to_string();
        self.commands.lock().unwrap().push(command.clone());
        let keyed = if self.keyed.load(Ordering::Acquire) {
            "1"
        } else {
            "0"
        };
        match command.as_str() {
            "f" if self.rig_off_first_f.swap(false, Ordering::AcqRel) => "RPRT -5\n".to_string(),
            "f" | "i" => "14074000\n".to_string(),
            "s" => "0\nVFOA\n".to_string(),
            "m" | "\\get_mode" => "PKTUSB\n3000\n".to_string(),
            "v" | "\\get_vfo" => "VFOA\n".to_string(),
            "\\get_level STRENGTH" | "l STRENGTH" => "-20\n".to_string(),
            "T 1" => {
                self.keyed.store(true, Ordering::Release);
                "RPRT 0\n".to_string()
            }
            "T 0" => {
                self.keyed.store(false, Ordering::Release);
                "RPRT 0\n".to_string()
            }
            c if c == "t" || c.starts_with("\\get_ptt") => format!("{keyed}\n"),
            _ => "RPRT -11\n".to_string(),
        }
    }

    /// PAN-611: binds `port` once the stand-in has run, and serves until
    /// the returned flag is set; then the listener and every connection
    /// close, as when the real rigctld process dies.
    fn after_spawn_until_stopped(args_file: PathBuf, port: u16) -> (Self, Arc<AtomicBool>) {
        let fake = Self::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (server, stopped) = (fake.clone(), stop.clone());
        std::thread::spawn(move || {
            while !std::fs::read_to_string(&args_file).is_ok_and(|s| s.ends_with('\n')) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            listener.set_nonblocking(true).unwrap();
            while !stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (server, stopped) = (server.clone(), stopped.clone());
                        std::thread::spawn(move || server.connection_until(stream, &stopped));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        (fake, stop)
    }

    fn connection_until(&self, stream: std::net::TcpStream, stop: &AtomicBool) {
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        while !stop.load(Ordering::Acquire) {
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) if line.ends_with('\n') => {
                    let reply = self.reply(&line);
                    line.clear();
                    if writer.write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return,
            }
        }
    }

    /// Every `T 1`/`T 0` received, in order.
    fn ptt_commands(&self) -> Vec<String> {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == "T 1" || *c == "T 0")
            .cloned()
            .collect()
    }

    fn key_downs(&self) -> usize {
        self.ptt_commands().iter().filter(|c| *c == "T 1").count()
    }

    /// Waits until `ptt_commands()` has more than `seen` entries and the
    /// newest is `command`; returns when it was seen.
    async fn wait_for(&self, command: &str, seen: usize, budget: Duration) -> Instant {
        let deadline = Instant::now() + budget;
        loop {
            let commands = self.ptt_commands();
            if commands.len() > seen && commands[seen..].iter().any(|c| c == command) {
                return Instant::now();
            }
            assert!(
                Instant::now() < deadline,
                "expected {command} after {seen} PTT commands, got {commands:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn config_with(method: PttMethod, device: Option<&str>) -> Config {
    let mut config = Config::default();
    config.rig.interface.enabled = true;
    config.rig.model = "IC-7300".into();
    config.rig.interface.port = CAT.into();
    config.rig.ptt.method = method;
    config.rig.ptt.device = device.map(str::to_string);
    config
}

async fn new_coordinator(config: Config, scratch: &Path) -> ApplicationCoordinator {
    ApplicationCoordinator::new(
        config,
        None,
        true,
        true,
        None,
        None,
        None,
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        scratch.join("config.toml"),
        true,
        Some(scratch.to_path_buf()),
    )
    .await
    .unwrap()
}

type TuiRx = crossbeam_channel::Receiver<ComponentMessage>;

/// Starts the Hamlib component and waits for its command loop. Returns how
/// long `start_hamlib_component` itself took.
async fn start_hamlib(c: &mut ApplicationCoordinator) -> Duration {
    let started_at = Instant::now();
    c.start_hamlib_component().await.unwrap();
    let start_took = started_at.elapsed();
    wait_for_command_loop(c).await;
    start_took
}

async fn wait_for_command_loop(c: &ApplicationCoordinator) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !c.hamlib_command_loop_ready.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "Hamlib command loop ready");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Every Hamlib rig error the TUI channel has received so far.
fn rig_errors(tui: &TuiRx) -> Vec<String> {
    let mut errors = Vec::new();
    while let Ok(message) = tui.try_recv() {
        if let MessageType::Error {
            component_id: ComponentId::Hamlib,
            error_message,
            ..
        } = message.message_type
        {
            errors.push(error_message);
        }
    }
    errors
}

fn assert_no_ptt_error(errors: &[String]) {
    assert!(
        !errors
            .iter()
            .any(|e| e.starts_with("PTT:") || e.starts_with("Serial PTT:")),
        "no PTT rig error expected, got {errors:?}"
    );
}

fn manual_ptt(c: &ApplicationCoordinator, on: bool) {
    let outcome =
        crate::coordinator::tx::send_ptt_command(&c.message_bus, ComponentId::Tui, on, || true);
    assert_eq!(outcome, crate::message_bus::SendIfOutcome::Enqueued);
}

/// The argv the managed spawn must use for `ptt`.
fn expected_argv(port: u16, ptt: &str) -> String {
    format!("-m 3073 -r {CAT} -s 9600 -t {port} -T 127.0.0.1 {ptt}")
}

/// A started station whose managed rigctld is the stand-in, for `config`.
async fn started(
    config: Config,
    scratch: &Path,
) -> (ApplicationCoordinator, StandIn, FakeRigctld, TuiRx) {
    let (c, stand_in, fake, tui, _start_took) = started_binding_after(config, scratch, None).await;
    (c, stand_in, fake, tui)
}

/// [`started`], with the fake daemon binding `bind_delay` after the stand-in
/// ran, plus how long `start_hamlib_component` took.
async fn started_binding_after(
    config: Config,
    scratch: &Path,
    bind_delay: Option<Duration>,
) -> (
    ApplicationCoordinator,
    StandIn,
    FakeRigctld,
    TuiRx,
    Duration,
) {
    let stand_in = StandIn::install();
    let fake = FakeRigctld::after_spawn(stand_in.args_file.clone(), stand_in.port, move || {
        if let Some(delay) = bind_delay {
            std::thread::sleep(delay);
        }
    });
    let mut c = new_coordinator(config, scratch).await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    let start_took = start_hamlib(&mut c).await;
    (c, stand_in, fake, tui, start_took)
}

/// Waits for the TX worker's startup gates after Hamlib publishes command
/// loop readiness. The worker consumes a request it refuses and never retries it.
async fn wait_until_tx_unmuted(c: &ApplicationCoordinator) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let reason = crate::coordinator::tx::tx_hard_mute_reason(
            &c.tx_policy,
            &c.tx_restart_inhibit,
            &c.hamlib_command_loop_ready,
            &c.hamlib_pending_frequency,
            &c.hamlib_pending_split,
            &c.hamlib_command_in_flight,
            &c.rig_conn_state,
            &c.audio_output_alive,
            &c.message_bus.receive_gain,
            &c.message_bus.data_mode,
            &c.message_bus.rig_control_off,
        );
        let Some(reason) = reason else {
            return;
        };
        assert!(
            Instant::now() < deadline,
            "TX still hard-muted before the frame: {reason}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A manual key-down and unkey send `T 1` then `T 0`.
async fn manual_key_cycle(c: &ApplicationCoordinator, fake: &FakeRigctld) {
    let seen = fake.ptt_commands().len();
    manual_ptt(c, true);
    fake.wait_for("T 1", seen, Duration::from_secs(5)).await;
    let seen = fake.ptt_commands().len();
    manual_ptt(c, false);
    fake.wait_for("T 0", seen, Duration::from_secs(5)).await;
}

#[tokio::test]
async fn cm108_frame_keys_through_managed_rigctld() {
    if ran_in_child("cm108_frame_keys_through_managed_rigctld") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let config = config_with(PttMethod::Cm108, Some("/dev/hidraw0"));
    let (mut c, stand_in, fake, tui) = started(config, scratch.path()).await;
    assert_eq!(
        stand_in.spawns(),
        [expected_argv(stand_in.port, "-P CM108 -p /dev/hidraw0")]
    );
    assert!(!c.ptt_line.has_device(), "pancetta opens no PTT device");

    for component in [
        ComponentId::Autonomous,
        ComponentId::Qso,
        ComponentId::Audio,
    ] {
        c.message_bus
            .get_or_create_channel(component)
            .await
            .unwrap();
    }
    c.start_transmitter_component().await.unwrap();
    wait_until_tx_unmuted(&c).await;
    let before = fake.ptt_commands().len();
    assert_eq!(fake.key_downs(), 0, "no key-down before the frame");
    c.message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: None,
                message_text: "CQ N0CALL FN20".into(),
                frequency_offset: 1500.0,
                qso_id: None,
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();

    let keyed_at = fake.wait_for("T 1", before, Duration::from_secs(45)).await;
    let after_key = fake.ptt_commands().len();
    let unkeyed_at = fake
        .wait_for("T 0", after_key, Duration::from_secs(30))
        .await;
    let held = unkeyed_at - keyed_at;
    assert!(
        held >= Duration::from_secs(12),
        "the frame must hold PTT for the 12.64 s FT8 frame, held {held:?}"
    );
    assert_eq!(fake.key_downs(), 1, "one key-down for one frame");
    assert_no_ptt_error(&rig_errors(&tui));
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn serial_dtr_starts_unkeyed_and_keys_through_managed_rigctld() {
    if ran_in_child("serial_dtr_starts_unkeyed_and_keys_through_managed_rigctld") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let config = config_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1"));
    let (c, stand_in, fake, tui, start_took) =
        started_binding_after(config, scratch.path(), None).await;
    // PAN-541: a daemon that listens by the first probe after the 2 s settle
    // never waits out the 8 s bind budget (that would take at least 10 s);
    // the bound leaves room for the initial CAT reads on a loaded runner.
    assert!(
        start_took < Duration::from_secs(7),
        "a listening managed rigctld must not wait out the bind budget, start took {start_took:?}"
    );
    let spawns = stand_in.spawns();
    assert_eq!(spawns.len(), 1, "{spawns:?}");
    assert!(spawns[0].ends_with("-P DTR -p /dev/ttyUSB1"), "{spawns:?}");
    assert!(
        !c.ptt_line.has_device(),
        "pancetta opens no PTT port of its own; only rigctld opens it"
    );
    fake.wait_for("T 0", 0, Duration::from_secs(5)).await;
    assert_eq!(
        fake.key_downs(),
        0,
        "startup never keys: {:?}",
        fake.ptt_commands()
    );
    manual_key_cycle(&c, &fake).await;
    assert_eq!(fake.key_downs(), 1);
    assert_no_ptt_error(&rig_errors(&tui));
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn shared_port_serial_rts_keys_through_managed_rigctld() {
    if ran_in_child("shared_port_serial_rts_keys_through_managed_rigctld") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let config = config_with(PttMethod::SerialRts, Some(CAT));
    assert!(config.validate().is_ok(), "{:?}", config.validate());
    let (c, stand_in, fake, tui) = started(config, scratch.path()).await;
    assert_eq!(
        stand_in.spawns(),
        [expected_argv(stand_in.port, "-P RTS -p /dev/ttyUSB0")]
    );
    assert!(!c.ptt_line.has_device(), "pancetta opens no PTT line");
    manual_key_cycle(&c, &fake).await;
    assert_no_ptt_error(&rig_errors(&tui));
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn existing_rigctld_refuses_rigctld_keyed_ptt() {
    if ran_in_child("existing_rigctld_refuses_rigctld_keyed_ptt") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let fake = FakeRigctld::listening_now(stand_in.port);
    let mut c = new_coordinator(
        config_with(PttMethod::Cm108, Some("/dev/hidraw0")),
        scratch.path(),
    )
    .await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    start_hamlib(&mut c).await;
    assert!(stand_in.spawns().is_empty(), "nothing is spawned");
    let errors = rig_errors(&tui);
    let expected = format!(
        "PTT: rig.ptt.method = \"cm108\" keys through a rigctld that pancetta starts with -P \
         CM108 -p /dev/hidraw0, but the rigctld listening on 127.0.0.1:{} was not started that \
         way by this pancetta. TX will not key. Stop that rigctld and restart pancetta, or set \
         rig.ptt.method = \"cat\" to key through that rigctld's own PTT settings.",
        stand_in.port
    );
    assert!(errors.contains(&expected), "{errors:?}");

    manual_ptt(&c, true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        fake.key_downs(),
        0,
        "a refused key-down sends nothing: {:?}",
        fake.ptt_commands()
    );
    let seen = fake.ptt_commands().len();
    manual_ptt(&c, false);
    fake.wait_for("T 0", seen, Duration::from_secs(5)).await;
    assert_eq!(fake.key_downs(), 0);
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn hamlib_restart_keeps_keying_through_the_live_managed_rigctld() {
    if ran_in_child("hamlib_restart_keeps_keying_through_the_live_managed_rigctld") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let config = config_with(PttMethod::Cm108, Some("/dev/hidraw0"));
    let (mut c, stand_in, fake, tui) = started(config, scratch.path()).await;
    manual_key_cycle(&c, &fake).await;
    assert_no_ptt_error(&rig_errors(&tui));

    // The supervisor restart path: Hamlib is restarted by calling
    // `start_hamlib_component` again while the managed child is alive.
    c.teardown_hamlib().await;
    start_hamlib(&mut c).await;
    assert_eq!(stand_in.spawns().len(), 1, "the live child is reused");
    assert_no_ptt_error(&rig_errors(&tui));
    let key_downs = fake.key_downs();
    manual_key_cycle(&c, &fake).await;
    assert_eq!(fake.key_downs(), key_downs + 1, "still keys with T 1");
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn switching_the_line_device_to_dtr_releases_it_before_rigctld_spawns() {
    if ran_in_child("switching_the_line_device_to_dtr_releases_it_before_rigctld_spawns") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let lines = FakeLines::default();
    let snapshot: Arc<Mutex<Option<Vec<LineEvent>>>> = Arc::default();
    let fake = {
        let lines = lines.clone();
        let snapshot = snapshot.clone();
        FakeRigctld::after_spawn(stand_in.args_file.clone(), stand_in.port, move || {
            *snapshot.lock().unwrap() = Some(lines.events());
        })
    };
    let mut c = new_coordinator(
        config_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1")),
        scratch.path(),
    )
    .await;
    // As after a `serial_rts` start on /dev/ttyUSB1: pancetta holds the port.
    c.ptt_line = lines.line();
    c.ptt_line
        .configure(Some("/dev/ttyUSB1".into()), CAT)
        .await
        .unwrap();
    assert!(c.ptt_line.has_device());
    start_hamlib(&mut c).await;
    let seen = snapshot.lock().unwrap().clone().expect("the stand-in ran");
    assert!(
        seen.contains(&LineEvent::Close("/dev/ttyUSB1".into())),
        "pancetta's line must close before rigctld spawns: {seen:?}"
    );
    assert!(!c.ptt_line.has_device());
    manual_key_cycle(&c, &fake).await;
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn reconnect_after_managed_child_exit_refuses_key_down_and_allows_unkey() {
    use pancetta_hamlib::{PttState, Vfo};

    if ran_in_child("reconnect_after_managed_child_exit_refuses_key_down_and_allows_unkey") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let config = config_with(PttMethod::Cm108, Some("/dev/hidraw0"));
    let (c, _stand_in, fake, _tui) = started(config, scratch.path()).await;
    manual_key_cycle(&c, &fake).await;

    // The TCP stand-in is independent of the spawned process. Once the
    // child is reaped, a new socket to this endpoint is a foreign connection.
    {
        let mut child = c.rigctld_process.as_ref().unwrap().lock().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let rig = c.rig_handle.as_ref().unwrap();
    rig.disconnect().await.unwrap();
    rig.connect().await.unwrap();

    let seen = fake.ptt_commands().len();
    let key_down = rig.set_ptt(Vfo::Current, PttState::On).await;
    rig.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    let commands = fake.ptt_commands();
    c.shutdown().await.unwrap();
    assert!(
        key_down.is_err(),
        "the replacement connection accepted key-down"
    );
    assert_eq!(&commands[seen..], ["T 0"]);
}

/// PAN-540: the radio was off at start, so the client's first verification
/// of the managed rigctld fails. The poll loop's redial reaches the same live
/// child, so CAT recovers and key-down works again without a restart.
#[tokio::test]
async fn redial_to_the_live_managed_rigctld_regains_key_down() {
    if ran_in_child("redial_to_the_live_managed_rigctld_regains_key_down") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let fake = FakeRigctld::after_spawn(stand_in.args_file.clone(), stand_in.port, || {});
    fake.rig_off_first_f.store(true, Ordering::Release);
    let config = config_with(PttMethod::Cm108, Some("/dev/hidraw0"));
    let mut c = new_coordinator(config, scratch.path()).await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    start_hamlib(&mut c).await;

    let connected = crate::coordinator::hamlib::RigConnState::Connected.as_u8();
    let deadline = Instant::now() + Duration::from_secs(40);
    while c.rig_conn_state.load(Ordering::Acquire) != connected {
        assert!(
            Instant::now() < deadline,
            "CAT never came back after the redial"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !fake.rig_off_first_f.load(Ordering::Acquire),
        "the first verification was answered RPRT -5"
    );
    wait_until_tx_unmuted(&c).await;
    manual_key_cycle(&c, &fake).await;
    assert_no_ptt_error(&rig_errors(&tui));
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_rts_release_blocks_managed_spawn_and_keeps_unkey_path() {
    use pancetta_hamlib::{PttState, Vfo};

    if ran_in_child("failed_rts_release_blocks_managed_spawn_and_keeps_unkey_path") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let lines = FakeLines::default();
    let mut c = new_coordinator(
        config_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1")),
        scratch.path(),
    )
    .await;
    c.ptt_line = lines.line();
    c.ptt_line
        .configure(Some("/dev/ttyUSB1".into()), CAT)
        .await
        .unwrap();
    c.ptt_line.set(true).await.unwrap();
    lines.fail_writes.store(1, Ordering::Release);
    lines.fail_opens.store(1, Ordering::Release);
    c.start_hamlib_component().await.unwrap();

    let spawned = c.rigctld_process.is_some();
    let _fake = FakeRigctld::listening_now(stand_in.port);
    let rig = c.rig_handle.as_ref().unwrap();
    rig.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    assert!(
        !c.ptt_line.has_device(),
        "an unkey applies the pending release"
    );
    c.shutdown().await.unwrap();
    assert!(!spawned, "rigctld started before RTS was confirmed low");
    assert!(stand_in.spawns().is_empty());
}

#[tokio::test]
async fn failed_rts_release_under_cat_still_starts_rigctld() {
    use pancetta_hamlib::{PttState, Vfo};

    if ran_in_child("failed_rts_release_under_cat_still_starts_rigctld") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let fake = FakeRigctld::after_spawn(stand_in.args_file.clone(), stand_in.port, || {});
    let lines = FakeLines::default();
    let mut c = new_coordinator(config_with(PttMethod::Cat, None), scratch.path()).await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    c.ptt_line = lines.line();
    c.ptt_line
        .configure(Some("/dev/ttyUSB1".into()), CAT)
        .await
        .unwrap();
    c.ptt_line.set(true).await.unwrap();
    lines.fail_writes.store(1, Ordering::Release);
    lines.fail_opens.store(2, Ordering::Release);
    c.start_hamlib_component().await.unwrap();
    assert_eq!(
        stand_in.spawns(),
        [expected_argv(stand_in.port, "").trim_end()]
    );
    let errors = rig_errors(&tui);
    assert!(
        errors.iter().any(|error| error
            .ends_with("TX keys with the new PTT settings once that line is confirmed low.")),
        "{errors:?}"
    );
    let rig = c.rig_handle.as_ref().unwrap();
    assert!(rig.set_ptt(Vfo::Current, PttState::On).await.is_err());
    assert_eq!(fake.key_downs(), 0);
    rig.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    assert!(!c.ptt_line.has_device());
    rig.set_ptt(Vfo::Current, PttState::On).await.unwrap();
    assert_eq!(fake.key_downs(), 1);
    rig.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_rts_release_defers_managed_spawn_until_the_line_is_low() {
    use pancetta_hamlib::{PttState, Vfo};

    if ran_in_child("failed_rts_release_defers_managed_spawn_until_the_line_is_low") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let lines = FakeLines::default();
    let mut c = new_coordinator(
        config_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1")),
        scratch.path(),
    )
    .await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    c.ptt_line = lines.line();
    c.ptt_line
        .configure(Some("/dev/ttyUSB1".into()), CAT)
        .await
        .unwrap();
    c.ptt_line.set(true).await.unwrap();
    lines.fail_writes.store(1, Ordering::Release);
    lines.fail_opens.store(1, Ordering::Release);
    c.start_hamlib_component().await.unwrap();
    assert!(c.rigctld_start_deferred);
    assert!(stand_in.spawns().is_empty());
    assert!(rig_errors(&tui).iter().any(|error| error.ends_with(
        "Managed rigctld startup is blocked until the previous PTT line is confirmed low."
    )));
    c.start_deferred_rigctld().await;
    assert!(stand_in.spawns().is_empty());
    let rig = c.rig_handle.as_ref().unwrap();
    assert!(rig.set_ptt(Vfo::Current, PttState::On).await.is_err());
    let _ = rig.set_ptt(Vfo::Current, PttState::Off).await;
    assert!(!c.ptt_line.has_device());
    let fake = FakeRigctld::after_spawn(stand_in.args_file.clone(), stand_in.port, || {});
    c.start_deferred_rigctld().await;
    assert_eq!(
        stand_in.spawns(),
        [expected_argv(stand_in.port, "-P DTR -p /dev/ttyUSB1")]
    );
    assert!(!c.rigctld_start_deferred);
    assert_eq!(fake.key_downs(), 0);
    manual_key_cycle(&c, &fake).await;
    assert_eq!(fake.key_downs(), 1);
    c.start_deferred_rigctld().await;
    assert_eq!(stand_in.spawns().len(), 1);
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejected_cat_port_leaves_the_separate_rts_device_unopened() {
    if ran_in_child("rejected_cat_port_leaves_the_separate_rts_device_unopened") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let _stand_in = StandIn::install();
    let lines = FakeLines::default();
    let mut config = config_with(PttMethod::SerialRts, Some("/dev/ttyUSB1"));
    config.rig.interface.port = "/tmp/not-a-cat-port".into();
    let mut c = new_coordinator(config, scratch.path()).await;
    c.ptt_line = lines.line();
    c.start_hamlib_component().await.unwrap();
    let events = lines.events();
    c.shutdown().await.unwrap();
    assert!(
        events.is_empty(),
        "rejected CAT config touched RTS: {events:?}"
    );
}

/// The PAN-541 timeout refusal for `port` and a `wait`-long bind budget.
fn not_listening_error(port: u16, wait: &str) -> String {
    format!(
        "PTT: Managed rigctld was still not listening after {wait} at 127.0.0.1:{port}. TX will \
         not key. Check the rigctld log, then restart pancetta or reselect the rig."
    )
}

/// The PAN-476 refusal for a cm108 managed child that failed or exited.
const CM108_NOT_RUNNING: &str = "PTT: rig.ptt.method = \"cm108\" keys through a rigctld that \
                                 pancetta starts with -P CM108 -p /dev/hidraw0, but that rigctld \
                                 is not running (it failed to start or exited). TX will not key; \
                                 check the rigctld lines in the log and restart pancetta.";

#[tokio::test]
async fn managed_rigctld_that_binds_late_still_keys() {
    if ran_in_child("managed_rigctld_that_binds_late_still_keys") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let config = config_with(PttMethod::Cm108, Some("/dev/hidraw0"));
    // rigctld binds only after `rig_open()` returns: here 4 s after spawn,
    // past the 2 s settle, with healthy CAT replies once it listens.
    let (c, stand_in, fake, tui, start_took) =
        started_binding_after(config, scratch.path(), Some(Duration::from_secs(4))).await;
    assert_eq!(
        stand_in.spawns(),
        [expected_argv(stand_in.port, "-P CM108 -p /dev/hidraw0")]
    );
    assert!(
        start_took >= Duration::from_secs(4),
        "startup waited for the late bind, took {start_took:?}"
    );
    let errors = rig_errors(&tui);
    assert_no_ptt_error(&errors);
    manual_key_cycle(&c, &fake).await;
    assert_eq!(fake.key_downs(), 1, "{:?}", fake.ptt_commands());
    assert_no_ptt_error(&rig_errors(&tui));
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_rigctld_that_times_out_reports_not_listening() {
    if ran_in_child("managed_rigctld_that_times_out_reports_not_listening") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let mut c = new_coordinator(
        config_with(PttMethod::Cm108, Some("/dev/hidraw0")),
        scratch.path(),
    )
    .await;
    c.test_managed_rigctld_bind_wait = Some(Duration::from_secs(1));
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    c.start_hamlib_component().await.unwrap();
    assert!(
        c.rigctld_process.is_some(),
        "the managed child is still alive at the deadline"
    );
    let errors = rig_errors(&tui);
    assert!(
        errors.contains(&not_listening_error(stand_in.port, "1 s")),
        "{errors:?}"
    );
    assert!(
        !errors
            .iter()
            .any(|e| e.contains("failed to start or exited")),
        "a live child is not reported as exited: {errors:?}"
    );

    // The listener appears only after startup returned: CAT reaches it, but
    // key-down stays refused and the unkey still goes through.
    let fake = FakeRigctld::listening_now(stand_in.port);
    wait_for_command_loop(&c).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !fake.commands.lock().unwrap().iter().any(|cmd| cmd == "f") {
        assert!(Instant::now() < deadline, "CAT reached the late listener");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    manual_ptt(&c, true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        fake.key_downs(),
        0,
        "a refused key-down sends nothing: {:?}",
        fake.ptt_commands()
    );
    let seen = fake.ptt_commands().len();
    manual_ptt(&c, false);
    fake.wait_for("T 0", seen, Duration::from_secs(5)).await;
    assert_eq!(fake.key_downs(), 0);
    c.shutdown().await.unwrap();
}

#[tokio::test]
async fn managed_rigctld_that_exits_while_unbound_reports_not_running() {
    if ran_in_child("managed_rigctld_that_exits_while_unbound_reports_not_running") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    // Alive through the 2 s settle, gone 1 s into the 8 s bind budget,
    // never listening.
    let stand_in = StandIn::install_running("sleep 3\nexit 1");
    let mut c = new_coordinator(
        config_with(PttMethod::Cm108, Some("/dev/hidraw0")),
        scratch.path(),
    )
    .await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    let started_at = Instant::now();
    c.start_hamlib_component().await.unwrap();
    let start_took = started_at.elapsed();
    let errors = rig_errors(&tui);
    let child_cleared = c.rigctld_process.is_none();
    c.shutdown().await.unwrap();

    assert_eq!(stand_in.spawns().len(), 1);
    assert!(
        start_took < Duration::from_secs(7),
        "an exited child must not wait out the 8 s bind budget, start took {start_took:?}"
    );
    assert!(child_cleared, "the exited child's handle is cleared");
    assert!(errors.iter().any(|e| e == CM108_NOT_RUNNING), "{errors:?}");
    assert!(
        !errors.iter().any(|e| e.contains("still not listening")),
        "an exited child is not reported as slow: {errors:?}"
    );
}

/// PAN-541: a managed rigctld that starts listening during the last pause
/// before the bind deadline is found by the probe at the deadline. The
/// budget is shorter than one retry interval, so the wait makes two probes:
/// one at once and the last at the deadline. The port is bound from the start,
/// so no other test can take it, and listens only from the hook that runs after
/// the first probe fails (PAN-555). A timer would not do: Linux refuses a
/// connect to a bound socket at once, but macOS can leave it pending, and a
/// pending first probe finds a listener that came up later.
#[tokio::test]
async fn managed_rigctld_that_binds_in_the_final_pause_is_found() {
    use crate::coordinator::hamlib::ManagedRigctldBind;
    use std::sync::atomic::AtomicUsize;

    let scratch = tempfile::tempdir().unwrap();
    let mut c = new_coordinator(Config::default(), scratch.path()).await;
    let budget = Duration::from_millis(90);
    c.test_managed_rigctld_bind_wait = Some(budget);
    // A live stand-in child, so every liveness check answers "running".
    let child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    c.rigctld_process = Some(Arc::new(Mutex::new(child)));
    // Bound but not listening, so no probe connects before `listen`.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = socket.local_addr().unwrap().port();

    let started = Instant::now();
    let failed_probes = Arc::new(AtomicUsize::new(0));
    let failed_probes_in_hook = Arc::clone(&failed_probes);
    let listener = Arc::new(Mutex::new(None));
    let listener_in_hook = Arc::clone(&listener);
    let mut socket = Some(socket);
    c.test_managed_rigctld_after_failed_probe = Some(Box::new(move || {
        failed_probes_in_hook.fetch_add(1, Ordering::SeqCst);
        if let Some(socket) = socket.take() {
            *listener_in_hook.lock().unwrap() =
                Some((socket.listen(16).unwrap(), started.elapsed()));
        }
    }));
    let found = match c.wait_for_managed_rigctld(("127.0.0.1", port)).await {
        ManagedRigctldBind::Listening(_) => Ok(()),
        ManagedRigctldBind::NotListening(wait) => Err(format!("NotListening({wait:?})")),
        ManagedRigctldBind::Gone => Err("Gone".to_string()),
    };
    let waited = started.elapsed();
    let failed = failed_probes.load(Ordering::SeqCst);
    let child_kept = c.rigctld_process.is_some();
    drop(c);
    let (_listener, listening_after) = listener
        .lock()
        .unwrap()
        .take()
        .expect("the first failed probe starts the listener");

    assert!(
        listening_after < waited,
        "the listen lands before the probe that ended the wait: listening after \
         {listening_after:?}, wait ended after {waited:?}"
    );
    assert_eq!(
        found,
        Ok(()),
        "a listener up {listening_after:?} into a {budget:?} wait must be found"
    );
    assert_eq!(
        failed, 1,
        "only the first probe failed, so the probe at the deadline found the listener"
    );
    assert!(
        waited >= budget,
        "the probe at the deadline found the listener, not an earlier one: waited {waited:?}"
    );
    assert!(child_kept, "a live child keeps its handle");
}

// PAN-611: a managed rigctld that exits mid-session is respawned by the
// health tick's recovery check, through the supervised Hamlib restart.

/// PAN-611 log strings (the plan's D7 contract).
const RIGCTLD_EXIT_WARN: &str = "recovering rig control automatically";
const RIGCTLD_RECOVERED_INFO: &str =
    "Managed rigctld recovery complete — CAT restored, TX re-enabled";
const RIGCTLD_BUDGET_FAILED: &str =
    "restarted too many times — rig control failed, needs manual recovery";

/// Formatted log output at INFO and above, captured on this thread while the
/// returned guard lives.
#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogCapture {
    fn install() -> (Self, tracing::subscriber::DefaultGuard) {
        let capture = Self::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        (capture, tracing::subscriber::set_default(subscriber))
    }

    /// How many captured lines at `level` contain `needle`.
    fn count(&self, level: &str, needle: &str) -> usize {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| line.contains(level) && line.contains(needle))
            .count()
    }
}

/// Kill and reap the managed child in place, as a crash would leave it.
fn kill_managed_child(c: &ApplicationCoordinator) {
    let mut child = c.rigctld_process.as_ref().unwrap().lock().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
}

fn managed_child_running(c: &ApplicationCoordinator) -> bool {
    c.rigctld_process
        .as_deref()
        .is_some_and(super::managed_rigctld_running)
}

fn tx_muted(c: &ApplicationCoordinator) -> bool {
    crate::coordinator::tx::tx_hard_mute_reason(
        &c.tx_policy,
        &c.tx_restart_inhibit,
        &c.hamlib_command_loop_ready,
        &c.hamlib_pending_frequency,
        &c.hamlib_pending_split,
        &c.hamlib_command_in_flight,
        &c.rig_conn_state,
        &c.audio_output_alive,
        &c.message_bus.receive_gain,
        &c.message_bus.data_mode,
        &c.message_bus.rig_control_off,
    )
    .is_some()
}

async fn wait_for_cat_connected(c: &ApplicationCoordinator) {
    let connected = crate::coordinator::hamlib::RigConnState::Connected.as_u8();
    let deadline = Instant::now() + Duration::from_secs(45);
    while c.rig_conn_state.load(Ordering::Acquire) != connected {
        assert!(
            Instant::now() < deadline,
            "CAT polling never resumed against the new rigctld"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits for the poll loop to declare the link lost (`PollingFailed`).
async fn wait_for_cat_lost(c: &ApplicationCoordinator) {
    let failed = crate::coordinator::hamlib::RigConnState::PollingFailed.as_u8();
    let deadline = Instant::now() + Duration::from_secs(20);
    while c.rig_conn_state.load(Ordering::Acquire) != failed {
        assert!(Instant::now() < deadline, "the lost link was never noticed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A fake daemon that binds `port` only once the stand-in has run `spawns`
/// times, so the start probe of that spawn finds nothing listening.
fn fake_after_spawn_number(stand_in: &StandIn, spawns: usize) -> FakeRigctld {
    let fake = FakeRigctld::default();
    let server = fake.clone();
    let args_file = stand_in.args_file.clone();
    let port = stand_in.port;
    std::thread::spawn(move || {
        while std::fs::read_to_string(&args_file)
            .unwrap_or_default()
            .lines()
            .count()
            < spawns
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        server.serve(listener);
    });
    fake
}

/// Error-level diagnostics the TUI channel has received so far.
fn error_diagnostics(tui: &TuiRx) -> Vec<String> {
    let mut texts = Vec::new();
    while let Ok(message) = tui.try_recv() {
        if let MessageType::DiagnosticEvent {
            level: pancetta_core::DiagnosticLevel::Error,
            text,
            ..
        } = message.message_type
        {
            texts.push(text);
        }
    }
    texts
}

/// AC1-AC3: the managed child dies while idle; one recovery check spawns a
/// new rigctld, CAT polling resumes against it, the TX mute clears and a
/// key-down reaches the rig, with no operator input. One WARN names the
/// exit, one INFO names the recovery.
#[tokio::test]
async fn dead_managed_rigctld_respawns_and_cat_polling_resumes_without_operator_input() {
    if ran_in_child("dead_managed_rigctld_respawns_and_cat_polling_resumes_without_operator_input")
    {
        return;
    }
    let (logs, _log_guard) = LogCapture::install();
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let (_first, first_stop) =
        FakeRigctld::after_spawn_until_stopped(stand_in.args_file.clone(), stand_in.port);
    // Only the second child's daemon answers on the port again.
    let fake = fake_after_spawn_number(&stand_in, 2);
    let mut c = new_coordinator(
        config_with(PttMethod::Cm108, Some("/dev/hidraw0")),
        scratch.path(),
    )
    .await;
    c.test_managed_rigctld_bind_wait = Some(Duration::from_millis(200));
    start_hamlib(&mut c).await;
    wait_for_cat_connected(&c).await;
    assert_eq!(stand_in.spawns().len(), 1);

    // The helper dies: its port closes and the link is lost.
    first_stop.store(true, Ordering::Release);
    kill_managed_child(&c);
    wait_for_cat_lost(&c).await;
    assert!(tx_muted(&c), "the lost link must inhibit TX");
    assert!(c.managed_rigctld_recovery.is_none());
    let recovered_at = Instant::now();
    c.recover_dead_managed_rigctld().await;

    assert_eq!(
        stand_in.spawns(),
        [
            expected_argv(stand_in.port, "-P CM108 -p /dev/hidraw0"),
            expected_argv(stand_in.port, "-P CM108 -p /dev/hidraw0"),
        ]
    );
    assert!(managed_child_running(&c), "the new rigctld is tracked");
    wait_for_cat_connected(&c).await;
    assert!(
        recovered_at.elapsed() < Duration::from_secs(60),
        "recovery took {:?}",
        recovered_at.elapsed()
    );
    assert!(c.managed_rigctld_recovery.is_none(), "recovery completed");
    wait_until_tx_unmuted(&c).await;
    manual_key_cycle(&c, &fake).await;

    // Later ticks against the healthy child do nothing.
    c.recover_dead_managed_rigctld().await;
    assert_eq!(stand_in.spawns().len(), 2);
    assert_eq!(logs.count("WARN", RIGCTLD_EXIT_WARN), 1);
    assert_eq!(logs.count("INFO", RIGCTLD_RECOVERED_INFO), 1);
    c.shutdown().await.unwrap();
}

/// D5: a respawn whose CAT confirm runs out (the new child binds late)
/// leaks a TX inhibit; once the poll loop's redial reaches the new child,
/// the next recovery check pays it back and logs the recovery.
#[tokio::test]
async fn slow_binding_respawn_clears_the_inhibit_once_cat_answers() {
    if ran_in_child("slow_binding_respawn_clears_the_inhibit_once_cat_answers") {
        return;
    }
    let (logs, _log_guard) = LogCapture::install();
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let mut c = new_coordinator(config_with(PttMethod::Cat, None), scratch.path()).await;
    c.start_hamlib_component().await.unwrap();
    assert_eq!(stand_in.spawns().len(), 1);

    kill_managed_child(&c);
    c.recover_dead_managed_rigctld().await;
    assert_eq!(stand_in.spawns().len(), 2);
    assert!(managed_child_running(&c));
    assert!(c.managed_rigctld_recovery.is_some());
    assert_eq!(c.hamlib_leaked_tx_inhibits, 1, "CAT was not up yet");

    let _fake = FakeRigctld::listening_now(stand_in.port);
    wait_for_cat_connected(&c).await;
    assert!(
        tx_muted(&c),
        "the leaked inhibit holds until recovery completes"
    );
    c.recover_dead_managed_rigctld().await;
    assert!(c.managed_rigctld_recovery.is_none());
    assert_eq!(c.hamlib_leaked_tx_inhibits, 0);
    wait_until_tx_unmuted(&c).await;
    assert_eq!(
        stand_in.spawns().len(),
        2,
        "a running child is never respawned"
    );
    assert_eq!(logs.count("WARN", RIGCTLD_EXIT_WARN), 1);
    assert_eq!(logs.count("INFO", RIGCTLD_RECOVERED_INFO), 1);
    c.shutdown().await.unwrap();
}

/// AC3-AC4: the helper exited while a serial PTT line was asserted and its
/// release is unconfirmed. No rigctld starts and TX stays inhibited, over
/// several ticks with one exit WARN; once the line is confirmed low the next
/// check respawns.
#[tokio::test]
async fn no_respawn_while_the_previous_ptt_line_is_unconfirmed_then_recovers_when_low() {
    if ran_in_child("no_respawn_while_the_previous_ptt_line_is_unconfirmed_then_recovers_when_low")
    {
        return;
    }
    let (logs, _log_guard) = LogCapture::install();
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let lines = FakeLines::default();
    let mut c = new_coordinator(
        config_with(PttMethod::SerialDtr, Some("/dev/ttyUSB1")),
        scratch.path(),
    )
    .await;
    c.test_managed_rigctld_bind_wait = Some(Duration::from_millis(200));
    c.ptt_line = lines.line();
    let (_first, first_stop) =
        FakeRigctld::after_spawn_until_stopped(stand_in.args_file.clone(), stand_in.port);
    start_hamlib(&mut c).await;
    wait_for_cat_connected(&c).await;
    assert_eq!(stand_in.spawns().len(), 1);

    // A serial PTT line is asserted and lowering it fails.
    c.ptt_line
        .configure(Some("/dev/ttyUSB1".into()), CAT)
        .await
        .unwrap();
    c.ptt_line.set(true).await.unwrap();
    lines.fail_writes.store(1, Ordering::Release);
    lines.fail_opens.store(1, Ordering::Release);
    assert!(c.ptt_line.configure(None, CAT).await.is_err());
    assert!(c.ptt_line.unreleased_device().is_some());
    first_stop.store(true, Ordering::Release);
    kill_managed_child(&c);
    wait_for_cat_lost(&c).await;

    for _ in 0..3 {
        c.recover_dead_managed_rigctld().await;
        assert_eq!(
            stand_in.spawns().len(),
            1,
            "rigctld started before the line was low"
        );
        assert!(tx_muted(&c), "TX unmuted with the helper dead");
    }
    assert_eq!(logs.count("WARN", RIGCTLD_EXIT_WARN), 1);
    assert!(c.managed_rigctld_recovery.is_some());

    c.ptt_line.set(false).await.unwrap();
    assert!(c.ptt_line.unreleased_device().is_none());
    c.recover_dead_managed_rigctld().await;
    assert_eq!(
        stand_in.spawns(),
        [
            expected_argv(stand_in.port, "-P DTR -p /dev/ttyUSB1"),
            expected_argv(stand_in.port, "-P DTR -p /dev/ttyUSB1"),
        ]
    );
    assert!(managed_child_running(&c));
    c.shutdown().await.unwrap();
}

/// AC5: with the shared Hamlib restart budget already spent (5 restarts in
/// 10 minutes), the next exit starts no rigctld, keeps TX inhibited and
/// reports rig control as failed; later ticks stay inert.
#[tokio::test]
async fn rigctld_death_recovery_stops_after_the_restart_budget_is_exhausted() {
    if ran_in_child("rigctld_death_recovery_stops_after_the_restart_budget_is_exhausted") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let mut c = new_coordinator(
        config_with(PttMethod::Cm108, Some("/dev/hidraw0")),
        scratch.path(),
    )
    .await;
    c.test_managed_rigctld_bind_wait = Some(Duration::from_millis(200));
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    let now = Instant::now();
    for _ in 0..5 {
        c.restart_budget
            .record_attempt_and_backoff(ComponentId::Hamlib, now);
    }
    c.start_hamlib_component().await.unwrap();
    assert_eq!(stand_in.spawns().len(), 1);
    let _ = error_diagnostics(&tui);

    kill_managed_child(&c);
    c.recover_dead_managed_rigctld().await;

    assert_eq!(stand_in.spawns().len(), 1, "respawned past the budget");
    assert!(matches!(
        c.component_status
            .read()
            .await
            .get(&ComponentId::Hamlib)
            .map(|s| &s.state),
        Some(crate::coordinator::ComponentState::Failed(_))
    ));
    let inhibit = c.tx_restart_inhibit.load(Ordering::Acquire);
    assert!(
        inhibit > 0,
        "TX must stay inhibited once the budget is spent"
    );
    assert!(tx_muted(&c));
    let errors = error_diagnostics(&tui);
    assert!(
        errors.iter().any(|e| e.contains(RIGCTLD_BUDGET_FAILED)),
        "{errors:?}"
    );
    assert!(c.managed_rigctld_recovery.is_some_and(|r| r.exhausted));

    c.recover_dead_managed_rigctld().await;
    assert_eq!(stand_in.spawns().len(), 1);
    assert_eq!(c.tx_restart_inhibit.load(Ordering::Acquire), inhibit);
    assert!(error_diagnostics(&tui).is_empty(), "failure reported once");
    c.shutdown().await.unwrap();
}

/// PAN-618 (AC4, AC13): a VOX station with CAT on uses rigctld for the dial
/// only. Startup, a due frame, manual PTT, a Hamlib restart (reconnect) and
/// shutdown (including its direct rigctld unkey path) send neither `T 1` nor
/// `T 0`, while frequency reads still reach the daemon and the frame's audio
/// is enqueued and settles as sent.
#[tokio::test]
async fn vox_cat_tunes_and_plays_without_ptt_writes() {
    if ran_in_child("vox_cat_tunes_and_plays_without_ptt_writes") {
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let stand_in = StandIn::install();
    let fake = FakeRigctld::listening_now(stand_in.port);
    let mut c = new_coordinator(config_with(PttMethod::Vox, None), scratch.path()).await;
    let (_tui_tx, tui) = c
        .message_bus
        .get_or_create_channel(ComponentId::Tui)
        .await
        .unwrap();
    let (_autonomous_tx, autonomous) = c
        .message_bus
        .get_or_create_channel(ComponentId::Autonomous)
        .await
        .unwrap();
    let (_audio_tx, audio) = c
        .message_bus
        .get_or_create_channel(ComponentId::Audio)
        .await
        .unwrap();
    c.message_bus
        .get_or_create_channel(ComponentId::Qso)
        .await
        .unwrap();
    start_hamlib(&mut c).await;
    assert!(
        stand_in.spawns().is_empty(),
        "an existing rigctld is reused"
    );
    assert!(
        fake.commands.lock().unwrap().iter().any(|c| c == "f"),
        "CAT still reads the dial: {:?}",
        fake.commands.lock().unwrap()
    );
    assert_eq!(c.installed_audio_keyed, Some(true));

    c.start_transmitter_component().await.unwrap();
    wait_until_tx_unmuted(&c).await;
    c.message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: None,
                message_text: "CQ N0CALL FN20".into(),
                frequency_offset: 1500.0,
                qso_id: None,
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
    let mut audio_msgs = 0;
    let mut completion = None;
    let deadline = Instant::now() + Duration::from_secs(60);
    while completion.is_none() && Instant::now() < deadline {
        while let Ok(msg) = audio.try_recv() {
            if matches!(msg.message_type, MessageType::AudioOutput { .. }) {
                audio_msgs += 1;
            }
        }
        while let Ok(msg) = autonomous.try_recv() {
            if let MessageType::TransmitComplete { success, .. } = msg.message_type {
                completion = Some(success);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(completion, Some(true), "the frame settles as sent");
    assert!(audio_msgs >= 1, "the frame's audio was enqueued");
    assert!(
        fake.ptt_commands().is_empty(),
        "no PTT write for the frame: {:?}",
        fake.ptt_commands()
    );

    // Manual PTT and a Hamlib restart (a fresh rigctld connection).
    manual_ptt(&c, true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    manual_ptt(&c, false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    c.teardown_hamlib().await;
    start_hamlib(&mut c).await;
    assert_no_ptt_error(&rig_errors(&tui));
    assert!(
        fake.ptt_commands().is_empty(),
        "no PTT write across manual PTT and reconnect: {:?}",
        fake.ptt_commands()
    );

    c.shutdown().await.unwrap();
    assert!(
        fake.ptt_commands().is_empty(),
        "shutdown sends no T 0 to a VOX rig: {:?}",
        fake.ptt_commands()
    );
}
