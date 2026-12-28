//! PAN-571: the plain, line-by-line front end for screen-reader operators.
//!
//! `pancetta --plain` runs this in place of the full-screen TUI at the one
//! front-end spawn site in the coordinator. It reads the same `TuiMessage`
//! stream, sends the same `TuiCommand` values into the same command task,
//! and stamps the same presence atomic, so every presence, policy and
//! transmit gate applies unchanged: it holds only a `Sender<TuiCommand>` and
//! the presence atomic, never a path to the transmitter (I46).
//!
//! Output is one printable-ASCII line per event, never redrawn: decodes
//! (quiet by default: callers, then needed stations), transmit start and
//! end, each QSO step, refusals and coordinator status lines. Input is one
//! typed command per line (`help`, `list`, `needed`, `call N`, `cq`, `stop`,
//! `estop`, `band 20m`, `status`, `quiet`, `all`, `quit`).

pub mod command;
pub mod quiet;
pub mod text;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use tracing::warn;

use crate::app::{ActivePanel, App, DecodedMessageView};
use crate::config::Config;
use crate::tui_runner::{TuiCommand, TuiMessage};
use command::PlainCommand;
use quiet::PeriodDecode;
use text::{fold, DecodeFlags};

/// A period flushes this long after its last decode.
pub const FLUSH_GAP: Duration = Duration::from_millis(1000);
/// A period flushes at the latest this long after its first decode.
pub const FLUSH_MAX: Duration = Duration::from_millis(5000);
/// `list` reads at most this many station lines.
pub const LIST_MAX: usize = 20;
/// `list` and `needed` cover the pending period and the last two flushed.
const RECENT_PERIODS: u64 = 3;
/// ...and only stations decoded within this long (three FT8 periods plus
/// slack), so a quiet band never reads old stations as heard recently.
const RECENT_MAX: Duration = Duration::from_secs(60);

/// One event from the stdin reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// One typed line, without its line ending.
    Line(String),
    /// End of input (or a read error).
    Eof,
}

/// Read lines from `reader` on a detached thread. Invalid UTF-8 is decoded
/// lossily, so it can never end the session; end of file or a read error
/// sends [`InputEvent::Eof`] and ends the thread. The thread is detached
/// (a blocking-pool reader would hold the process open until the pipe
/// closes).
pub fn spawn_input_reader<R: Read + Send + 'static>(reader: R) -> Receiver<InputEvent> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let _detached = std::thread::Builder::new()
        .name("plain-stdin".to_string())
        .spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(InputEvent::Eof);
                        return;
                    }
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf)
                            .trim_end_matches(['\r', '\n'])
                            .to_string();
                        if tx.send(InputEvent::Line(line)).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    rx
}

/// Quiet (callers and needed stations) or all decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Read only callers and needed stations (the default).
    Quiet,
    /// Read every decode.
    All,
}

/// The latest decode of one station.
#[derive(Debug, Clone)]
struct Heard {
    view: DecodedMessageView,
    flags: DecodeFlags,
    period: u64,
    at: Instant,
}

/// Counts of the last flushed period, for `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeriodCounts {
    total: usize,
    needed: usize,
    callers: usize,
}

/// The plain front end's state: a real [`App`] (so `call N` makes Space's
/// decision through `App::space_outcome`), the command sender, the presence
/// atomic, and what has been printed.
pub struct PlainFrontEnd<W: Write> {
    app: App,
    out: W,
    message_tx: Sender<TuiCommand>,
    last_input_ms: Arc<AtomicU64>,
    lookup: Option<Arc<dyn crate::dx_need::DxNeedLookup>>,
    mode: OutputMode,
    /// Station number `n` is `numbers[n - 1]` (upper-case callsign).
    numbers: Vec<String>,
    number_of: HashMap<String, usize>,
    heard: HashMap<String, Heard>,
    pending: Vec<DecodedMessageView>,
    pending_first: Option<Instant>,
    pending_last: Option<Instant>,
    period: u64,
    last_counts: Option<PeriodCounts>,
    band_key: (usize, String),
    tx_active: Option<bool>,
    last_sending: Option<String>,
    qso_steps: HashMap<String, (String, usize)>,
    pending_calls: HashSet<String>,
    last_status: HashMap<String, String>,
    last_coded: HashMap<u32, String>,
    last_policy: Option<pancetta_core::TxPolicy>,
    last_autonomous: Option<bool>,
    output_failed: bool,
    done: bool,
}

impl<W: Write> PlainFrontEnd<W> {
    /// A front end over `app`, writing to `out`. The App's view is set to
    /// Operate in memory so the Hunt filter never hides a numbered row.
    pub fn new(
        mut app: App,
        out: W,
        message_tx: Sender<TuiCommand>,
        last_input_ms: Arc<AtomicU64>,
        lookup: Option<Arc<dyn crate::dx_need::DxNeedLookup>>,
    ) -> Self {
        app.active_view = crate::view::ActiveView::Operate;
        let band_key = (app.current_band_index, app.station_info.mode.clone());
        Self {
            app,
            out,
            message_tx,
            last_input_ms,
            lookup,
            mode: OutputMode::Quiet,
            numbers: Vec::new(),
            number_of: HashMap::new(),
            heard: HashMap::new(),
            pending: Vec::new(),
            pending_first: None,
            pending_last: None,
            period: 0,
            last_counts: None,
            band_key,
            tx_active: None,
            last_sending: None,
            qso_steps: HashMap::new(),
            pending_calls: HashSet::new(),
            last_status: HashMap::new(),
            last_coded: HashMap::new(),
            last_policy: None,
            last_autonomous: None,
            output_failed: false,
            done: false,
        }
    }

    /// The App the front end drives.
    pub fn app(&self) -> &App {
        &self.app
    }

    /// The App, mutably (tests seed state through it).
    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    /// The current output mode.
    pub fn mode(&self) -> OutputMode {
        self.mode
    }

    /// The callsign numbered `n`, if any.
    pub fn station_number(&self, call: &str) -> Option<usize> {
        self.number_of.get(&call.to_ascii_uppercase()).copied()
    }

    /// `true` once the front end has halted and asked to quit.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// The writer, for tests that capture output.
    pub fn into_output(self) -> W {
        self.out
    }

    /// Write one folded line. A write failure halts and quits once: an
    /// operator who can no longer hear the station must not leave it
    /// transmitting.
    fn say(&mut self, line: &str) {
        if self.output_failed {
            return;
        }
        let folded = fold(line);
        let ok = writeln!(self.out, "{folded}").is_ok() && self.out.flush().is_ok();
        if !ok {
            self.output_failed = true;
            warn!("plain front end: output failed; halting transmit and quitting");
            let _ = self.halt_and_quit();
        }
    }

    /// Send one command; `false` when the command channel is closed.
    ///
    /// Sending forgets the last status text of every component, so the
    /// coordinator's answer to this command is read even when it repeats
    /// the previous answer word for word (a second `cq` refused by the same
    /// TX policy). Unsolicited repeats between commands stay quiet.
    fn send(&mut self, command: TuiCommand) -> bool {
        self.last_status.clear();
        self.last_coded.clear();
        let delivered = self.message_tx.send(command).is_ok();
        if !delivered {
            warn!("plain front end: command channel closed");
        }
        delivered
    }

    /// `StopTx` then `Quit`, and end the loop. Returns whether `StopTx`
    /// reached the command channel.
    fn halt_and_quit(&mut self) -> bool {
        if self.done {
            return true;
        }
        let stopped = self.send(TuiCommand::StopTx);
        self.send(TuiCommand::Quit);
        self.done = true;
        stopped
    }

    /// The line after a `StopTx`: never claim a stop that was not sent.
    fn say_stop_result(&mut self, delivered: bool) {
        if delivered {
            self.say("transmit stopped");
        } else {
            self.say("could not stop transmit: command channel closed");
        }
    }

    /// The banner and the band line, printed once at start.
    pub fn start(&mut self) {
        self.say("pancetta plain mode. Type help for the list of commands.");
        let band = text::band_line(&self.app);
        self.say(&band);
    }

    /// The shutdown flag was set by someone else: print `exiting` once.
    pub fn on_shutdown(&mut self) {
        if !self.done {
            self.say("exiting");
            self.done = true;
        }
    }

    // ------------------------------------------------------------------
    // Messages from the coordinator
    // ------------------------------------------------------------------

    /// Apply one coordinator message to the App (through the same
    /// `App::apply_message` the TUI uses) and print what it means. Never
    /// stamps presence.
    pub async fn on_message(&mut self, message: TuiMessage, now: Instant) {
        let mut lines: Vec<String> = Vec::new();
        let mut decode: Option<DecodedMessageView> = None;
        match &message {
            TuiMessage::DecodedMessage(view) => {
                if !view.is_own_tx {
                    decode = Some(view.clone());
                }
            }
            TuiMessage::TxStatus { active } => {
                match (self.tx_active, *active) {
                    (Some(false) | None, true) => lines.push("transmit started".to_string()),
                    (Some(true), false) => lines.push("transmit ended".to_string()),
                    _ => {}
                }
                self.tx_active = Some(*active);
            }
            TuiMessage::TxQueueUpdate { sending, .. } => {
                let text = sending.as_ref().map(|s| s.text.clone());
                if let Some(t) = &text {
                    if self.last_sending.as_deref() != Some(t.as_str()) {
                        lines.push(format!("sending {t}"));
                    }
                }
                self.last_sending = text;
            }
            TuiMessage::ActiveQsosUpdate {
                qsos,
                pending_calls,
            } => {
                let mut seen = HashSet::new();
                for q in qsos {
                    seen.insert(q.qso_id.clone());
                    let key = (q.state.clone(), q.ladder_index);
                    let step = match q.ladder_labels.get(q.ladder_index) {
                        Some(label) => format!(
                            ", step {} of {}: {}",
                            q.ladder_index + 1,
                            q.ladder_labels.len(),
                            label
                        ),
                        None => String::new(),
                    };
                    match self.qso_steps.get(&q.qso_id) {
                        None => lines.push(format!(
                            "QSO with {} started: {}{}",
                            q.their_callsign, q.state, step
                        )),
                        Some(prev) if *prev != key => lines.push(format!(
                            "QSO with {}: {}{}",
                            q.their_callsign, q.state, step
                        )),
                        Some(_) => {}
                    }
                    self.qso_steps.insert(q.qso_id.clone(), key);
                }
                self.qso_steps.retain(|id, _| seen.contains(id));
                let calls: HashSet<String> = pending_calls
                    .iter()
                    .map(|p| p.callsign.to_ascii_uppercase())
                    .collect();
                for p in pending_calls {
                    if !self
                        .pending_calls
                        .contains(&p.callsign.to_ascii_uppercase())
                    {
                        lines.push(format!("call to {} queued", p.callsign));
                    }
                }
                self.pending_calls = calls;
            }
            TuiMessage::QsoHistoryEntry {
                call_sign,
                band,
                success,
                reason,
                ..
            } => {
                if *success {
                    lines.push(format!("QSO with {call_sign} on {band} complete"));
                } else {
                    match reason {
                        Some(r) => lines.push(format!("QSO with {call_sign} on {band} ended: {r}")),
                        None => lines.push(format!("QSO with {call_sign} on {band} ended")),
                    }
                }
            }
            TuiMessage::StatusUpdate {
                component,
                status,
                level,
            } => {
                if self.last_status.get(component) != Some(status) {
                    self.last_status.insert(component.clone(), status.clone());
                    lines.push(level_line(*level, status));
                }
            }
            TuiMessage::CodedStatusUpdate {
                status,
                level,
                code,
                ..
            } => {
                if self.last_coded.get(code) != Some(status) {
                    self.last_coded.insert(*code, status.clone());
                    lines.push(level_line(*level, status));
                }
            }
            TuiMessage::Error { message, .. } => lines.push(format!("error: {message}")),
            TuiMessage::TxPolicyUpdate { policy } => {
                if self.last_policy != Some(*policy) {
                    self.last_policy = Some(*policy);
                    lines.push(format!("transmit policy {}", text::policy_words(*policy)));
                }
            }
            TuiMessage::AutonomousStatusUpdate(status) => {
                if self.last_autonomous != Some(status.enabled) {
                    self.last_autonomous = Some(status.enabled);
                    lines.push(
                        if status.enabled {
                            "autonomous on"
                        } else {
                            "autonomous off"
                        }
                        .to_string(),
                    );
                }
            }
            TuiMessage::AlertBell => lines.push("alert".to_string()),
            _ => {}
        }

        self.app.apply_message(message).await;

        for line in lines {
            self.say(&line);
        }
        // A band or mode change from the coordinator (rig QSY, mode switch)
        // restarts the station numbers.
        let key = (
            self.app.current_band_index,
            self.app.station_info.mode.clone(),
        );
        if key != self.band_key {
            self.band_key = key;
            self.reset_numbers();
            let band = text::band_line(&self.app);
            self.say(&format!("{band}. Station numbers start again."));
        }
        if let Some(view) = decode {
            self.note_decode(view, now);
        }
    }

    fn reset_numbers(&mut self) {
        self.numbers.clear();
        self.number_of.clear();
        self.heard.clear();
        self.pending.clear();
        self.pending_first = None;
        self.pending_last = None;
    }

    fn number_for(&mut self, call: &str) -> usize {
        let key = call.to_ascii_uppercase();
        if let Some(n) = self.number_of.get(&key) {
            return *n;
        }
        self.numbers.push(key.clone());
        let n = self.numbers.len();
        self.number_of.insert(key, n);
        n
    }

    fn note_decode(&mut self, view: DecodedMessageView, now: Instant) {
        if let Some(call) = view.call_sign.as_deref().filter(|c| !c.is_empty()) {
            let call = call.to_string();
            self.number_for(&call);
            let flags = DecodeFlags::for_view(&self.app, &view);
            self.heard.insert(
                call.to_ascii_uppercase(),
                Heard {
                    view: view.clone(),
                    flags,
                    period: self.period,
                    at: now,
                },
            );
        }
        if self.pending_first.is_none() {
            self.pending_first = Some(now);
        }
        self.pending_last = Some(now);
        self.pending.push(view);
    }

    // ------------------------------------------------------------------
    // The period flush
    // ------------------------------------------------------------------

    /// Flush the pending period when it is due, and prune expired status
    /// text. Uses only `Instant`s: no slot arithmetic (I43).
    pub fn tick(&mut self, now: Instant) {
        let due = match (self.pending_first, self.pending_last) {
            (Some(first), Some(last)) => {
                now.duration_since(last) >= FLUSH_GAP || now.duration_since(first) >= FLUSH_MAX
            }
            _ => false,
        };
        if due {
            self.flush_period();
        }
        self.app.prune_status();
    }

    fn flush_period(&mut self) {
        if let Some(lookup) = self.lookup.clone() {
            self.app.refresh_dx_need(Some(lookup.as_ref()));
        }
        let views = std::mem::take(&mut self.pending);
        self.pending_first = None;
        self.pending_last = None;
        let flags: Vec<DecodeFlags> = views
            .iter()
            .map(|v| DecodeFlags::for_view(&self.app, v))
            .collect();
        let decodes: Vec<PeriodDecode> = views
            .iter()
            .zip(&flags)
            .map(|(v, f)| PeriodDecode {
                calling_us: f.calling_us,
                needed: f.needed,
                atno: f.atno,
                priority_score: v.priority_score,
                snr: v.snr,
            })
            .collect();
        self.last_counts = Some(PeriodCounts {
            total: decodes.len(),
            needed: decodes.iter().filter(|d| d.needed).count(),
            callers: decodes.iter().filter(|d| d.calling_us).count(),
        });
        let selection = quiet::select_period_lines(&decodes, self.mode == OutputMode::All);
        for i in selection.lines {
            let view = &views[i];
            let number = view
                .call_sign
                .as_deref()
                .and_then(|c| self.number_of.get(&c.to_ascii_uppercase()).copied());
            let line = text::decode_line(number, &view.message, view.snr, &flags[i]);
            self.say(&line);
        }
        if let Some(summary) = selection.summary {
            self.say(&summary);
        }
        self.period += 1;
    }

    // ------------------------------------------------------------------
    // Typed input
    // ------------------------------------------------------------------

    /// Handle one input event. Every typed line, even an empty or unknown
    /// one, stamps presence before it is parsed, exactly as any TUI key
    /// does; end of input never does.
    pub fn on_input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Line(line) => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                self.last_input_ms.store(now_ms, Ordering::Relaxed);
                let command = command::parse(&line);
                self.run_command(command);
            }
            InputEvent::Eof => {
                self.say("end of input");
                let delivered = self.halt_and_quit();
                self.say_stop_result(delivered);
                self.say("exiting");
            }
        }
    }

    fn run_command(&mut self, command: PlainCommand) {
        match command {
            PlainCommand::Help => {
                for line in text::help_lines(&self.app) {
                    self.say(&line);
                }
            }
            PlainCommand::List => self.read_list(false),
            PlainCommand::Needed => self.read_list(true),
            PlainCommand::Call(n) => self.call_number(n),
            PlainCommand::CallUsage => {
                self.say("type call and a station number, for example call 3")
            }
            PlainCommand::Cq => {
                let frequency_offset = self.app.tx_frequency_offset;
                let _ = self.send(TuiCommand::StartCq {
                    frequency_offset,
                    modifier: self.app.cq_modifier.clone(),
                });
            }
            PlainCommand::Stop => {
                let delivered = self.send(TuiCommand::StopTx);
                self.say_stop_result(delivered);
                if delivered && !self.app.active_qsos.is_empty() {
                    self.say("an active QSO can transmit again next period. Type estop to stop everything.");
                }
            }
            PlainCommand::EmergencyStop => {
                // The TUI's Shift+Q: mark the operator stop and show Disabled
                // at once; the coordinator confirms with TxPolicyUpdate.
                self.app.stopped_by_operator = true;
                self.app.tx_policy = pancetta_core::TxPolicy::Disabled;
                if !self.send(TuiCommand::OperatorEmergencyStop) {
                    self.say("could not send emergency stop: command channel closed");
                    return;
                }
                self.say(
                    "emergency stop sent: transmit disabled, autonomous off, all QSOs cancelled",
                );
            }
            PlainCommand::Band(arg) => self.change_band(&arg),
            PlainCommand::BandUsage => {
                let names = text::band_names(&self.app);
                self.say(&format!(
                    "type band and a band name, for example band 20m. Bands: {names}"
                ));
            }
            PlainCommand::Status => self.read_status(),
            PlainCommand::Quiet => {
                self.mode = OutputMode::Quiet;
                self.say("quiet: reading stations calling you and needed stations");
            }
            PlainCommand::All => {
                self.mode = OutputMode::All;
                self.say("all: reading every decode");
            }
            PlainCommand::Quit => {
                let delivered = self.halt_and_quit();
                self.say_stop_result(delivered);
                self.say("exiting");
            }
            PlainCommand::Empty => {}
            PlainCommand::Unknown(word) => self.say(&format!(
                "unknown command: {word}. Type help for the list of commands."
            )),
        }
    }

    /// `call N`: focus N's Band Activity row exactly as the TUI cursor
    /// would, then take Space's outcome (`App::space_outcome`) and send its
    /// command, if any.
    fn call_number(&mut self, n: usize) {
        let Some(call) = n.checked_sub(1).and_then(|i| self.numbers.get(i)).cloned() else {
            self.say(&format!(
                "no station {n}. Type list to hear the station numbers."
            ));
            return;
        };
        self.app.active_panel = ActivePanel::BandActivity;
        let row = self.app.displayed_messages().iter().position(|m| {
            m.call_sign
                .as_deref()
                .is_some_and(|c| pancetta_core::callsign::callsigns_match(c, &call))
        });
        let Some(row) = row else {
            self.say(&format!(
                "station {n}, {call}, is no longer heard. Type list for current numbers."
            ));
            return;
        };
        self.app.band_activity_scroll = row;
        self.app.pin_band_activity_selection();
        if let Some(lookup) = self.lookup.clone() {
            self.app.refresh_dx_need(Some(lookup.as_ref()));
        }
        let outcome = self.app.space_outcome();
        if let Some(command) = outcome.command {
            let _ = self.send(command);
        }
        self.app
            .set_local_status(outcome.status.clone(), outcome.level);
        self.say(&outcome.status);
    }

    /// `band X`: the TUI band keys' effects for a chosen band.
    fn change_band(&mut self, arg: &str) {
        let idx = command::band_candidates(arg)
            .iter()
            .find_map(|name| self.app.band_index_by_name(name));
        let Some(idx) = idx else {
            let names = text::band_names(&self.app);
            self.say(&format!("unknown band {arg}. Bands: {names}"));
            return;
        };
        if idx == self.app.current_band_index {
            let name = self.app.config.bands.bands[idx].name.clone();
            self.say(&format!("already on {name}"));
            return;
        }
        let frequency = self.app.select_band(idx);
        // A band change reverts the rig to simplex, as the band keys do.
        self.app.split_tx_hz = 0;
        let _ = self.send(TuiCommand::SetFrequency { vfo: 0, frequency });
        self.band_key = (
            self.app.current_band_index,
            self.app.station_info.mode.clone(),
        );
        self.reset_numbers();
        let band = text::band_line(&self.app);
        self.say(&format!("{band}. Station numbers start again."));
    }

    fn recent(&self, now: Instant) -> Vec<(usize, &Heard)> {
        let mut rows: Vec<(usize, &Heard)> = self
            .heard
            .iter()
            .filter(|(_, h)| h.period + RECENT_PERIODS > self.period)
            .filter(|(_, h)| now.saturating_duration_since(h.at) <= RECENT_MAX)
            .filter_map(|(call, h)| self.number_of.get(call).map(|n| (*n, h)))
            .collect();
        rows.sort_by(|(na, a), (nb, b)| {
            b.flags
                .calling_us
                .cmp(&a.flags.calling_us)
                .then(b.flags.needed.cmp(&a.flags.needed))
                .then(b.view.snr.cmp(&a.view.snr))
                .then(na.cmp(nb))
        });
        rows
    }

    fn read_list(&mut self, needed_only: bool) {
        // Re-read the need flags as the TUI shows them now (the cqdx
        // verdict can arrive after a station was first heard).
        if let Some(lookup) = self.lookup.clone() {
            self.app.refresh_dx_need(Some(lookup.as_ref()));
        }
        let app = &self.app;
        for h in self.heard.values_mut() {
            h.flags = DecodeFlags::for_view(app, &h.view);
        }
        let rows: Vec<String> = self
            .recent(Instant::now())
            .into_iter()
            .filter(|(_, h)| !needed_only || h.flags.needed)
            .map(|(n, h)| text::decode_line(Some(n), &h.view.message, h.view.snr, &h.flags))
            .collect();
        if rows.is_empty() {
            self.say(if needed_only {
                "no needed stations heard recently"
            } else {
                "no stations heard yet"
            });
            return;
        }
        let total = rows.len();
        for line in rows.iter().take(LIST_MAX) {
            self.say(line);
        }
        if total > LIST_MAX {
            self.say(&format!("and {} more not read.", total - LIST_MAX));
        }
        if !needed_only {
            self.say(&format!(
                "{total} stations heard recently. Type call and a number to call one."
            ));
        }
    }

    fn read_status(&mut self) {
        let mut lines = vec![text::band_line(&self.app)];
        let autonomous = self
            .app
            .autonomous_status
            .as_ref()
            .is_some_and(|s| s.enabled);
        lines.push(format!(
            "transmit policy {}, autonomous {}, {}",
            text::policy_words(self.app.tx_policy),
            if autonomous { "on" } else { "off" },
            if self.tx_active == Some(true) {
                "transmitting"
            } else {
                "not transmitting"
            }
        ));
        lines.push(text::readiness_line(&self.app));
        if self.app.active_qsos.is_empty() {
            lines.push("no active QSO".to_string());
        } else {
            for q in &self.app.active_qsos {
                lines.push(format!("QSO with {}: {}", q.their_callsign, q.state));
            }
        }
        match self.last_counts {
            None => lines.push("no decodes yet".to_string()),
            Some(c) => {
                let mut s = format!(
                    "last decode period: {} decoded, {} needed",
                    c.total, c.needed
                );
                if c.callers > 0 {
                    s.push_str(&format!(", {} calling you", c.callers));
                }
                lines.push(s);
            }
        }
        lines.push(
            match self.mode {
                OutputMode::Quiet => "output quiet",
                OutputMode::All => "output all",
            }
            .to_string(),
        );
        for line in lines {
            self.say(&line);
        }
    }
}

/// A coordinator status line in words by level.
fn level_line(level: pancetta_core::DiagnosticLevel, text: &str) -> String {
    match level {
        pancetta_core::DiagnosticLevel::Info => text.to_string(),
        pancetta_core::DiagnosticLevel::Warn => format!("warning: {text}"),
        pancetta_core::DiagnosticLevel::Error => format!("error: {text}"),
    }
}

/// The front end's loop: drain coordinator messages, wait up to 50 ms for
/// one input event, then tick. Ends when the front end halts (`quit`, end
/// of input, output failure) or the shutdown flag is set by anyone else.
pub async fn run_loop<W: Write>(
    front_end: &mut PlainFrontEnd<W>,
    message_rx: &Receiver<TuiMessage>,
    input_rx: &Receiver<InputEvent>,
    shutdown: &AtomicBool,
) -> Result<()> {
    front_end.start();
    let mut disconnected_logged = false;
    loop {
        if front_end.is_done() {
            return Ok(());
        }
        if shutdown.load(Ordering::Acquire) {
            front_end.on_shutdown();
            return Ok(());
        }
        loop {
            match message_rx.try_recv() {
                Ok(message) => front_end.on_message(message, Instant::now()).await,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !disconnected_logged {
                        warn!("plain front end: message channel disconnected; continuing without live data");
                        disconnected_logged = true;
                    }
                    break;
                }
            }
        }
        match input_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => front_end.on_input(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        front_end.tick(Instant::now());
    }
}

/// Run the plain front end against real stdin and stdout, in place of
/// `tui_runner::run_tui_with_message_bus_and_need` and with the same
/// arguments (PAN-571).
pub async fn run_plain_with_message_bus_and_need(
    config: Config,
    message_rx: Receiver<TuiMessage>,
    message_tx: Sender<TuiCommand>,
    shutdown: Arc<AtomicBool>,
    last_input_ms: Arc<AtomicU64>,
    lookup: Option<Arc<dyn crate::dx_need::DxNeedLookup>>,
) -> Result<()> {
    let app = App::new(config, None).await?;
    let input_rx = spawn_input_reader(std::io::stdin());
    let mut front_end =
        PlainFrontEnd::new(app, std::io::stdout(), message_tx, last_input_ms, lookup);
    run_loop(&mut front_end, &message_rx, &input_rx, &shutdown).await
}

#[cfg(test)]
#[path = "plain/tests/text_tests.rs"]
mod text_tests;

#[cfg(test)]
#[path = "plain/tests/decode_line_tests.rs"]
mod decode_line_tests;

#[cfg(test)]
#[path = "plain/tests/command_tests.rs"]
mod command_tests;

#[cfg(test)]
#[path = "plain/tests/quiet_tests.rs"]
mod quiet_tests;

#[cfg(test)]
#[path = "plain/tests/session_tests.rs"]
mod session_tests;

#[cfg(test)]
#[path = "plain/tests/lifecycle_tests.rs"]
mod lifecycle_tests;

#[cfg(test)]
#[path = "plain/tests/presence_tests.rs"]
mod presence_tests;
