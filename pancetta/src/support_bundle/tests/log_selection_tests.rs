//! Log selection: caps, age, allowlist, symlinks (PAN-568).

use super::*;
use std::time::{Duration, SystemTime};

fn request_for(data_dir: &Path, max_total_bytes: usize, max_log_age: Duration) -> Request {
    Request {
        data_dir: data_dir.to_path_buf(),
        config_override: None,
        effective: Ok((Config::default(), pancetta_config::LoadReport::default())),
        home: None,
        now: SystemTime::now(),
        version_line: "0.9.6 (test)".into(),
        max_total_bytes,
        max_log_age,
    }
}

fn write_log(data_dir: &Path, name: &str, lines: usize) {
    let dir = data_dir.join("logs");
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = (0..lines)
        .map(|i| format!("line {i:05} of the log {name}\n"))
        .collect();
    std::fs::write(dir.join(name), body).unwrap();
}

fn set_age(path: &Path, age: Duration) {
    let mtime = SystemTime::now()
        .checked_sub(age)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    std::fs::File::options()
        .append(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

#[test]
fn logs_are_capped_newest_first_at_line_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let logs = data_dir.join("logs");
    std::fs::create_dir_all(&logs).unwrap();

    // The newest log is large; the older one would not fit after it.
    write_log(data_dir, "pancetta.log.2026-01-02", 120);
    write_log(data_dir, "pancetta.log.2026-01-01", 120);
    // The older log stays recent (2 h) so the age rule is not what omits it.
    let older = logs.join("pancetta.log.2026-01-01");
    set_age(&older, Duration::from_secs(2 * 3600));

    let request = request_for(data_dir, 4096, Duration::from_secs(24 * 3600));
    let bundle = collect(&request);
    let log_members: Vec<&Member> = bundle
        .members
        .iter()
        .filter(|member| member.is_log)
        .collect();

    // The newest log was cut from the front at a line boundary and is
    // marked truncated; it keeps its newest lines.
    assert_eq!(log_members.len(), 1, "only the newest log fits");
    let member = log_members[0];
    assert!(member.truncated, "newest log should be truncated");
    assert!(member.contents.ends_with('\n'));
    let first_line: String = member.contents.lines().next().unwrap().to_string();
    // The cut starts on a line boundary: a whole `line NNNNN ...` line.
    assert!(
        first_line.starts_with("line ")
            && first_line.ends_with(" of the log pancetta.log.2026-01-02"),
        "first line: {first_line}"
    );
    let last_line = member.contents.lines().last().unwrap();
    assert_eq!(last_line, "line 00119 of the log pancetta.log.2026-01-02");

    // The older log is omitted with the size-limit reason.
    let manifest = bundle
        .members
        .iter()
        .find(|member| member.name == "manifest.json")
        .unwrap();
    assert!(manifest.contents.contains("pancetta.log.2026-01-01"));
    assert!(manifest.contents.contains("size limit"));

    // The member sizes sum to at most the cap.
    let total: usize = bundle
        .members
        .iter()
        .map(|member| member.contents.len())
        .sum();
    assert!(total <= 4096, "total {total} over the cap");
}

#[test]
fn log_size_limit_discards_partial_lines() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir(&logs).unwrap();
    let log = logs.join("pancetta.log");
    let request = request_for(dir.path(), MAX_TOTAL_BYTES, MAX_LOG_AGE);
    let scrubber = Scrubber::from_values(vec!["hunter2-test".into(), "xy".into()], None, None);

    // The budget starts inside the password on the last line.
    std::fs::write(&log, "older line\npassword: hunter2-test").unwrap();
    let mut omitted = Vec::new();
    assert!(collect_logs(&request, 6, &scrubber, &mut omitted).is_empty());
    assert_eq!(omitted[0].reason, "size limit");

    // The raw line fits, but the replacement marker makes it too long.
    std::fs::write(&log, "value: xy").unwrap();
    omitted.clear();
    assert!(collect_logs(&request, 9, &scrubber, &mut omitted).is_empty());
    assert_eq!(omitted[0].reason, "size limit");
}

#[test]
fn only_recent_regular_pancetta_logs_are_collected() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let logs = data_dir.join("logs");
    std::fs::create_dir_all(&logs).unwrap();

    std::fs::write(logs.join("qsos.adi"), "not a log").unwrap();
    std::fs::write(logs.join("qso.db"), "not a log").unwrap();
    std::fs::write(logs.join("pancetta.log.bak"), "not a log").unwrap();
    std::fs::write(logs.join("recording.wav"), "not a log").unwrap();
    // A directory whose name matches the allowlist is never read.
    std::fs::create_dir_all(logs.join("pancetta.log.2099-01-01")).unwrap();
    write_log(data_dir, "pancetta.log.2026-01-02", 10);
    write_log(data_dir, "pancetta.log", 10);
    write_log(data_dir, "pancetta.log.2026-01-01", 10);

    // 25 hours ago, with the default 24-hour age: omitted. `pancetta.log`
    // is pinned 1 hour back so the newest-first order is deterministic.
    let old = logs.join("pancetta.log.2026-01-01");
    set_age(&old, Duration::from_secs(25 * 3600));
    let yesterday = logs.join("pancetta.log");
    set_age(&yesterday, Duration::from_secs(3600));

    // A symlink named like today's log is listed as `not a regular file`
    // and never followed.
    #[cfg(unix)]
    std::os::unix::fs::symlink("/nonexistent/target", logs.join("pancetta.log.2026-01-03"))
        .unwrap();

    let request = request_for(data_dir, 20 * 1024 * 1024, Duration::from_secs(24 * 3600));
    let bundle = collect(&request);
    let names: Vec<&str> = bundle
        .members
        .iter()
        .filter(|member| member.is_log)
        .map(|member| member.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["logs/pancetta.log.2026-01-02", "logs/pancetta.log"]
    );

    let manifest = bundle
        .members
        .iter()
        .find(|member| member.name == "manifest.json")
        .unwrap();
    assert!(
        manifest.contents.contains("older than 24 hours"),
        "manifest: {}",
        manifest.contents
    );
    #[cfg(unix)]
    assert!(manifest.contents.contains("not a regular file"));
    // The allowlisted strangers were never read or listed as members.
    assert!(!names.iter().any(|name| name.contains("qsos.adi")));
    assert!(!names.iter().any(|name| name.contains("qso.db")));
    assert!(!names.iter().any(|name| name.contains("bak")));
}
