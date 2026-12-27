//! LoTW user-activity task (PAN-575).
//!
//! ARRL publishes a weekly file of which stations uploaded to Logbook of
//! the World. When the operator opts in, this task keeps a local copy
//! fresh and publishes the parsed table for the TUI's markers. WSJT-X and
//! GridTracker show the same signal.
//!
//! Display only, like heard-by (I49's shape): the task reads its config
//! and its client, writes only a shared snapshot, and holds no bus
//! handle. Nothing it publishes reaches scoring, QSO admission, the
//! message bus or any TX gate.
//!
//! Rules:
//! - It runs only with `[network.lotw_activity] enabled` and a live
//!   full-screen TUI; disabled, `--plain`, `--headless` and `--replay`
//!   runs never even open the cache.
//! - At most one GET per seven days. The saved CSV's mtime (when it
//!   installed a valid copy) and the attempt stamp's mtime (when it last
//!   sent a request) both persist across restarts; the next attempt waits
//!   for the later of the two deadlines. A failed attempt starts the floor
//!   too, so a bad server is retried weekly, not hammered.
//! - The stamp is written atomically immediately before the request.
//! - A failure keeps the published table and logs one warning at target
//!   `lotw.activity`. No response body is ever logged.
//! - The saved copy is loaded and validated off the startup path
//!   (`spawn_blocking`); a pending download never blocks startup.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pancetta_core::time::UtcTimestamp;
use pancetta_dx::lotw_activity::{self, ActivityTable, LotwActivityClient};
use tracing::{info, warn};

use super::ComponentId;

/// How often a download may be attempted: one week, like ARRL's cadence.
pub(crate) const REFRESH_INTERVAL: Duration = Duration::from_secs(7 * 86_400);

/// How often the loop rechecks the deadlines.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(60);

/// The published table, `None` until a usable copy loads.
pub(crate) type SharedLotwTable = Arc<Mutex<Option<Arc<ActivityTable>>>>;

/// An empty shared table (`None` until the task publishes).
pub(crate) fn new_shared() -> SharedLotwTable {
    Arc::new(Mutex::new(None))
}

/// Read-only verdict for one callsign: did it upload to LoTW recently?
/// Built by [`lotw_lookup`]; the TUI panels call it per row.
pub(crate) type LotwRecentLookup = pancetta_tui::app::LotwRecentLookup;

/// Build the lookup the TUI uses: clone the latest table under a short
/// borrow, then judge with `max_age_days` at the supplied time.
pub(crate) fn lotw_lookup(shared: &SharedLotwTable, max_age_days: u32) -> LotwRecentLookup {
    let shared = Arc::clone(shared);
    Arc::new(move |call: &str| {
        let table = shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // Read the day per call, so a marker expires at the day boundary.
        table.is_some_and(|t| t.is_recent(call, lotw_activity::today_utc(), max_age_days))
    })
}

/// What `start_lotw_activity_component` does for a startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LotwActivityStart {
    /// `[network.lotw_activity] enabled = false` (the default): the task
    /// never opens the cache or sends anything.
    Off,
    /// `--replay`: no downloads.
    Replay,
    /// `--plain` front end: no markers, no task.
    Plain,
    /// `--headless`: no TUI to show markers, no task.
    Headless,
    /// Run the task.
    Run,
}

/// Decide whether the activity task runs.
pub(crate) fn lotw_activity_start(
    config: &pancetta_config::Config,
    replay: bool,
    plain: bool,
    headless: bool,
) -> LotwActivityStart {
    if !config.network.lotw_activity.enabled {
        return LotwActivityStart::Off;
    }
    if replay {
        return LotwActivityStart::Replay;
    }
    if plain {
        return LotwActivityStart::Plain;
    }
    if headless {
        return LotwActivityStart::Headless;
    }
    LotwActivityStart::Run
}

/// What one fire of the task did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LotwFired {
    /// Nothing is due yet: no request.
    NotDue {
        /// Seconds until the next attempt is allowed.
        retry_in_secs: u64,
    },
    /// A new copy was downloaded, validated, installed and published.
    Refreshed,
    /// The attempt was made and failed; the published table stands.
    /// Carries the warning line logged once for this failure.
    Unavailable(String),
}

/// The task's state. The cache and stamp mtimes are the persisted state;
/// nothing else survives a restart.
pub(crate) struct LotwActivityTask {
    client: LotwActivityClient,
    data_dir: PathBuf,
    shared: SharedLotwTable,
    /// Whether a usable saved copy is published (its mtime is the
    /// freshness signal).
    published: bool,
}

impl LotwActivityTask {
    pub(crate) fn new(
        client: LotwActivityClient,
        data_dir: PathBuf,
        shared: SharedLotwTable,
    ) -> Self {
        Self {
            client,
            data_dir,
            shared,
            published: false,
        }
    }

    /// Load and publish any usable saved copy (call off the async path).
    /// Returns whether a table was published.
    pub(crate) fn startup_load(&mut self) -> bool {
        match lotw_activity::load_saved(&self.data_dir) {
            Ok(table) => {
                *self.shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(table);
                self.published = true;
                true
            }
            Err(err) => {
                info!(
                    target: "lotw.activity",
                    "no usable LoTW activity cache yet ({err})"
                );
                false
            }
        }
    }

    /// The production initialization: load the saved copy off the async
    /// path and carry the result into the task, so a usable saved copy
    /// makes its own mtime the freshness signal (`fire` checks it only
    /// while `published`). Returns whether a table was published.
    pub(crate) async fn initialize_from_disk(&mut self) -> bool {
        let shared = self.shared.clone();
        let data_dir = self.data_dir.clone();
        let loaded = tokio::task::spawn_blocking(move || load_saved_into(&data_dir, &shared))
            .await
            .unwrap_or(false);
        self.published = loaded;
        loaded
    }

    /// The shared table's current value.
    pub(crate) fn table(&self) -> Option<Arc<ActivityTable>> {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// One fire at `now`: due-check, attempt stamp, GET, install, publish.
    pub(crate) async fn fire(&mut self, now: UtcTimestamp) -> LotwFired {
        let now_secs = now.as_second();
        let mut next_due: i64 = 0;
        // The saved copy delays the next attempt only while it is usable.
        if self.published {
            if let Some(fresh) =
                mtime_age_secs(&lotw_activity::cache_path(&self.data_dir), now_secs)
            {
                next_due = REFRESH_INTERVAL_SECS - fresh.min(REFRESH_INTERVAL_SECS);
            }
        }
        // The attempt stamp's floor applies whatever the cache says.
        if let Some(age) = mtime_age_secs(&lotw_activity::attempt_path(&self.data_dir), now_secs) {
            let floor = REFRESH_INTERVAL_SECS - age.min(REFRESH_INTERVAL_SECS);
            next_due = next_due.max(floor);
        }
        if next_due > 0 {
            return LotwFired::NotDue {
                retry_in_secs: next_due as u64,
            };
        }
        // Record the attempt before any I/O, so a crash or failure still
        // starts the weekly floor.
        if let Err(err) = lotw_activity::write_attempt_stamp(&self.data_dir) {
            let warning =
                format!("LoTW activity refresh failed: could not record the attempt stamp: {err}");
            warn!(target: "lotw.activity", "{warning}");
            return LotwFired::Unavailable(warning);
        }
        match lotw_activity::refresh(&self.client, &self.data_dir).await {
            Ok(table) => {
                *self.shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(table);
                self.published = true;
                LotwFired::Refreshed
            }
            Err(err) => {
                // The error names no URL and no body is logged.
                let warning = format!("LoTW activity refresh failed: {err}");
                warn!(target: "lotw.activity", "{warning}");
                LotwFired::Unavailable(warning)
            }
        }
    }
}

/// [`REFRESH_INTERVAL`] in whole seconds.
const REFRESH_INTERVAL_SECS: i64 = 7 * 86_400;

/// A file's age in seconds, saturating at zero for a future mtime; `None`
/// when the file is missing or unreadable.
fn mtime_age_secs(path: &std::path::Path, now_secs: i64) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let mtime_secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(|e| -(e.duration().as_secs() as i64));
    Some((now_secs - mtime_secs).max(0))
}

/// Load the saved cache into `shared` (the blocking half of startup).
/// Returns whether a table was published.
pub(crate) fn load_saved_into(data_dir: &std::path::Path, shared: &SharedLotwTable) -> bool {
    match lotw_activity::load_saved(data_dir) {
        Ok(table) => {
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(table);
            true
        }
        Err(err) => {
            info!(target: "lotw.activity", "no usable LoTW activity cache yet ({err})");
            false
        }
    }
}

/// Fire on the poll timer until shutdown. A pending GET is cancelled by
/// shutdown's branch of the select.
pub(crate) async fn run_lotw_activity_loop(
    mut task: LotwActivityTask,
    shutdown: Arc<AtomicBool>,
    poll: Duration,
) {
    let mut timer = tokio::time::interval(poll);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            _ = timer.tick() => {}
            _ = await_shutdown(&shutdown) => break,
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let fired = tokio::select! {
            fired = task.fire(UtcTimestamp::now()) => fired,
            _ = await_shutdown(&shutdown) => break,
        };
        if matches!(fired, LotwFired::Refreshed) {
            // The install stamped a new cache mtime; the floor holds either
            // way, so nothing else to reset.
            timer.reset();
        }
    }
}

/// Resolve when `shutdown` is set (polls; the flag has no async signal).
async fn await_shutdown(shutdown: &Arc<AtomicBool>) {
    loop {
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

impl super::ApplicationCoordinator {
    /// Start the LoTW user-activity task when the operator opted in.
    /// Registers a named, noncritical, degrade-only component (PAN-575).
    pub(crate) async fn start_lotw_activity_component(&mut self) -> anyhow::Result<()> {
        let decision = {
            let config = self.config.read().await;
            lotw_activity_start(
                &config,
                self.replay_mode(),
                self.plain_front_end,
                self.headless,
            )
        };
        if !matches!(decision, LotwActivityStart::Run) {
            let why = match decision {
                LotwActivityStart::Off => "[network.lotw_activity] enabled = false",
                LotwActivityStart::Replay => "replay mode",
                LotwActivityStart::Plain => "plain front end",
                LotwActivityStart::Headless => "headless run",
                LotwActivityStart::Run => unreachable!(),
            };
            info!("LoTW activity marker is off ({why})");
            self.lotw_lookup = None;
            return Ok(());
        }
        let max_age_days = self.config.read().await.network.lotw_activity.max_age_days;
        let shared = self.lotw_shared.clone();
        self.lotw_lookup = Some(lotw_lookup(&shared, max_age_days));
        let client = match LotwActivityClient::new() {
            Ok(client) => client,
            Err(err) => {
                warn!(target: "lotw.activity", "LoTW activity client could not start: {err}");
                return Ok(());
            }
        };
        // I42: the cache lives in the process data directory, resolved
        // after the live instance lock is held.
        self.lotw_data_dir = pancetta_core::data_dir::current();
        let task = LotwActivityTask::new(client, self.lotw_data_dir.clone(), Arc::clone(&shared));
        let shutdown = self.shutdown_signal.clone();
        let handle = tokio::spawn(async move {
            let mut task = task;
            // The saved copy loads off the async path; a pending download
            // never blocks startup, and the load result carries into the
            // task so a usable saved copy delays the first attempt.
            task.initialize_from_disk().await;
            run_lotw_activity_loop(task, shutdown, POLL_INTERVAL).await;
            Ok(())
        });
        self.named_task_handles
            .push((ComponentId::LotwActivity, handle));
        info!("LoTW activity marker started (one download per week at most, display only)");
        Ok(())
    }
}

#[cfg(test)]
#[path = "lotw_activity/tests/lifecycle_tests.rs"]
mod lifecycle_tests;
