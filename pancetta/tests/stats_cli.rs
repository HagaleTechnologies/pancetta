use assert_cmd::Command;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;

const FIXTURE: &str = "<CALL:5>K1ABC<QSO_DATE:8>20260110<TIME_ON:6>120000<BAND:3>20m<MODE:3>FT8<GRIDSQUARE:4>FN42<STATE:2>MA<QSL_RCVD:1>Y<EOR>\n<CALL:5>W5XYZ<QSO_DATE:8>20260610<TIME_ON:6>120000<BAND:3>20m<MODE:3>FT8<GRIDSQUARE:6>EM12ab<STATE:2>tx<EOR>\n<CALL:6>JA1AAA<QSO_DATE:8>20260611<TIME_ON:6>120000<BAND:3>20m<MODE:3>FT8<GRIDSQUARE:4>PM95<lotw_qsl_rcvd:1>v<EOR>\n<CALL:6>DL1ZZZ<QSO_DATE:8>20260612<TIME_ON:6>120000<FREQ:5>7.074<MODE:3>FT8<GRIDSQUARE:4>JO62<EOR>\n<CALL:5>W1BAD<BAND:3>20m<EOR>\n";
struct Scratch {
    home: TempDir,
    cwd: TempDir,
}
impl Scratch {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            cwd: tempfile::tempdir().unwrap(),
        }
    }
    fn data_dir(&self) -> PathBuf {
        self.home.path().join(".pancetta")
    }
    fn db(&self) -> PathBuf {
        self.data_dir().join("qso.db")
    }
    fn adif(&self) -> PathBuf {
        self.data_dir().join("qsos.adi")
    }
    fn seed(&self, text: &str) {
        std::fs::create_dir_all(self.data_dir()).unwrap();
        std::fs::write(self.adif(), text).unwrap();
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("pancetta"));
        cmd.timeout(Duration::from_secs(60));
        cmd.env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env("XDG_DATA_HOME", self.home.path().join(".local/share"))
            .env("XDG_CACHE_HOME", self.home.path().join(".cache"))
            .env("USERPROFILE", self.home.path())
            .env_remove("PANCETTA_CALLSIGN")
            .current_dir(self.cwd.path());
        cmd
    }
}
fn tree(path: &Path) -> BTreeSet<PathBuf> {
    let mut entries = BTreeSet::new();
    if path.exists() {
        for e in std::fs::read_dir(path).unwrap() {
            let p = e.unwrap().path();
            entries.insert(p.clone());
            if p.is_dir() {
                entries.extend(tree(&p));
            }
        }
    }
    entries
}
#[test]
fn totals_by_band() {
    let s = Scratch::new();
    s.seed(FIXTURE);
    let o = s.command().arg("stats").output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(t.contains("20m: 3 QSOs, 3 calls, 2 entities (2 confirmed), 3 grids (2 confirmed), 2 states (1 confirmed)"));
    assert!(t.contains(
        "40m: 1 QSO, 1 call, 1 entity (0 confirmed), 1 grid (0 confirmed), 0 states (0 confirmed)"
    ));
    assert!(t.find("40m:").unwrap() < t.find("20m:").unwrap());
}
#[test]
fn worked_and_confirmed_are_separate() {
    let s = Scratch::new();
    s.seed("<CALL:5>K1ABC<QSO_DATE:8>20260110<QSL_RCVD:1>Y<EOR><CALL:6>JA1AAA<QSO_DATE:8>20260110<EQSL_QSL_RCVD:1>Y<EOR><CALL:6>DL1ZZZ<QSO_DATE:8>20260110<EOR><CALL:6>DL2ZZZ<QSO_DATE:8>20260110<LOTW_QSL_RCVD:1>V<EOR><CALL:5>G4AAA<QSO_DATE:8>20260110<QSL_RCVD:1>N<EOR><CALL:6>VK2AAA<QSO_DATE:8>20260110<EOR><CALL:5>Q9QQQ<QSO_DATE:8>20260110<EOR>");
    let o = s.command().arg("stats").output().unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains("Entities: 5 worked, 2 confirmed"));
}
#[test]
fn json_output_is_one_object_on_stdout() {
    let s = Scratch::new();
    s.seed(FIXTURE);
    let o = s.command().args(["stats", "--json"]).output().unwrap();
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["total"]["qsos"], 4);
    assert_eq!(v["unreadable"], 1);
    assert_eq!(v["bands"][0]["band"], "40m");
    assert!(o.stdout.ends_with(b"\n") && !o.stdout.ends_with(b"\n\n"));
    assert!(String::from_utf8_lossy(&o.stderr).contains("Record 5 (W1BAD):"));
}
#[test]
fn since_counts_only_qsos_on_or_after_the_date() {
    let two = Scratch::new();
    two.seed("<CALL:5>K1ABC<QSO_DATE:8>20260110<EOR><CALL:5>W5XYZ<QSO_DATE:8>20260610<EOR>");
    let o = two
        .command()
        .args(["stats", "--since", "2026-06-01"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains("Total: 1 QSO, 1 call"));
    let o = two
        .command()
        .args(["stats", "--since", "2026-06-01", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["total"]["qsos"], 1);
    let s = Scratch::new();
    s.seed(FIXTURE);
    let o = s
        .command()
        .args(["stats", "--since", "2026-06-01"])
        .output()
        .unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(t.contains("Since: 2026-06-01"));
    assert!(t.contains("Total: 3 QSOs, 3 calls"));
    let o = s
        .command()
        .args(["stats", "--since", "2026-06-01", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["total"]["qsos"], 3);
    assert_eq!(v["since"], "2026-06-01");
    let o = s
        .command()
        .args(["stats", "--since", "2027-01-01"])
        .output()
        .unwrap();
    assert_eq!(o.stdout, b"no contacts logged since 2027-01-01\n");
    let o = s
        .command()
        .args(["stats", "--since", "2026-6-1"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}
#[test]
fn empty_log_prints_no_contacts_and_creates_no_file() {
    let s = Scratch::new();
    let o = s.command().arg("stats").output().unwrap();
    assert!(o.status.success());
    assert_eq!(o.stdout, b"no contacts logged\n");
    let o = s
        .command()
        .args(["stats", "--since", "2026-06-01"])
        .output()
        .unwrap();
    assert_eq!(o.stdout, b"no contacts logged\n");
    let o = s.command().args(["stats", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(o.status.success());
    assert_eq!(v["total"]["qsos"], 0);
    assert!(tree(s.home.path()).is_empty());
    assert!(tree(s.cwd.path()).is_empty());
    s.seed("");
    let o = s.command().arg("stats").output().unwrap();
    assert!(o.status.success());
    assert_eq!(o.stdout, b"no contacts logged\n");
    assert_eq!(tree(&s.data_dir()), BTreeSet::from([s.adif()]));
}
#[test]
fn unreadable_records_are_reported_like_export() {
    let s = Scratch::new();
    s.seed(FIXTURE);
    let a = s.command().arg("stats").output().unwrap();
    let b = s.command().arg("export").output().unwrap();
    let line = "Record 5 (W1BAD): Missing required field: QSO_DATE; skipped.";
    assert!(String::from_utf8_lossy(&a.stderr).contains(line));
    assert!(String::from_utf8_lossy(&b.stderr).contains(line));
}
#[test]
fn band_control_characters_do_not_reach_the_terminal_raw() {
    let s = Scratch::new();
    s.seed(concat!(
        "<CALL:5>K1ABC<QSO_DATE:8>20260110<BAND:11>\u{1b}]0;PWNED\u{7}x<EOR>\n",
        "<CALL:5>W5XYZ<QSO_DATE:8>20260610<BAND:3>20m<EOR>\n",
    ));
    let o = s.command().arg("stats").output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!o.stdout.contains(&0x1b));
    assert!(!o.stdout.contains(&0x07));
    assert!(String::from_utf8_lossy(&o.stdout).contains("\\u{1b}]0;pwned\\u{7}x: 1 QSO, 1 call"));
    let o = s.command().args(["stats", "--json"]).output().unwrap();
    assert!(o.status.success());
    assert!(!o.stdout.contains(&0x1b));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["bands"][0]["band"], "20m");
    assert_eq!(v["bands"][1]["band"], "\u{1b}]0;pwned\u{7}x");
}
#[test]
fn stats_reads_the_logbook_and_writes_nothing() {
    let s = Scratch::new();
    s.seed(FIXTURE);
    for args in [vec!["stats"], vec!["stats", "--json"]] {
        assert!(s.command().args(args).output().unwrap().status.success());
    }
    assert_eq!(std::fs::read(s.adif()).unwrap(), FIXTURE.as_bytes());
    assert_eq!(tree(&s.data_dir()), BTreeSet::from([s.adif()]));
    assert!(tree(s.cwd.path()).is_empty());
}
#[test]
fn stats_refuses_an_unmigrated_index() {
    let s = Scratch::new();
    std::fs::create_dir_all(s.data_dir()).unwrap();
    std::fs::write(s.db(), "").unwrap();
    let o = s.command().arg("stats").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("then run this stats command again"));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("no contacts logged"));
}
#[test]
fn stats_reads_the_data_dir_logbook() {
    let s = Scratch::new();
    let dir = s.cwd.path().join("alternate");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("qsos.adi"), FIXTURE).unwrap();
    let o = s
        .command()
        .arg("--data-dir")
        .arg(&dir)
        .arg("stats")
        .output()
        .unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(t.contains(format!("Logbook: {}", dir.join("qsos.adi").display()).as_str()));
    assert!(t.contains("Total: 4 QSOs, 4 calls"));
    assert!(tree(s.home.path()).is_empty());
    assert_eq!(tree(&dir), BTreeSet::from([dir.join("qsos.adi")]));
}
#[test]
fn help_lists_stats_and_its_flags() {
    let s = Scratch::new();
    let o = s.command().arg("--help").output().unwrap();
    assert!(String::from_utf8_lossy(&o.stdout)
        .contains("Count QSOs, calls, DXCC entities, grids and US states per band"));
    let o = s.command().args(["stats", "--help"]).output().unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(t.contains("--since <YYYY-MM-DD>") && t.contains("--json"));
}
