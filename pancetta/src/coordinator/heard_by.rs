//! PSKReporter heard-by query task (PAN-569, I46).
//!
//! When nobody answers, the operator needs to know whether the signal is
//! getting out. This task asks pskreporter.info which stations reported our
//! signal and publishes the answer as a snapshot the TUI relay forwards.
//!
//! Display only. The task reads `last_ptt_on_ms`, its config and its client,
//! and writes only the shared snapshot. It never feeds scoring, power, band
//! or offset choice, or any autonomous decision, and it holds no bus handle.
//!
//! Rules (I46):
//! - It runs only with `[network.psk_reporter.heard_by] enabled`, never under
//!   `--replay`, and never for `N0CALL` or a callsign the rule rejects.
//! - It queries only within 30 minutes of a key-down.
//! - The request carries the station callsign and nothing else.
//! - `HeardByClient` refuses any attempt within 300 s of the previous one,
//!   failed attempts included, so the floor lives in the client.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pancetta_core::gridsquare::GridSquare;
use pancetta_core::time::UtcTimestamp;
use pancetta_dx::pskreporter::heard_by::{sanitize_receiver_callsign, HeardByClient, QueryOutcome};
use pancetta_tui::heard_by::{HeardByReply, HeardByRow, HeardBySnapshot};
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use super::ComponentId;

/// A key-down this recent (30 min) lets the task query.
pub(crate) const TX_RECENCY_MS: u64 = 1_800_000;

/// The query timer. Longer than the client's 300 s floor: a 300 s timer
/// stamps its attempt a few ms after the tick, so the next tick would land
/// just inside the floor and be refused every other time.
pub(crate) const QUERY_TIMER: Duration = Duration::from_secs(310);

/// The shipped default grid. Distances from it are meaningless, so it counts
/// as unknown.
const DEFAULT_GRID: &str = "AA00aa";

/// The shipped default callsign; a station still on it never queries.
const DEFAULT_CALLSIGN: &str = "N0CALL";

/// The Diagnostics line for an opted-in station with no callsign set.
pub(crate) const NO_CALLSIGN_WARNING: &str =
    "PSKReporter heard-by is on but [station].callsign is not set; not querying";

/// The snapshot and a revision that moves each time it changes.
#[derive(Debug, Default)]
pub(crate) struct HeardByShared {
    pub(crate) revision: u64,
    pub(crate) snapshot: Option<HeardBySnapshot>,
}

/// Written by the heard-by task, read by the TUI relay.
pub(crate) type SharedHeardBy = Arc<Mutex<HeardByShared>>;

/// An empty shared snapshot (`None` until the task publishes).
pub(crate) fn new_shared() -> SharedHeardBy {
    Arc::new(Mutex::new(HeardByShared::default()))
}

/// Whether the last key-down (`last_ptt_on_ms`, epoch ms, 0 = never) is
/// within [`TX_RECENCY_MS`] of `now_ms`.
pub(crate) fn transmitted_recently(last_ptt_on_ms: u64, now_ms: u64) -> bool {
    last_ptt_on_ms != 0 && now_ms.saturating_sub(last_ptt_on_ms) <= TX_RECENCY_MS
}

/// The station grid to measure distances from, or `None` when it is invalid
/// or still the shipped default.
pub(crate) fn home_grid(grid: &str) -> Option<GridSquare> {
    let grid = grid.trim();
    if grid.eq_ignore_ascii_case(DEFAULT_GRID) {
        return None;
    }
    GridSquare::new(grid).ok()
}

/// What `start_heard_by_component` does for a config.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HeardByStart {
    /// `[network.psk_reporter.heard_by] enabled = false` (the default).
    Off,
    /// `--replay`: never query.
    Replay,
    /// Opted in, but `[station].callsign` is unset, `N0CALL` or invalid.
    NoCallsign,
    /// Start the task for this callsign, measuring from `home`.
    Run {
        callsign: String,
        home: Option<GridSquare>,
    },
}

/// Decide whether the heard-by task runs, and for which callsign.
pub(crate) fn heard_by_start(config: &pancetta_config::Config, replay: bool) -> HeardByStart {
    if !config.network.psk_reporter.heard_by.enabled {
        return HeardByStart::Off;
    }
    if replay {
        return HeardByStart::Replay;
    }
    match sanitize_receiver_callsign(&config.station.callsign) {
        Some(callsign) if callsign != DEFAULT_CALLSIGN => HeardByStart::Run {
            callsign,
            home: home_grid(&config.station.grid_square),
        },
        _ => HeardByStart::NoCallsign,
    }
}

/// What one fire of the task did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fired {
    /// No key-down in the last 30 min: no request.
    NotTransmitting,
    /// A reply arrived and replaced the saved reports.
    Reports,
    /// The client refused inside its five-minute floor: no request.
    TooSoon,
    /// The query failed; the saved reports stay.
    Unavailable,
}

/// The heard-by query task's state.
pub(crate) struct HeardByTask {
    client: HeardByClient,
    callsign: String,
    home: Option<GridSquare>,
    last_ptt_on_ms: Arc<AtomicU64>,
    shared: SharedHeardBy,
    last_good: Option<HeardByReply>,
    unavailable_since: Option<UtcTimestamp>,
}

impl HeardByTask {
    pub(crate) fn new(
        client: HeardByClient,
        callsign: String,
        home: Option<GridSquare>,
        last_ptt_on_ms: Arc<AtomicU64>,
        shared: SharedHeardBy,
    ) -> Self {
        Self {
            client,
            callsign,
            home,
            last_ptt_on_ms,
            shared,
            last_good: None,
            unavailable_since: None,
        }
    }

    /// Publish the state with `transmitted_recently`, bumping the revision
    /// only when the snapshot changed.
    fn publish(&self, transmitted_recently: bool) {
        let snapshot = HeardBySnapshot {
            last_good: self.last_good.clone(),
            unavailable_since: self.unavailable_since,
            transmitted_recently,
        };
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.snapshot.as_ref() != Some(&snapshot) {
            shared.revision = shared.revision.wrapping_add(1);
            shared.snapshot = Some(snapshot);
        }
    }

    /// One timer or refresh fire at `now`.
    pub(crate) async fn fire(&mut self, now: UtcTimestamp) -> Fired {
        let now_ms = u64::try_from(now.as_millisecond()).unwrap_or(0);
        let recent = transmitted_recently(self.last_ptt_on_ms.load(Ordering::Acquire), now_ms);
        if !recent {
            self.publish(false);
            return Fired::NotTransmitting;
        }
        let fired = match self.client.query(&self.callsign).await {
            QueryOutcome::Reports(reply) => {
                self.last_good = Some(rows_from_reply(&reply, self.home.as_ref(), now));
                self.unavailable_since = None;
                Fired::Reports
            }
            QueryOutcome::TooSoon { retry_in } => {
                debug!(
                    target: "pskreporter.heard_by",
                    "heard-by query refused inside the floor; retry in {} s",
                    retry_in.as_secs()
                );
                Fired::TooSoon
            }
            QueryOutcome::Unavailable(err) => {
                // The client's errors name no URL and no callsign.
                warn!(target: "pskreporter.heard_by", "PSKReporter heard-by query failed: {err}");
                self.unavailable_since = Some(now);
                Fired::Unavailable
            }
        };
        self.publish(true);
        fired
    }
}

/// Turn a client reply into display rows, with distances from `home`.
fn rows_from_reply(
    reply: &pancetta_dx::pskreporter::heard_by::HeardByReply,
    home: Option<&GridSquare>,
    checked_at: UtcTimestamp,
) -> HeardByReply {
    let rows = reply
        .reports
        .iter()
        .map(|report| HeardByRow {
            callsign: report.receiver_callsign.clone(),
            snr_db: report.snr_db,
            distance_km: distance_km(home, report.receiver_locator.as_deref()),
            frequency_hz: report.frequency_hz,
            heard_at: report.heard_at,
        })
        .collect();
    HeardByReply {
        checked_at,
        rows,
        total: reply.total,
    }
}

/// Great-circle km between grid centres, or `None` when either grid is
/// unknown or invalid.
fn distance_km(home: Option<&GridSquare>, locator: Option<&str>) -> Option<u32> {
    let home = home?;
    let there = GridSquare::new(locator?.trim()).ok()?;
    let km = home.distance_to(&there).ok()?;
    if km.is_finite() && km >= 0.0 {
        Some(km.round() as u32)
    } else {
        None
    }
}

/// Whether a fire should restart the query timer: only a refresh that sent
/// a request. That request stamped the client's floor between two ticks, so
/// without a restart the next tick would land inside the floor, be refused,
/// and leave the reports about 10 minutes old instead of 5.
pub(crate) fn restarts_timer(from_refresh: bool, fired: Fired) -> bool {
    from_refresh && matches!(fired, Fired::Reports | Fired::Unavailable)
}

/// Fire on every timer tick and every refresh until shutdown.
pub(crate) async fn run_heard_by_loop(
    mut task: HeardByTask,
    refresh: Arc<Notify>,
    shutdown: Arc<AtomicBool>,
    period: Duration,
) {
    let mut timer = tokio::time::interval(period);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut shutdown_poll = tokio::time::interval(Duration::from_secs(1));
    shutdown_poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let from_refresh = tokio::select! {
            _ = timer.tick() => false,
            _ = refresh.notified() => true,
            _ = shutdown_poll.tick() => continue,
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let fired = task.fire(UtcTimestamp::now()).await;
        if restarts_timer(from_refresh, fired) {
            // The next tick comes a full period after this request.
            timer.reset();
        }
    }
}

/// The snapshot to send when its revision moved since `sent`, and `None`
/// while there is no snapshot or nothing changed.
pub(crate) fn heard_by_update(
    shared: &SharedHeardBy,
    sent: &mut Option<u64>,
) -> Option<HeardBySnapshot> {
    let shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let snapshot = shared.snapshot.as_ref()?;
    if *sent == Some(shared.revision) {
        return None;
    }
    *sent = Some(shared.revision);
    Some(snapshot.clone())
}

impl super::ApplicationCoordinator {
    /// Start the heard-by query task when the operator opted in.
    pub(crate) async fn start_heard_by_component(&mut self) -> anyhow::Result<()> {
        let decision = {
            let config = self.config.read().await;
            heard_by_start(&config, self.replay_mode())
        };
        let (callsign, home) = match decision {
            HeardByStart::Off => {
                info!(
                    "PSKReporter heard-by is off ([network.psk_reporter.heard_by] enabled = false)"
                );
                return Ok(());
            }
            HeardByStart::Replay => {
                info!("Replay mode: PSKReporter heard-by query suppressed");
                return Ok(());
            }
            HeardByStart::NoCallsign => {
                warn!(target: "pskreporter.heard_by", "{NO_CALLSIGN_WARNING}");
                super::tx::emit_diagnostic_full(
                    &self.message_bus,
                    ComponentId::PskReporterHeardBy,
                    "pskreporter.heard_by",
                    pancetta_core::DiagnosticLevel::Warn,
                    NO_CALLSIGN_WARNING.to_string(),
                    None,
                    None,
                )
                .await;
                return Ok(());
            }
            HeardByStart::Run { callsign, home } => (callsign, home),
        };
        let client = match HeardByClient::new() {
            Ok(client) => client,
            Err(err) => {
                warn!(target: "pskreporter.heard_by", "PSKReporter heard-by client could not start: {err}");
                return Ok(());
            }
        };
        let task = HeardByTask::new(
            client,
            callsign,
            home,
            self.last_ptt_on_ms.clone(),
            self.heard_by.clone(),
        );
        // The initial snapshot tells the TUI the feature is on before the
        // first tick decides anything.
        task.publish(false);
        let refresh = self.heard_by_refresh.clone();
        let shutdown = self.shutdown_signal.clone();
        let handle = tokio::spawn(async move {
            run_heard_by_loop(task, refresh, shutdown, QUERY_TIMER).await;
            Ok(())
        });
        self.named_task_handles
            .push((ComponentId::PskReporterHeardBy, handle));
        info!("PSKReporter heard-by query started (at most one query per 5 min, only after a transmission)");
        Ok(())
    }
}

#[cfg(test)]
#[path = "heard_by/tests/heard_by_task_tests.rs"]
mod heard_by_task_tests;
