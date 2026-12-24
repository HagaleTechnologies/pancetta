use super::audio::TxAudioCommand;
use anyhow::Result;
use geographiclib_rs::InverseGeodesic;
use pancetta_audio::{AudioManager, AudioManagerConfig};
use pancetta_core::time::UtcTimestamp;
use pancetta_ft8::{Ft8Config, Ft8Decoder};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::interval;
use tracing::{debug, error, info, span, warn, Level};

use crate::message_bus::{ComponentId, ComponentMessage, MessageType};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum ForwardOutcome {
    Sent,
    Dropped,
    Disconnected,
}

pub(crate) fn forward_or_drop<T>(
    tx: &crossbeam_channel::Sender<T>,
    item: T,
    timeout: Duration,
) -> ForwardOutcome {
    match tx.send_timeout(item, timeout) {
        Ok(()) => ForwardOutcome::Sent,
        Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => ForwardOutcome::Dropped,
        Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => ForwardOutcome::Disconnected,
    }
}

pub(crate) async fn forward_or_drop_async<T>(
    tx: &crossbeam_channel::Sender<T>,
    mut item: T,
    timeout: Duration,
) -> ForwardOutcome {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tx.try_send(item) {
            Ok(()) => return ForwardOutcome::Sent,
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                return ForwardOutcome::Disconnected;
            }
            Err(crossbeam_channel::TrySendError::Full(returned)) => item = returned,
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            return ForwardOutcome::Dropped;
        }
        tokio::time::sleep((deadline - now).min(Duration::from_millis(5))).await;
    }
}

pub(crate) const DECODE_FORWARD_TIMEOUT: Duration = Duration::from_millis(250);

/// One accumulated FT8/FT4 audio window handed from the DSP stage to the
/// decoder, tagged with `dial_hz`: the dial the DSP read in the audio batch
/// that completed the window (`dsp.rs`'s `cur_dial_hz`, Hz, 0 = unknown),
/// fixed when the window is built.
///
/// PAN-70: the DSP flushes its buffered audio whenever an established
/// nonzero dial reading changes to a different nonzero value, even by 1 Hz
/// within a band, so a window never holds audio the DSP saw on a different
/// known dial. The guarantee is per DSP observation, not per sample: audio
/// batches carry no dial tag, so audio queued before a retune, CAT readback
/// latency, and a move away and back between two reads are not detected.
///
/// PAN-67: decoding is real CPU work (FFT+LDPC) with a genuine wall-clock
/// gap between window-close and relay. A prior design read the *live*
/// operating-frequency atomic at relay time instead of carrying this
/// snapshot, so a decode already in flight when the operator switched
/// bands got mislabeled with the NEW band's frequency. Carrying `dial_hz`
/// with the samples themselves removes the race: whichever band the
/// window's audio came from is fixed the moment the window is built and
/// never re-derived from state that can change out from under it.
///
/// PAN-477: `slot` is the slot the DSP cut the window from, fixed when the
/// window is built. The decoder stamps parity, the desense slot, the
/// cross-time record's period and the A7 seed age from it and never
/// re-derives any of them from its own receipt time, which a clock step or
/// a queue wait can move into another slot.
#[derive(Debug, Clone)]
pub(crate) struct DecodeWindow {
    pub(crate) samples: Vec<f32>,
    pub(crate) dial_hz: u64,
    pub(crate) sweep: Option<GainCapturedWindow>,
    pub(crate) slot: WindowSlot,
}

/// PAN-477: the UTC slot a decode window's audio was cut from: the DSP
/// timer's deadline minus the decode phase (`dsp::decode_window_slot`), on
/// the slot period the DSP cut it with. A window cut just before a mode
/// switch keeps the period it was cut on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowSlot {
    /// The slot's UTC start (a boundary of `slot_ns`).
    pub(crate) start: UtcTimestamp,
    /// The slot period the DSP cut the window on (FT8 15e9, FT4 7.5e9 ns).
    pub(crate) slot_ns: i64,
}

impl WindowSlot {
    /// The cut slot's parity on its own period.
    pub(crate) fn parity(&self) -> pancetta_core::slot::SlotParity {
        pancetta_core::slot::SlotParity::of_with_period(self.start, self.slot_ns)
    }

    /// The slot start in Unix milliseconds, clamped at 0.
    pub(crate) fn start_ms(&self) -> u64 {
        self.start.as_millisecond().max(0) as u64
    }

    /// The slot length in milliseconds, at least 1.
    pub(crate) fn len_ms(&self) -> u64 {
        (self.slot_ns / 1_000_000).max(1) as u64
    }
}

/// Immutable source attribution for one admitted receive-gain measurement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GainCaptureMetadata {
    pub(crate) generation: u64,
    pub(crate) epoch: u64,
    pub(crate) tx_epoch: u64,
    pub(crate) source_slot: UtcTimestamp,
    pub(crate) dial_hz: u64,
    pub(crate) gain: super::gain_sweep::GainSetting,
}

#[derive(Debug, Clone)]
pub(crate) struct GainCapturedWindow {
    pub(crate) metadata: GainCaptureMetadata,
    /// Samples before UTC slot start belong to decoder lead-in only.
    pub(crate) settled_start: usize,
}

#[derive(Debug)]
pub(crate) struct GainCaptureCompletion {
    pub(crate) metadata: GainCaptureMetadata,
    pub(crate) noise_dbfs_per_hz: Option<f64>,
    pub(crate) messages: Vec<pancetta_ft8::DecodedMessage>,
    pub(crate) invalid_reason: Option<String>,
}

/// Coordinator owns admission and drains acknowledgements. Worker threads only
/// claim exact source slots and post completed or explicitly invalid records.
/// At most an hour of pending/invalid records and four completed decode records
/// are retained; a slow consumer cannot retain unbounded samples or messages.
#[derive(Default)]
pub(crate) struct GainCaptureRegistry {
    pending: std::collections::BTreeMap<i64, (GainCaptureMetadata, bool)>,
    completed: std::collections::VecDeque<GainCaptureCompletion>,
}

impl GainCaptureRegistry {
    pub(crate) fn admit(&mut self, metadata: GainCaptureMetadata) -> bool {
        let key = metadata.source_slot.as_millisecond();
        if self.pending.len() + self.completed.len() >= 240 || self.pending.contains_key(&key) {
            return false;
        }
        self.pending.insert(key, (metadata, false));
        true
    }

    pub(crate) fn claim(
        &mut self,
        slot: UtcTimestamp,
        dial_hz: u64,
        lead: f64,
        tx_epoch: u64,
    ) -> Option<GainCapturedWindow> {
        let (metadata, claimed) = self.pending.get_mut(&slot.as_millisecond())?;
        if *claimed {
            return None;
        }
        *claimed = true;
        let metadata = metadata.clone();
        if metadata.tx_epoch != tx_epoch {
            self.invalidate(&metadata, "transmission overlapped capture");
            return None;
        }
        if metadata.dial_hz != dial_hz {
            self.invalidate(&metadata, "dial changed before window completion");
            return None;
        }
        Some(GainCapturedWindow {
            metadata,
            settled_start: (lead * 12000.0).round() as usize,
        })
    }

    pub(crate) fn complete(&mut self, mut completion: GainCaptureCompletion) {
        let key = completion.metadata.source_slot.as_millisecond();
        if !self
            .pending
            .get(&key)
            .is_some_and(|(m, _)| m == &completion.metadata)
        {
            // Cancellation/generation replacement already acknowledged this slot.
            return;
        }
        self.pending.remove(&key);
        if self
            .completed
            .iter()
            .filter(|r| r.invalid_reason.is_none())
            .count()
            >= 4
        {
            completion.noise_dbfs_per_hz = None;
            completion.messages.clear();
            completion.invalid_reason = Some("sweep completion backpressure".into());
        }
        self.completed.push_back(completion);
    }

    pub(crate) fn invalidate(&mut self, metadata: &GainCaptureMetadata, reason: &str) {
        self.complete(GainCaptureCompletion {
            metadata: metadata.clone(),
            noise_dbfs_per_hz: None,
            messages: Vec::new(),
            invalid_reason: Some(reason.into()),
        });
    }

    pub(crate) fn invalidate_all(&mut self, reason: &str) {
        let metadata: Vec<_> = self.pending.values().map(|(m, _)| m.clone()).collect();
        for m in metadata {
            self.invalidate(&m, reason);
        }
    }

    pub(crate) fn take_completed(&mut self) -> Vec<GainCaptureCompletion> {
        self.completed.drain(..).collect()
    }
}

/// A decoded message paired with the dial frequency its SOURCE audio
/// window was captured on (see [`DecodeWindow`]) — carried unchanged from
/// decode through to the TUI relay so `DecodedMessageView::frequency` never
/// has to re-read live rig state at relay time.
#[derive(Debug, Clone)]
pub(crate) struct RelayedDecode {
    pub(crate) message: pancetta_ft8::DecodedMessage,
    pub(crate) dial_hz: u64,
    /// PAN-381: `WsjtxUdp` decodes reach only this channel, never the
    /// message bus.
    pub(crate) origin: DecodeOrigin,
}

/// PAN-381: where a [`RelayedDecode`] came from. `Native` is pancetta's own
/// receiver; `WsjtxUdp` is a same-host WSJT-X's Decode(2) datagram taken in
/// by the loopback decode listener, carrying the mode its glyph named. An
/// external decode is display and scoring only: it travels on
/// `ft8_to_tui_tx` and nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeOrigin {
    Native,
    WsjtxUdp {
        mode: pancetta_config::OperatingMode,
    },
}

/// PAN-316 (review H-28): the headless decode-drain record, DEBUG-only
/// so the default `pancetta=info,warn` filter writes no per-decode lines
/// in headless mode either — the ticket's promise must not depend on TUI
/// mode. Called from the headless drain loop; kept as one emitter so the
/// filter behaviour is drivable from tests through the production
/// formatting.
fn log_headless_decoded(msg: &pancetta_ft8::DecodedMessage) {
    debug!(
        "Decoded: {} (SNR: {:.0}, freq: {:.1} Hz)",
        msg.text, msg.snr_db, msg.frequency_offset
    );
}

type TerminalReceivers = (
    crossbeam_channel::Receiver<RelayedDecode>,
    crossbeam_channel::Receiver<Vec<Vec<f32>>>,
    crossbeam_channel::Receiver<f32>,
);

pub(crate) struct DecodePipelineHandles {
    pub(crate) audio_to_dsp_tx: crossbeam_channel::Sender<Vec<f32>>,
    pub(crate) audio_to_dsp_rx: crossbeam_channel::Receiver<Vec<f32>>,
    pub(crate) dsp_to_ft8_tx: crossbeam_channel::Sender<DecodeWindow>,
    pub(crate) dsp_to_ft8_rx: crossbeam_channel::Receiver<DecodeWindow>,
    pub(crate) ft8_to_tui_tx: crossbeam_channel::Sender<RelayedDecode>,
    ft8_to_tui_rx: Option<crossbeam_channel::Receiver<RelayedDecode>>,
    pub(crate) waterfall_tx: crossbeam_channel::Sender<Vec<Vec<f32>>>,
    waterfall_rx: Option<crossbeam_channel::Receiver<Vec<Vec<f32>>>>,
    pub(crate) audio_level_tx: crossbeam_channel::Sender<f32>,
    audio_level_rx: Option<crossbeam_channel::Receiver<f32>>,
    pub(crate) health_dsp_windows: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) health_last_rms: Arc<std::sync::atomic::AtomicU32>,
    pub(crate) health_total_decodes: Arc<std::sync::atomic::AtomicU64>,
    /// PAN-393: when the timed raw 48 kHz capture started. Set by the first
    /// DSP start with capture enabled and reused by every DSP supervisor
    /// restart, so a restart neither extends nor restarts the capture.
    pub(crate) raw_capture_start: Arc<std::sync::OnceLock<UtcTimestamp>>,
}

impl DecodePipelineHandles {
    pub(crate) fn new() -> Self {
        let (audio_to_dsp_tx, audio_to_dsp_rx) = crossbeam_channel::bounded(100);
        let (dsp_to_ft8_tx, dsp_to_ft8_rx) = crossbeam_channel::bounded(2);
        let (ft8_to_tui_tx, ft8_to_tui_rx) = crossbeam_channel::bounded(500);
        let (waterfall_tx, waterfall_rx) = crossbeam_channel::bounded(100);
        let (audio_level_tx, audio_level_rx) = crossbeam_channel::bounded(1);
        Self {
            audio_to_dsp_tx,
            audio_to_dsp_rx,
            dsp_to_ft8_tx,
            dsp_to_ft8_rx,
            ft8_to_tui_tx,
            ft8_to_tui_rx: Some(ft8_to_tui_rx),
            waterfall_tx,
            waterfall_rx: Some(waterfall_rx),
            audio_level_tx,
            audio_level_rx: Some(audio_level_rx),
            health_dsp_windows: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            health_last_rms: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            health_total_decodes: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            raw_capture_start: Arc::new(std::sync::OnceLock::new()),
        }
    }

    fn take_terminal_receivers(&mut self) -> Result<TerminalReceivers> {
        Ok((
            self.ft8_to_tui_rx
                .take()
                .ok_or_else(|| anyhow::anyhow!("FT8 terminal receiver already taken"))?,
            self.waterfall_rx
                .take()
                .ok_or_else(|| anyhow::anyhow!("waterfall terminal receiver already taken"))?,
            self.audio_level_rx
                .take()
                .ok_or_else(|| anyhow::anyhow!("audio-level terminal receiver already taken"))?,
        ))
    }
}

pub(crate) async fn register_decode_bus_channels(
    bus: &crate::message_bus::MessageBus,
) -> Result<()> {
    let _ = bus.get_or_create_channel(ComponentId::Dsp).await?;
    let _ = bus.get_or_create_channel(ComponentId::Ft8Decoder).await?;
    Ok(())
}

impl super::ApplicationCoordinator {
    /// Start the core pipeline with proper point-to-point channels.
    ///
    /// Creates direct crossbeam channels between components:
    ///   audio_tx -> dsp_rx  (raw audio)
    ///   dsp_tx   -> ft8_rx  (processed windows)
    ///   ft8_tx   -> tui_rx  (decoded messages)
    pub(crate) async fn start_pipeline(&mut self) -> Result<()> {
        self.init_decode_handles();
        let (ft8_to_tui_rx, waterfall_rx, audio_level_rx) = self
            .decode_handles
            .as_mut()
            .expect("decode handles initialized")
            .take_terminal_receivers()?;
        let handles = self.decode_handles()?;
        let audio_to_dsp_tx = handles.audio_to_dsp_tx.clone();
        let health_dsp_windows = handles.health_dsp_windows.clone();
        let health_total_decodes = handles.health_total_decodes.clone();
        let health_last_rms = handles.health_last_rms.clone();

        // TX audio channel: Ft8Transmitter -> Audio thread for playback
        let (tx_audio_tx, tx_audio_rx) = crossbeam_channel::bounded::<TxAudioCommand>(4);

        // Pipeline health tracking (atomics shared across threads). PAN-564:
        // the receive-audio flag is the coordinator's own field, so the
        // Autonomous task's health alerts read the same flag.
        let health_audio_alive = self.health_audio_alive.clone();

        let ft8lib_native = pancetta_ft8::ft8lib_is_available();
        info!(
            "Pipeline starting: ft8_lib={}, audio_device={}",
            if ft8lib_native {
                "native-C"
            } else {
                "stub (pure-Rust only)"
            },
            if self.headless { "stub" } else { "real" },
        );
        if !ft8lib_native {
            warn!(
                "ft8_lib C decoder NOT compiled in (ft8lib_stub) — decode recall is degraded. \
                 Fix: git submodule update --init && cargo build --release"
            );
        }

        // Also create message bus channels for control messages (hamlib, autonomous, etc.)
        let (_audio_bus_tx, audio_bus_rx) =
            self.message_bus.create_channel(ComponentId::Audio).await?;
        register_decode_bus_channels(&self.message_bus).await?;
        let (_tui_bus_tx, tui_bus_rx) = self.message_bus.create_channel(ComponentId::Tui).await?;

        if !ft8lib_native {
            let msg = ComponentMessage::new(
                ComponentId::Ft8Decoder,
                ComponentId::Tui,
                MessageType::DiagnosticEvent {
                    target: "decode.engine",
                    level: pancetta_core::DiagnosticLevel::Warn,
                    text:
                        "ft8_lib C decoder not compiled in (stub build) — decode recall degraded. \
                           Fix: git submodule update --init, then rebuild."
                            .to_string(),
                    qso_id: None,
                    callsign: None,
                },
                Instant::now(),
            );
            if let Err(e) = self.message_bus.send_message(msg).await {
                tracing::debug!("stub-build DiagnosticEvent relay failed (no TUI?): {e}");
            }
        }

        // --- Audio component ---
        self.start_audio_pipeline(audio_to_dsp_tx, tx_audio_rx)
            .await?;

        // --- Audio TX relay: message bus AudioOutput -> audio thread ---
        {
            let shutdown = self.shutdown_signal.clone();
            let handle = tokio::spawn(async move {
                info!("Audio TX relay started");
                while !shutdown.load(Ordering::Acquire) {
                    match audio_bus_rx.try_recv() {
                        Ok(message) => {
                            let source = message.source;
                            if let Some(command) = TxAudioCommand::from_bus(message.message_type) {
                                match &command {
                                    TxAudioCommand::Play {
                                        samples,
                                        sample_rate,
                                        ..
                                    } => info!(
                                        "Audio TX relay: {} samples at {} Hz from {:?}",
                                        samples.len(),
                                        sample_rate,
                                        source
                                    ),
                                    TxAudioCommand::Flush { .. } => {
                                        info!("Audio TX relay: disarm flush from {:?}", source)
                                    }
                                }
                                // A failed send drops the command and any flush ack in it,
                                // so a waiting TX worker sees `AckState::Dropped` at once.
                                if tx_audio_tx.send(command).is_err() {
                                    warn!("Audio TX relay: audio thread channel closed");
                                    break;
                                }
                            }
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) => {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                    }
                }
                info!("Audio TX relay stopped");
                Ok(())
            });
            self.named_task_handles.push((ComponentId::Audio, handle));
        }

        // --- DSP component ---
        self.start_dsp_pipeline().await?;

        // --- FT8 decoder component ---
        self.start_ft8_pipeline().await?;

        // --- TUI component ---
        if !self.headless {
            self.start_tui_pipeline(
                ft8_to_tui_rx,
                tui_bus_rx,
                waterfall_rx,
                audio_level_rx,
                health_audio_alive.clone(),
                health_dsp_windows.clone(),
                health_last_rms.clone(),
                health_total_decodes.clone(),
            )
            .await?;
        } else {
            // In headless mode, drain decoded messages / waterfall and log health
            let shutdown = self.shutdown_signal.clone();
            let health_audio_alive_hl = health_audio_alive.clone();
            let health_dsp_windows_hl = health_dsp_windows.clone();
            let health_total_decodes_hl = health_total_decodes.clone();
            let handle = tokio::spawn(async move {
                let mut last_health_log = Instant::now();
                while !shutdown.load(Ordering::Acquire) {
                    // Drain decoded messages
                    match ft8_to_tui_rx.try_recv() {
                        Ok(relayed) => {
                            log_headless_decoded(&relayed.message);
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) => {}
                        Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                    }

                    // Drain waterfall to prevent unbounded growth
                    while waterfall_rx.try_recv().is_ok() {}

                    // Periodic health logging (every 60 seconds)
                    if last_health_log.elapsed() >= Duration::from_secs(60) {
                        info!(
                            "Pipeline health: ft8_lib={}, dsp_windows={}, total_decodes={}, audio={}",
                            if pancetta_ft8::ft8lib_is_available() { "C" } else { "stub" },
                            health_dsp_windows_hl.load(Ordering::Relaxed),
                            health_total_decodes_hl.load(Ordering::Relaxed),
                            if health_audio_alive_hl.load(Ordering::Relaxed) { "alive" } else { "no-data" },
                        );
                        last_health_log = Instant::now();
                    }

                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(())
            });
            self.named_task_handles.push((ComponentId::Tui, handle));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message_bus::MessageBus;

    fn test_window_slot() -> WindowSlot {
        WindowSlot {
            start: UtcTimestamp::from_millisecond(0).unwrap(),
            slot_ns: pancetta_core::slot::SLOT_NS,
        }
    }

    #[tokio::test]
    async fn decode_bus_channels_register_idempotently() {
        let bus = MessageBus::new(64).expect("bus construction");
        register_decode_bus_channels(&bus)
            .await
            .expect("first registration should succeed");
        register_decode_bus_channels(&bus)
            .await
            .expect("re-registration must not error");
    }

    #[test]
    fn forward_or_drop_times_out_instead_of_blocking_when_full() {
        let (tx, _rx) = crossbeam_channel::bounded::<u8>(1);
        assert_eq!(
            forward_or_drop(&tx, 1, Duration::from_millis(10)),
            ForwardOutcome::Sent
        );
        let started = Instant::now();
        assert_eq!(
            forward_or_drop(&tx, 2, Duration::from_millis(10)),
            ForwardOutcome::Dropped
        );
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn async_forward_drops_a_full_decode_window_and_then_continues() {
        let (tx, rx) = crossbeam_channel::bounded::<u8>(2);
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        assert_eq!(
            forward_or_drop_async(&tx, 3, Duration::from_millis(10)).await,
            ForwardOutcome::Dropped
        );
        assert_eq!(rx.recv().unwrap(), 1);
        assert_eq!(
            forward_or_drop_async(&tx, 4, Duration::from_millis(10)).await,
            ForwardOutcome::Sent
        );
        assert_eq!(rx.iter().take(2).collect::<Vec<_>>(), vec![2, 4]);
    }

    #[test]
    fn forward_or_drop_reports_disconnected_when_all_receivers_dropped() {
        let (tx, rx) = crossbeam_channel::bounded::<u8>(1);
        drop(rx);
        assert_eq!(
            forward_or_drop(&tx, 1, Duration::from_millis(10)),
            ForwardOutcome::Disconnected
        );
    }

    #[test]
    fn retained_decode_handles_outlive_a_dead_stage() {
        let handles = DecodePipelineHandles::new();
        let dead_stage_rx = handles.audio_to_dsp_rx.clone();
        handles.audio_to_dsp_tx.send(vec![1.0; 4]).unwrap();
        std::thread::spawn(move || dead_stage_rx.recv().unwrap())
            .join()
            .unwrap();

        handles.audio_to_dsp_tx.send(vec![2.0; 4]).unwrap();
        assert_eq!(handles.audio_to_dsp_rx.recv().unwrap(), vec![2.0; 4]);
        handles
            .dsp_to_ft8_tx
            .send(DecodeWindow {
                samples: vec![0.0; 4],
                dial_hz: 14_074_000,
                sweep: None,
                slot: test_window_slot(),
            })
            .unwrap();
        assert!(handles.dsp_to_ft8_rx.recv().is_ok());
    }

    /// PAN-67: a window built from OLD-band audio must report the OLD
    /// band's frequency all the way to the TUI relay, even if a "band
    /// switch" (modeled here as mutating a shared atomic the way the real
    /// operating-frequency atomic does) happens between the window closing
    /// and the decoded message being relayed. `DecodeWindow`/`RelayedDecode`
    /// carry `dial_hz` by value through the channels, so nothing after
    /// window-close can overwrite it.
    #[test]
    fn decode_window_frequency_survives_a_band_switch_before_relay() {
        let handles = DecodePipelineHandles::new();
        let live_dial_hz = Arc::new(std::sync::atomic::AtomicU64::new(7_074_000));

        // Old-band window closes and is forwarded to the decoder stage,
        // tagged with the band it was actually captured on.
        handles
            .dsp_to_ft8_tx
            .send(DecodeWindow {
                samples: vec![0.1; 4],
                dial_hz: live_dial_hz.load(Ordering::Relaxed),
                sweep: None,
                slot: test_window_slot(),
            })
            .unwrap();

        let window = handles.dsp_to_ft8_rx.recv().unwrap();
        assert_eq!(window.dial_hz, 7_074_000);

        // Operator switches bands WHILE that window's decode is still in
        // flight — the live atomic flips, but the already-dispatched
        // window's captured `dial_hz` does not.
        live_dial_hz.store(14_074_000, Ordering::Relaxed);

        // Decode "finishes" after the switch and is relayed carrying the
        // window's own captured frequency, never the (now stale-for-it)
        // live atomic.
        let message = pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message::default(),
            -10.0,
            0.5,
            1500.0,
            0.1,
        );
        handles
            .ft8_to_tui_tx
            .send(RelayedDecode {
                message,
                dial_hz: window.dial_hz,
                origin: DecodeOrigin::Native,
            })
            .unwrap();

        let relayed = handles.ft8_to_tui_rx.as_ref().unwrap().recv().unwrap();
        assert_eq!(
            relayed.dial_hz, 7_074_000,
            "a decode from the old band's audio must keep the old band's \
             frequency even after the operator has already switched to a \
             new band"
        );
        assert_ne!(relayed.dial_hz, live_dial_hz.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod gain_sweep_capture_tests {
    use super::*;

    fn metadata(slot: i64, epoch: u64) -> GainCaptureMetadata {
        GainCaptureMetadata {
            generation: 1,
            epoch,
            tx_epoch: 0,
            source_slot: UtcTimestamp::from_parts(slot, 0).unwrap(),
            dial_hz: 14_074_000,
            gain: super::super::gain_sweep::GainSetting {
                preamp_db: 10,
                attenuator_db: 0,
            },
        }
    }

    #[test]
    fn decode_window_gain_epoch_survives_later_setting_and_band_change() {
        let mut registry = GainCaptureRegistry::default();
        let original = metadata(30, 1);
        assert!(registry.admit(original.clone()));
        let source = registry
            .claim(original.source_slot, original.dial_hz, 0.5, 0)
            .unwrap();
        assert!(registry.admit(metadata(45, 2)));
        // A result delayed past another admitted gain keeps its own source slot.
        registry.complete(GainCaptureCompletion {
            metadata: source.metadata,
            noise_dbfs_per_hz: Some(-90.0),
            messages: Vec::new(),
            invalid_reason: None,
        });
        let complete = registry.take_completed();
        assert_eq!(complete.len(), 1);
        assert_eq!(complete[0].metadata, original);
        assert_eq!(source.settled_start, 6000);
        assert!(
            complete[0].messages.is_empty(),
            "zero decodes remain a completed window"
        );
        // A dial change invalidates pending windows. Late old-band results cannot
        // turn an explicitly invalidated capture into a valid measurement.
        registry.invalidate_all("dial changed");
        registry.complete(GainCaptureCompletion {
            metadata: metadata(45, 2),
            noise_dbfs_per_hz: Some(-90.0),
            messages: Vec::new(),
            invalid_reason: None,
        });
        let complete = registry.take_completed();
        assert_eq!(complete.len(), 1);
        assert_eq!(complete[0].invalid_reason.as_deref(), Some("dial changed"));
    }

    #[test]
    fn decode_window_backpressure_is_explicit_and_bounded() {
        let mut registry = GainCaptureRegistry::default();
        for slot in 0..5 {
            let m = metadata(slot * 15, slot as u64);
            assert!(registry.admit(m.clone()));
            registry.complete(GainCaptureCompletion {
                metadata: m,
                noise_dbfs_per_hz: Some(-90.0),
                messages: Vec::new(),
                invalid_reason: None,
            });
        }
        let complete = registry.take_completed();
        assert_eq!(
            complete
                .iter()
                .filter(|r| r.invalid_reason.is_none())
                .count(),
            4
        );
        assert_eq!(
            complete[4].invalid_reason.as_deref(),
            Some("sweep completion backpressure")
        );
        assert!(complete[4].noise_dbfs_per_hz.is_none());
    }

    #[test]
    fn decode_window_discontinuity_and_pipeline_loss_never_count_as_silence() {
        for reason in [
            "clock discontinuity during capture",
            "decode pipeline backpressure",
            "missing audio",
        ] {
            let mut registry = GainCaptureRegistry::default();
            let m = metadata(30, 1);
            assert!(registry.admit(m.clone()));
            registry.invalidate(&m, reason);
            let complete = registry.take_completed();
            assert_eq!(complete.len(), 1);
            assert_eq!(complete[0].invalid_reason.as_deref(), Some(reason));
            assert!(complete[0].noise_dbfs_per_hz.is_none());
        }
    }

    #[test]
    fn decode_window_wrong_dial_or_duplicate_source_is_refused() {
        let mut registry = GainCaptureRegistry::default();
        let m = metadata(30, 1);
        assert!(registry.admit(m.clone()));
        assert!(!registry.admit(m.clone()));
        assert!(registry.claim(m.source_slot, 7_074_000, 0.5, 0).is_none());
        assert!(registry.take_completed()[0].invalid_reason.is_some());
    }
}

#[cfg(test)]
mod gain_sweep_tx_overlap_tests {
    use super::*;
    #[test]
    fn decode_window_transmission_after_gain_admission_invalidates_measurement() {
        let mut registry = GainCaptureRegistry::default();
        let slot = UtcTimestamp::from_parts(30, 0).unwrap();
        assert!(registry.admit(GainCaptureMetadata {
            generation: 1,
            epoch: 1,
            tx_epoch: 4,
            source_slot: slot,
            dial_hz: 14_074_000,
            gain: super::super::gain_sweep::GainSetting {
                preamp_db: 0,
                attenuator_db: 0
            },
        }));
        assert!(registry.claim(slot, 14_074_000, 0.5, 5).is_none());
        let complete = registry.take_completed();
        assert_eq!(complete.len(), 1);
        assert_eq!(
            complete[0].invalid_reason.as_deref(),
            Some("transmission overlapped capture")
        );
        assert!(complete[0].noise_dbfs_per_hz.is_none());
    }
}

#[cfg(test)]
mod headless_log_level_tests {
    use super::*;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn decoded_fixture(text: &str) -> pancetta_ft8::DecodedMessage {
        let ft8 = pancetta_ft8::Ft8Message {
            from_callsign: Some("K1ABC".into()),
            to_callsign: None,
            ..Default::default()
        };
        let mut message = pancetta_ft8::DecodedMessage::new(ft8, -8.0, 0.0, 412.0, 0.4);
        message.text = text.to_string();
        message
    }

    /// Drive the production headless drain emitter exactly as the drain
    /// loop does, under the given env filter.
    fn drain_forty(logs: LogBuffer, filter: &str) {
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(move || logs.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            for i in 0..40 {
                log_headless_decoded(&decoded_fixture(&format!("CQ K1ABC FN4{i}")));
            }
        });
    }

    #[test]
    fn headless_decode_log_respects_filter() {
        let quiet = LogBuffer::default();
        drain_forty(quiet.clone(), "pancetta=info,warn");
        let text = String::from_utf8(quiet.0.lock().unwrap().clone()).unwrap();
        assert!(
            !text.contains("Decoded:"),
            "forty headless decodes must write no per-decode line at the default filter: {text}"
        );
        assert!(text.is_empty(), "nothing at all should be written: {text}");

        let verbose = LogBuffer::default();
        drain_forty(verbose.clone(), "pancetta=debug,warn");
        let text = String::from_utf8(verbose.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.matches("Decoded:").count(), 40);
    }
}

/// PAN-381 test hook: hand a test the TUI decode receiver the relay would
/// otherwise take, so a coordinator-level test can watch exactly what the
/// WSJT-X decode listener puts on `ft8_to_tui_tx`. Placed after all
/// production code so the first `#[cfg(test)]` cutoff hides nothing.
#[cfg(test)]
impl super::ApplicationCoordinator {
    pub(crate) fn take_tui_decode_receiver_for_test(
        &mut self,
    ) -> crossbeam_channel::Receiver<RelayedDecode> {
        self.decode_handles
            .as_mut()
            .expect("decode handles initialized")
            .ft8_to_tui_rx
            .take()
            .expect("TUI decode receiver not yet taken")
    }
}
