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
//! - At most one GET per seven days within a run. The saved CSV's mtime (when it
//!   installed a valid copy) and the attempt stamp's mtime (when it last
//!   sent a request) both persist across restarts; the next attempt waits
//!   for the later of the two deadlines. A failed attempt starts the floor
//!   too. Within a run, both deadlines use elapsed time.
//! - The stamp is written atomically immediately before the request.
//! - A failure keeps the published table and logs one warning at target
//!   `lotw.activity`. No response body is ever logged.
//! - The saved copy is loaded and validated off the startup path
//!   (`spawn_blocking`); a pending download never blocks startup.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use pancetta_core::time::UtcTimestamp;
use pancetta_dx::lotw_activity::{self, ActivityTable, LotwActivityClient};
use tokio::time::Instant;
use tracing::{info, warn};

use super::ComponentId;

/// How often a download may be attempted: one week, like ARRL's cadence.
pub(crate) const REFRESH_INTERVAL: Duration = Duration::from_secs(7 * 86_400);

/// How long to wait before retrying a failed attempt-stamp write.
const STAMP_RETRY_INTERVAL: Duration = Duration::from_secs(60);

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
    /// Shutdown cancelled the HTTP request or prevented it from starting.
    ShuttingDown,
}

/// The task's state. The cache and stamp mtimes are the persisted state;
/// nothing else survives a restart.
pub(crate) struct LotwActivityTask {
    client: LotwActivityClient,
    data_dir: PathBuf,
    shared: SharedLotwTable,
    next_attempt_at: Instant,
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
            next_attempt_at: Instant::now(),
        }
    }

    /// Publish a usable saved copy and use the persisted mtimes to set
    /// the first monotonic deadline. Returns whether a table was published.
    pub(crate) async fn initialize_from_disk(&mut self, now: UtcTimestamp) -> bool {
        let started_at = Instant::now();
        let shared = self.shared.clone();
        let data_dir = self.data_dir.clone();
        let (loaded, delay) = tokio::task::spawn_blocking(move || {
            let loaded = load_saved_into(&data_dir, &shared);
            let stamp_delay = mtime_delay(&lotw_activity::attempt_path(&data_dir), now.into());
            let cache_delay = if loaded {
                mtime_delay(&lotw_activity::cache_path(&data_dir), now.into())
            } else {
                Duration::ZERO
            };
            (loaded, stamp_delay.max(cache_delay))
        })
        .await
        .unwrap_or_else(|err| {
            warn!(target: "lotw.activity", "LoTW activity cache initialization failed: {err}");
            (false, REFRESH_INTERVAL)
        });
        self.next_attempt_at = started_at + delay;
        loaded
    }

    /// The shared table's current value.
    pub(crate) fn table(&self) -> Option<Arc<ActivityTable>> {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// One fire: due-check, attempt stamp, GET, install, publish.
    pub(crate) async fn fire(&mut self, shutdown: &AtomicBool) -> LotwFired {
        let delay = self
            .next_attempt_at
            .saturating_duration_since(Instant::now());
        if !delay.is_zero() {
            return LotwFired::NotDue {
                retry_in_secs: delay.as_secs() + u64::from(delay.subsec_nanos() != 0),
            };
        }
        if shutdown.load(Ordering::Acquire) {
            return LotwFired::ShuttingDown;
        }
        // Record the attempt before the GET, so a crash or failure still
        // starts the weekly floor.
        if let Err(err) = lotw_activity::write_attempt_stamp(&self.data_dir).await {
            self.next_attempt_at = Instant::now() + STAMP_RETRY_INTERVAL;
            let warning =
                format!("LoTW activity refresh failed: could not record the attempt stamp: {err}");
            warn!(target: "lotw.activity", "{warning}");
            return LotwFired::Unavailable(warning);
        }
        self.next_attempt_at = Instant::now() + REFRESH_INTERVAL;
        let download = tokio::select! {
            biased;
            _ = await_shutdown(shutdown) => return LotwFired::ShuttingDown,
            download = self.client.fetch() => download,
        };
        // On normal shutdown, await any started disk transaction.
        let installed = match download {
            Ok(bytes) => lotw_activity::install_download(&self.data_dir, bytes).await,
            Err(err) => Err(err),
        };
        match installed {
            Ok(table) => {
                *self.shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(table);
                self.next_attempt_at = Instant::now() + REFRESH_INTERVAL;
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

/// Delay implied by a persisted mtime. Future mtimes count as age zero.
fn mtime_delay(path: &Path, now: SystemTime) -> Duration {
    match std::fs::metadata(path).and_then(|metadata| metadata.modified()) {
        Ok(modified) => {
            REFRESH_INTERVAL.saturating_sub(now.duration_since(modified).unwrap_or_default())
        }
        Err(_) => Duration::ZERO,
    }
}

/// Load the saved cache into `shared` (the blocking half of startup).
/// Returns whether a table was published.
fn load_saved_into(data_dir: &Path, shared: &SharedLotwTable) -> bool {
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

/// Sleep until the next attempt or shutdown. Pending HTTP is cancellable.
pub(crate) async fn run_lotw_activity_loop(mut task: LotwActivityTask, shutdown: Arc<AtomicBool>) {
    loop {
        tokio::select! {
            biased;
            _ = await_shutdown(&shutdown) => break,
            _ = tokio::time::sleep_until(task.next_attempt_at) => {}
        }
        if matches!(task.fire(&shutdown).await, LotwFired::ShuttingDown) {
            break;
        }
    }
}

/// Resolve when `shutdown` is set (polls; the flag has no async signal).
async fn await_shutdown(shutdown: &AtomicBool) {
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
            task.initialize_from_disk(UtcTimestamp::now()).await;
            run_lotw_activity_loop(task, shutdown).await;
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
