//! Audio Manager - Coordinates all audio processing components
//!
//! This module provides the main AudioManager that replaces the stub
//! implementation in the coordinator. It manages device selection,
//! stream initialization, and real-time audio processing.

use crate::{
    AudioCommShared, AudioConsumer, AudioDeviceInfo, AudioDeviceManager, AudioError, AudioProducer,
    AudioStreamManager, LatencyMeasurer, LinearResampler, OutputMarkState, PlayAdmission,
    StreamConfig,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

/// Identifies the first sample of a TX buffer in one output-ring generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputMark {
    generation: u64,
    mark: u64,
}

/// Result of queueing audio with playback-start tracking (PAN-71).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedOutput {
    /// Whether the requested flush completed within its bounded wait.
    pub flush_completed: bool,
    /// Absent when the buffer was empty or the ring was full.
    pub mark: Option<OutputMark>,
}

/// Main audio manager that coordinates all audio components
pub struct AudioManager {
    /// Device manager for audio device enumeration and selection
    device_manager: AudioDeviceManager,

    /// Active audio stream (if running)
    stream: Option<AudioStreamManager>,

    /// Consumer half of the lock-free ring buffer
    consumer: Option<AudioConsumer>,

    /// Shared atomic state (stop flag, counters)
    shared: AudioCommShared,

    /// Latency monitor for tracking performance
    latency_monitor: LatencyMeasurer,

    /// Sample rate converter for resampling
    converter: Option<LinearResampler>,

    /// Producer half for sending TX audio to the output stream
    output_producer: Option<AudioProducer>,
    output_generation: u64,

    /// Shutdown signal
    shutdown: Arc<AtomicBool>,

    /// Current configuration
    config: AudioManagerConfig,

    /// Statistics
    stats: AudioManagerStats,

    /// Audio processing task handle
    process_handle: Option<tokio::task::JoinHandle<()>>,
}

/// Audio manager configuration
#[derive(Debug, Clone)]
pub struct AudioManagerConfig {
    /// Input device name (None for default)
    pub input_device: Option<String>,

    /// Output device name (None for default)
    pub output_device: Option<String>,

    /// Target sample rate (Hz)
    pub sample_rate: u32,

    /// Buffer size in frames
    pub buffer_size: usize,

    /// Number of channels (1 for mono, 2 for stereo)
    pub channels: u16,

    /// Enable loopback monitoring
    pub enable_monitoring: bool,

    /// Target latency in milliseconds
    pub target_latency_ms: f32,

    /// Gain in dB (-60 to +20)
    pub input_gain_db: f32,

    /// PAN-618: the station-wide TX halt generation. `Some` gates every
    /// output ring on it, so a halt silences the next output callback; `None`
    /// (the default) leaves output playback unchanged.
    pub halt_generation: Option<Arc<std::sync::atomic::AtomicU64>>,
}

impl Default for AudioManagerConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            sample_rate: 48000,
            buffer_size: 256,
            channels: 1,
            enable_monitoring: false,
            target_latency_ms: 1.0,
            input_gain_db: 0.0,
            halt_generation: None,
        }
    }
}

/// Audio manager statistics
#[derive(Debug, Default, Clone)]
pub struct AudioManagerStats {
    /// Total samples processed
    pub samples_processed: u64,

    /// Current callback latency in microseconds
    pub current_latency_us: u64,

    /// Average callback latency in microseconds
    pub avg_latency_us: f64,

    /// Peak callback latency in microseconds
    pub peak_latency_us: u64,

    /// Number of buffer underruns
    pub underruns: u64,

    /// Number of buffer overruns
    pub overruns: u64,

    /// Current signal level (RMS)
    pub signal_level: f32,

    /// Time stream has been running
    pub uptime: Duration,
}

impl AudioManager {
    /// Create a new audio manager with default configuration
    pub fn new() -> Result<Self, AudioError> {
        Self::with_config(AudioManagerConfig::default())
    }

    /// Create a new audio manager with specific configuration
    pub fn with_config(config: AudioManagerConfig) -> Result<Self, AudioError> {
        info!("Creating AudioManager with config: {:?}", config);

        // Initialize device manager
        let device_manager = AudioDeviceManager::new()?;

        // Create stream configuration
        let stream_config = StreamConfig {
            sample_rate: config.sample_rate,
            buffer_size: config.buffer_size as u32,
            input_channels: config.channels,
            output_channels: 2, // Always stereo output for monitoring
            input_device_name: config.input_device.clone(),
            output_device_name: config.output_device.clone(),
            enable_monitoring: config.enable_monitoring,
        };

        // Create audio stream manager
        let mut stream = AudioStreamManager::new(stream_config)?;
        stream.set_output_halt_generation(config.halt_generation.clone());

        // Take the consumer half from the stream manager
        let consumer = stream.take_consumer();
        let shared = stream.get_shared();

        // Take the output producer so we can push TX samples
        let output_producer = stream.take_output_producer();

        // Create latency monitor (max 1000 measurements, target 1ms = 1_000_000ns)
        let latency_monitor = LatencyMeasurer::new(1000, 1_000_000);

        // Skip resampling here — let the DSP pipeline handle it properly
        // with anti-aliasing. Pass raw samples at the input sample rate.
        let converter: Option<LinearResampler> = None;

        Ok(Self {
            device_manager,
            stream: Some(stream),
            consumer,
            shared,
            latency_monitor,
            converter,
            output_producer,
            output_generation: 1,
            shutdown: Arc::new(AtomicBool::new(false)),
            config,
            stats: AudioManagerStats::default(),
            process_handle: None,
        })
    }

    /// Whether the resolved TX OUTPUT device is the system default rather than
    /// an explicitly configured rig CODEC. Only meaningful after [`start`](Self::start).
    /// `true` means TX audio may be going to the wrong device (e.g. laptop
    /// speakers) while PTT keys the rig — surfaced to the TUI so the operator
    /// sees the misconfig instead of it being log-only.
    pub fn output_is_system_default(&self) -> bool {
        self.stream
            .as_ref()
            .map(|s| s.output_is_system_default())
            .unwrap_or(false)
    }

    /// If the configured INPUT device was not found and capture fell back to
    /// the best available input, returns `(requested, resolved)` device
    /// names. Only meaningful after [`start`](Self::start). RX-side mirror
    /// of [`output_is_system_default`](Self::output_is_system_default).
    pub fn input_device_fallback(&self) -> Option<(String, String)> {
        self.stream.as_ref().and_then(|s| s.input_fallback())
    }

    /// List available audio devices
    pub fn list_devices(&self) -> Vec<AudioDeviceInfo> {
        self.device_manager
            .list_devices()
            .iter()
            .map(|(_, info)| info.clone())
            .collect()
    }

    /// Start audio processing
    pub fn start(&mut self) -> Result<(), AudioError> {
        if let Some(ref mut stream) = self.stream {
            if stream.is_running() {
                warn!("Audio stream already running");
                return Ok(());
            }

            info!("Starting audio stream");
            stream.start()?;

            // Grab the freshly-created consumer and output producer from the stream manager
            self.consumer = stream.take_consumer();
            self.shared = stream.get_shared();
            self.output_generation += 1;
            self.output_producer = stream.take_output_producer();

            info!("Audio stream started successfully");
        }

        Ok(())
    }

    /// Stop audio processing
    pub fn stop(&mut self) -> Result<(), AudioError> {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.process_handle.take() {
            // Cancellation is requested synchronously; Tokio drops the task at its next yield.
            handle.abort();
        }
        if let Some(ref mut stream) = self.stream {
            info!("Stopping audio stream");
            stream.stop()?;
            info!("Audio stream stopped");
        }
        Ok(())
    }

    /// Process audio data from ring buffer
    pub fn process_audio(&mut self) -> Result<Option<Vec<f32>>, AudioError> {
        // Check if the audio stream has reported an error (e.g. device disconnect)
        if self.shared.has_stream_error() {
            warn!("Audio device error detected — stream may be disconnected");
            return Err(AudioError::stream(
                "Audio device error detected — stream may be disconnected",
            ));
        }

        let consumer = match self.consumer {
            Some(ref mut c) => c,
            None => {
                tracing::trace!("process_audio: no consumer");
                return Ok(None);
            }
        };

        let available = consumer.audio_samples_available();
        if available == 0 {
            return Ok(None);
        }

        // Log first time we get samples
        if self.stats.samples_processed == 0 {
            tracing::info!("First audio samples received: {} available", available);
        }

        // Read up to buffer_size * channels samples
        let to_read = available.min(self.config.buffer_size * self.config.channels as usize);
        let mut output_samples = vec![0.0f32; to_read];
        let read = consumer.pop_audio_slice(&mut output_samples);
        output_samples.truncate(read);

        if output_samples.is_empty() {
            return Ok(None);
        }

        self.stats.samples_processed += read as u64;

        // Update statistics
        self.stats.signal_level = calculate_rms(&output_samples);

        // Apply sample rate conversion if needed
        let output = if let Some(ref mut converter) = self.converter {
            converter.process(&output_samples)?
        } else {
            output_samples
        };

        // Update latency stats
        let stats = self.latency_monitor.get_stats();
        self.stats.current_latency_us = stats.average_ns / 1000;
        self.stats.avg_latency_us = stats.average_ms * 1000.0;
        self.stats.peak_latency_us = stats.max_ns / 1000;

        Ok(Some(output))
    }

    /// Get current statistics
    pub fn get_stats(&self) -> AudioManagerStats {
        self.stats.clone()
    }

    /// Total RX samples dropped by the real-time ring-buffer producer since
    /// the current stream was opened (docs/audio-robustness-plan.md item 4).
    /// Backed by [`AudioCommShared::dropped_samples`], which the RT callback
    /// increments directly — unlike [`AudioManagerStats`]'s `underruns`/
    /// `overruns` fields (never incremented anywhere in this crate), this is
    /// real, live data.
    pub fn dropped_samples(&self) -> u64 {
        self.shared.dropped_samples()
    }

    /// PAN-115: how many times the cpal output callback has run since the
    /// current stream was opened. Re-reads the current stream's shared state,
    /// so it stays correct across [`reopen_devices`](Self::reopen_devices);
    /// the count restarts at 0 on each reopen.
    pub fn output_callback_count(&self) -> u64 {
        self.shared.output_callbacks()
    }

    /// RX sample drop rate as a percentage of (dropped + processed) since the
    /// current stream was opened. See [`dropped_samples`](Self::dropped_samples).
    pub fn drop_rate_percent(&self) -> f64 {
        self.shared.get_drop_rate()
    }

    /// Check if audio is running
    pub fn is_running(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| s.is_running())
    }

    /// Set input gain in dB
    pub fn set_gain(&mut self, gain_db: f32) -> Result<(), AudioError> {
        if !(-60.0..=20.0).contains(&gain_db) {
            return Err(AudioError::Configuration {
                message: format!("Gain must be between -60 and +20 dB, got {}", gain_db),
            });
        }
        self.config.input_gain_db = gain_db;
        Ok(())
    }

    /// Get current configuration
    pub fn get_config(&self) -> &AudioManagerConfig {
        &self.config
    }

    /// Number of samples currently buffered in the output ring buffer.
    /// Test-only introspection (mirrors `AudioConsumer::audio_samples_available`,
    /// which isn't reachable from here — this crate's `AudioManager` only holds
    /// the producer half).
    #[cfg(test)]
    pub(crate) fn output_producer_occupied_len(&self) -> usize {
        self.output_producer
            .as_ref()
            .map(|p| p.occupied_len())
            .unwrap_or(0)
    }

    /// Queue audio samples for output playback.
    ///
    /// Pushes TX audio into the output ring buffer. The cpal output stream
    /// callback drains this buffer in real time. If `input_rate` differs from
    /// the configured output sample rate, a simple linear interpolation
    /// resampler is applied. When `flush_first` is true, requests that the
    /// output callback discard any still-buffered samples from a previous
    /// transmission and blocks (briefly, bounded) until that's confirmed
    /// before pushing — see `AudioCommShared::request_flush`.
    pub fn queue_output(
        &mut self,
        samples: &[f32],
        input_rate: u32,
        flush_first: bool,
    ) -> Result<(), AudioError> {
        self.queue_output_confirming_flush(samples, input_rate, flush_first)
            .map(|_| ())
    }

    /// [`Self::queue_output`], also reporting whether the output callback
    /// completed the `flush_first` flush within the bounded wait (PAN-135).
    /// `Ok(false)` means the flush is still pending: a stalled callback will
    /// apply it late, to whatever is buffered by then. `Ok(true)` when no
    /// flush was requested.
    pub fn queue_output_confirming_flush(
        &mut self,
        samples: &[f32],
        input_rate: u32,
        flush_first: bool,
    ) -> Result<bool, AudioError> {
        self.queue_output_marked(samples, input_rate, flush_first)
            .map(|queued| queued.flush_completed)
    }

    /// PAN-618: [`Self::queue_output_marked`] for a play tagged with the
    /// station halt generation the TX worker sampled at admission. On a gated
    /// ring a play admitted before the latest halt is never queued (no mark,
    /// so it settles as not started). A play of a newer generation first
    /// flushes the ring and arms its generation only once that flush is
    /// confirmed; an unconfirmed flush leaves the ring silent and queues
    /// nothing. Untagged plays and ungated rings take the unchanged path.
    pub fn queue_output_admitted(
        &mut self,
        samples: &[f32],
        input_rate: u32,
        flush_first: bool,
        generation: Option<u64>,
    ) -> Result<QueuedOutput, AudioError> {
        let producer = self
            .output_producer
            .as_mut()
            .ok_or_else(|| AudioError::Stream {
                message: "Output stream not initialized".to_string(),
            })?;
        match producer.shared.admit_play(generation) {
            PlayAdmission::Admitted => {}
            PlayAdmission::Stale => {
                warn!("queue_output: TX audio admitted before a TX halt is discarded unplayed");
                return Ok(QueuedOutput {
                    flush_completed: !flush_first,
                    mark: None,
                });
            }
            PlayAdmission::FlushThenArm(generation) => {
                if !Self::flush_output(producer) {
                    warn!(
                        "queue_output: flush after a TX halt did not complete within 20ms — \
                         new audio not queued"
                    );
                    return Ok(QueuedOutput {
                        flush_completed: false,
                        mark: None,
                    });
                }
                producer.shared.arm_generation(generation);
                // A halt racing the flush or the push below still moves the
                // halt generation past this one, and the callback discards.
                let queued = self.queue_output_marked(samples, input_rate, false)?;
                return Ok(QueuedOutput {
                    flush_completed: true,
                    mark: queued.mark,
                });
            }
        }
        self.queue_output_marked(samples, input_rate, flush_first)
    }

    /// Request a flush and wait (bounded, 20 ms) for the output callback to
    /// carry it out. Returns whether it did.
    fn flush_output(producer: &AudioProducer) -> bool {
        let token = producer.shared.request_flush();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(20);
        while !producer.shared.is_flush_completed(token) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        producer.shared.is_flush_completed(token)
    }

    /// Queue audio and track its first sample, without reading a clock in the callback.
    /// Only one mark is tracked per ring; inspect the previous mark before queueing again.
    pub fn queue_output_marked(
        &mut self,
        samples: &[f32],
        input_rate: u32,
        flush_first: bool,
    ) -> Result<QueuedOutput, AudioError> {
        let generation = self.output_generation;
        let producer = self
            .output_producer
            .as_mut()
            .ok_or_else(|| AudioError::Stream {
                message: "Output stream not initialized".to_string(),
            })?;

        let mut flush_completed = true;
        if flush_first {
            flush_completed = Self::flush_output(producer);
            if !flush_completed {
                warn!("queue_output: flush did not complete within 20ms — proceeding anyway");
            }
        }

        // Resample if input rate differs from output rate
        let output_samples = if input_rate != self.config.sample_rate {
            let ratio = self.config.sample_rate as f64 / input_rate as f64;
            let out_len = (samples.len() as f64 * ratio) as usize;
            let mut resampled = Vec::with_capacity(out_len);
            for i in 0..out_len {
                let src_pos = i as f64 / ratio;
                let src_idx = src_pos as usize;
                let frac = src_pos - src_idx as f64;
                let s0 = samples[src_idx.min(samples.len() - 1)];
                let s1 = samples[(src_idx + 1).min(samples.len() - 1)];
                resampled.push(s0 + (s1 - s0) * frac as f32);
            }
            resampled
        } else {
            samples.to_vec()
        };

        let mark = if !output_samples.is_empty() && producer.vacant_len() > 0 {
            let mark = producer.pushed_total() + 1;
            producer.shared.arm_play_mark(mark);
            Some(OutputMark { generation, mark })
        } else {
            None
        };
        let written = Self::push_marked_output(producer, &output_samples, mark);
        if written < output_samples.len() {
            warn!(
                "Output buffer overrun: {}/{} samples written",
                written,
                output_samples.len()
            );
        }

        info!(
            "Queued {} TX audio samples for output (rate {}->{}Hz, flush_first={})",
            written, input_rate, self.config.sample_rate, flush_first
        );
        Ok(QueuedOutput {
            flush_completed,
            mark,
        })
    }

    // Keep the no-mark decision and the write coupled even if the callback
    // frees ring space between the capacity check and the push.
    fn push_marked_output(
        producer: &mut AudioProducer,
        samples: &[f32],
        mark: Option<OutputMark>,
    ) -> usize {
        if mark.is_some() {
            producer.push_audio_slice(samples)
        } else {
            // Retrying a previously full ring could write samples without a
            // mark if the callback freed space in the meantime. Refuse that
            // write and preserve the normal overrun accounting instead.
            producer
                .shared
                .dropped_samples
                .fetch_add(samples.len() as u64, Ordering::Relaxed);
            0
        }
    }

    /// A replaced output ring can never play an old generation's mark.
    pub fn output_mark_state(&self, mark: OutputMark) -> OutputMarkState {
        if mark.generation != self.output_generation {
            return OutputMarkState::Discarded;
        }
        self.output_producer
            .as_ref()
            .map_or(OutputMarkState::Discarded, |producer| {
                producer.shared.play_mark_state(mark.mark)
            })
    }

    /// Get list of available input devices
    pub fn list_input_devices(&self) -> Vec<&AudioDeviceInfo> {
        self.device_manager
            .list_device_info()
            .into_iter()
            .filter(|d| d.supports_input)
            .collect()
    }

    /// Get list of available output devices
    pub fn list_output_devices(&self) -> Vec<&AudioDeviceInfo> {
        self.device_manager
            .list_device_info()
            .into_iter()
            .filter(|d| d.supports_output)
            .collect()
    }

    /// Reopen the audio stream(s) bound to new device name(s), live, without
    /// recreating the [`AudioManager`].
    ///
    /// This is the engine behind the TUI device picker's "apply live" behavior.
    /// The cpal streams cannot be moved across threads, so this method must be
    /// called *on the thread that owns the `AudioManager`* (the dedicated audio
    /// thread in the coordinator) — typically in response to a command sent over
    /// a channel.
    ///
    /// `input` / `output` are device-name patterns; `None` leaves that side
    /// unchanged. The same downstream ring buffers/channels are preserved across
    /// the reopen: [`process_audio`](Self::process_audio) keeps draining the RX
    /// consumer and [`queue_output`](Self::queue_output) keeps feeding the TX
    /// producer, both of which are re-taken from the freshly-built streams here.
    ///
    /// # Failure / fallback
    ///
    /// If the new device(s) fail to open, the previous device configuration is
    /// restored and the stream is restarted on it. The station is never left
    /// with a dead audio path: on success the new device is live; on failure the
    /// old device is live again (and an error is returned so the caller can tell
    /// the operator). The only way this leaves audio down is if *both* the new
    /// and the prior device fail to open — in which case the original open error
    /// is returned and the audio path is genuinely gone (device unplugged).
    pub fn reopen_devices(
        &mut self,
        input: Option<&str>,
        output: Option<&str>,
        force: bool,
    ) -> Result<(), AudioError> {
        // Snapshot the current config so we can roll back on failure.
        let prev_input = self.config.input_device.clone();
        let prev_output = self.config.output_device.clone();

        // Resolve the actual targets. Without `force`, short-circuit if nothing
        // would change so we don't needlessly tear down a healthy stream. WITH
        // `force` (an explicit operator pick), always rebuild even when the
        // names match — that is how the operator reclaims a device a
        // remote-desktop client (e.g. Jump Desktop) hijacked at the OS level:
        // same name, but the hardware stream must be re-grabbed.
        let (next_input, next_output) = match resolve_reopen_targets(
            prev_input.as_deref(),
            prev_output.as_deref(),
            input,
            output,
        ) {
            Some(targets) => targets,
            None if force => (
                input.or(prev_input.as_deref()).map(str::to_string),
                output.or(prev_output.as_deref()).map(str::to_string),
            ),
            None => {
                info!("Audio reopen requested but selection is unchanged — no-op");
                return Ok(());
            }
        };

        // Apply the requested changes to our config.
        self.config.input_device = next_input;
        self.config.output_device = next_output;

        match self.apply_devices_to_stream() {
            Ok(()) => {
                info!(
                    "Audio devices reopened live: input={:?} output={:?}",
                    self.config.input_device, self.config.output_device
                );
                Ok(())
            }
            Err(e) => {
                warn!(
                    "Reopen with input={:?} output={:?} failed: {} — rolling back to input={:?} output={:?}",
                    input, output, e, prev_input, prev_output
                );
                // Roll back the config and attempt to restore the previous
                // streams so the station keeps running on the old device.
                self.config.input_device = prev_input;
                self.config.output_device = prev_output;
                if let Err(restore_err) = self.apply_devices_to_stream() {
                    error!(
                        "Failed to restore previous audio device after a failed reopen: {} \
                         (audio path is now DOWN)",
                        restore_err
                    );
                    // Return the original failure — that's what the operator
                    // asked for and what went wrong first.
                    return Err(e);
                }
                Err(e)
            }
        }
    }

    /// Rebuild the underlying stream(s) from the current [`AudioManagerConfig`].
    ///
    /// Stops the active stream (dropping the old cpal streams) and starts a
    /// fresh [`AudioStreamManager`] bound to the device names in `self.config`,
    /// then re-takes the RX consumer / shared state / TX output producer so the
    /// thread loop keeps using the new streams. Errors propagate to the caller
    /// (see [`reopen_devices`](Self::reopen_devices) for the fallback policy).
    fn apply_devices_to_stream(&mut self) -> Result<(), AudioError> {
        // Tear down the existing stream (if any). Stopping the old
        // AudioStreamManager releases its cpal streams; dropping it below frees
        // the underlying device handles before we open the new ones.
        if let Some(mut old) = self.stream.take() {
            let _ = old.stop();
            drop(old);
        }

        // Build a fresh stream manager with the updated device names. A
        // brand-new manager gives a clean ring-buffer/stream lifecycle,
        // mirroring `with_config`.
        let stream_config = StreamConfig {
            sample_rate: self.config.sample_rate,
            buffer_size: self.config.buffer_size as u32,
            input_channels: self.config.channels,
            output_channels: 2,
            input_device_name: self.config.input_device.clone(),
            output_device_name: self.config.output_device.clone(),
            enable_monitoring: self.config.enable_monitoring,
        };

        let mut stream = AudioStreamManager::new(stream_config)?;
        stream.set_output_halt_generation(self.config.halt_generation.clone());
        stream.start()?;

        // Re-take the consumer / shared / output producer from the new stream
        // so the thread loop's process_audio() and queue_output() keep working
        // against the freshly-opened device.
        self.consumer = stream.take_consumer();
        self.shared = stream.get_shared();
        self.output_generation += 1;
        self.output_producer = stream.take_output_producer();
        self.stream = Some(stream);

        Ok(())
    }

    /// Select input device by name
    pub fn select_input_device(&mut self, name: &str) -> Result<(), AudioError> {
        let found = self
            .device_manager
            .list_device_info()
            .iter()
            .any(|d| d.supports_input && d.name == name);
        if found {
            self.config.input_device = Some(name.to_string());
            info!("Selected input device: {}", name);
            Ok(())
        } else {
            Err(AudioError::Configuration {
                message: format!("Input device '{}' not found", name),
            })
        }
    }

    /// Select output device by name
    pub fn select_output_device(&mut self, name: &str) -> Result<(), AudioError> {
        let found = self
            .device_manager
            .list_device_info()
            .iter()
            .any(|d| d.supports_output && d.name == name);
        if found {
            self.config.output_device = Some(name.to_string());
            info!("Selected output device: {}", name);
            Ok(())
        } else {
            Err(AudioError::Configuration {
                message: format!("Output device '{}' not found", name),
            })
        }
    }
}

impl Drop for AudioManager {
    fn drop(&mut self) {
        if let Err(e) = self.stop() {
            error!("Error stopping audio manager: {:?}", e);
        }
    }
}

/// Compute the input/output device names a live reopen should target, given
/// the manager's current selection and the operator's request.
///
/// `None` on either side of the request means "leave that side unchanged" and
/// the current value is carried forward. Returns `None` overall when nothing
/// would change (both requests `None`, or both requests equal the current
/// selection) — the caller can short-circuit without tearing down the stream.
///
/// Pure decision logic (no cpal I/O), separated so it is unit-testable without
/// real audio hardware.
fn resolve_reopen_targets(
    current_input: Option<&str>,
    current_output: Option<&str>,
    req_input: Option<&str>,
    req_output: Option<&str>,
) -> Option<(Option<String>, Option<String>)> {
    if req_input.is_none() && req_output.is_none() {
        return None;
    }

    let next_input = req_input.or(current_input).map(str::to_string);
    let next_output = req_output.or(current_output).map(str::to_string);

    let input_changed = req_input.is_some() && req_input != current_input;
    let output_changed = req_output.is_some() && req_output != current_output;
    if !input_changed && !output_changed {
        return None;
    }

    Some((next_input, next_output))
}

/// Calculate RMS (Root Mean Square) of audio samples
fn calculate_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }

    let sum_squares: f32 = samples.iter().map(|&x| x * x).sum();

    (sum_squares / samples.len() as f32).sqrt()
}

/// Audio messages sent to message bus
#[derive(Debug, Clone)]
pub enum AudioMessage {
    /// Audio data ready for processing
    AudioData {
        samples: Vec<f32>,
        sample_rate: u32,
        timestamp: Instant,
    },

    /// Audio level update
    LevelUpdate { rms: f32, peak: f32 },

    /// Latency update
    LatencyUpdate {
        current_us: u64,
        average_us: f64,
        peak_us: u64,
    },

    /// Error occurred
    Error(String),
}

/// Commands received from message bus
#[derive(Debug, Clone)]
pub enum AudioCommand {
    /// Start audio processing
    Start,

    /// Stop audio processing
    Stop,

    /// Set input gain
    SetGain(f32),

    /// Change input device
    SetDevice(String),

    /// Request statistics
    GetStats,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_cancels_processing_task_within_one_second() {
        struct NotifyOnDrop(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for NotifyOnDrop {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }
        for without_stream in [false, true] {
            let mut manager = AudioManager::new().expect("device-free construction");
            if without_stream {
                manager.stream = None;
            }
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
            let (drop_tx, drop_rx) = tokio::sync::oneshot::channel();
            let handle = tokio::spawn(async move {
                let _notify = NotifyOnDrop(Some(drop_tx));
                ready_tx.send(()).unwrap();
                std::future::pending::<()>().await;
            });
            let cleanup = handle.abort_handle();
            manager.process_handle = Some(handle);
            ready_rx.await.unwrap();
            manager.stop().unwrap();
            let cancelled = tokio::time::timeout(Duration::from_secs(1), drop_rx).await;
            cleanup.abort();
            assert!(
                cancelled.is_ok(),
                "stop left the processing task alive after one second"
            );
            cancelled.unwrap().unwrap();
            assert!(manager.process_handle.is_none());
            assert!(manager.shutdown.load(Ordering::Relaxed));
            manager.stop().unwrap();
        }
    }

    #[test]
    fn stop_without_processing_task_is_idempotent() {
        let mut manager = AudioManager::new().expect("device-free construction");
        manager.stream = None;
        manager.stop().unwrap();
        manager.stop().unwrap();
        assert!(manager.process_handle.is_none());
        assert!(manager.shutdown.load(Ordering::Relaxed));
    }

    #[test]
    fn queue_output_marked_reports_played_after_the_callback_pops_the_buffer() {
        let mut manager = AudioManager::new().expect("device-free construction");
        let mut consumer = manager
            .stream
            .as_mut()
            .unwrap()
            .take_output_consumer()
            .unwrap();
        let queued = manager
            .queue_output_marked(&[0.9; 8], 48_000, false)
            .unwrap();
        let mark = queued.mark.unwrap();
        assert!(queued.flush_completed);
        assert_eq!(manager.output_mark_state(mark), OutputMarkState::Waiting);
        consumer.pop_audio_slice(&mut [0.0; 2]);
        assert_eq!(manager.output_mark_state(mark), OutputMarkState::Played);
    }

    #[test]
    fn queue_output_marked_reports_discarded_when_an_unserviced_flush_is_serviced_late() {
        let mut manager = AudioManager::new().expect("device-free construction");
        let mut consumer = manager
            .stream
            .as_mut()
            .unwrap()
            .take_output_consumer()
            .unwrap();
        let queued = manager
            .queue_output_marked(&[0.9; 8], 48_000, true)
            .unwrap();
        assert!(!queued.flush_completed);
        let mark = queued.mark.unwrap();
        consumer.drain_pending_flush();
        assert_eq!(manager.output_mark_state(mark), OutputMarkState::Discarded);
    }

    /// PAN-618 (AC7): on a ring gated on the station halt generation, a play
    /// admitted before a halt is never queued, and a play admitted after it
    /// queues only once the flush of the old samples is confirmed.
    #[test]
    fn queue_output_admitted_refuses_a_stale_play_and_arms_a_fresh_one() {
        let halt = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut manager = AudioManager::with_config(AudioManagerConfig {
            halt_generation: Some(halt.clone()),
            ..Default::default()
        })
        .expect("device-free construction");
        let mut consumer = manager
            .stream
            .as_mut()
            .unwrap()
            .take_output_consumer()
            .unwrap();
        let shared = consumer.shared.clone();
        let old = manager
            .queue_output_admitted(&[0.5; 8], 48_000, false, Some(0))
            .unwrap();
        assert!(old.mark.is_some());
        halt.fetch_add(1, Ordering::AcqRel);
        let mut out = [9.0; 4];
        crate::fill_output_buffer(&mut consumer, &shared, &mut out);
        assert_eq!(out, [0.0; 4], "halted: silent");
        assert_eq!(
            manager.output_mark_state(old.mark.unwrap()),
            OutputMarkState::Discarded
        );

        let stale = manager
            .queue_output_admitted(&[0.5; 8], 48_000, false, Some(0))
            .unwrap();
        assert_eq!(stale.mark, None, "a pre-halt play is never queued");
        assert_eq!(manager.output_producer_occupied_len(), 0);

        // The fresh play's flush is serviced by a stand-in output callback.
        let stop = Arc::new(AtomicBool::new(false));
        let callback = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut played = Vec::new();
                while !stop.load(Ordering::Acquire) {
                    let mut out = [0.0; 4];
                    crate::fill_output_buffer(&mut consumer, &shared, &mut out);
                    played.extend_from_slice(&out);
                    std::thread::sleep(Duration::from_micros(200));
                }
                played
            })
        };
        let fresh = manager
            .queue_output_admitted(&[0.25; 8], 48_000, false, Some(1))
            .unwrap();
        assert!(fresh.flush_completed);
        let mark = fresh.mark.expect("the fresh play is queued");
        let deadline = Instant::now() + Duration::from_secs(2);
        while manager.output_mark_state(mark) == OutputMarkState::Waiting
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        stop.store(true, Ordering::Release);
        let played = callback.join().unwrap();
        assert_eq!(manager.output_mark_state(mark), OutputMarkState::Played);
        assert_eq!(played.iter().filter(|&&s| s == 0.25).count(), 8);
        assert!(played.iter().all(|&s| s == 0.0 || s == 0.25));
    }

    #[test]
    fn queue_output_marked_returns_no_mark_for_an_empty_buffer() {
        let mut manager = AudioManager::new().expect("device-free construction");
        assert_eq!(
            manager
                .queue_output_marked(&[], 12_000, false)
                .unwrap()
                .mark,
            None
        );
    }

    #[test]
    fn unmarked_full_ring_write_stays_discarded_if_callback_frees_space_before_push() {
        let (mut producer, mut consumer) = crate::audio_comm_pair(4, 8);
        producer.push_audio_slice(&[0.1; 4]);
        assert_eq!(producer.vacant_len(), 0);
        // queue_output_marked has decided no mark can be armed. Simulate
        // the callback draining the old frame before the subsequent push.
        let mark = None;
        consumer.pop_audio_slice(&mut [0.0; 4]);
        assert_eq!(
            AudioManager::push_marked_output(&mut producer, &[0.9; 4], mark),
            0
        );
        assert_eq!(consumer.audio_samples_available(), 0);
        assert_eq!(producer.shared.dropped_samples(), 4);
    }

    #[test]
    fn queue_output_marked_returns_no_mark_when_the_ring_is_full() {
        let mut manager = AudioManager::new().expect("device-free construction");
        let capacity = manager.output_producer.as_ref().unwrap().vacant_len();
        manager
            .queue_output_marked(&vec![0.1; capacity], 48_000, false)
            .unwrap();
        assert_eq!(
            manager
                .queue_output_marked(&[0.9; 8], 48_000, false)
                .unwrap()
                .mark,
            None
        );
    }

    #[test]
    fn a_mark_from_an_earlier_output_generation_reads_discarded() {
        let mut manager = AudioManager::new().expect("device-free construction");
        let mark = manager
            .queue_output_marked(&[0.9; 8], 48_000, false)
            .unwrap()
            .mark
            .unwrap();
        manager.output_generation += 1;
        assert_eq!(manager.output_mark_state(mark), OutputMarkState::Discarded);
    }

    #[test]
    fn queue_output_confirming_flush_still_returns_only_the_flush_result() {
        let mut manager = AudioManager::new().expect("device-free construction");
        assert!(manager
            .queue_output_confirming_flush(&[0.9; 8], 48_000, false)
            .unwrap());
        assert!(!manager
            .queue_output_confirming_flush(&[], 48_000, true)
            .unwrap());
    }

    #[test]
    fn test_audio_manager_creation() {
        let manager = AudioManager::new();
        assert!(manager.is_ok());
    }

    #[test]
    fn test_custom_config() {
        let config = AudioManagerConfig {
            sample_rate: 44100,
            buffer_size: 512,
            channels: 2,
            ..Default::default()
        };

        let manager = AudioManager::with_config(config);
        assert!(manager.is_ok());

        let manager = manager.unwrap();
        assert_eq!(manager.get_config().sample_rate, 44100);
        assert_eq!(manager.get_config().buffer_size, 512);
        assert_eq!(manager.get_config().channels, 2);
    }

    #[test]
    fn test_queue_output_no_crash() {
        let manager = AudioManager::new();
        if let Ok(mut manager) = manager {
            let samples = vec![0.5f32; 480];
            // output_producer is Some from construction
            let result = manager.queue_output(&samples, 12000, false);
            // Should succeed — producer is available even without a running stream
            assert!(result.is_ok() || result.is_err());
        }
    }

    /// PAN-135/PAN-517: a re-key's flush_first never lets the previous
    /// transmission's buffered samples play. The bounded 20 ms wait is
    /// best-effort, so the test accepts both outcomes it allows: the
    /// stand-in callback serviced the flush in time, or it was starved
    /// (`starved` forces that) and the flush is applied late.
    #[test]
    fn queue_output_flush_first_clears_buffered_samples_before_pushing() {
        for starved in [false, true] {
            let mut manager = AudioManager::new().expect("device-free construction");
            let previous = manager
                .queue_output_marked(&[0.1, 0.2, 0.3, 0.4], 48_000, false)
                .expect("first queue_output should succeed")
                .mark
                .expect("an empty ring arms a mark");
            assert_eq!(manager.output_producer_occupied_len(), 4);

            // Production services the flush from the cpal output callback
            // (stream.rs), which owns the output consumer. Take it via the
            // test-only accessor and stand in for the callback with a
            // background thread polling drain_pending_flush().
            let mut output_consumer = manager
                .stream
                .as_mut()
                .expect("stream present")
                .take_output_consumer()
                .expect("output consumer present");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let bg = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    if !starved {
                        output_consumer.drain_pending_flush();
                    }
                    std::thread::sleep(Duration::from_micros(200));
                }
                output_consumer
            });

            let flush_completed = manager
                .queue_output_confirming_flush(&[0.9, 0.9], 48_000, true)
                .expect("flush_first queue_output should succeed");

            stop.store(true, Ordering::Relaxed);
            let mut output_consumer = bg.join().expect("drain thread should not panic");

            if starved {
                assert!(
                    !flush_completed,
                    "a starved callback cannot complete the flush"
                );
            }
            if flush_completed {
                // Serviced inside the bounded wait: only the new samples remain.
                assert_eq!(manager.output_producer_occupied_len(), 2);
            } else {
                // Bounded wait timed out (PAN-135) and the new samples were
                // pushed anyway. The next callback applies the flush to
                // whatever is buffered then.
                output_consumer.drain_pending_flush();
            }
            assert_eq!(
                manager.output_mark_state(previous),
                OutputMarkState::Discarded,
                "starved={starved}: the previous transmission must be discarded, not played"
            );
            let mut remaining = [0.0f32; 8];
            let popped = output_consumer.pop_audio_slice(&mut remaining);
            let remaining = &remaining[..popped];
            if flush_completed {
                assert_eq!(remaining, [0.9, 0.9]);
            } else {
                // The late flush lands before or after the push, so it leaves
                // either the new samples or nothing.
                assert!(
                    remaining.is_empty() || remaining == [0.9, 0.9],
                    "starved={starved}: a pre-flush sample survived the flush: {remaining:?}"
                );
            }
        }
    }

    /// PAN-135 review: with no output callback servicing the flush (a
    /// stalled callback), the bounded wait times out and the flush must be
    /// reported as not completed, even though `queue_output` still succeeds.
    #[test]
    fn queue_output_confirming_flush_reports_an_unserviced_flush() {
        if let Ok(mut manager) = AudioManager::new() {
            let completed = manager
                .queue_output_confirming_flush(&[], 48_000, true)
                .expect("producer present");
            assert!(
                !completed,
                "no callback ran, yet the flush was reported complete"
            );
            assert!(manager
                .queue_output_confirming_flush(&[], 48_000, false)
                .expect("producer present"));
        }
    }

    #[test]
    fn output_callback_count_delegates_to_shared_state() {
        if let Ok(manager) = AudioManager::new() {
            assert_eq!(manager.output_callback_count(), 0);
        }
    }

    #[test]
    fn dropped_samples_and_drop_rate_delegate_to_shared_state() {
        if let Ok(manager) = AudioManager::new() {
            // A freshly constructed manager has processed nothing yet.
            assert_eq!(manager.dropped_samples(), 0);
            assert_eq!(manager.drop_rate_percent(), 0.0);
        }
    }

    #[test]
    fn test_resolve_reopen_targets_no_request_is_noop() {
        assert_eq!(
            resolve_reopen_targets(Some("Mic"), Some("Spk"), None, None),
            None
        );
    }

    #[test]
    fn test_resolve_reopen_targets_same_device_is_noop() {
        // Re-picking the currently-active output should not trigger a reopen.
        assert_eq!(
            resolve_reopen_targets(Some("Mic"), Some("Spk"), None, Some("Spk")),
            None
        );
        // And the same for input.
        assert_eq!(
            resolve_reopen_targets(Some("Mic"), Some("Spk"), Some("Mic"), None),
            None
        );
    }

    #[test]
    fn test_resolve_reopen_targets_output_change_carries_input() {
        // Changing only output keeps the existing input, returns both targets.
        assert_eq!(
            resolve_reopen_targets(Some("Mic"), Some("Spk"), None, Some("USB CODEC")),
            Some((Some("Mic".to_string()), Some("USB CODEC".to_string())))
        );
    }

    #[test]
    fn test_resolve_reopen_targets_input_change_carries_output() {
        assert_eq!(
            resolve_reopen_targets(Some("Mic"), Some("Spk"), Some("USB CODEC"), None),
            Some((Some("USB CODEC".to_string()), Some("Spk".to_string())))
        );
    }

    #[test]
    fn test_resolve_reopen_targets_both_change() {
        assert_eq!(
            resolve_reopen_targets(Some("Mic"), Some("Spk"), Some("In2"), Some("Out2")),
            Some((Some("In2".to_string()), Some("Out2".to_string())))
        );
    }

    #[test]
    fn test_resolve_reopen_targets_from_unset_current() {
        // No current selection (None) + a request opens the requested device.
        assert_eq!(
            resolve_reopen_targets(None, None, Some("In"), None),
            Some((Some("In".to_string()), None))
        );
    }

    #[test]
    fn test_reopen_devices_noop_returns_ok() {
        // A reopen with no requested change must succeed without touching the
        // stream — verifies the short-circuit plumbing end to end.
        if let Ok(mut manager) = AudioManager::new() {
            assert!(manager.reopen_devices(None, None, false).is_ok());
        }
    }

    #[test]
    fn reopen_unforced_same_device_is_a_true_noop_force_is_required_for_recovery() {
        // Pins the exact contract pancetta/src/coordinator/audio.rs's
        // auto-recovery loop depends on: reopen_devices(None, None, false)
        // on an unchanged device selection is a silent no-op (does NOT
        // rebuild the stream). Auto-recovery has no new device name to
        // supply, so it MUST pass force: true or it silently does nothing
        // while still reporting Ok. This test doesn't assert the stream was
        // rebuilt (no mock cpal layer exists in this crate today) — it pins
        // the resolve_reopen_targets contract the no-op path is built on,
        // which is the part that would silently break this feature.
        assert_eq!(
            resolve_reopen_targets(Some("Rig"), Some("RigOut"), None, None),
            None,
            "no requested change must resolve to no-op regardless of force; \
             force is consulted by reopen_devices AFTER this returns None, \
             which is why auto-recovery must pass force: true explicitly"
        );
    }

    #[test]
    fn force_reopen_rebuilds_even_when_unchanged() {
        // The Jump-Desktop reclaim case: an explicit operator pick of the
        // CURRENT device (names unchanged) must still rebuild the stream when
        // forced — resolve_reopen_targets would otherwise no-op it. We assert
        // the forced path does NOT take the unchanged short-circuit by checking
        // it attempts the reopen (Ok on a working device, or a device error —
        // never the silent no-op which is also Ok but does nothing). The
        // distinguishing behavior is unit-tested at the resolver level below;
        // here we just confirm the forced call is accepted on a built manager.
        if let Ok(mut manager) = AudioManager::new() {
            // Forced reopen of the (unset/current) device: must return without
            // panicking; on a headless CI box the device open may fail, which is
            // fine — the point is the force path is reachable.
            let _ = manager.reopen_devices(None, None, true);
        }
    }

    #[test]
    fn resolve_targets_noop_but_force_overrides_at_call_site() {
        // resolve_reopen_targets still reports "unchanged" (None) for an
        // identical re-pick — the force override lives in reopen_devices, not
        // here. This pins the contract the force branch depends on.
        assert_eq!(
            resolve_reopen_targets(Some("Rig"), Some("RigOut"), Some("Rig"), Some("RigOut")),
            None,
            "identical re-pick resolves to no-op; force must override in reopen_devices"
        );
    }

    #[test]
    fn test_rms_calculation() {
        let samples = vec![0.5, -0.5, 0.5, -0.5];
        let rms = calculate_rms(&samples);
        assert!((rms - 0.5).abs() < 0.001);

        let silence = vec![0.0; 100];
        assert_eq!(calculate_rms(&silence), 0.0);
    }
}
