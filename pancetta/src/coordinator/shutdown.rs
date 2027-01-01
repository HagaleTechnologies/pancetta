use crate::message_bus::ComponentId;
use anyhow::{Context, Result};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};

/// PAN-277: outer budget for shutdown's direct rigctld PTT-off. Fits
/// `connect()`'s `f` verification plus `T 0`, each at the command timeout.
pub(crate) const DIRECT_PTT_OFF_BUDGET: Duration = Duration::from_secs(6);
/// PAN-277: reply wait per direct command. Must exceed one rig answer time,
/// because `connect()` verifies the link with `f` under this timeout.
pub(crate) const DIRECT_PTT_OFF_COMMAND_TIMEOUT_MS: u64 = 3000;
/// PAN-277: TCP connect timeout for the direct client.
pub(crate) const DIRECT_PTT_OFF_CONNECT_TIMEOUT_MS: u64 = 2000;

pub(crate) fn direct_ptt_off_config(host: String, port: u16) -> pancetta_hamlib::RigctldConfig {
    pancetta_hamlib::RigctldConfig {
        host,
        port,
        timeout_ms: DIRECT_PTT_OFF_CONNECT_TIMEOUT_MS,
        command_timeout_ms: DIRECT_PTT_OFF_COMMAND_TIMEOUT_MS,
        ..Default::default()
    }
}

#[derive(Debug)]
pub(crate) enum DirectPttOff {
    Unkeyed,
    Failed(anyhow::Error),
    TimedOut,
}

/// Open a fresh rigctld connection and send PTT-off, bounded by
/// [`DIRECT_PTT_OFF_BUDGET`]. Independent of the Hamlib component.
pub(crate) async fn direct_rigctld_ptt_off(host: String, port: u16) -> DirectPttOff {
    use pancetta_hamlib::RigControl;
    let client = pancetta_hamlib::RigctldClient::new(direct_ptt_off_config(host, port));
    let attempt = async {
        client.connect().await?;
        client
            .set_ptt(
                pancetta_hamlib::Vfo::Current,
                pancetta_hamlib::PttState::Off,
            )
            .await?;
        anyhow::Ok(())
    };
    match tokio::time::timeout(DIRECT_PTT_OFF_BUDGET, attempt).await {
        Ok(Ok(())) => DirectPttOff::Unkeyed,
        Ok(Err(e)) => DirectPttOff::Failed(e),
        Err(_) => DirectPttOff::TimedOut,
    }
}

fn direct_rigctld_target() -> (String, u16) {
    (
        std::env::var("RIGCTLD_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        std::env::var("RIGCTLD_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(4532),
    )
}

/// PAN-277: join budget for the Hamlib task after `hamlib_drain_stop`.
pub(crate) const HAMLIB_SHUTDOWN_JOIN: Duration = Duration::from_secs(10);
/// PAN-277: join budget for the TX worker before the drain stop.
pub(crate) const TX_WORKER_SHUTDOWN_JOIN: Duration = Duration::from_secs(1);
/// PAN-277: wait for an armed PttGuard's fallback PTT-off to be queued.
pub(crate) const PENDING_PTT_OFF_SETTLE: Duration = Duration::from_secs(1);

fn take_component_handles(
    handles: &mut Vec<(ComponentId, tokio::task::JoinHandle<Result<()>>)>,
    id: ComponentId,
) -> Vec<tokio::task::JoinHandle<Result<()>>> {
    let mut selected = Vec::new();
    let mut index = 0;
    while index < handles.len() {
        if handles[index].0 == id {
            selected.push(handles.remove(index).1);
        } else {
            index += 1;
        }
    }
    selected
}

/// Join within `budget`; on timeout abort, then wait up to `budget` again so
/// the task's `Drop`s have run. Returns whether it finished on its own.
async fn join_or_abort(
    name: &str,
    mut handle: tokio::task::JoinHandle<Result<()>>,
    budget: Duration,
) -> bool {
    let result = tokio::time::timeout(budget, &mut handle).await;
    let finished = log_component_result(name, &result);
    if !finished {
        handle.abort();
        let _ = tokio::time::timeout(budget, handle).await;
    }
    finished
}

fn log_component_result(
    name: &str,
    result: &std::result::Result<
        std::result::Result<Result<()>, tokio::task::JoinError>,
        tokio::time::error::Elapsed,
    >,
) -> bool {
    match result {
        Ok(Ok(Ok(()))) => debug!("Shutdown: {name} task completed successfully"),
        Ok(Ok(Err(e))) => error!("Shutdown: {name} task ended with error: {e:#}"),
        Ok(Err(e)) => warn!("Shutdown: {name} task join error: {e}"),
        Err(_) => {
            debug!("Shutdown: {name} task timed out; aborting");
            return false;
        }
    }
    true
}

impl super::ApplicationCoordinator {
    /// Whether shutdown should open its own TCP connection to `rigctld` and
    /// push a direct PTT-off (see the call site for why that independent path
    /// exists at all).
    ///
    /// Two conditions, both required:
    ///
    /// 1. `[rig.interface].enabled` — nothing to talk to otherwise.
    /// 2. NOT `--replay` ([`super::ApplicationCoordinator::replay_mode`]).
    ///    A replay run never calls `start_hamlib_component` (see the comment
    ///    at that call site in `mod.rs`), so this process has no PTT
    ///    capability and never keyed anything. The direct path is deliberately
    ///    independent of this process's Hamlib component, which means that on
    ///    a replay run it would reach out and unkey whatever *else* owns that
    ///    rigctld endpoint — another application, or a real live pancetta on
    ///    the same host — interrupting a transmission this demo never started.
    ///    An outbound write to real radio hardware is exactly the class of
    ///    "replay touches the outside world" every other replay gate closes.
    ///
    /// Gated on `replay_mode()` rather than on some "did Hamlib actually
    /// connect" signal on purpose: the whole point of the direct path is to
    /// unkey even when this process's in-process rig state is broken or the
    /// component never came up, so narrowing it by liveness would weaken the
    /// live-run safety net. `replay_mode()` is the one case where the
    /// capability provably never existed.
    ///
    /// PAN-618: 3. NOT an audio-keyed (VOX) station. When the configured
    /// I15 route is `AudioOnly` and the installed Hamlib generation keyed on
    /// audio too (`installed_audio_keyed == Some(true)`), this generation
    /// never wrote `T 1`, so the direct `T 0` would only reach a rig pancetta
    /// never keys. With no generation installed, or a previous hardware one
    /// (a pending config edit not yet applied), the direct unkey stays.
    pub(crate) async fn wants_direct_rigctld_ptt_off(&self) -> bool {
        if self.replay_mode() {
            return false;
        }
        let rig = self.config.read().await.rig.clone();
        if !rig.interface.enabled {
            return false;
        }
        let audio_keyed = super::ptt_line::ptt_route(&rig, true)
            == super::ptt_line::PttRoute::AudioOnly
            && self.installed_audio_keyed == Some(true);
        !audio_keyed
    }

    /// Graceful shutdown of all components
    pub(crate) async fn shutdown(self) -> Result<()> {
        self.shutdown_with_gain_sweep(None).await
    }

    /// Unkey before joining sweep cleanup, but retain the rig until restoration ends.
    pub(crate) async fn shutdown_with_gain_sweep(
        mut self,
        sweep_handle: Option<tokio::task::JoinHandle<Result<()>>>,
    ) -> Result<()> {
        let span = tracing::span!(tracing::Level::INFO, "coordinator_shutdown");
        let _enter = span.enter();

        self.service_notify.stopping();
        info!("Starting graceful shutdown");
        self.is_running.store(false, Ordering::Release);
        self.shutdown_signal.store(true, Ordering::Release);

        // Queue an unkey first. Concurrently stop the TX producer, settle its
        // fallback, stop and join the Hamlib drain, and try a fresh direct client.
        {
            use crate::message_bus::{ComponentId, ComponentMessage, MessageType};
            let ptt_off = ComponentMessage::new(
                ComponentId::Ft8Transmitter,
                ComponentId::Hamlib,
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetPtt {
                    state: false,
                }),
                Instant::now(),
            );
            match tokio::time::timeout(
                Duration::from_millis(500),
                self.message_bus.send_message(ptt_off),
            )
            .await
            {
                Ok(Ok(())) => info!("Shutdown: PTT-off queued for the Hamlib loop"),
                Ok(Err(e)) => warn!("Shutdown: PTT-off via message bus failed: {}", e),
                Err(_) => warn!("Shutdown: PTT-off via message bus timed out"),
            }
        }

        let direct_target = if self.wants_direct_rigctld_ptt_off().await {
            Some(direct_rigctld_target())
        } else {
            if self.replay_mode() {
                info!("Replay mode: skipping direct rigctld PTT-off — this run never started rig control");
            } else if self.installed_audio_keyed == Some(true)
                && self.config.read().await.rig.ptt.method == pancetta_config::rig::PttMethod::Vox
            {
                info!("Audio-keyed (VOX) station: skipping direct rigctld PTT-off — pancetta never keys this rig");
            }
            None
        };
        let tx_handles =
            take_component_handles(&mut self.named_task_handles, ComponentId::Ft8Transmitter);
        let hamlib_handles =
            take_component_handles(&mut self.named_task_handles, ComponentId::Hamlib);
        let pending = self.pending_ptt_off.clone();
        let stop = self.hamlib_drain_stop.clone();
        let direct = async move {
            if let Some((host, port)) = direct_target {
                match direct_rigctld_ptt_off(host, port).await {
                    DirectPttOff::Unkeyed => info!("Shutdown: direct rigctld PTT-off succeeded"),
                    DirectPttOff::Failed(e) => {
                        warn!("Shutdown: direct rigctld PTT-off failed: {}", e)
                    }
                    DirectPttOff::TimedOut => warn!("Shutdown: direct rigctld PTT-off timed out"),
                }
            }
        };
        let drain = async move {
            for handle in tx_handles {
                join_or_abort("Ft8Transmitter", handle, TX_WORKER_SHUTDOWN_JOIN).await;
            }
            if tokio::time::timeout(PENDING_PTT_OFF_SETTLE, pending.settle())
                .await
                .is_err()
            {
                warn!("Shutdown: TX worker fallback PTT-off still outstanding");
            }
            stop.store(true, Ordering::Release);
            for handle in hamlib_handles {
                if join_or_abort("Hamlib", handle, HAMLIB_SHUTDOWN_JOIN).await {
                    info!("Shutdown: Hamlib loop drained its queue and stopped");
                } else {
                    warn!(
                        "Shutdown: Hamlib loop did not finish its drain in {}s; aborted it",
                        HAMLIB_SHUTDOWN_JOIN.as_secs()
                    );
                }
            }
        };
        // PAN-357: lower and latch the serial PTT line directly, whatever the
        // Hamlib loop does. A no-op when no line was ever configured.
        let line = self.ptt_line.clone();
        let release_line = async move {
            match tokio::time::timeout(DIRECT_PTT_OFF_BUDGET, line.release_for_shutdown()).await {
                Ok(Ok(())) => info!("Shutdown: serial PTT line released"),
                Ok(Err(e)) => warn!("Shutdown: serial PTT line release failed: {e:#}"),
                Err(_) => warn!("Shutdown: serial PTT line release timed out"),
            }
        };
        tokio::join!(direct, drain, release_line);

        // Persist the latest learned drive after the TX worker stops. This
        // also retries a failed background write without delaying unkey.
        if self.tx_drive.needs_persist() {
            let record = self.session_record.clone();
            let path = self.session_state_path.clone();
            let drive = self.tx_drive.clone();
            match tokio::time::timeout(
                Duration::from_secs(1),
                tokio::task::spawn_blocking(move || {
                    super::session_state::persist_tx_drive_current(&record, &path, &drive)
                }),
            )
            .await
            {
                Ok(Ok(Ok(()))) => (),
                Ok(Ok(Err(error))) => warn!("Shutdown: could not save TX drive: {error}"),
                Ok(Err(error)) => warn!("Shutdown: TX drive save task failed: {error}"),
                Err(_) => warn!("Shutdown: TX drive save timed out"),
            }
        }

        // Both unkey paths have finished before gain restoration or rig teardown.
        let sweep_result = if let Some(handle) = sweep_handle {
            handle
                .await
                .context("Receive-gain sweep task failed")
                .and_then(|result| result)
        } else {
            Ok(())
        };

        {
            let original = *self
                .gain_sweep_original
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let (Some(original), Some(rig)) = (original, self.rig_handle.as_ref()) {
                let lead = super::resolve_window_lead_secs(&self.config.read().await.decoder);
                if super::gain_sweep_runtime::restore(
                    &**rig,
                    original,
                    &self.message_bus.gain_tx_gate,
                    lead,
                    &self.slot_clock(),
                )
                .await
                {
                    *self
                        .gain_sweep_original
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                } else {
                    warn!(
                        "Original receive gain could not be restored during coordinator shutdown"
                    );
                }
            }
        }

        let per_task_timeout = Duration::from_secs(1);

        for (component_id, handle) in std::mem::take(&mut self.named_task_handles) {
            // Abort timed-out tasks so their cleanup runs instead of detaching.
            let abort_handle = handle.abort_handle();
            let result = tokio::time::timeout(per_task_timeout, handle).await;
            if !log_component_result(&component_id.to_string(), &result) {
                abort_handle.abort();
            }
        }

        // PAN-57/PAN-232/PAN-274: every QSO component above has stopped, and
        // promotion starts no queued call once the flag is set, so nothing is
        // left to complete a QSO. Ask the ADIF subscribers and the upload
        // subscribers to handle what is still in their channels and finish,
        // and wait for both (each bounded) before the runtime goes away.
        tokio::join!(
            self.adif_subscribers.stop(super::qso::ADIF_SHUTDOWN_DRAIN),
            super::upload_outbox::stop_upload_outbox(
                self.upload_outbox.take(),
                self.upload_outbox_task.take(),
                super::upload_outbox::OutboxTiming::PRODUCTION,
            ),
        );

        // Join the TUI relay OS thread
        if let Some(handle) = self.tui_relay_handle.take() {
            debug!("Joining TUI relay thread");
            if let Err(e) = handle.join() {
                warn!("TUI relay thread panicked: {:?}", e);
            }
        }

        // Kill managed rigctld process
        if let Some(child) = self.rigctld_process.take() {
            let pid = child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .id();
            info!("Stopping managed rigctld (PID {pid})");
            super::ptt_line::kill_managed_rigctld(&child);
        }

        info!("Graceful shutdown completed");

        shutdown_result(
            self.tui_failure
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
            sweep_result,
        )
    }
}

fn shutdown_result(tui_failure: Option<String>, sweep_result: Result<()>) -> Result<()> {
    if let Some(cause) = tui_failure {
        if let Err(e) = sweep_result {
            error!("Receive-gain sweep also failed during shutdown: {e:#}");
        }
        anyhow::bail!("TUI failed: {cause}");
    }
    sweep_result
}

#[cfg(test)]
mod pan277_direct_ptt_off_tests {
    use super::*;
    use std::sync::{atomic::AtomicBool, Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    struct SlowRigctld {
        port: u16,
        commands: Arc<Mutex<Vec<String>>>,
        keyed: Arc<AtomicBool>,
        server: tokio::task::JoinHandle<()>,
    }
    impl SlowRigctld {
        async fn start(delay: Duration) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let commands = Arc::new(Mutex::new(Vec::new()));
            let keyed = Arc::new(AtomicBool::new(true));
            let log = commands.clone();
            let state = keyed.clone();
            let server = tokio::spawn(async move {
                let mut clients = tokio::task::JoinSet::new();
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let log = log.clone();
                    let state = state.clone();
                    clients.spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut lines = BufReader::new(read).lines();
                        while let Ok(Some(command)) = lines.next_line().await {
                            log.lock().unwrap().push(command.clone());
                            if command == "T 0" {
                                state.store(false, Ordering::Release);
                            }
                            tokio::time::sleep(delay).await;
                            let reply = if command == "f" {
                                b"14074000\n".as_slice()
                            } else {
                                b"RPRT 0\n".as_slice()
                            };
                            if write.write_all(reply).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            Self {
                port,
                commands,
                keyed,
                server,
            }
        }
        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
        fn keyed(&self) -> bool {
            self.keyed.load(Ordering::Acquire)
        }
    }
    impl Drop for SlowRigctld {
        fn drop(&mut self) {
            self.server.abort();
        }
    }
    #[tokio::test]
    async fn pan277_direct_ptt_off_unkeys_a_rigctld_that_takes_1500ms_to_answer() {
        let rig = SlowRigctld::start(Duration::from_millis(1500)).await;
        let started = Instant::now();
        let outcome = direct_rigctld_ptt_off("127.0.0.1".into(), rig.port).await;
        assert!(matches!(outcome, DirectPttOff::Unkeyed), "{outcome:?}");
        assert_eq!(rig.commands(), ["f", "T 0"]);
        assert!(!rig.keyed());
        // The client waited for both replies instead of racing past them.
        assert!(started.elapsed() >= Duration::from_millis(3000));
    }

    #[tokio::test]
    async fn pan277_direct_ptt_off_gives_up_within_its_budget_on_a_silent_rigctld() {
        let rig = SlowRigctld::start(Duration::from_secs(60)).await;
        let started = Instant::now();
        let outcome = direct_rigctld_ptt_off("127.0.0.1".into(), rig.port).await;
        assert!(!matches!(outcome, DirectPttOff::Unkeyed), "{outcome:?}");
        assert!(started.elapsed() < DIRECT_PTT_OFF_BUDGET + Duration::from_millis(500));
    }

    #[test]
    fn pan277_direct_ptt_off_budget_fits_f_and_t0_at_the_command_timeout() {
        assert!(
            DIRECT_PTT_OFF_COMMAND_TIMEOUT_MS > 1500,
            "must exceed the ticket's 1.5 s rig"
        );
        assert!(
            DIRECT_PTT_OFF_BUDGET >= Duration::from_millis(2 * DIRECT_PTT_OFF_COMMAND_TIMEOUT_MS)
        );
        let config = direct_ptt_off_config("h".into(), 1);
        assert_eq!(config.command_timeout_ms, DIRECT_PTT_OFF_COMMAND_TIMEOUT_MS);
        assert_eq!(config.timeout_ms, DIRECT_PTT_OFF_CONNECT_TIMEOUT_MS);
    }

    struct SetOnDrop(Arc<AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    #[tokio::test]
    async fn pan277_join_or_abort_reports_a_finished_task() {
        let handle = tokio::spawn(async { anyhow::Ok(()) });
        assert!(join_or_abort("t", handle, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn pan277_join_or_abort_aborts_a_hung_task_and_waits_for_its_drop() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = dropped.clone();
        let handle = tokio::spawn(async move {
            let _guard = SetOnDrop(flag);
            std::future::pending::<()>().await;
            anyhow::Ok(())
        });
        let started = Instant::now();
        assert!(!join_or_abort("t", handle, Duration::from_millis(200)).await);
        assert!(
            dropped.load(Ordering::Acquire),
            "Drop ran before join_or_abort returned"
        );
        assert!(started.elapsed() < Duration::from_millis(600));
    }
}

#[cfg(test)]
mod pan333_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pan333_component_result_logging() {
        for helper in [false, true] {
            for case in 0..4 {
                let bytes = Arc::new(Mutex::new(Vec::new()));
                let capture = Capture(bytes.clone());
                let subscriber = tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::DEBUG)
                    .without_time()
                    .with_ansi(false)
                    .with_writer(move || capture.clone())
                    .finish();
                let _subscriber = tracing::subscriber::set_default(subscriber);
                let handle = tokio::spawn(async move {
                    match case {
                        0 => Ok(()),
                        1 => Err(anyhow::anyhow!("simulated terminal failure")),
                        2 => panic!("join failure"),
                        _ => std::future::pending().await,
                    }
                });
                let budget = Duration::from_millis(10);
                let finished = if helper {
                    join_or_abort("TUI", handle, budget).await
                } else {
                    let abort = handle.abort_handle();
                    let result = tokio::time::timeout(budget, handle).await;
                    let finished = log_component_result("TUI", &result);
                    if !finished {
                        abort.abort();
                    }
                    finished
                };
                assert_eq!(finished, case != 3);
                let output = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
                match case {
                    0 => assert!(output.contains("completed successfully"), "{output}"),
                    1 => {
                        assert!(output.contains("ERROR") && output.contains(
                            "Shutdown: TUI task ended with error: simulated terminal failure"), "{output}");
                        assert!(!output.contains("completed successfully"));
                    }
                    2 => assert!(output.contains("join error"), "{output}"),
                    _ => assert!(output.contains("timed out"), "{output}"),
                }
            }
        }
    }

    #[test]
    fn pan333_shutdown_error_precedence() {
        assert!(shutdown_result(None, Ok(())).is_ok());
        assert_eq!(
            shutdown_result(None, Err(anyhow::anyhow!("sweep")))
                .unwrap_err()
                .to_string(),
            "sweep"
        );
        for sweep in [Ok(()), Err(anyhow::anyhow!("sweep"))] {
            assert_eq!(
                shutdown_result(Some("terminal".into()), sweep)
                    .unwrap_err()
                    .to_string(),
                "TUI failed: terminal"
            );
        }
    }

    #[tokio::test]
    async fn pan333_tui_failure_survives_handle_collection() {
        for fail in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let mut config = pancetta_config::Config::default();
            config.rig.interface.enabled = false;
            let mut coordinator = super::super::ApplicationCoordinator::new(
                config,
                None,
                true,
                true,
                None,
                None,
                None,
                1500.0,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                Vec::new(),
                home.path().join("pancetta.toml"),
                true,
                Some(home.path().to_path_buf()),
            )
            .await
            .unwrap();
            let failure = coordinator.tui_failure.clone();
            let handle = tokio::spawn(async move {
                let result = if fail {
                    Err(anyhow::anyhow!("underlying").context("cause"))
                } else {
                    Ok(())
                };
                super::super::tui_relay::record_tui_failure(&failure, &result);
                result
            });
            // Simulate the health monitor collecting the completed TUI handle.
            assert_eq!(handle.await.unwrap().is_err(), fail);
            let cleanup = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let cleaned = cleanup.clone();
            coordinator.named_task_handles.push((
                ComponentId::Tui,
                tokio::spawn(async move {
                    cleaned.store(true, Ordering::Release);
                    Ok(())
                }),
            ));
            let result = coordinator.shutdown().await;
            assert!(
                cleanup.load(Ordering::Acquire),
                "teardown must precede returned error"
            );
            if fail {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "TUI failed: cause: underlying"
                );
            } else {
                result.unwrap();
            }
        }
    }
}
