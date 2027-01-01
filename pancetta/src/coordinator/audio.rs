//! Audio component startup.
//!
//! Spawns the audio capture thread (cpal-driven `AudioManager`) plus an
//! async relay that forwards 48 kHz samples to the DSP stage. Failures
//! during init or the runtime loop surface to the TUI via
//! `MessageType::Error` so a wedged audio device doesn't silently
//! starve the rest of the pipeline.
//!
//! Two modes:
//!  - `PANCETTA_STUB_AUDIO=1` — synthesize a 1500 Hz tone for offline testing
//!  - default — real `AudioManager` reading from the configured input device

use anyhow::Result;
use pancetta_audio::{AudioManager, AudioManagerConfig};
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::interval;
use tracing::{error, info, span, warn, Level};

use crate::coordinator::audio_recovery::{
    OutputEdge, OutputReopenDecision, OutputReopenPolicy, OUTPUT_REOPEN_MAX_ATTEMPTS,
    OUTPUT_REOPEN_WINDOW,
};
use crate::message_bus::{ComponentId, ComponentMessage, MessageType, AUDIO_RUNTIME_ERROR_CODE};

/// PAN-115: clears `audio_output_alive` whenever the real audio thread exits
/// (early return, `break`, or panic), so the TX hard mute fails closed.
struct AudioOutputAliveGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for AudioOutputAliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// PAN-115: store the output-liveness verdict only when it changes.
fn publish_output_alive(flag: &std::sync::atomic::AtomicBool, published: &mut bool, alive: bool) {
    if *published != alive {
        flag.store(alive, Ordering::Release);
        *published = alive;
    }
}

/// PAN-115: log and surface an output watchdog edge as an `audio.health`
/// diagnostic. `report` is the audio thread's `report_audio_diagnostic`.
fn report_output_edge(edge: OutputEdge, report: &impl Fn(Level, &'static str, String)) {
    match edge {
        OutputEdge::None => {}
        OutputEdge::WentDead => {
            let text = "Audio output stopped delivering samples — TX inhibited until it recovers";
            warn!("{text}");
            report(Level::WARN, "audio.health", text.to_string());
        }
        OutputEdge::Recovered => {
            let text = "Audio output recovered — TX re-enabled";
            info!("{text}");
            report(Level::INFO, "audio.health", text.to_string());
        }
    }
}

/// PAN-295: the audio thread's bounded automatic reopen for a silent output
/// stall. Owns the policy, a sender into the thread's own reopen FIFO and the
/// one outstanding reply, which it polls without waiting (the same thread
/// drains the request). `exhausted` is the coordinator's display-only
/// `audio_output_reopen_exhausted` flag; it never gates TX.
pub(crate) struct OutputStallRecovery {
    policy: OutputReopenPolicy,
    reopen_tx: crossbeam_channel::Sender<AudioReopenRequest>,
    pending: Option<tokio::sync::oneshot::Receiver<Result<(), String>>>,
    exhausted: Arc<std::sync::atomic::AtomicBool>,
    exhausted_published: bool,
    send_failure_logged: bool,
}

impl OutputStallRecovery {
    pub(crate) fn new(
        reopen_tx: crossbeam_channel::Sender<AudioReopenRequest>,
        exhausted: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        exhausted.store(false, Ordering::Release);
        Self {
            policy: OutputReopenPolicy::new(),
            reopen_tx,
            pending: None,
            exhausted,
            exhausted_published: false,
            send_failure_logged: false,
        }
    }

    /// Settle this policy's outstanding request if its reply arrived (or the
    /// responder was dropped). Never blocks.
    pub(crate) fn poll_pending(&mut self, now: Instant) {
        let Some(rx) = self.pending.as_mut() else {
            return;
        };
        let outcome = match rx.try_recv() {
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => return,
            Ok(Ok(())) => "stream rebuilt; waiting for output callbacks",
            Ok(Err(_)) => "reopen failed; old stream kept",
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => "reply dropped",
        };
        info!("Audio output watchdog: automatic reopen settled ({outcome})");
        self.pending = None;
        self.policy.on_request_settled(now);
    }

    /// Any rebuild finished on the audio thread: postpone the next automatic
    /// retry without touching the attempt history.
    pub(crate) fn note_rebuild(&mut self, now: Instant) {
        self.policy.on_rebuild(now);
    }

    /// Call after each successful output observation, once the liveness for
    /// `alive` is published. Returns `true` when a reopen was queued.
    pub(crate) fn on_observation(
        &mut self,
        edge: OutputEdge,
        alive: bool,
        dead: bool,
        now: Instant,
        report: &impl Fn(Level, &'static str, String),
    ) -> bool {
        self.poll_pending(now);
        let was_exhausted = self.policy.is_exhausted();
        let mut requested = false;
        match self.policy.decide(edge, alive, dead, now) {
            OutputReopenDecision::None => {}
            OutputReopenDecision::Request => {
                let (respond, rx) = tokio::sync::oneshot::channel();
                let sent = self.reopen_tx.send(AudioReopenRequest {
                    input: None,
                    output: None,
                    force: true,
                    respond,
                });
                if sent.is_ok() {
                    self.policy.on_request_sent(now);
                    self.pending = Some(rx);
                    self.send_failure_logged = false;
                    requested = true;
                    let text = format!(
                        "Audio output stalled — automatic reopen {} of {} in {} min; TX stays muted until callbacks resume",
                        self.policy.attempts_in_window(),
                        OUTPUT_REOPEN_MAX_ATTEMPTS,
                        OUTPUT_REOPEN_WINDOW.as_secs() / 60
                    );
                    warn!("{text}");
                    report(Level::WARN, "audio.recovery", text);
                } else {
                    self.policy.on_send_failed(now);
                    if !self.send_failure_logged {
                        self.send_failure_logged = true;
                        warn!(
                            "Audio output watchdog: reopen channel closed, cannot request recovery"
                        );
                    }
                }
            }
            OutputReopenDecision::Refused => {
                if !was_exhausted {
                    let text = format!(
                        "Audio output still stalled — automatic reopen paused after {} attempts in {} min; press d to pick a device",
                        OUTPUT_REOPEN_MAX_ATTEMPTS,
                        OUTPUT_REOPEN_WINDOW.as_secs() / 60
                    );
                    warn!("{text}");
                    report(Level::WARN, "audio.recovery", text);
                }
            }
        }
        let exhausted = self.policy.is_exhausted();
        if exhausted != self.exhausted_published {
            self.exhausted.store(exhausted, Ordering::Release);
            self.exhausted_published = exhausted;
        }
        requested
    }
}

/// PAN-115/PAN-295: the audio loop's common output tail. Reports the
/// watchdog edge, publishes liveness (dead before any request), then feeds a
/// successful observation (`Some(edge)`) to the bounded reopen policy. A
/// processing-error iteration passes `None` and never queues an output
/// reopen. Returns `true` when a reopen was queued.
pub(crate) fn finish_output_observation(
    watch: &crate::coordinator::audio_recovery::OutputWatchdog,
    recovery: &mut OutputStallRecovery,
    alive_flag: &std::sync::atomic::AtomicBool,
    alive_published: &mut bool,
    observation: Option<OutputEdge>,
    now: Instant,
    report: &impl Fn(Level, &'static str, String),
) -> bool {
    report_output_edge(observation.unwrap_or(OutputEdge::None), report);
    let alive = watch.is_alive(now);
    publish_output_alive(alive_flag, alive_published, alive);
    match observation {
        Some(edge) => recovery.on_observation(edge, alive, watch.is_dead_announced(), now, report),
        None => false,
    }
}

/// PAN-115/PAN-295: after any reopen on the audio thread (success or
/// failure): drop the counter baseline, publish not-alive before any TX
/// command is handled, and postpone the next automatic output reopen.
pub(crate) fn after_output_reopen(
    watch: &mut crate::coordinator::audio_recovery::OutputWatchdog,
    recovery: &mut OutputStallRecovery,
    alive_flag: &std::sync::atomic::AtomicBool,
    alive_published: &mut bool,
    now: Instant,
) {
    watch.rebaseline(now);
    publish_output_alive(alive_flag, alive_published, false);
    recovery.note_rebuild(now);
}

impl Drop for OutputStallRecovery {
    /// The audio thread is gone; nothing is paused any more.
    fn drop(&mut self) {
        self.exhausted.store(false, Ordering::Release);
    }
}

/// A request to switch the live audio device(s) without restarting pancetta.
///
/// Sent by the TUI `SelectDevice` handler (`tui_relay.rs`) over the
/// coordinator's `audio_reopen_tx` channel and consumed by the dedicated audio
/// thread, which owns the (non-`Send`) cpal streams. The thread calls
/// [`AudioManager::reopen_devices`](pancetta_audio::AudioManager::reopen_devices),
/// then reports the outcome back over `respond` so the handler can surface a
/// success/failure `StatusUpdate` to the operator. On failure the audio thread
/// has already rolled back to the previous device (see `reopen_devices`), so the
/// `Err` here means "stayed on the old device", not "audio is dead".
pub struct AudioReopenRequest {
    /// New input device name pattern, or `None` to leave input unchanged.
    pub input: Option<String>,
    /// New output device name pattern, or `None` to leave output unchanged.
    pub output: Option<String>,
    /// Force a full stream teardown+reopen even if the resolved device names are
    /// unchanged. Set `true` for an explicit operator pick from the device
    /// picker: re-selecting the SAME device is how the operator *reclaims* a
    /// device that something else (e.g. a remote-desktop client like Jump
    /// Desktop) hijacked at the OS level — the names match but the stream must
    /// still be rebuilt to re-grab the hardware. The unchanged-is-no-op
    /// optimization only applies to non-forced callers.
    pub force: bool,
    /// One-shot reply channel: `Ok(())` on a successful live switch, or
    /// `Err(message)` describing why it failed (with the old device kept live).
    pub respond: tokio::sync::oneshot::Sender<Result<(), String>>,
}

/// PAN-135: one item on the relay → audio-thread channel. Both variants
/// share that FIFO, so a flush applies after every sample queued before it.
pub(crate) enum TxAudioCommand {
    Play {
        samples: Vec<f32>,
        sample_rate: u32,
        flush_first: bool,
        playback_started: Option<crate::message_bus::PlaybackStartAck>,
        /// PAN-618: see `MessageType::AudioOutput::vox_generation`.
        vox_generation: Option<u64>,
    },
    Flush {
        sample_rate: u32,
        ack: crate::message_bus::DeliveryAck,
    },
}

impl TxAudioCommand {
    /// PAN-618: a play's admission tag (`None` for a flush).
    pub(crate) fn vox_generation(&self) -> Option<u64> {
        match self {
            Self::Play { vox_generation, .. } => *vox_generation,
            Self::Flush { .. } => None,
        }
    }

    /// The relay's mapping from a bus message (`None`: not TX audio).
    pub(crate) fn from_bus(message_type: MessageType) -> Option<Self> {
        match message_type {
            MessageType::AudioOutput {
                samples,
                sample_rate,
                flush_first,
                playback_started,
                vox_generation,
            } => Some(Self::Play {
                samples,
                sample_rate,
                flush_first,
                playback_started,
                vox_generation,
            }),
            MessageType::AudioFlush { sample_rate, ack } => Some(Self::Flush { sample_rate, ack }),
            _ => None,
        }
    }

    /// Run `queue_output` for this command. A flush makes the same call
    /// today's empty `AudioOutput{flush_first: true}` made. That call
    /// issues `request_flush` and waits (bounded) for the output callback
    /// to discard the buffer. `queue_output` returns whether that flush
    /// completed (`AudioManager::queue_output_confirming_flush`). The ack
    /// settles `Applied` only when it did: a flush still pending after the
    /// wait would clear whatever is buffered once a stalled callback
    /// resumes, including a later frame's audio.
    pub(crate) fn apply<E, M>(
        self,
        queue_output: impl FnOnce(&[f32], u32, bool) -> Result<(bool, Option<M>), E>,
    ) -> Result<Option<(M, crate::message_bus::PlaybackStartAck)>, E> {
        match self {
            Self::Play {
                samples,
                sample_rate,
                flush_first,
                playback_started,
                ..
            } => match queue_output(&samples, sample_rate, flush_first) {
                Ok((_, Some(mark))) => Ok(playback_started.map(|ack| (mark, ack))),
                Ok((_, None)) => {
                    if let Some(ack) = playback_started {
                        ack.not_started();
                    }
                    Ok(None)
                }
                Err(e) => {
                    if let Some(ack) = playback_started {
                        ack.not_started();
                    }
                    Err(e)
                }
            },
            Self::Flush { sample_rate, ack } => {
                let result = queue_output(&[], sample_rate, true);
                ack.complete(matches!(result, Ok((true, _))));
                result.map(|_| None)
            }
        }
    }
}

/// Filename of the one-shot raw-capture diagnostic, written beside the
/// decode-window recordings.
const RAW_DIAGNOSTIC_WAV: &str = "raw_48khz_diagnostic.wav";

/// First `target` raw interleaved capture samples, written once as a 2-ch
/// 48 kHz 16-bit WAV for comparing against the decimated windows. Exists
/// only while WAV recording is enabled (PAN-125): `new(None, ..)` is no
/// capture at all, so a default install buffers and writes nothing.
struct RawDiagnosticCapture {
    path: std::path::PathBuf,
    buf: Vec<f32>,
    target: usize,
}

impl RawDiagnosticCapture {
    fn new(dir: Option<&std::path::Path>, target: usize) -> Option<Self> {
        Some(Self {
            path: dir?.join(RAW_DIAGNOSTIC_WAV),
            buf: Vec::with_capacity(target),
            target,
        })
    }

    /// Append raw interleaved samples; once `target` is reached, create the
    /// parent directory, write the whole buffered WAV (same spec and info!
    /// line as the pre-PAN-125 inline writer) and return `true` so the
    /// caller drops the capture — only once per process.
    fn push(&mut self, samples: &[f32]) -> bool {
        self.buf.extend_from_slice(samples);
        if self.buf.len() < self.target {
            return false;
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    warn!(
                        "Raw 48kHz diagnostic WAV not saved: cannot create {}: {}",
                        parent.display(),
                        e
                    );
                    return true;
                }
            }
        }
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        match hound::WavWriter::create(&self.path, spec) {
            Ok(mut w) => {
                for &s in &self.buf {
                    let _ = w.write_sample((s * i16::MAX as f32) as i16);
                }
                if let Err(e) = w.finalize() {
                    warn!("Raw 48kHz diagnostic WAV finalize error: {}", e);
                } else {
                    info!(
                        "Raw 48kHz diagnostic WAV saved: {} ({} samples, {:.0}s stereo)",
                        self.path.display(),
                        self.buf.len() / 2,
                        self.buf.len() as f64 / (48000.0 * 2.0)
                    );
                }
            }
            Err(e) => warn!(
                "Raw 48kHz diagnostic WAV not saved: {}: {}",
                self.path.display(),
                e
            ),
        }
        true
    }
}

impl super::ApplicationCoordinator {
    /// All live output rings follow the generation even when the station
    /// starts on a hardware route. The Rig Config picker can change the
    /// installed PTT route without reopening audio.
    pub(super) fn output_halt_generation(&self) -> Option<Arc<std::sync::atomic::AtomicU64>> {
        (!self.replay_mode()).then(|| self.vox_halt_generation.clone())
    }

    pub(crate) async fn start_audio_pipeline(
        &mut self,
        audio_to_dsp_tx: crossbeam_channel::Sender<Vec<f32>>,
        tx_audio_rx: crossbeam_channel::Receiver<TxAudioCommand>,
    ) -> Result<()> {
        if self.no_audio {
            self.audio_path_supervised = false;
            info!("Audio processing disabled");
            return Ok(());
        }

        let span = span!(Level::INFO, "start_audio");
        let _enter = span.enter();

        let use_stub = std::env::var("PANCETTA_STUB_AUDIO").is_ok();

        if let Some(replay_dir) = self.replay_path.clone() {
            return self
                .start_replay_pipeline(replay_dir, audio_to_dsp_tx)
                .await;
        }

        if use_stub {
            self.audio_path_supervised = false;
            info!("Starting audio component in STUB mode");

            let config = self.config.read().await;
            let sample_rate = config.audio.sample_rate;
            let buffer_size = config.audio.buffer_size as usize;
            drop(config);

            let shutdown = self.shutdown_signal.clone();
            let last_timestamp = self.last_audio_timestamp.clone();
            let sweep_capture = self.sweep_capture.clone();

            let initialized = self.service_notify.audio.clone();
            let handle = tokio::spawn(async move {
                let _initialized =
                    super::service_notify::Initialized::after_start(initialized, || {
                        Ok::<_, anyhow::Error>(())
                    })?;
                let mut phase = 0.0f32;
                let frequency = 1500.0;
                let buffer_duration_ms = (buffer_size as f64 * 1000.0 / sample_rate as f64) as u64;
                let mut process_interval =
                    interval(Duration::from_millis(buffer_duration_ms.max(5)));

                while !shutdown.load(Ordering::Acquire) {
                    process_interval.tick().await;

                    let mut samples = Vec::with_capacity(buffer_size);
                    for _ in 0..buffer_size {
                        let sample = 0.1 * phase.sin();
                        samples.push(sample);
                        phase += 2.0 * std::f32::consts::PI * frequency / sample_rate as f32;
                        if phase > 2.0 * std::f32::consts::PI {
                            phase -= 2.0 * std::f32::consts::PI;
                        }
                    }

                    // Perf (Pass 1 / A10): lock-free atomic store (was an async
                    // RwLock write on every audio batch — the hottest lock).
                    last_timestamp.store(super::now_epoch_ms(), Ordering::Relaxed);

                    match super::pipeline::forward_or_drop_async(
                        &audio_to_dsp_tx,
                        samples,
                        super::pipeline::DECODE_FORWARD_TIMEOUT,
                    )
                    .await
                    {
                        super::pipeline::ForwardOutcome::Sent => {}
                        super::pipeline::ForwardOutcome::Dropped => {
                            if let Ok(mut registry) = sweep_capture.lock() {
                                registry.invalidate_all("audio pipeline backpressure");
                            }
                            warn!("Audio stub: DSP stage not draining -- dropped one batch");
                        }
                        super::pipeline::ForwardOutcome::Disconnected => break,
                    }
                }

                info!("Audio stub stopped");
                Ok(())
            });

            self.named_task_handles.push((ComponentId::Audio, handle));
        } else {
            self.audio_path_supervised = true;
            info!("Starting audio component with real AudioManager");

            let config = self.config.read().await;
            // CLI --audio-device overrides BOTH input and output, since the
            // typical ham-radio rig presents bidirectional USB audio (CODEC
            // input == receiver output, CODEC output == modulator input).
            let (input_dev, output_dev) = if let Some(ref dev) = self.audio_device {
                info!(
                    "--audio-device override: '{}' for both input and output",
                    dev
                );
                (dev.clone(), dev.clone())
            } else {
                (
                    config.audio.input_device.clone(),
                    config.audio.output_device.clone(),
                )
            };
            let audio_config = AudioManagerConfig {
                input_device: Some(input_dev),
                output_device: Some(output_dev),
                sample_rate: config.audio.sample_rate,
                buffer_size: config.audio.buffer_size as usize,
                channels: config.audio.input_channels as u16,
                enable_monitoring: false,
                target_latency_ms: 1.0,
                input_gain_db: config.audio.levels.input_gain_db,
                halt_generation: self.output_halt_generation(),
            };
            // PAN-125: the raw 48 kHz diagnostic capture obeys the same
            // recording decision as the DSP decode-window recorder. No log
            // line here — the DSP start already logged the decision.
            let raw_diagnostic_dir = self
                .wav_recording(&config.audio.recording)
                .dir()
                .map(std::path::Path::to_path_buf);
            drop(config);

            let shutdown = self.shutdown_signal.clone();
            let last_timestamp = self.last_audio_timestamp.clone();

            // Live device-switch command channel into the audio thread. The TUI
            // `SelectDevice` handler sends an `AudioReopenRequest` here; the
            // thread reopens the cpal stream(s) on the new device(s) in place.
            let (reopen_tx, reopen_rx) = crossbeam_channel::unbounded::<AudioReopenRequest>();
            // docs/audio-robustness-plan.md item 4: the relay task's stale-
            // timeout arm below needs its own sender to self-trigger a
            // recovery reopen through the SAME channel + drain loop the
            // operator's TUI device picker uses — reusing that path means no
            // new cross-thread coordination is needed (the audio thread's
            // loop already serializes every reopen_devices call).
            let reopen_tx_watchdog = reopen_tx.clone();
            // PAN-295: the audio thread's own sender for the bounded
            // silent-output-stall reopen, through the same FIFO.
            let reopen_tx_output = reopen_tx.clone();
            self.audio_reopen_tx = Some(reopen_tx);

            // Audio thread sends samples via a tokio mpsc to an async relay
            let (result_tx, mut result_rx) = tokio::sync::mpsc::channel(100);

            // Audio runs on a dedicated std::thread (not tokio), but failures
            // need to surface to the operator via the TUI — silent log-only
            // failures were the root cause of "no decodes over SSH/tmux"
            // type reports. Capture the bus + runtime handle so the audio
            // thread can dispatch async sends without owning a runtime.
            let audio_bus = self.message_bus.clone();
            let runtime_handle = tokio::runtime::Handle::current();
            let audio_output_default = self.audio_output_default.clone();
            let audio_input_fallback = self.audio_input_fallback.clone();
            let audio_input_generation = self.audio_input_generation.clone();
            // PAN-115: fail closed. The TX hard mute treats the output as dead
            // until this thread has actually observed output callbacks.
            let audio_output_alive = self.audio_output_alive.clone();
            self.audio_output_alive.store(false, Ordering::Release);
            let audio_output_reopen_exhausted = self.audio_output_reopen_exhausted.clone();

            let sweep_capture_audio = self.sweep_capture.clone();
            let initialized = self.service_notify.audio.clone();
            std::thread::spawn(move || {
                // PAN-115: first statement, so every exit (init failure,
                // `break`, panic) leaves the output marked dead.
                let _output_alive_guard = AudioOutputAliveGuard(audio_output_alive.clone());
                // Errors and their resolutions go through one forwarding
                // task, so an auto-recovery's ErrorResolved can never overtake
                // the Error it clears.
                let audio_error_tx = {
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<MessageType>();
                    let bus = audio_bus.clone();
                    runtime_handle.spawn(async move {
                        while let Some(message_type) = rx.recv().await {
                            let msg = ComponentMessage::new(
                                ComponentId::Audio,
                                ComponentId::Tui,
                                message_type,
                                Instant::now(),
                            );
                            let _ = bus.send_message(msg).await;
                        }
                    });
                    tx
                };
                let send_audio_error = {
                    let tx = audio_error_tx.clone();
                    move |msg: String, error_code: Option<u32>| {
                        let _ = tx.send(MessageType::Error {
                            component_id: ComponentId::Audio,
                            error_message: msg,
                            error_code,
                        });
                    }
                };
                let report_audio_error = |msg: String| send_audio_error(msg, None);

                let mut audio_manager = match AudioManager::with_config(audio_config) {
                    Ok(manager) => manager,
                    Err(e) => {
                        let msg = format!("Audio init failed: {}", e);
                        error!("{}", msg);
                        report_audio_error(msg);
                        return;
                    }
                };

                let _initialized =
                    match super::service_notify::Initialized::after_start(initialized, || {
                        audio_manager.start()
                    }) {
                        Ok(guard) => guard,
                        Err(e) => {
                            let msg = format!("Audio stream start failed: {}", e);
                            error!("{}", msg);
                            report_audio_error(msg);
                            return;
                        }
                    };

                info!("AudioManager started in dedicated thread");

                // TX-output misconfig: the resolved OUTPUT device fell back to
                // the system default rather than an explicit rig CODEC. This is
                // the classic "PTT keys the rig, but TX audio goes to the laptop
                // speakers" trap — previously only a log line. Surface it to the
                // operator via the TUI error path AND latch a flag the TUI uses
                // for a persistent station-panel badge.
                if audio_manager.output_is_system_default() {
                    audio_output_default.store(true, Ordering::Relaxed);
                    report_audio_error(
                        "TX audio is routed to the SYSTEM DEFAULT output (e.g. speakers), \
                         not an explicit rig CODEC. PTT will key the rig but no RF audio \
                         reaches it. Set [audio] output_device (run `pancetta test-audio --list`)."
                            .to_string(),
                    );
                } else {
                    audio_output_default.store(false, Ordering::Relaxed);
                }

                // RX-input fallback: the configured input device wasn't found
                // and capture silently fell back (pancetta-audio warns to the
                // log only — stream.rs). Mirror the output-side surfacing:
                // one-shot TUI error + latched badge flag.
                if let Some((requested, resolved)) = audio_manager.input_device_fallback() {
                    audio_input_fallback.store(true, Ordering::Relaxed);
                    report_audio_error(format!(
                        "RX audio input '{requested}' NOT FOUND — capturing from '{resolved}' \
                         instead. You may be decoding the wrong device (e.g. the built-in \
                         mic). Fix [audio] input_device (run `pancetta test-audio --list`)."
                    ));
                } else {
                    audio_input_fallback.store(false, Ordering::Relaxed);
                }

                // Rate-limit recurring runtime errors so a wedged device
                // doesn't flood the TUI status with hundreds of identical
                // messages per second. Init errors above are unconditional
                // because they happen once.
                let mut last_runtime_report =
                    std::time::Instant::now() - std::time::Duration::from_secs(60);
                let runtime_report_min_gap = std::time::Duration::from_secs(5);
                let mut maybe_report_runtime = |kind: &str, e: String| {
                    if last_runtime_report.elapsed() >= runtime_report_min_gap {
                        send_audio_error(
                            format!("Audio {}: {}", kind, e),
                            Some(AUDIO_RUNTIME_ERROR_CODE),
                        );
                        last_runtime_report = std::time::Instant::now();
                    }
                };

                // docs/audio-robustness-plan.md item 1: unlike report_audio_error
                // (an ephemeral MessageType::Error, meant for the TUI's
                // overwrite-prone status line), a "still retrying" recovery
                // state should be RETAINED so the operator can see it wasn't a
                // one-frame blip. Uses the DiagnosticEvent bus (PR #84).
                //
                // Named report_audio_diagnostic (not report_recovery_diagnostic)
                // because Task 4 reuses it for the periodic drop-rate
                // diagnostic — it is a generic level+target+text emitter, not
                // recovery-specific — target is a caller-supplied parameter
                // (not hardcoded) precisely so a later, unrelated diagnostic
                // doesn't get mislabeled under audio.recovery.
                let report_audio_diagnostic = {
                    let bus = audio_bus.clone();
                    let rt = runtime_handle.clone();
                    move |level: Level, target: &'static str, text: String| {
                        let bus = bus.clone();
                        let diagnostic_level = if level == Level::WARN {
                            pancetta_core::DiagnosticLevel::Warn
                        } else {
                            pancetta_core::DiagnosticLevel::Info
                        };
                        rt.spawn(async move {
                            let msg = ComponentMessage::new(
                                ComponentId::Audio,
                                ComponentId::Tui,
                                MessageType::DiagnosticEvent {
                                    target,
                                    level: diagnostic_level,
                                    text,
                                    qso_id: None,
                                    callsign: None,
                                },
                                Instant::now(),
                            );
                            let _ = bus.send_message(msg).await;
                        });
                    }
                };
                let mut recovery = crate::coordinator::audio_recovery::RecoveryBackoff::new();
                let mut last_recovery_report =
                    std::time::Instant::now() - std::time::Duration::from_secs(60);
                let recovery_report_min_gap = std::time::Duration::from_secs(10);
                let mut last_drop_report = std::time::Instant::now();
                let mut sweep_last_drop_count = audio_manager.dropped_samples();
                let drop_report_interval = std::time::Duration::from_secs(30);
                // PAN-115: output-device liveness for the TX hard mute.
                let mut output_watch =
                    crate::coordinator::audio_recovery::OutputWatchdog::new(Instant::now());
                let mut output_alive_published = false;
                // PAN-295: bounded automatic reopen of a silent output stall.
                let mut output_recovery =
                    OutputStallRecovery::new(reopen_tx_output, audio_output_reopen_exhausted);
                let mut playback_watch =
                    crate::coordinator::audio_recovery::PlaybackStartWatch::new();

                loop {
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let output_edge: OutputEdge;
                    // PAN-295: a successful observation feeds the output
                    // reopen policy; a processing error never does.
                    let observed: bool;

                    // Live device switch: drain any reopen requests from the TUI
                    // picker. Performed here (on the thread that owns the cpal
                    // streams) so the non-Send streams never cross threads.
                    while let Ok(req) = reopen_rx.try_recv() {
                        let AudioReopenRequest {
                            input,
                            output,
                            force,
                            respond,
                        } = req;
                        let result = match audio_manager.reopen_devices(
                            input.as_deref(),
                            output.as_deref(),
                            force,
                        ) {
                            Ok(()) => {
                                // PAN-578: capture latency may have changed.
                                audio_input_generation.fetch_add(1, Ordering::AcqRel);
                                info!(
                                    "Live audio device switch applied: in={:?} out={:?}",
                                    input, output
                                );
                                // Re-evaluate the TX-output-misconfig flag for
                                // the new output device so the TUI badge tracks
                                // the live selection.
                                audio_output_default.store(
                                    audio_manager.output_is_system_default(),
                                    Ordering::Relaxed,
                                );
                                audio_input_fallback.store(
                                    audio_manager.input_device_fallback().is_some(),
                                    Ordering::Relaxed,
                                );
                                Ok(())
                            }
                            Err(e) => {
                                let s = e.to_string();
                                error!("Live audio device switch failed: {}", s);
                                Err(s)
                            }
                        };
                        // PAN-115: a reopen (success or failure) replaces the
                        // stream and restarts its callback counter; wait for
                        // fresh progress, silently.
                        // PAN-295: not alive again until fresh callbacks,
                        // published before any TX command is handled; and
                        // the next automatic output reopen waits.
                        after_output_reopen(
                            &mut output_watch,
                            &mut output_recovery,
                            &audio_output_alive,
                            &mut output_alive_published,
                            Instant::now(),
                        );
                        // The receiver may have dropped (e.g. TUI gone); ignore.
                        let _ = respond.send(result);
                    }
                    output_recovery.poll_pending(Instant::now());

                    playback_watch.poll(|m| audio_manager.output_mark_state(m), UtcTimestamp::now);
                    // Check for TX audio to play out
                    match tx_audio_rx.try_recv() {
                        Ok(command) => {
                            // PAN-618: the admission tag a VOX output ring checks.
                            let vox_generation = command.vox_generation();
                            match command.apply(|samples, sample_rate, flush_first| {
                                info!(
                                    "Audio TX: queueing {} samples at {} Hz (flush_first={})",
                                    samples.len(),
                                    sample_rate,
                                    flush_first
                                );
                                audio_manager
                                    .queue_output_admitted(
                                        samples,
                                        sample_rate,
                                        flush_first,
                                        vox_generation,
                                    )
                                    .map(|q| (q.flush_completed, q.mark))
                            }) {
                                Ok(Some((mark, ack))) => playback_watch.arm(
                                    mark,
                                    ack,
                                    |m| audio_manager.output_mark_state(m),
                                    UtcTimestamp::now,
                                ),
                                Ok(None) => {}
                                Err(e) => {
                                    let s = e.to_string();
                                    error!("Audio TX output error: {}", s);
                                    maybe_report_runtime("TX output error", s);
                                }
                            }
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) => {}
                        Err(crossbeam_channel::TryRecvError::Disconnected) => {
                            info!("Audio TX channel disconnected");
                        }
                    }

                    playback_watch.poll(|m| audio_manager.output_mark_state(m), UtcTimestamp::now);
                    match audio_manager.process_audio() {
                        Ok(Some(samples)) => {
                            let dropped = audio_manager.dropped_samples();
                            if dropped != sweep_last_drop_count {
                                if let Ok(mut registry) = sweep_capture_audio.lock() {
                                    registry.invalidate_all("audio input ring buffer lost samples");
                                }
                                sweep_last_drop_count = dropped;
                            }
                            output_edge = output_watch
                                .observe(audio_manager.output_callback_count(), Instant::now());
                            observed = true;
                            if result_tx.blocking_send(samples).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            output_edge = output_watch
                                .observe(audio_manager.output_callback_count(), Instant::now());
                            observed = true;
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        Err(e) => {
                            let s = e.to_string();
                            error!("Audio processing error: {}", s);
                            maybe_report_runtime("processing error", s);
                            // PAN-115: a stream error means the output is dead
                            // right now (it may be the output device that failed).
                            // Published before the recovery sleep below.
                            publish_output_alive(
                                &audio_output_alive,
                                &mut output_alive_published,
                                false,
                            );
                            report_output_edge(
                                output_watch.mark_stream_error(Instant::now()),
                                &report_audio_diagnostic,
                            );
                            output_edge = OutputEdge::None;
                            observed = false;

                            // docs/audio-robustness-plan.md item 1: auto-
                            // recovery. force=true is REQUIRED — with no new
                            // device name, resolve_reopen_targets treats
                            // input=None/output=None as "nothing requested"
                            // and reopen_devices no-ops without force (see
                            // the "Jump Desktop reclaim" case this same
                            // mechanism already handles for the operator
                            // picker). The first attempt after a fresh error
                            // (or after a prior success) fires with zero
                            // delay — a brief USB blip should recover on the
                            // very next loop iteration, not after a sleep.
                            let delay = recovery.next_delay();
                            if !delay.is_zero() {
                                std::thread::sleep(delay);
                            }
                            match audio_manager.reopen_devices(None, None, true) {
                                Ok(()) => {
                                    info!(
                                        "Audio auto-recovery: device reopened \
                                         successfully after {} attempt(s)",
                                        recovery.attempts()
                                    );
                                    // PAN-578: the reopen rebuilt the input
                                    // stream, so capture latency may have
                                    // changed exactly as on a live device
                                    // switch; stale decode-timing evidence
                                    // must not outlive it.
                                    audio_input_generation.fetch_add(1, Ordering::AcqRel);
                                    output_watch.rebaseline(Instant::now());
                                    // The runtime-error alert is stale now.
                                    let _ = audio_error_tx.send(MessageType::ErrorResolved {
                                        component_id: ComponentId::Audio,
                                        error_code: AUDIO_RUNTIME_ERROR_CODE,
                                    });
                                    if recovery.attempts() > 1 {
                                        report_audio_diagnostic(
                                            Level::INFO,
                                            "audio.recovery",
                                            "Audio device recovered".to_string(),
                                        );
                                    }
                                    recovery.reset();
                                }
                                Err(reopen_err) => {
                                    warn!(
                                        "Audio auto-recovery attempt {} failed: {}",
                                        recovery.attempts(),
                                        reopen_err
                                    );
                                    if last_recovery_report.elapsed() >= recovery_report_min_gap {
                                        report_audio_diagnostic(
                                            Level::WARN,
                                            "audio.recovery",
                                            format!(
                                                "Audio device lost — retrying \
                                                 (attempt {}): {}",
                                                recovery.attempts(),
                                                reopen_err
                                            ),
                                        );
                                        last_recovery_report = std::time::Instant::now();
                                    }
                                }
                            }
                            // PAN-295: this rebuild (either result) postpones
                            // the output policy; it neither counts nor resets.
                            output_recovery.note_rebuild(Instant::now());
                        }
                    }

                    // PAN-295: dead liveness is published before any
                    // recovery request is queued.
                    finish_output_observation(
                        &output_watch,
                        &mut output_recovery,
                        &audio_output_alive,
                        &mut output_alive_published,
                        observed.then_some(output_edge),
                        Instant::now(),
                        &report_audio_diagnostic,
                    );

                    if last_drop_report.elapsed() >= drop_report_interval {
                        last_drop_report = std::time::Instant::now();
                        let dropped = audio_manager.dropped_samples();
                        if dropped > 0 {
                            let rate = audio_manager.drop_rate_percent();
                            let level = if rate > 1.0 { Level::WARN } else { Level::INFO };
                            report_audio_diagnostic(
                                level,
                                "audio.health",
                                format!(
                                    "Audio RX drop rate {:.2}% ({} samples dropped)",
                                    rate, dropped
                                ),
                            );
                        }
                    }
                }

                let _ = audio_manager.stop();
                info!("Audio manager thread stopped");
            });

            // Async relay: tokio mpsc -> crossbeam point-to-point
            let health_audio_alive_relay = self.health_audio_alive.clone();
            let sweep_capture = self.sweep_capture.clone();
            let handle = tokio::spawn(async move {
                let mut relay_count: u64 = 0;
                let mut stale_watchdog = crate::coordinator::audio_recovery::StaleWatchdog::new();
                // Record 90 seconds of raw 48kHz stereo audio for diagnostics
                // (covers ~6 FT8 windows regardless of boundary alignment);
                // only while WAV recording is enabled (PAN-125).
                let raw_capture_samples = 48000 * 2 * 90; // 90s stereo
                let mut raw_recorder =
                    RawDiagnosticCapture::new(raw_diagnostic_dir.as_deref(), raw_capture_samples);
                // docs/audio-robustness-plan.md item 3: `health_audio_alive`
                // was write-once-true — set on the first batch and NEVER
                // reset, so once ANY audio flowed the health log/TUI reported
                // "alive" forever even after the stream genuinely died (device
                // unplugged, stuck in the Err-backoff loop above). Batches
                // normally arrive every ~170ms (buffer_size sizing), so 2s
                // with no batch is comfortably past jitter and means the
                // stream actually stalled — flip the flag back to false.
                const AUDIO_STALE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
                loop {
                    let samples =
                        match tokio::time::timeout(AUDIO_STALE_TIMEOUT, result_rx.recv()).await {
                            Ok(Some(samples)) => {
                                if result_rx.len() > 1 {
                                    if let Ok(mut registry) = sweep_capture.lock() {
                                        registry.invalidate_all("audio relay backlog");
                                    }
                                }
                                stale_watchdog.on_data();
                                samples
                            }
                            Ok(None) => break, // sender dropped — audio thread stopped
                            Err(_elapsed) => {
                                health_audio_alive_relay.store(false, Ordering::Relaxed);
                                // docs/audio-robustness-plan.md item 4: a
                                // wedged device (callbacks stopped without a
                                // cpal StreamError) sets no flag anywhere
                                // today — process_audio() just keeps
                                // returning Ok(None) forever. Fire on the
                                // first stale tick, then at most once every
                                // RETRY_AFTER_TICKS (~10s at this 2s
                                // cadence) while still stale (StaleWatchdog's
                                // bounded retry) rather than every 2s tick,
                                // since each signal is a real cpal
                                // teardown+rebuild on the audio thread.
                                if stale_watchdog.on_timeout() {
                                    warn!(
                                        "Audio watchdog: no samples for {:?} — \
                                         requesting a self-triggered device reopen",
                                        AUDIO_STALE_TIMEOUT
                                    );
                                    let (respond_tx, respond_rx) = tokio::sync::oneshot::channel();
                                    let sent = reopen_tx_watchdog.send(AudioReopenRequest {
                                        input: None,
                                        output: None,
                                        force: true,
                                        respond: respond_tx,
                                    });
                                    if sent.is_err() {
                                        warn!(
                                            "Audio watchdog: reopen channel closed, \
                                             cannot self-trigger recovery"
                                        );
                                    } else {
                                        tokio::spawn(async move {
                                            match respond_rx.await {
                                                Ok(Ok(())) => info!(
                                                    "Audio watchdog: self-triggered \
                                                     reopen call succeeded (stream \
                                                     rebuilt); waiting to see if data \
                                                     resumes"
                                                ),
                                                Ok(Err(e)) => warn!(
                                                    "Audio watchdog: self-triggered \
                                                     reopen failed: {}",
                                                    e
                                                ),
                                                Err(_) => {} // audio thread dropped the responder — shutting down
                                            }
                                        });
                                    }
                                }
                                continue;
                            }
                        };
                    // Perf (Pass 1 / A10): lock-free atomic store (was an async
                    // RwLock write on every audio batch — the hottest lock).
                    last_timestamp.store(super::now_epoch_ms(), Ordering::Relaxed);

                    // Capture raw 48kHz for diagnostic comparison.
                    if let Some(capture) = raw_recorder.as_mut() {
                        if capture.push(&samples) {
                            raw_recorder = None; // only once
                        }
                    }

                    let len = samples.len();
                    health_audio_alive_relay.store(true, Ordering::Relaxed);
                    match super::pipeline::forward_or_drop_async(
                        &audio_to_dsp_tx,
                        samples,
                        super::pipeline::DECODE_FORWARD_TIMEOUT,
                    )
                    .await
                    {
                        super::pipeline::ForwardOutcome::Sent => {}
                        super::pipeline::ForwardOutcome::Dropped => {
                            if let Ok(mut registry) = sweep_capture.lock() {
                                registry.invalidate_all("audio pipeline backpressure");
                            }
                            warn!("Audio relay: DSP stage not draining -- dropped one batch");
                            continue;
                        }
                        super::pipeline::ForwardOutcome::Disconnected => {
                            info!(
                                "Audio relay: DSP channel closed after {} sends",
                                relay_count
                            );
                            break;
                        }
                    }
                    relay_count += 1;
                    if relay_count == 1 {
                        info!("Audio relay: first batch sent ({} samples)", len);
                    } else if relay_count.is_multiple_of(1000) {
                        info!("Audio relay: {} batches sent so far", relay_count);
                    }
                }

                // PAN-564: a stopped relay delivers no audio, so receive
                // audio is dead. Without this the flag kept its last `true`
                // when the audio thread or the DSP stage went away, and
                // neither the strip nor the station health alert noticed.
                health_audio_alive_relay.store(false, Ordering::Relaxed);
                info!("Audio relay task stopped (total: {} batches)", relay_count);
                Ok(())
            });

            self.named_task_handles.push((ComponentId::Audio, handle));
        }

        info!("Audio component started");
        Ok(())
    }
}

#[cfg(test)]
mod pan135_tx_audio_command_tests {
    use super::TxAudioCommand;
    use crate::message_bus::{AckState, DeliveryAck, MessageType};
    use std::time::Duration;

    use crate::message_bus::{PlaybackStartAck, PlaybackStartState};

    fn play(ack: PlaybackStartAck) -> TxAudioCommand {
        TxAudioCommand::Play {
            samples: vec![0.5],
            sample_rate: 12_000,
            flush_first: true,
            playback_started: Some(ack),
            vox_generation: None,
        }
    }

    #[tokio::test]
    async fn play_with_a_mark_hands_its_ack_to_the_caller() {
        let (ack, mut waiter) = PlaybackStartAck::new();
        let (mark, returned) = play(ack)
            .apply(|s, rate, flush| {
                assert_eq!(s, &[0.5]);
                assert_eq!(rate, 12_000);
                assert!(flush);
                Ok::<_, ()>((true, Some(7u64)))
            })
            .unwrap()
            .unwrap();
        assert_eq!(mark, 7);
        assert_eq!(
            waiter.wait_for(Duration::from_millis(1)).await,
            PlaybackStartState::Pending
        );
        let at = pancetta_core::time::UtcTimestamp::now();
        returned.started(at);
        assert_eq!(
            waiter.wait_for(Duration::from_millis(10)).await,
            PlaybackStartState::Started(at)
        );
    }

    #[tokio::test]
    async fn play_with_no_mark_settles_not_started() {
        let (ack, mut waiter) = PlaybackStartAck::new();
        assert!(play(ack)
            .apply(|_, _, _| Ok::<_, ()>((true, None::<u64>)))
            .unwrap()
            .is_none());
        assert_eq!(
            waiter.wait_for(Duration::from_millis(10)).await,
            PlaybackStartState::NotStarted
        );
    }

    #[tokio::test]
    async fn play_whose_queue_output_errs_settles_not_started() {
        let (ack, mut waiter) = PlaybackStartAck::new();
        assert!(play(ack)
            .apply::<_, u64>(|_, _, _| Err("queue failed"))
            .is_err());
        assert_eq!(
            waiter.wait_for(Duration::from_millis(10)).await,
            PlaybackStartState::NotStarted
        );
    }

    #[tokio::test]
    async fn a_play_lost_on_a_closed_audio_channel_reports_dropped() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        drop(rx);
        let (ack, mut waiter) = PlaybackStartAck::new();
        assert!(tx.send(play(ack)).is_err());
        assert_eq!(
            waiter.wait_for(Duration::from_millis(100)).await,
            PlaybackStartState::Dropped
        );
    }

    #[test]
    fn from_bus_maps_audio_output_and_flush_and_ignores_the_rest() {
        let (playback_ack, _) = PlaybackStartAck::new();
        let play = TxAudioCommand::from_bus(MessageType::AudioOutput {
            samples: vec![0.5; 3],
            sample_rate: 12_000,
            flush_first: false,
            playback_started: Some(playback_ack),
            vox_generation: Some(2),
        });
        assert!(
            matches!(play, Some(TxAudioCommand::Play { ref samples, sample_rate: 12_000, flush_first: false, playback_started: Some(_), vox_generation: Some(2) }) if samples.len() == 3)
        );
        let (ack, _w) = DeliveryAck::new();
        assert!(matches!(
            TxAudioCommand::from_bus(MessageType::AudioFlush {
                sample_rate: 12_000,
                ack
            }),
            Some(TxAudioCommand::Flush {
                sample_rate: 12_000,
                ..
            })
        ));
        assert!(TxAudioCommand::from_bus(MessageType::AudioData(vec![])).is_none());
    }

    #[tokio::test]
    async fn flush_settles_applied_after_queue_output_ok() {
        let (ack, mut waiter) = DeliveryAck::new();
        let mut seen = None;
        let r: Result<Option<(u64, PlaybackStartAck)>, String> = TxAudioCommand::Flush {
            sample_rate: 12_000,
            ack,
        }
        .apply(|s, rate, flush_first| {
            seen = Some((s.len(), rate, flush_first));
            Ok((true, None))
        });
        assert!(r.is_ok());
        assert_eq!(
            seen,
            Some((0, 12_000, true)),
            "same queue_output call as today's flush"
        );
        assert_eq!(
            waiter.wait_for(Duration::from_millis(10)).await,
            AckState::Applied
        );
    }

    /// PAN-135 review: `queue_output` succeeded but its 20 ms flush
    /// handshake timed out (stalled output callback). The flush is still
    /// pending, so the ack must not report `Applied`.
    #[tokio::test]
    async fn flush_settles_not_applied_when_the_flush_handshake_times_out() {
        let (ack, mut waiter) = DeliveryAck::new();
        let r: Result<Option<(u64, PlaybackStartAck)>, String> = TxAudioCommand::Flush {
            sample_rate: 12_000,
            ack,
        }
        .apply(|_, _, _| Ok((false, None)));
        assert!(r.is_ok());
        assert_eq!(
            waiter.wait_for(Duration::from_millis(10)).await,
            AckState::NotApplied
        );
    }

    #[tokio::test]
    async fn flush_settles_not_applied_when_queue_output_errs() {
        let (ack, mut waiter) = DeliveryAck::new();
        let r: Result<Option<(u64, PlaybackStartAck)>, String> = TxAudioCommand::Flush {
            sample_rate: 12_000,
            ack,
        }
        .apply(|_, _, _| Err("Output stream not initialized".into()));
        assert!(r.is_err());
        assert_eq!(
            waiter.wait_for(Duration::from_millis(10)).await,
            AckState::NotApplied
        );
    }

    #[tokio::test]
    async fn a_flush_lost_on_a_closed_audio_channel_reports_dropped() {
        let (tx, rx) = crossbeam_channel::bounded::<TxAudioCommand>(1);
        drop(rx); // audio thread gone (--no-audio / stub / replay)
        let (ack, mut waiter) = DeliveryAck::new();
        assert!(tx
            .send(TxAudioCommand::Flush {
                sample_rate: 12_000,
                ack
            })
            .is_err());
        assert_eq!(
            waiter.wait_for(Duration::from_millis(100)).await,
            AckState::Dropped
        );
    }
}

#[cfg(test)]
mod raw_diagnostic_capture_tests {
    use super::*;

    #[test]
    fn no_directory_means_no_capture() {
        // PAN-125: recording off (or replay/no-audio) resolves to no
        // directory, so nothing is buffered and nothing can be written.
        assert!(RawDiagnosticCapture::new(None, 8).is_none());
    }

    #[test]
    fn writes_once_when_the_target_is_reached() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cap = RawDiagnosticCapture::new(Some(tmp.path()), 8).unwrap();

        assert!(!cap.push(&[0.1; 4]), "target not reached yet");
        assert!(!tmp.path().join(RAW_DIAGNOSTIC_WAV).exists());

        assert!(
            cap.push(&[0.1; 4]),
            "target reached: the caller must drop it"
        );

        let path = tmp.path().join(RAW_DIAGNOSTIC_WAV);
        let reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.sample_rate, 48000);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);
        // hound's `len()` counts interleaved samples across both channels.
        assert_eq!(reader.len(), 8, "the full 90 s target worth of samples");
    }

    #[test]
    fn creates_a_missing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("nested").join("rec");
        let mut cap = RawDiagnosticCapture::new(Some(&nested), 2).unwrap();

        assert!(cap.push(&[0.1; 2]));

        assert!(nested.join(RAW_DIAGNOSTIC_WAV).exists());
    }

    #[test]
    fn overshoot_writes_everything_buffered() {
        // Today's behavior: the batch that crosses the target is appended
        // whole and everything buffered is written (not truncated at the
        // target). Keep it — splitting a cpal batch mid-flight buys nothing.
        let tmp = tempfile::tempdir().unwrap();
        let mut cap = RawDiagnosticCapture::new(Some(tmp.path()), 4).unwrap();

        assert!(cap.push(&[0.1; 6]));

        let reader = hound::WavReader::open(tmp.path().join(RAW_DIAGNOSTIC_WAV)).unwrap();
        // hound's `len()` counts interleaved samples across both channels.
        assert_eq!(
            reader.len(),
            6,
            "the whole batch was buffered, not truncated"
        );
    }
}

#[cfg(test)]
mod initialization_tests {
    use super::super::service_notify::Initialized;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    #[test]
    fn initialization_signal_follows_stream_start() {
        let flag = Arc::new(AtomicBool::new(false));
        assert!(Initialized::after_start(flag.clone(), || Err::<(), _>("start failed")).is_err());
        assert!(!flag.load(Ordering::Acquire));
        let guard = Initialized::after_start(flag.clone(), || {
            assert!(!flag.load(Ordering::Acquire));
            Ok::<_, ()>(())
        })
        .unwrap();
        assert!(flag.load(Ordering::Acquire));
        drop(guard);
        assert!(!flag.load(Ordering::Acquire));
    }
}

#[cfg(test)]
#[path = "audio/tests/output_recovery_tests.rs"]
mod output_recovery_tests;
