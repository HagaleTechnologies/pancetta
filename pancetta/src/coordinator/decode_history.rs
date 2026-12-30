//! PAN-567: the decode history, a WSJT-X style `ALL.TXT` record of every
//! native decode the operator sees and every frame the station transmits.
//!
//! One file per UTC month, `YYYY-MM-ALL.TXT`, in `<data-dir>/history/` by
//! default (`[decode_history]`). Each line uses WSJT-X 2.7.0's
//! `MainWindow::write_all` layout:
//!
//! ```text
//! 270105_123015    14.074 Rx FT8     -7  0.2 1450 CQ DL1ABC JO31
//! 270105_123030    14.074 Tx FT8      0  0.0 1450 DL1ABC K5TEST EM10
//! ```
//!
//! Producers (the native decode loop's `relay_native_decode` and the TX
//! worker's two TX-log append sites, I47) call [`DecodeHistory::record`],
//! which only does a `try_send` on a bounded queue: the decode path and the
//! TX path never wait on the disk. One writer thread does every append and
//! the retention pruning. A failure episode (disk full, a stalled writer)
//! logs one WARN, and the first successful write after it logs one INFO
//! with the number of lines that were not recorded.
//!
//! `--replay` and `enabled = false` get [`DecodeHistory::disabled`]: no
//! thread, no directory, no line, and no file deleted.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
#[cfg(test)]
use std::sync::{Condvar, Mutex};

use pancetta_core::time::UtcTimestamp;
use pancetta_ft8::DecodedMessage;
use tracing::{error, info, warn};

use super::tx_log::TxFrameRecord;
use super::ApplicationCoordinator;

/// Every history file name ends with this, after `YYYY-MM`.
pub(crate) const HISTORY_FILE_SUFFIX: &str = "-ALL.TXT";
/// Lines the bounded queue holds before a producer drops a line. A busy
/// band yields a few dozen decodes per slot, so this is over ten slots.
pub(crate) const DECODE_HISTORY_QUEUE_LINES: usize = 1024;
/// Most jobs the writer takes per batch after the first.
const MAX_BATCH_LINES: usize = 256;
/// The platform's own line ending, as WSJT-X's `QIODevice::Text` writes it.
#[cfg(windows)]
pub(crate) const LINE_ENDING: &str = "\r\n";
/// The platform's own line ending, as WSJT-X's `QIODevice::Text` writes it.
#[cfg(not(windows))]
pub(crate) const LINE_ENDING: &str = "\n";
/// `tracing` target for every line this module emits.
const LOG_TARGET: &str = "pancetta::decode_history";

/// Received or transmitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Rx,
    Tx,
}

/// One history record, ready to format.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HistoryLine {
    /// Rx: the UTC start of the slot. Tx: when the frame's audio started.
    utc: UtcTimestamp,
    /// `0` when the dial was unknown (printed `0.000`).
    dial_hz: u64,
    direction: Direction,
    /// `FT8`, `FT4` or `FT2`.
    mode: String,
    snr_db: i32,
    dt_s: f64,
    audio_hz: i64,
    text: String,
}

impl HistoryLine {
    /// A native decode from the window that started at `slot_start` and was
    /// captured on `dial_hz`, read by the `protocol` decoder. FT8 DT is
    /// formatted on WSJT-X's scale.
    pub(crate) fn rx(
        slot_start: UtcTimestamp,
        dial_hz: u64,
        protocol: pancetta_ft8::Protocol,
        decode: &DecodedMessage,
    ) -> Self {
        Self {
            utc: slot_start,
            dial_hz,
            direction: Direction::Rx,
            mode: protocol.to_string(),
            snr_db: decode.snr_db.round() as i32,
            dt_s: super::wsjtx_dt::wsjtx_scale_dt_s(decode, protocol),
            audio_hz: decode.frequency_offset.round() as i64,
            text: decode.text.clone(),
        }
    }

    /// A transmitted frame, from the same record `tx-log.jsonl` gets, so both
    /// carry one time, mode, dial, offset and text. SNR and DT are 0, as in
    /// WSJT-X.
    pub(crate) fn tx(record: &TxFrameRecord) -> Self {
        Self {
            utc: record.utc,
            dial_hz: record.dial_hz.unwrap_or(0),
            direction: Direction::Tx,
            mode: record.mode.clone(),
            snr_db: 0,
            dt_s: 0.0,
            audio_hz: record.offset_hz.round() as i64,
            text: record.text.clone(),
        }
    }
}

/// The line, without a line ending, in WSJT-X 2.7.0's layout:
/// `{yyMMdd_HHmmss}{dial MHz:10.3} {Rx|Tx} {mode:<6}{snr:4}{dt:5.1}{hz:5} {text}`.
/// Control characters become spaces and trailing whitespace is trimmed.
pub(crate) fn format_line(line: &HistoryLine) -> String {
    let direction = match line.direction {
        Direction::Rx => "Rx",
        Direction::Tx => "Tx",
    };
    let raw = format!(
        "{}{:10.3} {} {:<6}{:4}{:5.1}{:5} {}",
        line.utc.strftime("%y%m%d_%H%M%S"),
        line.dial_hz as f64 / 1_000_000.0,
        direction,
        line.mode,
        line.snr_db,
        line.dt_s,
        line.audio_hz,
        line.text
    );
    let clean: String = raw
        .chars()
        .map(|c| if c < ' ' || c == '\u{7f}' { ' ' } else { c })
        .collect();
    clean.trim_end().to_string()
}

/// `YYYY-MM-ALL.TXT` for the UTC month of `utc`.
pub(crate) fn file_name_for(utc: UtcTimestamp) -> String {
    format!(
        "{:04}-{:02}{}",
        utc.year(),
        utc.month(),
        HISTORY_FILE_SUFFIX
    )
}

/// `(year, month)` when `name` is exactly `YYYY-MM-ALL.TXT` with a month of
/// 01 to 12; `None` for every other name.
pub(crate) fn parse_history_file_name(name: &str) -> Option<(i32, u32)> {
    let stem = name.strip_suffix(HISTORY_FILE_SUFFIX)?;
    let bytes = stem.as_bytes();
    if bytes.len() != 7
        || bytes[4] != b'-'
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i32 = stem[..4].parse().ok()?;
    let month: u32 = stem[5..].parse().ok()?;
    (1..=12).contains(&month).then_some((year, month))
}

/// Months since year 0, so two months subtract to their distance.
pub(crate) fn month_index(year: i32, month: u32) -> i64 {
    i64::from(year) * 12 + i64::from(month) - 1
}

/// What one retention pass did.
#[derive(Debug, Default)]
pub(crate) struct PruneReport {
    /// File names deleted.
    pub(crate) removed: Vec<String>,
    /// Files that could not be deleted.
    pub(crate) failed: Vec<(PathBuf, io::Error)>,
    /// The directory exists but could not be listed.
    pub(crate) list_error: Option<io::Error>,
}

/// Delete every regular file in `dir` named exactly `YYYY-MM-ALL.TXT` whose
/// month is more than `retention_months` before the month of `now`. With 12,
/// a file from 12 months back is kept and one from 13 months back goes.
/// `0` keeps everything. Other names, directories, symlinks and future
/// months are never touched. A missing directory is not an error.
pub(crate) fn prune_expired(dir: &Path, now: UtcTimestamp, retention_months: u32) -> PruneReport {
    let mut report = PruneReport::default();
    if retention_months == 0 {
        return report;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return report,
        Err(e) => {
            report.list_error = Some(e);
            return report;
        }
    };
    let current = month_index(now.year(), now.month());
    let mut expired = Vec::new();
    for entry in entries.flatten() {
        // `DirEntry::file_type` does not follow symlinks.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((year, month)) = parse_history_file_name(name) else {
            continue;
        };
        if current - month_index(year, month) > i64::from(retention_months) {
            expired.push((name.to_string(), entry.path()));
        }
    }
    expired.sort();
    for (name, path) in expired {
        match fs::remove_file(&path) {
            Ok(()) => report.removed.push(name),
            Err(e) => report.failed.push((path, e)),
        }
    }
    report
}

/// Where the history lives: `~`, `~/x` and `~\x` expand to `home`, an
/// absolute path is kept, and a relative path joins `data_dir`.
pub(crate) fn resolve_history_dir(
    configured: &str,
    data_dir: &Path,
    home: Option<&Path>,
) -> io::Result<PathBuf> {
    let configured = configured.trim();
    if configured == "~" || configured.starts_with("~/") || configured.starts_with("~\\") {
        let home = home.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no home directory to expand `~` in [decode_history] directory",
            )
        })?;
        return Ok(home.join(configured.get(2..).unwrap_or("")));
    }
    let directory = Path::new(configured);
    Ok(if directory.is_absolute() {
        directory.to_path_buf()
    } else {
        data_dir.join(directory)
    })
}

/// The file operations [`append_whole_lines`] needs; a trait so a test can
/// inject a file whose writes fail.
pub(crate) trait HistoryFile: Read + Write + Seek {
    fn truncate_to(&mut self, len: u64) -> io::Result<()>;
}

/// A real history file, opened for read and append. On Windows the append
/// handle cannot truncate, so a rollback falls back to a short-lived write
/// handle, as `tx_log::ActiveFile` does.
struct RealFile {
    file: fs::File,
    path: PathBuf,
}

impl Read for RealFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Write for RealFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for RealFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

impl HistoryFile for RealFile {
    fn truncate_to(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len).or_else(|_| {
            OpenOptions::new()
                .write(true)
                .open(&self.path)?
                .set_len(len)
        })
    }
}

/// Opens (creating as needed) the history file at a path.
pub(crate) type Opener =
    Arc<dyn Fn(&Path) -> io::Result<Box<dyn HistoryFile + Send>> + Send + Sync>;

fn open_real_file(path: &Path) -> io::Result<Box<dyn HistoryFile + Send>> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    Ok(Box::new(RealFile {
        file,
        path: path.to_path_buf(),
    }))
}

/// Append `buf` (whole lines) so the file stays a sequence of whole lines.
/// A tail left without a line ending (a crash, or a failed rollback) is
/// terminated first. A failed write is rolled back to the starting length;
/// a failed rollback is silent, because the next append terminates the torn
/// line and the failure is already part of the write-failure episode
/// (`/dev/full` fails every truncate with EINVAL).
pub(crate) fn append_whole_lines<F: HistoryFile + ?Sized>(
    file: &mut F,
    buf: &[u8],
) -> io::Result<()> {
    let start = file.seek(SeekFrom::End(0))?;
    let mut torn_tail = false;
    if start > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)?;
        torn_tail = last[0] != b'\n';
    }
    let written = (|| {
        if torn_tail {
            file.write_all(LINE_ENDING.as_bytes())?;
        }
        file.write_all(buf)?;
        file.flush()
    })();
    if let Err(e) = written {
        let _ = file.truncate_to(start);
        return Err(e);
    }
    Ok(())
}

/// Test-only latch the writer waits on before each batch, so a test can
/// hold the writer genuinely stalled.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct WriterGate {
    open: Mutex<bool>,
    cv: Condvar,
}

#[cfg(test)]
impl WriterGate {
    pub(crate) fn closed() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }
}

enum Job {
    Line(HistoryLine),
    /// Acknowledged once every earlier line was handled.
    #[cfg(test)]
    Barrier(mpsc::Sender<()>),
}

/// State shared by the producers and the writer thread.
#[derive(Debug, Default)]
struct Episode {
    /// A failure episode is open: its one WARN was logged.
    open: AtomicBool,
    /// Lines not recorded since the episode opened.
    lost: AtomicU64,
}

impl Episode {
    /// Count `n` lost lines; the caller that opens the episode logs `warn`.
    fn lose(&self, n: u64, warn_line: impl FnOnce()) {
        self.lost.fetch_add(n, Ordering::Relaxed);
        if !self.open.swap(true, Ordering::AcqRel) {
            warn_line();
        }
    }
}

struct Inner {
    dir: PathBuf,
    /// `None` when the writer thread could not be started.
    jobs: Option<SyncSender<Job>>,
    capacity: usize,
    episode: Arc<Episode>,
}

/// Handle to the `pancetta-decode-history` writer thread. Shared through
/// `Arc` by the decode thread and the TX worker; the thread exits once the
/// last handle is dropped and its queue is drained.
pub(crate) struct DecodeHistory {
    /// `None` = disabled (replay, or `enabled = false`).
    inner: Option<Inner>,
}

/// Options for a test writer.
#[cfg(test)]
pub(crate) struct TestOptions {
    pub(crate) dir: PathBuf,
    pub(crate) retention_months: u32,
    pub(crate) now: UtcTimestamp,
    pub(crate) capacity: usize,
    pub(crate) opener: Option<Opener>,
    pub(crate) gate: Option<Arc<WriterGate>>,
}

#[cfg(test)]
impl TestOptions {
    pub(crate) fn new(dir: &Path, now: UtcTimestamp) -> Self {
        Self {
            dir: dir.to_path_buf(),
            retention_months: 12,
            now,
            capacity: DECODE_HISTORY_QUEUE_LINES,
            opener: None,
            gate: None,
        }
    }
}

impl DecodeHistory {
    /// Start the writer for `dir`. It prunes expired months first (on its
    /// own thread, so startup never waits on the disk), using `now`.
    pub(crate) fn open(dir: PathBuf, retention_months: u32, now: UtcTimestamp) -> Self {
        Self::spawn(
            dir,
            retention_months,
            now,
            DECODE_HISTORY_QUEUE_LINES,
            Arc::new(open_real_file),
            #[cfg(test)]
            None,
        )
    }

    /// A test writer with an injected opener, queue size or gate.
    #[cfg(test)]
    pub(crate) fn open_for_test(options: TestOptions) -> Self {
        Self::spawn(
            options.dir,
            options.retention_months,
            options.now,
            options.capacity,
            options.opener.unwrap_or_else(|| Arc::new(open_real_file)),
            options.gate,
        )
    }

    fn spawn(
        dir: PathBuf,
        retention_months: u32,
        now: UtcTimestamp,
        capacity: usize,
        opener: Opener,
        #[cfg(test)] gate: Option<Arc<WriterGate>>,
    ) -> Self {
        let (jobs_tx, jobs_rx) = mpsc::sync_channel::<Job>(capacity);
        let episode = Arc::new(Episode::default());
        let mut writer = Writer {
            dir: dir.clone(),
            retention_months,
            pruned_month: month_index(now.year(), now.month()),
            opener,
            episode: episode.clone(),
        };
        // Re-enter the dispatcher current at spawn: the global subscriber in
        // production (no change), a test's `set_default` capture in tests.
        let dispatch = tracing::dispatcher::get_default(|d| d.clone());
        let spawned = std::thread::Builder::new()
            .name("pancetta-decode-history".to_string())
            .spawn(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    writer.prune(now);
                    writer.run(
                        jobs_rx,
                        #[cfg(test)]
                        gate,
                    );
                })
            });
        let jobs = match spawned {
            Ok(_) => Some(jobs_tx),
            Err(e) => {
                error!(
                    target: LOG_TARGET,
                    "Decode history: could not start the writer thread for {}: {}; decodes and transmitted frames will not be recorded",
                    dir.display(),
                    e
                );
                None
            }
        };
        Self {
            inner: Some(Inner {
                dir,
                jobs,
                capacity,
                episode,
            }),
        }
    }

    /// Replay mode or `enabled = false`: no thread, no file, no pruning.
    pub(crate) fn disabled() -> Self {
        Self { inner: None }
    }

    /// The history directory, `None` when disabled.
    #[cfg(test)]
    pub(crate) fn dir(&self) -> Option<&Path> {
        self.inner.as_ref().map(|i| i.dir.as_path())
    }

    /// Queue one line. Never blocks: a full queue or a stopped writer counts
    /// the line as lost and opens the failure episode (one WARN).
    pub(crate) fn record(&self, line: HistoryLine) {
        let Some(inner) = &self.inner else {
            return;
        };
        let Some(jobs) = &inner.jobs else {
            inner.episode.lose(1, || {
                warn!(
                    target: LOG_TARGET,
                    "Decode history: the writer thread is not running; history lines for {} are dropped. Decoding and TX carry on.",
                    inner.dir.display()
                )
            });
            return;
        };
        match jobs.try_send(Job::Line(line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => inner.episode.lose(1, || {
                warn!(
                    target: LOG_TARGET,
                    "Decode history: the writer is {} lines behind; history lines are dropped until it catches up. Decoding and TX carry on.",
                    inner.capacity
                )
            }),
            Err(TrySendError::Disconnected(_)) => inner.episode.lose(1, || {
                warn!(
                    target: LOG_TARGET,
                    "Decode history: the writer thread has stopped; history lines for {} are dropped. Decoding and TX carry on.",
                    inner.dir.display()
                )
            }),
        }
    }

    /// Lines not recorded in the current failure episode.
    #[cfg(test)]
    pub(crate) fn lost_lines(&self) -> u64 {
        self.inner
            .as_ref()
            .map_or(0, |i| i.episode.lost.load(Ordering::Relaxed))
    }

    /// Block until the writer handled every line queued before this call.
    /// Only call after opening any writer gate.
    #[cfg(test)]
    pub(crate) fn drain_for_test(&self) {
        let Some(inner) = &self.inner else {
            return;
        };
        let jobs = inner.jobs.as_ref().expect("writer thread running");
        let (done, done_rx) = mpsc::channel();
        jobs.send(Job::Barrier(done))
            .expect("writer accepts barrier");
        done_rx.recv().expect("writer acknowledges barrier");
    }
}

/// The writer thread's state.
struct Writer {
    dir: PathBuf,
    retention_months: u32,
    /// Month index of the last retention pass.
    pruned_month: i64,
    opener: Opener,
    episode: Arc<Episode>,
}

impl Writer {
    fn run(&mut self, jobs: mpsc::Receiver<Job>, #[cfg(test)] gate: Option<Arc<WriterGate>>) {
        while let Ok(first) = jobs.recv() {
            #[cfg(test)]
            if let Some(gate) = &gate {
                gate.wait();
            }
            let mut pending: Vec<HistoryLine> = Vec::new();
            let mut job = Some(first);
            let mut taken = 0usize;
            while let Some(next) = job.take() {
                match next {
                    Job::Line(line) => pending.push(line),
                    #[cfg(test)]
                    Job::Barrier(done) => {
                        self.write(std::mem::take(&mut pending));
                        let _ = done.send(());
                    }
                }
                if taken < MAX_BATCH_LINES {
                    taken += 1;
                    job = jobs.try_recv().ok();
                }
            }
            self.write(pending);
        }
    }

    /// Prune when a line starts a later UTC month, then append each run of
    /// consecutive lines for one file with one write.
    fn write(&mut self, lines: Vec<HistoryLine>) {
        let mut group: Vec<HistoryLine> = Vec::new();
        for line in lines {
            let month = month_index(line.utc.year(), line.utc.month());
            if month > self.pruned_month {
                self.flush(std::mem::take(&mut group));
                self.pruned_month = month;
                self.prune(line.utc);
            }
            if group
                .last()
                .is_some_and(|last| file_name_for(last.utc) != file_name_for(line.utc))
            {
                self.flush(std::mem::take(&mut group));
            }
            group.push(line);
        }
        self.flush(group);
    }

    fn flush(&mut self, group: Vec<HistoryLine>) {
        let Some(first) = group.first() else {
            return;
        };
        let path = self.dir.join(file_name_for(first.utc));
        let mut buf = String::new();
        for line in &group {
            buf.push_str(&format_line(line));
            buf.push_str(LINE_ENDING);
        }
        let result = fs::create_dir_all(&self.dir)
            .and_then(|()| (self.opener)(&path))
            .and_then(|mut file| append_whole_lines(file.as_mut(), buf.as_bytes()));
        match result {
            Ok(()) => {
                if self.episode.open.swap(false, Ordering::AcqRel) {
                    let lost = self.episode.lost.swap(0, Ordering::Relaxed);
                    info!(
                        target: LOG_TARGET,
                        "Decode history: writing {} again; {} lines were not recorded.",
                        path.display(),
                        lost
                    );
                }
            }
            Err(e) => self.episode.lose(group.len() as u64, || {
                warn!(
                    target: LOG_TARGET,
                    "Decode history: could not write {}: {}. Decoding and TX carry on; history lines are dropped until a write succeeds.",
                    path.display(),
                    e
                )
            }),
        }
    }

    /// One retention pass with its own log lines.
    fn prune(&self, now: UtcTimestamp) {
        let report = prune_expired(&self.dir, now, self.retention_months);
        if let Some(e) = report.list_error {
            warn!(
                target: LOG_TARGET,
                "Decode history: could not list {} to remove old files: {}",
                self.dir.display(),
                e
            );
        }
        if !report.removed.is_empty() {
            info!(
                target: LOG_TARGET,
                "Decode history: removed {} {} older than {} months from {}: {}",
                report.removed.len(),
                if report.removed.len() == 1 { "file" } else { "files" },
                self.retention_months,
                self.dir.display(),
                report.removed.join(", ")
            );
        }
        for (path, e) in report.failed {
            warn!(
                target: LOG_TARGET,
                "Decode history: could not remove {}: {}",
                path.display(),
                e
            );
        }
    }
}

impl ApplicationCoordinator {
    /// The station's one decode history, created on first use and shared by
    /// the decode thread and the TX worker (also across supervisor
    /// restarts). Disabled under `--replay` and `enabled = false`.
    pub(crate) async fn ensure_decode_history(&mut self) -> Arc<DecodeHistory> {
        if let Some(history) = &self.decode_history {
            return history.clone();
        }
        let history = if self.replay_mode() {
            info!("Replay mode: decode history disabled; replayed decodes are not recorded");
            DecodeHistory::disabled()
        } else {
            let settings = self.config.read().await.decode_history.clone();
            if !settings.enabled {
                info!(
                    target: LOG_TARGET,
                    "Decode history: off ([decode_history] enabled = false)"
                );
                DecodeHistory::disabled()
            } else {
                let home_override = self.pancetta_home_override.as_deref();
                let data_dir = history_data_dir(home_override);
                let home = home_override.map(Path::to_path_buf).or_else(dirs::home_dir);
                match resolve_history_dir(&settings.directory, &data_dir, home.as_deref()) {
                    Ok(dir) => {
                        let kept = if settings.retention_months == 0 {
                            "every file kept".to_string()
                        } else {
                            format!("{} months kept", settings.retention_months)
                        };
                        info!(
                            target: LOG_TARGET,
                            "Decode history: appending every decode and transmitted frame to {} (one YYYY-MM-ALL.TXT per UTC month, {})",
                            dir.display(),
                            kept
                        );
                        DecodeHistory::open(dir, settings.retention_months, UtcTimestamp::now())
                    }
                    Err(e) => {
                        warn!(
                            target: LOG_TARGET,
                            "Decode history: off for this run, could not resolve [decode_history] directory {:?}: {}",
                            settings.directory,
                            e
                        );
                        DecodeHistory::disabled()
                    }
                }
            }
        };
        let history = Arc::new(history);
        self.decode_history = Some(history.clone());
        history
    }
}

/// The data directory history paths are relative to. With `home_override`
/// (tests) it is `<home>/.pancetta`; otherwise the process data directory
/// (I42). Under `cfg(test)` with no override it is a per-process temp dir,
/// never the real home.
fn history_data_dir(home_override: Option<&Path>) -> PathBuf {
    match home_override {
        Some(home) => home.join(pancetta_core::data_dir::DEFAULT_DIR_NAME),
        None => default_data_dir(),
    }
}

#[cfg(not(test))]
fn default_data_dir() -> PathBuf {
    pancetta_core::data_dir::current()
}

#[cfg(test)]
fn default_data_dir() -> PathBuf {
    std::env::temp_dir()
        .join(format!("pancetta-test-home-{}", std::process::id()))
        .join(pancetta_core::data_dir::DEFAULT_DIR_NAME)
}

#[cfg(test)]
#[path = "decode_history/tests/line_format_tests.rs"]
mod line_format_tests;

#[cfg(test)]
#[path = "decode_history/tests/retention_tests.rs"]
mod retention_tests;

#[cfg(test)]
#[path = "decode_history/tests/directory_tests.rs"]
mod directory_tests;

#[cfg(test)]
#[path = "decode_history/tests/writer_tests.rs"]
mod writer_tests;

#[cfg(test)]
#[path = "decode_history/tests/coordinator_tests.rs"]
mod coordinator_tests;

#[cfg(test)]
#[path = "decode_history/tests/producer_guard_tests.rs"]
mod producer_guard_tests;
