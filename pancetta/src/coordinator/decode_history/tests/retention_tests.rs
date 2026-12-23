//! PAN-567 scenario 3: files older than the retention are deleted, newer
//! ones and anything that is not exactly `YYYY-MM-ALL.TXT` are kept.

use super::*;

fn now() -> UtcTimestamp {
    UtcTimestamp::from_ymd_hms(2027, 1, 5, 12, 0, 0).unwrap()
}

fn plant(dir: &Path, name: &str) {
    fs::write(dir.join(name), b"x\n").unwrap();
}

#[test]
fn fourteen_month_old_file_is_deleted_and_newer_files_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "2025-11-ALL.TXT",
        "2025-12-ALL.TXT",
        "2026-01-ALL.TXT",
        "2026-06-ALL.TXT",
        "2027-01-ALL.TXT",
        "2027-03-ALL.TXT",
    ] {
        plant(dir.path(), name);
    }

    let report = prune_expired(dir.path(), now(), 12);

    assert_eq!(report.removed, vec!["2025-11-ALL.TXT", "2025-12-ALL.TXT"]);
    assert!(report.failed.is_empty());
    assert!(report.list_error.is_none());
    for gone in ["2025-11-ALL.TXT", "2025-12-ALL.TXT"] {
        assert!(!dir.path().join(gone).exists(), "{gone} should be deleted");
    }
    for kept in [
        "2026-01-ALL.TXT",
        "2026-06-ALL.TXT",
        "2027-01-ALL.TXT",
        "2027-03-ALL.TXT",
    ] {
        assert!(dir.path().join(kept).exists(), "{kept} should be kept");
    }
}

#[test]
fn zero_retention_keeps_every_file() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["2000-01-ALL.TXT", "2025-11-ALL.TXT", "2027-01-ALL.TXT"] {
        plant(dir.path(), name);
    }

    let report = prune_expired(dir.path(), now(), 0);

    assert!(report.removed.is_empty());
    for name in ["2000-01-ALL.TXT", "2025-11-ALL.TXT", "2027-01-ALL.TXT"] {
        assert!(dir.path().join(name).exists(), "{name} should be kept");
    }
}

#[test]
fn only_exact_history_names_are_touched() {
    let dir = tempfile::tempdir().unwrap();
    let survivors = [
        "ALL.TXT",
        "2020-01-all.txt",
        "2020-01-ALL.TXT.bak",
        "2020-13-ALL.TXT",
        "2020-1-ALL.TXT",
        "notes.txt",
    ];
    for name in survivors {
        plant(dir.path(), name);
    }
    fs::create_dir(dir.path().join("2020-02-ALL.TXT")).unwrap();
    #[cfg(unix)]
    {
        let target = dir.path().join("target.txt");
        fs::write(&target, b"keep\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("2020-03-ALL.TXT")).unwrap();
    }
    plant(dir.path(), "2020-04-ALL.TXT");

    let report = prune_expired(dir.path(), now(), 12);

    assert_eq!(report.removed, vec!["2020-04-ALL.TXT"]);
    assert!(!dir.path().join("2020-04-ALL.TXT").exists());
    for name in survivors {
        assert!(dir.path().join(name).exists(), "{name} should be kept");
    }
    assert!(dir.path().join("2020-02-ALL.TXT").is_dir());
    #[cfg(unix)]
    {
        let link = dir.path().join("2020-03-ALL.TXT");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(dir.path().join("target.txt").exists());
    }
}

#[test]
fn missing_directory_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let report = prune_expired(&dir.path().join("absent"), now(), 12);
    assert!(report.removed.is_empty());
    assert!(report.failed.is_empty());
    assert!(report.list_error.is_none());
}

#[test]
fn parse_history_file_name_accepts_only_the_exact_pattern() {
    assert_eq!(parse_history_file_name("2027-01-ALL.TXT"), Some((2027, 1)));
    assert_eq!(parse_history_file_name("1999-12-ALL.TXT"), Some((1999, 12)));
    for name in [
        "ALL.TXT",
        "2027-00-ALL.TXT",
        "2027-13-ALL.TXT",
        "2027-1-ALL.TXT",
        "27-01-ALL.TXT",
        "2027-01-all.txt",
        "2027-01-ALL.TXT.bak",
        "x2027-01-ALL.TXT",
        "2027_01-ALL.TXT",
        "2027-+1-ALL.TXT",
        "+027-01-ALL.TXT",
        "",
    ] {
        assert_eq!(parse_history_file_name(name), None, "{name:?}");
    }
    assert_eq!(month_index(2027, 1) - month_index(2025, 11), 14);
}
