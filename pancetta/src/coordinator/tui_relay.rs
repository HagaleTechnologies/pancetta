//! TUI relay + command-forwarding component.
//!
//! Two cooperating tasks plus the TUI runner itself live here:
//!
//! 1. **Decoded-message + bus relay** (`tui-relay` std::thread). Reads
//!    decoded FT8 messages, control-bus messages (autonomous status,
//!    frequency response, DX spots, status updates, errors), waterfall
//!    rows, and audio-level samples; converts each into the right
//!    `TuiMessage` variant; pushes to the TUI message channel. Runs as a
//!    std::thread (not tokio) to avoid runtime starvation when the FT8
//!    decoder is busy. Once every 2 seconds it also synthesizes a
//!    `PipelineHealth` snapshot from the shared atomics.
//!
//! 2. **Command-forwarding loop** (`tokio::spawn`). Reads
//!    `TuiCommand` from the runner (Space-to-call, frequency change, PTT
//!    toggle, start/stop CQ, etc.) and translates each into the right
//!    `MessageBus` message routed at the right component. Also drives
//!    the repeating-CQ timer when the operator presses 'c'.
//!
//! 3. **TUI runner** (`tokio::task::spawn_blocking`). Owns the terminal,
//!    runs ratatui's draw loop, and exits when the user quits — at which
//!    point we trigger global shutdown so the rest of the coordinator
//!    tears down cleanly.
//!
//! PAN-316 scheduling and retention policy: the relay thread blocks on
//! its input channels and the next deadline (see [`RelayDriver`]) — an
//! idle relay wakes only at the 2 s health tick, never on a poll timer.
//! The TUI output channel is UNBOUNDED, so a stalled TUI consumer never
//! blocks the relay or the bus drain: reliable events (decodes, QSO and
//! control traffic) are retained in memory, while low-value waterfall
//! and audio-level samples are dropped behind per-kind counters once the
//! output queue is at [`TUI_SAMPLE_QUEUE_LIMIT`]. This deliberately
//! trades memory for responsiveness: a connected-but-permanently-stalled
//! TUI can grow the reliable backlog without bound — there is no disk
//! spool and no arbitrary reliable-event eviction. A quit TUI is caught
//! by the coordinator shutdown flag within one health period.

use anyhow::Result;
use geographiclib_rs::InverseGeodesic;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, span, warn, Level};

use crate::message_bus::{ComponentId, ComponentMessage, MessageType};

/// Per-callsign decode memory kept by the relay loop. Entries live as long as
/// the TUI keeps a DX Hunter row (`App::cleanup_old_data`: 24 h), and the map
/// holds at most `RELAY_CACHE_CAP` entries, dropping the oldest first, so a
/// busy band or decoder-noise callsigns cannot grow it without limit.
const RELAY_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const RELAY_CACHE_CAP: usize = 4096;

struct RelayCache<K, V> {
    entries: std::collections::HashMap<K, (V, Instant)>,
    ttl: Duration,
    cap: usize,
}

impl<K: std::hash::Hash + Eq + Clone, V> Default for RelayCache<K, V> {
    fn default() -> Self {
        Self::new(RELAY_CACHE_TTL, RELAY_CACHE_CAP)
    }
}

impl<K: std::hash::Hash + Eq + Clone, V> RelayCache<K, V> {
    fn new(ttl: Duration, cap: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            ttl,
            cap,
        }
    }

    fn live(&self, at: Instant, now: Instant) -> bool {
        now.saturating_duration_since(at) <= self.ttl
    }

    fn insert(&mut self, key: K, value: V) {
        self.insert_at(key, value, Instant::now());
    }

    fn insert_at(&mut self, key: K, value: V, now: Instant) {
        self.entries.insert(key, (value, now));
        if self.entries.len() <= self.cap {
            return;
        }
        let ttl = self.ttl;
        self.entries
            .retain(|_, (_, at)| now.saturating_duration_since(*at) <= ttl);
        while self.entries.len() > self.cap {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.get_at(key, Instant::now())
    }

    fn get_at(&self, key: &K, now: Instant) -> Option<&V> {
        self.entries
            .get(key)
            .filter(|(_, at)| self.live(*at, now))
            .map(|(value, _)| value)
    }

    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        let now = Instant::now();
        self.entries
            .iter()
            .filter(move |(_, (_, at))| self.live(*at, now))
            .map(|(key, (value, _))| (key, value))
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Keep the last decoded grid for this exact callsign, band and origin during
/// the relay session. Report/acknowledgment frames omit it; a later grid from
/// the same origin replaces it. `external` is `true` for a same-host WSJT-X
/// decode, so neither origin fills a grid-less frame from the other's grid
/// (PAN-434).
fn display_grid(
    last_grids: &mut RelayCache<(String, String, bool), String>,
    call_sign: Option<&str>,
    grid: Option<&str>,
    dial_mhz: f64,
    external: bool,
) -> Option<String> {
    let Some(call) = call_sign else {
        return grid.map(str::to_owned);
    };
    let key = (
        call.to_owned(),
        pancetta_qso::utils::frequency_to_band(dial_mhz * 1_000_000.0),
        external,
    );
    if let Some(grid) = grid {
        last_grids.insert(key, grid.to_owned());
        Some(grid.to_owned())
    } else {
        last_grids.get(&key).cloned()
    }
}

/// The relay loop's cadence: health/readiness snapshots every 2 s. This
/// is also the longest the relay can take to notice shutdown (PAN-316).
const RELAY_HEALTH_PERIOD: Duration = Duration::from_secs(2);

/// How long a receive-gain save request may stay unanswered before the
/// relay reports it timed out. Extracted from the former inline loop
/// check so the deadline rule is testable with injected instants.
const GAIN_SAVE_TIMEOUT: Duration = Duration::from_secs(10);

/// How many input messages the relay may service in one scheduling step
/// before timers and shutdown are re-checked, so a firehose on one input
/// cannot starve health/readiness publication.
const RELAY_MAX_BATCH_ITERATIONS: usize = 64;

/// Queue length of the shared TUI output at which incoming waterfall and
/// audio-level samples stop being admitted. Reliable messages are never
/// subject to this threshold.
const TUI_SAMPLE_QUEUE_LIMIT: usize = 1000;

/// What a relay callback decided after handling one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelayFlow {
    Continue,
    /// Stop the relay loop: shutdown was observed or the TUI output
    /// channel is known-disconnected.
    Stop,
}

/// Low-value sample types that share the TUI output channel with
/// reliable events. Only these are dropped under output pressure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    Waterfall,
    AudioLevel,
}

/// Per-kind saturating drop counters for the lossy sample path.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SampleDropCounters {
    waterfall: u64,
    audio_level: u64,
}

impl SampleDropCounters {
    fn dropped(&self, kind: SampleKind) -> u64 {
        match kind {
            SampleKind::Waterfall => self.waterfall,
            SampleKind::AudioLevel => self.audio_level,
        }
    }

    fn record_drop(&mut self, kind: SampleKind) {
        match kind {
            SampleKind::Waterfall => self.waterfall = self.waterfall.saturating_add(1),
            SampleKind::AudioLevel => self.audio_level = self.audio_level.saturating_add(1),
        }
    }
}

/// Outcome of admitting one low-value sample onto the TUI output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleAdmission {
    Admitted,
    Dropped,
    /// Every receiver of the output channel is gone.
    OutputDisconnected,
}

/// Admit one low-value sample (waterfall rows / audio level) onto the
/// shared TUI output, or drop and count it while the queue is at the
/// pressure limit. Reliable events must never go through here: they use
/// blocking `send` on the same unbounded channel.
fn admit_tui_sample(
    tui_out: &crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
    kind: SampleKind,
    message: pancetta_tui::tui_runner::TuiMessage,
    drops: &mut SampleDropCounters,
) -> SampleAdmission {
    if tui_out.len() >= TUI_SAMPLE_QUEUE_LIMIT {
        drops.record_drop(kind);
        return SampleAdmission::Dropped;
    }
    match tui_out.try_send(message) {
        Ok(()) => SampleAdmission::Admitted,
        Err(crossbeam_channel::TrySendError::Full(_)) => {
            // Unreachable for the unbounded production channel, but keep
            // the lossy policy if that ever changes.
            drops.record_drop(kind);
            SampleAdmission::Dropped
        }
        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
            SampleAdmission::OutputDisconnected
        }
    }
}

/// PAN-85/PAN-316: forward a known US state only when it is new,
/// changed, or its previous send has expired or been evicted from the
/// bounded suppression cache. Both the decode and cluster-spot relay
/// paths go through this one policy; `now` is injected so tests drive
/// exact TTL/cap behaviour.
fn station_state_message(
    sent_states: &mut RelayCache<String, String>,
    callsign: &str,
    state: String,
    now: Instant,
) -> Option<pancetta_tui::tui_runner::TuiMessage> {
    let key = callsign.to_uppercase();
    if sent_states.get_at(&key, now) != Some(&state) {
        sent_states.insert_at(key, state.clone(), now);
        return Some(pancetta_tui::tui_runner::TuiMessage::StationState {
            callsign: callsign.to_string(),
            state,
        });
    }
    None
}

/// PAN-316: when a pending receive-gain save has expired. Absolute from
/// the request instant, matching the former inline loop check.
fn gain_save_expired(pending: &(u64, Instant, u64), now: Instant) -> bool {
    now.saturating_duration_since(pending.1) >= GAIN_SAVE_TIMEOUT
}

/// Message-handling hooks the PAN-316 relay driver calls. The production
/// relay thread implements this over its loop state ([`TuiRelayLoop`]);
/// tests implement it over counting harnesses, so the scheduling under
/// test is the same code the relay thread runs.
trait RelayDriverHost {
    /// Polled between scheduling steps; a true return stops the loop.
    fn shutdown(&self) -> bool;
    /// Absolute expiry of the outstanding receive-gain save request, if
    /// any. The driver waits no later than this deadline.
    fn gain_save_deadline(&mut self) -> Option<Instant>;
    /// A wait deadline passed with no input work. The host expires its
    /// receive-gain save here when it is due.
    fn on_deadline(&mut self) -> RelayFlow;
    fn on_decode(&mut self, relayed: super::pipeline::RelayedDecode) -> RelayFlow;
    fn on_bus(&mut self, message: ComponentMessage) -> RelayFlow;
    fn on_waterfall(&mut self, rows: Vec<Vec<f32>>) -> RelayFlow;
    fn on_audio(&mut self, level: f32) -> RelayFlow;
    fn on_health_tick(&mut self) -> RelayFlow;
}

/// Which relay input a selection came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Decode,
    Bus,
    Waterfall,
    Audio,
}

impl InputKind {
    fn name(self) -> &'static str {
        match self {
            InputKind::Decode => "FT8 decode",
            InputKind::Bus => "message bus",
            InputKind::Waterfall => "waterfall",
            InputKind::Audio => "audio level",
        }
    }
}

/// One serviced relay input message.
#[derive(Debug)]
enum SelectedRelayMessage {
    Decode(super::pipeline::RelayedDecode),
    Bus(ComponentMessage),
    Waterfall(Vec<Vec<f32>>),
    Audio(f32),
    /// The selected input was disconnected; the driver retires it.
    Disconnected(InputKind),
}

/// Registered crossbeam select indices for the relay's live inputs.
#[derive(Default)]
struct RelayInputOps {
    decode: Option<usize>,
    bus: Option<usize>,
    waterfall: Option<usize>,
    audio: Option<usize>,
}

impl RelayInputOps {
    fn is_empty(&self) -> bool {
        self.decode.is_none()
            && self.bus.is_none()
            && self.waterfall.is_none()
            && self.audio.is_none()
    }
}

/// Wake and deadline accounting, for tests and diagnostics.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RelayDriverStats {
    /// Blocking waits that returned (input work or a deadline).
    wait_returns: u64,
    /// Waits that returned because an input had work or disconnected.
    input_wakes: u64,
    /// Waits that returned because the deadline passed.
    timeout_wakes: u64,
    /// Health ticks fired.
    health_ticks: u64,
}

/// Scheduling core of the TUI relay (PAN-316): replaces the former 10 ms
/// sleep-poll loop. Blocks on the live input channels until the earlier
/// of the next input message, the next health deadline and the
/// outstanding receive-gain save deadline; retires disconnected inputs;
/// and drains bursts in bounded batches so timers and shutdown stay
/// re-checked. With no traffic the relay wakes only at deadlines.
struct RelayDriver {
    decode_rx: Option<crossbeam_channel::Receiver<super::pipeline::RelayedDecode>>,
    bus_rx: Option<crossbeam_channel::Receiver<ComponentMessage>>,
    waterfall_rx: Option<crossbeam_channel::Receiver<Vec<Vec<f32>>>>,
    audio_rx: Option<crossbeam_channel::Receiver<f32>>,
    health_period: Duration,
    max_batch_iterations: usize,
    /// Next absolute health deadline. Advances from the PREVIOUS
    /// deadline (not from whenever handling finished), and a late tick
    /// skips the missed periods instead of emitting a catch-up burst.
    next_health: Instant,
    stats: RelayDriverStats,
}

impl RelayDriver {
    fn new(
        health_period: Duration,
        decode_rx: Option<crossbeam_channel::Receiver<super::pipeline::RelayedDecode>>,
        bus_rx: Option<crossbeam_channel::Receiver<ComponentMessage>>,
        waterfall_rx: Option<crossbeam_channel::Receiver<Vec<Vec<f32>>>>,
        audio_rx: Option<crossbeam_channel::Receiver<f32>>,
    ) -> Self {
        Self {
            decode_rx,
            bus_rx,
            waterfall_rx,
            audio_rx,
            health_period,
            max_batch_iterations: RELAY_MAX_BATCH_ITERATIONS,
            next_health: Instant::now() + health_period,
            stats: RelayDriverStats::default(),
        }
    }

    /// Register the live inputs on a fresh select. Borrows each receiver
    /// field individually so the driver's stats stay mutable while the
    /// registration is alive.
    fn register_inputs<'a>(
        decode_rx: &'a Option<crossbeam_channel::Receiver<super::pipeline::RelayedDecode>>,
        bus_rx: &'a Option<crossbeam_channel::Receiver<ComponentMessage>>,
        waterfall_rx: &'a Option<crossbeam_channel::Receiver<Vec<Vec<f32>>>>,
        audio_rx: &'a Option<crossbeam_channel::Receiver<f32>>,
        sel: &mut crossbeam_channel::Select<'a>,
    ) -> RelayInputOps {
        RelayInputOps {
            decode: decode_rx.as_ref().map(|rx| sel.recv(rx)),
            bus: bus_rx.as_ref().map(|rx| sel.recv(rx)),
            waterfall: waterfall_rx.as_ref().map(|rx| sel.recv(rx)),
            audio: audio_rx.as_ref().map(|rx| sel.recv(rx)),
        }
    }

    /// Complete `selected` against whichever live input it reports.
    /// Shared borrows only; retirement happens in [`Self::dispatch`]
    /// once the registration borrows have ended.
    fn complete_selected(
        &self,
        selected: crossbeam_channel::SelectedOperation<'_>,
        index: usize,
        ops: &RelayInputOps,
    ) -> SelectedRelayMessage {
        if ops.decode == Some(index) {
            match selected.recv(self.decode_rx.as_ref().expect("live decode input")) {
                Ok(relayed) => SelectedRelayMessage::Decode(relayed),
                Err(_) => SelectedRelayMessage::Disconnected(InputKind::Decode),
            }
        } else if ops.bus == Some(index) {
            match selected.recv(self.bus_rx.as_ref().expect("live bus input")) {
                Ok(message) => SelectedRelayMessage::Bus(message),
                Err(_) => SelectedRelayMessage::Disconnected(InputKind::Bus),
            }
        } else if ops.waterfall == Some(index) {
            match selected.recv(self.waterfall_rx.as_ref().expect("live waterfall input")) {
                Ok(rows) => SelectedRelayMessage::Waterfall(rows),
                Err(_) => SelectedRelayMessage::Disconnected(InputKind::Waterfall),
            }
        } else if ops.audio == Some(index) {
            match selected.recv(self.audio_rx.as_ref().expect("live audio input")) {
                Ok(level) => SelectedRelayMessage::Audio(level),
                Err(_) => SelectedRelayMessage::Disconnected(InputKind::Audio),
            }
        } else {
            unreachable!("selected an input the relay never registered");
        }
    }

    /// Hand one serviced message to the host, or retire a disconnected
    /// input. A retired input is never registered again, so a gone
    /// producer cannot spin the loop.
    fn dispatch<H: RelayDriverHost>(
        &mut self,
        host: &mut H,
        message: SelectedRelayMessage,
    ) -> RelayFlow {
        match message {
            SelectedRelayMessage::Decode(relayed) => host.on_decode(relayed),
            SelectedRelayMessage::Bus(message) => host.on_bus(message),
            SelectedRelayMessage::Waterfall(rows) => host.on_waterfall(rows),
            SelectedRelayMessage::Audio(level) => host.on_audio(level),
            SelectedRelayMessage::Disconnected(kind) => {
                warn!(
                    "TUI relay: {} input channel disconnected, retiring it",
                    kind.name()
                );
                match kind {
                    InputKind::Decode => self.decode_rx = None,
                    InputKind::Bus => self.bus_rx = None,
                    InputKind::Waterfall => self.waterfall_rx = None,
                    InputKind::Audio => self.audio_rx = None,
                }
                RelayFlow::Continue
            }
        }
    }

    /// Fire the health tick and advance the deadline past `now`.
    fn fire_health<H: RelayDriverHost>(&mut self, host: &mut H) -> RelayFlow {
        self.stats.health_ticks += 1;
        let flow = host.on_health_tick();
        self.advance_health_deadline(Instant::now());
        flow
    }

    fn advance_health_deadline(&mut self, now: Instant) {
        while now >= self.next_health {
            self.next_health += self.health_period;
        }
    }

    /// Fire due timers: the receive-gain expiry hook when its deadline
    /// has passed, then the health tick. False stops the loop.
    fn fire_due_timers<H: RelayDriverHost>(&mut self, host: &mut H) -> bool {
        let now = Instant::now();
        if let Some(deadline) = host.gain_save_deadline() {
            if now >= deadline && host.on_deadline() == RelayFlow::Stop {
                return false;
            }
        }
        if now >= self.next_health && self.fire_health(host) == RelayFlow::Stop {
            return false;
        }
        true
    }

    /// One scheduling step of the relay loop (one iteration of the
    /// former polling loop). Returns false when the relay should stop.
    fn step<H: RelayDriverHost>(&mut self, host: &mut H) -> bool {
        if host.shutdown() || !self.fire_due_timers(host) {
            return false;
        }

        let mut deadline = self.next_health;
        if let Some(gain) = host.gain_save_deadline() {
            deadline = deadline.min(gain);
        }

        // The relay's only blocking wait: park until an input is ready or
        // the earlier deadline arrives. This is what an idle relay does
        // instead of the former 10 ms sleep (~100 wakeups/s).
        let selected = {
            let mut sel = crossbeam_channel::Select::new();
            let ops = Self::register_inputs(
                &self.decode_rx,
                &self.bus_rx,
                &self.waterfall_rx,
                &self.audio_rx,
                &mut sel,
            );
            if ops.is_empty() {
                // Every input is retired: nothing to select on. Park for
                // the remaining window; shutdown is re-checked right
                // after, so detection stays bounded by the health
                // period.
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                self.stats.wait_returns += 1;
                self.stats.timeout_wakes += 1;
                None
            } else {
                match sel.select_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(selected) => {
                        self.stats.wait_returns += 1;
                        self.stats.input_wakes += 1;
                        let index = selected.index();
                        Some(self.complete_selected(selected, index, &ops))
                    }
                    Err(crossbeam_channel::SelectTimeoutError) => {
                        self.stats.wait_returns += 1;
                        self.stats.timeout_wakes += 1;
                        None
                    }
                }
            }
        };

        match selected {
            None => !host.shutdown() && self.fire_due_timers(host),
            Some(message) => {
                if self.dispatch(host, message) == RelayFlow::Stop {
                    return false;
                }
                // Each bounded round checks every input once. A busy sample
                // channel cannot crowd a ready bus event out of the batch.
                for _ in 1..self.max_batch_iterations {
                    if host.shutdown() || !self.fire_due_timers(host) {
                        return false;
                    }
                    let mut worked = false;
                    macro_rules! drain_one {
                        ($receiver:ident, $variant:ident, $kind:ident) => {
                            if let Some(rx) = &self.$receiver {
                                let message = match rx.try_recv() {
                                    Ok(value) => Some(SelectedRelayMessage::$variant(value)),
                                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                                        Some(SelectedRelayMessage::Disconnected(InputKind::$kind))
                                    }
                                    Err(crossbeam_channel::TryRecvError::Empty) => None,
                                };
                                if let Some(message) = message {
                                    worked = true;
                                    if self.dispatch(host, message) == RelayFlow::Stop {
                                        return false;
                                    }
                                }
                            }
                        };
                    }
                    drain_one!(decode_rx, Decode, Decode);
                    drain_one!(bus_rx, Bus, Bus);
                    drain_one!(waterfall_rx, Waterfall, Waterfall);
                    drain_one!(audio_rx, Audio, Audio);
                    if !worked {
                        break;
                    }
                }
                !host.shutdown()
            }
        }
    }
}

/// Inputs of a station's latest decode, per exact callsign (PAN-94).
#[derive(Debug, Clone)]
struct RankInputs {
    grid: Option<String>,
    snr_db: f32,
    dial_mhz: f64,
}

/// The `last_rank_inputs` key for a decoded callsign: the DX Hunter row's call
/// (a resolved hash-render unwrapped, as `pancetta_tui`'s row key does), so a
/// station heard as both `6W/IK2HKT` and `<6W/IK2HKT>` keeps one entry — its
/// newest decode — and a QSO outcome rescores its single row once. The cache
/// pairs it with the decode's origin (`true` for a same-host WSJT-X decode,
/// PAN-381), so native and external inputs never replace each other.
fn rank_inputs_key(call: &str) -> String {
    pancetta_core::callsign::resolve_hash_render(call)
        .unwrap_or(call)
        .to_owned()
}

/// Rescore every row a terminal QSO outcome names from its latest decode's
/// inputs, so worked and failure history recorded at QSO end reach DX Hunter
/// before that station is decoded again. Rows match on resolved identity, so
/// a hash-rendered decode (`<PJ4/K1ABC>`) and the QSO's plain callsign find
/// each other in either direction. Empty when no matching callsign has been
/// decoded in this relay session.
fn outcome_rank_refresh(
    scorer: &pancetta_qso::PriorityScorer,
    last_inputs: &RelayCache<(String, bool), RankInputs>,
    callsign: &str,
) -> Vec<pancetta_tui::tui_runner::TuiMessage> {
    let identity = |call: &str| {
        pancetta_core::callsign::resolve_hash_render(&call.trim().to_uppercase()).map(str::to_owned)
    };
    let Some(target) = identity(callsign) else {
        return Vec::new();
    };
    last_inputs
        .iter()
        .filter(|((call, _), _)| identity(call).as_deref() == Some(target.as_str()))
        .filter_map(|((call, external), inputs)| {
            let (Some(score), Some(factors)) = display_rank(
                scorer,
                Some(call),
                inputs.grid.as_deref(),
                inputs.snr_db,
                inputs.dial_mhz,
            ) else {
                return None;
            };
            Some(pancetta_tui::tui_runner::TuiMessage::DxRankRefresh {
                callsign: call.clone(),
                score,
                factors,
                external: *external,
            })
        })
        .collect()
}

/// Capture score and explanation in one scoring call over the shared lookup.
fn display_rank(
    scorer: &pancetta_qso::PriorityScorer,
    call_sign: Option<&str>,
    grid: Option<&str>,
    snr_db: f32,
    dial_mhz: f64,
) -> (Option<u32>, Option<pancetta_qso::priority::PriorityFactors>) {
    let Some(call) = call_sign else {
        return (None, None);
    };
    let explained = scorer.score_tiered_explained(
        call,
        grid,
        snr_db.round().clamp(-128.0, 127.0) as i8,
        dial_mhz * 1_000_000.0,
    );
    (
        Some(explained.score.as_display_u32()),
        Some(explained.factors),
    )
}

/// PAN-341: the context the TX-policy command handlers (`g` cycle, Shift+Q
/// emergency stop, and `h` halt since PAN-666) need. Extracted from the
/// command-loop match arms into free functions so tests drive the exact
/// production path (atomic stores, QSO sends, TUI echoes, gateway relay)
/// without a terminal or a full coordinator — there is no command-loop test
/// harness (see the note at the loop's spawn).
pub(crate) struct TxPolicyCmdCtx {
    /// Bus for the QSO `StopCq`/`CancelAllQsos` sends and the additive
    /// `relay_to_gateway` policy relay.
    pub(crate) bus: crate::message_bus::MessageBus,
    /// `display_feed_enabled` gate read by `relay_to_gateway` (PAN-341).
    pub(crate) display_feed_enabled: Arc<std::sync::atomic::AtomicBool>,
    /// Canonical policy atomic (`Coordinator.tx_policy`).
    pub(crate) tx_policy: Arc<std::sync::atomic::AtomicU8>,
    /// `Coordinator.abort_current_tx` — set by `h` and when a cycle lands on
    /// Disabled.
    pub(crate) abort_current_tx: Arc<std::sync::atomic::AtomicBool>,
    /// Shift+Q's shared halt (abort + autonomous-off + Disabled).
    pub(crate) tx_halt: super::tx_halt::TxHaltHandles,
    /// The TX worker's keyed flag (`Coordinator.ptt_active`). Read with
    /// `bus.gain_tx_gate` through `spot_call::rig_is_keyed`, so Shift+Q
    /// (PAN-650), `h` and `g` landing on Disabled (PAN-666) unkey any
    /// key-down, a manual `p` one included.
    pub(crate) ptt_active: Arc<std::sync::atomic::AtomicBool>,
    /// Manual-CQ bookkeeping flag, cleared on every halt-to-Disabled path.
    pub(crate) cq_active: Arc<std::sync::atomic::AtomicBool>,
    /// Tune-tone deadline, cleared on every halt-to-Disabled path.
    pub(crate) tune_until: Arc<tokio::sync::RwLock<Option<tokio::time::Instant>>>,
    pub(crate) calibration_until: Arc<tokio::sync::RwLock<Option<tokio::time::Instant>>>,
    /// Best-effort TUI echo channel (bounded; headless sends are dropped).
    pub(crate) tui_msg_tx: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
}

const TUNE_DURATION_SECS: u32 = 12;
const TUNE_TONE_HZ: f64 = 1500.0;

struct CalibrationCmdCtx {
    bus: crate::message_bus::MessageBus,
    tx_policy: Arc<std::sync::atomic::AtomicU8>,
    tx_restart_inhibit: Arc<std::sync::atomic::AtomicU32>,
    drive: Arc<super::tx_drive::TxDrive>,
    tune_until: Arc<tokio::sync::RwLock<Option<tokio::time::Instant>>>,
    calibration_until: Arc<tokio::sync::RwLock<Option<tokio::time::Instant>>>,
    operating_frequency_hz: Arc<std::sync::atomic::AtomicU64>,
    split_tx_hz: Arc<std::sync::atomic::AtomicU64>,
    status_tx: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
}

async fn start_drive_calibration(ctx: &CalibrationCmdCtx) {
    let now = tokio::time::Instant::now();
    let running = ctx.calibration_until.read().await.is_some_and(|t| t > now);
    let tuning = ctx.tune_until.read().await.is_some_and(|t| t > now);
    let policy = pancetta_core::TxPolicy::from_u8(ctx.tx_policy.load(Ordering::Acquire));
    let capability = *ctx.bus.tx_meter_capability.lock().unwrap();
    let refusal = calibration_refusal(
        running,
        tuning,
        !policy.allows_any_tx() || ctx.tx_restart_inhibit.load(Ordering::Acquire) != 0,
        capability,
        ctx.drive.auto_enabled(),
    );
    if let Some(reason) = refusal {
        let _ = ctx
            .status_tx
            .send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component: "TX".to_string(),
                status: reason.to_string(),
                level: pancetta_core::DiagnosticLevel::Warn,
            });
        return;
    }
    let msg = ComponentMessage::new(
        ComponentId::Tui,
        ComponentId::Ft8Transmitter,
        MessageType::DriveCalibrationRequest {
            tone_offset_hz: TUNE_TONE_HZ,
        },
        Instant::now(),
    );
    if matches!(ctx.bus.send_message_checked(msg).await, Ok(true)) {
        *ctx.calibration_until.write().await =
            Some(now + Duration::from_secs(TUNE_DURATION_SECS as u64));
        let band =
            pancetta_core::Band::from_frequency(pancetta_qso::qso_manager::effective_tx_dial(
                ctx.operating_frequency_hz.load(Ordering::Acquire),
                ctx.split_tx_hz.load(Ordering::Acquire),
            ));
        let label = band.map_or_else(|| "this band".to_string(), |b| b.name().replace('m', " m"));
        let _ = ctx.status_tx.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
            component: "TX".to_string(),
            status: format!("Calibrating TX drive on {label} — stepping up from the floor until ALC onset (h halts)"),
            level: pancetta_core::DiagnosticLevel::Info,
        });
    } else {
        let _ = ctx
            .status_tx
            .send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component: "TX".to_string(),
                status: "Can't calibrate — transmitter is unavailable".to_string(),
                level: pancetta_core::DiagnosticLevel::Warn,
            });
    }
}

fn calibration_refusal(
    running: bool,
    tuning: bool,
    policy_blocked: bool,
    capability: Option<pancetta_core::tx_meter::TxMeterCapability>,
    auto_drive_enabled: bool,
) -> Option<&'static str> {
    if running {
        Some("Drive calibration already running (press h to halt)")
    } else if tuning {
        Some("Can't calibrate — a tune is running")
    } else if policy_blocked {
        Some("Can't calibrate — TX is DISABLED (press g to re-enable)")
    } else if capability.is_none() {
        Some("Can't calibrate — waiting for the rig's meter capability")
    } else if capability.is_some_and(|c| !c.alc) {
        Some("Can't calibrate — this rig does not report ALC over CAT")
    } else if !auto_drive_enabled {
        Some("Can't calibrate — set [audio.auto_drive] enabled = true first")
    } else {
        None
    }
}

/// `TuiCommand::CycleTxPolicy` (`g`): cycle Full → RespondOnly → Disabled →
/// Full, aborting the in-flight transmission and stopping the manual CQ when
/// the result is Disabled, then echo the new state to the TUI banner and —
/// PAN-341 — relay it to already-connected remote-gateway clients (same
/// additive dual-send pattern as ModeStatus, dispensa Q-0027).
///
/// PAN-666: landing on Disabled also unkeys the rig at once when the keyed
/// level reads keyed ([`unkey_if_keyed`], taken right after the abort store
/// and before any await), so a manual `p` key-down does not stay on the air
/// until the 14 s PTT safety watchdog. Its outcome is reported last
/// ([`report_unkey`]), after the `TX policy: <label>` line, so a
/// not-delivered warning is the line left showing.
pub(crate) async fn cycle_tx_policy(ctx: &TxPolicyCmdCtx) {
    let prev = pancetta_core::TxPolicy::from_u8(ctx.tx_policy.load(Ordering::Acquire));
    let next = prev.cycle();
    ctx.tx_policy.store(next.as_u8(), Ordering::Release);
    warn!(
        target: "tx.policy",
        "Operator cycled global TX policy: {} -> {}",
        prev.label(),
        next.label()
    );
    // Cycling to Disabled must abort the CURRENT transmission, not just gate
    // the next one. Set the same abort flag Shift+Q uses so the in-flight TX
    // (up to 12.64s of FT8, or an active tune) stops within ~50ms via the
    // worker's interruptible_sleep. Also cancel the manual CQ QSO so it stops
    // keep-calling (clearing the bookkeeping flag alone no longer stops TX —
    // the QSO owns it now). PAN-666: a manual `p` key-down has no worker
    // frame to abort, so unkey it here too, before the first await.
    let mut unkey = None;
    if next == pancetta_core::TxPolicy::Disabled {
        ctx.abort_current_tx.store(true, Ordering::Release);
        unkey = unkey_if_keyed(ctx);
        ctx.cq_active.store(false, Ordering::Relaxed);
        *ctx.tune_until.write().await = None;
        *ctx.calibration_until.write().await = None;
        let msg = ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Qso,
            MessageType::QsoMessage(crate::message_bus::QsoMessage::StopCq),
            Instant::now(),
        );
        if let Err(e) = ctx.bus.send_message(msg).await {
            warn!("Failed to cancel CQ QSO on TX disable: {}", e);
        }
    }
    // PAN-341: publish the resulting policy to service peers — including the
    // Disabled → Full recovery step after a halt. No-op when nobody needs the
    // display feed.
    super::remote_gateway::relay_to_gateway(
        &ctx.bus,
        &ctx.display_feed_enabled,
        ComponentId::Tui,
        MessageType::TxPolicyStatus { policy: next },
    )
    .await;
    let _ = ctx
        .tui_msg_tx
        .send(pancetta_tui::tui_runner::TuiMessage::TxPolicyUpdate { policy: next });
    let _ = ctx
        .tui_msg_tx
        .send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
            component: "TX".to_string(),
            status: format!("TX policy: {}", next.label()),
            level: pancetta_core::DiagnosticLevel::Info,
        });
    report_unkey(ctx, unkey, "TX policy Disabled").await;
}

/// PAN-650, PAN-666: a halt's unkey. When there is a Hamlib route and the
/// keyed level (`spot_call::rig_is_keyed`) reads keyed, sends one PTT-off
/// through the synchronous, lock-free `tx::send_ptt_command` (I10) and
/// returns its outcome; otherwise sends nothing and returns `None`. Call it
/// next to the halt's abort store, before any await, so nothing suspends
/// between the decision and the enqueue. It does not take `ptt_sync_gate`.
/// A TX worker frame still unkeys itself through `PttGuard::release` on the
/// abort flag (I12); this PTT-off is a duplicate `set_ptt(Off)` for it, as
/// `p` during a worker frame is.
fn unkey_if_keyed(ctx: &TxPolicyCmdCtx) -> Option<crate::message_bus::SendIfOutcome> {
    (ctx.bus.has_rig_route() && super::spot_call::rig_is_keyed(&ctx.ptt_active, &ctx.bus))
        .then(|| super::tx::send_ptt_command(&ctx.bus, ComponentId::Tui, false, || true))
}

/// PAN-650, PAN-666: reports a halt's [`unkey_if_keyed`] outcome. An enqueued
/// PTT-off sends the bus `TxStatus { active: false }` edge so the TX badge
/// clears at once; one rig control did not accept logs `"{halt}: …"` and
/// shows [`KEY_UP_NOT_DELIVERED`] instead. `None` (nothing keyed, or no
/// Hamlib route) sends and shows nothing.
async fn report_unkey(
    ctx: &TxPolicyCmdCtx,
    unkey: Option<crate::message_bus::SendIfOutcome>,
    halt: &str,
) {
    let Some(outcome) = unkey else {
        return;
    };
    let (edge, not_delivered) = manual_ptt_feedback(&ManualPttPress::KeyUp(outcome));
    if let Some(active) = edge {
        // The badge clears at once, through the relay's `TxIndicator`,
        // the same edge a second `p` press sends; the health tick heals
        // it if this send is lost.
        let _ = ctx
            .bus
            .send_message(ComponentMessage::new(
                ComponentId::Tui,
                ComponentId::Tui,
                MessageType::TxStatus { active },
                Instant::now(),
            ))
            .await;
    }
    if let Some(status) = not_delivered {
        tracing::error!(target: "operator.override", "{halt}: {status}");
        let _ = ctx
            .tui_msg_tx
            .send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component: "TX".to_string(),
                status,
                level: pancetta_core::DiagnosticLevel::Warn,
            });
    }
}

/// `TuiCommand::StopTx` (`h`, and `--plain` `stop` and end-of-input): abort
/// the in-flight TX without exiting or changing the TX policy. A TX worker
/// frame's interruptible sleep wakes within ~50 ms on the abort flag and
/// unkeys through `PttGuard::release` (I12); the worker resets the flag at
/// the start of each `try_recv` cycle so a stale `h` does not kill the next
/// legitimate TX. Also cancels the manual CQ QSO so it does not re-arm next
/// slot, and clears the tune and calibration trackers so their toggles
/// re-arm cleanly.
///
/// PAN-666: a manual `p` key-down has no worker frame to abort, so when the
/// keyed level reads keyed this also sends PTT-off at once
/// ([`unkey_if_keyed`], before any await), as Shift+Q does, instead of
/// leaving the carrier to the 14 s PTT safety watchdog.
///
/// The unkey comes just BEFORE the abort store. `h` leaves the policy open,
/// and the worker clears the abort flag before each keying, so with the
/// abort stored first a keying could clear it and then be cut by this
/// PTT-off with no abort to settle the frame unaired. In this order, every
/// keying whose PTT-on is ahead of this PTT-off in Hamlib's queue cleared
/// the flag before it, so it sees the abort stored here. (`g` and Shift+Q
/// store Disabled first, and the worker's pre-PTT hard mute refuses a
/// keying under Disabled.)
pub(crate) async fn halt_current_tx(ctx: &TxPolicyCmdCtx) {
    info!("TUI StopTx: halting current TX (F8)");
    let unkey = unkey_if_keyed(ctx);
    ctx.abort_current_tx.store(true, Ordering::Release);
    ctx.cq_active.store(false, Ordering::Relaxed);
    *ctx.tune_until.write().await = None;
    *ctx.calibration_until.write().await = None;
    report_unkey(ctx, unkey, "Halt TX").await;
    let msg = ComponentMessage::new(
        ComponentId::Tui,
        ComponentId::Qso,
        MessageType::QsoMessage(crate::message_bus::QsoMessage::StopCq),
        Instant::now(),
    );
    if let Err(e) = ctx.bus.send_message(msg).await {
        warn!("Failed to cancel CQ QSO on StopTx: {}", e);
    }
}

/// `TuiCommand::OperatorEmergencyStop` (Shift+Q): halt every TX path the
/// station can drive via the shared [`super::tx_halt::TxHaltHandles::halt`]
/// (synchronous and bus-free — nothing may suspend between the halt decision
/// and the policy store every PTT-on gate reads), clear local CQ/tune state,
/// echo Disabled to the TUI banner, and — PAN-341 — announce the Disabled
/// policy to remote peers BEFORE awaiting the durable QSO cancellation.
///
/// PAN-650: when the keyed level (`spot_call::rig_is_keyed`) reads keyed,
/// it also sends PTT-off through the lock-free `tx::send_ptt_command`
/// directly after the halt, before any await, as the SWR trip does. That
/// unkeys a manual `p` key-down at once instead of leaving it to the 14 s
/// PTT safety watchdog. A TX worker frame still unkeys itself through
/// `PttGuard::release` on the abort flag the halt stores (I12); this PTT-off
/// is a duplicate `set_ptt(Off)` for it, as `p` during a worker frame is.
/// An enqueued PTT-off clears the TX badge at once; one rig control did not
/// accept shows `KEY_UP_NOT_DELIVERED` instead ([`report_unkey`]). With
/// no Hamlib route it sends nothing and shows nothing: the route is
/// insert-once, so no key-down ever reached rig control and no watchdog
/// runs, and a worker frame on a station without one stops on the abort
/// alone, as `PttGuard::release` stands down with `NoRig`.
pub(crate) async fn emergency_stop(ctx: &TxPolicyCmdCtx) {
    warn!(
        target: "operator.override",
        "Operator emergency stop (Shift+Q): aborting TX, disabling autonomous, stopping CQ + tune"
    );
    ctx.tx_halt.halt();
    let unkey = unkey_if_keyed(ctx);
    ctx.cq_active.store(false, Ordering::Relaxed);
    *ctx.tune_until.write().await = None;
    *ctx.calibration_until.write().await = None;
    let _ = ctx
        .tui_msg_tx
        .send(pancetta_tui::tui_runner::TuiMessage::TxPolicyUpdate {
            policy: pancetta_core::TxPolicy::Disabled,
        });
    report_unkey(ctx, unkey, "Emergency stop").await;
    // PAN-341: peers learn the halt before the (awaiting) durable QSO
    // cancellation, after the safety gate is closed and local state cleared.
    super::remote_gateway::relay_to_gateway(
        &ctx.bus,
        &ctx.display_feed_enabled,
        ComponentId::Tui,
        MessageType::TxPolicyStatus {
            policy: pancetta_core::TxPolicy::Disabled,
        },
    )
    .await;
    // Clear the TX *source*, not just mute it: cancel every active QSO so
    // manual keep-calling (and any duplicate QSO objects) stops re-emitting
    // each slot. Without this, returning the policy to Full would resume the
    // runaway. This is the real fix for "h + k didn't stop it; only restart
    // did." Durable (PAN-251): a full QSO channel parks the cancel instead of
    // dropping it.
    if super::tx_halt::cancel_all_qsos(&ctx.bus, ComponentId::Tui).await
        == crate::message_bus::DurableDelivery::Dropped
    {
        warn!("Emergency stop: failed to send CancelAllQsos");
    }
}

/// Loop state of the production `tui-relay` thread (PAN-316). Owns every
/// capture the relay body used as closure locals of the old polling
/// loop, so the [`RelayDriverHost`] methods below are the exact former
/// inline loop arms. The [`RelayDriver`] owns the scheduling.
struct TuiRelayLoop {
    shutdown_flag: Arc<std::sync::atomic::AtomicBool>,
    live_config: Arc<tokio::sync::RwLock<pancetta_config::Config>>,
    tui_out: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
    pending_gain_save: Arc<std::sync::Mutex<Option<(u64, Instant, u64)>>>,
    gain_mutation_tx:
        tokio::sync::mpsc::UnboundedSender<(String, pancetta_config::rig::ReceiveGainPreset)>,
    gain_frequency: Arc<std::sync::atomic::AtomicU64>,
    /// PAN-439: live drive state and split TX dial for worker drive reports.
    tx_drive: Arc<super::tx_drive::TxDrive>,
    drive_split_tx_hz: Arc<std::sync::atomic::AtomicU64>,
    meter_capability: Arc<std::sync::Mutex<Option<pancetta_core::tx_meter::TxMeterCapability>>>,
    /// PAN-532: the latest mode switch, to drop a superseded retune confirmation.
    mode_dial: Arc<super::mode_dial::ModeDialState>,
    station_lookup: Arc<crate::priority_evaluator::CachedStationLookup>,
    station_coords: Option<(f64, f64)>,
    our_callsign: String,
    scorer: pancetta_qso::PriorityScorer,
    active_protocol_mode: Arc<std::sync::atomic::AtomicU8>,
    autonomous_gate: Arc<std::sync::atomic::AtomicBool>,
    /// PAN-85: last US state actually forwarded per uppercased callsign.
    /// PAN-316: bounded by the shared `RelayCache` policy (24 h TTL,
    /// 4,096 entries) instead of an unbounded HashMap.
    sent_states: RelayCache<String, String>,
    last_grids: RelayCache<(String, String, bool), String>,
    last_rank_inputs: RelayCache<(String, bool), RankInputs>,
    last_rig_state: Option<u8>,
    last_audio_default: Option<bool>,
    last_input_fallback: Option<bool>,
    rf_no_decode: super::health::RfNoDecodeMonitor,
    rf_no_decode_active: bool,
    input_silent_active: bool,
    readiness_publisher: super::readiness::ReadinessPublisher,
    readiness_sources: super::readiness::ReadinessSources,
    /// PAN-635: the title-bar TX badge, from the worker's and the manual
    /// toggle's edges, reconciled against the keyed level each health tick.
    tx_indicator: super::tx_indicator::TxIndicator,
    qso_upload_statuses: super::qso_upload_status::SharedUploadStatusRegistry,
    /// PAN-569: the heard-by snapshot the PSKReporter query task publishes,
    /// and the revision this relay last sent (display only, I49).
    heard_by: super::heard_by::SharedHeardBy,
    heard_by_sent: Option<u64>,
    health_audio_alive: Arc<std::sync::atomic::AtomicBool>,
    health_dsp_windows: Arc<std::sync::atomic::AtomicU64>,
    health_last_rms: Arc<std::sync::atomic::AtomicU32>,
    health_total_decodes: Arc<std::sync::atomic::AtomicU64>,
    decode_last_elapsed_ms: Arc<std::sync::atomic::AtomicU64>,
    decode_last_budget_exhausted: Arc<std::sync::atomic::AtomicBool>,
    rig_conn_state: Arc<std::sync::atomic::AtomicU8>,
    audio_output_default: Arc<std::sync::atomic::AtomicBool>,
    audio_input_fallback: Arc<std::sync::atomic::AtomicBool>,
    clock_skew: crate::clock_skew::ClockSkewShared,
    watchlist_pins: Arc<std::sync::Mutex<Vec<String>>>,
    watchlist_write_tx: tokio::sync::mpsc::UnboundedSender<ConfigFileWriteRequest>,
    watchlist_path: std::path::PathBuf,
    watchlist_is_toml: bool,
    persisted_pins: Vec<String>,
    pending_pin_writes: std::collections::VecDeque<
        tokio::sync::oneshot::Receiver<pancetta_config::ConfigResult<()>>,
    >,
    /// PAN-316: low-value samples dropped at the output pressure limit,
    /// summarized at most once per health tick at DEBUG.
    sample_drops: SampleDropCounters,
    sample_drops_last_reported: SampleDropCounters,
}

impl TuiRelayLoop {
    /// Forward one reliable event. The output channel is unbounded, so
    /// this never blocks on a stalled TUI consumer.
    fn forward(&self, message: pancetta_tui::tui_runner::TuiMessage) {
        let _ = self.tui_out.send(message);
    }

    /// Admit one low-value sample through the shared output, or stop the
    /// relay when the output channel is known-disconnected.
    fn admit_sample(
        &mut self,
        kind: SampleKind,
        message: pancetta_tui::tui_runner::TuiMessage,
    ) -> RelayFlow {
        match admit_tui_sample(&self.tui_out, kind, message, &mut self.sample_drops) {
            SampleAdmission::OutputDisconnected => {
                info!("TUI relay: TUI output channel disconnected, stopping");
                RelayFlow::Stop
            }
            SampleAdmission::Admitted | SampleAdmission::Dropped => RelayFlow::Continue,
        }
    }
}

impl RelayDriverHost for TuiRelayLoop {
    fn shutdown(&self) -> bool {
        self.shutdown_flag.load(Ordering::Acquire)
    }

    fn gain_save_deadline(&mut self) -> Option<Instant> {
        if let Ok(pending) = self.pending_gain_save.lock() {
            pending.map(|(_, since, _)| since + GAIN_SAVE_TIMEOUT)
        } else {
            None
        }
    }

    fn on_deadline(&mut self) -> RelayFlow {
        let expired = if let Ok(mut pending) = self.pending_gain_save.lock() {
            if pending
                .as_ref()
                .is_some_and(|request| gain_save_expired(request, Instant::now()))
            {
                pending.take();
                true
            } else {
                false
            }
        } else {
            false
        };
        // Release the request lock before forwarding to the TUI.
        if expired {
            self.forward(gain_status(
                "Could not read rig gain: request timed out — preset not saved".into(),
                pancetta_core::DiagnosticLevel::Warn,
            ));
        }
        RelayFlow::Continue
    }

    fn on_decode(&mut self, relayed: super::pipeline::RelayedDecode) -> RelayFlow {
        let decoded_msg = &relayed.message;
        let call_sign = decoded_msg.message.from_callsign.clone();

        // PAN-85: forward a known US state whenever it is new or has
        // changed since the last one sent (PAN-316: through the bounded
        // suppression cache).
        if let Some(call) = call_sign.as_deref() {
            if let Some(state) = state_for(&self.station_lookup, Some(call)) {
                if let Some(message) =
                    station_state_message(&mut self.sent_states, call, state, Instant::now())
                {
                    self.forward(message);
                }
            }
        }

        // Everything else this decode produces — grid retention, the
        // directed-at-us flag, enrichment, ranking and the view itself —
        // is `decoded_view_for_relay`, so tests drive the exact
        // production conversion (PAN-330 AC1).
        let tui_decoded = decoded_view_for_relay(
            &relayed,
            &mut RelayDecodeCtx {
                last_grids: &mut self.last_grids,
                last_rank_inputs: &mut self.last_rank_inputs,
                station_coords: self.station_coords,
                lookup: &self.station_lookup,
                scorer: &self.scorer,
                our_callsign: &self.our_callsign,
                protocol_mode: self.active_protocol_mode.load(Ordering::Relaxed),
            },
        );

        match self
            .tui_out
            .send(pancetta_tui::tui_runner::TuiMessage::DecodedMessage(
                tui_decoded,
            )) {
            // Perf (Pass 1): one decode forwards dozens of these per
            // slot — demoted to debug so steady-state info logging isn't
            // dominated by per-decode spam. PAN-316: the channel is
            // unbounded, so an Err here means the TUI is gone for good —
            // stop rather than warn once per decode forever.
            Ok(()) => {
                debug!("TUI relay: forwarded decoded message to TUI channel");
                RelayFlow::Continue
            }
            Err(_) => {
                info!("TUI relay: TUI output channel disconnected, stopping");
                RelayFlow::Stop
            }
        }
    }

    fn on_bus(&mut self, bus_msg: ComponentMessage) -> RelayFlow {
        // Local rebinding of the loop's former closure captures, so the
        // transplanted match arms below stay byte-for-byte the production
        // code that ran inline in the old polling loop.
        let tui_msg_tx_relay = &self.tui_out;
        let relay_autonomous_gate = &self.autonomous_gate;
        let relay_gain_mutation_tx = &self.gain_mutation_tx;
        let relay_gain_frequency = &self.gain_frequency;
        let relay_station_lookup = &self.station_lookup;
        let relay_scorer = &self.scorer;
        let relay_watchlist_pins = &self.watchlist_pins;
        let watchlist_write_tx = &self.watchlist_write_tx;
        let watchlist_path = &self.watchlist_path;
        let watchlist_is_toml = self.watchlist_is_toml;
        match bus_msg.message_type {
            MessageType::TxSelfParityUpdate(parity) => {
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::TxSelfParityUpdate(parity),
                );
            }
            MessageType::AutonomousStatus(ref status) => {
                // Batch 93: forward the STRUCTURED status so the live
                // `[AUTO]` panel renders (previously this was flattened
                // to a transient status-bar string and
                // `app.autonomous_status` stayed None forever).
                let mapped =
                    map_autonomous_status(status, relay_autonomous_gate.load(Ordering::Acquire));
                let _ = tui_msg_tx_relay
                    .send(pancetta_tui::tui_runner::TuiMessage::AutonomousStatusUpdate(mapped));
                // Keep the status-bar text line too (additive).
                let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                    component: "Autonomous".to_string(),
                    status: status.state.clone(),
                    level: pancetta_core::DiagnosticLevel::Info,
                });
            }
            MessageType::TxStatus { active } => {
                // Batch 93: TX worker brackets every transmission (PTT-on
                // → PTT-off, including aborts) with these. Drives the
                // title-bar " TX " badge. PAN-635: the manual PTT toggle
                // sends its own edge here too, and the health tick
                // reconciles the badge against the keyed level, so a lost
                // edge heals within one refresh.
                let now = Instant::now();
                self.tx_indicator.forward_edge(&self.tui_out, active, now);
            }
            MessageType::TxQueueStatus {
                ref sending,
                ref queued,
            } => {
                // Richer NOW-SENDING / QUEUED view. Re-shape the
                // coordinator's TxItem into the TUI's local TxQueueItem
                // (decoupled so the TUI doesn't link the main crate).
                let map = |it: &crate::message_bus::TxItem| pancetta_tui::app::TxQueueItem {
                    text: it.text.clone(),
                    freq_hz: it.freq_hz,
                    qso_id: it.qso_id.clone(),
                    deferred: it.deferred,
                };
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::TxQueueUpdate {
                        sending: sending.as_ref().map(map),
                        queued: queued.iter().map(map).collect(),
                    });
            }
            MessageType::TxFrameLogged {
                text,
                freq_hz,
                qso_id,
                timestamp,
            } => {
                // #172: pass-through relay for Band Activity's own-TX
                // history, same shape as QsoHistoryEntry.
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::TxFrameLogged {
                        text,
                        freq_hz,
                        qso_id,
                        timestamp,
                    });
            }
            MessageType::TxPolicyStatus { policy } => {
                // Echo the global TX policy to the bold banner.
                let _ = tui_msg_tx_relay
                    .send(pancetta_tui::tui_runner::TuiMessage::TxPolicyUpdate { policy });
            }
            MessageType::DecodeEffortStatus { effort, budget_ms } => {
                // Echo the live decode-effort preset to the "DECODE:
                // <PRESET> <ms>ms" title-bar chip
                // (decoder-speed-overhaul Task 15).
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::DecodeEffortUpdate { effort, budget_ms },
                );
            }
            MessageType::SplitStatus { tx_hz } => {
                // Echo the authoritative split TX state to the title-bar
                // chip. Sent from all three split-atomic write sites
                // (SetSplit command, manual band-change, autonomous
                // band-hop).
                let _ = tui_msg_tx_relay
                    .send(pancetta_tui::tui_runner::TuiMessage::SplitUpdate { tx_hz });
            }
            MessageType::TxOffsetStatus { offset_hz } => {
                // Whole-branch-review fix (Task 16 auto-repark): the
                // autonomous task writes `tx_offset_hold_hz` directly
                // with no operator keypress, so the TUI's own
                // `App.tx_offset_hold_hz` copy would otherwise go stale.
                // Echo it through so the park line + HOLD chip stay in
                // sync.
                let _ = tui_msg_tx_relay
                    .send(pancetta_tui::tui_runner::TuiMessage::TxOffsetUpdate { offset_hz });
            }
            MessageType::FoxModeStatus { on } => {
                // Echo the authoritative Fox-mode state to the TUI FOX
                // chip. Sent by the SetFoxMode handler on every path
                // (engage, refused engage, disengage) and by the
                // BandChanged handler when a band change ends Fox mode
                // (PAN-447).
                let _ = tui_msg_tx_relay
                    .send(pancetta_tui::tui_runner::TuiMessage::FoxModeUpdate { on });
            }
            MessageType::ContestScore(ref update) => {
                let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::ContestScore(
                    update.clone(),
                ));
            }
            MessageType::ActiveQsosSnapshot {
                ref qsos,
                ref pending,
            } => {
                // Re-shape into the TUI's ActiveQsoBanner (decoupled
                // struct so the TUI doesn't link pancetta_qso). Push as a
                // TuiMessage; the TUI replaces its previous list with
                // this. Batch 94: carries the QSO-detail panel fields too
                // (last TX/RX message, SNR, reports, exchange count).
                // #40: pending cross-parity calls are carried in the same
                // push as pending_calls so the TUI sees a consistent
                // (active, queued) pair.
                let banner_qsos: Vec<pancetta_tui::app::ActiveQsoBanner> =
                    qsos.iter().map(map_qso_snapshot_item).collect();
                let banner_pending: Vec<pancetta_tui::app::PendingCallBanner> =
                    pending.iter().map(map_pending_call_item).collect();
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::ActiveQsosUpdate {
                        qsos: banner_qsos,
                        pending_calls: banner_pending,
                    });
            }
            MessageType::QsoHistoryEntry {
                call_sign,
                band,
                success,
                reason,
                completed_at,
            } => {
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::QsoHistoryEntry {
                        call_sign,
                        band,
                        success,
                        reason,
                        completed_at,
                    });
            }
            MessageType::RigControl(crate::message_bus::RigControlMessage::FrequencyResponse {
                vfo,
                frequency,
            }) => {
                let _ = tui_msg_tx_relay
                    .send(pancetta_tui::tui_runner::TuiMessage::FrequencyUpdate { vfo, frequency });
            }
            MessageType::RigControl(crate::message_bus::RigControlMessage::ModeDialNotice {
                mode,
                generation,
                retuned,
                ref warning,
            }) => {
                // PAN-532: apply a confirmed retune only while its mode switch
                // is still the latest one.
                if let Some((from_hz, dial_hz)) = retuned {
                    if generation == self.mode_dial.current() {
                        let _ = tui_msg_tx_relay.send(
                            pancetta_tui::tui_runner::TuiMessage::ModeDialConfirmed {
                                mode: super::mode_str(mode).to_string(),
                                from_hz,
                                dial_hz,
                            },
                        );
                    }
                }
                if let Some(text) = warning {
                    let _ =
                        tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                            component: "Hamlib".to_string(),
                            status: text.clone(),
                            level: pancetta_core::DiagnosticLevel::Warn,
                        });
                }
            }
            MessageType::RigControl(
                crate::message_bus::RigControlMessage::ReceiveGainResponse {
                    frequency,
                    request_id,
                    preamp_db,
                    att_db,
                },
            ) => {
                if take_pending_gain_save(&self.pending_gain_save, frequency, request_id) {
                    if relay_gain_frequency.load(Ordering::Acquire) != frequency {
                        self.forward(gain_status(
                            "Could not read rig gain: band changed — preset not saved".into(),
                            pancetta_core::DiagnosticLevel::Warn,
                        ));
                    } else if let Some(band) = pancetta_core::Band::from_frequency(frequency) {
                        let _ = relay_gain_mutation_tx.send((
                            band.to_string(),
                            pancetta_config::rig::ReceiveGainPreset {
                                preamp_db,
                                attenuator_db: att_db,
                            },
                        ));
                    }
                }
            }
            MessageType::RigControl(crate::message_bus::RigControlMessage::ReceiveGainError {
                frequency,
                request_id,
                ref error,
            }) => {
                if take_pending_gain_save(&self.pending_gain_save, frequency, request_id) {
                    self.forward(gain_status(
                        format!("Could not read rig gain: {error} — preset not saved"),
                        pancetta_core::DiagnosticLevel::Warn,
                    ));
                }
            }
            MessageType::RigControl(
                crate::message_bus::RigControlMessage::SignalStrengthResponse { db_over_s9 },
            ) => {
                // Batch 95: real rig S-meter read (hamlib STRENGTH, dB
                // relative to S9) from the polling loop — forward
                // verbatim.
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::SignalStrengthUpdate { db_over_s9 },
                );
            }
            MessageType::RigControl(crate::message_bus::RigControlMessage::SwrResponse { swr }) => {
                // Real rig SWR (hamlib SWR) sampled while keyed —
                // forward verbatim; the TUI shows it only during TX.
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::SwrUpdate { swr });
            }
            MessageType::RigControl(crate::message_bus::RigControlMessage::TxDriveState {
                band,
                ..
            }) => {
                // PAN-439: a worker report is asynchronous and can trail a
                // direct band-change, F7/F8 or F9 echo. Forward the live state
                // of the current TX band, never the report's own payload.
                if let Some(tui_msg) = live_tx_drive_message(
                    band,
                    &self.tx_drive,
                    &self.gain_frequency,
                    &self.drive_split_tx_hz,
                ) {
                    let _ = tui_msg_tx_relay.send(tui_msg);
                }
            }
            MessageType::RigControl(
                msg @ (crate::message_bus::RigControlMessage::TxMeterResponse(_)
                | crate::message_bus::RigControlMessage::TxMeterCapability(_)),
            ) => {
                // PAN-291: real keyed power/ALC reads and the session's meter
                // plan, forwarded verbatim to the Shift+S panel.
                if let crate::message_bus::RigControlMessage::TxMeterCapability(capability) = &msg {
                    *self.meter_capability.lock().unwrap() = Some(*capability);
                }
                if let Some(tui_msg) = tx_meter_tui_message(&msg) {
                    let _ = tui_msg_tx_relay.send(tui_msg);
                }
            }
            MessageType::DxMessage(crate::message_bus::DxMessage::Spot {
                callsign,
                frequency,
                mode,
                band,
                spotter,
                ..
            }) => {
                // Worked-before keyed on the SPOT's frequency (cluster
                // spots carry their own), same lookup/semantics as the
                // decode path above.
                let worked_before = worked_before_for(
                    relay_station_lookup,
                    Some(callsign.as_str()),
                    frequency as f64,
                );
                let (needed, atno) = needed_atno_for(relay_station_lookup, Some(callsign.as_str()));
                let band_needed = dxcc_needed_on_band_for(
                    relay_station_lookup,
                    Some(callsign.as_str()),
                    frequency as f64,
                );
                // PAN-85: forward a known US state whenever it is new or
                // has changed since the last one sent. PAN-316: the same
                // bounded-cache policy as the decode path, through the
                // same helper.
                if let Some(state) = state_for(relay_station_lookup, Some(callsign.as_str())) {
                    if let Some(message) = station_state_message(
                        &mut self.sent_states,
                        &callsign,
                        state,
                        Instant::now(),
                    ) {
                        let _ = tui_msg_tx_relay.send(message);
                    }
                }
                let _ = tui_msg_tx_relay.send(cluster_spot_tui_message(ClusterSpotRelay {
                    callsign,
                    frequency,
                    mode,
                    band,
                    spotter,
                    worked_before,
                    needed,
                    atno,
                    band_needed,
                }));
            }
            MessageType::StatusUpdate { text, level } => {
                // Free-form status emitted by other components (e.g. QSO
                // component reports respond_to_cq success/failure here so
                // Space-to-call surfaces "Calling X — TX queued" or the
                // actual rejection reason instead of just an optimistic
                // "Calling X..." that hides silent failures.
                let _ = tui_msg_tx_relay.send(relayed_status(
                    format!("{}", bus_msg.source),
                    text,
                    level,
                ));
            }
            MessageType::Error {
                component_id,
                ref error_message,
                error_code,
            } => {
                // Component-level errors (audio init failure, audio
                // device stalls, etc.) get surfaced to the TUI's error
                // log instead of dying silently in the log file. Without
                // this hop the audio thread can fail to start and the
                // user sees only an inert pipeline with no decodes.
                let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::Error {
                    component: format!("{component_id}"),
                    message: error_message.clone(),
                    code: error_code,
                });
            }
            MessageType::ErrorResolved {
                component_id,
                error_code,
            } => {
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::ErrorResolved {
                        component: format!("{component_id}"),
                        code: error_code,
                    });
            }
            MessageType::DiagnosticEvent {
                target,
                level,
                ref text,
                ref qso_id,
                ref callsign,
            } => {
                // docs/observability-diagnostics-plan.md Layer 1 — relay
                // the retained diagnostic stream into the TUI's bounded
                // event history (Shift+D overlay).
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::DiagnosticEvent {
                        ts: UtcTimestamp::now(),
                        target,
                        level,
                        text: text.clone(),
                        qso_id: qso_id.clone(),
                        callsign: callsign.clone(),
                    });
            }
            MessageType::RecentQsoOutcome(ref outcome) => {
                // docs/observability-diagnostics-plan.md Layer 2 — relay
                // the structured terminal-QSO-outcome stream into the
                // TUI's own bounded ring (App::recent_qsos), sibling to
                // the DiagnosticEvent relay above.
                let _ =
                    tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::RecentQsoOutcome(
                        map_recent_qso_outcome(outcome),
                    ));
                // PAN-94: the QSO task records worked/failure history
                // before emitting this outcome, so rescore the row now
                // rather than at its next decode.
                for refresh in
                    outcome_rank_refresh(relay_scorer, &self.last_rank_inputs, &outcome.callsign)
                {
                    let _ = tui_msg_tx_relay.send(refresh);
                }
            }
            MessageType::TxPlacementUpdate { ref snapshot } => {
                // TX-placement instrument (Task 9/10): convert the
                // qso-crate PlacementSnapshot into the TUI-local
                // PlacementView field-for-field — pancetta-tui must not
                // depend on pancetta-qso, so this relay is the ONLY place
                // the conversion happens.
                let slices = snapshot
                    .slices
                    .iter()
                    .map(|c| pancetta_tui::app::PlacementSlice {
                        offset_hz: c.offset_hz,
                        score: c.score,
                        clear_first: c.clear_first,
                        clear_second: c.clear_second,
                    })
                    .collect();
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::TxPlacementUpdate {
                        view: pancetta_tui::app::PlacementView {
                            slices,
                            openness: snapshot.openness.clone(),
                            bin_hz: snapshot.bin_hz,
                            range: snapshot.range,
                            received_at: UtcTimestamp::now(),
                        },
                    },
                );
            }
            MessageType::AlertBell => {
                let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::AlertBell);
            }
            MessageType::DxWatchlistUpdate {
                ref callsigns,
                ref pinned,
            } => {
                *relay_watchlist_pins
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = pinned.clone();
                let mut retry_write = false;
                while let Some(mut response) = self.pending_pin_writes.pop_front() {
                    match response.try_recv() {
                        Ok(Ok(())) => {}
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                            self.pending_pin_writes.push_front(response);
                            break;
                        }
                        _ => {
                            retry_write = true;
                            warn!("Watchlist persistence failed; retrying latest pins");
                        }
                    }
                }
                // Queue every changed snapshot, including while an
                // earlier write is running. The serialized writer drains
                // these during shutdown.
                if (*pinned != self.persisted_pins || retry_write) && watchlist_is_toml {
                    let path = watchlist_path.clone();
                    let pins = pinned.clone();
                    let (respond, response) = tokio::sync::oneshot::channel();
                    let sent = watchlist_write_tx.send(ConfigFileWriteRequest {
                        work: Box::new(move || {
                            let target = resolve_config_write_target(&path)?;
                            pancetta_config::Config::default()
                                .set_watchlist_pinned_in_file(&target, &pins)
                        }),
                        respond,
                    });
                    if sent.is_ok() {
                        self.persisted_pins = pinned.clone();
                        self.pending_pin_writes.push_back(response);
                    }
                }
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::DxWatchlistUpdate {
                        callsigns: callsigns.clone(),
                        pinned: pinned.clone(),
                    },
                );
            }
            _ => {}
        }
        RelayFlow::Continue
    }

    fn on_waterfall(&mut self, rows: Vec<Vec<f32>>) -> RelayFlow {
        self.admit_sample(
            SampleKind::Waterfall,
            pancetta_tui::tui_runner::TuiMessage::WaterfallUpdate { rows },
        )
    }

    fn on_audio(&mut self, level: f32) -> RelayFlow {
        self.admit_sample(
            SampleKind::AudioLevel,
            pancetta_tui::tui_runner::TuiMessage::AudioLevel { level },
        )
    }

    fn on_health_tick(&mut self) -> RelayFlow {
        // Heal a best-effort reload notification lost to a full bus channel.
        // Never block this OS thread on the async config lock; retry next tick.
        if let Ok(config) = self.live_config.try_read() {
            let _ = self
                .tui_out
                .send(pancetta_tui::tui_runner::TuiMessage::TxSelfParityUpdate(
                    config.station.tx_self_parity,
                ));
        }
        // Local rebinding of the loop's former closure captures, so the
        // transplanted tick body below stays byte-for-byte the production
        // code that ran inline in the old polling loop.
        let tui_msg_tx_relay = &self.tui_out;
        let qso_upload_statuses_relay = &self.qso_upload_statuses;
        let health_audio_alive_relay = &self.health_audio_alive;
        let health_dsp_windows_relay = &self.health_dsp_windows;
        let health_last_rms_relay = &self.health_last_rms;
        let health_total_decodes_relay = &self.health_total_decodes;
        let decode_last_elapsed_ms_relay = &self.decode_last_elapsed_ms;
        let decode_last_budget_exhausted_relay = &self.decode_last_budget_exhausted;
        let rig_conn_state_relay = &self.rig_conn_state;
        let audio_output_default_relay = &self.audio_output_default;
        let audio_input_fallback_relay = &self.audio_input_fallback;
        let clock_skew_relay = &self.clock_skew;
        let readiness_sources = &self.readiness_sources;
        let last_rig_state = &mut self.last_rig_state;
        let last_audio_default = &mut self.last_audio_default;
        let last_input_fallback = &mut self.last_input_fallback;
        let rf_no_decode = &mut self.rf_no_decode;
        let rf_no_decode_active = &mut self.rf_no_decode_active;
        let input_silent_active = &mut self.input_silent_active;
        let readiness_publisher = &mut self.readiness_publisher;

        // PAN-344: relay the full bounded per-QSO upload-status snapshot
        // on the same tick. Sent repeatedly; the App merges by UUID and
        // revision.
        let uploads = qso_upload_statuses_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot();
        let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::QsoUploadStatuses(
            uploads,
        ));
        // PAN-569: send the heard-by snapshot only when its revision moved.
        // The TUI channel is unbounded, so a sent snapshot is never lost.
        if let Some(snapshot) =
            super::heard_by::heard_by_update(&self.heard_by, &mut self.heard_by_sent)
        {
            let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::HeardBy(snapshot));
        }
        let health = pancetta_tui::app::PipelineHealth {
            audio_alive: health_audio_alive_relay.load(Ordering::Relaxed),
            dsp_windows: health_dsp_windows_relay.load(Ordering::Relaxed),
            last_rms: f32::from_bits(health_last_rms_relay.load(Ordering::Relaxed)),
            ft8lib_available: pancetta_ft8::ft8lib_is_available(),
            total_decodes: health_total_decodes_relay.load(Ordering::Relaxed),
            last_decode_elapsed_ms: decode_last_elapsed_ms_relay.load(Ordering::Relaxed),
            last_decode_budget_exhausted: decode_last_budget_exhausted_relay
                .load(Ordering::Relaxed),
            tx_attempts: super::tx::tx_attempts_count(),
            tx_defers: super::tx::tx_defers_count(),
            decode_panic_count: super::ft8::decode_panic_count(),
            wdt_panic_count: super::health::panic_count(),
            clock_skew_warning_s: clock_skew_relay.warning(),
            development_build: crate::build_profile::is_development_build(),
        };
        if tui_msg_tx_relay
            .send(pancetta_tui::tui_runner::TuiMessage::PipelineHealth(health))
            .is_err()
        {
            return RelayFlow::Stop;
        }

        // PAN-635: heal a lost or late TX edge, and light the badge for a
        // key-down that sent none, from the keyed level.
        let now = Instant::now();
        self.tx_indicator.publish_tick(&self.tui_out, now);

        // Rig-connection badge — push only when it changes.
        let rig_u8 = rig_conn_state_relay.load(Ordering::Relaxed);
        if *last_rig_state != Some(rig_u8) {
            *last_rig_state = Some(rig_u8);
            let state = match super::hamlib::RigConnState::from_u8(rig_u8) {
                super::hamlib::RigConnState::Connected => {
                    pancetta_tui::app::RigConnDisplay::Connected
                }
                super::hamlib::RigConnState::PollingFailed => {
                    pancetta_tui::app::RigConnDisplay::PollingFailed
                }
                super::hamlib::RigConnState::NotConnected => {
                    pancetta_tui::app::RigConnDisplay::NotConnected
                }
            };
            let _ = tui_msg_tx_relay
                .send(pancetta_tui::tui_runner::TuiMessage::RigStatusUpdate { state });
        }

        // TX-output misconfig badge — push only when it changes.
        let audio_default = audio_output_default_relay.load(Ordering::Relaxed);
        if *last_audio_default != Some(audio_default) {
            *last_audio_default = Some(audio_default);
            let _ =
                tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::AudioOutputDefault {
                    is_default: audio_default,
                });
        }

        // RX-input fallback badge — push only when it changes.
        let input_fb = audio_input_fallback_relay.load(Ordering::Relaxed);
        if *last_input_fallback != Some(input_fb) {
            *last_input_fallback = Some(input_fb);
            let _ =
                tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::AudioInputFallback {
                    active: input_fb,
                });
        }

        // C20 — RF present but zero decodes over several slots → likely
        // wrong mode (FT8/FT4) or a bad system clock. Feed the cumulative
        // DSP-window + decode counters and the latest RMS; emit an
        // operator status only on a warn on/off edge.
        let rf_dsp_windows = health_dsp_windows_relay.load(Ordering::Relaxed);
        let rf_total_decodes = health_total_decodes_relay.load(Ordering::Relaxed);
        let rf_last_rms = f32::from_bits(health_last_rms_relay.load(Ordering::Relaxed));
        let edges = rf_no_decode.observe(rf_dsp_windows, rf_total_decodes, rf_last_rms);
        if let Some(active) = edges.rf_no_decode {
            *rf_no_decode_active = active;
        }
        if let Some(active) = edges.silent_input {
            *input_silent_active = active;
        }
        match edges.rf_no_decode {
            Some(true) => {
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::CodedStatusUpdate {
                        component: "dsp".to_string(),
                        code: RF_NO_DECODE_STATUS_CODE,
                        status: "⚠ RF present but no decodes — check mode/clock?".to_string(),
                        level: pancetta_core::DiagnosticLevel::Warn,
                    },
                );
            }
            Some(false) => {
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::CodedStatusUpdate {
                        component: "dsp".to_string(),
                        code: RF_NO_DECODE_STATUS_CODE,
                        status: "Decodes resumed — RF/no-decode warning cleared".to_string(),
                        level: pancetta_core::DiagnosticLevel::Info,
                    },
                );
            }
            None => {}
        }
        // Silent-input warning: the stream is running but the samples
        // are ~0 (muted/missing device, denied mic permission, or a
        // remote-desktop client holding the CODEC). Distinct from a
        // quiet-but-live band.
        match edges.silent_input {
            Some(true) => {
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::CodedStatusUpdate {
                        component: "audio".to_string(),
                        code: SILENT_INPUT_STATUS_CODE,
                        status: "⚠ INPUT SILENT (RMS≈0) — check Sound input device, \
                                 mic permission, and that nothing else grabbed the CODEC"
                            .to_string(),
                        level: pancetta_core::DiagnosticLevel::Warn,
                    },
                );
            }
            Some(false) => {
                let _ = tui_msg_tx_relay.send(
                    pancetta_tui::tui_runner::TuiMessage::CodedStatusUpdate {
                        component: "audio".to_string(),
                        code: SILENT_INPUT_STATUS_CODE,
                        status: "Audio input restored — silence warning cleared".to_string(),
                        level: pancetta_core::DiagnosticLevel::Info,
                    },
                );
            }
            None => {}
        }

        // PAN-89: station-readiness strip — push only on change.
        let readiness = readiness_sources.snapshot(*rf_no_decode_active, *input_silent_active);
        let (send_readiness, ptt_cleared) = readiness_publisher.observe(&readiness);
        if send_readiness {
            let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::StationReadiness(
                readiness,
            ));
        }
        if ptt_cleared {
            const PTT_CLEARED: &str = "PTT-off confirmed by the rig — stuck-PTT warning cleared";
            info!("{PTT_CLEARED}");
            let _ = tui_msg_tx_relay.send(pancetta_tui::tui_runner::TuiMessage::DiagnosticEvent {
                ts: UtcTimestamp::now(),
                target: "supervisor",
                level: pancetta_core::DiagnosticLevel::Info,
                text: PTT_CLEARED.into(),
                qso_id: None,
                callsign: None,
            });
        }

        // PAN-316: at most one DEBUG summary per tick when the sample
        // drop counters moved. No per-sample logging, ever.
        if self.sample_drops != self.sample_drops_last_reported {
            debug!(
                "TUI relay: dropped {} waterfall and {} audio-level samples at the output pressure limit since the last summary",
                self.sample_drops
                    .dropped(SampleKind::Waterfall)
                    .saturating_sub(self.sample_drops_last_reported.waterfall),
                self.sample_drops
                    .dropped(SampleKind::AudioLevel)
                    .saturating_sub(self.sample_drops_last_reported.audio_level),
            );
            self.sample_drops_last_reported = self.sample_drops;
        }
        RelayFlow::Continue
    }
}

const AUTONOMOUS_CONFIG_DISABLED_GUIDANCE: &str =
    "Autonomous disabled in config. Set autonomous.enabled=true in pancetta.toml.";

fn toggle_autonomous_with_permission(
    permission: &std::sync::atomic::AtomicBool,
    runtime: &std::sync::atomic::AtomicBool,
) -> Result<bool, &'static str> {
    if !permission.load(Ordering::Acquire) {
        return Err(AUTONOMOUS_CONFIG_DISABLED_GUIDANCE);
    }
    Ok(!runtime.fetch_xor(true, Ordering::AcqRel))
}

impl super::ApplicationCoordinator {
    /// Open the TUI message channel and keep a sender on the coordinator
    /// (`tui_msg_tx`) for producers that start after the TUI pipeline, such
    /// as the cqdx spot poller (PAN-562). Called once, from
    /// `start_tui_pipeline`; headless runs never call it, so `tui_msg_tx`
    /// stays `None` there.
    ///
    /// The channel is UNBOUNDED (PAN-316): a stalled TUI consumer must never
    /// block the relay — reliable events (decodes, QSO and control traffic)
    /// are retained in memory while low-value waterfall/audio samples are
    /// dropped behind counters at the output pressure limit.
    pub(super) fn open_tui_message_channel(
        &mut self,
    ) -> (
        crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
        crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
    ) {
        let (tx, rx) = crossbeam_channel::unbounded::<pancetta_tui::tui_runner::TuiMessage>();
        self.tui_msg_tx = Some(tx.clone());
        (tx, rx)
    }

    /// Start TUI component with point-to-point decoded message channel
    // rationale: wires many independent channel endpoints and shared handles into
    // the TUI task; a params struct would just relocate the same fields.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_tui_pipeline(
        &mut self,
        ft8_to_tui_rx: crossbeam_channel::Receiver<super::pipeline::RelayedDecode>,
        tui_bus_rx: crossbeam_channel::Receiver<ComponentMessage>,
        waterfall_rx: crossbeam_channel::Receiver<Vec<Vec<f32>>>,
        audio_level_rx: crossbeam_channel::Receiver<f32>,
        health_audio_alive: Arc<std::sync::atomic::AtomicBool>,
        health_dsp_windows: Arc<std::sync::atomic::AtomicU64>,
        health_last_rms: Arc<std::sync::atomic::AtomicU32>,
        health_total_decodes: Arc<std::sync::atomic::AtomicU64>,
    ) -> Result<()> {
        let span = span!(Level::INFO, "start_tui");
        let _enter = span.enter();

        info!("Starting TUI component");

        let config = self.config.clone();
        let shutdown = self.shutdown_signal.clone();
        // Operator-presence clock shared with the autonomous-initiation gate
        // (FCC §97.221): the TUI stamps it on every keypress.
        let tui_last_input = self.last_operator_input_ms.clone();

        // Create TUI message/command channels for the TuiRunner. The
        // message channel comes from `open_tui_message_channel`, which keeps
        // a sender for the cqdx spot poller (PAN-562). The command channel
        // stays bounded (TUI → coordinator, small).
        let (tui_msg_tx, tui_msg_rx) = self.open_tui_message_channel();
        let (tui_cmd_tx, tui_cmd_rx) =
            crossbeam_channel::bounded::<pancetta_tui::tui_runner::TuiCommand>(1000);
        let initial_band =
            pancetta_core::Band::from_frequency(pancetta_qso::qso_manager::effective_tx_dial(
                self.operating_frequency_hz.load(Ordering::Relaxed),
                self.split_tx_frequency_hz().load(Ordering::Relaxed),
            ));
        let initial_drive = self.tx_drive.snapshot_for_band(initial_band);
        let _ = tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::TxDriveState {
            db: initial_drive.db,
            ceiling_db: self.tx_drive.ceiling_db(),
            mode: initial_drive.mode,
            available: initial_drive.available,
        });

        // Set up station coordinates for distance/bearing calculation. The
        // shipped placeholder grid `AA00aa` counts as unset, so distances
        // and headings from it are never shown (PAN-577).
        let station_coords = {
            let config = self.config.read().await;
            relay_station_coords(&config.station.grid_square)
        };
        // Our callsign — used to flag "calling me" decodes (to_callsign
        // matches us). Cached at thread spawn so we don't take the config
        // lock on every decode.
        let our_callsign_for_relay = {
            let config = self.config.read().await;
            config.station.callsign.clone()
        };

        // Batch 95: worked-before enrichment. This is the SAME
        // Arc<CachedStationLookup> the autonomous priority scorer reads
        // for its duplicate penalty — seeded from ~/.pancetta/qso.db at
        // QSO-component startup and updated in-memory by record_worked
        // on every completed QSO — so the TUI's worked-before flag can
        // never disagree with the scorer. Lookups are an in-memory
        // HashSet probe behind a parking_lot read lock; the relay
        // thread (not the render loop) pays that cost, and the TUI just
        // renders the precomputed bool.
        let relay_station_lookup = self.cached_lookup.clone();

        // Display priority scorer: read the operator's configured weights
        // once at relay startup (they don't hot-reload at runtime), then
        // build a `PriorityScorer` inside the relay thread so every decode
        // carries a nuanced f64 score from the REAL scorer rather than the
        // coarse 0/500/1000 bucket function. The lookup clone shares the
        // same Arc<RwLock> internals as relay_station_lookup, so it always
        // sees the latest needed/rarity/worked data.
        let relay_priority_weights = {
            let cfg = self.config.read().await;
            let p = &cfg.autonomous.priorities;
            pancetta_qso::priority::PriorityWeights {
                needed_dxcc: p.needed_dxcc,
                needed_grid: p.needed_grid,
                pota_sota: p.pota_sota,
                rarity: p.rarity,
                signal_strength: p.signal_strength,
                duplicate_penalty: p.duplicate_penalty,
                recent_failure_penalty: p.recent_failure_penalty,
                atno_bonus: p.atno_bonus,
            }
        };
        // Clone the lookup for the scorer (Arc-fields share the live data).
        let relay_scorer_lookup = (*self.cached_lookup).clone();

        // Station-wide active operating mode atomic — cloned here so the
        // per-decode mode stamping below reads the LIVE mode (a runtime
        // Shift+M switch takes effect on the very next decode), not a
        // one-time snapshot taken at relay startup.
        let relay_active_protocol_mode = self.active_protocol_mode();

        // Relay decoded messages from FT8 -> TUI on a dedicated thread
        // (tokio::spawn was causing starvation -- same pattern as DSP/FT8 fixes)
        let relay_shutdown = shutdown.clone();
        let tui_msg_tx_relay = tui_msg_tx.clone();
        // Runtime autonomous gate (the flag Shift+Q clears and `a`
        // re-sets). The relay reads it (never writes) so the live
        // `[AUTO]` panel shows enabled=false while the operator
        // override is active, even though the qso-crate operator's
        // internal `enabled` stays true.
        let relay_autonomous_gate = self.autonomous_enabled_runtime.clone();
        let health_audio_alive_relay = health_audio_alive.clone();
        let health_dsp_windows_relay = health_dsp_windows.clone();
        let health_last_rms_relay = health_last_rms.clone();
        let health_total_decodes_relay = health_total_decodes.clone();
        // decoder-speed-overhaul Task 12: decode-budget metrics, read on the
        // same 2s health tick and folded into `PipelineHealth` below.
        let decode_last_elapsed_ms_relay = self.decode_last_elapsed_ms.clone();
        let decode_last_budget_exhausted_relay = self.decode_last_budget_exhausted.clone();
        // Rig-connection + TX-output-misconfig badges (read on the 2s health
        // tick; pushed only on change so the TUI render stays cheap).
        let rig_conn_state_relay = self.rig_conn_state.clone();
        let audio_output_default_relay = self.audio_output_default.clone();
        let audio_input_fallback_relay = self.audio_input_fallback.clone();
        // PAN-114: clock-skew warning published by the clock-skew monitor
        // (`clock_monitor.rs`), read on the same 2s health tick.
        let clock_skew_relay = self.clock_skew.clone();
        // PAN-344: per-QSO upload-status registry, snapshotted (cloned) on
        // the same 2s tick and relayed as full bounded snapshots so a lost
        // best-effort transition heals on the next tick.
        let qso_upload_statuses_relay = self.qso_upload_statuses.clone();
        // PAN-569: heard-by snapshot, relayed on the same tick when changed.
        let heard_by_relay = self.heard_by.clone();
        // PAN-89: readiness-strip inputs, snapshotted on the same 2s tick.
        let readiness_sources = super::readiness::ReadinessSources::from_coordinator(self);
        // PAN-635: the TX badge reads the same keyed level as `rig_is_keyed`.
        let tx_indicator = super::tx_indicator::TxIndicator::new(
            self.ptt_active.clone(),
            self.message_bus.gain_tx_gate.clone(),
        );
        // Clone our callsign before the tui-relay thread consumes the original
        // via move. The async command-handler task below needs its own copy.
        let cmd_our_callsign = our_callsign_for_relay.clone();
        let (cmd_config_write_tx, cmd_config_write_handle) = spawn_config_file_write_worker();
        let (gain_mutation_tx, gain_mutation_handle) = spawn_receive_gain_preset_mutation_worker(
            self.config.clone(),
            cmd_config_write_tx.clone(),
            tui_msg_tx.clone(),
            self.config_path.clone(),
            self.config_write_is_toml,
        );
        let pending_gain_save = Arc::new(std::sync::Mutex::new(None::<(u64, Instant, u64)>));
        let relay_pending_gain_save = pending_gain_save.clone();
        let relay_gain_mutation_tx = gain_mutation_tx.clone();
        let relay_gain_frequency = self.operating_frequency_hz.clone();
        let relay_tx_drive = self.tx_drive.clone();
        let relay_drive_split_tx_hz = self.split_tx_frequency_hz();
        let watchlist_pins = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let relay_watchlist_pins = watchlist_pins.clone();
        let watchlist_write_tx = cmd_config_write_tx.clone();
        let watchlist_path = self.config_path.clone();
        let watchlist_is_toml = self.config_write_is_toml;
        let persisted_pins = self.config.read().await.watchlist.pinned.clone();
        *watchlist_pins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = persisted_pins.clone();
        let pending_pin_writes = std::collections::VecDeque::<
            tokio::sync::oneshot::Receiver<pancetta_config::ConfigResult<()>>,
        >::new();
        let relay_live_config = self.config.clone();
        let relay_meter_capability = self.message_bus.tx_meter_capability.clone();
        let relay_mode_dial = self.message_bus.mode_dial.clone();
        let tui_relay_jh = std::thread::Builder::new()
            .name("tui-relay".to_string())
            .spawn(move || {
                // Build the display priority scorer once per relay thread.
                // Uses the same weights and lookup (via Arc-shared internals)
                // as the autonomous scorer, but the DX Hunter's "Pri" column now
                // reflects the #164 tiered score (0-5999, strict tier dominance
                // — see TieredScore::as_display_u32) rather than the old
                // continuous [0,1] mapped to [0,1000].
                let relay_scorer = pancetta_qso::PriorityScorer::new(
                    relay_priority_weights,
                    Box::new(relay_scorer_lookup),
                );
                let mut relay = TuiRelayLoop {
                    live_config: relay_live_config,
                    shutdown_flag: relay_shutdown,
                    tui_out: tui_msg_tx_relay,
                    pending_gain_save: relay_pending_gain_save,
                    gain_mutation_tx: relay_gain_mutation_tx,
                    gain_frequency: relay_gain_frequency,
                    tx_drive: relay_tx_drive,
                    drive_split_tx_hz: relay_drive_split_tx_hz,
                    meter_capability: relay_meter_capability,
                    mode_dial: relay_mode_dial,
                    station_lookup: relay_station_lookup,
                    station_coords,
                    our_callsign: our_callsign_for_relay,
                    scorer: relay_scorer,
                    active_protocol_mode: relay_active_protocol_mode,
                    autonomous_gate: relay_autonomous_gate,
                    sent_states: RelayCache::default(),
                    last_grids: RelayCache::default(),
                    last_rank_inputs: RelayCache::default(),
                    last_rig_state: None,
                    last_audio_default: None,
                    last_input_fallback: None,
                    rf_no_decode: super::health::RfNoDecodeMonitor::new(),
                    rf_no_decode_active: false,
                    input_silent_active: false,
                    readiness_publisher: super::readiness::ReadinessPublisher::default(),
                    readiness_sources,
                    tx_indicator,
                    qso_upload_statuses: qso_upload_statuses_relay,
                    heard_by: heard_by_relay,
                    heard_by_sent: None,
                    health_audio_alive: health_audio_alive_relay,
                    health_dsp_windows: health_dsp_windows_relay,
                    health_last_rms: health_last_rms_relay,
                    health_total_decodes: health_total_decodes_relay,
                    decode_last_elapsed_ms: decode_last_elapsed_ms_relay,
                    decode_last_budget_exhausted: decode_last_budget_exhausted_relay,
                    rig_conn_state: rig_conn_state_relay,
                    audio_output_default: audio_output_default_relay,
                    audio_input_fallback: audio_input_fallback_relay,
                    clock_skew: clock_skew_relay,
                    watchlist_pins: relay_watchlist_pins,
                    watchlist_write_tx,
                    watchlist_path,
                    watchlist_is_toml,
                    persisted_pins,
                    pending_pin_writes,
                    sample_drops: SampleDropCounters::default(),
                    sample_drops_last_reported: SampleDropCounters::default(),
                };
                // PAN-316: the relay blocks on its input channels and the
                // next health deadline instead of sleep-polling at 10 ms;
                // an idle relay wakes only at the 2 s health tick.
                let mut driver = RelayDriver::new(
                    RELAY_HEALTH_PERIOD,
                    Some(ft8_to_tui_rx),
                    Some(tui_bus_rx),
                    Some(waterfall_rx),
                    Some(audio_level_rx),
                );
                while driver.step(&mut relay) {}
                info!("TUI relay thread stopped");
            })
            .expect("Failed to spawn TUI relay thread");
        self.tui_relay_handle = Some(tui_relay_jh);

        // Task: relay TUI commands (e.g. SendMessage) to message bus as TransmitRequests
        let cmd_shutdown = self.shutdown_signal.clone();
        let cmd_message_bus = self.message_bus.clone();
        let cmd_operating_freq_hz = self.operating_frequency_hz.clone();
        // Split TX dial atomic (0 = simplex). Written by SetSplit relay, read
        // by QSO RF-stamp and cleared here on any band change.
        let cmd_split_tx_hz = self.split_tx_frequency_hz();
        // PAN-118: band-plan snapshot for the manual-PTT band gate
        // (`ptt_band_plan_refusal`). Config loads once at startup (the
        // hot-reload apply task is a documented no-op), so a relay-startup
        // snapshot is always the live value.
        let cmd_band_plan = {
            let cfg = self.config.read().await;
            cfg.rig.frequency.band_plan.clone()
        };
        // C9 dedup anchor: record that *pancetta* (via the operator's TUI
        // SetFrequency) commanded this dial change, so the hamlib poll loop
        // doesn't double-fire the teardown when it reads the new freq back.
        let cmd_last_freq_command = self.last_freq_command.clone();
        // (CQ text is no longer generated in this task — the CallingCq QSO in
        // the QSO component owns it, rendered from the operator's configured
        // callsign/grid there.)
        // PAN-635: the manual PTT toggle reads the keyed level, never a flag of its own.
        let cmd_ptt_active = self.ptt_active.clone();
        let cmd_cq_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cmd_abort_current_tx = self.abort_current_tx.clone();
        let cmd_autonomous_enabled = self.autonomous_enabled_runtime.clone();
        // PAN-251: Shift+Q and the SWR trip share one halt.
        let cmd_tx_halt = self.tx_halt_handles();
        // Global tri-state TX policy (Full/RespondOnly/Disabled). The
        // command handler updates this on CycleTxPolicy and Shift+Q, gates
        // initiation commands (StartCq, CallStation) on it, and echoes the
        // resulting state back to the TUI banner.
        let cmd_tx_policy = self.tx_policy.clone();
        let cmd_tx_restart_inhibit = self.tx_restart_inhibit.clone();
        // PAN-19 round-12 review (Codex P1): "apply loop readiness to
        // direct PTT commands". `TogglePtt` below now routes its PTT-on
        // gate through the SAME `tx::tx_hard_mute_reason` helper the TX
        // worker uses (see that function's doc comment in
        // `coordinator/tx.rs`), which additionally checks this flag --
        // previously only `cmd_tx_restart_inhibit` was checked here, so a
        // manual PTT toggle during a slow (but non-fatal) Hamlib startup
        // could queue a key-up the loop consumed once it finally became
        // ready, well after the operator's actual keypress.
        let cmd_hamlib_command_loop_ready = self.hamlib_command_loop_ready.clone();
        // PAN-19 round-14 review (Codex P1): "keep TX muted until pending
        // rig state is delivered" -- see `tx_hard_mute_reason`'s doc
        // comment in `coordinator/tx.rs`.
        let cmd_hamlib_pending_frequency = self.hamlib_pending_frequency.clone();
        let cmd_hamlib_pending_split = self.hamlib_pending_split.clone();
        // PAN-19 round-16 review (Codex P1): "keep restored rig state
        // pending through CAT application" -- see `tx_hard_mute_reason`'s
        // doc comment in `coordinator/tx.rs`.
        let cmd_hamlib_command_in_flight = self.hamlib_command_in_flight.clone();
        // PAN-115: rig CAT link / audio output health -- see
        // `tx_hard_mute_reason`'s doc comment in `coordinator/tx.rs`.
        let cmd_rig_conn_state = self.rig_conn_state.clone();
        let cmd_audio_output_alive = self.audio_output_alive.clone();
        // Operator Hold/Auto TX-frequency mode (`f`). The handler toggles this
        // atomic; the QSO engine and autonomous operator read it to gate
        // autonomous frequency moves.
        let cmd_tx_freq_mode = self.tx_freq_mode.clone();
        // PAN-39: bumped alongside every `cmd_tx_freq_mode.store()` below so
        // the autonomous operator can detect a transition it didn't directly
        // observe (see `AutonomousOperator::set_tx_freq_mode_generation_source`).
        let cmd_tx_freq_mode_generation = self.tx_freq_mode_generation.clone();
        // PAN-143: shared with QsoManager's apply_tx_offset_switch and
        // PttGuard::new so every `cmd_tx_freq_mode.store()` below is
        // genuinely atomic against that method's recheck of the same
        // atomic, not just narrowly raced against it.
        let cmd_ptt_sync_gate = self.ptt_sync_gate.clone();
        // Held TX audio offset in Hz (0 = Auto/unset). Written by the `o`-modal
        // relay arm; read by the manual-call handler at QSO open to place our
        // TX audio offset when the operator has set one.
        let cmd_tx_offset_hold_hz = self.tx_offset_hold_hz();
        // decoder-speed-overhaul Task 15: live decode-effort cycling (`e`).
        // The handler cycles `cmd_current_decode_effort`, resolves `Auto`
        // against `cmd_resolved_hardware_tier`, and publishes the resulting
        // budget with its decoder config into `cmd_decode_window` — the one
        // `DecodeWindowConfig` `ft8.rs` reads once per window (PAN-164).
        let cmd_current_decode_effort = self.current_decode_effort();
        let cmd_resolved_hardware_tier = self.resolved_hardware_tier();
        // PAN-270: session-choice persistence. The keystroke handlers below
        // (`e` cycle, `f` toggle, `o` set/clear) update the coordinator-owned
        // record and rewrite `~/.pancetta/session_state.json` through
        // `session_state::persist_session_choice` — the single write seam.
        // `cmd_session_report` carries the startup facts (restored /
        // superseded / ignored) to the TUI seeds below.
        let cmd_session_record = self.session_record.clone();
        let cmd_session_state_path = self.session_state_path.clone();
        let cmd_session_report = self.session_report.clone();
        // Mode-switch machinery (Shift+M). Cloned here (not previously
        // needed by this task) so the CycleOperatingMode handler can call
        // `try_switch_operating_mode` directly, mirroring how `cmd_tx_policy`
        // is used by CycleTxPolicy. `decode_window`/`active_tx_qsos` are
        // `pub(crate)` fields so they clone directly with no accessor;
        // `active_protocol_mode`/`active_slot_ns`/`active_decode_phase_ns` go
        // through their `pub(crate) fn` accessors.
        let cmd_active_tx_qsos = self.active_tx_qsos.clone();
        // PAN-72: `u` "nudge" keystroke. `cmd_active_tx_offsets` supplies the
        // current offset (the `avoid_hz` to switch away from) for the
        // active-QSO branch; the other two feed the SAME mailbox/flag
        // Task 8/9 built (`pending_qso_offset_requests` is drained by the
        // Autonomous task via `apply_tx_offset_switch`, same as a stall-
        // detected switch; `pending_cq_offset_nudge` is drained into
        // `AutonomousOperator::request_manual_switch` for the CQ-hunting
        // fallback when no QSO is active) — this relay never MUTATES
        // `QsoManager` itself, matching the established AbortQso/ResendQso
        // pattern of forwarding rather than mutating QsoManager directly from
        // this task.
        //
        // Round 2 finding 4 does add a READ-ONLY handle (via the same
        // restart-safe watch channel the Autonomous task's drain re-borrows
        // every tick) purely to ask which QSOs are genuinely non-terminal:
        // `active_tx_qsos` alone cannot answer that, since it retains a
        // completed QSO for its 45s trailing-73 grace window. Commits still
        // happen only in the Autonomous drain.
        let cmd_active_tx_offsets = self.active_tx_offsets.clone();
        let cmd_qso_manager_watch = self.qso_manager_watch.subscribe();
        let cmd_pending_qso_offset_requests = self.pending_qso_offset_requests.clone();
        let cmd_pending_cq_offset_nudge = self.pending_cq_offset_nudge.clone();
        let cmd_decode_window = self.decode_window.clone();
        let cmd_active_protocol_mode = self.active_protocol_mode();
        let cmd_active_slot_ns = self.active_slot_ns();
        let cmd_active_decode_phase_ns = self.active_decode_phase_ns();
        // Remote-gateway relay gate (dispensa Q-0027 mode event) — the
        // CycleOperatingMode success arm relays the new mode to already-
        // connected remote clients, same additive pattern as Frequency/Split.
        let cmd_display_feed_enabled = self.display_feed_enabled.clone();
        // File permission changes independently of the operator's runtime pause.
        let cmd_autonomous_config_enabled = self.autonomous_config_enabled.clone();
        // Direct path back to the TUI so ToggleAutonomous can confirm
        // immediately (the structured panel update follows on the next
        // autonomous slot tick, ≤15s later).
        let cmd_tui_msg_tx = tui_msg_tx.clone();
        // PAN-287: Space on a DX Hunter network spot (`CallNetworkSpot`) and
        // the operator's `SetFrequency` share one QSY helper and one lock, so
        // a band key cannot interleave between a spot QSY and its call. See
        // `coordinator/spot_call.rs`.
        let qrz_ctx = super::qrz_lookup::QrzLookupCtx::new(
            self.config.clone(),
            cmd_tui_msg_tx.clone(),
            self.qrz_xml_base_url_override.clone(),
        );
        let spot_ctx = super::spot_call::SpotCallCtx {
            qsy: super::spot_call::QsyCtx {
                bus: cmd_message_bus.clone(),
                operating_freq_hz: cmd_operating_freq_hz.clone(),
                last_freq_command: cmd_last_freq_command.clone(),
                split_tx_hz: cmd_split_tx_hz.clone(),
                tui_msg_tx: cmd_tui_msg_tx.clone(),
                operator_watch: self.autonomous_operator_watch.subscribe(),
            },
            ptt_active: self.ptt_active.clone(),
            tx_policy: cmd_tx_policy.clone(),
            our_callsign: cmd_our_callsign.clone(),
            qso_manager_watch: cmd_qso_manager_watch.clone(),
            active_tx_offsets: cmd_active_tx_offsets.clone(),
            ptt_sync_gate: cmd_ptt_sync_gate.clone(),
            spot_qsy_lock: Arc::new(tokio::sync::Mutex::new(())),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            parked_call: Arc::new(std::sync::Mutex::new(None)),
            wait_cap: super::spot_call::SPOT_QSY_WAIT_CAP,
        };
        // Shared config — the SelectDevice handler persists the operator's
        // chosen output device into it (and into `cmd_config_path`).
        let cmd_config = self.config.clone();
        // PAN-62: the config file `main.rs` actually loaded from --
        // `--config <path>` if given, else the same default
        // `~/.pancetta/pancetta.toml`. SelectDevice, SelectRig,
        // SaveRigBookmark, and DeleteRigBookmark all persist here instead
        // of a hardcoded `~/.pancetta/pancetta.toml`, so an operator
        // running under `--config <custom-path>` doesn't have picker/
        // bookmark saves silently land in the wrong file. PAN-200 keeps
        // the as-given path here; each write resolves it on the worker.
        let cmd_config_path = self.config_path.clone();
        // PAN-62 review round 2 (Codex P1): precomputed at startup (never
        // in this relay loop, which must stay free of synchronous disk
        // I/O -- see `config_write_is_toml`'s doc comment in main.rs).
        let cmd_config_write_is_toml = self.config_write_is_toml;
        // PAN-589: the coordinator's one never-call list. A `Shift+E` add
        // goes onto it first, so every transmit path refuses at once.
        let cmd_never_call = self.never_call.clone();
        let cmd_tx_drive_path = self.tx_drive_config_path.clone();
        let cmd_tx_drive_is_toml = !pancetta_config::path_is_json_format(&cmd_tx_drive_path);
        let cmd_tx_drive = self.tx_drive.clone();
        let drive_save_generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let drive_save_dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // PAN-61 review round 7 (Codex P1, superseding round 6's Mutex):
        // serializes every targeted-write persist call to
        // `cmd_config_path` -- SelectDevice, SelectRig, SaveRigBookmark,
        // and DeleteRigBookmark all write into it via `write_secure_atomic`,
        // which reuses the same `<path>.tmp` sibling for every caller. See
        // `spawn_config_file_write_worker`'s doc comment for why a plain
        // shared lock isn't enough here.
        // PAN-61 review round 8 (Codex P1): registered so graceful
        // shutdown (`shutdown.rs`) awaits this worker draining any writes
        // already queued, with the same bounded per-task timeout every
        // other task here gets, instead of the runtime silently
        // cancelling it mid-drain on teardown. Registration itself is
        // deferred -- see the round-9 fix below, right after `cmd_handle`
        // is pushed.
        //
        // Serializes the bookmark stage-mutate-commit sequence across the
        // two bookmark commands specifically -- see
        // `spawn_bookmark_mutation_worker`'s doc comment.
        let (cmd_bookmark_mutation_tx, cmd_bookmark_mutation_handle) =
            spawn_bookmark_mutation_worker(
                cmd_config.clone(),
                cmd_config_write_tx.clone(),
                cmd_tui_msg_tx.clone(),
                cmd_config_path.clone(),
                cmd_config_write_is_toml,
            );
        // Live device-switch channel into the audio thread. `None` in
        // stub/`--no-audio` modes — the SelectDevice handler then persists the
        // choice (applies on next restart) and tells the operator it can't apply
        // live in this mode.
        let cmd_audio_reopen_tx = self.audio_reopen_tx.clone();
        // Live rig-reconnect channel into run_main_loop (PAN-59). Always
        // present (see the field's doc comment in coordinator/mod.rs) --
        // unlike `cmd_audio_reopen_tx`, this is never `None`.
        let cmd_hamlib_reconnect_tx = self.hamlib_reconnect_tx.clone();
        // F4 toggle state: Some(t) when a tune is in flight and expected
        // to auto-stop at instant t. None when no tune is queued. The
        // coordinator owns this — TUI just emits ToggleTune events.
        let cmd_tune_until: std::sync::Arc<tokio::sync::RwLock<Option<tokio::time::Instant>>> =
            std::sync::Arc::new(tokio::sync::RwLock::new(None));
        let cmd_calibration_until = Arc::new(tokio::sync::RwLock::new(None));
        // PAN-341: shared context for the extracted TX-policy command
        // handlers (`g` cycle, Shift+Q), so the match arms and the unit
        // tests drive the exact same production path.
        let cmd_tx_policy_ctx = TxPolicyCmdCtx {
            bus: cmd_message_bus.clone(),
            display_feed_enabled: cmd_display_feed_enabled.clone(),
            tx_policy: cmd_tx_policy.clone(),
            abort_current_tx: cmd_abort_current_tx.clone(),
            tx_halt: cmd_tx_halt.clone(),
            ptt_active: cmd_ptt_active.clone(),
            cq_active: cmd_cq_active.clone(),
            tune_until: cmd_tune_until.clone(),
            calibration_until: cmd_calibration_until.clone(),
            tui_msg_tx: cmd_tui_msg_tx.clone(),
        };
        let cmd_calibration_ctx = CalibrationCmdCtx {
            bus: cmd_message_bus.clone(),
            tx_policy: cmd_tx_policy.clone(),
            tx_restart_inhibit: cmd_tx_restart_inhibit.clone(),
            drive: cmd_tx_drive.clone(),
            tune_until: cmd_tune_until.clone(),
            calibration_until: cmd_calibration_until.clone(),
            operating_frequency_hz: cmd_operating_freq_hz.clone(),
            split_tx_hz: cmd_split_tx_hz.clone(),
            status_tx: cmd_tui_msg_tx.clone(),
        };
        // Fox-mode flag (shared with the QSO component). The ToggleFoxMode
        // relay arm reads the current value and sends `SetFoxMode { on: !current }`
        // so a single keypress always flips the authoritative state, even if the
        // TUI's optimistic local flip diverged (network lag, failed engage, etc.).
        let cmd_fox_mode = self.fox_mode();
        // Non-fatal config-load warnings to surface to the TUI as an error
        // banner once at startup (e.g. a pancetta.toml that failed to parse
        // and silently reverted to defaults).
        let cmd_config_warnings = self.config_warnings.clone();
        // PAN-60: single-flight flag for `spawn_rig_config_refresh` (startup + every `i` open).
        let cmd_rig_refresh_in_flight = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // PAN-569: wakes the heard-by task when the operator opens the view.
        let cmd_heard_by_refresh = self.heard_by_refresh.clone();
        // PAN-60 review: `SelectRig` commands handled so far, stamped on every
        // `RigConfigUpdate` so the TUI can tell a reply that predates its
        // latest submit.
        let cmd_rig_select_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        drop(gain_mutation_tx);
        let cmd_handle = tokio::spawn(async move {
            // Push the available audio devices to the TUI once at startup so
            // the `d` device-selection picker can list them. The coordinator
            // owns the pancetta-audio host; the TUI is a passive renderer.
            {
                let current_output = {
                    let cfg = cmd_config.read().await;
                    let dev = cfg.audio.output_device.clone();
                    if dev.is_empty() {
                        None
                    } else {
                        Some(dev)
                    }
                };
                let input = pancetta_audio::device::list_input_devices();
                let output = pancetta_audio::device::list_output_devices();
                if let Err(e) =
                    cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::DeviceListUpdate {
                        input,
                        output,
                        current_output,
                    })
                {
                    debug!("Failed to send initial device list to TUI: {}", e);
                }
            }

            // Push the current rig config + enumerated serial ports to the
            // TUI (PAN-59), so the `i` rig picker has data from the start.
            // Opening the picker asks for a fresh copy
            // (`TuiCommand::RequestRigConfig`, PAN-60); both go through
            // `spawn_rig_config_refresh`, which enumerates on the blocking
            // pool rather than on this task.
            let _ = spawn_rig_config_refresh(
                cmd_config.clone(),
                cmd_tui_msg_tx.clone(),
                cmd_rig_refresh_in_flight.clone(),
                cmd_rig_select_seq.clone(),
                enumerate_serial_ports,
            );

            // Seed the TX-policy banner so it is authoritative from frame 1.
            // The banner otherwise defaults to TxPolicy::default() and is only
            // ever corrected on an explicit operator change — push the real
            // atomic value once at startup so a non-default seeded policy is
            // shown correctly.
            {
                let policy =
                    pancetta_core::TxPolicy::from_u8(cmd_tx_policy.load(Ordering::Acquire));
                let _ = cmd_tui_msg_tx
                    .send(pancetta_tui::tui_runner::TuiMessage::TxPolicyUpdate { policy });
            }

            // Seed the Fox-mode chip so it is authoritative from frame 1.
            // Mirrors the TxPolicyUpdate seed above: fox_mode defaults false
            // and the chip only corrects on SetFoxMode echo — push the real
            // atomic value once so a pre-configured fox_mode=true shows correctly.
            {
                let on = cmd_fox_mode.load(Ordering::Acquire);
                let _ =
                    cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::FoxModeUpdate { on });
            }

            // Seed the decode-effort chip so it is authoritative from frame 1
            // (decoder-speed-overhaul Task 15) — mirrors the TxPolicyUpdate /
            // FoxModeUpdate seeds above. Without this, a persisted
            // `tui_state.json` guess (or the field's zero-value default)
            // would show until the operator's first `e` press; pushing the
            // REAL seeded preset + budget once at startup means the chip is
            // never stale, even across a restart with a non-default
            // `[decoder].effort`.
            {
                let effort = pancetta_config::DecodeEffort::from_u8(
                    cmd_current_decode_effort.load(Ordering::Acquire),
                )
                .label()
                .to_string();
                let budget_ms = cmd_decode_window.read().await.budget_ms();
                let _ =
                    cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::DecodeEffortUpdate {
                        effort,
                        budget_ms,
                    });
            }

            // PAN-270: seed the TX-frequency-mode chip from the shared atomic
            // — the missing sibling of the TxPolicy/FoxMode seeds above. The
            // atomic was seeded from the session-resolved value in
            // `ApplicationCoordinator::new`, so a restored Auto mode shows
            // from frame 1 and the chip can never disagree with what the
            // autonomous service actually reads.
            {
                let mode =
                    pancetta_core::TxFreqMode::from_u8(cmd_tx_freq_mode.load(Ordering::Acquire));
                let _ = cmd_tui_msg_tx
                    .send(pancetta_tui::tui_runner::TuiMessage::TxFreqModeUpdate { mode });
            }

            // PAN-270: say what was restored from the last session — the
            // status line for a restore/supersede, the error banner (the
            // same surface config-load warnings use below) for ignored
            // choices. Headless runs got the same facts as log lines in
            // `ApplicationCoordinator::new`.
            if let Some(status) = &cmd_session_report.status {
                let _ = cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                    component: "Session".to_string(),
                    status: status.clone(),

                    level: pancetta_core::DiagnosticLevel::Info,
                });
            }
            if let Some(message) = &cmd_session_report.error {
                let _ = cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::Error {
                    component: "session".to_string(),
                    message: message.clone(),
                    code: None,
                });
            }

            // Surface any non-fatal config-load warnings to the operator as an
            // error banner (the same path audio-init failures use). A partial
            // or broken pancetta.toml silently reverting to defaults is exactly
            // the trap this closes — the operator now sees it in the TUI.
            for w in &cmd_config_warnings {
                let _ = cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::Error {
                    component: "config".to_string(),
                    message: w.clone(),
                    code: None,
                });
            }

            let mut last_drive_band =
                pancetta_core::Band::from_frequency(pancetta_qso::qso_manager::effective_tx_dial(
                    cmd_operating_freq_hz.load(Ordering::Acquire),
                    cmd_split_tx_hz.load(Ordering::Acquire),
                ));
            while !cmd_shutdown.load(Ordering::Acquire) {
                let current_drive_band = pancetta_core::Band::from_frequency(
                    pancetta_qso::qso_manager::effective_tx_dial(
                        cmd_operating_freq_hz.load(Ordering::Acquire),
                        cmd_split_tx_hz.load(Ordering::Acquire),
                    ),
                );
                if current_drive_band != last_drive_band {
                    last_drive_band = current_drive_band;
                    let selected = cmd_tx_drive.snapshot_for_band(current_drive_band);
                    let _ =
                        cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::TxDriveState {
                            db: selected.db,
                            ceiling_db: cmd_tx_drive.ceiling_db(),
                            mode: selected.mode,
                            available: selected.available,
                        });
                }
                // CQ is now TRANSMITTED by a real CallingCq QSO owned by the
                // QSO component (StartCq → QsoManager::start_cq_manual, which
                // keep-calls every slot and auto-sequences the exchange to
                // completion when a station answers). This task no longer
                // transmits CQ text itself — that would be a SECOND CQ TX
                // source on the same slot/freq (double-TX). `cmd_cq_active` is
                // kept purely as bookkeeping (Shift+Q / F8 / the policy-stop
                // below read it).
                //
                // CQ is an initiation: if the operator cycled the TX policy
                // away from Full while a CQ was running, stop it — clear the
                // active flag (so it doesn't silently resume on return to
                // Full; the operator must re-press `c`) AND cancel the
                // CallingCq QSO in the QSO component so it stops keep-calling.
                if cmd_cq_active.load(Ordering::Relaxed) {
                    let policy =
                        pancetta_core::TxPolicy::from_u8(cmd_tx_policy.load(Ordering::Acquire));
                    if !policy.allows_initiation() {
                        info!(
                            target: "tx.policy",
                            "Stopping manual CQ: TX policy is now {}",
                            policy.label()
                        );
                        cmd_cq_active.store(false, Ordering::Relaxed);
                        let msg = ComponentMessage::new(
                            ComponentId::Tui,
                            ComponentId::Qso,
                            MessageType::QsoMessage(crate::message_bus::QsoMessage::StopCq),
                            Instant::now(),
                        );
                        if let Err(e) = cmd_message_bus.send_message(msg).await {
                            warn!("Failed to cancel CQ QSO on policy change: {}", e);
                        }
                    }
                }

                match tui_cmd_rx.try_recv() {
                    Ok(cmd) => match cmd {
                        pancetta_tui::tui_runner::TuiCommand::AdjustTxDrive { delta_db } => {
                            if cmd_tx_drive.auto_enabled() {
                                let band = pancetta_core::Band::from_frequency(
                                    pancetta_qso::qso_manager::effective_tx_dial(
                                        cmd_operating_freq_hz.load(Ordering::Relaxed),
                                        cmd_split_tx_hz.load(Ordering::Relaxed),
                                    ),
                                );
                                if band.is_none() {
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX drive".into(),
                                            status: "TX drive needs a known TX band".into(),
                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                    continue;
                                }
                                let snapshot = cmd_tx_drive.adjust_band(band, delta_db);
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::TxDriveState {
                                        db: snapshot.db,
                                        ceiling_db: cmd_tx_drive.ceiling_db(),
                                        mode: snapshot.mode,
                                        available: snapshot.available,
                                    },
                                );
                                queue_tx_drive_save(
                                    cmd_session_record.clone(),
                                    cmd_session_state_path.clone(),
                                    cmd_tx_drive.clone(),
                                    cmd_tui_msg_tx.clone(),
                                );
                                continue;
                            }
                            let old = cmd_tx_drive.get();
                            let db = cmd_tx_drive.adjust(delta_db);
                            let _ = cmd_tui_msg_tx.send(
                                pancetta_tui::tui_runner::TuiMessage::TxDriveState {
                                    db,
                                    ceiling_db: cmd_tx_drive.ceiling_db(),
                                    mode: pancetta_core::tx_drive_mode::TxDriveMode::Manual,
                                    available: false,
                                },
                            );
                            if db != old {
                                drive_save_dirty.store(true, Ordering::Release);
                                cmd_config.write().await.audio.levels.output_gain_db = db;
                            }
                            if drive_save_dirty.load(Ordering::Acquire) {
                                let path = cmd_tx_drive_path.clone();
                                let is_toml = cmd_tx_drive_is_toml;
                                let (respond, response) = tokio::sync::oneshot::channel();
                                let submitted = cmd_config_write_tx.send(ConfigFileWriteRequest {
                                    work: Box::new(move || {
                                        let target = resolve_config_write_target(&path)?;
                                        pancetta_config::Config::save_output_gain_db(
                                            &target, is_toml, db,
                                        )
                                    }),
                                    respond,
                                });
                                let generation =
                                    drive_save_generation.fetch_add(1, Ordering::AcqRel) + 1;
                                let latest = drive_save_generation.clone();
                                let dirty = drive_save_dirty.clone();
                                let echo = cmd_tui_msg_tx.clone();
                                tokio::spawn(async move {
                                    let result = if submitted.is_ok() {
                                        response.await.unwrap_or_else(|_| {
                                            Err(pancetta_config::ConfigError::Validation(
                                                "TX drive config write worker closed".into(),
                                            ))
                                        })
                                    } else {
                                        Err(pancetta_config::ConfigError::Validation(
                                            "TX drive config write worker closed".into(),
                                        ))
                                    };
                                    if result.is_ok()
                                        && latest.load(Ordering::Acquire) == generation
                                    {
                                        dirty.store(false, Ordering::Release);
                                    }
                                    if let Err(error) = result {
                                        warn!("Could not save TX drive: {error}");
                                        if latest.load(Ordering::Acquire) == generation {
                                            let _ = echo.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                                component: "TX drive".into(),
                                                status: "TX drive changed for this session only. Could not save TX drive.".into(),
                                                level: pancetta_core::DiagnosticLevel::Warn,
                                            });
                                            let _ = echo.send(pancetta_tui::tui_runner::TuiMessage::DiagnosticEvent {
                                                ts: UtcTimestamp::now(),
                                                target: "tx.drive",
                                                level: pancetta_core::DiagnosticLevel::Warn,
                                                text: "TX drive changed for this session only. Could not save TX drive.".into(),
                                                qso_id: None,
                                                callsign: None,
                                            });
                                        }
                                    }
                                });
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::ToggleTxDriveMode => {
                            if !cmd_tx_drive.auto_enabled() {
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX drive".into(),
                                        status: "Auto drive is disabled in config".into(),
                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            let band = pancetta_core::Band::from_frequency(
                                pancetta_qso::qso_manager::effective_tx_dial(
                                    cmd_operating_freq_hz.load(Ordering::Relaxed),
                                    cmd_split_tx_hz.load(Ordering::Relaxed),
                                ),
                            );
                            if band.is_none() {
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX drive".into(),
                                        status: "TX drive needs a known TX band".into(),
                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            let snapshot = cmd_tx_drive.toggle_band(band);
                            let _ = cmd_tui_msg_tx.send(
                                pancetta_tui::tui_runner::TuiMessage::TxDriveState {
                                    db: snapshot.db,
                                    ceiling_db: cmd_tx_drive.ceiling_db(),
                                    mode: snapshot.mode,
                                    available: snapshot.available,
                                },
                            );
                            queue_tx_drive_save(
                                cmd_session_record.clone(),
                                cmd_session_state_path.clone(),
                                cmd_tx_drive.clone(),
                                cmd_tui_msg_tx.clone(),
                            );
                        }
                        pancetta_tui::tui_runner::TuiCommand::SendMessage {
                            text,
                            frequency_offset,
                        } => {
                            info!(
                                "TUI SendMessage: '{}' at {:.0} Hz (waterfall cursor)",
                                text, frequency_offset
                            );
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Ft8Transmitter,
                                MessageType::TransmitRequest {
                                    attempt_id: None,
                                    message_text: text,
                                    frequency_offset,
                                    qso_id: None,
                                    tx_parity: None, // TUI manual send: no DX context
                                    origin: crate::message_bus::TxOrigin::Local,
                                    remote_client_key_id: None,
                                },
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward TUI command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::CallStation {
                            callsign,
                            frequency,
                            dx_parity,
                        } => {
                            // CallStation initiates a NEW contact with a CQer
                            // (DX-hunter pounce). Gated by the TX policy: only
                            // Full permits initiation. RespondOnly/Disabled
                            // refuse and warn the operator.
                            let policy = pancetta_core::TxPolicy::from_u8(
                                cmd_tx_policy.load(Ordering::Acquire),
                            );
                            // Refuse to call our own station — catches the case
                            // where our callsign slipped into the DX Hunter and
                            // the operator accidentally pressed Space on it.
                            if pancetta_qso::exchange::callsigns_match(&callsign, &cmd_our_callsign)
                            {
                                warn!(
                                    target: "qso.security",
                                    "Refusing to call our own station {}", callsign
                                );
                                crate::coordinator::tx::emit_diagnostic_full(
                                    &cmd_message_bus,
                                    ComponentId::Qso,
                                    "qso.security",
                                    pancetta_core::DiagnosticLevel::Warn,
                                    format!("Refusing to call our own station {callsign}"),
                                    None,
                                    Some(&callsign),
                                )
                                .await;
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: format!(
                                            "Refusing to call our own station ({})",
                                            callsign
                                        ),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            // PAN-617: rig control off (no dev opt-in) never transmits;
                            // refuse the initiation with a status line instead of
                            // queueing a frame the worker would block every slot.
                            if let Some(refusal) = rig_control_off_refusal(
                                &cmd_message_bus.rig_control_off,
                                &format!("call {callsign}"),
                            ) {
                                warn!(target: "tx.policy", "Refusing CallStation {callsign}: rig control is off");
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: refusal,
                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            if !policy.allows_initiation() {
                                warn!(
                                    target: "tx.policy",
                                    "Refusing CallStation {} ({} Hz): TX policy is {} \
                                     (initiation disallowed)",
                                    callsign, frequency, policy.label()
                                );
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: format!(
                                            "Can't call {} — TX policy is {} (press g for Full)",
                                            callsign,
                                            policy.label()
                                        ),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            info!("TUI CallStation: {} at {} Hz", callsign, frequency);
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(crate::message_bus::QsoMessage::StartQso {
                                    callsign,
                                    frequency,
                                    dx_parity,
                                    // TUI-initiated call is LOCAL (byte-identical to prior).
                                    remote_origin: false,
                                    remote_client_key_id: None,
                                    dx_offset_unknown: false,
                                }),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward CallStation command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::LookupCallsign { callsign } => {
                            super::qrz_lookup::handle_lookup_callsign(&qrz_ctx, callsign).await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::CallNetworkSpot {
                            callsign,
                            band,
                            dial_hz,
                            audio_offset_hz,
                        } => {
                            // PAN-287: admit, QSY when needed (after PTT-off), then call.
                            info!(
                                "TUI CallNetworkSpot: {} {} Hz offset {:?}",
                                callsign, dial_hz, audio_offset_hz
                            );
                            let call = super::spot_call::SpotCall {
                                callsign,
                                band,
                                dial_hz,
                                audio_offset_hz,
                            };
                            super::spot_call::handle_spot_call(&spot_ctx, call).await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::EngageHound {
                            callsign,
                            fox_freq,
                            dx_parity,
                            fox_grid,
                        } => {
                            // EngageHound initiates a Hound QSO with the Fox.
                            // Gated by the TX policy exactly like CallStation —
                            // Hound engagement is an initiation (the Hound calls
                            // the Fox first), so RespondOnly/Disabled both refuse.
                            let policy = pancetta_core::TxPolicy::from_u8(
                                cmd_tx_policy.load(Ordering::Acquire),
                            );
                            // Refuse to call our own station in Hound mode.
                            if pancetta_qso::exchange::callsigns_match(&callsign, &cmd_our_callsign)
                            {
                                warn!(
                                    target: "qso.security",
                                    "Refusing EngageHound on our own callsign {}", callsign
                                );
                                crate::coordinator::tx::emit_diagnostic_full(
                                    &cmd_message_bus,
                                    ComponentId::Qso,
                                    "qso.security",
                                    pancetta_core::DiagnosticLevel::Warn,
                                    format!("Refusing EngageHound on our own callsign {callsign}"),
                                    None,
                                    Some(&callsign),
                                )
                                .await;
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: format!(
                                            "Refusing Hound on our own station ({})",
                                            callsign
                                        ),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            if !policy.allows_initiation() {
                                warn!(
                                    target: "tx.policy",
                                    "Refusing EngageHound {} ({} Hz): TX policy is {} \
                                     (initiation disallowed)",
                                    callsign, fox_freq, policy.label()
                                );
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: format!(
                                            "Can't engage Hound on {} — TX policy is {} \
                                             (press g for Full)",
                                            callsign,
                                            policy.label()
                                        ),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            info!(
                                "TUI EngageHound: Fox={} at {} Hz parity={:?} grid={:?}",
                                callsign, fox_freq, dx_parity, fox_grid
                            );
                            let _ = cmd_tui_msg_tx.send(
                                pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                    component: "TX".to_string(),
                                    // PAN-259: the Fox offset is where we hear
                                    // the Fox, not where we call it, so the
                                    // status claims no call offset here.
                                    status: format!("Hound: engaging {} as Fox...", callsign),
                                    level: pancetta_core::DiagnosticLevel::Info,
                                },
                            );
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(
                                    crate::message_bus::QsoMessage::EngageHound {
                                        callsign,
                                        fox_freq,
                                        dx_parity,
                                        fox_grid,
                                    },
                                ),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward EngageHound command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::RespondToCaller {
                            callsign,
                            frequency,
                            dx_parity,
                            step,
                            snr,
                        } => {
                            info!(
                                "TUI RespondToCaller: {} at {} Hz (step {:?})",
                                callsign, frequency, step
                            );
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(
                                    crate::message_bus::QsoMessage::RespondToCaller {
                                        callsign,
                                        frequency,
                                        dx_parity,
                                        step,
                                        snr,
                                        // TUI-initiated answer is LOCAL.
                                        remote_origin: false,
                                        remote_client_key_id: None,
                                    },
                                ),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward RespondToCaller command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::WatchlistToggle { callsign } => {
                            let action = {
                                let mut pins = watchlist_pins
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if pins.iter().any(|p| p.eq_ignore_ascii_case(&callsign)) {
                                    pins.retain(|p| !p.eq_ignore_ascii_case(&callsign));
                                    crate::message_bus::WatchlistAction::Unpin
                                } else {
                                    pins.push(callsign.clone());
                                    crate::message_bus::WatchlistAction::Pin
                                }
                            };
                            let _ = cmd_message_bus
                                .send_message_durable(ComponentMessage::new(
                                    ComponentId::Tui,
                                    ComponentId::Autonomous,
                                    MessageType::WatchlistEdit { callsign, action },
                                    Instant::now(),
                                ))
                                .await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::NeverCallAdd { entry } => {
                            // PAN-589: block at once, then persist. The
                            // report task is detached, like the device
                            // picker's, so the relay loop never waits on disk.
                            let _ = apply_never_call_add(
                                &entry,
                                &cmd_never_call,
                                &cmd_config,
                                NeverCallPersist {
                                    write_tx: &cmd_config_write_tx,
                                    config_path: &cmd_config_path,
                                    is_toml: cmd_config_write_is_toml,
                                },
                                &cmd_tui_msg_tx,
                            )
                            .await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::AbortQso { qso_id } => {
                            info!("TUI AbortQso: {}", qso_id);
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(crate::message_bus::QsoMessage::AbortQso {
                                    qso_id,
                                }),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward AbortQso command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::ResendQso { qso_id } => {
                            info!("TUI ResendQso: {}", qso_id);
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(
                                    crate::message_bus::QsoMessage::ResendQso { qso_id },
                                ),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward ResendQso command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::SetFrequency { vfo, frequency } => {
                            info!("TUI SetFrequency: VFO {} -> {} Hz", vfo, frequency);
                            // C9 band-change teardown, split clear and the rig
                            // command live in `spot_call::qsy_send` (PAN-287); a
                            // commanded dial change also clears the allocator's
                            // old-band data and cancels a parked spot call.
                            let _spot_lock = spot_ctx.spot_qsy_lock.lock().await;
                            super::spot_call::note_operator_frequency_change(&spot_ctx);
                            super::spot_call::qsy_to(
                                &spot_ctx.qsy,
                                ComponentId::Tui,
                                vfo,
                                frequency,
                            )
                            .await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::SetSplit {
                            enabled,
                            tx_frequency,
                        } => {
                            info!(target: "rig.split", "TUI SetSplit enabled={} tx={} Hz", enabled, tx_frequency);
                            let store = super::forward_split_change(
                                &cmd_message_bus,
                                ComponentId::Tui,
                                &cmd_split_tx_hz,
                                enabled,
                                tx_frequency,
                            )
                            .await;
                            // Push authoritative split state to the TUI chip.
                            let _ = cmd_tui_msg_tx.send(
                                pancetta_tui::tui_runner::TuiMessage::SplitUpdate { tx_hz: store },
                            );
                        }
                        pancetta_tui::tui_runner::TuiCommand::Quit => {
                            info!("TUI requested application quit");
                            cmd_shutdown.store(true, Ordering::Release);
                            break;
                        }
                        pancetta_tui::tui_runner::TuiCommand::StartCq {
                            frequency_offset,
                            modifier,
                        } => {
                            // Calling CQ is an initiation. Gated by TX policy:
                            // only Full permits it.
                            let policy = pancetta_core::TxPolicy::from_u8(
                                cmd_tx_policy.load(Ordering::Acquire),
                            );
                            // PAN-617: rig control off (no dev opt-in) never transmits;
                            // refuse the initiation with a status line instead of
                            // queueing a frame the worker would block every slot.
                            if let Some(refusal) = rig_control_off_refusal(
                                &cmd_message_bus.rig_control_off,
                                "start CQ",
                            ) {
                                warn!(target: "tx.policy", "Refusing StartCq: rig control is off");
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: refusal,
                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            if !policy.allows_initiation() {
                                warn!(
                                    target: "tx.policy",
                                    "Refusing StartCq: TX policy is {} (initiation disallowed)",
                                    policy.label()
                                );
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status: format!(
                                            "Can't start CQ — TX policy is {} (press g for Full)",
                                            policy.label()
                                        ),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                                continue;
                            }
                            info!(
                                "TUI StartCq: starting manual CQ QSO at {:.0} Hz (waterfall \
                                 cursor)",
                                frequency_offset
                            );
                            // Bookkeeping only — the CQ is TRANSMITTED by a real
                            // CallingCq QSO owned by the QSO component (below),
                            // NOT the old text-only loop in this task, so there
                            // is exactly one CQ TX source per slot (no
                            // double-TX). The QSO keep-calls every slot and,
                            // when a station answers, auto-sequences the
                            // exchange to Completed + ADIF log.
                            cmd_cq_active.store(true, Ordering::Relaxed);
                            // tx_parity = None: calling CQ we choose our own slot
                            // parity; let the TX scheduler resolve it via the
                            // configured self-parity fallback (consistent with
                            // QsoManager::start_cq's default).
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(crate::message_bus::QsoMessage::StartCq {
                                    frequency: frequency_offset.round().max(0.0) as u64,
                                    tx_parity: None,
                                    // TUI `c` key CQ is LOCAL.
                                    remote_origin: false,
                                    remote_client_key_id: None,
                                    // PAN-573: the operator's session-only CQ
                                    // modifier; the QSO component gates it.
                                    cq_modifier: modifier,
                                }),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward StartCq command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::StopCq => {
                            info!("TUI StopCq: stopping manual CQ QSO");
                            cmd_cq_active.store(false, Ordering::Relaxed);
                            // Cancel the un-answered CallingCq QSO in the QSO
                            // component (an already-answered exchange is left to
                            // finish).
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(crate::message_bus::QsoMessage::StopCq),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward StopCq command: {}", e);
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::OperatorEmergencyStop => {
                            // hb-161: Phase 5 emergency stop. Operator
                            // pressed Shift+Q. Halt every TX path the
                            // station can drive, then cancel every active
                            // QSO; see `emergency_stop` for the full
                            // rationale. Logged at WARN with
                            // target=operator.override so it stands out in
                            // the journal. The operator re-enables
                            // autonomous explicitly: the TUI `a` key sends
                            // ToggleAutonomous, which re-sets this same
                            // runtime gate (Batch 93), and restores TX with
                            // the policy cycle key (`g`). We don't
                            // auto-restore.
                            emergency_stop(&cmd_tx_policy_ctx).await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::CycleTxPolicy => {
                            // Operator pressed `g`: cycle the global TX policy
                            // Full → RespondOnly → Disabled → Full, echoing the
                            // new state to the TUI banner and — PAN-341 — to
                            // connected remote peers. See `cycle_tx_policy`.
                            cycle_tx_policy(&cmd_tx_policy_ctx).await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::CycleOperatingMode { dial_seq } => {
                            // Operator pressed Shift+M: cycle the station-wide
                            // operating mode FT8 → FT4 → FT8 (also FT2 with
                            // the `ft2` feature). Unlike
                            // CycleTxPolicy this can be REFUSED (a QSO is
                            // active) — no optimistic local flip; the TUI
                            // waits for either a ModeUpdate (success) or a
                            // StatusUpdate (refusal) echo.
                            let current = pancetta_config::OperatingMode::from_u8(
                                cmd_active_protocol_mode.load(Ordering::Relaxed),
                            );
                            let next = super::next_operating_mode(current);
                            // PAN-287: a parked spot call's dial was resolved
                            // for the old mode; a successful switch cancels it.
                            // PAN-532: a success also advances the mode-dial
                            // generation under the same lock.
                            let mut mode_dial_generation = None;
                            let switched = super::spot_call::switch_mode_cancelling_parked(
                                &spot_ctx,
                                super::mode_dial::advancing(
                                    &cmd_message_bus.mode_dial,
                                    &mut mode_dial_generation,
                                    || {
                                        super::try_switch_operating_mode(
                                            next,
                                            &cmd_active_tx_qsos,
                                            &cmd_decode_window,
                                            &cmd_active_protocol_mode,
                                            &cmd_active_slot_ns,
                                            &cmd_active_decode_phase_ns,
                                            &cmd_current_decode_effort,
                                            &cmd_resolved_hardware_tier,
                                        )
                                    },
                                ),
                            )
                            .await;
                            match switched {
                                Ok(cancelled_spot_call) => {
                                    let mode_str = super::mode_str(next).to_string();
                                    warn!(
                                        target: "operator.override",
                                        "Operator switched operating mode: {} -> {}",
                                        super::mode_str(current),
                                        mode_str
                                    );
                                    let set_mode_msg = ComponentMessage::new(
                                        ComponentId::Tui,
                                        ComponentId::Qso,
                                        MessageType::QsoMessage(
                                            crate::message_bus::QsoMessage::SetOperatingMode {
                                                mode: mode_str.clone(),
                                            },
                                        ),
                                        Instant::now(),
                                    );
                                    if let Err(e) = cmd_message_bus.send_message(set_mode_msg).await
                                    {
                                        warn!(
                                            "Failed to notify QSO component of mode switch: {}",
                                            e
                                        );
                                    }
                                    // dispensa Q-0027: relay the new mode to already-
                                    // connected remote-gateway clients, same additive
                                    // pattern as Frequency/Split (no-op when the
                                    // gateway is disabled).
                                    super::remote_gateway::relay_to_gateway(
                                        &cmd_message_bus,
                                        &cmd_display_feed_enabled,
                                        ComponentId::Tui,
                                        MessageType::ModeStatus {
                                            mode: mode_str.clone(),
                                        },
                                    )
                                    .await;
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::ModeUpdate {
                                            mode: mode_str,
                                            dial_seq,
                                        },
                                    );
                                    // PAN-532: move a dial parked on the old
                                    // mode's standard frequency to the new
                                    // mode's. Hamlib decides from a fresh CAT
                                    // read, so a hand-tuned dial stays put.
                                    if let Some(warning) = super::mode_dial::request_retune(
                                        &cmd_message_bus,
                                        current,
                                        next,
                                        mode_dial_generation,
                                    )
                                    .await
                                    {
                                        let _ = cmd_tui_msg_tx.send(
                                            pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                                component: "Hamlib".to_string(),
                                                status: warning,
                                                level: pancetta_core::DiagnosticLevel::Warn,
                                            },
                                        );
                                    }
                                    // Last, so no status line above overwrites it.
                                    if let Some(call) = cancelled_spot_call {
                                        super::spot_call::report_mode_change_cancel(
                                            &spot_ctx, &call,
                                        );
                                    }
                                }
                                Err(super::ModeSwitchError::QsosActive(n)) => {
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "Mode".to_string(),
                                            status: format!(
                                                "can't switch mode: {} QSO(s) active",
                                                n
                                            ),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                }
                                Err(super::ModeSwitchError::QsoSetUnavailable) => {
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "Mode".to_string(),
                                            status: "can't switch mode: QSO state unavailable"
                                                .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                }
                                Err(super::ModeSwitchError::ConfigLockBusy) => {
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "Mode".to_string(),
                                            status: "mode switch busy, try again".to_string(),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                }
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::CycleDecodeEffort => {
                            // Operator pressed `e`: cycle the live decode-effort
                            // preset Eco → Standard → Deep → Max → Auto → Eco
                            // (decoder-speed-overhaul Task 15). Unlike
                            // CycleOperatingMode this can NEVER be refused — a
                            // budget change never invalidates in-flight decode
                            // state (spec §6.2) — so there is no active-QSO
                            // gate and no optimistic local flip on the TUI side;
                            // the TUI simply waits for this authoritative echo.
                            //
                            // PAN-164: the cycle, its tier read and its
                            // publish all happen under one `decode_window`
                            // write guard, so the hot loop sees the whole
                            // change (budget + the Ft8Config overrides
                            // derived from it) or none of it. Reading the
                            // tier under the lock also serialises this with
                            // the tier probe, which stores it inside its own
                            // critical section on this same lock (PAN-156
                            // rounds 2 and 6): whichever runs second
                            // publishes a consistent final state.
                            let (next, budget_ms, tier) = {
                                let mut window_guard = cmd_decode_window.write().await;
                                let tier = pancetta_ft8::tier_probe::HardwareTier::from_u8(
                                    cmd_resolved_hardware_tier.load(Ordering::Acquire),
                                );
                                let (next, budget_ms) = super::effort::cycle_decode_effort(
                                    &cmd_current_decode_effort,
                                    &mut window_guard,
                                    tier,
                                );
                                (next, budget_ms, tier)
                            };
                            // PAN-270: persist the operator's live choice
                            // (outside the decode_window guard — no decode
                            // state is involved). The baseline recorded is
                            // the RUNNING config effort (the shared snapshot),
                            // not the config file on disk: `decoder.effort`
                            // never hot-applies, so the snapshot is exactly
                            // the value the station was running when the
                            // choice was made — and an edit made after the
                            // choice still differs at the next startup
                            // compare.
                            let config_effort_now = cmd_config.read().await.decoder.effort;
                            super::session_state::persist_session_choice(
                                &cmd_session_record,
                                &cmd_session_state_path,
                                super::session_state::SessionChoiceUpdate::DecodeEffort {
                                    choice: next,
                                    config_at_save: config_effort_now,
                                },
                            );
                            let label = next.label().to_string();
                            info!(
                                target: "decoder.effort",
                                "Operator cycled decode effort -> {} (budget={}ms, tier={})",
                                label,
                                budget_ms,
                                tier.as_str()
                            );
                            let _ = cmd_tui_msg_tx.send(
                                pancetta_tui::tui_runner::TuiMessage::DecodeEffortUpdate {
                                    effort: label,
                                    budget_ms,
                                },
                            );
                        }
                        pancetta_tui::tui_runner::TuiCommand::ToggleTxFreqMode => {
                            // Operator pressed `f`: toggle the TX-frequency mode
                            // Hold ↔ Auto. Hold (default) keeps the operator's
                            // picked offset sticky; Auto lets pancetta choose and
                            // adjust it (smart allocator + collision jitter +
                            // adaptive stall switch/revert + the `u` nudge).
                            // Update the shared atomic; the TUI
                            // chip is driven optimistically on the key side.
                            let prev = pancetta_core::TxFreqMode::from_u8(
                                cmd_tx_freq_mode.load(Ordering::Acquire),
                            );
                            let next = prev.toggle();
                            // PAN-38 round 3 (Codex): bump the generation
                            // BEFORE storing the new mode, both SeqCst,
                            // paired with `AutonomousOperator::tx_freq_auto`/
                            // the PAN-39 generation check reading in
                            // "mode first, generation second" order --
                            // see those call sites' doc comments for why
                            // this specific pairing (and not just Acquire/
                            // Release on each independently) closes the
                            // race where a concurrent reader could observe
                            // the new mode but the pre-bump generation,
                            // firing neither invalidation check.
                            //
                            // PAN-143: also under `cmd_ptt_sync_gate` so this
                            // store is mutually exclusive with QsoManager's
                            // `apply_tx_offset_switch` recheck of the same
                            // atomic, closing (not just narrowing) that race.
                            {
                                let _ptt_sync = cmd_ptt_sync_gate.lock().await;
                                cmd_tx_freq_mode_generation.fetch_add(1, Ordering::SeqCst);
                                cmd_tx_freq_mode.store(next.as_u8(), Ordering::SeqCst);
                            }
                            // PAN-270: persist the toggled mode (outside the
                            // PTT gate; the record write touches no shared
                            // atomic). A mode-only save must never refresh
                            // the effort record's config baseline.
                            super::session_state::persist_session_choice(
                                &cmd_session_record,
                                &cmd_session_state_path,
                                super::session_state::SessionChoiceUpdate::TxFreqMode(next),
                            );
                            info!(
                                target: "tx.freq",
                                "Operator toggled TX-frequency mode: {} -> {}",
                                prev.label(),
                                next.label()
                            );
                            let _ = cmd_tui_msg_tx.send(
                                pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                    component: "TX".to_string(),
                                    status: format!("TX freq: {}", next.label()),

                                    level: pancetta_core::DiagnosticLevel::Info,
                                },
                            );
                        }
                        pancetta_tui::tui_runner::TuiCommand::SetTxOffset { offset_hz } => {
                            // Operator used the `o` modal to set or clear the held
                            // TX audio offset.
                            // Some(hz) → store hz, flip mode to Hold so the offset
                            //            is actually used by the manual-call handler.
                            // None     → store 0 (Auto/unset), flip mode to Auto.
                            match offset_hz {
                                Some(hz) => {
                                    cmd_tx_offset_hold_hz.store(hz, Ordering::Relaxed);
                                    // PAN-38 round 3: generation-before-mode,
                                    // both SeqCst -- see ToggleTxFreqMode's
                                    // comment above for the full reasoning.
                                    // PAN-143: also under `cmd_ptt_sync_gate`
                                    // -- see ToggleTxFreqMode's PAN-143 note.
                                    {
                                        let _ptt_sync = cmd_ptt_sync_gate.lock().await;
                                        cmd_tx_freq_mode_generation.fetch_add(1, Ordering::SeqCst);
                                        cmd_tx_freq_mode.store(
                                            pancetta_core::TxFreqMode::Hold.as_u8(),
                                            Ordering::SeqCst,
                                        );
                                    }
                                    // PAN-270: an `o`-modal set forces Hold —
                                    // persist that mode choice.
                                    super::session_state::persist_session_choice(
                                        &cmd_session_record,
                                        &cmd_session_state_path,
                                        super::session_state::SessionChoiceUpdate::TxFreqMode(
                                            pancetta_core::TxFreqMode::Hold,
                                        ),
                                    );
                                    info!(
                                        target: "tx.freq",
                                        "Operator set TX offset hold @ {} Hz (mode → Hold)",
                                        hz
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: format!("TX offset held @ {} Hz", hz),

                                            level: pancetta_core::DiagnosticLevel::Info,
                                        },
                                    );
                                }
                                None => {
                                    cmd_tx_offset_hold_hz.store(0, Ordering::Relaxed);
                                    // PAN-38 round 3: generation-before-mode,
                                    // both SeqCst -- see ToggleTxFreqMode's
                                    // comment above for the full reasoning.
                                    // PAN-143: also under `cmd_ptt_sync_gate`
                                    // -- see ToggleTxFreqMode's PAN-143 note.
                                    {
                                        let _ptt_sync = cmd_ptt_sync_gate.lock().await;
                                        cmd_tx_freq_mode_generation.fetch_add(1, Ordering::SeqCst);
                                        cmd_tx_freq_mode.store(
                                            pancetta_core::TxFreqMode::Auto.as_u8(),
                                            Ordering::SeqCst,
                                        );
                                    }
                                    // PAN-270: an `o`-modal clear forces Auto
                                    // — persist that mode choice.
                                    super::session_state::persist_session_choice(
                                        &cmd_session_record,
                                        &cmd_session_state_path,
                                        super::session_state::SessionChoiceUpdate::TxFreqMode(
                                            pancetta_core::TxFreqMode::Auto,
                                        ),
                                    );
                                    info!(
                                        target: "tx.freq",
                                        "Operator cleared TX offset hold (mode → Auto)"
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: "TX offset auto (Tx=Rx)".to_string(),

                                            level: pancetta_core::DiagnosticLevel::Info,
                                        },
                                    );
                                }
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::NudgeTxOffset => {
                            // PAN-72: prefer an active QSO (force a Switch,
                            // bypassing stall_cycles -- operator-forced);
                            // fall back to the CQ-hunting one-shot flag if
                            // none is active. Does not touch
                            // tx_freq_mode/tx_offset_hold_hz -- this must
                            // not leave Auto mode. Actual decision logic
                            // lives in `resolve_nudge_tx_offset` (directly
                            // unit-tested); this arm just snapshots
                            // `active_tx_qsos` and echoes a status line.
                            let active: std::collections::HashSet<String> = cmd_active_tx_qsos
                                .read()
                                .map(|s| s.clone())
                                .unwrap_or_default();
                            // Round 2 finding 4: `active` still contains a
                            // completed QSO for its 45s trailing-73 grace
                            // window, so it cannot be trusted to answer
                            // "is there a QSO to nudge?". Ask the QSO
                            // engine itself. Clone the handle out of the
                            // watch `Ref` and drop it BEFORE the `.await`
                            // (same reason as the autonomous drain's own
                            // borrow), and re-borrow fresh each press so a
                            // Qso-component restart is picked up. `None`
                            // (component not up) preserves the pre-filter
                            // behavior -- see `resolve_nudge_tx_offset`.
                            // PAN-72 round-8 redesign (fix 3): derive
                            // `auto_calling_cq_ids` from the SAME
                            // `get_active_qsos()` result as `live_qso_ids` —
                            // no extra `QsoManager` call needed. These are
                            // the QSOs an ordinary `u` nudge must NOT route
                            // through `pending_qso_offset_requests`: an
                            // autonomous self-CQ's `CallingCq` retransmit is
                            // deliberately dormant for `CallInitiation::Auto`
                            // (`rearm_manual_calls_at` only re-keys Manual),
                            // so that path would silently update metadata
                            // with no frame ever re-sent. See
                            // `resolve_nudge_tx_offset`'s doc comment.
                            // PAN-72 round-9 fix (Codex round 9, finding 2):
                            // `rearm_eligible_ids` derived from the SAME
                            // `get_active_qsos()` result as the two sets
                            // above -- the live QSOs whose CURRENT state
                            // `QsoManager::rearm_manual_calls_at` will
                            // actually retransmit a frame for. See
                            // `qso_state_is_rearm_eligible` and
                            // `resolve_nudge_tx_offset`'s doc comment.
                            let (live_qso_ids, auto_calling_cq_ids, rearm_eligible_ids) = {
                                let manager = cmd_qso_manager_watch.borrow().clone();
                                match manager {
                                    Some(m) => {
                                        let active_qsos = m.get_active_qsos().await;
                                        let live: std::collections::HashSet<_> =
                                            active_qsos.iter().map(|(id, _)| *id).collect();
                                        let auto_calling_cq: std::collections::HashSet<_> =
                                            active_qsos
                                                .iter()
                                                .filter(|(_, progress)| {
                                                    progress.metadata.initiated_by
                                                        == pancetta_qso::states::CallInitiation::Auto
                                                        && matches!(
                                                            progress.state,
                                                            pancetta_qso::states::QsoState::CallingCq { .. }
                                                        )
                                                })
                                                .map(|(id, _)| *id)
                                                .collect();
                                        let rearm_eligible: std::collections::HashSet<_> =
                                            active_qsos
                                                .iter()
                                                .filter(|(_, progress)| {
                                                    qso_state_is_rearm_eligible(progress)
                                                })
                                                .map(|(id, _)| *id)
                                                .collect();
                                        (Some(live), Some(auto_calling_cq), Some(rearm_eligible))
                                    }
                                    None => (None, None, None),
                                }
                            };
                            let switched = resolve_nudge_tx_offset(
                                &cmd_tx_freq_mode,
                                &active,
                                live_qso_ids.as_ref(),
                                auto_calling_cq_ids.as_ref(),
                                rearm_eligible_ids.as_ref(),
                                &cmd_active_tx_offsets,
                                &cmd_pending_qso_offset_requests,
                                &cmd_pending_cq_offset_nudge,
                            );
                            match switched {
                                NudgeOutcome::ActiveQso(qso_id) => {
                                    info!(
                                        target: "tx.freq",
                                        "TUI NudgeTxOffset: forcing offset switch for active QSO {}",
                                        qso_id
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: "Nudging active QSO to a new offset"
                                                .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Info,
                                        },
                                    );
                                }
                                NudgeOutcome::CqNudgeArmed => {
                                    info!(
                                        target: "tx.freq",
                                        "TUI NudgeTxOffset: no active QSO — armed a CQ-offset nudge \
                                         (takes effect only if the next autonomous cycle is CQ-hunting)"
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status:
                                                "CQ-offset nudge armed — takes effect only if the \
                                                      next autonomous cycle is CQ-hunting"
                                                    .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Info,
                                        },
                                    );
                                }
                                NudgeOutcome::HeldNoOp => {
                                    // Hold mode, with or without an active QSO:
                                    // for a QSO the downstream allocator would
                                    // ignore `avoid_hz` and hand back the parked
                                    // offset (a no-op at best, an unwanted move
                                    // onto the park offset at worst); for the CQ
                                    // fallback `decide_at`'s `tx_freq_auto()`
                                    // gate consumes and discards the flag. Say so
                                    // instead of claiming a nudge happened.
                                    info!(
                                        target: "tx.freq",
                                        "TUI NudgeTxOffset ignored: TX-frequency mode is Hold"
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: "TX offset is Hold — press `f` for Auto to \
                                                     enable nudging"
                                                .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                }
                                NudgeOutcome::NoEligibleTarget => {
                                    // PAN-72 round-9 fix (Codex round 9,
                                    // finding 2): a live QSO exists but its
                                    // current state cannot retransmit a
                                    // frame -- say so instead of claiming a
                                    // nudge happened.
                                    info!(
                                        target: "tx.freq",
                                        "TUI NudgeTxOffset ignored: the active QSO's current \
                                         state cannot retransmit a frame"
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: "Nudge ignored — the active QSO's current \
                                                     state can't retransmit a frame"
                                                .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                }
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::StopTx => {
                            // `h`: abort the in-flight TX and unkey a manual key-down (PAN-666).
                            halt_current_tx(&cmd_tx_policy_ctx).await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::ToggleTune => {
                            // F4 toggle. If a tune is already in flight,
                            // abort it. Otherwise queue a new TuneRequest
                            // and arm the auto-stop tracker.
                            let now = tokio::time::Instant::now();
                            let active = {
                                let guard = cmd_tune_until.read().await;
                                matches!(*guard, Some(t) if t > now)
                            };
                            if !active
                                && cmd_calibration_until.read().await.is_some_and(|t| t > now)
                            {
                                let _ = cmd_tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                    component: "TX".to_string(),
                                    status: "Can't tune — drive calibration is running (press h to halt)".to_string(),
                                    level: pancetta_core::DiagnosticLevel::Warn,
                                });
                                continue;
                            }
                            if active {
                                info!("TUI ToggleTune: aborting in-flight tune (F4)");
                                cmd_abort_current_tx.store(true, Ordering::Release);
                                *cmd_tune_until.write().await = None;
                            } else {
                                // PAN-617: rig control off (no dev opt-in) never transmits;
                                // refuse the initiation with a status line instead of
                                // queueing a frame the worker would block every slot.
                                if let Some(refusal) = rig_control_off_refusal(
                                    &cmd_message_bus.rig_control_off,
                                    "tune",
                                ) {
                                    warn!(target: "tx.policy", "Refusing tune start: rig control is off");
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: refusal,
                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                    continue;
                                }
                                // TX-policy safety gate: starting a tune puts a
                                // carrier on the air. Refuse it when the global
                                // policy is Disabled (RX-only). (Aborting an
                                // in-flight tune above is always allowed.)
                                let policy = pancetta_core::TxPolicy::from_u8(
                                    cmd_tx_policy.load(Ordering::Acquire),
                                );
                                if !policy.allows_any_tx()
                                    || cmd_tx_restart_inhibit.load(Ordering::Acquire) != 0
                                {
                                    warn!(
                                        target: "tx.policy",
                                        "Refusing tune start: TX policy is {} (RX-only)",
                                        policy.label()
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "TX".to_string(),
                                            status: "Can't tune — TX is DISABLED (press g \
                                                     to re-enable)"
                                                .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                    continue;
                                }
                                info!(
                                    "TUI ToggleTune: starting {}s tone at {} Hz",
                                    TUNE_DURATION_SECS, TUNE_TONE_HZ
                                );
                                let msg = ComponentMessage::new(
                                    ComponentId::Tui,
                                    ComponentId::Ft8Transmitter,
                                    MessageType::TuneRequest {
                                        duration_secs: TUNE_DURATION_SECS,
                                        tone_offset_hz: TUNE_TONE_HZ,
                                    },
                                    Instant::now(),
                                );
                                if let Err(e) = cmd_message_bus.send_message(msg).await {
                                    warn!("Failed to send TuneRequest: {}", e);
                                } else {
                                    *cmd_tune_until.write().await =
                                        Some(now + Duration::from_secs(TUNE_DURATION_SECS as u64));
                                }
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::StartDriveCalibration => {
                            start_drive_calibration(&cmd_calibration_ctx).await;
                        }
                        pancetta_tui::tui_runner::TuiCommand::ToggleAutonomous => {
                            // Batch 93: operator pressed `a`. Flip the SAME
                            // runtime gate OperatorEmergencyStop clears — this
                            // is the documented Shift+Q → `a` recovery path.
                            // Re-enabling NEVER starts a TX directly: the gate
                            // is only read by the autonomous loop before
                            // dispatching TX items its decision engine (with
                            // its own slot/priority/QSO gates) produced.
                            let toggled = toggle_autonomous_with_permission(
                                &cmd_autonomous_config_enabled,
                                &cmd_autonomous_enabled,
                            );
                            if let Err(guidance) = toggled {
                                info!(
                                    "TUI ToggleAutonomous: autonomous disabled in config; \
                                     runtime intent unchanged"
                                );
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "Autonomous".to_string(),
                                        status: guidance.to_string(),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                            } else {
                                let now_enabled = toggled.expect("successful permission check");
                                if now_enabled {
                                    warn!(
                                        target: "operator.override",
                                        "Operator re-enabled autonomous TX (a key)"
                                    );
                                } else {
                                    warn!(
                                        target: "operator.override",
                                        "Operator disabled autonomous TX (a key)"
                                    );
                                }
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "Autonomous".to_string(),
                                        status: if now_enabled {
                                            "Autonomous TX re-enabled (runtime gate open)"
                                                .to_string()
                                        } else {
                                            "Autonomous TX disabled (runtime gate closed)"
                                                .to_string()
                                        },

                                        level: pancetta_core::DiagnosticLevel::Info,
                                    },
                                );
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::TogglePtt => {
                            // PAN-635: the direction comes from the keyed level,
                            // read under `ptt_sync_gate` (see `manual_ptt_toggle`),
                            // never from a remembered flag: keyed sends PTT-off
                            // (and aborts a worker frame, as `h` does), not keyed
                            // sends a gated PTT-on.
                            //
                            // TX-policy safety gate: a PTT key-down is a
                            // transmission. Refuse it when the global policy is
                            // Disabled (RX-only) — keying the rig there would put
                            // a carrier on the air after the operator hit Shift+Q
                            // / cycled to Disabled. PTT-off is ALWAYS allowed: it
                            // can only ever stop TX, never start it.
                            //
                            // PAN-19 round-12 review (Codex P1): route through
                            // `ptt_on_refusal`, which itself routes through the
                            // SAME shared gate the TX worker uses
                            // (`tx::tx_hard_mute_reason`) -- see both functions'
                            // doc comments for why. This additionally checks
                            // `hamlib_command_loop_ready`, closing the coverage
                            // gap where a manual PTT toggle during a
                            // slow-but-non-fatal Hamlib startup could queue a
                            // key-down the loop only consumed once it became
                            // ready, unexpectedly keying the radio well after the
                            // operator's actual keypress.
                            //
                            // PAN-118: frequency-aware sibling of the gate above —
                            // a manual PTT key-down is a raw carrier on the
                            // effective TX dial, so refuse it while that dial sits
                            // outside the configured amateur band plan. Same
                            // status channel as every other PTT refusal.
                            //
                            // PAN-287: the level read, both gates and the enqueue
                            // run under `ptt_sync_gate`, so a parked spot-call QSY
                            // cannot retune between its keyed recheck and its
                            // `SetFrequency`.
                            let press = manual_ptt_toggle(
                                &cmd_message_bus,
                                &cmd_ptt_sync_gate,
                                &cmd_ptt_active,
                                &cmd_abort_current_tx,
                                || {
                                    ptt_on_refusal(
                                        &cmd_tx_policy,
                                        &cmd_tx_restart_inhibit,
                                        &cmd_hamlib_command_loop_ready,
                                        &cmd_hamlib_pending_frequency,
                                        &cmd_hamlib_pending_split,
                                        &cmd_hamlib_command_in_flight,
                                        &cmd_rig_conn_state,
                                        &cmd_audio_output_alive,
                                        &cmd_message_bus.receive_gain,
                                        &cmd_message_bus.data_mode,
                                        &cmd_message_bus.rig_control_off,
                                    )
                                    .or_else(|| {
                                        ptt_band_plan_refusal(
                                            &cmd_operating_freq_hz,
                                            &cmd_split_tx_hz,
                                            &cmd_band_plan,
                                        )
                                    })
                                },
                            )
                            .await;
                            info!("TUI TogglePtt: {press:?}");
                            let (edge, status) = manual_ptt_feedback(&press);
                            if let Some(active) = edge {
                                // The badge follows the press at once, through the
                                // relay's `TxIndicator` like a worker edge; the
                                // health tick heals it if this send is lost.
                                let _ = cmd_message_bus
                                    .send_message(ComponentMessage::new(
                                        ComponentId::Tui,
                                        ComponentId::Tui,
                                        MessageType::TxStatus { active },
                                        Instant::now(),
                                    ))
                                    .await;
                            }
                            if let Some(status) = status {
                                warn!(target: "tx.policy", "Manual PTT: {status}");
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "TX".to_string(),
                                        status,
                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::SelectDevice {
                            input_device,
                            output_device,
                        } => {
                            info!(
                                "TUI SelectDevice: in={:?} out={:?}",
                                input_device, output_device
                            );
                            // Persist the operator's choice to the in-memory
                            // config and to `cmd_config_path` so it survives
                            // a restart, AND apply it live by asking the
                            // audio thread to reopen the cpal stream(s) on the new
                            // device(s) — no restart required.
                            {
                                let mut cfg = cmd_config.write().await;
                                if let Some(ref out) = output_device {
                                    cfg.audio.output_device = out.clone();
                                }
                                if let Some(ref inp) = input_device {
                                    cfg.audio.input_device = inp.clone();
                                }
                            }
                            // PAN-62: the actually-loaded config path
                            // (`--config <path>`, or the default), not a
                            // hardcoded `~/.pancetta/pancetta.toml`.
                            let config_path = cmd_config_path.clone();
                            // PAN-61 review round 7 (P1): submit to the
                            // serialized write worker and do NOT await the
                            // result inline -- the persist outcome is
                            // reported from a short spawned task instead
                            // (mirrors SelectRig's existing reconnect-wait
                            // pattern below), so this arm never blocks the
                            // relay loop on disk I/O, no matter how long
                            // this write or anything queued ahead of it
                            // takes. The live-switch dance a few lines down
                            // is unconditional either way (not gated on
                            // persist outcome), exactly as before.
                            // PAN-62 review round 1 (Codex P2), format
                            // precomputed at startup per round 2 (Codex
                            // P1): the targeted setters below parse the
                            // existing file exclusively as TOML --
                            // persisting against a JSON `--config` file
                            // would fail every time with a raw parser
                            // error. Reject up front with a clear
                            // operator-facing message instead.
                            if !cmd_config_write_is_toml {
                                warn!(
                                    "Config file {} is not TOML; audio device selection not persisted",
                                    config_path.display()
                                );
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "audio".to_string(),
                                        status: "Device choice applied live, but not persisted \
                                                 (config file isn't TOML)"
                                            .to_string(),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                            } else {
                                let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
                                let write_path = config_path.clone();
                                let write_input = input_device.clone();
                                let write_output = output_device.clone();
                                let submitted = cmd_config_write_tx.send(ConfigFileWriteRequest {
                                    work: Box::new(move || {
                                        let target = resolve_config_write_target(&write_path)?;
                                        pancetta_config::Config::default()
                                            .set_audio_devices_in_file(
                                                &target,
                                                write_input.as_deref(),
                                                write_output.as_deref(),
                                            )
                                    }),
                                    respond: resp_tx,
                                });
                                if submitted.is_ok() {
                                    let report_tui_msg_tx = cmd_tui_msg_tx.clone();
                                    let report_path = config_path.clone();
                                    tokio::spawn(async move {
                                        match resp_rx.await {
                                            Ok(Ok(())) => {
                                                info!(
                                                    "Persisted audio device selection to {}",
                                                    report_path.display()
                                                );
                                            }
                                            Ok(Err(e)) => {
                                                warn!(
                                                    "Failed to persist audio device selection: {}",
                                                    e
                                                );
                                                let _ = report_tui_msg_tx.send(
                                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                                        component: "audio".to_string(),
                                                        status: format!(
                                                            "Failed to save device choice: {}",
                                                            e
                                                        ),
                                    level: pancetta_core::DiagnosticLevel::Warn,
                                },
                                                );
                                            }
                                            Err(_) => {
                                                warn!(
                                                    "Config write worker dropped the response for audio device persist"
                                                );
                                            }
                                        }
                                    });
                                } else {
                                    warn!(
                                        "Config write worker channel closed; audio device selection not persisted"
                                    );
                                }
                            }

                            // Apply LIVE: ask the audio thread to reopen the
                            // cpal stream(s) on the new device(s) without a
                            // restart, and relay the outcome to the operator.
                            // Prefer the output name in the status text (the
                            // common picker action); fall back to input.
                            let picked = output_device
                                .clone()
                                .or_else(|| input_device.clone())
                                .unwrap_or_else(|| "(unchanged)".to_string());
                            match cmd_audio_reopen_tx {
                                Some(ref reopen_tx) => {
                                    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
                                    let req = crate::coordinator::audio::AudioReopenRequest {
                                        input: input_device.clone(),
                                        output: output_device.clone(),
                                        // Explicit operator pick → force a rebuild even
                                        // if the name is unchanged, so re-selecting the
                                        // rig device reclaims it from a hijacker.
                                        force: true,
                                        respond: resp_tx,
                                    };
                                    let mut status_level = pancetta_core::DiagnosticLevel::Warn;
                                    let status = if reopen_tx.send(req).is_err() {
                                        warn!(
                                            "Audio reopen channel closed; device not switched live"
                                        );
                                        format!(
                                            "Device {} saved — live switch unavailable (audio thread gone); restart to apply",
                                            picked
                                        )
                                    } else {
                                        // Bound the wait so a wedged audio thread
                                        // can't hang the TUI command loop.
                                        match tokio::time::timeout(Duration::from_secs(5), resp_rx)
                                            .await
                                        {
                                            Ok(Ok(Ok(()))) => {
                                                status_level = pancetta_core::DiagnosticLevel::Info;
                                                info!(
                                                    "Live audio device switch succeeded: {}",
                                                    picked
                                                );
                                                format!("Device → {} (live)", picked)
                                            }
                                            Ok(Ok(Err(err))) => {
                                                warn!("Live audio device switch failed: {}", err);
                                                format!(
                                                    "Failed to switch to {} ({}) — kept previous device",
                                                    picked, err
                                                )
                                            }
                                            Ok(Err(_)) => {
                                                warn!("Audio thread dropped reopen response");
                                                format!(
                                                    "Device {} saved — no response from audio thread; restart to apply",
                                                    picked
                                                )
                                            }
                                            Err(_) => {
                                                warn!("Live audio device switch timed out");
                                                format!(
                                                    "Device {} saved — live switch timed out; restart to apply",
                                                    picked
                                                )
                                            }
                                        }
                                    };
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "audio".to_string(),
                                            status,

                                            level: status_level,
                                        },
                                    );
                                }
                                None => {
                                    // Stub / --no-audio: no live stream to reopen.
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "audio".to_string(),
                                            status: format!(
                                                "Device {} saved — restart to apply (no live audio in this mode)",
                                                picked
                                            ),
                                    level: pancetta_core::DiagnosticLevel::Info,
                                },
                                    );
                                }
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::SelectRig {
                            model,
                            port,
                            baud_rate,
                            ptt_method,
                        } => {
                            info!(
                                "TUI SelectRig: model={} port={} baud={} ptt={:?}",
                                model, port, baud_rate, ptt_method
                            );
                            // I-1a fix (PAN-59 final review): validate the
                            // model BEFORE persisting/reconnecting anything.
                            // Without this, an unrecognized model was
                            // written straight into the live config and
                            // ~/.pancetta/pancetta.toml, then
                            // `start_hamlib_component` would fall through
                            // to build a `RigctldClient` pointing at a port
                            // nothing is listening on -- reporting success
                            // for a config that can never work, and the bad
                            // value would survive a restart too.
                            if !crate::coordinator::hamlib::model_recognized(&model) {
                                warn!(
                                    "TUI SelectRig: unknown rig model '{}' -- not applied",
                                    model
                                );
                                // Config is unchanged, so no lock is needed
                                // to order this against a refresh's read.
                                cmd_rig_select_seq.fetch_add(1, Ordering::AcqRel);
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "rig".to_string(),
                                        status: format!(
                                            "Unknown rig model '{model}' — not applied"
                                        ),

                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                            } else if let Some(reason) = {
                                let cfg = cmd_config.read().await;
                                select_rig_ptt_refusal(&cfg.rig, &port, &ptt_method)
                            } {
                                // PAN-357: refuse PTT settings validation
                                // would reject (e.g. `serial_rts` with no
                                // `rig.ptt.device`) before writing anything.
                                warn!("TUI SelectRig: {reason} -- not applied");
                                cmd_rig_select_seq.fetch_add(1, Ordering::AcqRel);
                                let _ = cmd_tui_msg_tx.send(
                                    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                        component: "rig".to_string(),
                                        status: format!("Rig not applied: {reason}"),
                                        level: pancetta_core::DiagnosticLevel::Warn,
                                    },
                                );
                            } else {
                                // Persist the operator's choice to the in-memory
                                // config and to `cmd_config_path` so it survives
                                // a restart, AND apply it live by asking
                                // run_main_loop (via hamlib_reconnect_tx) to tear
                                // down and reconnect Hamlib on the new config --
                                // same live-switch pattern as SelectDevice above.
                                {
                                    let mut cfg = cmd_config.write().await;
                                    cfg.rig.model = model.clone();
                                    cfg.rig.interface.port = port.clone();
                                    cfg.rig.interface.baud_rate = baud_rate;
                                    cfg.rig.ptt.method = ptt_method.clone();
                                    // Under the write lock: a refresh reads
                                    // the count and the rig under its read
                                    // lock, so it sees both or neither.
                                    cmd_rig_select_seq.fetch_add(1, Ordering::AcqRel);
                                }
                                // PAN-62: the actually-loaded config path
                                // (`--config <path>`, or the default), not
                                // a hardcoded `~/.pancetta/pancetta.toml`.
                                let config_path = cmd_config_path.clone();
                                // PAN-61 review round 7 (P1): submit to the
                                // serialized write worker and do NOT await
                                // the result inline -- see SelectDevice's
                                // identical comment above. The Hamlib
                                // reconnect request below is unconditional
                                // either way (not gated on persist
                                // outcome), exactly as before.
                                // PAN-62 review round 1 (Codex P2), format
                                // precomputed at startup per round 2
                                // (Codex P1): see SelectDevice's identical
                                // guard above.
                                if !cmd_config_write_is_toml {
                                    warn!(
                                        "Config file {} is not TOML; rig config selection not persisted",
                                        config_path.display()
                                    );
                                    let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "rig".to_string(),
                                            status: "Rig applied live, but not persisted (config \
                                                     file isn't TOML)"
                                                .to_string(),

                                            level: pancetta_core::DiagnosticLevel::Warn,
                                        },
                                    );
                                } else {
                                    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
                                    let write_path = config_path.clone();
                                    let write_model = model.clone();
                                    let write_port = port.clone();
                                    let write_ptt = ptt_method.clone();
                                    let submitted =
                                        cmd_config_write_tx.send(ConfigFileWriteRequest {
                                            work: Box::new(move || {
                                                let target =
                                                    resolve_config_write_target(&write_path)?;
                                                pancetta_config::Config::default().set_rig_in_file(
                                                    &target,
                                                    &write_model,
                                                    &write_port,
                                                    baud_rate,
                                                    write_ptt,
                                                )
                                            }),
                                            respond: resp_tx,
                                        });
                                    if submitted.is_ok() {
                                        let report_path = config_path.clone();
                                        tokio::spawn(async move {
                                            match resp_rx.await {
                                                Ok(Ok(())) => {
                                                    info!(
                                                        "Persisted rig config selection to {}",
                                                        report_path.display()
                                                    );
                                                }
                                                Ok(Err(e)) => {
                                                    warn!(
                                                        "Failed to persist rig config selection: {}",
                                                        e
                                                    );
                                                }
                                                Err(_) => {
                                                    warn!(
                                                        "Config write worker dropped the response for rig config persist"
                                                    );
                                                }
                                            }
                                        });
                                    } else {
                                        warn!(
                                            "Config write worker channel closed; rig config selection not persisted"
                                        );
                                    }
                                }

                                // I4 fix (PAN-59 review): this relay task's loop
                                // also services OperatorEmergencyStop/StopTx/
                                // TogglePtt/AbortQso -- an unbounded
                                // `.send().await` on the capacity-1
                                // `hamlib_reconnect_tx` channel (blocking until
                                // run_main_loop drains it) and then awaiting the
                                // full reconnect response INLINE would
                                // head-of-line-block every one of those safety
                                // commands behind an in-flight rig switch. Use
                                // `try_send` (bounded: fails immediately, never
                                // blocks) so a reconnect already in flight is
                                // reported instantly instead of stalling this
                                // loop, and hand the response wait off to a
                                // short-lived spawned task so the loop itself
                                // returns to `try_recv` immediately after handing
                                // off the request.
                                let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
                                match cmd_hamlib_reconnect_tx.try_send(
                                    crate::coordinator::hamlib::HamlibReconnectRequest {
                                        respond: resp_tx,
                                    },
                                ) {
                                    Ok(()) => {
                                        let report_model = model.clone();
                                        let report_tui_msg_tx = cmd_tui_msg_tx.clone();
                                        tokio::spawn(async move {
                                            // Bound the wait comfortably beyond
                                            // `teardown_hamlib`'s documented
                                            // worst case (~10s of PTT-off
                                            // retries) plus margin, so a slow-
                                            // but-genuinely-in-progress reconnect
                                            // isn't misreported as timed out.
                                            let mut status_level =
                                                pancetta_core::DiagnosticLevel::Warn;
                                            let status = match tokio::time::timeout(
                                                Duration::from_secs(20),
                                                resp_rx,
                                            )
                                            .await
                                            {
                                                Ok(Ok(Ok(()))) => {
                                                    status_level =
                                                        pancetta_core::DiagnosticLevel::Info;
                                                    info!(
                                                        "Live rig reconnect succeeded: {}",
                                                        report_model
                                                    );
                                                    format!("Rig → {} (live)", report_model)
                                                }
                                                Ok(Ok(Err(err))) => {
                                                    warn!("Live rig reconnect failed: {}", err);
                                                    format!(
                                                    "Rig config saved ({}) but reconnect failed: {} — kept previous connection",
                                                    report_model, err
                                                )
                                                }
                                                Ok(Err(_)) => {
                                                    warn!(
                                                    "run_main_loop dropped the reconnect response"
                                                );
                                                    format!(
                                                    "Rig config saved ({}) — no response from main loop; restart to apply",
                                                    report_model
                                                )
                                                }
                                                Err(_) => {
                                                    warn!("Timed out waiting for rig reconnect");
                                                    format!(
                                                    "Rig config saved ({}) — reconnect timed out; check rig connection",
                                                    report_model
                                                )
                                                }
                                            };
                                            let _ = report_tui_msg_tx.send(
                                            pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                                component: "rig".to_string(),
                                                status,
                                    level: status_level,
                                },
                                        );
                                        });
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                                        warn!(
                                        "Rig switch already in progress; ignoring new SelectRig request"
                                    );
                                        let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "rig".to_string(),
                                            status: format!(
                                                "Rig config saved ({}) — a rig switch is already in progress; try again shortly",
                                                model
                                            ),
                                    level: pancetta_core::DiagnosticLevel::Warn,
                                },
                                    );
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                                        warn!(
                                        "Hamlib reconnect channel closed; rig config saved but not applied live"
                                    );
                                        let _ = cmd_tui_msg_tx.send(
                                        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                            component: "rig".to_string(),
                                            status: format!(
                                                "Rig config saved ({}) — live switch unavailable; restart to apply",
                                                model
                                            ),
                                    level: pancetta_core::DiagnosticLevel::Warn,
                                },
                                    );
                                    }
                                }
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::SaveReceiveGainPreset => {
                            let frequency = cmd_operating_freq_hz.load(Ordering::Acquire);
                            if super::hamlib::RigConnState::from_u8(
                                cmd_rig_conn_state.load(Ordering::Acquire),
                            ) != super::hamlib::RigConnState::Connected
                            {
                                let _ = cmd_tui_msg_tx.send(gain_status(
                                    "Rig not connected — preset not saved".into(),
                                    pancetta_core::DiagnosticLevel::Warn,
                                ));
                                continue;
                            }
                            if pancetta_core::Band::from_frequency(frequency).is_none() {
                                let _ = cmd_tui_msg_tx.send(gain_status(
                                    "Could not read rig gain: unknown band — preset not saved"
                                        .into(),
                                    pancetta_core::DiagnosticLevel::Warn,
                                ));
                                continue;
                            }
                            if !cmd_config_write_is_toml {
                                let _ = cmd_tui_msg_tx.send(gain_status(
                                    "Gain presets aren't supported for a non-TOML config file"
                                        .into(),
                                    pancetta_core::DiagnosticLevel::Warn,
                                ));
                                continue;
                            }
                            static NEXT_GAIN_REQUEST_ID: std::sync::atomic::AtomicU64 =
                                std::sync::atomic::AtomicU64::new(1);
                            let request_id = NEXT_GAIN_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
                            let ready = if let Ok(mut pending) = pending_gain_save.lock() {
                                if pending.is_some_and(|(_, since, _)| {
                                    since.elapsed() < Duration::from_secs(10)
                                }) {
                                    false
                                } else {
                                    *pending = Some((frequency, Instant::now(), request_id));
                                    true
                                }
                            } else {
                                false
                            };
                            if !ready {
                                continue;
                            }
                            let request = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Hamlib,
                                MessageType::RigControl(
                                    crate::message_bus::RigControlMessage::GetReceiveGain {
                                        frequency,
                                        request_id,
                                    },
                                ),
                                Instant::now(),
                            );
                            if let Err(error) = cmd_message_bus.send_message(request).await {
                                take_pending_gain_save(&pending_gain_save, frequency, request_id);
                                let _ = cmd_tui_msg_tx.send(gain_status(
                                    format!(
                                        "Could not read rig gain: {} — preset not saved",
                                        error
                                    ),
                                    pancetta_core::DiagnosticLevel::Warn,
                                ));
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::SaveRigBookmark {
                            name,
                            model,
                            port,
                            baud_rate,
                            ptt_method,
                        } => {
                            info!(
                                "TUI SaveRigBookmark: name={} model={} port={} baud={} ptt={:?}",
                                name, model, port, baud_rate, ptt_method
                            );
                            // PAN-61 review round 7 (P1): hand off to the
                            // dedicated, serialized bookmark-mutation
                            // worker (see `spawn_bookmark_mutation_worker`'s
                            // doc comment) -- this `send` never awaits, so
                            // the relay loop returns to `try_recv`
                            // immediately no matter how long the worker's
                            // queue takes to drain.
                            let bookmark = pancetta_config::rig::RigBookmark {
                                name,
                                model,
                                port,
                                baud_rate,
                                ptt_method,
                            };
                            let _ = cmd_bookmark_mutation_tx.send(BookmarkMutation::Save(bookmark));
                        }
                        pancetta_tui::tui_runner::TuiCommand::DeleteRigBookmark { name } => {
                            info!("TUI DeleteRigBookmark: name={}", name);
                            let _ = cmd_bookmark_mutation_tx.send(BookmarkMutation::Delete(name));
                        }
                        pancetta_tui::tui_runner::TuiCommand::RequestRigConfig => {
                            // PAN-60: the `i` picker opened. Hand the blocking
                            // enumeration to `spawn_rig_config_refresh` and
                            // return to `try_recv` at once -- the same I4 rule
                            // as SelectRig above.
                            if spawn_rig_config_refresh(
                                cmd_config.clone(),
                                cmd_tui_msg_tx.clone(),
                                cmd_rig_refresh_in_flight.clone(),
                                cmd_rig_select_seq.clone(),
                                enumerate_serial_ports,
                            )
                            .is_none()
                            {
                                debug!(
                                    "RequestRigConfig: a refresh is already in flight; its reply answers this request"
                                );
                            }
                        }
                        pancetta_tui::tui_runner::TuiCommand::ToggleFoxMode => {
                            // Operator pressed `Shift+X`: toggle Fox mode.
                            // Read the authoritative atomic (not the TUI's
                            // optimistic local flag) and flip it via
                            // SetFoxMode so even a diverged TUI stays in sync.
                            // The SetFoxMode handler in the QSO component is the
                            // authority: it gates on TX policy (engage = initiation
                            // → refuse under RespondOnly/Disabled), starts/stops
                            // the repeating CQ, and raises/restores the
                            // caller-answer cap. We just forward the toggle.
                            let currently_on =
                                cmd_fox_mode.load(std::sync::atomic::Ordering::Acquire);
                            let on = !currently_on;
                            info!(
                                target: "operator.override",
                                "Operator toggled Fox mode: {} -> {}",
                                currently_on,
                                on
                            );
                            let msg = ComponentMessage::new(
                                ComponentId::Tui,
                                ComponentId::Qso,
                                MessageType::QsoMessage(
                                    crate::message_bus::QsoMessage::SetFoxMode { on },
                                ),
                                Instant::now(),
                            );
                            if let Err(e) = cmd_message_bus.send_message(msg).await {
                                warn!("Failed to forward ToggleFoxMode command: {}", e);
                            }
                        }
                        // PAN-389: the TUI already applied the new waterfall
                        // gain/palette; persist it with the RUNNING
                        // `[ui.waterfall]` value as the baseline (restart-
                        // required, so the snapshot is what the station
                        // runs). No echo: only the TUI renders it.
                        pancetta_tui::tui_runner::TuiCommand::SetWaterfallGain { .. }
                        | pancetta_tui::tui_runner::TuiCommand::SetWaterfallPalette { .. } => {
                            let config_waterfall = cmd_config.read().await.ui.waterfall;
                            if let Some(update) = waterfall_session_update(&cmd, &config_waterfall)
                            {
                                super::session_state::persist_session_choice(
                                    &cmd_session_record,
                                    &cmd_session_state_path,
                                    update,
                                );
                            }
                        }
                        // PAN-569: the operator opened the heard-by view. Wake
                        // the query task; its client refuses inside the
                        // five-minute floor. `notify_one` never blocks.
                        pancetta_tui::tui_runner::TuiCommand::RefreshHeardBy => {
                            cmd_heard_by_refresh.notify_one();
                        }
                        _ => {
                            debug!("Unhandled TUI command: {:?}", cmd);
                        }
                    },
                    Err(crossbeam_channel::TryRecvError::Empty) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                }
            }
            // PAN-61 review round 10 (Codex P1): `tui_wrapper` (below, near
            // the TUI's spawn_blocking site) stores `shutdown_signal = true`
            // the instant the TUI's own event loop returns -- independent
            // of whether this relay loop has dequeued everything the TUI
            // already sent into `tui_cmd_rx`. An operator who saves or
            // deletes a bookmark and then quits in the same keystroke burst
            // can have that command still queued when the `while
            // !cmd_shutdown` guard above observes shutdown=true and exits.
            // Drain any remaining bookmark commands here, once, before this
            // task returns: `cmd_bookmark_mutation_tx` is still owned by
            // this closure and its worker (registered right after this
            // task, below) hasn't been touched by shutdown yet, so a late
            // `send` here still reaches it before the sender is dropped.
            while let Ok(cmd) = tui_cmd_rx.try_recv() {
                match cmd {
                    pancetta_tui::tui_runner::TuiCommand::SaveRigBookmark {
                        name,
                        model,
                        port,
                        baud_rate,
                        ptt_method,
                    } => {
                        info!(
                            "TUI SaveRigBookmark (post-shutdown drain): name={} model={} port={} baud={} ptt={:?}",
                            name, model, port, baud_rate, ptt_method
                        );
                        let bookmark = pancetta_config::rig::RigBookmark {
                            name,
                            model,
                            port,
                            baud_rate,
                            ptt_method,
                        };
                        let _ = cmd_bookmark_mutation_tx.send(BookmarkMutation::Save(bookmark));
                    }
                    pancetta_tui::tui_runner::TuiCommand::DeleteRigBookmark { name } => {
                        info!("TUI DeleteRigBookmark (post-shutdown drain): name={}", name);
                        let _ = cmd_bookmark_mutation_tx.send(BookmarkMutation::Delete(name));
                    }
                    _ => {}
                }
            }
            Ok(())
        });
        self.named_task_handles.push((ComponentId::Tui, cmd_handle));
        // PAN-61 review round 9 (Codex P1): register the two workers'
        // handles AFTER cmd_handle (the relay loop above), not before.
        // `shutdown.rs` drains `named_task_handles` in insertion order
        // with a bounded 1s-per-task timeout, aborting whatever hasn't
        // finished. `cmd_handle` is the task holding
        // `cmd_config_write_tx`/`cmd_bookmark_mutation_tx` -- the two
        // workers' recv loops only exit once every sender is dropped. If
        // the workers were drained first (as they were through round 8),
        // a relay loop still parked in an in-flight await (e.g. the
        // audio-reopen wait) can't drop its senders in time, so the
        // workers hit their own timeout and get aborted with queued
        // saves/deletes still unprocessed. Registering the producer
        // first lets shutdown close it -- dropping the senders -- before
        // the consumers are awaited, so the workers see channel closure
        // and drain cleanly within their own timeout.
        // The mutation worker submits to the write worker, so drain it first.
        self.named_task_handles
            .push((ComponentId::Tui, gain_mutation_handle));
        self.named_task_handles
            .push((ComponentId::Tui, cmd_config_write_handle));
        self.named_task_handles
            .push((ComponentId::Tui, cmd_bookmark_mutation_handle));

        // Run the TUI on a blocking task (it takes over the terminal)
        let tui_config_lock = config.read().await;
        let tui_config = pancetta_tui::Config {
            replay: self.replay_mode(),
            station: pancetta_tui::config::StationConfig {
                call_sign: tui_config_lock.station.callsign.clone(),
                grid_square: tui_config_lock.station.grid_square.clone(),
                power: tui_config_lock.station.power_watts,
                antenna: "Vertical".to_string(),
                rig: tui_config_lock.rig.model.clone(),
                default_frequency: 14.074,
                mode: tui_config_lock.rig.mode.clone(),
                tx_self_parity: tui_config_lock.station.tx_self_parity,
            },
            // PAN-387 theme from `[ui]`; PAN-389: the first frame renders the
            // session-resolved waterfall palette and gain; the TUI reads no
            // session file.
            ui: tui_ui_config(
                &tui_config_lock.ui,
                &self
                    .session_record
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            ),
            audio: pancetta_tui::config::AudioConfig {
                device: Some(tui_config_lock.audio.input_device.clone()),
                sample_rate: tui_config_lock.audio.sample_rate,
                buffer_size: tui_config_lock.audio.buffer_size as usize,
                gain_level: tui_config_lock.audio.levels.input_gain_db,
            },
            decoder: pancetta_tui::config::DecoderConfig {
                enabled_modes: vec!["FT8".to_string()],
                minimum_snr: -20,
                decode_depth: 3,
                aggressive_decode: true,
                enable_averaging: false,
            },
            bands: pancetta_tui::Config::default().bands,
            band_plan: tui_config_lock.rig.frequency.band_plan.clone(),
        };
        drop(tui_config_lock);

        let dx_need_lookup = self.cached_lookup.clone();
        // PAN-575: read-only LoTW marker lookup for the full-screen runner.
        let lotw_lookup = self.lotw_lookup.clone();
        // PAN-589: read-only never-call marker lookup for the full-screen
        // runner, read from the one shared list at render time so a reload
        // or a `Shift+E` add shows at once. A poisoned lock answers every
        // call with a hit (fails closed). `--plain` gets none (I46).
        let never_call_lookup: pancetta_tui::app::NeverCallLookup = {
            let list = self.never_call.clone();
            std::sync::Arc::new(move |call: &str| {
                pancetta_core::never_call::shared_check(&list, call)
            })
        };

        // PAN-571 (I46): `--plain` swaps only the front end. It gets the same
        // message stream, command channel, shutdown flag and presence atomic,
        // so every presence, policy and TX gate applies unchanged.
        let plain_front_end = self.plain_front_end;

        // Start TUI runner in a blocking task so it can own the terminal
        let tui_handle = tokio::task::spawn_blocking(move || {
            let rt = tokio::runtime::Handle::current();
            rt.block_on(async {
                if plain_front_end {
                    pancetta_tui::plain::run_plain_with_message_bus_and_need(
                        tui_config,
                        tui_msg_rx,
                        tui_cmd_tx,
                        shutdown,
                        tui_last_input,
                        Some(dx_need_lookup),
                    )
                    .await
                } else {
                    // PAN-575: the full-screen runner also gets the
                    // read-only LoTW marker lookup; `None` while the
                    // feature is off or the table has not loaded.
                    pancetta_tui::tui_runner::run_tui_with_message_bus_need_and_lotw(
                        tui_config,
                        tui_msg_rx,
                        tui_cmd_tx,
                        shutdown,
                        tui_last_input,
                        Some(dx_need_lookup),
                        lotw_lookup,
                        Some(never_call_lookup),
                    )
                    .await
                }
            })
        });

        // Wrap the JoinHandle and ensure shutdown is triggered when TUI exits
        let tui_shutdown = self.shutdown_signal.clone();
        let tui_failure = self.tui_failure.clone();
        let tui_wrapper = tokio::spawn(async move {
            let result = match tui_handle.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(e),
                Err(e) => Err(anyhow::anyhow!("TUI task panicked: {}", e)),
            };
            record_tui_failure(&tui_failure, &result);
            // Always trigger shutdown when TUI exits (user quit, crash, etc.)
            tui_shutdown.store(true, Ordering::Release);
            result
        });
        self.named_task_handles
            .push((ComponentId::Tui, tui_wrapper));

        if plain_front_end {
            info!("Plain front end started");
        } else {
            info!("TUI component started");
        }
        Ok(())
    }
}

/// The TUI's `[ui]` config built from the loaded `pancetta.toml` `[ui]`
/// section (PAN-387): `theme` and `[ui.accessibility] high_contrast` pick
/// the palette; an unknown label falls back to dark (the load path already
/// warned about it). PAN-389: the waterfall palette and gain are the
/// effective (session-resolved) values. PAN-590: `[ui.dx_hunter]` seeds
/// whether DX Hunter lists network-only rows; it is display only, and no
/// coordinator component reads it.
pub(crate) fn tui_ui_config(
    ui: &pancetta_config::ui::UiConfig,
    record: &super::session_state::SessionRecord,
) -> pancetta_tui::config::UiConfig {
    pancetta_tui::config::UiConfig {
        theme: ui.theme_name(),
        show_coordinates: true,
        waterfall: super::session_state::effective_waterfall(record, &ui.waterfall),
        dx_hunter: ui.dx_hunter,
    }
}

/// Map the bus's `AutonomousStatusData` into the TUI's structured
/// `AutonomousStatus`, AND-ing the operator engine's internal `enabled`
/// with the runtime gate (`autonomous_enabled_runtime` — the flag
/// Shift+Q clears and the `a` key re-sets). The panel should show what
/// the station will actually do: when the operator override is active,
/// the qso-crate engine still reports `enabled: true` (it keeps its
/// state so re-enabling picks up cleanly) but no TX will be dispatched,
/// so the TUI must render it as disabled.
/// Map one bus `ActiveQsoSnapshotItem` into the TUI's `ActiveQsoBanner`
/// (decoupled struct so pancetta-tui doesn't link pancetta-qso).
/// Field-for-field copy — the QSO coordinator already derived everything
/// from the state machine; the relay just re-shapes.
/// Map a bus `PendingCallSnapshotItem` to the TUI's `PendingCallBanner`.
fn map_pending_call_item(
    p: &crate::message_bus::PendingCallSnapshotItem,
) -> pancetta_tui::app::PendingCallBanner {
    pancetta_tui::app::PendingCallBanner {
        callsign: p.callsign.clone(),
        dx_parity: p.dx_parity,
        waited_secs: p.waited_secs,
    }
}

fn map_qso_snapshot_item(
    q: &crate::message_bus::ActiveQsoSnapshotItem,
) -> pancetta_tui::app::ActiveQsoBanner {
    pancetta_tui::app::ActiveQsoBanner {
        their_callsign: q.their_callsign.clone(),
        state: q.state.clone(),
        started_at: q.started_at,
        frequency_hz: q.frequency_hz,
        tx_parity: q.tx_parity,
        last_tx_text: q.last_tx_text.clone(),
        last_tx_at: q.last_tx_at,
        last_rx_text: q.last_rx_text.clone(),
        last_rx_at: q.last_rx_at,
        snr_rx: q.snr_rx,
        report_sent: q.report_sent,
        report_received: q.report_received,
        exchange_count: q.exchange_count,
        qso_id: q.qso_id.clone(),
        initiated_by: q.initiated_by.clone(),
        ladder_labels: q.ladder_labels.clone(),
        ladder_ours: q.ladder_ours.clone(),
        ladder_index: q.ladder_index,
        now_line: q.now_line.clone(),
        next_line: q.next_line.clone(),
        call_count: q.call_count,
        max_calls: q.max_calls,
        watchdog_deadline: q.watchdog_deadline,
        dx_last_activity: q.dx_last_activity.clone(),
        hound: q.hound,
        pending_freq_drift_hz: q.pending_freq_drift_hz,
        pending_freq_drift_since: q.pending_freq_drift_since,
    }
}

/// Converts the bus's `RecentQsoOutcome` (docs/observability-diagnostics-
/// plan.md Layer 2) into the TUI-local mirror type
/// (`pancetta_tui::app::RecentQsoOutcome`) — `pancetta-tui` must not
/// depend on the `pancetta` binary crate, so this relay is the only place
/// the conversion happens (same reasoning as `map_qso_snapshot_item`
/// above). `QsoFailureReason` is reused unconverted since `pancetta-tui`
/// already depends on `pancetta-qso` directly.
fn map_recent_qso_outcome(
    outcome: &crate::message_bus::RecentQsoOutcome,
) -> pancetta_tui::app::RecentQsoOutcome {
    pancetta_tui::app::RecentQsoOutcome {
        callsign: outcome.callsign.clone(),
        qso_uuid: outcome.qso_uuid.clone(),
        outcome: match &outcome.outcome {
            crate::message_bus::QsoOutcome::Completed => pancetta_tui::app::QsoOutcome::Completed,
            crate::message_bus::QsoOutcome::Failed(reason) => {
                pancetta_tui::app::QsoOutcome::Failed(reason.clone())
            }
        },
        last_state: outcome.last_state.clone(),
        freq_hz: outcome.freq_hz,
        ts: outcome.ts,
        brief_timeline: outcome.brief_timeline.clone(),
    }
}

/// PAN-72: resolves and applies one `TuiCommand::NudgeTxOffset` dispatch.
/// Prefers forcing a `Switch` for whatever QSO is in `active` (feeding the
/// SAME `pending_qso_offset_requests` mailbox Task 8/9 built — this is NOT
/// a new commit path, and this relay task never holds a `QsoManager` handle
/// of its own; the Autonomous task's already-restart-safe `qso_manager_watch`
/// is what eventually calls `apply_tx_offset_switch`, same as a stall-
/// detected switch). Falls back to setting `pending_cq_offset_nudge` — a
/// one-shot flag the Autonomous task forwards into
/// `AutonomousOperator::request_manual_switch` — when no QSO is active.
///
/// Extracted to a plain, synchronously-testable function (mirroring
/// `tx_qso_is_live`/`should_repark`'s extraction out of the giant spawned
/// relay/tick-loop task) rather than only being exercised end-to-end through
/// a live `start_tui_pipeline` task — no such harness exists in this test
/// module for any existing `TuiCommand` arm (`SetTxOffset`/`ToggleAutonomous`
/// included), so this keeps the new match arm's actual decision logic
/// directly unit-testable.
///
/// `active_tx_qsos` keys are built via `active_tx_qso_key(&qso_id.to_string())`
/// (`coordinator/mod.rs`) -- `qso_id.to_string()` on a `QsoId` (`= Uuid`)
/// followed by `.trim().to_uppercase()`. `Uuid`'s `FromStr`/`parse_str` are
/// case-insensitive, so `key.parse::<pancetta_qso::QsoId>()` round-trips
/// this correctly with no separate inverse helper needed -- confirmed by
/// reading `active_tx_qso_key`'s real definition and its one call site
/// (`coordinator/qso.rs`), not assumed.
///
/// Auto-gating (PAN-72 final review, finding 2): the active-QSO branch is
/// gated on `TxFreqMode::allows_auto_change()`, exactly like the CQ-hunting
/// branch it falls back to (`AutonomousOperator`'s `should_switch =
/// self.tx_freq_auto() && (streak_hit || manual_switch_requested)`). Without
/// the gate, a Hold-mode nudge queues a `Switch` whose eventual
/// `allocate_smart_frequency` call takes the Hold early-return — which
/// ignores `avoid_hz` entirely and yields the *parked* offset
/// (`tx_offset_hold_hz`, else `config.tx_offset_hz`). That either does
/// nothing visible or drags an intentionally-held QSO onto the park offset,
/// while the status line claims a real nudge happened; both violate Hold's
/// stickiness invariant.
///
/// In Hold with an active QSO the CQ fallback is deliberately NOT armed
/// either: there *is* an active QSO, so the CQ-hunting path is simply the
/// wrong target, and arming it would be a second silent false-success.
///
/// Hold gating covers the CQ fallback too (Codex round 1 on PR #350, finding
/// 4): the mode check is hoisted ABOVE the active-QSO branch so a Hold-mode
/// `u` with no active QSO also reports [`NudgeOutcome::HeldNoOp`] instead of
/// claiming a CQ nudge. `decide_at` computes `should_switch =
/// self.tx_freq_auto() && (...)`, so a flag armed in Hold is consumed and
/// discarded with nothing to show for it — a guaranteed silent no-op that the
/// status line used to report as a successful nudge.
///
/// The *second* half of that finding — "in Auto but not currently CQ-hunting,
/// `decide_at` also consumes and discards the request" — is NOT gated here,
/// deliberately. Nothing in the coordinator or this relay task has any view of
/// `AutonomousOperator::state`: it is a private field of an operator owned
/// exclusively by the autonomous task, and unlike `active_tx_qsos` /
/// `active_tx_offsets` / `tx_freq_mode` there is no shared snapshot or atomic
/// carrying it. Adding one would be new cross-task state-visibility plumbing
/// for a check that still could not be authoritative: `decide_at` only enters
/// its CQ branch after re-evaluating `idle_cycles >=
/// cq_after_idle_cycles` for THAT cycle, so any state this relay could read at
/// keypress time is a prediction, not a guarantee. Worse, `decide_at`
/// unconditionally `mem::take`s `manual_switch_requested` at the very top of
/// every call, so the flag survives exactly one `decide_at` invocation and
/// only actually fires if THAT SPECIFIC call reaches the CQ-hunting branch —
/// if it lands on `NotOurSlot`/`Listen`/paused/anything else instead, the
/// request is silently discarded, not deferred to a later cycle. Instead the
/// returned outcome — and the operator-facing status line — is worded as an
/// *armed request that takes effect only if the very next autonomous cycle
/// happens to be CQ-hunting*, which is exactly what it is. (Finding 9's fix
/// additionally stops such a request being lost when that cycle arrives with
/// thin decode history.)
///
/// Terminal-QSO filtering (Codex round 2 on PR #350, finding 4): `active` is
/// the coordinator's `active_tx_qsos` snapshot, which deliberately RETAINS a
/// completed QSO for 45 seconds so its trailing 73 can still transmit. Picking
/// out of it blind means the `u` key can name a QSO that is already terminal —
/// either the only entry, or one chosen ahead of a genuinely live concurrent
/// QSO — and the operator is told "Nudging active QSO" while the drain's
/// `apply_tx_offset_switch` later refuses it with `QsoNotActive` and nothing
/// moves. `live_qso_ids` is the authoritative set (from
/// `QsoManager::get_active_qsos`, i.e. `QsoState::is_active`) that the caller
/// reads at keypress time; only keys present in it are eligible, so a
/// grace-window-only snapshot correctly falls through to the CQ fallback.
///
/// `None` means the caller could not consult a `QsoManager` at all (the Qso
/// component is not up), which is exactly the situation where nothing could
/// commit anyway — it preserves the pre-filter behavior rather than inventing
/// a different one for a state the operator cannot act in.
///
/// This is deliberately a SELECTION-time filter, complementing (not replacing)
/// the drain's commit-time refusal: the commit-time check is what keeps the
/// engine correct, this one is what keeps the status line honest.
///
/// PAN-72 round-8 redesign (fix 3, Codex round 8 finding 3), SUPERSEDED by
/// round 10's Fix A below: an autonomous self-CQ (`CallInitiation::Auto`,
/// `QsoState::CallingCq`) is live and present in `active`/`live_qso_ids`, so
/// without `auto_calling_cq_ids` it would be picked as an ordinary
/// active-QSO target and routed through `pending_qso_offset_requests` (the
/// `operator_forced` `Switch` path). But `QsoManager::rearm_manual_calls_at`
/// only retransmits `CallingCq` for `CallInitiation::Manual` — Auto stays
/// deliberately dormant there (a separate, intentional design decision this
/// fix does NOT touch) — so that request used to silently update metadata
/// with no frame ever re-sent, while `AutonomousOperator::current_cq_offset_
/// hz` stayed on the old offset and got reused by the next autonomous CQ
/// attempt: the `u` key did nothing visible for this state, while the status
/// line and drain both reported success.
///
/// Round 8's fix routed AROUND that gate by falling through to
/// `pending_cq_offset_nudge` instead — the same one-shot flag the "no active
/// QSO" fallback below sets. Round 10's Fix A (Codex round 10, thread on
/// `autonomous.rs:1829`) found that mechanism structurally could never fire
/// for the exact case it existed for: `AutonomousOperator::decide_at` only
/// consumes `manual_switch_requested` from its CQ-hunting branch, gated on
/// `active_qso_count == 0` — and the `CallingCq` being nudged IS that one
/// active QSO, so the count is never 0 while it's open. The flag was
/// silently discarded by `decide_at`'s unconditional `mem::take` every time.
///
/// Fix A routes an auto-CQ target through `pending_qso_offset_requests`
/// instead — the SAME path an ordinary target uses — relying on
/// `QsoManager::apply_tx_offset_switch` (round 10) to supply the missing
/// piece: when it commits an `OperatorForced` switch for a `CallingCq` QSO,
/// it now ALSO emits a one-shot CQ retransmission at the new offset,
/// independent of (and without touching) `rearm_manual_calls_at`'s own
/// Manual-only periodic cadence. This is a narrow, project-owner-approved
/// exception for a deliberate, one-shot, operator-supervised action — NOT a
/// loosening of the protected `is_manual` gate, which stays exactly as it
/// was for unsupervised, cadence-driven keep-calling.
///
/// PAN-72 round-9 fix (Codex round 9, finding 2): does `progress`'s CURRENT
/// state belong to the exact set `QsoManager::rearm_manual_calls_at`
/// actually retransmits a frame for? Mirrors that function's `match
/// &progress.state` block (`pancetta-qso/src/qso_manager.rs`) — including
/// its Manual/Auto conditioning for `CallingCq`/`WaitingForReport` — rather
/// than re-deriving the list independently, so the two can never drift
/// apart silently.
///
/// `RespondingToCq` and `SendingReport` are eligible for EITHER initiation
/// (`rearm_manual_calls_at` re-sends an autonomous pounce's call/report
/// too, per SM-F6); `CallingCq` and `WaitingForReport` are Manual-only in
/// THIS predicate — `rearm_manual_calls_at`'s own periodic cadence still
/// never re-sends an Auto `CallingCq`/`WaitingForReport`, unchanged. An Auto
/// `CallingCq` is still selectable as a nudge target, just through the
/// separate `auto_calling_cq_ids` set (Fix A, above), not through this
/// predicate. Every other state (`WaitingForConfirmation`,
/// `SendingConfirmation`, a contest-exchange state, `Idle`, terminal states,
/// etc.) falls to `rearm_manual_calls_at`'s own `_ => continue` and is
/// therefore NOT eligible here either.
///
/// PAN-131: this predicate together with `auto_calling_cq_ids` must equal
/// `pancetta_qso::operator_nudge_retransmits`, the same check
/// `apply_tx_offset_switch` re-runs at commit time (its guard 2a).
fn qso_state_is_rearm_eligible(progress: &pancetta_qso::QsoProgress) -> bool {
    let is_manual = progress.metadata.initiated_by == pancetta_qso::states::CallInitiation::Manual;
    match &progress.state {
        pancetta_qso::states::QsoState::CallingCq { .. } => is_manual,
        pancetta_qso::states::QsoState::WaitingForReport { .. } => is_manual,
        pancetta_qso::states::QsoState::RespondingToCq { .. } => true,
        pancetta_qso::states::QsoState::SendingReport { .. } => true,
        _ => false,
    }
}

/// Returns [`NudgeOutcome`] for the caller's status echo/logging.
#[allow(clippy::too_many_arguments)]
fn resolve_nudge_tx_offset(
    tx_freq_mode: &std::sync::atomic::AtomicU8,
    active: &std::collections::HashSet<String>,
    live_qso_ids: Option<&std::collections::HashSet<pancetta_qso::QsoId>>,
    auto_calling_cq_ids: Option<&std::collections::HashSet<pancetta_qso::QsoId>>,
    rearm_eligible_ids: Option<&std::collections::HashSet<pancetta_qso::QsoId>>,
    active_tx_offsets: &std::sync::RwLock<std::collections::HashMap<String, f64>>,
    pending_qso_offset_requests: &std::sync::Mutex<
        Vec<pancetta_qso::qso_manager::OffsetActionRequest>,
    >,
    pending_cq_offset_nudge: &std::sync::atomic::AtomicBool,
) -> NudgeOutcome {
    if !pancetta_core::TxFreqMode::from_u8(tx_freq_mode.load(Ordering::Acquire))
        .allows_auto_change()
    {
        return NudgeOutcome::HeldNoOp;
    }
    // PAN-72 Fix D (Codex round 10, thread on `tui_relay.rs:3134`): fold
    // eligibility (round-9's rearm-eligible check, and round-8's auto-CQ
    // check) into the SAME predicate the search uses for liveness, so it
    // naturally continues past an ineligible live QSO to one that
    // qualifies. The OLD code did `.find()` on liveness ALONE, then checked
    // eligibility only on whatever arbitrary (`HashSet` iteration order)
    // first live match came back — with two concurrent QSOs, one
    // live-but-ineligible and one live-and-eligible, that could return
    // `NoEligibleTarget` even though a perfectly good target existed,
    // purely based on which key the set happened to visit first.
    let target = active.iter().find(|key| {
        key.parse::<pancetta_qso::QsoId>().is_ok_and(|id| {
            live_qso_ids.is_none_or(|live| live.contains(&id))
                && (rearm_eligible_ids.is_none_or(|ids| ids.contains(&id))
                    || auto_calling_cq_ids.is_some_and(|ids| ids.contains(&id)))
        })
    });
    if let Some(key) = target {
        if let Ok(qso_id) = key.parse::<pancetta_qso::QsoId>() {
            // PAN-72 Fix A (Codex round 10, thread on `autonomous.rs:1829`):
            // an autonomous self-CQ (`auto_calling_cq_ids`) is routed through
            // this SAME `pending_qso_offset_requests` path now too, exactly
            // like any other rearm-eligible target — see this function's doc
            // comment for why round 8's CQ-nudge-fallback routing could never
            // actually fire for the case it existed for, and how
            // `QsoManager::apply_tx_offset_switch` now supplies the missing
            // one-shot retransmission `rearm_manual_calls_at`'s Manual-only
            // cadence deliberately never does for an Auto `CallingCq`. The
            // combined predicate above already guarantees this branch is
            // reached only when `rearm_eligible_ids` or `auto_calling_cq_ids`
            // says so (or `rearm_eligible_ids` is `None`, preserving the
            // pre-round-9 behavior) — no separate eligibility re-check
            // needed here.
            let current = active_tx_offsets
                .read()
                .ok()
                .and_then(|m| m.get(key).copied())
                .unwrap_or(1500.0);
            if let Ok(mut pending) = pending_qso_offset_requests.lock() {
                // Operator-forced: no staleness token (PAN-72 finding 8).
                // The operator pressed `u` for the QSO as it stands right
                // now, so an ordinary advance does not supersede it — but
                // `apply_tx_offset_switch`'s guard 2a refuses it if the QSO
                // has left the nudge-eligible states by commit time (PAN-131).
                pending.push(
                    pancetta_qso::qso_manager::OffsetActionRequest::operator_forced(
                        qso_id,
                        pancetta_qso::qso_manager::OffsetAction::Switch { avoid_hz: current },
                    ),
                );
            }
            return NudgeOutcome::ActiveQso(qso_id);
        }
    }
    // PAN-72 round-9 fix (Codex round 9, finding 2), preserved by Fix D:
    // the combined predicate above conflates "no live QSO at all" with
    // "live QSOs exist but none are eligible" — both simply fail to match.
    // Check `live_qso_ids` alone, separately, to tell them apart: only the
    // former may fall through to the CQ-hunting fallback below.
    let any_live = active.iter().any(|key| {
        key.parse::<pancetta_qso::QsoId>()
            .is_ok_and(|id| live_qso_ids.is_none_or(|live| live.contains(&id)))
    });
    if any_live {
        // Deliberately NOT falling through to the CQ-nudge fallback: that
        // flag is for CQ-hunting, and arming it here would silently consume
        // `pending_cq_offset_nudge` against an unrelated future CQ-hunting
        // cycle while implying something was armed for THIS QSO.
        return NudgeOutcome::NoEligibleTarget;
    }
    pending_cq_offset_nudge.store(true, Ordering::Relaxed);
    NudgeOutcome::CqNudgeArmed
}

/// What one `TuiCommand::NudgeTxOffset` dispatch actually did — see
/// [`resolve_nudge_tx_offset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NudgeOutcome {
    /// Forced a `Switch` onto `pending_qso_offset_requests` for this QSO.
    /// The autonomous drain commits it on the next slot tick.
    ActiveQso(pancetta_qso::states::QsoId),
    /// No active QSO — ARMED the one-shot CQ-offset nudge flag. Deliberately
    /// not called "CqNudge": whether it produces a real offset move depends
    /// on the autonomous operator's very next `decide_at` call happening to
    /// reach its CQ-hunting branch — the flag is consumed unconditionally on
    /// that next call regardless of which branch it reaches, so it does NOT
    /// wait around for a later CQ cycle, which nothing here can see or
    /// promise (see `resolve_nudge_tx_offset`'s doc comment). The status line
    /// says "armed", not "nudged".
    CqNudgeArmed,
    /// TX-frequency mode is Hold: nothing queued, nothing armed, for an
    /// active QSO or the CQ fallback alike. A flag armed in Hold is consumed
    /// and discarded by `decide_at`'s `tx_freq_auto()` gate, so claiming a
    /// nudge would be a silent false success. The operator is told to press
    /// `f` for Auto.
    HeldNoOp,
    /// PAN-72 round-9 fix (Codex round 9, finding 2): there IS a live QSO,
    /// but its CURRENT state is not one `QsoManager::rearm_manual_calls_at`
    /// will ever retransmit a frame for (e.g. `WaitingForConfirmation`) —
    /// nothing queued, nothing armed. The old code queued a `Switch` anyway,
    /// silently updating offset metadata while reporting success with
    /// nothing ever transmitted at the new offset. Deliberately does NOT
    /// fall through to the CQ-nudge fallback either — that flag is for
    /// CQ-hunting, and arming it here would silently consume it against an
    /// unrelated future CQ-hunting cycle while implying something was armed
    /// for this QSO. The status line explains why, mirroring `HeldNoOp`.
    NoEligibleTarget,
}

/// A cluster spot's fields plus the relay's station lookups, for
/// [`cluster_spot_tui_message`].
struct ClusterSpotRelay {
    callsign: String,
    frequency: u64,
    mode: Option<pancetta_core::Mode>,
    band: Option<pancetta_core::Band>,
    spotter: String,
    worked_before: bool,
    needed: bool,
    atno: bool,
    band_needed: bool,
}

/// PAN-291: the TUI message for a TX meter bus message, or `None` for any
/// other rig-control message. Readings pass through unchanged.
fn queue_tx_drive_save(
    record: Arc<std::sync::Mutex<super::session_state::SessionRecord>>,
    path: Option<std::path::PathBuf>,
    drive: Arc<super::tx_drive::TxDrive>,
    echo: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
) {
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            super::session_state::persist_tx_drive_current(&record, &path, &drive)
        })
        .await;
        if let Ok(Err(error)) = result {
            tracing::warn!("Could not save TX drive: {error}");
            let notice = "TX drive changed for this session only. Could not save TX drive.";
            let _ = echo.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component: "TX drive".into(),
                status: notice.into(),
                level: pancetta_core::DiagnosticLevel::Warn,
            });
            let _ = echo.send(pancetta_tui::tui_runner::TuiMessage::DiagnosticEvent {
                ts: UtcTimestamp::now(),
                target: "tx.drive",
                level: pancetta_core::DiagnosticLevel::Warn,
                text: format!("{notice} {error}"),
                qso_id: None,
                callsign: None,
            });
        }
    });
}

fn tx_meter_tui_message(
    msg: &crate::message_bus::RigControlMessage,
) -> Option<pancetta_tui::tui_runner::TuiMessage> {
    match msg {
        crate::message_bus::RigControlMessage::TxMeterResponse(reading) => Some(
            pancetta_tui::tui_runner::TuiMessage::TxMeterUpdate(*reading),
        ),
        crate::message_bus::RigControlMessage::TxMeterCapability(capability) => Some(
            pancetta_tui::tui_runner::TuiMessage::TxMeterCapability(*capability),
        ),
        _ => None,
    }
}

/// PAN-439: the TUI drive readout for a worker's `TxDriveState` report. A
/// report whose band differs from the current split-aware TX band is dropped
/// (`None`, an unknown dial's station-wide fallback, matches only `None`);
/// otherwise the live selection is sent, so a late report cannot replace a
/// newer band-change, F7/F8 or F9 echo.
fn live_tx_drive_message(
    report_band: Option<pancetta_core::Band>,
    drive: &super::tx_drive::TxDrive,
    operating_hz: &std::sync::atomic::AtomicU64,
    split_tx_hz: &std::sync::atomic::AtomicU64,
) -> Option<pancetta_tui::tui_runner::TuiMessage> {
    let live_band =
        pancetta_core::Band::from_frequency(pancetta_qso::qso_manager::effective_tx_dial(
            operating_hz.load(Ordering::Acquire),
            split_tx_hz.load(Ordering::Acquire),
        ));
    if report_band != live_band {
        return None;
    }
    let selected = drive.snapshot_for_band(live_band);
    Some(pancetta_tui::tui_runner::TuiMessage::TxDriveState {
        db: selected.db,
        ceiling_db: drive.ceiling_db(),
        mode: selected.mode,
        available: selected.available,
    })
}

/// The TUI message for a relayed cluster spot. Frequency (Hz), mode and band
/// pass through unchanged (PAN-345).
fn cluster_spot_tui_message(spot: ClusterSpotRelay) -> pancetta_tui::tui_runner::TuiMessage {
    pancetta_tui::tui_runner::TuiMessage::DxSpot {
        callsign: spot.callsign,
        frequency: spot.frequency,
        mode: spot.mode,
        band: spot.band,
        spotter: spot.spotter,
        worked_before: spot.worked_before,
        needed: spot.needed,
        atno: spot.atno,
        band_needed: spot.band_needed,
    }
}

/// The dial frequency (MHz) to stamp on this decode's `DecodedMessageView`.
///
/// PAN-67: this MUST come from the frequency the decode's own audio window
/// was captured on (`RelayedDecode::dial_hz`), never from a live re-read of
/// wherever the rig is tuned right now — decoding is real CPU work, and an
/// in-flight decode's audio can predate a since-happened band switch. The
/// signature enforces this at the type level: there is no live-state
/// parameter to read here even by accident.
///
/// `dial_hz == 0` means no rig / no CAT read has landed yet (see
/// `dsp.rs`'s `last_known_dial_hz`/`cur_dial_hz`) — falls back to the same
/// 14.074 MHz default the removed live-atomic seed used, so a headless or
/// pre-first-read decode still enriches against a real band instead of
/// stamping 0.0 MHz and feeding 0 Hz into the worked/needed lookups
/// (PAN-67 review round 1 finding 2).
fn decode_view_dial_mhz(relayed: &super::pipeline::RelayedDecode) -> f64 {
    if relayed.dial_hz == 0 {
        14.074
    } else {
        relayed.dial_hz as f64 / 1_000_000.0
    }
}

/// State and services the per-decode view conversion shares with the relay
/// thread: the grid/rank caches it owns across decodes, the station
/// coordinates for distance/bearing, the worked-before/needed lookup, the
/// display scorer, our callsign (directed detection) and the live protocol
/// mode stamp. Extracted from the relay loop so tests drive the exact
/// production conversion — the relay thread itself has no test harness
/// (see the note at its spawn, and `TxPolicyCmdCtx` for the same pattern).
struct RelayDecodeCtx<'a> {
    last_grids: &'a mut RelayCache<(String, String, bool), String>,
    last_rank_inputs: &'a mut RelayCache<(String, bool), RankInputs>,
    station_coords: Option<(f64, f64)>,
    lookup: &'a crate::priority_evaluator::CachedStationLookup,
    scorer: &'a pancetta_qso::PriorityScorer,
    our_callsign: &'a str,
    protocol_mode: u8,
}

/// Our position for distance and heading: `[station] grid_square`, or
/// `None` for the shipped placeholder `AA00aa` (treated as unknown, as
/// the heard-by view does) or a grid that does not parse (PAN-577).
fn relay_station_coords(grid: &str) -> Option<(f64, f64)> {
    super::heard_by::home_grid(grid).and_then(|g| g.to_coordinates().ok())
}

/// Convert one decoded FT8 frame into the `DecodedMessageView` the relay
/// forwards to the TUI: retained display grid, directed-at-us flag,
/// distance/bearing, worked-before/needed/ATNO/band-needed enrichment,
/// tiered display rank and the rank-input memory update (PAN-330 AC1 —
/// the "relay output" the directed flag is proven against).
fn decoded_view_for_relay(
    relayed: &super::pipeline::RelayedDecode,
    ctx: &mut RelayDecodeCtx<'_>,
) -> pancetta_tui::DecodedMessageView {
    let decoded_msg = &relayed.message;
    let call_sign = decoded_msg.message.from_callsign.clone();
    let dial_mhz = decode_view_dial_mhz(relayed);
    // PAN-381: an external (WSJT-X UDP) decode shows the mode its glyph
    // named, not pancetta's own protocol mode, and is tagged for display.
    // Enrichment and the display rank below are the same code path a native
    // decode takes. PAN-434: the tag also keys the grid memory, so a
    // grid-less frame shows only a grid the same receiver heard.
    let (mode, external) = match relayed.origin {
        super::pipeline::DecodeOrigin::WsjtxUdp { mode } => (mode, true),
        super::pipeline::DecodeOrigin::Native => (
            pancetta_config::OperatingMode::from_u8(ctx.protocol_mode),
            false,
        ),
    };
    let delta_time = if external {
        decoded_msg.time_offset
    } else {
        super::wsjtx_dt::wsjtx_scale_dt_s(decoded_msg, super::protocol_from_mode(mode))
    } as f32;
    let grid_square = display_grid(
        ctx.last_grids,
        call_sign.as_deref(),
        decoded_msg.message.grid_square.as_deref(),
        dial_mhz,
        external,
    );
    let is_directed_at_us =
        decode_directed_at_us_flag(decoded_msg.message.to_callsign.as_deref(), ctx.our_callsign);

    // Compute distance and bearing if both grids are available
    let (distance, bearing) = match (&grid_square, ctx.station_coords) {
        (Some(remote_grid), Some((home_lat, home_lon))) => {
            match pancetta_core::gridsquare::grid_to_coordinates(remote_grid) {
                Ok((remote_lat, remote_lon)) => {
                    let geod = geographiclib_rs::Geodesic::wgs84();
                    let (dist_m, azi1, _azi2, _arc) =
                        geod.inverse(home_lat, home_lon, remote_lat, remote_lon);
                    let bearing_deg = if azi1 < 0.0 { azi1 + 360.0 } else { azi1 };
                    (Some(dist_m / 1000.0), Some(bearing_deg))
                }
                Err(_) => (None, None),
            }
        }
        _ => (None, None),
    };

    // Worked-before: same semantics as the scorer's duplicate penalty —
    // band-scoped (current operating frequency), uppercase-exact match on
    // the full callsign. We deliberately do NOT strip /P-style suffixes:
    // record_worked stores the callsign exactly as logged, and adding
    // stripping on the TUI side only would make the TUI flag stations the
    // scorer still treats as new (divergence).
    let worked_before = worked_before_for(ctx.lookup, call_sign.as_deref(), dial_mhz * 1_000_000.0);
    let (needed, atno) = needed_atno_for(ctx.lookup, call_sign.as_deref());
    let band_needed =
        dxcc_needed_on_band_for(ctx.lookup, call_sign.as_deref(), dial_mhz * 1_000_000.0);

    let (priority_score, priority_factors) = display_rank(
        ctx.scorer,
        call_sign.as_deref(),
        grid_square.as_deref(),
        decoded_msg.snr_db,
        dial_mhz,
    );
    if let Some(call) = call_sign.as_deref() {
        // PAN-381: native and WSJT-X inputs are kept apart. The TUI leaves a
        // row pancetta heard itself untouched by a WSJT-X decode, so each
        // QSO-outcome rescore names its origin and the TUI applies it only
        // to a row of that origin (`App::refresh_local_rank_from`).
        ctx.last_rank_inputs.insert(
            (rank_inputs_key(call), external),
            RankInputs {
                grid: grid_square.clone(),
                snr_db: decoded_msg.snr_db,
                dial_mhz,
            },
        );
    }

    pancetta_tui::DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: dial_mhz,
        mode: super::mode_str(mode).to_string(),
        snr: decoded_msg.snr_db as i32,
        delta_time,
        delta_freq: decoded_msg.frequency_offset as f32,
        call_sign,
        grid_square,
        message: decoded_msg.text.clone(),
        distance,
        bearing,
        slot_parity: decoded_msg.slot_parity,
        is_directed_at_us,
        worked_before,
        needed,
        atno,
        band_needed,
        priority_score,
        priority_factors,
        is_own_tx: false,
        external,
    }
}

/// Worked-before check for TUI enrichment (Batch 95).
///
/// Delegates to `CachedStationLookup::is_duplicate` — the exact method
/// the autonomous priority scorer calls for its duplicate penalty — so
/// the TUI's worked-before flag is consistent with the scorer by
/// construction: band-scoped on `freq_hz`, uppercase-exact match on the
/// full callsign as logged (no /P-style suffix stripping, because the
/// scorer doesn't strip either). `None`/empty callsigns (unparsed
/// decodes) are never "worked".
fn worked_before_for(
    lookup: &crate::priority_evaluator::CachedStationLookup,
    callsign: Option<&str>,
    freq_hz: f64,
) -> bool {
    use pancetta_qso::priority::WorkedStationLookup;
    match callsign {
        Some(c) if !c.is_empty() => lookup.is_duplicate(c, freq_hz),
        _ => false,
    }
}

/// Compute `(needed, atno)` for a callsign against the same
/// `CachedStationLookup` the autonomous scorer consults. `needed` when
/// cqdx's loaded list names the entity or, while no cqdx list has loaded,
/// when the local logbook has never logged it (PAN-347); false while
/// neither has answered (PAN-93), or the callsign is absent. `atno` implies
/// `needed`. The remote gateway keeps the cqdx-only `display_needed_atno`.
fn needed_atno_for(
    lookup: &crate::priority_evaluator::CachedStationLookup,
    callsign: Option<&str>,
) -> (bool, bool) {
    match callsign {
        Some(c) if !c.is_empty() => lookup.needed_atno_shown(c),
        _ => (false, false),
    }
}

/// Is this callsign's DXCC entity needed specifically on the band implied
/// by `freq_hz` — i.e. never worked THERE before, per the local QSO
/// database — independent of `needed_atno_for` (which reflects cqdx's
/// needed set for the operator's currently-tuned band, not necessarily
/// this row's own band). See `WorkedStationLookup::is_dxcc_needed_on_band`
/// (2026-07-18, DX Hunter per-band-needed gap).
fn dxcc_needed_on_band_for(
    lookup: &crate::priority_evaluator::CachedStationLookup,
    callsign: Option<&str>,
    freq_hz: f64,
) -> bool {
    use pancetta_qso::priority::WorkedStationLookup;
    match callsign {
        Some(c) if !c.is_empty() => lookup.is_dxcc_needed_on_band(c, freq_hz),
        _ => false,
    }
}

/// The station's known US state, from the same `CachedStationLookup` the
/// scorer uses. `None` when unknown — the TUI then renders the entity
/// alone (PAN-85).
fn state_for(
    lookup: &crate::priority_evaluator::CachedStationLookup,
    callsign: Option<&str>,
) -> Option<String> {
    callsign
        .filter(|c| !c.is_empty())
        .and_then(|c| lookup.state_for(c))
}

fn map_autonomous_status(
    data: &crate::message_bus::AutonomousStatusData,
    runtime_gate_open: bool,
) -> pancetta_tui::AutonomousStatus {
    pancetta_tui::AutonomousStatus {
        enabled: data.enabled && runtime_gate_open,
        state: data.state.clone(),
        slot_parity: data.slot_parity.clone(),
        listen_counter: data.listen_counter.clone(),
        active_qsos: data.active_qsos,
        max_qsos: data.max_qsos,
        idle_cycles: data.idle_cycles,
        band_name: data.band_name.clone(),
        tx_offset_hz: data.tx_offset_hz,
    }
}

/// PAN-19 round-12 review (Codex P1): "apply loop readiness to direct PTT
/// commands". The `TogglePtt` handler's PTT-on gate, factored out into its
/// own free function so it's directly unit-testable (the handler itself
/// lives deep inside a giant `tokio::select!` command loop with no
/// injectable seams). `None` means the key-up may proceed; `Some(status)`
/// is the operator-facing status text explaining the refusal.
///
/// This is a thin wrapper over `tx::tx_hard_mute_reason` -- THE single
/// shared gate every PTT-on call site in the coordinator must route
/// through (see that function's doc comment). Before this fix, `TogglePtt`
/// re-derived its own `tx_restart_inhibit`-only condition here instead of
/// calling it, which silently omitted the `hamlib_command_loop_ready`
/// check the TX worker had had since round 7 -- a manual PTT toggle during
/// a slow-but-non-fatal Hamlib startup could queue a key-up the loop only
/// consumed once it became ready. Routing through the shared function
/// (rather than duplicating its condition here) means a THIRD PTT-on call
/// site added later gets this gate for free instead of needing its own
/// copy that could omit a check again.
///
/// PAN-19 round-14 review (Codex P1): "keep TX muted until pending rig
/// state is delivered". `tx_hard_mute_reason` now also checks
/// `hamlib_pending_frequency`/`hamlib_pending_split` -- a manual PTT
/// toggle must be refused just as much as an automated TX-worker key-up
/// while a prior generation's SetFrequency/SetSplit is still waiting,
/// undelivered, for the polling task's retry (see that function's doc
/// comment).
///
/// PAN-19 round-16 review (Codex P1): "keep restored rig state pending
/// through CAT application". `tx_hard_mute_reason` now ALSO checks
/// `hamlib_command_in_flight` -- a manual PTT toggle must be refused while
/// the message loop is actively awaiting a `set_frequency`/
/// `set_split_freq`/`set_split` CAT call, not just while a pending slot is
/// populated (see that function's doc comment).
#[allow(clippy::too_many_arguments)]
fn ptt_on_refusal(
    tx_policy: &Arc<std::sync::atomic::AtomicU8>,
    tx_restart_inhibit: &Arc<std::sync::atomic::AtomicU32>,
    hamlib_command_loop_ready: &Arc<std::sync::atomic::AtomicBool>,
    hamlib_pending_frequency: &Arc<
        std::sync::Mutex<std::collections::HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    >,
    hamlib_pending_split: &Arc<std::sync::Mutex<Option<ComponentMessage>>>,
    hamlib_command_in_flight: &Arc<std::sync::atomic::AtomicU32>,
    rig_conn_state: &Arc<std::sync::atomic::AtomicU8>,
    audio_output_alive: &Arc<std::sync::atomic::AtomicBool>,
    receive_gain: &Arc<super::receive_overload::GainSafety>,

    data_mode: &pancetta_hamlib::DataModeReadiness,
    rig_control_off: &super::rig_control_off::RigControlOffMute,
) -> Option<String> {
    super::tx::tx_hard_mute_reason(
        tx_policy,
        tx_restart_inhibit,
        hamlib_command_loop_ready,
        hamlib_pending_frequency,
        hamlib_pending_split,
        hamlib_command_in_flight,
        rig_conn_state,
        audio_output_alive,
        receive_gain,
        data_mode,
        rig_control_off,
    )
    .map(|reason| format!("Can't key PTT — {reason}"))
}

/// PAN-617: the operator-visible refusal for a manual initiation (`c`
/// start CQ, Space call a station, F4 tune) while rig control is off with
/// no developer opt-in. `None` while the mute is clear. Stopping or
/// aborting is never refused.
fn rig_control_off_refusal(
    rig_control_off: &super::rig_control_off::RigControlOffMute,
    action: &str,
) -> Option<String> {
    rig_control_off.is_muted().then(|| {
        format!("Can't {action} — rig control is off (enable [rig.interface] to transmit)")
    })
}

/// PAN-118: the frequency-aware sibling of `ptt_on_refusal` — a manual PTT
/// key-up (Shift+T) is a transmission too: a raw carrier at the effective
/// TX dial (split when active, else RX dial), with no audio offset. Refuse
/// it while that dial sits outside the configured amateur band plan
/// (`edge_warnings` is the master switch, so `false` remains the
/// operator's escape hatch). `None` means the key-up may proceed;
/// `Some(status)` is the operator-facing status text. The dial-vs-split
/// resolution and the out-of-band boolean come from the TX worker's shared
/// pure helpers (`tx::tx_rf_for_gate` / `tx::tx_band_plan_mute_reason`),
/// so the split-vs-RX-dial rule and the band tables have exactly one
/// implementation each. Skips the check while the dial reads the
/// unknown-0 sentinel (mock/rig-disabled dev modes), mirroring the worker.
fn ptt_band_plan_refusal(
    operating_freq_hz: &Arc<std::sync::atomic::AtomicU64>,
    split_tx_hz: &Arc<std::sync::atomic::AtomicU64>,
    band_plan: &pancetta_config::BandPlanConfig,
) -> Option<String> {
    // A raw carrier keys AT the dial — offset 0.0.
    super::tx::tx_rf_for_gate(operating_freq_hz, split_tx_hz, 0.0).and_then(|rf| {
        if super::tx::tx_band_plan_mute_reason(rf, 0.0, band_plan).is_some() {
            Some(format!(
                "Can't key PTT — TX dial {rf:.0} Hz is outside the configured amateur band plan"
            ))
        } else {
            None
        }
    })
}

/// PAN-635: what one press of the manual PTT key (`p`) did.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ManualPttPress {
    /// The rig read as keyed; a PTT-off was offered to Hamlib.
    KeyUp(crate::message_bus::SendIfOutcome),
    /// The rig read as keyed, but no Hamlib route exists, so nothing was
    /// sent. The route is insert-once: no rig-control key-down or watchdog
    /// runs. A worker frame stops on the abort, as `PttGuard::release`
    /// stands down with `NoRig`.
    KeyUpNoRig,
    /// The rig read as not keyed and every gate passed; a PTT-on was offered.
    KeyDown(crate::message_bus::SendIfOutcome),
    /// The rig read as not keyed and a gate refused the key-down; the status
    /// line to show. Nothing was enqueued.
    Refused(String),
}

/// The status line for a key-down rig control did not accept.
pub(super) const MANUAL_KEY_DOWN_NOT_ACCEPTED: &str =
    "Can't key PTT — rig control did not accept the key-down";

/// PAN-650/PAN-668: the shared status line for `p`, Shift+Q, `h`, and `g`
/// landing on Disabled when PTT-off could not be queued. The watchdog only
/// tries on its first 1 s tick after 14 s keyed, then retries each tick while
/// the rig rejects it. The person may need to unkey at the rig.
pub(super) const KEY_UP_NOT_DELIVERED: &str = "PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig";

/// PAN-635: the TUI's manual PTT toggle (`p`). Its direction comes from the
/// keyed level (`spot_call::rig_is_keyed`), never from a remembered flag, so
/// a key-down the safety watchdog forced off, or one rig control's queue
/// refused or dropped at the enqueue, leaves nothing behind: the next press
/// keys. A key-down the Hamlib loop accepted and later discarded (data mode,
/// receive-gain transition, restart inhibit) leaves bit 1 of `gain_tx_gate`
/// set, an over-report in the safe direction: the next press sends PTT-off.
///
/// - Keyed: sends PTT-off when a Hamlib route exists. With no route it sends
///   nothing and shows no warning. When the TX worker's `ptt_active` is set (an
///   autonomous frame or tune is on the air), it first stores
///   `abort_current_tx`, the flag `h` sets, so the worker settles that frame
///   unaired instead of playing the rest into a receiving rig and reporting
///   it as sent. A manual key-down (bit 1 only) aborts nothing.
/// - Not keyed: runs `refusal` (the last pre-PTT gates) and, if it passes,
///   sends PTT-on.
///
/// PAN-287 (Codex P1, PR #613): holds `ptt_sync_gate` across the level read,
/// `refusal` and the enqueue. A spot-call QSY, whose final
/// `spot_call::rig_is_keyed` recheck and `SetFrequency` enqueue run under the
/// same gate, cannot interleave: Hamlib receives either this PTT-on first
/// (the QSY sees the rig keyed and keeps waiting) or the retune first. The
/// level read is atomic with the worker's `ptt_active` store, which
/// `PttGuard::new` makes under the same gate. The gate is taken before
/// `refusal` runs, so nothing suspends between the last gate and the enqueue
/// (PAN-202).
pub(super) async fn manual_ptt_toggle(
    bus: &crate::message_bus::MessageBus,
    ptt_sync_gate: &tokio::sync::Mutex<()>,
    ptt_active: &std::sync::atomic::AtomicBool,
    abort_current_tx: &std::sync::atomic::AtomicBool,
    refusal: impl FnOnce() -> Option<String>,
) -> ManualPttPress {
    let _ptt_sync = ptt_sync_gate.lock().await;
    if super::spot_call::rig_is_keyed(ptt_active, bus) {
        if ptt_active.load(Ordering::Acquire) {
            abort_current_tx.store(true, Ordering::Release);
        }
        if !bus.has_rig_route() {
            return ManualPttPress::KeyUpNoRig;
        }
        return ManualPttPress::KeyUp(super::tx::send_ptt_command(
            bus,
            ComponentId::Tui,
            false,
            || true,
        ));
    }
    if let Some(status) = refusal() {
        return ManualPttPress::Refused(status);
    }
    ManualPttPress::KeyDown(super::tx::send_ptt_command(
        bus,
        ComponentId::Tui,
        true,
        || true,
    ))
}

/// PAN-635: the TX badge edge and the status line one manual PTT press
/// produces. An enqueued PTT-on or PTT-off gives the edge at once, so the
/// badge follows the press without waiting for the relay's 2 s tick (and a
/// person who sees no badge does not press again and unkey). An outcome that
/// queued nothing gives no edge and a status line instead. `KeyUpNoRig`
/// gives neither an edge nor a line.
pub(super) fn manual_ptt_feedback(press: &ManualPttPress) -> (Option<bool>, Option<String>) {
    use crate::message_bus::SendIfOutcome;
    match press {
        ManualPttPress::KeyDown(SendIfOutcome::Enqueued) => (Some(true), None),
        ManualPttPress::KeyUp(SendIfOutcome::Enqueued) => (Some(false), None),
        ManualPttPress::KeyDown(_) => (None, Some(MANUAL_KEY_DOWN_NOT_ACCEPTED.to_string())),
        ManualPttPress::KeyUp(_) => (None, Some(KEY_UP_NOT_DELIVERED.to_string())),
        ManualPttPress::KeyUpNoRig => (None, None),
        ManualPttPress::Refused(status) => (None, Some(status.clone())),
    }
}

/// Upsert a bookmark into a list by name (PAN-61: save-as, overwrite if the
/// name already exists). Extracted as a pure function so the semantics are
/// unit-testable outside the coordinator's spawned command-relay task --
/// mirrors the `ptt_on_refusal`/`map_qso_snapshot_item` pure-helper pattern
/// already used in this file's test module.
fn upsert_rig_bookmark(
    bookmarks: &mut Vec<pancetta_config::rig::RigBookmark>,
    bookmark: pancetta_config::rig::RigBookmark,
) {
    if let Some(existing) = bookmarks.iter_mut().find(|b| b.name == bookmark.name) {
        *existing = bookmark;
    } else {
        bookmarks.push(bookmark);
    }
}

/// Build the operator-facing status message after a bookmark save
/// (PAN-61). The 20-bookmark soft cap is advisory only: `count` past the
/// cap never blocks the save, it just appends a warning.
fn rig_bookmark_saved_status(name: &str, count: usize) -> String {
    if count >= 20 {
        format!(
            "Saved bookmark '{}' ({} bookmarks saved — consider deleting unused ones)",
            name, count
        )
    } else {
        format!("Saved bookmark '{}'", name)
    }
}

/// PAN-200: resolve the file a targeted write replaces when the write runs
/// on the blocking worker, so a repointed `--config` symlink gets the save.
/// Atomic replacement must land on the real target, never on the symlink
/// (PAN-62), so a dangling symlink refuses the write. A missing plain path
/// (first-run default) is written as given.
pub(super) fn resolve_config_write_target(
    config_path: &std::path::Path,
) -> pancetta_config::ConfigResult<std::path::PathBuf> {
    match std::fs::canonicalize(config_path) {
        Ok(target) => Ok(target),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(config_path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    Err(pancetta_config::ConfigError::Validation(format!(
                        "{} is a symlink to a missing file",
                        config_path.display()
                    )))
                }
                _ => Ok(config_path.to_path_buf()),
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// PAN-200 review (Codex P2): the `[rig].bookmarks` list the config file at
/// `path` holds now, or `None` when the file or the key is missing. A
/// bookmark write applies its mutation to this list, so a save after a
/// repoint keeps the new target's own bookmarks instead of replacing them
/// with the running (pre-repoint) list.
fn read_rig_bookmarks_in_file(
    path: &std::path::Path,
) -> pancetta_config::ConfigResult<Option<Vec<pancetta_config::rig::RigBookmark>>> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let doc: toml::Table = toml::from_str(&contents).map_err(|e| {
        pancetta_config::ConfigError::Validation(format!("Failed to parse config: {}", e))
    })?;
    let Some(bookmarks) = doc.get("rig").and_then(|rig| rig.get("bookmarks")) else {
        return Ok(None);
    };
    bookmarks.clone().try_into().map(Some).map_err(|e| {
        pancetta_config::ConfigError::Validation(format!("Failed to parse rig bookmarks: {}", e))
    })
}

/// PAN-589: where a `Shift+E` never-call add is persisted.
/// Module-private like `ConfigFileWriteRequest`, which it carries.
struct NeverCallPersist<'a> {
    /// The serialized config-file write worker.
    write_tx: &'a tokio::sync::mpsc::UnboundedSender<ConfigFileWriteRequest>,
    /// The config file the coordinator loaded (resolved on the worker).
    config_path: &'a std::path::Path,
    /// Whether that file is TOML; a JSON config is never written.
    is_toml: bool,
}

/// PAN-589: the operator-facing Warn for a never-call add that was applied
/// but not saved.
fn never_call_not_saved_text(reason: &str, entry: &str) -> String {
    format!("Never-call list not saved ({reason}). {entry} is blocked until pancetta restarts.")
}

/// PAN-589: apply one `Shift+E` never-call add, in this order:
///
/// 1. re-normalize the entry (a malformed one is logged and dropped);
/// 2. insert it into the shared list, so every transmit path refuses it at
///    once (a poisoned guard is recovered with `into_inner`, which leaves
///    the lock poisoned and so still fails closed);
/// 3. push it into the running config's `never_call.calls` if absent, so a
///    reload of the saved file reports no restart-required change;
/// 4. queue the file append, or send the not-saved Warn at once for a JSON
///    config.
///
/// Returns the detached task that reports a failed write as a Warn status,
/// or `None` when nothing was queued. It only adds: it never removes an
/// entry or relaxes a gate.
async fn apply_never_call_add(
    entry: &str,
    list: &pancetta_core::never_call::SharedNeverCallList,
    running: &tokio::sync::RwLock<pancetta_config::Config>,
    persist: NeverCallPersist<'_>,
    tui_tx: &crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
) -> Option<tokio::task::JoinHandle<()>> {
    let entry = match pancetta_core::never_call::normalize_entry(entry) {
        Ok(entry) => entry,
        Err(e) => {
            warn!("Never-call add dropped: {}", e);
            return None;
        }
    };
    {
        let mut guard = list
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // `entry` is already normalized, so this cannot fail.
        let _ = guard.insert(&entry);
    }
    {
        let mut cfg = running.write().await;
        if !cfg.never_call.calls.iter().any(|c| c == &entry) {
            cfg.never_call.calls.push(entry.clone());
        }
    }
    info!("Never-call entry {} added from the TUI", entry);
    let warn_status = |status: String| pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
        component: "never_call".to_string(),
        status,
        level: pancetta_core::DiagnosticLevel::Warn,
    };
    if !persist.is_toml {
        warn!(
            "Config file {} is not TOML; never-call entry {} not persisted",
            persist.config_path.display(),
            entry
        );
        let _ = tui_tx.send(warn_status(never_call_not_saved_text(
            "the config file is not TOML",
            &entry,
        )));
        return None;
    }
    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
    let write_path = persist.config_path.to_path_buf();
    let write_entry = entry.clone();
    let submitted = persist.write_tx.send(ConfigFileWriteRequest {
        work: Box::new(move || {
            let target = resolve_config_write_target(&write_path)?;
            pancetta_config::Config::add_never_call_in_file(&target, &write_entry).map(|_| ())
        }),
        respond: resp_tx,
    });
    if submitted.is_err() {
        warn!("Config write worker channel closed; never-call entry {entry} not persisted");
        let _ = tui_tx.send(warn_status(never_call_not_saved_text(
            "the config writer has stopped",
            &entry,
        )));
        return None;
    }
    let report_tx = tui_tx.clone();
    let report_path = persist.config_path.to_path_buf();
    Some(tokio::spawn(async move {
        match resp_rx.await {
            Ok(Ok(())) => {
                info!(
                    "Persisted never-call entry {} to {}",
                    entry,
                    report_path.display()
                );
            }
            Ok(Err(e)) => {
                warn!("Failed to persist never-call entry {}: {}", entry, e);
                let _ = report_tx.send(warn_status(never_call_not_saved_text(
                    &e.to_string(),
                    &entry,
                )));
            }
            Err(_) => {
                warn!("Config write worker dropped the response for never-call entry {entry}");
                let _ = report_tx.send(warn_status(never_call_not_saved_text(
                    "the config writer stopped before saving",
                    &entry,
                )));
            }
        }
    }))
}

/// One targeted config-file write (PAN-62: the coordinator's `config_path`,
/// not always `~/.pancetta/pancetta.toml`), queued for serialized
/// processing by the worker `spawn_config_file_write_worker` spawns
/// (PAN-61 review round 7, P1). `work` performs the actual blocking
/// `std::fs` I/O, including write-time target resolution (PAN-200), and is only
/// ever run on tokio's blocking-thread pool inside the worker, never
/// inline on the caller's own task.
struct ConfigFileWriteRequest {
    work: Box<dyn FnOnce() -> pancetta_config::ConfigResult<()> + Send + 'static>,
    respond: tokio::sync::oneshot::Sender<pancetta_config::ConfigResult<()>>,
}

/// Spawn the single serialized worker that processes every targeted
/// `pancetta.toml` write in this coordinator (`SelectDevice`, `SelectRig`,
/// `SaveRigBookmark`, `DeleteRigBookmark`) one at a time, and return the
/// sender callers submit requests through.
///
/// PAN-61 review round 6 tried a shared `Mutex` instead; round 7 (P1)
/// found that still suspended whichever task's `.lock().await` lost the
/// race -- when that task was the relay loop's own inline `SelectRig`/
/// `SelectDevice` arm, a concurrent bookmark write's disk I/O could delay
/// `OperatorEmergencyStop`/`StopTx`/`TogglePtt`/`AbortQso` all over again,
/// reopening exactly what rounds 4-5 fixed. Submitting a request to this
/// worker's unbounded channel is fire-and-forget from every caller's
/// perspective -- the `send` itself never waits for the write, so NO
/// caller (relay loop included) is ever suspended by another writer's I/O,
/// no matter which arm is submitting or how long the queue is.
/// Returns the request sender plus the worker's own `JoinHandle` -- PAN-61
/// review round 8 (Codex P1): the caller MUST register the handle in
/// `named_task_handles` so graceful shutdown awaits (with its existing
/// bounded per-task timeout) this worker draining any mutations already
/// queued before it exits, instead of the runtime silently cancelling it
/// mid-drain when the process tears down.
fn spawn_config_file_write_worker() -> (
    tokio::sync::mpsc::UnboundedSender<ConfigFileWriteRequest>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ConfigFileWriteRequest>();
    let handle = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let result = match tokio::task::spawn_blocking(req.work).await {
                Ok(result) => result,
                Err(join_err) => Err(pancetta_config::ConfigError::Validation(format!(
                    "config file write task panicked or was cancelled: {}",
                    join_err
                ))),
            };
            let _ = req.respond.send(result);
        }
        Ok(())
    });
    (tx, handle)
}

// Transient-only health identities, distinct from service error codes.
const RF_NO_DECODE_STATUS_CODE: u32 = 0xC200_0001;
const SILENT_INPUT_STATUS_CODE: u32 = 0xC200_0002;

/// "Directed at us" flag for one relayed decode — the relay's single use of
/// the shared core predicate (`pancetta_core::callsign::decode_directed_at_us`,
/// PAN-330). See that function for the recognized forms; absent, empty,
/// whitespace-only and unresolved-hash (`<...>`) destinations never match.
fn decode_directed_at_us_flag(to: Option<&str>, our_callsign: &str) -> bool {
    pancetta_core::callsign::decode_directed_at_us(to, our_callsign)
}

fn relayed_status(
    component: String,
    status: String,
    level: pancetta_core::DiagnosticLevel,
) -> pancetta_tui::tui_runner::TuiMessage {
    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
        component,
        status,
        level,
    }
}

fn gain_status(
    status: String,
    level: pancetta_core::DiagnosticLevel,
) -> pancetta_tui::tui_runner::TuiMessage {
    pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
        component: "rig".into(),
        status,

        level,
    }
}

fn take_pending_gain_save(
    pending: &std::sync::Mutex<Option<(u64, Instant, u64)>>,
    frequency: u64,
    request_id: u64,
) -> bool {
    let Ok(mut pending) = pending.lock() else {
        return false;
    };
    // The age limit only permits retrying a stalled request. An unreplaced
    // request still owns its reply, even when CAT took longer than 10 s.
    if pending.is_some_and(|(expected, _, expected_id)| {
        expected == frequency && expected_id == request_id
    }) {
        pending.take();
        true
    } else {
        false
    }
}

/// Serializes stage, targeted file mutation, and shared-config commit for gain saves.
fn spawn_receive_gain_preset_mutation_worker(
    config: Arc<tokio::sync::RwLock<pancetta_config::Config>>,
    write_tx: tokio::sync::mpsc::UnboundedSender<ConfigFileWriteRequest>,
    tui_tx: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
    config_path: std::path::PathBuf,
    config_is_toml: bool,
) -> (
    tokio::sync::mpsc::UnboundedSender<(String, pancetta_config::rig::ReceiveGainPreset)>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let (tx, mut rx) =
        tokio::sync::mpsc::unbounded_channel::<(String, pancetta_config::rig::ReceiveGainPreset)>();
    let handle = tokio::spawn(async move {
        while let Some((band, preset)) = rx.recv().await {
            if !config_is_toml {
                let _ = tui_tx.send(gain_status(
                    "Gain presets aren't supported for a non-TOML config file".into(),
                    pancetta_core::DiagnosticLevel::Warn,
                ));
                continue;
            }
            if preset.preamp_db < 0 || preset.attenuator_db < 0 {
                let _ = tui_tx.send(gain_status(
                    "Could not save gain preset: negative rig gain".into(),
                    pancetta_core::DiagnosticLevel::Warn,
                ));
                continue;
            }
            let mut staged = config
                .read()
                .await
                .rig
                .receive_gain_presets
                .clone()
                .unwrap_or_default();
            staged.insert(band.clone(), preset.clone());
            let path = config_path.clone();
            let write_staged = staged.clone();
            let write_band = band.clone();
            let write_preset = preset.clone();
            let (respond, response) = tokio::sync::oneshot::channel();
            let (written_tx, written_rx) = tokio::sync::oneshot::channel();
            let sent = write_tx.send(ConfigFileWriteRequest {
                work: Box::new(move || {
                    let target = resolve_config_write_target(&path)?;
                    // A repointed config symlink can have its own presets. Merge the
                    // single save into that target rather than overwriting its map.
                    let text = match std::fs::read_to_string(&target) {
                        Ok(text) => text,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                        Err(error) => {
                            return Err(pancetta_config::ConfigError::Validation(error.to_string()))
                        }
                    };
                    let doc: toml::Value = toml::from_str(&text)
                        .map_err(|e| pancetta_config::ConfigError::Validation(e.to_string()))?;
                    let mut written = match doc
                        .get("rig")
                        .and_then(|r| r.get("receive_gain_presets"))
                    {
                        Some(value) => value.clone().try_into().map_err(|e: toml::de::Error| {
                            pancetta_config::ConfigError::Validation(e.to_string())
                        })?,
                        None => write_staged,
                    };
                    written.insert(write_band, write_preset);
                    pancetta_config::Config::default()
                        .set_rig_receive_gain_presets_in_file(&target, &written)?;
                    let _ = written_tx.send(written);
                    Ok(())
                }),
                respond,
            });
            let result = if sent.is_err() {
                Err("config write worker closed".to_string())
            } else {
                match response.await {
                    Ok(result) => result.map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                }
            };
            let (status, level) = match result {
                Err(error) => (
                    format!("Could not save gain preset: {}", error),
                    pancetta_core::DiagnosticLevel::Warn,
                ),
                Ok(()) => {
                    if let Ok(written) = written_rx.await {
                        staged = written;
                    }
                    config.write().await.rig.receive_gain_presets = Some(staged);
                    (
                        format!(
                            "Saved {} receive-gain preset: preamp {} ({} dB), attenuator {} dB",
                            band,
                            super::hamlib::preamp_label(preset.preamp_db),
                            preset.preamp_db,
                            preset.attenuator_db
                        ),
                        pancetta_core::DiagnosticLevel::Info,
                    )
                }
            };
            let _ = tui_tx.send(gain_status(status, level));
        }
        Ok(())
    });
    (tx, handle)
}

/// One bookmark mutation, queued for serialized processing by the worker
/// `spawn_bookmark_mutation_worker` spawns (PAN-61 review round 7, P1).
///
/// `spawn_config_file_write_worker` above serializes the raw FILE WRITE
/// across all 4 targeted writers in this coordinator, which prevents
/// `write_secure_atomic` corruption -- but it does nothing to stop two
/// concurrent bookmark commands from both staging their edit off the same
/// pre-mutation `cfg.rig.bookmarks` snapshot, in which case the later
/// commit would silently discard the earlier one's change even though the
/// disk writes themselves never interleaved. This worker is the other
/// half: a single task processes one mutation fully (stage, submit to the
/// file-write worker, await its result, commit to shared state) before
/// starting the next, so every stage-read is guaranteed fresh.
#[derive(Clone)]
enum BookmarkMutation {
    Save(pancetta_config::rig::RigBookmark),
    Delete(String),
}

/// Spawn the single serialized worker that processes every
/// `SaveRigBookmark`/`DeleteRigBookmark` mutation one at a time, and
/// return the sender the relay loop submits mutations through plus the
/// worker's own `JoinHandle`. The relay loop's own arms do nothing but
/// build the request and `send` it -- never awaited, so they return to
/// `try_recv` immediately regardless of how long this worker's queue
/// takes to drain.
///
/// PAN-61 review round 8 (Codex P1): the caller MUST register the
/// returned handle in `named_task_handles` -- see
/// `spawn_config_file_write_worker`'s identical note.
fn spawn_bookmark_mutation_worker(
    config: std::sync::Arc<tokio::sync::RwLock<pancetta_config::Config>>,
    write_tx: tokio::sync::mpsc::UnboundedSender<ConfigFileWriteRequest>,
    tui_msg_tx: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
    config_path: std::path::PathBuf,
    // PAN-62 review round 1 (Codex P2) / round 2 (Codex P1):
    // `set_rig_bookmarks_in_file` parses the existing file exclusively as
    // TOML -- taken as a precomputed argument (never checked here via
    // synchronous disk I/O) so this stays consistent with `main.rs`'s
    // `config_write_is_toml`, the single source of truth for the format
    // detection that must match what `load_configuration_with_warnings`
    // actually parsed.
    config_is_toml: bool,
) -> (
    tokio::sync::mpsc::UnboundedSender<BookmarkMutation>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<BookmarkMutation>();
    let handle = tokio::spawn(async move {
        while let Some(mutation) = rx.recv().await {
            // Bookmarks have no "live apply" fallback the way SelectDevice/
            // SelectRig do -- a save/delete IS the persist, so a non-TOML
            // config file means the whole mutation is rejected outright
            // rather than reporting a confusing raw parser failure.
            if !config_is_toml {
                let name = match &mutation {
                    BookmarkMutation::Save(bookmark) => bookmark.name.clone(),
                    BookmarkMutation::Delete(name) => name.clone(),
                };
                warn!(
                    "Config file {} is not TOML; bookmark '{}' not saved/deleted",
                    config_path.display(),
                    name
                );
                let _ = tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                    component: "rig".to_string(),
                    status: "Bookmarks aren't supported for a non-TOML config file".to_string(),

                    level: pancetta_core::DiagnosticLevel::Warn,
                });
                continue;
            }
            // Stage fresh at the top of every iteration -- this only runs
            // after the PREVIOUS mutation (if any) fully committed below,
            // since this loop processes one item at a time.
            let mut staged = {
                let cfg = config.read().await;
                cfg.rig.effective_bookmarks().to_vec()
            };

            let name = match &mutation {
                BookmarkMutation::Save(bookmark) => bookmark.name.clone(),
                BookmarkMutation::Delete(name) => name.clone(),
            };

            match &mutation {
                BookmarkMutation::Save(bookmark) => {
                    upsert_rig_bookmark(&mut staged, bookmark.clone());
                }
                BookmarkMutation::Delete(_) => {
                    let before = staged.len();
                    staged.retain(|b| b.name != name);
                    if staged.len() == before {
                        let _ =
                            tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                                component: "rig".to_string(),
                                status: format!("No bookmark named '{}'", name),

                                level: pancetta_core::DiagnosticLevel::Warn,
                            });
                        continue;
                    }
                }
            }

            let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
            let (written_tx, written_rx) = tokio::sync::oneshot::channel();
            let write_path = config_path.clone();
            let write_staged = staged.clone();
            let write_mutation = mutation.clone();
            if write_tx
                .send(ConfigFileWriteRequest {
                    work: Box::new(move || {
                        let target = resolve_config_write_target(&write_path)?;
                        // PAN-200 review (Codex P2): apply the mutation to
                        // the list the target holds now. After a repoint
                        // that is not the running list; replacing it would
                        // drop the new target's own bookmarks. A target with
                        // no list keeps the running one, which a lower
                        // config layer may supply (PAN-63).
                        let written = match read_rig_bookmarks_in_file(&target)? {
                            Some(mut on_disk) => {
                                match write_mutation {
                                    BookmarkMutation::Save(bookmark) => {
                                        upsert_rig_bookmark(&mut on_disk, bookmark)
                                    }
                                    BookmarkMutation::Delete(name) => {
                                        on_disk.retain(|b| b.name != name)
                                    }
                                }
                                on_disk
                            }
                            None => write_staged,
                        };
                        pancetta_config::Config::default()
                            .set_rig_bookmarks_in_file(&target, &written)?;
                        let _ = written_tx.send(written);
                        Ok(())
                    }),
                    respond: resp_tx,
                })
                .is_err()
            {
                warn!(
                    "Config write worker channel closed; bookmark '{}' change not persisted",
                    name
                );
                continue;
            }
            let persist_result = match resp_rx.await {
                Ok(result) => result,
                Err(_) => Err(pancetta_config::ConfigError::Validation(
                    "config write worker dropped the response".to_string(),
                )),
            };

            let verb = match &mutation {
                BookmarkMutation::Save(_) => "save",
                BookmarkMutation::Delete(_) => "delete",
            };
            let level = if persist_result.is_err()
                || (matches!(mutation, BookmarkMutation::Save(_)) && staged.len() >= 20)
            {
                pancetta_core::DiagnosticLevel::Warn
            } else {
                pancetta_core::DiagnosticLevel::Info
            };
            let status = if let Err(e) = persist_result {
                warn!("Failed to persist rig bookmark {}: {}", verb, e);
                format!("Failed to {} bookmark '{}': {}", verb, name, e)
            } else {
                info!(
                    "Persisted rig bookmark {} ('{}') to {}",
                    verb,
                    name,
                    config_path.display()
                );
                // The list the write job persisted, which the in-memory
                // state and the TUI now mirror (PAN-200 review).
                if let Ok(written) = written_rx.await {
                    staged = written;
                }
                {
                    let mut cfg = config.write().await;
                    // PAN-63: always `Some`, even for a delete-to-empty --
                    // this in-memory commit is an explicit "the operator
                    // set bookmarks to this list", so the on-disk write
                    // this mirrors (`set_rig_bookmarks_in_file`, below)
                    // must not let a lower-priority source's list show
                    // through on the next config load's merge.
                    cfg.rig.bookmarks = Some(staged.clone());
                }
                let _ = tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::RigBookmarksUpdate {
                    bookmarks: staged.clone(),
                });
                match &mutation {
                    BookmarkMutation::Save(_) => rig_bookmark_saved_status(&name, staged.len()),
                    BookmarkMutation::Delete(_) => format!("Deleted bookmark '{}'", name),
                }
            };
            let _ = tui_msg_tx.send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component: "rig".to_string(),
                status,

                level,
            });
        }
        Ok(())
    });
    (tx, handle)
}

/// Serial port names for the `i` rig picker (PAN-60). Blocking -- udev or
/// sysfs on Linux, SetupAPI plus the SERIALCOMM registry key on Windows,
/// IOKit on macOS -- so it only ever runs through
/// `spawn_rig_config_refresh`, on tokio's blocking pool. A failed
/// enumeration is logged and yields an empty list; the TUI still offers
/// the configured port (`App::apply_rig_config_update`'s I-2a prepend).
fn enumerate_serial_ports() -> Vec<String> {
    match serialport::available_ports() {
        Ok(ports) => ports.into_iter().map(|p| p.port_name).collect(),
        Err(e) => {
            warn!("Serial port enumeration failed: {}", e);
            Vec::new()
        }
    }
}

/// Clears `spawn_rig_config_refresh`'s single-flight flag when the refresh
/// task ends -- normally, on an enumerator panic, or when the runtime drops
/// the task at shutdown.
struct RigConfigRefreshInFlight(Arc<std::sync::atomic::AtomicBool>);

impl Drop for RigConfigRefreshInFlight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Re-enumerate serial ports and push a fresh `TuiMessage::RigConfigUpdate`
/// to the TUI (PAN-60). Runs once at startup and for every
/// `TuiCommand::RequestRigConfig` (the `i` picker opening).
///
/// Never waits on its caller's task: the relay loop that calls it also
/// carries OperatorEmergencyStop/StopTx/TogglePtt/AbortQso (the I4 rule on
/// `SelectRig`'s arm), so the enumeration runs on the blocking pool inside
/// a detached task and this returns at once.
///
/// Single-flight: returns `None` without spawning while a refresh is
/// already running; that refresh's reply answers the new request too. At
/// most one blocking-pool thread is ever parked here, even if a serial
/// driver stalls the enumeration.
///
/// Config is read AFTER enumerating, so a rig switch applied while the
/// enumeration ran is in the reply. The read guard is held across the
/// send so the reply is ordered against the bookmark worker's commit and
/// its `RigBookmarksUpdate` -- a stale bookmark list can never land last.
/// The send is `try_send`: a full TUI channel drops this reply (the next
/// open asks again) rather than parking a runtime thread under that lock.
///
/// The reply carries `select_seq`, the number of `SelectRig` commands
/// handled so far, read under the same guard; `SelectRig` bumps it under
/// its config write lock, so the count always matches the rig values read
/// (PAN-60 review).
fn spawn_rig_config_refresh<E>(
    config: Arc<tokio::sync::RwLock<pancetta_config::Config>>,
    tui_msg_tx: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
    in_flight: Arc<std::sync::atomic::AtomicBool>,
    select_seq: Arc<std::sync::atomic::AtomicU64>,
    enumerate: E,
) -> Option<tokio::task::JoinHandle<()>>
where
    E: FnOnce() -> Vec<String> + Send + 'static,
{
    if in_flight.swap(true, Ordering::AcqRel) {
        return None;
    }
    let in_flight = RigConfigRefreshInFlight(in_flight);
    Some(tokio::spawn(async move {
        let _in_flight = in_flight;
        let available_ports = match tokio::task::spawn_blocking(enumerate).await {
            Ok(ports) => ports,
            Err(e) => {
                warn!("Serial port enumeration task failed: {}", e);
                Vec::new()
            }
        };
        let cfg = config.read().await;
        if let Err(e) = tui_msg_tx.try_send(pancetta_tui::tui_runner::TuiMessage::RigConfigUpdate {
            available_ports,
            current_model: cfg.rig.model.clone(),
            current_port: cfg.rig.interface.port.clone(),
            current_baud_rate: cfg.rig.interface.baud_rate,
            current_ptt_method: cfg.rig.ptt.method.clone(),
            bookmarks: cfg.rig.effective_bookmarks().to_vec(),
            select_seq: select_seq.load(Ordering::Acquire),
        }) {
            debug!("Failed to send rig config refresh to TUI: {}", e);
        }
    }))
}

/// PAN-357: why the rig picker's candidate (live rig settings with the
/// picked CAT port and PTT method) could not key the rig, or `None` when it
/// can. The same rules `Config::validate` applies to `rig.ptt`.
fn select_rig_ptt_refusal(
    live: &pancetta_config::rig::RigConfig,
    port: &str,
    method: &pancetta_config::rig::PttMethod,
) -> Option<String> {
    let mut candidate = live.clone();
    candidate.interface.port = port.to_string();
    candidate.ptt.method = method.clone();
    candidate.ptt.refusal(&candidate.interface)
}

#[cfg(test)]
mod pan387_tests {
    use super::*;

    #[test]
    fn tui_ui_config_carries_the_configured_theme() {
        let record = crate::coordinator::session_state::SessionRecord::default();
        let mut ui = pancetta_config::ui::UiConfig::default();
        assert_eq!(
            tui_ui_config(&ui, &record).theme,
            pancetta_tui::ThemeName::Dark
        );
        ui.theme = "light".to_string();
        assert_eq!(
            tui_ui_config(&ui, &record).theme,
            pancetta_tui::ThemeName::Light
        );
        ui.accessibility.high_contrast = true;
        assert_eq!(
            tui_ui_config(&ui, &record).theme,
            pancetta_tui::ThemeName::HighContrast
        );
        assert!(tui_ui_config(&ui, &record).show_coordinates);
    }
}

#[cfg(test)]
mod pan351_tests {
    use super::*;
    #[test]
    fn pan351_relay_preserves_status_level() {
        for expected in [
            pancetta_core::DiagnosticLevel::Info,
            pancetta_core::DiagnosticLevel::Warn,
            pancetta_core::DiagnosticLevel::Error,
        ] {
            let bus = MessageType::StatusUpdate {
                text: "feedback".into(),
                level: expected,
            };
            let MessageType::StatusUpdate { text, level } = bus else {
                unreachable!()
            };
            let message = relayed_status("Qso".into(), text, level);
            let pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component,
                status,
                level,
            } = message
            else {
                panic!("wrong TUI variant")
            };
            assert_eq!(component, "Qso");
            assert_eq!(status, "feedback");
            assert_eq!(level, expected);
        }
        let pancetta_tui::tui_runner::TuiMessage::StatusUpdate { level, .. } =
            gain_status("refusal".into(), pancetta_core::DiagnosticLevel::Warn)
        else {
            panic!("wrong variant")
        };
        assert_eq!(level, pancetta_core::DiagnosticLevel::Warn);
    }
}

#[cfg(test)]
mod tui_relay_tests {
    /// PAN-291 AC10: TX meter bus messages become their TUI messages
    /// unchanged; other rig-control messages are not TX meter messages.
    #[test]
    fn tx_meter_messages_relay_to_the_tui() {
        use crate::message_bus::RigControlMessage;
        use pancetta_core::tx_meter::{ForwardPower, TxMeterCapability, TxMeterReading};
        use pancetta_tui::tui_runner::TuiMessage;
        let reading = TxMeterReading {
            forward_power: Some(ForwardPower::Watts(48.0)),
            alc: Some(0.8),
        };
        assert!(matches!(
            super::tx_meter_tui_message(&RigControlMessage::TxMeterResponse(reading)),
            Some(TuiMessage::TxMeterUpdate(r)) if r == reading
        ));
        let capability = TxMeterCapability {
            forward_power: true,
            alc: true,
            alc_limit: Some(0.5),
        };
        assert!(matches!(
            super::tx_meter_tui_message(&RigControlMessage::TxMeterCapability(capability)),
            Some(TuiMessage::TxMeterCapability(c)) if c == capability
        ));
        assert!(
            super::tx_meter_tui_message(&RigControlMessage::SwrResponse { swr: 1.5 }).is_none()
        );
    }

    /// PAN-330 AC1: the TUI relay's directed flag recognizes prefix/suffix
    /// portable calls, mixed case and resolved hash renders, and rejects
    /// absent, empty, whitespace-only, unresolved-hash and wrong-call
    /// destinations — exercised through the relay's own output conversion
    /// (`decoded_view_for_relay`, the exact production path the relay
    /// thread runs), not just the core matcher.
    #[test]
    fn directed_decode_table() {
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        let scorer = pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(lookup.clone()),
        );
        let view = |to: Option<&str>| {
            let ft8 = pancetta_ft8::Ft8Message {
                from_callsign: Some("DL1ABC".into()),
                to_callsign: to.map(str::to_string),
                ..Default::default()
            };
            let mut message = pancetta_ft8::DecodedMessage::new(ft8, -10.0, 0.0, 1000.0, 0.0);
            message.text = match to {
                Some(t) => format!("{t} DL1ABC -10"),
                None => "DL1ABC -10".into(),
            };
            let relayed = crate::coordinator::pipeline::RelayedDecode {
                message,
                dial_hz: 14_074_000,
                origin: crate::coordinator::pipeline::DecodeOrigin::Native,
            };
            let mut last_grids = super::RelayCache::default();
            let mut last_rank_inputs = super::RelayCache::default();
            super::decoded_view_for_relay(
                &relayed,
                &mut super::RelayDecodeCtx {
                    last_grids: &mut last_grids,
                    last_rank_inputs: &mut last_rank_inputs,
                    station_coords: None,
                    lookup: &lookup,
                    scorer: &scorer,
                    our_callsign: "K5ARH",
                    protocol_mode: 0,
                },
            )
        };
        // The ticket's headline: `EA8/K5ARH DL1ABC -10` is directed at us.
        assert!(view(Some("EA8/K5ARH")).is_directed_at_us);
        assert!(view(Some("K5ARH/P")).is_directed_at_us);
        assert!(view(Some("K5ARH/M")).is_directed_at_us);
        assert!(view(Some("k5arh")).is_directed_at_us);
        assert!(view(Some("<K5ARH>")).is_directed_at_us); // resolved hash render
        assert!(view(Some("K5ARH")).is_directed_at_us); // plain reply to our CQ
                                                        // Not directed at us.
        assert!(!view(Some("EA8/K5ARG")).is_directed_at_us);
        assert!(!view(Some("DL1ABC")).is_directed_at_us);
        assert!(!view(Some("<...>")).is_directed_at_us); // unresolved hash placeholder
        assert!(!view(None).is_directed_at_us);
        assert!(!view(Some("")).is_directed_at_us);
        assert!(!view(Some("   ")).is_directed_at_us);
        // The conversion is the relay's own output: the frame's fields reach
        // the view unchanged alongside the flag.
        let v = view(Some("EA8/K5ARH"));
        assert_eq!(v.call_sign.as_deref(), Some("DL1ABC"));
        assert_eq!(v.message, "EA8/K5ARH DL1ABC -10");
        assert_eq!(v.frequency, 14.074);
        assert_eq!(v.snr, -10);
        assert!(!v.worked_before);
    }

    #[test]
    fn cluster_spot_relay_preserves_metadata() {
        // PAN-345: frequency (Hz), mode and band reach the TUI unchanged,
        // including CW and unknown values.
        for (mode, band) in [
            (
                Some(pancetta_core::Mode::FT8),
                Some(pancetta_core::Band::Band20m),
            ),
            (
                Some(pancetta_core::Mode::CW),
                Some(pancetta_core::Band::Band20m),
            ),
            (None, None),
        ] {
            let msg = super::cluster_spot_tui_message(super::ClusterSpotRelay {
                callsign: "JA1XYZ".to_string(),
                frequency: 14_074_000,
                mode,
                band,
                spotter: "W1ABC".to_string(),
                worked_before: true,
                needed: true,
                atno: false,
                band_needed: true,
            });
            match msg {
                pancetta_tui::tui_runner::TuiMessage::DxSpot {
                    callsign,
                    frequency,
                    mode: got_mode,
                    band: got_band,
                    spotter,
                    worked_before,
                    needed,
                    atno,
                    band_needed,
                } => {
                    assert_eq!(callsign, "JA1XYZ");
                    assert_eq!(frequency, 14_074_000);
                    assert_eq!(got_mode, mode);
                    assert_eq!(got_band, band);
                    assert_eq!(spotter, "W1ABC");
                    assert!(worked_before && needed && !atno && band_needed);
                }
                other => panic!("expected DxSpot, got {other:?}"),
            }
        }
    }

    #[test]
    fn needed_atno_for_reports_unknown_as_not_needed() {
        // PAN-93: no cqdx list loaded → not shown as needed, even though the
        // scorer's no-exclusions guess would call every station needed.
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        assert_eq!(
            super::needed_atno_for(&lookup, Some("JA1ABC")),
            (false, false)
        );
        lookup.update_needed_dxcc(std::collections::HashSet::from(["JA".to_owned()]));
        lookup.update_needed_atno(std::collections::HashSet::from(["JA".to_owned()]));
        assert_eq!(
            super::needed_atno_for(&lookup, Some("JA1ABC")),
            (true, true)
        );
        assert_eq!(
            super::needed_atno_for(&lookup, Some("DL1ABC")),
            (false, false)
        );
        assert_eq!(super::needed_atno_for(&lookup, None), (false, false));
    }

    #[tokio::test]
    async fn needed_atno_for_uses_the_local_logbook() {
        let (_tmp, lookup) = crate::priority_evaluator::test_support::seeded_lookup(
            &crate::priority_evaluator::test_support::adif(&[("JA1ABC", "FT8", 14.074, "")]),
            "K5ARH",
        )
        .await;
        lookup.set_need_lists_loading();
        lookup.mark_need_lists_unavailable("connection refused", true);
        assert_eq!(
            super::needed_atno_for(&lookup, Some("ZL1ABC")),
            (true, true)
        );
        assert_eq!(
            super::needed_atno_for(&lookup, Some("JA1XYZ")),
            (false, false)
        );
        // The wire's cqdx-only answer is unchanged.
        assert_eq!(lookup.display_needed_atno("ZL1ABC"), (false, false));
    }

    #[tokio::test]
    async fn gridless_decodes_keep_grid_rank_but_refresh_live_history() {
        use pancetta_qso::priority::WorkedStationLookup;
        use pancetta_tui::{app::App, Config, DecodedMessageView};

        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        lookup.update_needed_dxcc(std::collections::HashSet::from(["DL".to_owned()]));
        // The entity is already worked, but FN42 is still new on this band.
        lookup.record_worked("W1XYZ", "20M");
        let scorer = pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(lookup.clone()),
        );
        let mut app = App::new(Config::default(), None).await.unwrap();
        let mut last_grids = super::RelayCache::default();
        for worked_grid in [false, true] {
            if worked_grid {
                lookup.record_worked_grid("FN42", "20M");
                lookup.record_failure("K1ABC");
            }
            let frames = if worked_grid {
                vec![("W1XYZ K1ABC -10", None)]
            } else {
                vec![
                    ("CQ K1ABC FN42", Some("FN42")),
                    ("W1XYZ K1ABC -10", None),
                    ("W1XYZ K1ABC R-10", None),
                    ("W1XYZ K1ABC RRR", None),
                    ("W1XYZ K1ABC RR73", None),
                    ("W1XYZ K1ABC 73", None),
                ]
            };
            for (text, grid) in frames {
                let grid = super::display_grid(&mut last_grids, Some("K1ABC"), grid, 14.074, false);
                let (priority_score, priority_factors) =
                    super::display_rank(&scorer, Some("K1ABC"), grid.as_deref(), -10.0, 14.074);
                app.add_decoded_message(DecodedMessageView {
                    timestamp: UtcTimestamp::now(),
                    frequency: 14.074,
                    mode: "FT8".into(),
                    snr: -10,
                    delta_time: 0.0,
                    delta_freq: 1500.0,
                    call_sign: Some("K1ABC".into()),
                    grid_square: grid,
                    message: text.into(),
                    distance: None,
                    bearing: None,
                    slot_parity: None,
                    is_directed_at_us: false,
                    worked_before: lookup.is_duplicate("K1ABC", 14_074_000.0),
                    needed: lookup.is_needed_dxcc("K1ABC"),
                    atno: lookup.is_atno("K1ABC"),
                    band_needed: lookup.is_dxcc_needed_on_band("K1ABC", 14_074_000.0),
                    priority_score,
                    priority_factors,
                    is_own_tx: false,
                    external: false,
                })
                .await
                .unwrap();
                let row = &app.dx_stations["K1ABC"];
                assert_eq!(row.grid_square.as_deref(), Some("FN42"));
                let factors = row.local_rank.unwrap().factors.unwrap();
                assert_eq!(factors.grid_new_on_band, !worked_grid, "{text}");
                assert_eq!(factors.recent_failure, worked_grid, "{text}");
                assert_eq!(
                    pancetta_qso::priority::PriorityTier::from_display_u32(row.priority_score),
                    if worked_grid {
                        pancetta_qso::priority::PriorityTier::Standard
                    } else {
                        pancetta_qso::priority::PriorityTier::PerBandGridNew
                    }
                );
                let reason =
                    pancetta_tui::dx_reason::reason_for(row, None, UtcTimestamp::now()).summary();
                assert_eq!(reason.contains("grid FN42 may be new"), !worked_grid);
                assert_eq!(reason.contains("QSO failed this session"), worked_grid);
            }
        }
        // Never borrow another station's or another band's grid. A new
        // grid-bearing frame replaces the remembered value for its own key.
        for (call, band) in [
            (Some("K2ABC"), 14.074),
            (Some("K1ABC"), 7.074),
            (None, 14.074),
        ] {
            assert_eq!(
                super::display_grid(&mut last_grids, call, None, band, false),
                None
            );
        }
        assert_eq!(
            super::display_grid(&mut last_grids, Some("K1ABC"), Some("FN43"), 14.074, false)
                .as_deref(),
            Some("FN43")
        );
        assert_eq!(
            super::display_grid(&mut last_grids, Some("K1ABC"), None, 14.074, false).as_deref(),
            Some("FN43")
        );
    }

    #[test]
    fn relay_cache_expires_and_caps_entries() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let mut cache = super::RelayCache::new(Duration::from_secs(60), 3);
        cache.insert_at("K1ABC".to_owned(), 1, start);
        assert_eq!(cache.get_at(&"K1ABC".to_owned(), start), Some(&1));
        // Past the TTL an entry reads as gone even before it is pruned.
        let late = start + Duration::from_secs(61);
        assert_eq!(cache.get_at(&"K1ABC".to_owned(), late), None);

        // Going over the cap prunes expired entries first...
        for (i, call) in ["K2ABC", "K3ABC", "K4ABC"].into_iter().enumerate() {
            cache.insert_at(call.to_owned(), i, late);
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get_at(&"K1ABC".to_owned(), start), None);

        // ...then the oldest live ones.
        let later = late + Duration::from_secs(1);
        cache.insert_at("K5ABC".to_owned(), 5, later);
        cache.insert_at("K6ABC".to_owned(), 6, later);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get_at(&"K5ABC".to_owned(), later), Some(&5));
        assert_eq!(cache.get_at(&"K6ABC".to_owned(), later), Some(&6));
    }

    // ---- PAN-316: blocking relay driver, backpressure, bounded state --

    use std::sync::atomic::Ordering as AtomicOrdering;

    /// External bound for every driver-thread join in these tests: the
    /// real 2 s health period must surface shutdown without any help, so
    /// 3 s is generous. Never an unconditional join.
    const DRIVER_JOIN_TIMEOUT: Duration = Duration::from_secs(3);

    fn wait_until(what: &str, deadline: Duration, mut cond: impl FnMut() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(start.elapsed() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn marker_decode(i: usize) -> crate::coordinator::pipeline::RelayedDecode {
        let ft8 = pancetta_ft8::Ft8Message {
            from_callsign: Some("K1ABC".into()),
            to_callsign: None,
            ..Default::default()
        };
        let mut message = pancetta_ft8::DecodedMessage::new(ft8, -10.0, 0.0, 1000.0, 0.0);
        message.text = format!("d:{i}");
        crate::coordinator::pipeline::RelayedDecode {
            message,
            dial_hz: 14_074_000,
            origin: crate::coordinator::pipeline::DecodeOrigin::Native,
        }
    }

    fn marker_bus(i: usize) -> ComponentMessage {
        ComponentMessage::new(
            ComponentId::Qso,
            ComponentId::Tui,
            MessageType::StatusUpdate {
                text: format!("b:{i}"),
                level: pancetta_core::DiagnosticLevel::Info,
            },
            Instant::now(),
        )
    }

    /// Counting host for driver tests: records every callback and shapes
    /// its output exactly like the production relay — reliable events via
    /// blocking `send` on the unbounded shared output, low-value samples
    /// through the production `admit_tui_sample` admission path.
    struct CountingRelayHost {
        shutdown_flag: Arc<AtomicBool>,
        out: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>,
        decodes: Arc<AtomicU64>,
        bus: Arc<AtomicU64>,
        waterfalls: Arc<AtomicU64>,
        audio: Arc<AtomicU64>,
        health: Arc<AtomicU64>,
        deadlines: Arc<AtomicU64>,
        sample_drops: SampleDropCounters,
        /// Simulates an outstanding receive-gain save: its install
        /// instant and whether it already expired.
        gain_pending_since: Option<Instant>,
        gain_expired: Arc<AtomicBool>,
        gain_completed: Arc<AtomicBool>,
        pending_gain_save: Arc<std::sync::Mutex<Option<(u64, Instant, u64)>>>,
    }

    impl CountingRelayHost {
        fn new(out: crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>) -> Self {
            Self {
                shutdown_flag: Arc::new(AtomicBool::new(false)),
                out,
                decodes: Arc::new(AtomicU64::new(0)),
                bus: Arc::new(AtomicU64::new(0)),
                waterfalls: Arc::new(AtomicU64::new(0)),
                audio: Arc::new(AtomicU64::new(0)),
                health: Arc::new(AtomicU64::new(0)),
                deadlines: Arc::new(AtomicU64::new(0)),
                sample_drops: SampleDropCounters::default(),
                gain_pending_since: None,
                gain_expired: Arc::new(AtomicBool::new(false)),
                gain_completed: Arc::new(AtomicBool::new(false)),
                pending_gain_save: Arc::new(std::sync::Mutex::new(None)),
            }
        }

        /// Install a pending gain save that is `age` old, driving the
        /// production deadline rule.
        fn install_gain_save(&mut self, age: Duration) {
            self.gain_pending_since = Some(Instant::now() - age);
        }
    }

    impl super::RelayDriverHost for CountingRelayHost {
        fn shutdown(&self) -> bool {
            self.shutdown_flag.load(AtomicOrdering::Acquire)
        }

        fn gain_save_deadline(&mut self) -> Option<Instant> {
            self.gain_pending_since
                .map(|since| since + super::GAIN_SAVE_TIMEOUT)
        }

        fn on_deadline(&mut self) -> super::RelayFlow {
            self.deadlines.fetch_add(1, AtomicOrdering::Relaxed);
            if let Some(since) = self.gain_pending_since {
                // The production expiry rule.
                if super::gain_save_expired(&(14_074_000, since, 1), Instant::now()) {
                    self.gain_pending_since = None;
                    self.gain_expired.store(true, AtomicOrdering::Release);
                    let _ = self.out.send(status_marker("gain:timed-out"));
                }
            }
            super::RelayFlow::Continue
        }

        fn on_decode(
            &mut self,
            relayed: crate::coordinator::pipeline::RelayedDecode,
        ) -> super::RelayFlow {
            self.decodes.fetch_add(1, AtomicOrdering::Relaxed);
            let _ = self.out.send(status_marker(&relayed.message.text));
            super::RelayFlow::Continue
        }

        fn on_bus(&mut self, message: ComponentMessage) -> super::RelayFlow {
            self.bus.fetch_add(1, AtomicOrdering::Relaxed);
            // The production gain path: a matching response completes the
            // pending request via the real matcher.
            if let MessageType::RigControl(
                crate::message_bus::RigControlMessage::ReceiveGainResponse {
                    frequency,
                    request_id,
                    ..
                },
            ) = message.message_type
            {
                if super::take_pending_gain_save(&self.pending_gain_save, frequency, request_id) {
                    self.gain_pending_since = None;
                    self.gain_completed.store(true, AtomicOrdering::Release);
                }
            }
            if let MessageType::StatusUpdate { text, .. } = message.message_type {
                let _ = self.out.send(status_marker(&text));
            }
            super::RelayFlow::Continue
        }

        fn on_waterfall(&mut self, rows: Vec<Vec<f32>>) -> super::RelayFlow {
            self.waterfalls.fetch_add(1, AtomicOrdering::Relaxed);
            match super::admit_tui_sample(
                &self.out,
                super::SampleKind::Waterfall,
                pancetta_tui::tui_runner::TuiMessage::WaterfallUpdate { rows },
                &mut self.sample_drops,
            ) {
                super::SampleAdmission::OutputDisconnected => super::RelayFlow::Stop,
                _ => super::RelayFlow::Continue,
            }
        }

        fn on_audio(&mut self, level: f32) -> super::RelayFlow {
            self.audio.fetch_add(1, AtomicOrdering::Relaxed);
            match super::admit_tui_sample(
                &self.out,
                super::SampleKind::AudioLevel,
                pancetta_tui::tui_runner::TuiMessage::AudioLevel { level },
                &mut self.sample_drops,
            ) {
                super::SampleAdmission::OutputDisconnected => super::RelayFlow::Stop,
                _ => super::RelayFlow::Continue,
            }
        }

        fn on_health_tick(&mut self) -> super::RelayFlow {
            self.health.fetch_add(1, AtomicOrdering::Relaxed);
            let _ = self.out.send(status_marker("health"));
            super::RelayFlow::Continue
        }
    }

    fn status_marker(text: &str) -> pancetta_tui::tui_runner::TuiMessage {
        pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
            component: "relay-test".to_string(),
            status: text.to_string(),
            level: pancetta_core::DiagnosticLevel::Info,
        }
    }

    fn marker_text(message: &pancetta_tui::tui_runner::TuiMessage) -> Option<&str> {
        match message {
            pancetta_tui::tui_runner::TuiMessage::StatusUpdate { status, .. } => Some(status),
            _ => None,
        }
    }

    /// Run the production driver + host on a background thread. The
    /// completion channel enforces the external join timeout.
    fn spawn_driver(
        driver: super::RelayDriver,
        mut host: CountingRelayHost,
    ) -> crossbeam_channel::Receiver<super::RelayDriverStats> {
        let (done_tx, done_rx) = crossbeam_channel::bounded::<super::RelayDriverStats>(1);
        std::thread::spawn(move || {
            let mut driver = driver;
            while driver.step(&mut host) {}
            let _ = done_tx.send(driver.stats);
        });
        done_rx
    }

    /// Wake the parked driver for teardown: set shutdown and nudge one
    /// live input so the test's own wait is not what the deadline
    /// accounting has to cover.
    fn teardown(
        done_rx: &crossbeam_channel::Receiver<super::RelayDriverStats>,
    ) -> super::RelayDriverStats {
        done_rx
            .recv_timeout(DRIVER_JOIN_TIMEOUT)
            .expect("relay did not stop within the 3 s join timeout")
    }

    #[test]
    fn relay_idle_waits_for_health_ticks() {
        let (out_tx, _out_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(out_tx);
        let shutdown = host.shutdown_flag.clone();
        let (decode_tx, decode_rx) =
            crossbeam_channel::bounded::<crate::coordinator::pipeline::RelayedDecode>(8);
        let (bus_tx, bus_rx) = crossbeam_channel::bounded::<ComponentMessage>(8);
        let (wf_tx, wf_rx) = crossbeam_channel::bounded::<Vec<Vec<f32>>>(8);
        let (au_tx, au_rx) = crossbeam_channel::bounded::<f32>(8);
        let driver = super::RelayDriver::new(
            Duration::from_secs(2),
            Some(decode_rx),
            Some(bus_rx),
            Some(wf_rx),
            Some(au_rx),
        );
        let done = spawn_driver(driver, host);
        // All senders stay connected and silent for 5 s: the only
        // wakeups allowed are the health deadlines at 2 s and 4 s.
        std::thread::sleep(Duration::from_secs(5));
        shutdown.store(true, AtomicOrdering::Release);
        // Final teardown wake so the join timeout is not what proves
        // shutdown detection (that is the other test's job).
        let _ = decode_tx.send(marker_decode(999));
        let stats = teardown(&done);
        // Exactly the two health deadlines fired, each once.
        assert_eq!(stats.health_ticks, 2);
        assert_eq!(stats.timeout_wakes, 2);
        // The only input wake is the test's own teardown nudge (excluded
        // from the idle accounting above). The old 10 ms poll cadence
        // woke ~496 times in the same window.
        assert_eq!(stats.input_wakes, 1);
        assert_eq!(stats.wait_returns, 3);
        drop((bus_tx, wf_tx, au_tx));
    }

    #[test]
    fn relay_input_wakes_before_health_deadline() {
        let (out_tx, out_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(out_tx);
        let shutdown = host.shutdown_flag.clone();
        let (decode_tx, decode_rx) =
            crossbeam_channel::bounded::<crate::coordinator::pipeline::RelayedDecode>(8);
        let driver =
            super::RelayDriver::new(Duration::from_secs(2), Some(decode_rx), None, None, None);
        let done = spawn_driver(driver, host);
        // Work arriving between ticks is serviced without waiting for
        // the next health deadline.
        std::thread::sleep(Duration::from_millis(200));
        decode_tx.send(marker_decode(7)).unwrap();
        let got = crossbeam_channel::select! {
            recv(out_rx) -> msg => msg.ok(),
            default(Duration::from_millis(1500)) => None,
        };
        assert_eq!(
            got.as_ref().and_then(marker_text),
            Some("d:7"),
            "input work must be serviced without waiting for a health tick"
        );
        shutdown.store(true, AtomicOrdering::Release);
        drop(decode_tx);
        let stats = teardown(&done);
        assert!(stats.input_wakes >= 1);
    }

    #[test]
    fn relay_low_value_updates_drop_and_count_at_pressure_limit() {
        use super::{
            admit_tui_sample, SampleAdmission, SampleDropCounters, SampleKind,
            TUI_SAMPLE_QUEUE_LIMIT,
        };
        use pancetta_tui::tui_runner::TuiMessage;

        let (tx, rx) = crossbeam_channel::unbounded::<TuiMessage>();
        let mut drops = SampleDropCounters::default();
        // Fill the shared output to the pressure limit with reliable
        // events, as a busy stalled-TUI window would.
        for i in 0..TUI_SAMPLE_QUEUE_LIMIT {
            tx.send(status_marker(&format!("r:{i}"))).unwrap();
        }
        assert_eq!(tx.len(), TUI_SAMPLE_QUEUE_LIMIT);
        // At the limit: waterfall and audio samples are dropped, each
        // counted by its own counter, and the queue length does not move.
        assert_eq!(
            admit_tui_sample(
                &tx,
                SampleKind::Waterfall,
                TuiMessage::WaterfallUpdate {
                    rows: vec![vec![0.0]]
                },
                &mut drops
            ),
            SampleAdmission::Dropped
        );
        assert_eq!(
            admit_tui_sample(
                &tx,
                SampleKind::AudioLevel,
                TuiMessage::AudioLevel { level: 0.5 },
                &mut drops
            ),
            SampleAdmission::Dropped
        );
        assert_eq!(drops.dropped(SampleKind::Waterfall), 1);
        assert_eq!(drops.dropped(SampleKind::AudioLevel), 1);
        assert_eq!(tx.len(), TUI_SAMPLE_QUEUE_LIMIT);
        // Below the limit: admitted without touching the counters.
        rx.recv().unwrap();
        assert_eq!(
            admit_tui_sample(
                &tx,
                SampleKind::Waterfall,
                TuiMessage::WaterfallUpdate {
                    rows: vec![vec![0.0]]
                },
                &mut drops
            ),
            SampleAdmission::Admitted
        );
        assert_eq!(drops.dropped(SampleKind::Waterfall), 1);
        assert_eq!(tx.len(), TUI_SAMPLE_QUEUE_LIMIT);
        // A gone output is reported as a disconnection, never counted as
        // a pressure drop.
        let (dead_tx, dead_rx) = crossbeam_channel::unbounded::<TuiMessage>();
        drop(dead_rx);
        assert_eq!(
            admit_tui_sample(
                &dead_tx,
                SampleKind::Waterfall,
                TuiMessage::WaterfallUpdate {
                    rows: vec![vec![0.0]]
                },
                &mut drops
            ),
            SampleAdmission::OutputDisconnected
        );
        assert_eq!(drops.dropped(SampleKind::Waterfall), 1);
    }

    #[test]
    fn relay_stalled_tui_keeps_reliable_events_and_drains_bus() {
        const RELIABLE_PER_STREAM: usize = 600; // 1,200 reliable events total
        const SAMPLES_PER_KIND: usize = 1_200;

        // The production output shape: one unbounded shared channel whose
        // receiver stays CONNECTED but is not drained for the whole
        // 10 s stall window.
        let (out_tx, out_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(out_tx);
        let decodes = host.decodes.clone();
        let bus = host.bus.clone();
        let waterfalls = host.waterfalls.clone();
        let audio = host.audio.clone();
        let shutdown = host.shutdown_flag.clone();
        // Bounded upstream inputs: every send below only completes once
        // the relay has drained it — the barrier proving the bus side
        // kept draining while the TUI was stalled.
        let (decode_tx, decode_rx) =
            crossbeam_channel::bounded::<crate::coordinator::pipeline::RelayedDecode>(64);
        let (bus_tx, bus_rx) = crossbeam_channel::bounded::<ComponentMessage>(64);
        let (wf_tx, wf_rx) = crossbeam_channel::bounded::<Vec<Vec<f32>>>(64);
        let (au_tx, au_rx) = crossbeam_channel::bounded::<f32>(64);
        let driver = super::RelayDriver::new(
            Duration::from_secs(2),
            Some(decode_rx),
            Some(bus_rx),
            Some(wf_rx),
            Some(au_rx),
        );
        let done = spawn_driver(driver, host);

        let start = Instant::now();
        let feeder = std::thread::spawn(move || {
            for i in 0..RELIABLE_PER_STREAM {
                decode_tx.send(marker_decode(i)).unwrap();
                bus_tx.send(marker_bus(i)).unwrap();
            }
            for _ in 0..SAMPLES_PER_KIND {
                let _ = wf_tx.send(vec![vec![0.0]]);
                let _ = au_tx.send(0.5);
            }
        });

        // Bus barrier: all bounded input queues empty and every reliable
        // event handled while the TUI output was still undrained.
        wait_until(
            "relay drained the stalled inputs",
            Duration::from_secs(10),
            || {
                decodes.load(AtomicOrdering::Relaxed) == RELIABLE_PER_STREAM as u64
                    && bus.load(AtomicOrdering::Relaxed) == RELIABLE_PER_STREAM as u64
            },
        );
        // Keep the consumer stalled for the full 10 s ticket window.
        while start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }

        // Resume draining: every reliable event must be delivered once,
        // in per-stream FIFO enqueue order.
        let mut decode_seq = Vec::new();
        let mut bus_seq = Vec::new();
        let mut admitted_samples = 0usize;
        let drain_start = Instant::now();
        while decode_seq.len() < RELIABLE_PER_STREAM || bus_seq.len() < RELIABLE_PER_STREAM {
            assert!(
                drain_start.elapsed() < Duration::from_secs(5),
                "reliable backlog did not drain after consumption resumed (d={}, b={})",
                decode_seq.len(),
                bus_seq.len()
            );
            let Ok(message) = out_rx.recv_timeout(Duration::from_millis(500)) else {
                break;
            };
            match &message {
                pancetta_tui::tui_runner::TuiMessage::StatusUpdate { status, .. } => {
                    if let Some(rest) = status.strip_prefix("d:") {
                        decode_seq.push(rest.parse::<usize>().unwrap());
                    } else if let Some(rest) = status.strip_prefix("b:") {
                        bus_seq.push(rest.parse::<usize>().unwrap());
                    }
                }
                pancetta_tui::tui_runner::TuiMessage::WaterfallUpdate { .. }
                | pancetta_tui::tui_runner::TuiMessage::AudioLevel { .. } => {
                    admitted_samples += 1;
                }
                _ => {}
            }
        }
        feeder.join().expect("feeder panicked");
        assert_eq!(decode_seq, (0..RELIABLE_PER_STREAM).collect::<Vec<_>>());
        assert_eq!(bus_seq, (0..RELIABLE_PER_STREAM).collect::<Vec<_>>());

        // Low-value admissions stopped at the pressure limit and every
        // rejected sample incremented its own counter.
        let handled_waterfalls = waterfalls.load(AtomicOrdering::Relaxed) as usize;
        let handled_audio = audio.load(AtomicOrdering::Relaxed) as usize;
        assert_eq!(handled_waterfalls, SAMPLES_PER_KIND);
        assert_eq!(handled_audio, SAMPLES_PER_KIND);
        assert_eq!(
            admitted_samples, 0,
            "with >1,000 reliable events queued, every sample must be dropped"
        );

        shutdown.store(true, AtomicOrdering::Release);
        let _ = teardown(&done);
    }

    #[test]
    fn relay_disconnected_inputs_do_not_spin() {
        let (out_tx, _out_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(out_tx);
        let audio_handled = host.audio.clone();
        let shutdown = host.shutdown_flag.clone();
        let (decode_tx, decode_rx) =
            crossbeam_channel::bounded::<crate::coordinator::pipeline::RelayedDecode>(8);
        let (bus_tx, bus_rx) = crossbeam_channel::bounded::<ComponentMessage>(8);
        let (wf_tx, wf_rx) = crossbeam_channel::bounded::<Vec<Vec<f32>>>(8);
        let (au_tx, au_rx) = crossbeam_channel::bounded::<f32>(8);
        let driver = super::RelayDriver::new(
            Duration::from_secs(2),
            Some(decode_rx),
            Some(bus_rx),
            Some(wf_rx),
            Some(au_rx),
        );
        let done = spawn_driver(driver, host);
        // Disconnect three inputs: each retires once, then the wait set
        // is quiet — no spin.
        std::thread::sleep(Duration::from_millis(100));
        drop(decode_tx);
        drop(bus_tx);
        drop(wf_tx);
        std::thread::sleep(Duration::from_millis(200));
        // The remaining input is still serviceable.
        au_tx.send(0.25).unwrap();
        wait_until(
            "audio serviced after the other inputs retired",
            Duration::from_secs(2),
            || audio_handled.load(AtomicOrdering::Relaxed) >= 1,
        );
        std::thread::sleep(Duration::from_millis(400));
        shutdown.store(true, AtomicOrdering::Release);
        let _ = au_tx.send(0.5); // teardown nudge on the one live input
        let stats = teardown(&done);
        // One blocking wake for the disconnect burst (the bounded batch
        // drain retires the rest without another blocking wait), one for
        // the audio sample, one for the teardown nudge. A spin loop (the
        // removed 10 ms poll, or a disconnected receiver treated as
        // always-ready) would produce 100+ wakes in this window.
        assert!(
            stats.wait_returns <= 8,
            "disconnected inputs must not spin the loop: {stats:?}"
        );
        // Separate producer drops may race the driver's next select.
        // At most three disconnects, the audio sample and teardown wake.
        assert!(stats.input_wakes <= 5, "{stats:?}");
    }

    #[test]
    fn relay_shutdown_does_not_depend_on_tui_drain() {
        // With every input already retired, a deadline still bounds
        // shutdown and the driver does not spin on disconnected inputs.
        let (empty_tx, _empty_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(empty_tx);
        let shutdown = host.shutdown_flag.clone();
        let driver = super::RelayDriver::new(Duration::from_secs(2), None, None, None, None);
        let done = spawn_driver(driver, host);
        std::thread::sleep(Duration::from_millis(100));
        shutdown.store(true, AtomicOrdering::Release);
        let stats = teardown(&done);
        assert_eq!(stats.wait_returns, 1);
        assert_eq!(stats.timeout_wakes, 1);

        let (out_tx, out_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(out_tx);
        // The health tick forwards to a consumer that never drains — the
        // loop must still notice shutdown and exit.
        let shutdown = host.shutdown_flag.clone();
        let (decode_tx, decode_rx) =
            crossbeam_channel::bounded::<crate::coordinator::pipeline::RelayedDecode>(8);
        let (bus_tx, bus_rx) = crossbeam_channel::bounded::<ComponentMessage>(8);
        let (wf_tx, wf_rx) = crossbeam_channel::bounded::<Vec<Vec<f32>>>(8);
        let (au_tx, au_rx) = crossbeam_channel::bounded::<f32>(8);
        let driver = super::RelayDriver::new(
            Duration::from_secs(2),
            Some(decode_rx),
            Some(bus_rx),
            Some(wf_rx),
            Some(au_rx),
        );
        let done = spawn_driver(driver, host);
        std::thread::sleep(Duration::from_millis(300));
        shutdown.store(true, AtomicOrdering::Release);
        // No teardown nudge: every input stays connected and silent, so
        // only the 2 s health deadline can surface the flag.
        let stats = teardown(&done);
        assert!(
            stats.timeout_wakes >= 1,
            "the 2 s health deadline, not a consumer, bounded shutdown detection"
        );
        drop((decode_tx, bus_tx, wf_tx, au_tx, out_rx));
    }

    #[test]
    fn relay_busy_inputs_do_not_starve_health() {
        // Inject monotonic time to verify cadence and skip missed ticks
        // without shifting the schedule to the end of message handling.
        let mut clock = super::RelayDriver::new(Duration::from_secs(2), None, None, None, None);
        let deadline = clock.next_health;
        clock.advance_health_deadline(deadline + Duration::from_millis(500));
        assert_eq!(clock.next_health, deadline + Duration::from_secs(2));
        clock.advance_health_deadline(deadline + Duration::from_millis(6_500));
        assert_eq!(clock.next_health, deadline + Duration::from_secs(8));

        let (out_tx, _out_rx) = crossbeam_channel::unbounded();
        let host = CountingRelayHost::new(out_tx);
        let waterfalls = host.waterfalls.clone();
        let shutdown = host.shutdown_flag.clone();
        let (wf_tx, wf_rx) = crossbeam_channel::bounded::<Vec<Vec<f32>>>(8);
        let driver = super::RelayDriver::new(Duration::from_secs(2), None, None, Some(wf_rx), None);
        let done = spawn_driver(driver, host);
        // Continuous waterfall load for ~4.3 s: health must still fire on
        // its 2 s schedule (deadlines at 2 s and 4 s).
        let feeder = std::thread::spawn(move || {
            let started = Instant::now();
            let mut i = 0usize;
            while started.elapsed() < Duration::from_millis(4_300) {
                let _ = wf_tx.send(vec![vec![i as f32]]);
                i += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
            i
        });
        std::thread::sleep(Duration::from_millis(4_400));
        shutdown.store(true, AtomicOrdering::Release);
        let sent = feeder.join().unwrap();
        let stats = teardown(&done);
        assert_eq!(stats.health_ticks, 2);
        let handled = waterfalls.load(AtomicOrdering::Relaxed) as usize;
        assert!(handled + 10 >= sent, "handled {handled} of ~{sent} samples");
    }

    #[test]
    fn relay_gain_save_timeout_without_bus_traffic() {
        // Exact deadline rule with injected monotonic time: the request
        // dies at precisely its absolute 10 s deadline, not before.
        let t0 = Instant::now();
        let pending = (14_074_000u64, t0, 1u64);
        assert!(!super::gain_save_expired(
            &pending,
            t0 + Duration::from_millis(9_999)
        ));
        assert!(super::gain_save_expired(
            &pending,
            t0 + super::GAIN_SAVE_TIMEOUT
        ));

        // Real driver: with no bus traffic at all, the relay wakes at the
        // gain deadline (not the 2 s health deadline) and expires it.
        let (out_tx, _out_rx) = crossbeam_channel::unbounded();
        let mut host = CountingRelayHost::new(out_tx);
        host.install_gain_save(super::GAIN_SAVE_TIMEOUT - Duration::from_millis(300));
        let gain_expired = host.gain_expired.clone();
        let shutdown = host.shutdown_flag.clone();
        let (decode_tx, decode_rx) =
            crossbeam_channel::bounded::<crate::coordinator::pipeline::RelayedDecode>(8);
        let driver =
            super::RelayDriver::new(Duration::from_secs(2), Some(decode_rx), None, None, None);
        let done = spawn_driver(driver, host);
        wait_until(
            "gain save expired at its deadline without bus traffic",
            Duration::from_secs(2),
            || gain_expired.load(AtomicOrdering::Acquire),
        );
        shutdown.store(true, AtomicOrdering::Release);
        let _ = decode_tx.send(marker_decode(1));
        let stats = teardown(&done);
        assert!(
            stats.timeout_wakes >= 1,
            "a deadline pass, not a poll, did the waking"
        );
        assert!(
            stats.input_wakes <= 1,
            "no input work was needed to expire the request"
        );
    }

    #[test]
    fn relay_gain_response_before_deadline_does_not_timeout() {
        let (out_tx, _out_rx) = crossbeam_channel::unbounded();
        let mut host = CountingRelayHost::new(out_tx);
        // A fresh request: its 10 s deadline is far away.
        host.install_gain_save(Duration::from_millis(100));
        *host.pending_gain_save.lock().unwrap() = Some((14_074_000, Instant::now(), 42));
        let gain_expired = host.gain_expired.clone();
        let gain_completed = host.gain_completed.clone();
        let shutdown = host.shutdown_flag.clone();
        let (bus_tx, bus_rx) = crossbeam_channel::bounded::<ComponentMessage>(8);
        let driver =
            super::RelayDriver::new(Duration::from_secs(2), None, Some(bus_rx), None, None);
        let done = spawn_driver(driver, host);
        // The rig answers well before the deadline: the response is a bus
        // message, serviced by a channel wake — not by any timeout.
        std::thread::sleep(Duration::from_millis(200));
        bus_tx
            .send(ComponentMessage::new(
                ComponentId::Hamlib,
                ComponentId::Tui,
                MessageType::RigControl(
                    crate::message_bus::RigControlMessage::ReceiveGainResponse {
                        frequency: 14_074_000,
                        request_id: 42,
                        preamp_db: 10,
                        att_db: 0,
                    },
                ),
                Instant::now(),
            ))
            .unwrap();
        wait_until(
            "matching gain response completed the request",
            Duration::from_secs(2),
            || gain_completed.load(AtomicOrdering::Acquire),
        );
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !gain_expired.load(AtomicOrdering::Acquire),
            "a response received before expiry must not time out"
        );
        shutdown.store(true, AtomicOrdering::Release);
        let _ = bus_tx.send(marker_bus(999));
        let stats = teardown(&done);
        assert!(
            stats.timeout_wakes <= 1,
            "no deadline pass was needed to complete the request"
        );
        assert!(
            stats.input_wakes >= 1,
            "a channel wake serviced the response"
        );
    }

    #[test]
    fn relay_station_states_expire_cap_and_resend_changes() {
        use super::station_state_message;

        let start = Instant::now();
        let mut sent_states = super::RelayCache::new(Duration::from_secs(3_600), 3);

        let station_state = |message: pancetta_tui::tui_runner::TuiMessage| match message {
            pancetta_tui::tui_runner::TuiMessage::StationState { callsign, state } => {
                (callsign, state)
            }
            other => panic!("expected StationState, got {other:?}"),
        };

        // Initial state is forwarded, keyed uppercased.
        let (call, state) = station_state(
            station_state_message(&mut sent_states, "k1abc", "TX".into(), start).unwrap(),
        );
        assert_eq!((call.as_str(), state.as_str()), ("k1abc", "TX"));
        // Unchanged state is suppressed (same key, mixed case).
        assert!(station_state_message(
            &mut sent_states,
            "K1ABC",
            "TX".into(),
            start + Duration::from_secs(1)
        )
        .is_none());
        // A corrected state is forwarded immediately.
        let (call, state) = station_state(
            station_state_message(
                &mut sent_states,
                "K1ABC",
                "OK".into(),
                start + Duration::from_secs(2),
            )
            .unwrap(),
        );
        assert_eq!((call.as_str(), state.as_str()), ("K1ABC", "OK"));
        // Past the TTL an unchanged state is sent again (harmless resend,
        // consistent with the TUI's retained rows).
        assert!(
            station_state_message(
                &mut sent_states,
                "K1ABC",
                "OK".into(),
                start + Duration::from_secs(3_603)
            )
            .is_some(),
            "past the TTL an unchanged state is resent"
        );
        // Capacity eviction: pushing 3 newer keys past the cap evicts the
        // oldest, so that station's unchanged state is sent again.
        let later = start + Duration::from_secs(3_604);
        station_state_message(&mut sent_states, "K2ABC", "NY".into(), later).unwrap();
        station_state_message(&mut sent_states, "K3ABC", "WY".into(), later).unwrap();
        station_state_message(&mut sent_states, "K4ABC", "CA".into(), later).unwrap();
        assert!(station_state_message(
            &mut sent_states,
            "K1ABC",
            "OK".into(),
            later + Duration::from_secs(1)
        )
        .is_some());
        assert_eq!(sent_states.len(), 3, "the cache itself stays capped");

        // The production sites use the shared defaults: the 24 h TTL and
        // 4,096-entry cap the ticket names.
        assert_eq!(super::RELAY_CACHE_TTL, Duration::from_secs(24 * 60 * 60));
        assert_eq!(super::RELAY_CACHE_CAP, 4_096);
    }

    #[tokio::test]
    async fn qso_outcome_rescores_the_row_from_fresh_failure_history() {
        use pancetta_tui::{app::App, tui_runner::TuiMessage, Config, DecodedMessageView};

        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        let scorer = pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(lookup.clone()),
        );
        let mut app = App::new(Config::default(), None).await.unwrap();
        let (priority_score, priority_factors) =
            super::display_rank(&scorer, Some("K1ABC/P"), Some("FN42"), -3.0, 14.074);
        app.add_decoded_message(DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14.074,
            mode: "FT8".into(),
            snr: -3,
            delta_time: 0.0,
            delta_freq: 1500.0,
            call_sign: Some("K1ABC/P".into()),
            grid_square: Some("FN42".into()),
            message: "CQ K1ABC/P FN42".into(),
            distance: None,
            bearing: None,
            slot_parity: None,
            is_directed_at_us: false,
            worked_before: false,
            needed: false,
            atno: false,
            band_needed: false,
            priority_score,
            priority_factors,
            is_own_tx: false,
            external: false,
        })
        .await
        .unwrap();
        let before = app.dx_stations["K1ABC/P"].priority_score;
        let heard_at = app.dx_stations["K1ABC/P"].local_rank.unwrap().at;

        let mut last_inputs = super::RelayCache::default();
        last_inputs.insert(
            ("K1ABC/P".to_owned(), false),
            super::RankInputs {
                grid: Some("FN42".into()),
                snr_db: -3.0,
                dial_mhz: 14.074,
            },
        );
        // A QSO with a station never decoded here has no row to rescore.
        assert!(super::outcome_rank_refresh(&scorer, &last_inputs, "K2ABC").is_empty());

        // The QSO task records the failure, then emits the outcome.
        lookup.record_failure("K1ABC/P");
        // The outcome may name the station in hash-rendered form.
        let refreshes = super::outcome_rank_refresh(&scorer, &last_inputs, "<K1ABC/P>");
        assert_eq!(refreshes.len(), 1);
        let Some(TuiMessage::DxRankRefresh {
            callsign,
            score,
            factors,
            ..
        }) = refreshes.into_iter().next()
        else {
            panic!("a decoded station's QSO outcome must rescore its row");
        };
        app.refresh_local_rank(&callsign, score, factors);

        let row = &app.dx_stations["K1ABC/P"];
        assert!(
            row.priority_score < before,
            "{} >= {before}",
            row.priority_score
        );
        let rank = row.local_rank.unwrap();
        assert!(rank.factors.unwrap().recent_failure);
        assert_eq!(rank.at, heard_at, "a rescore is not a new decode");
        let reason = pancetta_tui::dx_reason::reason_for(row, None, UtcTimestamp::now()).summary();
        assert!(reason.contains("QSO failed this session"), "{reason}");
    }

    #[test]
    fn plain_and_hash_render_decodes_keep_one_rank_input() {
        let scorer = pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(crate::priority_evaluator::CachedStationLookup::new()),
        );
        let mut last_inputs = super::RelayCache::default();
        for (call, dial_mhz) in [("6W/IK2HKT", 7.074), ("<6W/IK2HKT>", 14.074)] {
            last_inputs.insert(
                (super::rank_inputs_key(call), false),
                super::RankInputs {
                    grid: None,
                    snr_db: -8.0,
                    dial_mhz,
                },
            );
        }
        let refreshes = super::outcome_rank_refresh(&scorer, &last_inputs, "6W/IK2HKT");
        assert_eq!(refreshes.len(), 1, "one row, one refresh");
        let Some(pancetta_tui::tui_runner::TuiMessage::DxRankRefresh {
            callsign, score, ..
        }) = refreshes.into_iter().next()
        else {
            panic!("expected a rank refresh");
        };
        assert_eq!(callsign, "6W/IK2HKT");
        let latest = super::display_rank(&scorer, Some("6W/IK2HKT"), None, -8.0, 14.074).0;
        assert_eq!(Some(score), latest, "the newest decode's inputs win");
    }

    #[test]
    fn display_rank_carries_factors_from_the_shared_lookup() {
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        let scorer = pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(lookup.clone()),
        );
        let before = super::display_rank(&scorer, Some("K1ABC/P"), None, -3.0, 14.074);
        lookup.record_failure("K1ABC/P");
        let after = super::display_rank(&scorer, Some("K1ABC/P"), None, -3.0, 14.074);
        let factors = after.1.unwrap();
        assert!(factors.recent_failure);
        assert_eq!(
            factors.portable_suffix,
            Some(pancetta_qso::priority::PortableSuffix::P)
        );
        assert!(after.0.unwrap() < before.0.unwrap());
    }

    #[test]
    fn display_rank_is_none_without_a_callsign() {
        let scorer = pancetta_qso::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(pancetta_qso::priority::NullLookup),
        );
        assert_eq!(
            super::display_rank(&scorer, None, None, -7.0, 14.074),
            (None, None)
        );
    }

    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8};

    /// Shared fixture for the `resolve_nudge_tx_offset` cases: an empty
    /// mailbox and an unset CQ flag.
    #[allow(clippy::type_complexity)]
    fn nudge_fixture() -> (
        std::sync::Mutex<Vec<pancetta_qso::qso_manager::OffsetActionRequest>>,
        AtomicBool,
    ) {
        (std::sync::Mutex::new(Vec::new()), AtomicBool::new(false))
    }

    fn tx_freq_mode_atomic(mode: pancetta_core::TxFreqMode) -> AtomicU8 {
        AtomicU8::new(mode.as_u8())
    }

    /// PAN-72: `NudgeTxOffset` with an active QSO must force a `Switch`
    /// onto the EXISTING `pending_qso_offset_requests` mailbox (Task 8/9's
    /// pipeline) -- not a new commit path -- and must NOT also set the
    /// CQ-hunting fallback flag.
    #[test]
    fn nudge_forces_switch_for_active_qso() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key.clone(), 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&std::collections::HashSet::from([qso_id])),
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::ActiveQso(qso_id),
            "must resolve to the active QSO's id"
        );
        let pending = pending_qso_offset_requests.lock().unwrap();
        assert_eq!(pending.len(), 1, "exactly one offset request queued");
        assert_eq!(pending[0].qso_id, qso_id);
        assert!(
            matches!(
                pending[0].action,
                pancetta_qso::qso_manager::OffsetAction::Switch { avoid_hz } if avoid_hz == 920.0
            ),
            "must be a Switch{{avoid_hz}} keyed off the QSO's CURRENT offset, got {:?}",
            pending[0].action
        );
        assert_eq!(
            pending[0].origin.raised_at_generation(),
            None,
            "an operator-forced `u` nudge carries no staleness token — it is \
             current by construction and must never be discarded as stale \
             (PAN-72 finding 8)"
        );
        assert!(
            !pending_cq_offset_nudge.load(Ordering::Relaxed),
            "the CQ-hunting fallback flag must NOT be set when an active QSO was nudged"
        );
    }

    /// PAN-72 final review (finding 2): in Hold mode the active-QSO nudge
    /// must be a declared no-op. Queueing a `Switch` would route through
    /// `allocate_smart_frequency`, whose Hold early-return ignores `avoid_hz`
    /// and yields the parked offset -- silently doing nothing, or worse,
    /// yanking an intentionally-held QSO onto the park offset, while the
    /// status line claimed a real nudge. The CQ fallback must NOT be armed
    /// as a consolation prize either: an active QSO exists, so CQ hunting is
    /// simply the wrong target.
    #[test]
    fn nudge_is_a_declared_no_op_for_an_active_qso_in_hold_mode() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key.clone(), 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Hold),
            &active,
            Some(&std::collections::HashSet::from([qso_id])),
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::HeldNoOp,
            "Hold mode must report a no-op, not a phantom nudge"
        );
        assert!(
            pending_qso_offset_requests.lock().unwrap().is_empty(),
            "Hold mode must not queue an offset request -- the allocator's \
             Hold branch ignores avoid_hz and returns the parked offset"
        );
        assert!(
            !pending_cq_offset_nudge.load(Ordering::Relaxed),
            "Hold mode must not arm the CQ fallback either -- there IS an \
             active QSO, so CQ hunting is the wrong target"
        );
    }

    /// PAN-72 (Codex round 2 on PR #350, finding 4): `active_tx_qsos` retains
    /// a COMPLETED QSO for 45 seconds so its trailing 73 can transmit. Nudging
    /// that entry told the operator "Nudging active QSO" while the drain later
    /// refused it with `QsoNotActive` and nothing moved. With the QSO engine
    /// reporting no live QSOs, `u` must fall through to the CQ fallback.
    #[test]
    fn nudge_ignores_a_completed_qso_still_inside_its_trailing_73_grace() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key.clone(), 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        // The QSO engine says nothing is active: the snapshot entry is
        // grace-window-only.
        let live: std::collections::HashSet<pancetta_qso::QsoId> = std::collections::HashSet::new();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::CqNudgeArmed,
            "a terminal grace-window entry must not be reported as an active QSO"
        );
        assert!(
            pending_qso_offset_requests.lock().unwrap().is_empty(),
            "no offset request may be queued for a QSO the drain will refuse"
        );
    }

    /// The concurrent-QSO half of the same finding: a completed entry must not
    /// SHADOW a genuinely live one just because it happens to come first out
    /// of the snapshot set.
    #[test]
    fn nudge_picks_the_live_qso_over_a_completed_one() {
        let dead = pancetta_qso::QsoId::new_v4();
        let alive = pancetta_qso::QsoId::new_v4();
        let dead_key = crate::coordinator::active_tx_qso_key(&dead.to_string());
        let alive_key = crate::coordinator::active_tx_qso_key(&alive.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([dead_key.clone(), alive_key.clone()]);
        let active_tx_offsets = std::sync::RwLock::new(std::collections::HashMap::from([
            (dead_key, 920.0),
            (alive_key, 1650.0),
        ]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        let live: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([alive]);

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::ActiveQso(alive),
            "the live QSO must be selected regardless of set iteration order"
        );
        let pending = pending_qso_offset_requests.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].qso_id, alive);
        assert!(
            matches!(
                pending[0].action,
                pancetta_qso::qso_manager::OffsetAction::Switch { avoid_hz } if avoid_hz == 1650.0
            ),
            "avoid_hz must be the LIVE QSO's own offset, got {:?}",
            pending[0].action
        );
        assert!(!pending_cq_offset_nudge.load(Ordering::Relaxed));
    }

    /// PAN-72 (Codex round 1 on PR #350, finding 4): with NO active QSO and
    /// the mode on Hold, `u` must report a declared no-op too -- not a
    /// phantom CQ nudge.
    ///
    /// `decide_at` computes `should_switch = self.tx_freq_auto() && (...)`,
    /// so a flag armed in Hold is consumed and discarded with nothing to show
    /// for it. Reporting `CqNudgeArmed` there told the operator a nudge was
    /// under way when it provably could not be.
    #[test]
    fn nudge_is_a_declared_no_op_with_no_active_qso_in_hold_mode() {
        let active: std::collections::HashSet<String> = std::collections::HashSet::new();
        let active_tx_offsets = std::sync::RwLock::new(std::collections::HashMap::new());
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Hold),
            &active,
            None,
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::HeldNoOp,
            "Hold with no active QSO must report a no-op, not a CQ nudge the \
             downstream tx_freq_auto() gate will silently discard"
        );
        assert!(
            !pending_cq_offset_nudge.load(Ordering::Relaxed),
            "Hold must not arm the CQ fallback flag at all"
        );
        assert!(pending_qso_offset_requests.lock().unwrap().is_empty());
    }

    /// PAN-72: `NudgeTxOffset` in Auto with no active QSO ARMS the one-shot
    /// `pending_cq_offset_nudge` flag (the CQ-hunting fallback) and must NOT
    /// touch `pending_qso_offset_requests`. Whether it produces a real move
    /// still depends on the autonomous operator entering its CQ branch on a
    /// later cycle -- nothing here can see or promise that, which is why the
    /// outcome is named `CqNudgeArmed` (see `resolve_nudge_tx_offset`'s doc
    /// comment).
    #[test]
    fn nudge_sets_cq_flag_when_no_active_qso() {
        let active: std::collections::HashSet<String> = std::collections::HashSet::new();
        let active_tx_offsets = std::sync::RwLock::new(std::collections::HashMap::new());
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            None,
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::CqNudgeArmed,
            "no active QSO to resolve to"
        );
        assert!(
            pending_cq_offset_nudge.load(Ordering::Relaxed),
            "the CQ-hunting fallback flag must be set when no QSO is active"
        );
        assert!(
            pending_qso_offset_requests.lock().unwrap().is_empty(),
            "must not queue an offset request when there's no active QSO"
        );
    }

    /// PAN-72 Fix A (Codex round 10, thread on `autonomous.rs:1829`),
    /// superseding round 8's redesign: the target is a live, active QSO AND
    /// an autonomous self-CQ (`CallInitiation::Auto`, `QsoState::CallingCq`).
    /// Round 8 routed this through `pending_cq_offset_nudge` instead of
    /// `pending_qso_offset_requests`, reasoning that
    /// `rearm_manual_calls_at` only retransmits `CallingCq` for
    /// `CallInitiation::Manual` — but round 10 found `pending_cq_offset_
    /// nudge` structurally can never fire for this exact case (`decide_at`'s
    /// CQ-hunting branch is gated on `active_qso_count == 0`, and the
    /// `CallingCq` being nudged IS that one active QSO). Fix A routes an
    /// auto-CQ target through the SAME `pending_qso_offset_requests` path as
    /// any other target instead, relying on `QsoManager::
    /// apply_tx_offset_switch`'s new one-shot retransmission (independent of
    /// `rearm_manual_calls_at`'s own Manual-only cadence, which this fix does
    /// NOT touch) to actually resend the CQ at the new offset.
    ///
    /// `rearm_eligible_ids: Some(empty)` isolates this: the only way this
    /// target can match is through `auto_calling_cq_ids`, proving Fix A's
    /// routing specifically, not the unrelated `rearm_eligible_ids: None`
    /// pass-through convention another test covers.
    #[test]
    fn nudge_forces_switch_for_an_autonomous_self_cq_too() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key, 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        let live: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);
        let auto_calling_cq: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);
        let rearm_eligible: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::new();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            Some(&auto_calling_cq),
            Some(&rearm_eligible),
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::ActiveQso(qso_id),
            "an autonomous self-CQ must now be nudged like an ordinary \
             active QSO -- the CQ-nudge fallback could never actually fire \
             for this case"
        );
        let pending = pending_qso_offset_requests.lock().unwrap();
        assert_eq!(pending.len(), 1, "exactly one offset request queued");
        assert_eq!(pending[0].qso_id, qso_id);
        assert!(
            matches!(
                pending[0].action,
                pancetta_qso::qso_manager::OffsetAction::Switch { avoid_hz } if avoid_hz == 920.0
            ),
            "must be a Switch{{avoid_hz}} keyed off the QSO's CURRENT offset, got {:?}",
            pending[0].action
        );
        assert!(
            !pending_cq_offset_nudge.load(Ordering::Relaxed),
            "the CQ-hunting fallback flag must NOT be set -- this QSO IS \
             the active QSO being nudged, not a CQ-hunting cycle"
        );
    }

    /// The control case for the fix above: a MANUAL-initiated `CallingCq` is
    /// present in `live_qso_ids` but NOT `auto_calling_cq_ids` (only
    /// `CallInitiation::Auto` QSOs go in that set) -- it DOES retransmit via
    /// `rearm_manual_calls_at`, so it must keep today's `ActiveQso` behavior
    /// unchanged.
    #[test]
    fn nudge_still_forces_switch_for_a_manual_calling_cq() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key, 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        let live: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);
        // Present in live_qso_ids but this QSO is Manual-initiated, so it is
        // NOT in auto_calling_cq_ids.
        let auto_calling_cq: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::new();
        // A Manual-initiated CallingCq IS one of `rearm_manual_calls_at`'s
        // eligible states.
        let rearm_eligible: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            Some(&auto_calling_cq),
            Some(&rearm_eligible),
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::ActiveQso(qso_id),
            "a Manual-initiated CallingCq must keep the existing ActiveQso \
             behavior -- it DOES retransmit, unlike an autonomous self-CQ"
        );
        let pending = pending_qso_offset_requests.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].qso_id, qso_id);
        assert!(!pending_cq_offset_nudge.load(Ordering::Relaxed));
    }

    /// PAN-72 round-9 fix (Codex round 9, finding 2): the only live QSO is in
    /// `WaitingForConfirmation` -- present in `live_qso_ids` (it IS active)
    /// but NOT in `rearm_eligible_ids`, because
    /// `QsoManager::rearm_manual_calls_at`'s `match &progress.state` block
    /// falls to `_ => continue` for this state -- no frame would ever be
    /// re-sent. The old code selected it as an ordinary `ActiveQso` target
    /// anyway, silently updating offset metadata while reporting success
    /// with nothing ever transmitted at the new offset. Must report
    /// `NoEligibleTarget` and touch NEITHER mailbox -- not
    /// `pending_qso_offset_requests` (there is nothing to commit), and not
    /// the CQ-nudge fallback either (there IS a live QSO; CQ-hunting is
    /// simply the wrong target for it, same reasoning as the Hold-mode
    /// no-op).
    #[test]
    fn nudge_reports_no_eligible_target_for_a_non_rearmable_state() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key, 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        let live: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);
        // Live, but WaitingForConfirmation is not one of
        // `rearm_manual_calls_at`'s eligible states -- the set built at the
        // call site would never include it.
        let rearm_eligible: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::new();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            None,
            Some(&rearm_eligible),
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::NoEligibleTarget,
            "a live QSO whose current state cannot retransmit must not be \
             reported as a successful nudge"
        );
        assert!(
            pending_qso_offset_requests.lock().unwrap().is_empty(),
            "nothing to commit -- rearm_manual_calls_at would never re-send \
             a frame for this state"
        );
        assert!(
            !pending_cq_offset_nudge.load(Ordering::Relaxed),
            "must not consume the CQ-hunting fallback either -- there IS a \
             live QSO, so CQ hunting is the wrong target for it"
        );
    }

    /// Regression companion: `RespondingToCq` and `SendingReport` ARE in
    /// `rearm_manual_calls_at`'s eligible-state list for any initiation, so
    /// they must keep resolving to `ActiveQso` exactly as before -- the
    /// round-9 restriction must not become an over-broad `None`-by-default
    /// that blocks every state.
    #[test]
    fn nudge_still_resolves_active_qso_for_rearm_eligible_states() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key, 1650.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        let live: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);
        let rearm_eligible: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([qso_id]);

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            None,
            Some(&rearm_eligible),
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::ActiveQso(qso_id),
            "RespondingToCq/SendingReport (or any other rearm-eligible \
             state) must still nudge normally"
        );
        let pending = pending_qso_offset_requests.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].qso_id, qso_id);
        assert!(!pending_cq_offset_nudge.load(Ordering::Relaxed));
    }

    /// `rearm_eligible_ids: None` (the Qso component wasn't up to build the
    /// set) must preserve pre-round-9 behavior -- same convention as
    /// `live_qso_ids: None` above -- not retroactively block every nudge.
    #[test]
    fn nudge_with_no_rearm_eligibility_info_preserves_prior_behavior() {
        let qso_id = pancetta_qso::QsoId::new_v4();
        let key = crate::coordinator::active_tx_qso_key(&qso_id.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([key.clone()]);
        let active_tx_offsets =
            std::sync::RwLock::new(std::collections::HashMap::from([(key, 920.0)]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&std::collections::HashSet::from([qso_id])),
            None,
            None,
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(result, NudgeOutcome::ActiveQso(qso_id));
    }

    /// PAN-72 Fix D (Codex round 10, thread on `tui_relay.rs:3134`): round
    /// 9's Fix C added the eligibility check, but target SELECTION still did
    /// `.find()` on liveness alone, checking eligibility only on whatever
    /// arbitrary (`HashSet` iteration order) first live match came back. With
    /// two concurrent live QSOs -- one ineligible
    /// (`WaitingForConfirmation`-shaped: live, not rearm-eligible, not an
    /// auto-CQ), one eligible (`SendingReport`-shaped) -- the function could
    /// return `NoEligibleTarget` even though a perfectly good target exists,
    /// purely based on which key the `HashSet` visited first.
    ///
    /// The fix folds eligibility into the SAME predicate the search uses, so
    /// it naturally continues past an ineligible live QSO to one that
    /// qualifies. This is deterministic BY CONSTRUCTION regardless of which
    /// key `HashSet` iteration visits first -- exactly one of the two ids
    /// satisfies the combined predicate, so `.find()` returns it no matter
    /// which order the set is walked in.
    #[test]
    fn nudge_finds_the_eligible_qso_even_when_an_ineligible_one_shares_the_snapshot() {
        let ineligible = pancetta_qso::QsoId::new_v4();
        let eligible = pancetta_qso::QsoId::new_v4();
        let ineligible_key = crate::coordinator::active_tx_qso_key(&ineligible.to_string());
        let eligible_key = crate::coordinator::active_tx_qso_key(&eligible.to_string());
        let active: std::collections::HashSet<String> =
            std::collections::HashSet::from([ineligible_key.clone(), eligible_key.clone()]);
        let active_tx_offsets = std::sync::RwLock::new(std::collections::HashMap::from([
            (ineligible_key, 920.0),
            (eligible_key, 1650.0),
        ]));
        let (pending_qso_offset_requests, pending_cq_offset_nudge) = nudge_fixture();
        let live: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([ineligible, eligible]);
        // Neither is an autonomous self-CQ.
        let auto_calling_cq: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::new();
        // Only `eligible` is one of `rearm_manual_calls_at`'s eligible states
        // (e.g. `SendingReport`); `ineligible` (e.g. `WaitingForConfirmation`)
        // is live but not rearm-eligible.
        let rearm_eligible: std::collections::HashSet<pancetta_qso::QsoId> =
            std::collections::HashSet::from([eligible]);

        let result = resolve_nudge_tx_offset(
            &tx_freq_mode_atomic(pancetta_core::TxFreqMode::Auto),
            &active,
            Some(&live),
            Some(&auto_calling_cq),
            Some(&rearm_eligible),
            &active_tx_offsets,
            &pending_qso_offset_requests,
            &pending_cq_offset_nudge,
        );

        assert_eq!(
            result,
            NudgeOutcome::ActiveQso(eligible),
            "must select the eligible QSO regardless of HashSet iteration \
             order, never report NoEligibleTarget just because the \
             ineligible one might be visited first"
        );
        let pending = pending_qso_offset_requests.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].qso_id, eligible);
        assert!(
            matches!(
                pending[0].action,
                pancetta_qso::qso_manager::OffsetAction::Switch { avoid_hz } if avoid_hz == 1650.0
            ),
            "avoid_hz must be the ELIGIBLE QSO's own offset, got {:?}",
            pending[0].action
        );
        assert!(!pending_cq_offset_nudge.load(Ordering::Relaxed));
    }

    /// An empty pending slot -- the common case (nothing carried over from
    /// a prior failed teardown replay).
    fn no_pending() -> Arc<std::sync::Mutex<Option<ComponentMessage>>> {
        Arc::new(std::sync::Mutex::new(None))
    }

    /// The frequency sibling of `no_pending()` -- PAN-35 keyed the
    /// frequency pending slot by VFO, so its empty state is an empty map
    /// rather than `None`.
    fn no_pending_frequency(
    ) -> Arc<std::sync::Mutex<std::collections::HashMap<pancetta_hamlib::Vfo, ComponentMessage>>>
    {
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()))
    }

    /// Not in flight -- the common case (no CAT call currently executing).
    fn not_in_flight() -> Arc<std::sync::atomic::AtomicU32> {
        Arc::new(std::sync::atomic::AtomicU32::new(0))
    }

    /// PAN-115: a rig CAT link that is up.
    fn healthy_rig() -> Arc<std::sync::atomic::AtomicU8> {
        Arc::new(std::sync::atomic::AtomicU8::new(
            crate::coordinator::hamlib::RigConnState::Connected.as_u8(),
        ))
    }

    /// PAN-115: an audio output that is calling back.
    fn audio_alive() -> Arc<std::sync::atomic::AtomicBool> {
        Arc::new(std::sync::atomic::AtomicBool::new(true))
    }

    /// PAN-617: rig control on (or a developer opt-in), so the rig-off mute
    /// is clear.
    fn rig_control_on() -> crate::coordinator::rig_control_off::RigControlOffMute {
        let mute = crate::coordinator::rig_control_off::RigControlOffMute::new();
        mute.configure(false);
        mute
    }

    /// PAN-617: rig control off with no developer opt-in.
    fn rig_control_off_muted() -> crate::coordinator::rig_control_off::RigControlOffMute {
        let mute = crate::coordinator::rig_control_off::RigControlOffMute::new();
        mute.configure(true);
        mute
    }

    /// PAN-617: `c` on a rig-off station is refused with the reason.
    #[test]
    fn rig_control_off_refusal_text_startcq() {
        assert_eq!(
            rig_control_off_refusal(&rig_control_off_muted(), "start CQ").as_deref(),
            Some("Can't start CQ — rig control is off (enable [rig.interface] to transmit)"),
        );
        assert_eq!(rig_control_off_refusal(&rig_control_on(), "start CQ"), None);
    }

    /// PAN-617: Space on a station, rig off, is refused with the reason.
    #[test]
    fn rig_control_off_refusal_text_callstation() {
        assert_eq!(
            rig_control_off_refusal(&rig_control_off_muted(), &format!("call {}", "K1ABC"))
                .as_deref(),
            Some("Can't call K1ABC — rig control is off (enable [rig.interface] to transmit)"),
        );
        assert_eq!(
            rig_control_off_refusal(&rig_control_on(), "call K1ABC"),
            None
        );
    }

    /// PAN-617: F4 on a rig-off station is refused with the reason.
    #[test]
    fn rig_control_off_refusal_text_tune() {
        assert_eq!(
            rig_control_off_refusal(&rig_control_off_muted(), "tune").as_deref(),
            Some("Can't tune — rig control is off (enable [rig.interface] to transmit)"),
        );
        assert_eq!(rig_control_off_refusal(&rig_control_on(), "tune"), None);
    }

    /// PAN-617: a fresh, never-configured mute refuses (fail closed).
    #[test]
    fn rig_control_off_refusal_fails_closed_before_configuration() {
        let fresh = crate::coordinator::rig_control_off::RigControlOffMute::new();
        assert!(rig_control_off_refusal(&fresh, "start CQ").is_some());
    }

    /// PAN-617, manual-PTT path: a key-up on a rig-off station is refused
    /// with the gate's reason, everything else healthy.
    #[test]
    fn ptt_on_refusal_refuses_when_rig_control_is_off() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        assert_eq!(
            ptt_on_refusal(
                &tx_policy,
                &Arc::new(AtomicU32::new(0)),
                &Arc::new(AtomicBool::new(true)),
                &no_pending_frequency(),
                &no_pending(),
                &not_in_flight(),
                &healthy_rig(),
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_off_muted(),
            ),
            Some("Can't key PTT — rig control is off".to_string())
        );
    }

    /// PAN-67: `decode_view_dial_mhz` takes no live-state argument at all —
    /// it can only report the frequency captured with the decode's own
    /// audio window, so a live band switch happening after that window
    /// closed cannot leak into the displayed frequency.
    #[test]
    fn decode_view_dial_mhz_reports_the_relayed_windows_own_frequency() {
        let message = pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message::default(),
            -10.0,
            0.5,
            1500.0,
            0.1,
        );
        let old_band = crate::coordinator::pipeline::RelayedDecode {
            message: message.clone(),
            dial_hz: 7_074_000,
            origin: crate::coordinator::pipeline::DecodeOrigin::Native,
        };
        let new_band = crate::coordinator::pipeline::RelayedDecode {
            message,
            dial_hz: 14_074_000,
            origin: crate::coordinator::pipeline::DecodeOrigin::Native,
        };

        assert_eq!(decode_view_dial_mhz(&old_band), 7.074);
        assert_eq!(decode_view_dial_mhz(&new_band), 14.074);
    }

    /// PAN-67 review round 1 finding 2: an unestablished dial (no rig, no
    /// CAT read yet, or a failed read) must fall back to 14.074 MHz — the
    /// same default the removed live atomic seeded — never stamp 0.0 MHz
    /// and feed 0 Hz into the worked/needed lookups.
    #[test]
    fn decode_view_dial_mhz_falls_back_to_default_when_dial_is_unknown() {
        let message = pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message::default(),
            -10.0,
            0.5,
            1500.0,
            0.1,
        );
        let unknown_dial = crate::coordinator::pipeline::RelayedDecode {
            message,
            dial_hz: 0,
            origin: crate::coordinator::pipeline::DecodeOrigin::Native,
        };

        assert_eq!(decode_view_dial_mhz(&unknown_dial), 14.074);
    }

    #[test]
    fn upsert_rig_bookmark_appends_when_name_is_new() {
        let mut bookmarks = vec![pancetta_config::rig::RigBookmark {
            name: "Shack".to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: pancetta_config::rig::PttMethod::Cat,
        }];
        upsert_rig_bookmark(
            &mut bookmarks,
            pancetta_config::rig::RigBookmark {
                name: "Portable".to_string(),
                model: "IC-7300".to_string(),
                port: "/dev/ttyUSB1".to_string(),
                baud_rate: 19200,
                ptt_method: pancetta_config::rig::PttMethod::Vox,
            },
        );
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(bookmarks[1].name, "Portable");
    }

    #[test]
    fn upsert_rig_bookmark_overwrites_when_name_matches() {
        let mut bookmarks = vec![pancetta_config::rig::RigBookmark {
            name: "Shack".to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: pancetta_config::rig::PttMethod::Cat,
        }];
        upsert_rig_bookmark(
            &mut bookmarks,
            pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "IC-7300".to_string(),
                port: "/dev/ttyUSB1".to_string(),
                baud_rate: 19200,
                ptt_method: pancetta_config::rig::PttMethod::Vox,
            },
        );
        assert_eq!(
            bookmarks.len(),
            1,
            "must overwrite, not append a duplicate name"
        );
        assert_eq!(bookmarks[0].model, "IC-7300");
    }

    /// PAN-62 review round 1 (Codex P2): saving a bookmark against a JSON
    /// `--config` file must be rejected with a clear operator-facing
    /// message -- not silently accepted (the file is never actually
    /// written, since `set_rig_bookmarks_in_file` only understands TOML)
    /// and not a raw "failed to parse config" parser error.
    #[tokio::test]
    async fn bookmark_worker_rejects_a_save_against_a_json_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let json_path = dir.path().join("pancetta.json");
        std::fs::write(&json_path, "{}").unwrap();

        let config = Arc::new(tokio::sync::RwLock::new(pancetta_config::Config::default()));
        let (write_tx, _write_handle) = spawn_config_file_write_worker();
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let (bookmark_tx, _bookmark_handle) = spawn_bookmark_mutation_worker(
            config.clone(),
            write_tx,
            tui_msg_tx,
            json_path.clone(),
            false, // config_is_toml: mirrors what main.rs's config_write_is_toml
                   // would compute for this .json path
        );

        bookmark_tx
            .send(BookmarkMutation::Save(pancetta_config::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: pancetta_config::rig::PttMethod::None,
            }))
            .unwrap();

        // `crossbeam_channel::Receiver::recv()` blocks the OS thread (not
        // just the future), which would starve `tokio::time::timeout`'s own
        // cancellation -- poll with `try_recv` + an async sleep instead so
        // the runtime keeps making progress.
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(pancetta_tui::tui_runner::TuiMessage::StatusUpdate { status, .. }) =
                    tui_msg_rx.try_recv()
                {
                    return status;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker must report a status within 5s");

        assert!(
            msg.contains("aren't supported") && msg.contains("non-TOML"),
            "expected a clear non-TOML rejection message, got: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&json_path).unwrap(),
            "{}",
            "the JSON file must be left completely untouched"
        );
        assert!(
            config.read().await.rig.effective_bookmarks().is_empty(),
            "in-memory bookmarks must NOT reflect a rejected save"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bookmark_save_after_a_config_symlink_repoint_lands_in_the_new_target() {
        let dir = tempfile::tempdir().unwrap();
        let (link_dir, v1_dir, v2_dir) = (
            dir.path().join("link"),
            dir.path().join("v1"),
            dir.path().join("v2"),
        );
        for path in [&link_dir, &v1_dir, &v2_dir] {
            std::fs::create_dir(path).unwrap();
        }
        let v1 = v1_dir.join("pancetta.toml");
        let v2 = v2_dir.join("pancetta.toml");
        std::fs::write(&v1, "# v1\n").unwrap();
        std::fs::write(&v2, "# v2\n").unwrap();
        let link = link_dir.join("pancetta.toml");
        std::os::unix::fs::symlink(&v1, &link).unwrap();

        let config = Arc::new(tokio::sync::RwLock::new(pancetta_config::Config::default()));
        let (write_tx, _write_handle) = spawn_config_file_write_worker();
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let (bookmark_tx, _bookmark_handle) =
            spawn_bookmark_mutation_worker(config, write_tx, tui_msg_tx, link.clone(), true);

        let save = |name: &str| {
            bookmark_tx
                .send(BookmarkMutation::Save(pancetta_config::rig::RigBookmark {
                    name: name.to_string(),
                    model: "FTdx10".to_string(),
                    port: "/dev/ttyUSB0".to_string(),
                    baud_rate: 38400,
                    ptt_method: pancetta_config::rig::PttMethod::None,
                }))
                .unwrap();
        };
        async fn next_status(
            rx: &crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
        ) -> String {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Ok(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                        status, ..
                    }) = rx.try_recv()
                    {
                        return status;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("bookmark worker must report a status")
        }

        save("Before");
        assert_eq!(next_status(&tui_msg_rx).await, "Saved bookmark 'Before'");
        assert!(std::fs::read_to_string(&v1).unwrap().contains("Before"));

        let tmp_link = link_dir.join(".pancetta.toml.tmp");
        std::os::unix::fs::symlink(&v2, &tmp_link).unwrap();
        std::fs::rename(&tmp_link, &link).unwrap();

        save("After");
        assert_eq!(next_status(&tui_msg_rx).await, "Saved bookmark 'After'");
        let new_contents = std::fs::read_to_string(&v2).unwrap();
        let parsed: toml::Value = toml::from_str(&new_contents).unwrap();
        let bookmarks = parsed["rig"]["bookmarks"].as_array().unwrap();
        assert!(bookmarks
            .iter()
            .any(|item| item["name"].as_str() == Some("After")));
        assert!(new_contents.contains("# v2"));
        assert!(!std::fs::read_to_string(&v1).unwrap().contains("After"));
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_link(&link).unwrap(), v2);
    }

    /// PAN-200 review (Codex P2): the running bookmark list came from v1.
    /// After the link is repointed at v2, a save applies to v2's own list
    /// instead of replacing it with the running one.
    #[cfg(unix)]
    #[tokio::test]
    async fn bookmark_save_after_a_config_symlink_repoint_keeps_the_new_targets_bookmarks() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = dir.path().join("v1.toml");
        let v2 = dir.path().join("v2.toml");
        let bookmark = |name: &str| pancetta_config::rig::RigBookmark {
            name: name.to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: pancetta_config::rig::PttMethod::None,
        };
        let names = |list: &[pancetta_config::rig::RigBookmark]| {
            list.iter().map(|b| b.name.clone()).collect::<Vec<_>>()
        };
        pancetta_config::Config::default()
            .set_rig_bookmarks_in_file(&v1, &[bookmark("V1Only")])
            .unwrap();
        pancetta_config::Config::default()
            .set_rig_bookmarks_in_file(&v2, &[bookmark("V2Only")])
            .unwrap();
        let link = dir.path().join("pancetta.toml");
        std::os::unix::fs::symlink(&v1, &link).unwrap();

        let mut config = pancetta_config::Config::default();
        config.rig.bookmarks = Some(vec![bookmark("V1Only")]);
        let config = Arc::new(tokio::sync::RwLock::new(config));
        let (write_tx, _write_handle) = spawn_config_file_write_worker();
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let (bookmark_tx, _bookmark_handle) = spawn_bookmark_mutation_worker(
            config.clone(),
            write_tx,
            tui_msg_tx,
            link.clone(),
            true,
        );

        let tmp_link = dir.path().join(".pancetta.toml.tmp");
        std::os::unix::fs::symlink(&v2, &tmp_link).unwrap();
        std::fs::rename(&tmp_link, &link).unwrap();

        bookmark_tx
            .send(BookmarkMutation::Save(bookmark("After")))
            .unwrap();
        let status = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(pancetta_tui::tui_runner::TuiMessage::StatusUpdate { status, .. }) =
                    tui_msg_rx.try_recv()
                {
                    return status;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("bookmark worker must report a status");

        assert_eq!(status, "Saved bookmark 'After'");
        assert_eq!(
            names(&read_rig_bookmarks_in_file(&v2).unwrap().unwrap()),
            ["V2Only", "After"]
        );
        assert_eq!(
            names(&read_rig_bookmarks_in_file(&v1).unwrap().unwrap()),
            ["V1Only"]
        );
        assert_eq!(
            names(config.read().await.rig.effective_bookmarks()),
            ["V2Only", "After"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_config_write_target_follows_a_repointed_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let v1 = dir.path().join("v1.toml");
        let v2 = dir.path().join("v2.toml");
        std::fs::write(&v1, "# v1\n").unwrap();
        std::fs::write(&v2, "# v2\n").unwrap();
        let link = dir.path().join("pancetta.toml");
        std::os::unix::fs::symlink(&v1, &link).unwrap();
        assert_eq!(
            resolve_config_write_target(&link).unwrap(),
            v1.canonicalize().unwrap()
        );
        let tmp_link = dir.path().join(".pancetta.toml.tmp");
        std::os::unix::fs::symlink(&v2, &tmp_link).unwrap();
        std::fs::rename(&tmp_link, &link).unwrap();
        assert_eq!(
            resolve_config_write_target(&link).unwrap(),
            v2.canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_config_write_target_refuses_a_dangling_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("pancetta.toml");
        std::os::unix::fs::symlink(dir.path().join("missing.toml"), &link).unwrap();
        assert!(resolve_config_write_target(&link)
            .unwrap_err()
            .to_string()
            .contains("is a symlink to a missing file"));
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn resolve_config_write_target_returns_a_missing_path_as_given() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/pancetta.toml");
        assert_eq!(resolve_config_write_target(&path).unwrap(), path);
    }

    /// Poll `rx` (never a blocking `recv()` -- see the bookmark-worker test
    /// above) for the next `RigConfigUpdate`, failing after 5s.
    async fn next_rig_config_update(
        rx: &crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
    ) -> (
        Vec<String>,
        String,
        String,
        Vec<pancetta_config::rig::RigBookmark>,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(pancetta_tui::tui_runner::TuiMessage::RigConfigUpdate {
                    available_ports,
                    current_model,
                    current_port,
                    bookmarks,
                    ..
                }) = rx.try_recv()
                {
                    return (available_ports, current_model, current_port, bookmarks);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a rig config refresh must reply within 5s")
    }

    fn rig_refresh_config(
        model: &str,
        port: &str,
    ) -> Arc<tokio::sync::RwLock<pancetta_config::Config>> {
        let mut cfg = pancetta_config::Config::default();
        cfg.rig.model = model.to_string();
        cfg.rig.interface.port = port.to_string();
        Arc::new(tokio::sync::RwLock::new(cfg))
    }

    fn ports(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// A `SelectRig` count no command has bumped yet.
    fn no_selects() -> Arc<AtomicU64> {
        Arc::new(AtomicU64::new(0))
    }

    /// PAN-60: the ticket's scenario at the coordinator boundary -- a port
    /// that appears between two refreshes (a rig plugged in after startup)
    /// is in the second reply, alongside the configured model and port.
    #[tokio::test]
    async fn rig_config_refresh_lists_a_port_plugged_in_after_the_previous_refresh() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let in_flight = Arc::new(AtomicBool::new(false));

        let first = spawn_rig_config_refresh(
            config.clone(),
            tui_msg_tx.clone(),
            in_flight.clone(),
            no_selects(),
            || ports(&["/dev/ttyUSB0"]),
        )
        .expect("nothing is in flight, so the first refresh must spawn");
        first.await.unwrap();
        let (first_ports, _, _, _) = next_rig_config_update(&tui_msg_rx).await;
        assert_eq!(first_ports, ports(&["/dev/ttyUSB0"]));

        let second = spawn_rig_config_refresh(
            config.clone(),
            tui_msg_tx.clone(),
            in_flight.clone(),
            no_selects(),
            || ports(&["/dev/ttyUSB0", "/dev/ttyUSB1"]),
        )
        .expect("the first refresh finished, so the second must spawn");
        second.await.unwrap();
        let (available_ports, current_model, current_port, _) =
            next_rig_config_update(&tui_msg_rx).await;
        assert_eq!(
            available_ports,
            ports(&["/dev/ttyUSB0", "/dev/ttyUSB1"]),
            "a port plugged in after the previous refresh must be listed"
        );
        assert_eq!(current_model, "FTdx10");
        assert_eq!(current_port, "/dev/ttyUSB0");
    }

    /// PAN-60: the relay loop that calls the helper also carries
    /// OperatorEmergencyStop/StopTx/TogglePtt/AbortQso, so the helper must
    /// return while the enumeration is still running.
    #[tokio::test]
    async fn rig_config_refresh_returns_before_the_enumeration_finishes() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let in_flight = Arc::new(AtomicBool::new(false));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        let handle =
            spawn_rig_config_refresh(config, tui_msg_tx, in_flight, no_selects(), move || {
                gate_rx.recv().unwrap();
                ports(&["/dev/ttyUSB0"])
            });
        assert!(
            handle.is_some(),
            "the helper must return its handle while the enumeration is still gated"
        );
        assert!(
            matches!(
                tui_msg_rx.try_recv(),
                Err(crossbeam_channel::TryRecvError::Empty)
            ),
            "no reply can exist before the enumeration finishes"
        );

        gate_tx.send(()).unwrap();
        let (available_ports, _, _, _) = next_rig_config_update(&tui_msg_rx).await;
        assert_eq!(available_ports, ports(&["/dev/ttyUSB0"]));
        handle.unwrap().await.unwrap();
    }

    /// PAN-60: a request made while a refresh is in flight is answered by
    /// that refresh's reply -- it spawns nothing and never enumerates, so a
    /// stalled serial driver parks at most one blocking-pool thread.
    #[tokio::test]
    async fn rig_config_refresh_coalesces_a_request_made_while_one_is_in_flight() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let in_flight = Arc::new(AtomicBool::new(false));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        let first = spawn_rig_config_refresh(
            config.clone(),
            tui_msg_tx.clone(),
            in_flight.clone(),
            no_selects(),
            move || {
                gate_rx.recv().unwrap();
                ports(&["/dev/ttyUSB0"])
            },
        )
        .expect("nothing is in flight, so the first refresh must spawn");

        let second = spawn_rig_config_refresh(
            config.clone(),
            tui_msg_tx.clone(),
            in_flight.clone(),
            no_selects(),
            || -> Vec<String> { panic!("a coalesced request must never enumerate") },
        );
        assert!(
            second.is_none(),
            "a request made while a refresh is in flight must be coalesced into it"
        );

        gate_tx.send(()).unwrap();
        first.await.unwrap();
        let _ = next_rig_config_update(&tui_msg_rx).await;
        assert!(
            !in_flight.load(Ordering::Acquire),
            "the finished refresh must clear the single-flight flag"
        );

        let third = spawn_rig_config_refresh(config, tui_msg_tx, in_flight, no_selects(), || {
            ports(&["/dev/ttyUSB0"])
        });
        assert!(
            third.is_some(),
            "once the in-flight refresh finished, a new request must spawn"
        );
        third.unwrap().await.unwrap();
    }

    /// PAN-60 (folds in the PAN-59 "no re-push after a switch" finding):
    /// config is read AFTER enumerating, so a rig switch or bookmark change
    /// committed while the enumeration ran is in the reply -- a reopen
    /// after a switch is always fresh.
    #[tokio::test]
    async fn rig_config_refresh_reads_config_after_enumerating() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let in_flight = Arc::new(AtomicBool::new(false));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        let handle = spawn_rig_config_refresh(
            config.clone(),
            tui_msg_tx,
            in_flight,
            no_selects(),
            move || {
                gate_rx.recv().unwrap();
                ports(&["/dev/ttyUSB0", "/dev/ttyUSB1"])
            },
        )
        .expect("nothing is in flight, so the refresh must spawn");

        {
            let mut cfg = config.write().await;
            cfg.rig.model = "IC-7300".to_string();
            cfg.rig.interface.port = "/dev/ttyUSB1".to_string();
            cfg.rig.bookmarks = Some(vec![pancetta_config::rig::RigBookmark {
                name: "Portable".to_string(),
                model: "IC-7300".to_string(),
                port: "/dev/ttyUSB1".to_string(),
                baud_rate: 19200,
                ptt_method: pancetta_config::rig::PttMethod::Cat,
            }]);
        }
        gate_tx.send(()).unwrap();

        let (available_ports, current_model, current_port, bookmarks) =
            next_rig_config_update(&tui_msg_rx).await;
        handle.await.unwrap();
        assert_eq!(available_ports, ports(&["/dev/ttyUSB0", "/dev/ttyUSB1"]));
        assert_eq!(
            current_model, "IC-7300",
            "the reply must carry the config as it was after enumerating, not before"
        );
        assert_eq!(current_port, "/dev/ttyUSB1");
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "Portable");
    }

    /// PAN-60 review: the reply's `select_seq` is read with the rig values,
    /// so a `SelectRig` committed while the enumeration ran shows up in
    /// both, and the TUI never takes pre-switch values as post-switch ones.
    #[tokio::test]
    async fn rig_config_refresh_stamps_the_select_count_read_with_the_config() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let in_flight = Arc::new(AtomicBool::new(false));
        let select_seq = no_selects();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

        let handle = spawn_rig_config_refresh(
            config.clone(),
            tui_msg_tx,
            in_flight,
            select_seq.clone(),
            move || {
                gate_rx.recv().unwrap();
                ports(&["/dev/ttyUSB0"])
            },
        )
        .expect("nothing is in flight, so the refresh must spawn");

        {
            // What the relay's `SelectRig` arm does under its write lock.
            let mut cfg = config.write().await;
            cfg.rig.model = "IC-7300".to_string();
            select_seq.fetch_add(1, Ordering::AcqRel);
        }
        gate_tx.send(()).unwrap();

        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(pancetta_tui::tui_runner::TuiMessage::RigConfigUpdate {
                    current_model,
                    select_seq,
                    ..
                }) = tui_msg_rx.try_recv()
                {
                    return (current_model, select_seq);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a rig config refresh must reply within 5s");
        handle.await.unwrap();
        assert_eq!(
            reply,
            ("IC-7300".to_string(), 1),
            "the reply must carry the SelectRig count that matches its rig values"
        );
    }

    /// PAN-60: an enumerator panic still produces a reply (empty port list,
    /// so the TUI falls back to the configured port) and still clears the
    /// single-flight flag -- otherwise every later `i` would be coalesced
    /// into a refresh that never answers.
    #[tokio::test]
    async fn rig_config_refresh_still_replies_and_clears_the_flag_when_enumeration_panics() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::unbounded();
        let in_flight = Arc::new(AtomicBool::new(false));

        let handle = spawn_rig_config_refresh(
            config,
            tui_msg_tx,
            in_flight.clone(),
            no_selects(),
            || -> Vec<String> { panic!("simulated enumeration failure") },
        )
        .expect("nothing is in flight, so the refresh must spawn");

        let (available_ports, current_model, current_port, _) =
            next_rig_config_update(&tui_msg_rx).await;
        assert!(
            available_ports.is_empty(),
            "a failed enumeration must reply with an empty list, got {available_ports:?}"
        );
        assert_eq!(current_model, "FTdx10");
        assert_eq!(current_port, "/dev/ttyUSB0");
        assert!(
            handle.await.is_ok(),
            "an enumerator panic must not propagate out of the refresh task"
        );
        assert!(
            !in_flight.load(Ordering::Acquire),
            "an enumerator panic must still clear the single-flight flag"
        );
    }

    /// PAN-60: the reply is sent while holding the config read lock, so it
    /// must never block -- a full TUI channel drops the reply rather than
    /// parking a runtime thread under a lock `SelectRig` needs to write.
    #[tokio::test]
    async fn rig_config_refresh_drops_its_reply_instead_of_blocking_on_a_full_tui_channel() {
        let config = rig_refresh_config("FTdx10", "/dev/ttyUSB0");
        let (tui_msg_tx, tui_msg_rx) = crossbeam_channel::bounded(1);
        tui_msg_tx
            .send(pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component: "test".to_string(),
                status: "channel full".to_string(),

                level: pancetta_core::DiagnosticLevel::Info,
            })
            .unwrap();
        let in_flight = Arc::new(AtomicBool::new(false));

        let handle =
            spawn_rig_config_refresh(config, tui_msg_tx, in_flight.clone(), no_selects(), || {
                ports(&["/dev/ttyUSB0"])
            })
            .expect("nothing is in flight, so the refresh must spawn");

        tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .expect("a full TUI channel must never block the refresh task")
            .unwrap();
        assert_eq!(tui_msg_rx.len(), 1, "the reply must be dropped, not queued");
        assert!(
            matches!(
                tui_msg_rx.try_recv(),
                Ok(pancetta_tui::tui_runner::TuiMessage::StatusUpdate { .. })
            ),
            "the message already in the channel must be untouched"
        );
        assert!(
            !in_flight.load(Ordering::Acquire),
            "a dropped reply must still clear the single-flight flag"
        );
    }

    #[test]
    fn rig_bookmark_saved_status_under_cap_has_no_warning() {
        let status = rig_bookmark_saved_status("Shack", 5);
        assert_eq!(status, "Saved bookmark 'Shack'");
    }

    #[test]
    fn rig_bookmark_saved_status_at_cap_warns_but_still_reports_success() {
        let status = rig_bookmark_saved_status("Shack", 20);
        assert!(status.starts_with("Saved bookmark 'Shack'"));
        assert!(status.contains("consider deleting"));
    }

    /// PAN-19 round-12 review (Codex P1) regression guard: "apply loop
    /// readiness to direct PTT commands". The exact scenario the finding
    /// describes -- `start_hamlib_component` returned from a
    /// `LoopReadyOutcome::TimedOut` (restart-supervision inhibit already
    /// released back to 0) but `hamlib_command_loop_ready` never got set
    /// true. Before this fix, `TogglePtt`'s own separate check only looked
    /// at `tx_restart_inhibit` and TX policy, so this exact state (policy
    /// Full, restart_inhibit 0, loop NOT ready) would have let a manual
    /// PTT-on through -- queuing a key-up the slow loop could consume
    /// later, unexpectedly keying the radio well after the operator's
    /// keypress. `ptt_on_refusal` must refuse it.
    #[test]
    fn ptt_on_refusal_blocks_a_key_up_while_the_hamlib_loop_is_not_yet_ready() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        let tx_restart_inhibit = Arc::new(AtomicU32::new(0));
        let hamlib_command_loop_ready = Arc::new(AtomicBool::new(false));

        let refusal = ptt_on_refusal(
            &tx_policy,
            &tx_restart_inhibit,
            &hamlib_command_loop_ready,
            &no_pending_frequency(),
            &no_pending(),
            &not_in_flight(),
            &healthy_rig(),
            &audio_alive(),
            &{
                let gain = super::super::receive_overload::GainSafety::default();
                gain.confirmed_off(0);
                std::sync::Arc::new(gain)
            },
            &pancetta_hamlib::DataModeReadiness::new(false),
            &rig_control_on(),
        );
        assert!(
            refusal.is_some(),
            "a direct PTT-on toggle must be refused while the Hamlib command loop hasn't \
             confirmed readiness, even though the restart-supervision inhibit counter has \
             already released"
        );
    }

    /// PAN-19 round-14 review (Codex P1) regression guard: "keep TX muted
    /// until pending rig state is delivered". A pending `SetSplit` still
    /// sitting undelivered (channel was momentarily full at startup, round
    /// 10's requeue mechanism) with `hamlib_command_loop_ready == true` and
    /// `tx_restart_inhibit == 0` -- the exact gap the finding describes,
    /// where the loop is ready to consume commands but the rig's split
    /// state is still stale. A direct PTT-on toggle must be refused until
    /// the pending item clears, then permitted once it does.
    #[test]
    fn ptt_on_refusal_blocks_a_key_up_while_a_pending_split_is_undelivered() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        let tx_restart_inhibit = Arc::new(AtomicU32::new(0));
        let hamlib_command_loop_ready = Arc::new(AtomicBool::new(true));
        let pending_split = Arc::new(std::sync::Mutex::new(Some(ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled: true,
                tx_frequency: 14_078_000,
            }),
            std::time::Instant::now(),
        ))));

        assert!(
            ptt_on_refusal(
                &tx_policy,
                &tx_restart_inhibit,
                &hamlib_command_loop_ready,
                &no_pending_frequency(),
                &pending_split,
                &not_in_flight(),
                &healthy_rig(),
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            )
            .is_some(),
            "a direct PTT-on toggle must be refused while a pending SetSplit is still \
             undelivered, even though the Hamlib command loop is ready and restart isn't \
             inhibiting"
        );

        // Once delivered (or applied and the slot drained), PTT-on must be
        // permitted again.
        *pending_split.lock().unwrap() = None;
        assert_eq!(
            ptt_on_refusal(
                &tx_policy,
                &tx_restart_inhibit,
                &hamlib_command_loop_ready,
                &no_pending_frequency(),
                &pending_split,
                &not_in_flight(),
                &healthy_rig(),
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            ),
            None,
            "PTT-on must be permitted again once the pending SetSplit has been delivered"
        );
    }

    /// PAN-19 round-16 review (Codex P1) regression guard: "keep restored
    /// rig state pending through CAT application". Both pending slots are
    /// ALREADY empty (mirrors the exact race: `deliver_pending_hamlib_state`
    /// cleared the slot at hand-off, before the message loop's CAT call
    /// even started), the loop is ready, and restart isn't inhibiting --
    /// yet a CAT call is genuinely in flight right now. A direct PTT-on
    /// toggle must still be refused, then permitted again once the
    /// in-flight flag clears.
    #[test]
    fn ptt_on_refusal_blocks_a_key_up_while_a_rig_command_is_in_flight() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        let tx_restart_inhibit = Arc::new(AtomicU32::new(0));
        let hamlib_command_loop_ready = Arc::new(AtomicBool::new(true));
        let in_flight = Arc::new(std::sync::atomic::AtomicU32::new(1));

        assert!(
            ptt_on_refusal(
                &tx_policy,
                &tx_restart_inhibit,
                &hamlib_command_loop_ready,
                &no_pending_frequency(),
                &no_pending(),
                &in_flight,
                &healthy_rig(),
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            )
            .is_some(),
            "a direct PTT-on toggle must be refused while a rig frequency/split command is in \
             flight, even though both pending slots are already empty"
        );

        in_flight.store(0, Ordering::Release);
        assert_eq!(
            ptt_on_refusal(
                &tx_policy,
                &tx_restart_inhibit,
                &hamlib_command_loop_ready,
                &no_pending_frequency(),
                &no_pending(),
                &in_flight,
                &healthy_rig(),
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            ),
            None,
            "PTT-on must be permitted again once the in-flight CAT call has resolved"
        );
    }

    /// The flip side: once everything is genuinely ready, PTT-on must be
    /// allowed through -- the fix must not become overly conservative.
    #[test]
    fn ptt_on_refusal_permits_a_key_up_when_everything_is_ready() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        let tx_restart_inhibit = Arc::new(AtomicU32::new(0));
        let hamlib_command_loop_ready = Arc::new(AtomicBool::new(true));

        assert_eq!(
            ptt_on_refusal(
                &tx_policy,
                &tx_restart_inhibit,
                &hamlib_command_loop_ready,
                &no_pending_frequency(),
                &no_pending(),
                &not_in_flight(),
                &healthy_rig(),
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            ),
            None,
            "PTT-on must be permitted once TX policy allows it, restart isn't inhibiting, and \
             the Hamlib command loop has confirmed readiness"
        );
    }

    /// PAN-35 regression guard: a pending command for just ONE VFO must
    /// still refuse a manual PTT key-up -- the pending slot is keyed by
    /// VFO now, so `ptt_on_refusal` (via `tx_hard_mute_reason`) must check
    /// the map as a whole rather than assuming a specific VFO's entry.
    #[test]
    fn ptt_on_refusal_blocks_a_key_up_while_either_vfo_alone_is_pending() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        let tx_restart_inhibit = Arc::new(AtomicU32::new(0));
        let hamlib_command_loop_ready = Arc::new(AtomicBool::new(true));

        for vfo in [pancetta_hamlib::Vfo::A, pancetta_hamlib::Vfo::B] {
            let mut pending_frequency_map = std::collections::HashMap::new();
            pending_frequency_map.insert(
                vfo,
                ComponentMessage::new(
                    ComponentId::Hamlib,
                    ComponentId::Hamlib,
                    MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                        vfo: if vfo == pancetta_hamlib::Vfo::A { 0 } else { 1 },
                        frequency: 14_074_000,
                    }),
                    std::time::Instant::now(),
                ),
            );
            let pending_frequency = Arc::new(std::sync::Mutex::new(pending_frequency_map));

            assert!(
                ptt_on_refusal(
                    &tx_policy,
                    &tx_restart_inhibit,
                    &hamlib_command_loop_ready,
                    &pending_frequency,
                    &no_pending(),
                    &not_in_flight(),
                    &healthy_rig(),
                    &audio_alive(),
                    &{
                        let gain = super::super::receive_overload::GainSafety::default();
                        gain.confirmed_off(0);
                        std::sync::Arc::new(gain)
                    },
                    &pancetta_hamlib::DataModeReadiness::new(false),
                    &rig_control_on(),
                )
                .is_some(),
                "a pending command for {vfo:?} alone must still refuse a manual PTT key-up"
            );
        }
    }

    /// PAN-115 Gherkin 2, manual-PTT path: a key-up is refused with the
    /// exact operator-facing status while the rig CAT link is lost.
    #[test]
    fn ptt_on_refusal_blocks_a_key_up_while_the_rig_is_disconnected() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        let rig_conn_state = Arc::new(AtomicU8::new(
            crate::coordinator::hamlib::RigConnState::PollingFailed.as_u8(),
        ));
        assert_eq!(
            ptt_on_refusal(
                &tx_policy,
                &Arc::new(AtomicU32::new(0)),
                &Arc::new(AtomicBool::new(true)),
                &no_pending_frequency(),
                &no_pending(),
                &not_in_flight(),
                &rig_conn_state,
                &audio_alive(),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            ),
            Some("Can't key PTT — rig is disconnected".to_string())
        );
    }

    /// PAN-115 Gherkin 1, manual-PTT path: a key-up is refused with the
    /// exact operator-facing status while the audio output is dead.
    #[test]
    fn ptt_on_refusal_blocks_a_key_up_while_audio_output_is_dead() {
        let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
        assert_eq!(
            ptt_on_refusal(
                &tx_policy,
                &Arc::new(AtomicU32::new(0)),
                &Arc::new(AtomicBool::new(true)),
                &no_pending_frequency(),
                &no_pending(),
                &not_in_flight(),
                &healthy_rig(),
                &Arc::new(AtomicBool::new(false)),
                &{
                    let gain = super::super::receive_overload::GainSafety::default();
                    gain.confirmed_off(0);
                    std::sync::Arc::new(gain)
                },
                &pancetta_hamlib::DataModeReadiness::new(false),
                &rig_control_on(),
            ),
            Some("Can't key PTT — audio output device is dead".to_string())
        );
    }

    /// PAN-118, manual-PTT path: a key-up is refused with the exact
    /// operator-facing status while the effective TX dial sits outside the
    /// configured amateur band plan (15.000 MHz is inside no allocation).
    #[test]
    fn pan206_polled_out_of_band_split_refuses_manual_ptt() {
        assert_eq!(
            ptt_band_plan_refusal(
                &Arc::new(std::sync::atomic::AtomicU64::new(14_074_000)),
                &Arc::new(std::sync::atomic::AtomicU64::new(15_000_000)),
                &pancetta_config::BandPlanConfig::default(),
            )
            .as_deref(),
            Some("Can't key PTT — TX dial 15000000 Hz is outside the configured amateur band plan"),
        );
    }

    #[test]
    fn pan206_in_band_polled_split_allows_manual_ptt() {
        assert_eq!(
            ptt_band_plan_refusal(
                &Arc::new(std::sync::atomic::AtomicU64::new(14_074_000)),
                &Arc::new(std::sync::atomic::AtomicU64::new(14_078_000)),
                &pancetta_config::BandPlanConfig::default(),
            ),
            None,
        );
    }

    #[test]
    fn ptt_band_plan_refusal_names_the_out_of_band_dial() {
        assert_eq!(
            ptt_band_plan_refusal(
                &Arc::new(std::sync::atomic::AtomicU64::new(15_000_000)),
                &Arc::new(std::sync::atomic::AtomicU64::new(0)),
                &pancetta_config::BandPlanConfig::default(),
            ),
            Some(
                "Can't key PTT — TX dial 15000000 Hz is outside the configured amateur band plan"
                    .to_string()
            )
        );
    }

    /// PAN-118, manual-PTT path: an in-band dial keys, and the unknown-0
    /// sentinel dial (mock/rig-disabled dev modes) skips the check.
    #[test]
    fn ptt_band_plan_refusal_passes_in_band_and_unknown_dial() {
        assert_eq!(
            ptt_band_plan_refusal(
                &Arc::new(std::sync::atomic::AtomicU64::new(14_074_000)),
                &Arc::new(std::sync::atomic::AtomicU64::new(0)),
                &pancetta_config::BandPlanConfig::default(),
            ),
            None
        );
        assert_eq!(
            ptt_band_plan_refusal(
                &Arc::new(std::sync::atomic::AtomicU64::new(0)),
                &Arc::new(std::sync::atomic::AtomicU64::new(0)),
                &pancetta_config::BandPlanConfig::default(),
            ),
            None
        );
    }

    /// PAN-287 (Codex P1, PR #613): a manual key-down waits while the
    /// spot-call QSY holds `ptt_sync_gate`, so the QSY's `SetFrequency`
    /// reaches Hamlib before the PTT-on and a keyed rig is never retuned.
    #[tokio::test]
    async fn manual_key_down_waits_for_ptt_sync_gate() {
        use crate::message_bus::{MessageBus, RigControlMessage, SendIfOutcome};
        let bus = MessageBus::new(16).unwrap();
        let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let held = gate.clone().lock_owned().await;
        let task = {
            let (bus, gate) = (bus.clone(), gate.clone());
            tokio::spawn(async move {
                manual_ptt_toggle(
                    &bus,
                    &gate,
                    &AtomicBool::new(false),
                    &AtomicBool::new(false),
                    || None,
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            hamlib_rx.try_recv().is_err(),
            "no PTT-on may be enqueued while ptt_sync_gate is held"
        );
        // Stand-in for the spot QSY's enqueue under the gate.
        bus.send_message(ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Hamlib,
            MessageType::RigControl(RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: 14_074_000,
            }),
            Instant::now(),
        ))
        .await
        .unwrap();
        drop(held);
        assert_eq!(
            task.await.unwrap(),
            ManualPttPress::KeyDown(SendIfOutcome::Enqueued)
        );
        assert!(matches!(
            hamlib_rx.try_recv().unwrap().message_type,
            MessageType::RigControl(RigControlMessage::SetFrequency { .. })
        ));
        assert!(matches!(
            hamlib_rx.try_recv().unwrap().message_type,
            MessageType::RigControl(RigControlMessage::SetPtt { state: true })
        ));
    }

    /// PAN-287 / PAN-202: the manual key-down's refusal runs after the
    /// `ptt_sync_gate` wait, never before it, so a gate another task flips
    /// while the key-down waits (an SWR trip's `tx_halt`, a supervisor
    /// restart inhibit) still refuses it.
    #[tokio::test]
    async fn manual_key_down_evaluates_its_refusal_after_the_gate_wait() {
        use crate::message_bus::MessageBus;
        let bus = MessageBus::new(16).unwrap();
        let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let refuse = Arc::new(AtomicBool::new(false));
        let held = gate.clone().lock_owned().await;
        let task = {
            let (bus, gate, refuse) = (bus.clone(), gate.clone(), refuse.clone());
            tokio::spawn(async move {
                manual_ptt_toggle(
                    &bus,
                    &gate,
                    &AtomicBool::new(false),
                    &AtomicBool::new(false),
                    || {
                        refuse
                            .load(Ordering::Acquire)
                            .then(|| "Can't key PTT — TX policy is Disabled".to_string())
                    },
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        refuse.store(true, Ordering::Release);
        drop(held);
        assert_eq!(
            task.await.unwrap(),
            ManualPttPress::Refused("Can't key PTT — TX policy is Disabled".to_string())
        );
        assert!(
            hamlib_rx.try_recv().is_err(),
            "a refused key-down enqueues nothing"
        );
    }

    /// Batch 94: the relay's snapshot→banner mapping must carry every
    /// QSO-detail field through field-for-field — a dropped field here
    /// silently renders as "---" in the panel.
    #[test]
    fn map_qso_snapshot_item_carries_all_detail_fields() {
        let started = UtcTimestamp::now() - SignedDuration::from_secs(30);
        let tx_at = started + SignedDuration::from_secs(15);
        let rx_at = started + SignedDuration::from_secs(28);
        let item = crate::message_bus::ActiveQsoSnapshotItem {
            their_callsign: "JA1ABC".to_string(),
            state: "sending rpt".to_string(),
            started_at: started,
            frequency_hz: 1500.0,
            tx_parity: Some(pancetta_core::slot::SlotParity::Odd),
            last_tx_text: Some("JA1ABC K5ARH EM10".to_string()),
            last_tx_at: Some(tx_at),
            last_rx_text: Some("K5ARH JA1ABC -12".to_string()),
            last_rx_at: Some(rx_at),
            snr_rx: Some(-12),
            report_sent: Some(-8),
            report_received: Some(-12),
            exchange_count: 2,
            qso_id: "11111111-1111-1111-1111-111111111111".to_string(),
            initiated_by: "Manual".to_string(),
            ladder_labels: vec!["Grid".to_string(), "Rpt".to_string()],
            ladder_ours: vec![true, false],
            ladder_index: 1,
            now_line: "waiting".to_string(),
            next_line: "their signal report".to_string(),
            call_count: 4,
            max_calls: 10,
            watchdog_deadline: Some(started + SignedDuration::from_mins(5)),
            dx_last_activity: None,
            hound: false,
            pending_freq_drift_hz: Some(937.5),
            pending_freq_drift_since: Some(started),
        };
        let banner = map_qso_snapshot_item(&item);
        assert_eq!(banner.qso_id, "11111111-1111-1111-1111-111111111111");
        assert_eq!(banner.pending_freq_drift_hz, Some(937.5));
        assert_eq!(banner.pending_freq_drift_since, Some(started));
        assert_eq!(banner.initiated_by, "Manual");
        assert_eq!(banner.ladder_index, 1);
        assert_eq!(banner.now_line, "waiting");
        assert_eq!(banner.their_callsign, "JA1ABC");
        assert_eq!(banner.state, "sending rpt");
        assert_eq!(banner.started_at, started);
        assert_eq!(banner.frequency_hz, 1500.0);
        assert_eq!(banner.tx_parity, Some(pancetta_core::slot::SlotParity::Odd));
        assert_eq!(banner.last_tx_text.as_deref(), Some("JA1ABC K5ARH EM10"));
        assert_eq!(banner.last_tx_at, Some(tx_at));
        assert_eq!(banner.last_rx_text.as_deref(), Some("K5ARH JA1ABC -12"));
        assert_eq!(banner.last_rx_at, Some(rx_at));
        assert_eq!(banner.snr_rx, Some(-12));
        assert_eq!(banner.report_sent, Some(-8));
        assert_eq!(banner.report_received, Some(-12));
        assert_eq!(banner.exchange_count, 2);
        // Batch 2 #1: watchdog fields carry through.
        assert_eq!(banner.call_count, 4);
        assert_eq!(banner.max_calls, 10);
        assert_eq!(
            banner.watchdog_deadline,
            Some(started + SignedDuration::from_mins(5))
        );
    }

    /// Fresh QSO with no traffic yet: None/0 detail fields map through
    /// unchanged (the panel renders placeholders).
    #[test]
    fn map_qso_snapshot_item_handles_empty_details() {
        let item = crate::message_bus::ActiveQsoSnapshotItem {
            their_callsign: "W1AW".to_string(),
            state: "→ called".to_string(),
            started_at: UtcTimestamp::now(),
            frequency_hz: 900.0,
            tx_parity: None,
            last_tx_text: None,
            last_tx_at: None,
            last_rx_text: None,
            last_rx_at: None,
            snr_rx: None,
            report_sent: None,
            report_received: None,
            exchange_count: 0,
            qso_id: "22222222-2222-2222-2222-222222222222".to_string(),
            initiated_by: "Auto".to_string(),
            ladder_labels: Vec::new(),
            ladder_ours: Vec::new(),
            ladder_index: 0,
            now_line: String::new(),
            next_line: String::new(),
            call_count: 0,
            max_calls: 0,
            watchdog_deadline: None,
            dx_last_activity: None,
            hound: false,
            pending_freq_drift_hz: None,
            pending_freq_drift_since: None,
        };
        let banner = map_qso_snapshot_item(&item);
        assert!(banner.last_tx_text.is_none());
        assert!(banner.last_rx_text.is_none());
        assert!(banner.snr_rx.is_none());
        assert!(banner.report_sent.is_none());
        assert!(banner.report_received.is_none());
        assert_eq!(banner.exchange_count, 0);
    }

    /// Layer 2 Recent-QSOs relay: a completed outcome carries every field
    /// through field-for-field, mirroring
    /// `map_qso_snapshot_item_carries_all_detail_fields` above.
    #[test]
    fn map_recent_qso_outcome_carries_completed_fields() {
        let ts = UtcTimestamp::now();
        let outcome = crate::message_bus::RecentQsoOutcome {
            callsign: "JA1ABC".to_string(),
            qso_uuid: "u-ja1abc".to_string(),
            outcome: crate::message_bus::QsoOutcome::Completed,
            last_state: "Completed".to_string(),
            freq_hz: 1500,
            ts,
            brief_timeline: vec!["QSO with JA1ABC logged (RST -10/-05)".to_string()],
        };
        let mapped = map_recent_qso_outcome(&outcome);
        assert_eq!(mapped.callsign, "JA1ABC");
        assert!(matches!(
            mapped.outcome,
            pancetta_tui::app::QsoOutcome::Completed
        ));
        assert_eq!(mapped.last_state, "Completed");
        assert_eq!(mapped.freq_hz, 1500);
        assert_eq!(mapped.ts, ts);
        assert_eq!(
            mapped.brief_timeline,
            vec!["QSO with JA1ABC logged (RST -10/-05)".to_string()]
        );
    }

    /// A failed outcome carries its `QsoFailureReason` through unconverted.
    #[test]
    fn map_recent_qso_outcome_carries_failure_reason() {
        let outcome = crate::message_bus::RecentQsoOutcome {
            callsign: "W2XYZ".to_string(),
            qso_uuid: "u-w2xyz".to_string(),
            outcome: crate::message_bus::QsoOutcome::Failed(
                pancetta_qso::QsoFailureReason::Timeout,
            ),
            last_state: "Failed".to_string(),
            freq_hz: 900,
            ts: UtcTimestamp::now(),
            brief_timeline: vec!["QSO failed: timeout".to_string()],
        };
        let mapped = map_recent_qso_outcome(&outcome);
        assert!(matches!(
            mapped.outcome,
            pancetta_tui::app::QsoOutcome::Failed(pancetta_qso::QsoFailureReason::Timeout)
        ));
    }

    /// PAN-344 AC3: UUID correlation survives the relay — repeated
    /// callsigns map to distinct UUIDs, and the registry snapshot the relay
    /// forwards keeps each contact's identity and per-target states intact.
    #[test]
    fn pan344_upload_snapshot_mapping_preserves_identity() {
        let mk = |uuid: &str| crate::message_bus::RecentQsoOutcome {
            callsign: "K1ABC".to_string(),
            qso_uuid: uuid.to_string(),
            outcome: crate::message_bus::QsoOutcome::Completed,
            last_state: "Completed".to_string(),
            freq_hz: 14_075_000,
            ts: UtcTimestamp::now(),
            brief_timeline: vec!["Completed".to_string()],
        };
        let a = map_recent_qso_outcome(&mk("u-1"));
        let b = map_recent_qso_outcome(&mk("u-2"));
        assert_eq!(a.callsign, b.callsign);
        assert_ne!(a.qso_uuid, b.qso_uuid, "same callsign, distinct QSOs");
        assert_eq!(a.qso_uuid, "u-1");
        assert_eq!(b.qso_uuid, "u-2");

        // The registry snapshot flows through the typed message unchanged:
        // two same-callsign contacts keep independent per-target states.
        let registry = crate::coordinator::qso_upload_status::UploadStatusRegistry::shared();
        {
            let mut reg = registry.lock().unwrap();
            reg.register(
                "u-1",
                "K1ABC",
                vec![(
                    pancetta_tui::upload_status::UploadTarget::Qrz,
                    pancetta_tui::upload_status::TargetUploadStatus::new(
                        pancetta_tui::upload_status::UploadState::Accepted,
                        "",
                    ),
                )],
            );
            reg.register(
                "u-2",
                "K1ABC",
                vec![(
                    pancetta_tui::upload_status::UploadTarget::Qrz,
                    pancetta_tui::upload_status::TargetUploadStatus::pending("queued"),
                )],
            );
        }
        let snapshot = registry.lock().unwrap().snapshot();
        let msg = pancetta_tui::tui_runner::TuiMessage::QsoUploadStatuses(snapshot);
        let pancetta_tui::tui_runner::TuiMessage::QsoUploadStatuses(statuses) = msg else {
            panic!("typed snapshot message");
        };
        assert_eq!(statuses.len(), 2);
        assert_eq!(statuses[0].uuid, "u-1");
        assert_eq!(statuses[0].callsign, "K1ABC");
        assert_eq!(
            statuses[0].state(pancetta_tui::upload_status::UploadTarget::Qrz),
            Some(pancetta_tui::upload_status::UploadState::Accepted)
        );
        assert_eq!(
            statuses[1].state(pancetta_tui::upload_status::UploadTarget::Qrz),
            Some(pancetta_tui::upload_status::UploadState::Pending)
        );
    }

    fn sample_status(enabled: bool) -> crate::message_bus::AutonomousStatusData {
        crate::message_bus::AutonomousStatusData {
            enabled,
            state: "Hunting".to_string(),
            slot_parity: Some("Odd".to_string()),
            listen_counter: "3/5".to_string(),
            active_qsos: 2,
            max_qsos: 3,
            idle_cycles: 7,
            band_name: "20m".to_string(),
            tx_offset_hz: 1750.0,
        }
    }

    /// Field-for-field forwarding when both the engine and the runtime
    /// gate agree autonomous is on.
    #[test]
    fn map_forwards_all_fields_when_gate_open() {
        let mapped = map_autonomous_status(&sample_status(true), true);
        assert!(mapped.enabled);
        assert_eq!(mapped.state, "Hunting");
        assert_eq!(mapped.slot_parity.as_deref(), Some("Odd"));
        assert_eq!(mapped.listen_counter, "3/5");
        assert_eq!(mapped.active_qsos, 2);
        assert_eq!(mapped.max_qsos, 3);
        assert_eq!(mapped.idle_cycles, 7);
        assert_eq!(mapped.band_name, "20m");
        assert_eq!(mapped.tx_offset_hz, 1750.0);
    }

    /// After Shift+Q the runtime gate is closed but the engine still
    /// reports enabled=true (it keeps internal state for clean resume).
    /// The TUI must show disabled — that's what the station will do.
    #[test]
    fn map_shows_disabled_while_operator_override_active() {
        let mapped = map_autonomous_status(&sample_status(true), false);
        assert!(
            !mapped.enabled,
            "closed runtime gate must render as disabled"
        );
        // Non-enabled fields still forward so the panel keeps context.
        assert_eq!(mapped.state, "Hunting");
    }

    /// Config-disabled engine stays disabled regardless of the gate.
    #[test]
    fn map_engine_disabled_wins_over_open_gate() {
        let mapped = map_autonomous_status(&sample_status(false), true);
        assert!(!mapped.enabled);
    }

    #[test]
    fn pan302_toggle_uses_live_config_permission() {
        use std::sync::atomic::AtomicBool;
        let permission = AtomicBool::new(false);
        let runtime = AtomicBool::new(false);
        assert_eq!(
            super::toggle_autonomous_with_permission(&permission, &runtime),
            Err("Autonomous disabled in config. Set autonomous.enabled=true in pancetta.toml.")
        );
        assert!(!runtime.load(Ordering::Acquire));
        permission.store(true, Ordering::Release);
        assert_eq!(
            super::toggle_autonomous_with_permission(&permission, &runtime),
            Ok(true)
        );
        permission.store(false, Ordering::Release);
        assert!(super::toggle_autonomous_with_permission(&permission, &runtime).is_err());
        assert!(
            runtime.load(Ordering::Acquire),
            "file denial preserves operator intent"
        );
        permission.store(true, Ordering::Release);
        assert_eq!(
            super::toggle_autonomous_with_permission(&permission, &runtime),
            Ok(false)
        );
    }

    /// End-to-end gate semantics for the Shift+Q → `a` recovery path,
    /// exercised the same way the command-forwarding loop does it:
    /// emergency stop stores `false`; ToggleAutonomous flips it back.
    /// (The full async loop isn't unit-testable without a live bus,
    /// but the gate IS the seam — both handlers only touch this one
    /// AtomicBool, which the autonomous loop checks before TX.)
    #[test]
    fn emergency_stop_then_toggle_reopens_gate() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let gate = AtomicBool::new(true); // seeded from config.autonomous.enabled

        // Shift+Q → OperatorEmergencyStop handler:
        gate.store(false, Ordering::Release);
        assert!(!gate.load(Ordering::Acquire), "stop must close the gate");

        // `a` → ToggleAutonomous handler:
        let was = gate.load(Ordering::Acquire);
        gate.store(!was, Ordering::Release);
        assert!(
            gate.load(Ordering::Acquire),
            "toggle after stop must reopen the gate (autonomous resumes)"
        );

        // `a` again disables symmetrically.
        let was = gate.load(Ordering::Acquire);
        gate.store(!was, Ordering::Release);
        assert!(!gate.load(Ordering::Acquire));
    }

    // ---- PAN-341: TX-policy producers ------------------------------------

    use super::TxPolicyCmdCtx;
    use crate::message_bus::{ComponentId, ComponentMessage, MessageBus, MessageType, QsoMessage};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    async fn calibration_fixture(
        auto_enabled: bool,
        capability: Option<pancetta_core::tx_meter::TxMeterCapability>,
    ) -> (
        super::CalibrationCmdCtx,
        crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
        crossbeam_channel::Receiver<ComponentMessage>,
    ) {
        let bus = MessageBus::new(32).unwrap();
        let (_, tx) = bus
            .create_channel(ComponentId::Ft8Transmitter)
            .await
            .unwrap();
        *bus.tx_meter_capability.lock().unwrap() = capability;
        let mut config = pancetta_config::Config::default();
        config.audio.auto_drive.enabled = auto_enabled;
        let (status_tx, status) = crossbeam_channel::bounded(32);
        let ctx = super::CalibrationCmdCtx {
            bus,
            tx_policy: Arc::new(std::sync::atomic::AtomicU8::new(
                pancetta_core::TxPolicy::Full.as_u8(),
            )),
            tx_restart_inhibit: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            drive: Arc::new(super::super::tx_drive::TxDrive::from_config(&config)),
            tune_until: Arc::new(tokio::sync::RwLock::new(None)),
            calibration_until: Arc::new(tokio::sync::RwLock::new(None)),
            operating_frequency_hz: Arc::new(std::sync::atomic::AtomicU64::new(14_074_000)),
            split_tx_hz: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            status_tx,
        };
        (ctx, status, tx)
    }

    fn alc_capability() -> pancetta_core::tx_meter::TxMeterCapability {
        pancetta_core::tx_meter::TxMeterCapability {
            alc: true,
            ..Default::default()
        }
    }

    fn status_text(
        rx: &crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
    ) -> String {
        match rx.try_recv().unwrap() {
            pancetta_tui::tui_runner::TuiMessage::StatusUpdate { status, .. } => status,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn calibration_refuses_when_the_rig_reports_no_alc() {
        let (ctx, status, tx) = calibration_fixture(true, Some(Default::default())).await;
        super::start_drive_calibration(&ctx).await;
        assert_eq!(
            status_text(&status),
            "Can't calibrate — this rig does not report ALC over CAT"
        );
        assert!(tx.try_recv().is_err());
    }

    #[tokio::test]
    async fn calibration_refuses_while_capability_is_unknown() {
        let (ctx, status, tx) = calibration_fixture(true, None).await;
        super::start_drive_calibration(&ctx).await;
        assert_eq!(
            status_text(&status),
            "Can't calibrate — waiting for the rig's meter capability"
        );
        assert!(tx.try_recv().is_err());
    }

    #[tokio::test]
    async fn calibration_refuses_while_tx_policy_blocks_tx() {
        let (ctx, status, tx) = calibration_fixture(true, Some(alc_capability())).await;
        ctx.tx_policy
            .store(pancetta_core::TxPolicy::Disabled.as_u8(), Ordering::Release);
        super::start_drive_calibration(&ctx).await;
        assert_eq!(
            status_text(&status),
            "Can't calibrate — TX is DISABLED (press g to re-enable)"
        );
        assert!(tx.try_recv().is_err());
    }

    #[tokio::test]
    async fn calibration_refuses_while_a_tune_is_running() {
        let (ctx, status, tx) = calibration_fixture(true, Some(alc_capability())).await;
        *ctx.tune_until.write().await =
            Some(tokio::time::Instant::now() + std::time::Duration::from_secs(12));
        super::start_drive_calibration(&ctx).await;
        assert_eq!(status_text(&status), "Can't calibrate — a tune is running");
        assert!(tx.try_recv().is_err());
    }

    #[tokio::test]
    async fn calibration_refuses_while_already_running() {
        let (ctx, status, tx) = calibration_fixture(true, Some(alc_capability())).await;
        *ctx.calibration_until.write().await =
            Some(tokio::time::Instant::now() + std::time::Duration::from_secs(12));
        super::start_drive_calibration(&ctx).await;
        assert_eq!(
            status_text(&status),
            "Drive calibration already running (press h to halt)"
        );
        assert!(tx.try_recv().is_err());
    }

    #[tokio::test]
    async fn calibration_refuses_without_auto_drive() {
        let (ctx, status, tx) = calibration_fixture(false, Some(alc_capability())).await;
        super::start_drive_calibration(&ctx).await;
        assert_eq!(
            status_text(&status),
            "Can't calibrate — set [audio.auto_drive] enabled = true first"
        );
        assert!(tx.try_recv().is_err());
    }

    #[tokio::test]
    async fn calibration_start_sends_the_request_and_arms_the_deadline() {
        let (ctx, status, tx) = calibration_fixture(true, Some(alc_capability())).await;
        let before = tokio::time::Instant::now();
        super::start_drive_calibration(&ctx).await;
        assert!(matches!(
            tx.try_recv().unwrap().message_type,
            MessageType::DriveCalibrationRequest {
                tone_offset_hz: 1500.0
            }
        ));
        assert!(ctx
            .calibration_until
            .read()
            .await
            .is_some_and(|t| t >= before + std::time::Duration::from_secs(12)));
        assert_eq!(
            status_text(&status),
            "Calibrating TX drive on 20 m — stepping up from the floor until ALC onset (h halts)"
        );
    }

    #[tokio::test]
    async fn calibration_start_does_not_arm_if_request_dropped() {
        let (mut ctx, status, _tx) = calibration_fixture(true, Some(alc_capability())).await;
        let replacement = MessageBus::new(1).unwrap();
        *replacement.tx_meter_capability.lock().unwrap() = Some(alc_capability());
        ctx.bus = replacement; // No transmitter route: checked delivery returns false.
        super::start_drive_calibration(&ctx).await;
        assert!(ctx.calibration_until.read().await.is_none());
        assert_eq!(
            status_text(&status),
            "Can't calibrate — transmitter is unavailable"
        );
    }

    struct PolicyFixture {
        ctx: TxPolicyCmdCtx,
        tui: crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
        gateway: crossbeam_channel::Receiver<ComponentMessage>,
        qso: crossbeam_channel::Receiver<ComponentMessage>,
        tx_policy: Arc<std::sync::atomic::AtomicU8>,
    }

    /// The extracted handler context over a fresh bus, parameterized by the
    /// display-feed gate (AC5: the same producer behavior must hold with the
    /// feed enabled and disabled).
    async fn policy_fixture(feed_enabled: bool) -> PolicyFixture {
        let bus = MessageBus::new(32).unwrap();
        let (_, qso) = bus.create_channel(ComponentId::Qso).await.unwrap();
        let (_, gateway) = bus
            .create_channel(ComponentId::RemoteGateway)
            .await
            .unwrap();
        let (tui_tx, tui) = crossbeam_channel::bounded(1000);
        let tx_policy = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_core::TxPolicy::Full.as_u8(),
        ));
        let abort_current_tx = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cq_active = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let tune_until: Arc<tokio::sync::RwLock<Option<tokio::time::Instant>>> =
            Arc::new(tokio::sync::RwLock::new(Some(tokio::time::Instant::now())));
        let tx_halt = super::super::tx_halt::TxHaltHandles {
            abort_current_tx: abort_current_tx.clone(),
            autonomous_enabled: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            tx_policy: tx_policy.clone(),
        };
        let ctx = TxPolicyCmdCtx {
            bus,
            display_feed_enabled: Arc::new(std::sync::atomic::AtomicBool::new(feed_enabled)),
            tx_policy: tx_policy.clone(),
            abort_current_tx,
            tx_halt,
            ptt_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cq_active,
            tune_until,
            calibration_until: Arc::new(tokio::sync::RwLock::new(Some(
                tokio::time::Instant::now() + std::time::Duration::from_secs(12),
            ))),
            tui_msg_tx: tui_tx,
        };
        PolicyFixture {
            ctx,
            tui,
            gateway,
            qso,
            tx_policy,
        }
    }

    fn drain<T>(rx: &crossbeam_channel::Receiver<T>) -> Vec<T> {
        rx.try_iter().collect()
    }

    fn policy_of(f: &PolicyFixture) -> pancetta_core::TxPolicy {
        pancetta_core::TxPolicy::from_u8(f.tx_policy.load(Ordering::Acquire))
    }

    fn gateway_policies(f: &PolicyFixture) -> Vec<pancetta_core::TxPolicy> {
        drain(&f.gateway)
            .into_iter()
            .filter_map(|m| match m.message_type {
                MessageType::TxPolicyStatus { policy } => Some(policy),
                _ => None,
            })
            .collect()
    }

    fn tui_policy_updates(f: &PolicyFixture) -> Vec<pancetta_core::TxPolicy> {
        drain(&f.tui)
            .into_iter()
            .filter_map(|m| match m {
                pancetta_tui::tui_runner::TuiMessage::TxPolicyUpdate { policy } => Some(policy),
                _ => None,
            })
            .collect()
    }

    /// AC1 + AC5: every `g` cycle publishes the RESULTING policy — including
    /// the Disabled → Full recovery — with local effects identical whether
    /// the display feed is on or off, and a gateway message only when it is
    /// on.
    #[tokio::test]
    async fn cycle_tx_policy_publishes_each_transition() {
        for feed_enabled in [true, false] {
            let f = policy_fixture(feed_enabled).await;
            let expected = [
                pancetta_core::TxPolicy::RespondOnly,
                pancetta_core::TxPolicy::Disabled,
                pancetta_core::TxPolicy::Full,
            ];
            for (step, want) in expected.iter().enumerate() {
                super::cycle_tx_policy(&f.ctx).await;

                assert_eq!(policy_of(&f), *want, "step {step} atomic");
                // Local TUI echo survives both gate states (additive-only).
                assert_eq!(tui_policy_updates(&f), vec![*want], "step {step} TUI echo");
                // Gateway inbox: exactly one policy message per press when
                // enabled, none ever when disabled.
                if feed_enabled {
                    assert_eq!(gateway_policies(&f), vec![*want], "step {step} relay");
                } else {
                    assert!(
                        drain(&f.gateway).is_empty(),
                        "step {step}: feed disabled must enqueue nothing"
                    );
                }
                // The Disabled leg keeps its safety effects; the others
                // leave abort/CQ/tune state untouched.
                if *want == pancetta_core::TxPolicy::Disabled {
                    assert!(
                        f.ctx.abort_current_tx.load(Ordering::Acquire),
                        "step {step} abort"
                    );
                    assert!(!f.ctx.cq_active.load(Ordering::Relaxed), "step {step} cq");
                    assert!(f.ctx.tune_until.read().await.is_none(), "step {step} tune");
                    assert!(
                        f.ctx.calibration_until.read().await.is_none(),
                        "step {step} calibration"
                    );
                    assert!(
                        drain(&f.qso).iter().any(|m| matches!(
                            m.message_type,
                            MessageType::QsoMessage(QsoMessage::StopCq)
                        )),
                        "step {step} StopCq"
                    );
                }
            }
        }
    }

    /// AC2 + AC5: Shift+Q publishes Disabled (before the durable QSO
    /// cancellation) while keeping every halt effect, with and without the
    /// display feed.
    #[tokio::test]
    async fn emergency_stop_relays_disabled() {
        for feed_enabled in [true, false] {
            let f = policy_fixture(feed_enabled).await;
            super::emergency_stop(&f.ctx).await;

            // Halt semantics preserved (tx_halt tests pin the sync store).
            assert_eq!(policy_of(&f), pancetta_core::TxPolicy::Disabled);
            assert!(f.ctx.tx_halt.abort_current_tx.load(Ordering::Acquire));
            assert!(!f.ctx.tx_halt.autonomous_enabled.load(Ordering::Acquire));
            assert!(!f.ctx.cq_active.load(Ordering::Relaxed));
            assert!(f.ctx.tune_until.read().await.is_none());
            assert!(f.ctx.calibration_until.read().await.is_none());
            assert_eq!(
                tui_policy_updates(&f),
                vec![pancetta_core::TxPolicy::Disabled]
            );
            let qso = drain(&f.qso);
            assert!(
                qso.iter().any(|m| matches!(
                    m.message_type,
                    MessageType::QsoMessage(QsoMessage::CancelAllQsos)
                )),
                "{qso:?}"
            );
            if feed_enabled {
                assert_eq!(
                    gateway_policies(&f),
                    vec![pancetta_core::TxPolicy::Disabled]
                );
            } else {
                assert!(drain(&f.gateway).is_empty());
            }
        }
    }

    /// Batch 95: the TUI's worked-before flag and the autonomous
    /// scorer's duplicate penalty must come from the SAME lookup with
    /// the SAME semantics. Exercise both through the shared
    /// CachedStationLookup and assert they agree on every case.
    #[test]
    fn worked_before_matches_scorer_duplicate_semantics() {
        use pancetta_qso::priority::WorkedStationLookup;
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        lookup.seed_dated_worked(vec![
            (
                "20m".into(),
                "ja1abc".into(),
                UtcTimestamp::now() - SignedDuration::from_hours(24 * 90),
            ),
            ("40m".into(), "JA1XYZ".into(), UtcTimestamp::now()),
        ]);

        let cases = [
            ("JA1ABC", 14_074_000.0),   // worked, same band → true
            ("ja1abc", 14_074_000.0),   // case-insensitive → true
            ("JA1ABC", 7_074_000.0),    // other band → false (band-scoped)
            ("JA1ABC/P", 14_074_000.0), // suffix NOT stripped → false (matches scorer)
            ("DL5XYZ", 14_074_000.0),   // never worked → false
            ("JA1XYZ", 7_074_000.0),
            ("JA1XYZ", 14_074_000.0),
        ];
        let scorer = pancetta_qso::priority::PriorityScorer::new(
            pancetta_qso::priority::PriorityWeights::default(),
            Box::new(lookup.clone()),
        );
        for (call, freq) in cases {
            assert_eq!(
                worked_before_for(&lookup, Some(call), freq),
                scorer
                    .score_tiered_explained(call, None, -10, freq)
                    .factors
                    .worked_on_band
            );
            assert_eq!(
                worked_before_for(&lookup, Some(call), freq),
                lookup.is_duplicate(call, freq),
                "TUI and scorer disagree for {} at {} Hz",
                call,
                freq
            );
        }

        // Spot checks on the actual values.
        assert!(worked_before_for(&lookup, Some("JA1ABC"), 14_074_000.0));
        assert!(worked_before_for(&lookup, Some("ja1abc"), 14_074_000.0));
        assert!(!worked_before_for(&lookup, Some("JA1ABC"), 7_074_000.0));
        assert!(!worked_before_for(&lookup, Some("JA1ABC/P"), 14_074_000.0));
    }

    /// Unparsed decodes (no callsign) and empty strings are never
    /// flagged as worked.
    #[test]
    fn worked_before_handles_missing_callsign() {
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        lookup.record_worked("K1ABC", "20m");
        assert!(!worked_before_for(&lookup, None, 14_074_000.0));
        assert!(!worked_before_for(&lookup, Some(""), 14_074_000.0));
    }

    /// A QSO completing mid-session (record_worked) must flip the flag
    /// for subsequent decodes — the live-update path, not just the
    /// startup seed.
    #[test]
    fn worked_before_updates_live_on_record_worked() {
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        assert!(!worked_before_for(&lookup, Some("VK2DEF"), 14_074_000.0));
        lookup.record_worked("VK2DEF", "20m");
        assert!(worked_before_for(&lookup, Some("VK2DEF"), 14_074_000.0));
    }

    /// Display priority scorer must produce DISTINCT scores for stations
    /// with different rarity/SNR signals — verifying the relay thread's
    /// PriorityScorer produces continuous f64 values that map to varied
    /// [0,1000] display scores rather than the historic 0/500/1000 buckets.
    #[test]
    fn relay_display_scorer_produces_distinct_scores() {
        use pancetta_qso::priority::{PriorityScorer, PriorityWeights};
        use pancetta_qso::DxEvaluator;

        let lookup = crate::priority_evaluator::CachedStationLookup::new();

        // Set up: rare station in needed-DXCC set.
        let mut needed = std::collections::HashSet::new();
        needed.insert("JA".to_string());
        lookup.update_needed_dxcc(needed);
        let mut rarity = std::collections::HashMap::new();
        rarity.insert("JA1ABC".to_string(), 0.85); // high rarity
        rarity.insert("W1XYZ".to_string(), 0.2); // low rarity
        lookup.update_rarity_scores(rarity);

        let scorer = PriorityScorer::new(PriorityWeights::default(), Box::new(lookup));

        let score_needed_rare = scorer.evaluate_cq("JA1ABC", Some("PM95"), -10, 14_074_000.0);
        let score_plain_common = scorer.evaluate_cq("W1XYZ", Some("FN20"), -22, 14_074_000.0);
        let score_plain_moderate = scorer.evaluate_cq("W1XYZ", Some("FN20"), -5, 14_074_000.0);

        // Needed+rare must clearly outrank plain common.
        assert!(
            score_needed_rare > score_plain_common,
            "needed+rare ({score_needed_rare:.3}) must outrank plain common ({score_plain_common:.3})"
        );

        // Two plain stations at different SNR must score differently (continuous).
        assert!(
            score_plain_moderate > score_plain_common,
            "SNR -5 ({score_plain_moderate:.3}) must outrank SNR -22 ({score_plain_common:.3})"
        );

        // The scores must NOT be the same as the old coarse buckets (0.0/0.5/1.0).
        assert!(
            score_needed_rare > 0.0 && score_needed_rare < 1.0,
            "score must be a continuous value in (0,1), got {score_needed_rare}"
        );

        // Map to display u32 — should produce distinct values, not all-zero.
        let display_needed_rare = (score_needed_rare * 1000.0).round() as u32;
        let display_plain_common = (score_plain_common * 1000.0).round() as u32;
        assert_ne!(
            display_needed_rare, display_plain_common,
            "display scores must be distinct: {display_needed_rare} vs {display_plain_common}"
        );
    }
    async fn receive_gain_worker_status(
        rx: &crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
    ) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(pancetta_tui::tui_runner::TuiMessage::StatusUpdate { status, .. }) =
                    rx.try_recv()
                {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn receive_gain_worker_saves_serially_and_reloads_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep this comment\n[station]\ncallsign = \"W1AW\"\n",
        )
        .unwrap();
        let config = Arc::new(tokio::sync::RwLock::new(pancetta_config::Config::default()));
        let (write_tx, write_handle) = spawn_config_file_write_worker();
        let (status_tx, status_rx) = crossbeam_channel::unbounded();
        let (tx, handle) = spawn_receive_gain_preset_mutation_worker(
            config.clone(),
            write_tx,
            status_tx,
            path.clone(),
            true,
        );
        tx.send((
            "15m".into(),
            pancetta_config::rig::ReceiveGainPreset {
                preamp_db: 20,
                attenuator_db: 0,
            },
        ))
        .unwrap();
        tx.send((
            "10m".into(),
            pancetta_config::rig::ReceiveGainPreset {
                preamp_db: 10,
                attenuator_db: 6,
            },
        ))
        .unwrap();
        assert_eq!(
            receive_gain_worker_status(&status_rx).await,
            "Saved 15m receive-gain preset: preamp AMP2 (20 dB), attenuator 0 dB"
        );
        assert!(receive_gain_worker_status(&status_rx)
            .await
            .starts_with("Saved 10m"));
        drop(tx);
        handle.await.unwrap().unwrap();
        write_handle.await.unwrap().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep this comment"));
        let reloaded: pancetta_config::Config = toml::from_str(&text).unwrap();
        let presets = reloaded.rig.receive_gain_presets.unwrap();
        assert_eq!(presets["15m"].preamp_db, 20);
        assert_eq!(presets["10m"].attenuator_db, 6);
        assert_eq!(
            config
                .read()
                .await
                .rig
                .receive_gain_presets
                .as_ref()
                .unwrap(),
            &presets
        );
        // The mutation commits the running config too, so the next band
        // crossing uses the just-saved preset without a process restart.
        use pancetta_hamlib::RigControl;
        let rig = pancetta_hamlib::MockRig::new(pancetta_hamlib::MockRigConfig::default());
        rig.connect().await.unwrap();
        let mut last_band = Some(pancetta_core::Band::Band20m);
        super::super::hamlib::apply_receive_gain_preset(&rig, &config, &mut last_band, 21_074_000)
            .await;
        assert_eq!(rig.get_preamp().await.unwrap(), 20);
        assert_eq!(rig.get_attenuator().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn receive_gain_worker_rejects_non_toml_and_failed_write() {
        let dir = tempfile::tempdir().unwrap();
        for is_toml in [false, true] {
            let path = dir
                .path()
                .join(if is_toml { "bad.toml" } else { "config.json" });
            std::fs::write(&path, if is_toml { "invalid = [" } else { "{}" }).unwrap();
            let before = std::fs::read_to_string(&path).unwrap();
            let config = Arc::new(tokio::sync::RwLock::new(pancetta_config::Config::default()));
            let (write_tx, write_handle) = spawn_config_file_write_worker();
            let (status_tx, status_rx) = crossbeam_channel::unbounded();
            let (tx, handle) = spawn_receive_gain_preset_mutation_worker(
                config.clone(),
                write_tx,
                status_tx,
                path.clone(),
                is_toml,
            );
            tx.send((
                "15m".into(),
                pancetta_config::rig::ReceiveGainPreset {
                    preamp_db: 20,
                    attenuator_db: 0,
                },
            ))
            .unwrap();
            let status = receive_gain_worker_status(&status_rx).await;
            assert!(if is_toml {
                status.starts_with("Could not save gain preset:")
            } else {
                status == "Gain presets aren't supported for a non-TOML config file"
            });
            assert!(config.read().await.rig.receive_gain_presets.is_none());
            assert_eq!(std::fs::read_to_string(path).unwrap(), before);
            drop(tx);
            handle.await.unwrap().unwrap();
            write_handle.await.unwrap().unwrap();
        }
    }

    #[test]
    fn receive_gain_response_requires_matching_pending_request() {
        let pending = std::sync::Mutex::new(Some((21_074_000, Instant::now(), 2)));
        assert!(!take_pending_gain_save(&pending, 28_074_000, 2));
        // The previous request timed out, and a second save on the same
        // dial is waiting. Its late response cannot complete the new save.
        assert!(!take_pending_gain_save(&pending, 21_074_000, 1));
        assert!(take_pending_gain_save(&pending, 21_074_000, 2));
        assert!(!take_pending_gain_save(&pending, 21_074_000, 2));
        let slow = std::sync::Mutex::new(Some((
            21_074_000,
            Instant::now() - Duration::from_secs(11),
            3,
        )));
        assert!(take_pending_gain_save(&slow, 21_074_000, 3));
    }
}

/// PAN-389: map a TUI waterfall command to the session update to persist,
/// with the running `[ui.waterfall]` value as the baseline. `None` for every
/// other command.
pub(super) fn waterfall_session_update(
    cmd: &pancetta_tui::tui_runner::TuiCommand,
    config_waterfall: &pancetta_config::ui::WaterfallDisplayConfig,
) -> Option<super::session_state::SessionChoiceUpdate> {
    use pancetta_tui::tui_runner::TuiCommand;
    match cmd {
        TuiCommand::SetWaterfallGain { gain_db } => {
            Some(super::session_state::SessionChoiceUpdate::WaterfallGain {
                choice: *gain_db,
                config_at_save: config_waterfall.gain_db,
            })
        }
        TuiCommand::SetWaterfallPalette { palette } => Some(
            super::session_state::SessionChoiceUpdate::WaterfallPalette {
                choice: *palette,
                config_at_save: config_waterfall.palette,
            },
        ),
        _ => None,
    }
}

// Store before publishing shutdown, independently of who collects the task handle.
pub(super) fn record_tui_failure(
    failure: &std::sync::Mutex<Option<String>>,
    result: &anyhow::Result<()>,
) {
    if let Err(error) = result {
        failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| format!("{error:#}"));
    }
}

#[cfg(test)]
#[path = "tui_relay/tests/select_rig_ptt_tests.rs"]
mod select_rig_ptt_tests;

#[cfg(test)]
#[path = "tui_relay/tests/waterfall_session_tests.rs"]
mod waterfall_session_tests;

#[cfg(test)]
#[path = "tui_relay/tests/decode_dt_scale_tests.rs"]
mod decode_dt_scale_tests;
#[cfg(test)]
#[path = "tui_relay/tests/external_decode_tests.rs"]
mod external_decode_tests;

#[cfg(test)]
#[path = "tui_relay/tests/auto_drive_tests.rs"]
mod auto_drive_tests;

#[cfg(test)]
#[path = "tui_relay/tests/manual_ptt_toggle_tests.rs"]
mod manual_ptt_toggle_tests;

#[cfg(test)]
#[path = "tui_relay/tests/dx_hunter_config_tests.rs"]
mod dx_hunter_config_tests;

#[cfg(test)]
#[path = "tui_relay/tests/heading_tests.rs"]
mod heading_tests;

#[cfg(test)]
#[path = "tui_relay/tests/emergency_stop_unkey_tests.rs"]
mod emergency_stop_unkey_tests;

#[cfg(test)]
#[path = "tui_relay/tests/never_call_add_tests.rs"]
mod never_call_add_tests;
