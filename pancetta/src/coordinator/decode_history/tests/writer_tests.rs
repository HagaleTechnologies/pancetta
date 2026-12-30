//! PAN-567: the writer thread. Lines land in the file for their UTC month,
//! whole and in order; retention runs at start and at each new month; a
//! full disk or a stalled writer logs one warning and never blocks a
//! producer (scenario 4, AC5, AC6, AC12).

use super::*;
use pancetta_ft8::{DecodedMessage, Ft8Message, Protocol};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SCENARIO: &str = "270105_123015    14.074 Rx FT8     -7  0.2 1450 CQ DL1ABC JO31";

fn jan5(h: u32, m: u32, s: u32) -> UtcTimestamp {
    UtcTimestamp::from_ymd_hms(2027, 1, 5, h, m, s).unwrap()
}

fn rx_line(utc: UtcTimestamp, text: &str) -> HistoryLine {
    let mut d = DecodedMessage::new(Ft8Message::from_text(text), -7.0, 1.0, 1450.0, 0.7);
    d.stamp_decode_origin(0);
    d.text = text.to_string();
    HistoryLine::rx(utc, 14_074_000, Protocol::Ft8, &d)
}

fn scenario_line() -> HistoryLine {
    rx_line(jan5(12, 30, 15), "CQ DL1ABC JO31")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// Collects formatted log output so a test can assert on it.
#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    /// Lines at `level` (`"WARN"`, `"INFO"`) under this module's target.
    fn lines(&self, level: &str) -> Vec<String> {
        let marker = format!(" {level} ");
        self.text()
            .lines()
            .filter(|l| l.contains(&marker) && l.contains("pancetta::decode_history"))
            .map(str::to_string)
            .collect()
    }
}

/// Capture every log line on this thread, and on any writer thread opened
/// while the guard lives (the writer re-enters the spawn-time dispatcher).
fn capture_logs() -> (Capture, tracing::subscriber::DefaultGuard) {
    let capture = Capture(Arc::new(Mutex::new(Vec::new())));
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}

/// A file whose every write fails like a full disk.
#[derive(Default)]
struct FullFile(io::Cursor<Vec<u8>>);

impl Read for FullFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for FullFile {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "no space left on device",
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for FullFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

impl HistoryFile for FullFile {
    fn truncate_to(&mut self, _len: u64) -> io::Result<()> {
        Ok(())
    }
}

/// Opens a full-disk file while `full` is set, the real file otherwise.
fn full_disk_opener(full: Arc<AtomicBool>) -> Opener {
    Arc::new(
        move |path: &Path| -> io::Result<Box<dyn HistoryFile + Send>> {
            if full.load(Ordering::SeqCst) {
                Ok(Box::new(FullFile::default()))
            } else {
                open_real_file(path)
            }
        },
    )
}

/// An in-memory file whose writes fail once `budget` bytes are spent,
/// after writing whatever still fits (a disk filling mid-append).
struct FillingDisk {
    data: io::Cursor<Vec<u8>>,
    budget: usize,
    rollback_fails: bool,
}

impl FillingDisk {
    fn holding(bytes: &[u8], budget: usize) -> Self {
        let mut data = io::Cursor::new(bytes.to_vec());
        data.set_position(bytes.len() as u64);
        Self {
            data,
            budget,
            rollback_fails: false,
        }
    }
}

impl Read for FillingDisk {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.data.read(buf)
    }
}

impl Write for FillingDisk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.budget == 0 {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no space left on device",
            ));
        }
        let n = buf.len().min(self.budget);
        self.budget -= n;
        self.data.write(&buf[..n])
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for FillingDisk {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.data.seek(pos)
    }
}

impl HistoryFile for FillingDisk {
    fn truncate_to(&mut self, len: u64) -> io::Result<()> {
        if self.rollback_fails {
            return Err(io::Error::from_raw_os_error(22));
        }
        self.data.get_mut().truncate(len as usize);
        Ok(())
    }
}

fn whole(lines: &[&str]) -> String {
    lines.iter().map(|l| format!("{l}{LINE_ENDING}")).collect()
}

#[test]
fn rx_line_lands_in_the_file_named_for_its_utc_month() {
    let dir = tempfile::tempdir().unwrap();
    let history = DecodeHistory::open_for_test(TestOptions::new(dir.path(), jan5(12, 0, 0)));
    assert_eq!(history.dir(), Some(dir.path()));

    history.record(scenario_line());
    history.drain_for_test();

    assert_eq!(
        read(&dir.path().join("2027-01-ALL.TXT")),
        format!("{SCENARIO}{LINE_ENDING}")
    );
}

#[test]
fn lines_from_two_months_go_to_two_files_in_arrival_order() {
    let dir = tempfile::tempdir().unwrap();
    let history = DecodeHistory::open_for_test(TestOptions::new(dir.path(), jan5(12, 0, 0)));
    let jan_last = UtcTimestamp::from_ymd_hms(2027, 1, 31, 23, 59, 45).unwrap();
    let feb_first = UtcTimestamp::from_ymd_hms(2027, 2, 1, 0, 0, 0).unwrap();

    history.record(rx_line(jan_last, "CQ A1AAA FN42"));
    history.record(rx_line(feb_first, "CQ B1BBB FN42"));
    history.record(rx_line(jan_last, "CQ C1CCC FN42"));
    history.record(rx_line(feb_first, "CQ D1DDD FN42"));
    history.drain_for_test();

    let jan = read(&dir.path().join("2027-01-ALL.TXT"));
    let feb = read(&dir.path().join("2027-02-ALL.TXT"));
    let jan: Vec<&str> = jan.lines().collect();
    let feb: Vec<&str> = feb.lines().collect();
    assert_eq!(jan.len(), 2);
    assert_eq!(feb.len(), 2);
    assert!(jan[0].ends_with("CQ A1AAA FN42") && jan[0].starts_with("270131_235945"));
    assert!(jan[1].ends_with("CQ C1CCC FN42"));
    assert!(feb[0].ends_with("CQ B1BBB FN42") && feb[0].starts_with("270201_000000"));
    assert!(feb[1].ends_with("CQ D1DDD FN42"));
}

#[test]
fn appends_to_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2027-01-ALL.TXT");
    let earlier = "270105_121500    14.074 Rx FT8    -10  0.1  800 CQ K1ABC FN42";
    fs::write(&path, format!("{earlier}{LINE_ENDING}")).unwrap();
    let history = DecodeHistory::open_for_test(TestOptions::new(dir.path(), jan5(12, 0, 0)));

    history.record(scenario_line());
    history.drain_for_test();

    assert_eq!(read(&path), whole(&[earlier, SCENARIO]));
}

#[test]
fn torn_tail_is_terminated_before_the_next_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2027-01-ALL.TXT");
    fs::write(&path, "270105_1230").unwrap();
    let history = DecodeHistory::open_for_test(TestOptions::new(dir.path(), jan5(12, 0, 0)));

    history.record(scenario_line());
    history.drain_for_test();

    let content = read(&path);
    assert_eq!(content, whole(&["270105_1230", SCENARIO]));
    assert_eq!(content.lines().last(), Some(SCENARIO));
}

#[test]
fn failed_append_is_rolled_back_and_the_next_line_is_whole() {
    let first = whole(&["first"]);
    let second = whole(&["second line"]);
    let third = whole(&["third"]);

    // The disk fills part-way through the second line: it is rolled back.
    let mut file = FillingDisk::holding(first.as_bytes(), 4);
    let err = append_whole_lines(&mut file, second.as_bytes()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    assert_eq!(file.data.get_ref().as_slice(), first.as_bytes());

    // Space again: the next line is whole and on its own line.
    file.budget = usize::MAX;
    append_whole_lines(&mut file, third.as_bytes()).unwrap();
    assert_eq!(
        String::from_utf8(file.data.get_ref().clone()).unwrap(),
        whole(&["first", "third"])
    );

    // When the rollback fails too, the torn fragment is terminated before
    // the next line, so no two records share a line.
    let mut file = FillingDisk::holding(first.as_bytes(), 4);
    file.rollback_fails = true;
    append_whole_lines(&mut file, second.as_bytes()).unwrap_err();
    file.budget = usize::MAX;
    append_whole_lines(&mut file, third.as_bytes()).unwrap();
    let text = String::from_utf8(file.data.get_ref().clone()).unwrap();
    assert_eq!(text, format!("{first}seco{LINE_ENDING}{third}"));
    assert_eq!(text.lines().last(), Some("third"));
}

#[test]
fn line_ending_is_crlf_on_windows_and_lf_elsewhere() {
    assert_eq!(LINE_ENDING, if cfg!(windows) { "\r\n" } else { "\n" });

    let dir = tempfile::tempdir().unwrap();
    let history = DecodeHistory::open_for_test(TestOptions::new(dir.path(), jan5(12, 0, 0)));
    history.record(scenario_line());
    history.drain_for_test();

    let bytes = fs::read(dir.path().join("2027-01-ALL.TXT")).unwrap();
    assert!(bytes.ends_with(LINE_ENDING.as_bytes()));
    assert_eq!(bytes, format!("{SCENARIO}{LINE_ENDING}").into_bytes());
}

#[test]
fn opening_the_writer_prunes_expired_months_before_the_first_write() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("2025-11-ALL.TXT"), "old\n").unwrap();
    fs::write(dir.path().join("2026-01-ALL.TXT"), "kept\n").unwrap();
    let (capture, _guard) = capture_logs();

    let history = DecodeHistory::open_for_test(TestOptions {
        retention_months: 12,
        ..TestOptions::new(dir.path(), jan5(12, 0, 0))
    });
    history.drain_for_test();

    assert!(!dir.path().join("2025-11-ALL.TXT").exists());
    assert!(dir.path().join("2026-01-ALL.TXT").exists());
    let removed: Vec<String> = capture
        .lines("INFO")
        .into_iter()
        .filter(|l| l.contains("2025-11-ALL.TXT"))
        .collect();
    assert_eq!(removed.len(), 1, "{}", capture.text());
    assert!(removed[0].contains("removed 1 file older than 12 months"));

    history.record(scenario_line());
    history.drain_for_test();
    assert_eq!(
        read(&dir.path().join("2027-01-ALL.TXT")),
        format!("{SCENARIO}{LINE_ENDING}")
    );
}

#[test]
fn a_new_utc_month_prunes_again_while_running() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("2026-10-ALL.TXT"), "x\n").unwrap();
    fs::write(dir.path().join("2026-11-ALL.TXT"), "x\n").unwrap();

    let history = DecodeHistory::open_for_test(TestOptions {
        retention_months: 1,
        ..TestOptions::new(
            dir.path(),
            UtcTimestamp::from_ymd_hms(2026, 12, 31, 23, 0, 0).unwrap(),
        )
    });
    history.drain_for_test();
    assert!(!dir.path().join("2026-10-ALL.TXT").exists());
    assert!(dir.path().join("2026-11-ALL.TXT").exists());

    let new_year = UtcTimestamp::from_ymd_hms(2027, 1, 1, 0, 0, 15).unwrap();
    history.record(rx_line(new_year, "CQ DL1ABC JO31"));
    history.drain_for_test();

    assert!(!dir.path().join("2026-11-ALL.TXT").exists());
    let jan = read(&dir.path().join("2027-01-ALL.TXT"));
    assert_eq!(jan.lines().count(), 1);
    assert!(jan.starts_with("270101_000015"));
}

#[test]
fn full_disk_logs_one_warning_for_ten_lines_then_one_recovery_line() {
    let dir = tempfile::tempdir().unwrap();
    let full = Arc::new(AtomicBool::new(true));
    let (capture, _guard) = capture_logs();
    let history = DecodeHistory::open_for_test(TestOptions {
        opener: Some(full_disk_opener(full.clone())),
        ..TestOptions::new(dir.path(), jan5(12, 0, 0))
    });
    let path = dir.path().join("2027-01-ALL.TXT");

    for i in 0..10 {
        history.record(rx_line(jan5(12, 30, 15), &format!("CQ K{i}ABC FN42")));
    }
    history.drain_for_test();

    let warns = capture.lines("WARN");
    assert_eq!(warns.len(), 1, "{}", capture.text());
    assert!(warns[0].contains("no space left on device"), "{}", warns[0]);
    assert!(fs::read(&path).map(|b| b.is_empty()).unwrap_or(true));
    assert_eq!(history.lost_lines(), 10);

    full.store(false, Ordering::SeqCst);
    history.record(scenario_line());
    history.drain_for_test();

    let infos: Vec<String> = capture
        .lines("INFO")
        .into_iter()
        .filter(|l| l.contains("10 lines were not recorded"))
        .collect();
    assert_eq!(infos.len(), 1, "{}", capture.text());
    assert_eq!(capture.lines("WARN").len(), 1);
    assert_eq!(read(&path), format!("{SCENARIO}{LINE_ENDING}"));
    assert_eq!(history.lost_lines(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn dev_full_enospc_logs_one_warning() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/dev/full", dir.path().join("2027-01-ALL.TXT")).unwrap();
    let (capture, _guard) = capture_logs();
    let history = DecodeHistory::open_for_test(TestOptions::new(dir.path(), jan5(12, 0, 0)));

    for i in 0..10 {
        history.record(rx_line(jan5(12, 30, 15), &format!("CQ K{i}ABC FN42")));
    }
    history.drain_for_test();

    let warns = capture.lines("WARN");
    assert_eq!(warns.len(), 1, "{}", capture.text());
    assert!(warns[0].contains("os error 28"), "{}", warns[0]);
    let text = capture.text().to_lowercase();
    assert!(
        !text.contains("roll back") && !text.contains("rollback"),
        "{text}"
    );
    assert_eq!(history.lost_lines(), 10);
}

#[test]
fn stalled_writer_never_blocks_record_and_counts_drops() {
    let dir = tempfile::tempdir().unwrap();
    let gate = WriterGate::closed();
    let (capture, _guard) = capture_logs();
    let history = DecodeHistory::open_for_test(TestOptions {
        capacity: 4,
        gate: Some(gate.clone()),
        ..TestOptions::new(dir.path(), jan5(12, 0, 0))
    });

    let started = Instant::now();
    for i in 0..10 {
        history.record(rx_line(jan5(12, 30, 15), &format!("CQ K{i}ABC FN42")));
    }
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "record waited {:?}",
        started.elapsed()
    );
    let lost_before = history.lost_lines();
    assert!(lost_before > 0);
    let warns = capture.lines("WARN");
    assert_eq!(warns.len(), 1, "{}", capture.text());
    assert!(warns[0].contains("lines behind"), "{}", warns[0]);

    gate.open();
    history.drain_for_test();

    let content = read(&dir.path().join("2027-01-ALL.TXT"));
    let written: Vec<usize> = content
        .lines()
        .map(|l| {
            let call = l.split_whitespace().nth(8).unwrap();
            call[1..2].parse().unwrap()
        })
        .collect();
    assert_eq!(written.len() as u64 + lost_before, 10);
    assert!(written.windows(2).all(|w| w[0] < w[1]), "{written:?}");
    let infos: Vec<String> = capture
        .lines("INFO")
        .into_iter()
        .filter(|l| l.contains(&format!("{lost_before} lines were not recorded")))
        .collect();
    assert_eq!(infos.len(), 1, "{}", capture.text());
    assert_eq!(capture.lines("WARN").len(), 1);
}

#[test]
fn disabled_history_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let history = DecodeHistory::disabled();
    assert_eq!(history.dir(), None);

    history.record(scenario_line());
    history.drain_for_test();

    assert_eq!(history.lost_lines(), 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
