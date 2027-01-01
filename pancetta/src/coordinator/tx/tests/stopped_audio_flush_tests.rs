// PAN-642: a stopped transmission's unplayed audio is flushed after its
// unkey, so it cannot air under the next key-down.
//
// The worker tests apply every Audio message, in arrival order, through the
// production relay mapping (`TxAudioCommand::from_bus(..).apply(..)`) to a
// model output ring that appends unless told to flush and never drains. A
// stop that leaves its samples queued therefore shows up as leftover samples
// ahead of the next transmission's.
use super::worker_gate_tests::{request, worker_harness, worker_harness_with_config, Harness};
use super::*;
use crate::coordinator::audio::TxAudioCommand;
use crate::message_bus::{RigControlMessage, TransmitRequestItem, TxOrigin};
use crossbeam_channel::Receiver;
use pancetta_core::time::UtcTimestamp;
use pancetta_qso::TxAttemptId;
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// 20m: in-band under the default region-2 plan.
const IN_BAND_DIAL_HZ: u64 = 14_074_000;
const FRAME: &str = "CQ N0CALL FN20";

// ── The bounded stop flush (`flush_stopped_audio_confirmed`) ──

async fn take_flush_ack(rx: &Receiver<ComponentMessage>) -> DeliveryAck {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(message) = rx.try_recv() {
                if let MessageType::AudioFlush { ack, .. } = message.message_type {
                    return ack;
                }
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("audio flush must arrive")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_flush_returns_once_the_audio_thread_acks() {
    let bus = MessageBus::new(16).unwrap();
    let (_s, rx) = bus.create_channel(ComponentId::Audio).await.unwrap();
    let acked_at = Arc::new(std::sync::Mutex::new(None));
    let a2 = acked_at.clone();
    let consumer = tokio::spawn(async move {
        let ack = take_flush_ack(&rx).await;
        sleep(Duration::from_millis(30)).await;
        *a2.lock().unwrap() = Some(Instant::now());
        ack.complete(true);
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let out =
        flush_stopped_audio_confirmed(&bus, 12_000, &shutdown, StoppedAudio::OperatorHalt).await;
    let returned = Instant::now();
    consumer.await.unwrap();
    assert_eq!(out, FlushOutcome::Applied);
    assert!(
        returned >= acked_at.lock().unwrap().expect("acked"),
        "never ahead of the ack"
    );
}

#[tokio::test]
async fn unacknowledged_stop_flush_returns_after_the_floor() {
    let bus = MessageBus::new(16).unwrap();
    let (_s, _rx) = bus.create_channel(ComponentId::Audio).await.unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let start = tokio::time::Instant::now();
    let outcome =
        flush_stopped_audio_confirmed(&bus, 12_000, &shutdown, StoppedAudio::TuneStop).await;
    assert_eq!(outcome, FlushOutcome::Unconfirmed);
    assert!(start.elapsed() >= Duration::from_millis(250));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_interrupts_the_stop_flush() {
    let bus = MessageBus::new(16).unwrap();
    let (_s, _rx) = bus.create_channel(ComponentId::Audio).await.unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let s2 = shutdown.clone();
    let stopper = tokio::spawn(async move {
        sleep(Duration::from_millis(100)).await;
        s2.store(true, Ordering::Release);
    });
    let start = tokio::time::Instant::now();
    assert_eq!(
        flush_stopped_audio_confirmed(&bus, 12_000, &shutdown, StoppedAudio::Supersede).await,
        FlushOutcome::Shutdown
    );
    assert!(start.elapsed() < Duration::from_millis(300));
    stopper.await.unwrap();
}

#[tokio::test]
async fn stop_flush_into_a_full_audio_channel_returns_after_the_floor() {
    let bus = MessageBus::new(1).unwrap();
    let (_s, rx) = bus.create_channel(ComponentId::Audio).await.unwrap();
    assert!(bus
        .send_message_checked(ComponentMessage::new(
            ComponentId::Audio,
            ComponentId::Audio,
            MessageType::AudioData(Vec::new()),
            Instant::now(),
        ))
        .await
        .unwrap());
    let shutdown = Arc::new(AtomicBool::new(false));
    let start = tokio::time::Instant::now();
    assert_eq!(
        flush_stopped_audio_confirmed(&bus, 12_000, &shutdown, StoppedAudio::OperatorHalt).await,
        FlushOutcome::Unconfirmed
    );
    assert!(start.elapsed() >= Duration::from_millis(250));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(
        rx.len(),
        1,
        "all flush attempts dropped; original filler remains"
    );
}

// ── The real TX worker against a model output ring ──

/// What the tap saw, with each message's bus id (one global counter at
/// creation, so a smaller id was created first).
///
/// `pub(super)` items are shared with the PAN-644 sibling module
/// `host_suspend_tests`, which reuses this tap for its worker scenarios.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Ev {
    PttOn(u64),
    PttOff(u64),
    Play {
        id: u64,
        len: usize,
    },
    Flush(u64),
    Complete {
        id: u64,
        text: String,
        attempt_id: Option<TxAttemptId>,
        success: bool,
    },
    /// A QSO-channel `TxFrameNotSent` for the attempt that never aired.
    QsoNotSent {
        id: u64,
        text: String,
        attempt_id: Option<TxAttemptId>,
    },
    /// A QSO-channel `TxFrameSent` for a frame that aired.
    QsoSent {
        id: u64,
        text: String,
        attempt_id: Option<TxAttemptId>,
    },
}

/// Drains every channel the worker sends on and applies Audio messages to a
/// ring that appends unless told to flush.
pub(super) struct Tap {
    pub(super) audio_rx: Receiver<ComponentMessage>,
    pub(super) ring: VecDeque<f32>,
    pub(super) log: Vec<Ev>,
    pub(super) last_ptt_off_at: Option<Instant>,
    /// Each non-empty `AudioOutput`'s samples, in arrival order.
    pub(super) plays: Vec<Vec<f32>>,
    /// `false`: take every `AudioFlush` without completing its ack.
    pub(super) ack_flushes: bool,
    pub(super) held_acks: Vec<DeliveryAck>,
}

impl Tap {
    pub(super) async fn new(h: &Harness, ack_flushes: bool) -> Self {
        h.coordinator
            .operating_frequency_hz
            .store(IN_BAND_DIAL_HZ, Ordering::Relaxed);
        let (_, audio_rx) = h
            .coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Audio)
            .await
            .unwrap();
        Self {
            audio_rx,
            ring: VecDeque::new(),
            log: Vec::new(),
            last_ptt_off_at: None,
            plays: Vec::new(),
            ack_flushes,
            held_acks: Vec::new(),
        }
    }

    /// The relay's production mapping, onto the model ring.
    fn apply(&mut self, message_type: MessageType) {
        let Some(command) = TxAudioCommand::from_bus(message_type) else {
            return;
        };
        let ring = &mut self.ring;
        let result = command.apply(|samples: &[f32], _rate: u32, flush: bool| {
            if flush {
                ring.clear();
            }
            ring.extend(samples.iter().copied());
            Ok::<_, ()>((flush, Some(())))
        });
        if let Ok(Some(((), ack))) = result {
            ack.started(UtcTimestamp::now());
        }
    }

    fn pump(&mut self, h: &Harness) {
        while let Ok(m) = h.hamlib_rx.try_recv() {
            if let MessageType::RigControl(RigControlMessage::SetPtt { state }) = m.message_type {
                self.log.push(if state {
                    Ev::PttOn(m.id)
                } else {
                    self.last_ptt_off_at = Some(Instant::now());
                    Ev::PttOff(m.id)
                });
            }
        }
        while h.tui_rx.try_recv().is_ok() {}
        while let Ok(m) = h.qso_rx.try_recv() {
            match m.message_type {
                MessageType::QsoMessage(crate::message_bus::QsoMessage::TxFrameNotSent {
                    message_text,
                    attempt_id,
                    ..
                }) => self.log.push(Ev::QsoNotSent {
                    id: m.id,
                    text: message_text,
                    attempt_id,
                }),
                MessageType::QsoMessage(crate::message_bus::QsoMessage::TxFrameSent {
                    message_text,
                    attempt_id,
                    ..
                }) => self.log.push(Ev::QsoSent {
                    id: m.id,
                    text: message_text,
                    attempt_id,
                }),
                _ => {}
            }
        }
        while let Ok(m) = h.autonomous_rx.try_recv() {
            if let MessageType::TransmitComplete {
                success,
                message_text,
                attempt_id,
                ..
            } = m.message_type
            {
                self.log.push(Ev::Complete {
                    id: m.id,
                    text: message_text,
                    attempt_id,
                    success,
                });
            }
        }
        while let Ok(m) = self.audio_rx.try_recv() {
            let id = m.id;
            match m.message_type {
                message_type @ MessageType::AudioOutput { .. } => {
                    if let MessageType::AudioOutput { samples, .. } = &message_type {
                        if !samples.is_empty() {
                            self.log.push(Ev::Play {
                                id,
                                len: samples.len(),
                            });
                            self.plays.push(samples.clone());
                        }
                    }
                    self.apply(message_type);
                }
                MessageType::AudioFlush { ack, sample_rate } => {
                    self.log.push(Ev::Flush(id));
                    if self.ack_flushes {
                        self.apply(MessageType::AudioFlush { sample_rate, ack });
                    } else {
                        self.held_acks.push(ack);
                    }
                }
                _ => {}
            }
        }
    }

    /// Pump until `done` holds for the log, or `within` elapses.
    pub(super) async fn pump_until(
        &mut self,
        h: &Harness,
        within: Duration,
        done: impl Fn(&[Ev]) -> bool,
    ) -> bool {
        let deadline = Instant::now() + within;
        loop {
            self.pump(h);
            if done(&self.log) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// Pump for `duration`.
    pub(super) async fn pump_for(&mut self, h: &Harness, duration: Duration) {
        self.pump_until(h, duration, |_| false).await;
    }

    pub(super) fn plays(&self) -> Vec<u64> {
        self.log
            .iter()
            .filter_map(|e| match e {
                Ev::Play { id, .. } => Some(*id),
                _ => None,
            })
            .collect()
    }

    pub(super) fn flushes(&self) -> Vec<u64> {
        self.log
            .iter()
            .filter_map(|e| match e {
                Ev::Flush(id) => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// The first PTT-off created after `after`.
    pub(super) fn ptt_off_after(&self, after: u64) -> u64 {
        self.log
            .iter()
            .filter_map(|e| match e {
                Ev::PttOff(id) if *id > after => Some(*id),
                _ => None,
            })
            .min()
            .unwrap_or_else(|| panic!("no PTT-off after id {after}: {:?}", self.log))
    }

    /// The last PTT-on created before `before`.
    pub(super) fn ptt_on_before(&self, before: u64) -> u64 {
        self.log
            .iter()
            .filter_map(|e| match e {
                Ev::PttOn(id) if *id < before => Some(*id),
                _ => None,
            })
            .max()
            .unwrap_or_else(|| panic!("no PTT-on before id {before}: {:?}", self.log))
    }

    fn ring(&self) -> Vec<f32> {
        self.ring.iter().copied().collect()
    }

    /// PAN-644: the output callback finally runs on wake. Every flush the
    /// tap held is applied to the model ring — clearing it, exactly as the
    /// production callback's `drain_pending_flush` does at the top of its
    /// next invocation — and its ack settles Applied.
    pub(super) fn settle_held_flushes(&mut self) {
        for ack in self.held_acks.drain(..) {
            self.ring.clear();
            ack.complete(true);
        }
    }
}

pub(super) fn plays_count(log: &[Ev]) -> usize {
    log.iter().filter(|e| matches!(e, Ev::Play { .. })).count()
}

pub(super) fn has_ptt_off_after(log: &[Ev], after: u64) -> bool {
    log.iter()
        .any(|e| matches!(e, Ev::PttOff(id) if *id > after))
}

async fn request_tune(h: &Harness, duration_secs: u32) {
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Ft8Transmitter,
            MessageType::TuneRequest {
                duration_secs,
                tone_offset_hz: 1500.0,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
}

fn halt(h: &Harness) {
    h.coordinator
        .abort_current_tx
        .store(true, Ordering::Release);
}

#[tokio::test]
async fn vox_does_not_queue_audio_when_hamlib_loses_the_reservation() {
    let mut cfg = pancetta_config::Config::default();
    cfg.rig.ptt.method = pancetta_config::rig::PttMethod::Vox;
    let h = worker_harness_with_config(cfg).await;
    let mut tap = Tap::new(&h, true).await;
    h.coordinator
        .message_bus
        .test_confirm_key_downs
        .store(false, Ordering::Release);

    request(&h, FRAME).await;
    let (success, _, key_down_queued) =
        super::worker_gate_tests::await_completion(&h, FRAME, Duration::from_secs(45)).await;
    tap.pump_for(&h, Duration::from_millis(20)).await;
    assert!(
        key_down_queued,
        "the worker reached the reservation request"
    );
    assert_eq!(success, Some(false));
    assert!(
        tap.plays.is_empty(),
        "no waveform may key an unreserved VOX route"
    );
}

/// Ticket scenario 1 (AC1): a 12 s tune stopped early with a frame queued
/// behind it. The tune's unkey precedes one flush, which precedes the
/// frame's key-down, and the ring then holds exactly the frame, from its
/// first sample. Before PAN-642 the 12 s tone stayed ahead of the frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tune_stopped_early_leaves_the_next_frame_first_in_the_ring() {
    let h = worker_harness().await;
    let mut tap = Tap::new(&h, true).await;
    request_tune(&h, 12).await;
    assert!(
        tap.pump_until(&h, Duration::from_secs(5), |l| plays_count(l) == 1)
            .await,
        "the tune tone is queued: {:?}",
        tap.log
    );
    request(&h, FRAME).await;
    tap.pump_for(&h, Duration::from_millis(1500)).await;
    halt(&h);
    assert!(
        tap.pump_until(&h, Duration::from_secs(40), |l| plays_count(l) == 2)
            .await,
        "the queued frame plays: {:?}",
        tap.log
    );
    let plays = tap.plays();
    let (tone, frame) = (plays[0], plays[1]);
    let tune_off = tap.ptt_off_after(tone);
    let frame_on = tap.ptt_on_before(frame);
    let flushes = tap.flushes();
    assert_eq!(flushes.len(), 1, "exactly one AudioFlush: {:?}", tap.log);
    assert!(
        tune_off < flushes[0] && flushes[0] < frame_on,
        "tune PTT-off < AudioFlush < frame PTT-on: {:?}",
        tap.log
    );
    assert!(
        tap.ring() == tap.plays[1],
        "the ring holds exactly the frame ({} samples), not {} samples",
        tap.plays[1].len(),
        tap.ring.len()
    );
}

/// Ticket scenario 2 (AC2): a frame halted 3 s into playback, then a 2 s
/// tune 2 s later. The halt's unkey precedes one flush, which precedes the
/// tune's key-down, and only the tone is in the ring.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn halted_frame_leaves_only_the_tune_tone_in_the_ring() {
    let h = worker_harness().await;
    let mut tap = Tap::new(&h, true).await;
    request(&h, FRAME).await;
    assert!(
        tap.pump_until(&h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the frame plays: {:?}",
        tap.log
    );
    let frame = tap.plays()[0];
    tap.pump_for(&h, Duration::from_secs(3)).await;
    halt(&h);
    assert!(
        tap.pump_until(&h, Duration::from_secs(5), |l| has_ptt_off_after(l, frame))
            .await,
        "the halt unkeys: {:?}",
        tap.log
    );
    tap.pump_for(&h, Duration::from_secs(2)).await;
    request_tune(&h, 2).await;
    assert!(
        tap.pump_until(&h, Duration::from_secs(10), |l| plays_count(l) == 2)
            .await,
        "the tune tone is queued: {:?}",
        tap.log
    );
    let tone = tap.plays()[1];
    let halt_off = tap.ptt_off_after(frame);
    let tune_on = tap.ptt_on_before(tone);
    let flushes = tap.flushes();
    assert_eq!(flushes.len(), 1, "exactly one AudioFlush: {:?}", tap.log);
    assert!(
        halt_off < flushes[0] && flushes[0] < tune_on,
        "halt PTT-off < AudioFlush < tune PTT-on: {:?}",
        tap.log
    );
    assert!(
        tap.ring() == tap.plays[1],
        "the ring holds exactly the tone ({} samples), not {} samples",
        tap.plays[1].len(),
        tap.ring.len()
    );
}

/// AC4: with every flush ack held, a frame halted 1 s into playback still
/// settles its failed `TransmitComplete` within 1 s of the halt, not at
/// the end of the frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn halt_without_a_flush_ack_settles_within_a_second() {
    let h = worker_harness().await;
    let mut tap = Tap::new(&h, false).await;
    request(&h, FRAME).await;
    assert!(
        tap.pump_until(&h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the frame plays: {:?}",
        tap.log
    );
    tap.pump_for(&h, Duration::from_secs(1)).await;
    let halted_at = Instant::now();
    halt(&h);
    assert!(
        tap.pump_until(&h, Duration::from_secs(5), |l| l.iter().any(
            |e| matches!(e, Ev::Complete { text, success: false, .. } if text == FRAME)
        ))
        .await,
        "the halted frame settles: {:?}",
        tap.log
    );
    let settled = halted_at.elapsed();
    assert!(
        settled < Duration::from_secs(1),
        "settled {settled:?} after the halt"
    );
    assert!(!tap.flushes().is_empty(), "a flush was sent: {:?}", tap.log);
    assert!(!tap.held_acks.is_empty());
}

/// AC7: a tune that runs to its natural end queued nothing beyond its tone,
/// so it sends no flush.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tune_that_runs_to_completion_sends_no_flush() {
    let h = worker_harness().await;
    let mut tap = Tap::new(&h, true).await;
    request_tune(&h, 1).await;
    assert!(
        tap.pump_until(&h, Duration::from_secs(5), |l| plays_count(l) == 1)
            .await,
        "the tune tone is queued: {:?}",
        tap.log
    );
    let tone = tap.plays()[0];
    assert!(
        tap.pump_until(&h, Duration::from_secs(5), |l| has_ptt_off_after(l, tone))
            .await,
        "the tune unkeys: {:?}",
        tap.log
    );
    tap.pump_for(&h, Duration::from_millis(300)).await;
    assert!(tap.flushes().is_empty(), "no AudioFlush: {:?}", tap.log);
}

/// AC6: a Step 8 multi-TX supersede whose fold collides in frequency
/// requeues a single `TransmitRequest`. The supersede's unkey precedes one
/// flush, which precedes the successor's key-down, and the ring then holds
/// exactly the successor (before PAN-642 it was appended behind the whole
/// bundle).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bundle_supersede_to_a_single_frame_flushes_before_it_keys() {
    let mut cfg = pancetta_config::Config::default();
    cfg.autonomous.max_concurrent_qsos = 2;
    let h = worker_harness_with_config(cfg).await;
    let mut tap = Tap::new(&h, true).await;
    {
        let mut live = h.coordinator.active_tx_qsos.write().unwrap();
        live.insert(super::super::active_tx_qso_key("qso-a"));
        live.insert(super::super::active_tx_qso_key("qso-b"));
    }
    let item = |text: &str, offset: f64, qso: &str, attempt: u64| TransmitRequestItem {
        attempt_id: Some(pancetta_qso::TxAttemptId(attempt)),
        message_text: text.to_string(),
        frequency_offset: offset,
        qso_id: Some(qso.to_string()),
        origin: TxOrigin::Local,
        remote_client_key_id: None,
    };
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::MultiTransmitRequest {
                items: vec![
                    item("K1ABC W9XYZ FN20", 1000.0, "qso-a", 11),
                    item("K2DEF W9XYZ FN20", 1800.0, "qso-b", 12),
                ],
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
    assert!(
        tap.pump_until(&h, Duration::from_secs(40), |l| plays_count(l) == 1)
            .await,
        "the bundle plays: {:?}",
        tap.log
    );
    let now = UtcTimestamp::now();
    let parity = pancetta_core::slot::SlotParity::of_with_period(
        pancetta_core::slot::current_slot_start_with_period(now, pancetta_core::slot::SLOT_NS),
        pancetta_core::slot::SLOT_NS,
    );
    h.coordinator
        .message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: Some(pancetta_qso::TxAttemptId(8)),
                message_text: "K1ABC W9XYZ -10".to_string(),
                frequency_offset: 1780.0,
                qso_id: Some("qso-a".to_string()),
                tx_parity: Some(parity),
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
    assert!(
        tap.pump_until(&h, Duration::from_secs(40), |l| plays_count(l) == 2)
            .await,
        "the single successor plays: {:?}",
        tap.log
    );
    let plays = tap.plays();
    let (bundle, successor) = (plays[0], plays[1]);
    let supersede_off = tap.ptt_off_after(bundle);
    let successor_on = tap.ptt_on_before(successor);
    let flushes = tap.flushes();
    assert_eq!(flushes.len(), 1, "exactly one AudioFlush: {:?}", tap.log);
    assert!(
        supersede_off < flushes[0] && flushes[0] < successor_on,
        "supersede PTT-off < AudioFlush < successor PTT-on: {:?}",
        tap.log
    );
    assert!(
        tap.ring() == tap.plays[1],
        "the ring holds exactly the successor ({} samples), not {} samples",
        tap.plays[1].len(),
        tap.ring.len()
    );
}

// ── PAN-618 (AC6, AC7): a TX halt silences a VOX output ring at once ──
//
// The ring is the device-free production output ring gated on the station
// halt generation, and `pancetta_audio::fill_output_buffer` is the body of
// the real output callback. No worker, relay or flush runs between the halt
// and the callback, so these tests hold with both paused.

fn vox_halt_handles() -> crate::coordinator::tx_halt::TxHaltHandles {
    let halt = crate::coordinator::tx_halt::TxHaltHandles {
        abort_current_tx: Arc::new(AtomicBool::new(false)),
        autonomous_enabled: Arc::new(AtomicBool::new(true)),
        tx_policy: Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_core::TxPolicy::Full.as_u8(),
        )),
        vox_halt_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    };
    halt.set_audio_keyed(true);
    halt
}

fn vox_ring(
    halt: &crate::coordinator::tx_halt::TxHaltHandles,
) -> (pancetta_audio::AudioProducer, pancetta_audio::AudioConsumer) {
    pancetta_audio::audio_comm_pair_with_halt_gate(4096, 8, Some(halt.vox_halt_generation.clone()))
}

fn callback(
    producer: &pancetta_audio::AudioProducer,
    consumer: &mut pancetta_audio::AudioConsumer,
) -> [f32; 64] {
    let mut out = [9.0f32; 64];
    pancetta_audio::fill_output_buffer(consumer, &producer.shared, &mut out);
    out
}

fn vox_play(samples: Vec<f32>, tag: u64) -> TxAudioCommand {
    TxAudioCommand::from_bus(MessageType::AudioOutput {
        samples,
        sample_rate: 48_000,
        flush_first: false,
        playback_started: None,
        vox_generation: Some(tag),
    })
    .expect("a play")
}

#[test]
fn vox_halt_silences_the_next_audio_buffer() {
    let halt = vox_halt_handles();
    let (mut producer, mut consumer) = vox_ring(&halt);
    let tag = halt.vox_halt_generation.load(Ordering::Acquire);
    let play = vox_play(vec![0.5; 256], tag);
    assert_eq!(
        producer.shared.admit_play(play.vox_generation()),
        pancetta_audio::PlayAdmission::Admitted
    );
    producer.shared.arm_play_mark(1);
    producer.push_audio_slice(&[0.5; 256]);
    assert_eq!(callback(&producer, &mut consumer), [0.5; 64], "playing");

    // The rest of the frame, with a mark not yet reached.
    producer.shared.arm_play_mark(257);
    producer.push_audio_slice(&[0.5; 64]);
    halt.halt();
    assert_eq!(
        callback(&producer, &mut consumer),
        [0.0; 64],
        "the first callback after the halt is silent"
    );
    assert_eq!(consumer.audio_samples_available(), 0);
    assert_eq!(
        producer.shared.play_mark_state(257),
        pancetta_audio::OutputMarkState::Discarded,
        "the unplayed remainder settles as discarded"
    );
    // Nothing further plays while TX stays disabled, even if samples land.
    producer.push_audio_slice(&[0.5; 64]);
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);
}

#[test]
fn vox_halt_rejects_stale_audio_after_reenable() {
    let halt = vox_halt_handles();
    let (mut producer, mut consumer) = vox_ring(&halt);
    let old_tag = halt.vox_halt_generation.load(Ordering::Acquire);
    producer.push_audio_slice(&[0.5; 128]);
    // An old play still queued in the relay when the operator halts.
    let queued_old = vox_play(vec![0.5; 128], old_tag);
    halt.halt();
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);

    // Quick re-enable before the worker's flush is serviced.
    halt.tx_policy
        .store(pancetta_core::TxPolicy::Full.as_u8(), Ordering::Release);
    assert_eq!(
        producer.shared.admit_play(queued_old.vox_generation()),
        pancetta_audio::PlayAdmission::Stale,
        "re-enabling TX does not revive the aborted waveform"
    );
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);

    // A frame admitted after the re-enable flushes, arms and plays.
    let fresh_tag = halt.vox_halt_generation.load(Ordering::Acquire);
    let fresh = vox_play(vec![0.25; 64], fresh_tag);
    assert_eq!(
        producer.shared.admit_play(fresh.vox_generation()),
        pancetta_audio::PlayAdmission::FlushThenArm(fresh_tag)
    );
    let token = producer.shared.request_flush();
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);
    assert!(producer.shared.is_flush_completed(token));
    producer.shared.arm_generation(fresh_tag);
    producer.push_audio_slice(&[0.25; 64]);
    assert_eq!(callback(&producer, &mut consumer), [0.25; 64]);
}

#[tokio::test]
async fn live_vox_switch_updates_the_existing_output_ring() {
    use crate::coordinator::hamlib::HamlibReconnectRequest;
    use pancetta_audio::PlayAdmission;
    use pancetta_config::rig::PttMethod;

    let mut config = pancetta_config::Config::default();
    config.rig.interface.enabled = false;
    config.rig.ptt.method = PttMethod::Cat;
    let mut coordinator =
        crate::coordinator::tests::build_coordinator_with_config_and_replay(config, None).await;
    coordinator.start_hamlib_component().await.unwrap();
    let halt = coordinator.tx_halt_handles();
    let (mut producer, mut consumer) = pancetta_audio::audio_comm_pair_with_halt_gate(
        256,
        8,
        coordinator.output_halt_generation(),
    );
    let hardware_tag = halt.vox_halt_generation.load(Ordering::Acquire);
    producer.push_audio_slice(&[0.5; 128]);
    halt.halt();
    assert_eq!(callback(&producer, &mut consumer), [0.5; 64]);

    // The Rig Config picker applies through Hamlib without reopening audio.
    coordinator.config.write().await.rig.ptt.method = PttMethod::Vox;
    let (respond, response) = tokio::sync::oneshot::channel();
    coordinator
        .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond })
        .await;
    response.await.unwrap().unwrap();
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);
    assert_eq!(
        producer.shared.admit_play(Some(hardware_tag)),
        PlayAdmission::Stale
    );

    halt.tx_policy
        .store(pancetta_core::TxPolicy::Full.as_u8(), Ordering::Release);
    let vox_tag = halt.vox_halt_generation.load(Ordering::Acquire);
    assert_eq!(
        producer.shared.admit_play(Some(vox_tag)),
        PlayAdmission::FlushThenArm(vox_tag)
    );
    let token = producer.shared.request_flush();
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);
    assert!(producer.shared.is_flush_completed(token));
    producer.shared.arm_generation(vox_tag);
    producer.push_audio_slice(&[0.25; 128]);
    assert_eq!(callback(&producer, &mut consumer), [0.25; 64]);
    halt.halt();
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);

    coordinator.config.write().await.rig.ptt.method = PttMethod::Cat;
    let (respond, response) = tokio::sync::oneshot::channel();
    coordinator
        .handle_hamlib_reconnect_request(HamlibReconnectRequest { respond })
        .await;
    response.await.unwrap().unwrap();
    assert_eq!(
        producer.shared.admit_play(Some(vox_tag)),
        PlayAdmission::Stale
    );
    assert_eq!(callback(&producer, &mut consumer), [0.0; 64]);
    coordinator.shutdown().await.unwrap();
}
