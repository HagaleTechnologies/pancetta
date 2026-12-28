//! Activity-table tests: parsing, compact storage and lookup (PAN-575).

use super::*;

/// Invented calls and dates; 2026-12-27 is the fixed "today".
const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/lotw-user-activity.csv"
));

fn today() -> i32 {
    day_number(2026, 12, 27)
}

#[test]
fn lookup_prefers_exact_then_portable_base() {
    let table = ActivityTable::parse(FIXTURE.as_bytes()).unwrap();

    // Exact match first, even when the exact row is older than the base.
    assert_eq!(
        table.last_upload_day("DL1ABC/P"),
        Some(day_number(2026, 12, 1))
    );
    // A /P call with no exact row falls back to the base call.
    assert_eq!(
        table.last_upload_day("DL1ABC/M"),
        Some(day_number(2026, 12, 7))
    );
    // Lookup is case-insensitive.
    assert_eq!(
        table.last_upload_day("dl1abc/p"),
        Some(day_number(2026, 12, 1))
    );
    // A resolved hash render uses its known callsign.
    assert_eq!(
        table.last_upload_day("<K5ARH>"),
        Some(day_number(2026, 12, 20))
    );
    // Other decorations still match exactly.
    assert_eq!(
        table.last_upload_day("OE3XYZ/P"),
        Some(day_number(2026, 12, 25))
    );
    // An unresolved hash render, a missing call and an undecorated call
    // that only exists decorated all have no verdict.
    assert_eq!(table.last_upload_day("<...>"), None);
    assert_eq!(table.last_upload_day("ZZ1ZZZ"), None);
    // /MM is not one of the two portable suffixes, so no base fallback.
    assert_eq!(table.last_upload_day("DL1ABC/MM"), None);
    // The base of a decorated-only row is not evidence for the base.
    assert_eq!(table.last_upload_day("OE3XYZ"), None);
}

#[test]
fn utc_age_limit_is_inclusive() {
    let table = ActivityTable::parse(
        b"AA1AA,2026-12-27,00:00:00\n\
          BB2BB,2025-12-27,00:00:00\n\
          CC3CC,2025-12-26,00:00:00\n\
          DD4DD,2026-12-28,00:00:00\n",
    )
    .unwrap();
    let limit = 365;
    assert!(table.is_recent("AA1AA", today(), limit)); // age 0
    assert!(table.is_recent("BB2BB", today(), limit)); // age = limit
    assert!(!table.is_recent("CC3CC", today(), limit)); // limit + 1
    assert!(!table.is_recent("DD4DD", today(), limit)); // future date
    assert!(!table.is_recent("ZZ1ZZZ", today(), limit)); // no verdict
}

#[test]
fn compact_table_sorts_and_keeps_latest_duplicate() {
    let table = ActivityTable::parse(
        b"ZZ1ZZ,2026-01-01,00:00:00\n\
          AA1AA,2026-06-01,00:00:00\n\
          AA1AA,2026-12-01,00:00:00\n",
    )
    .unwrap();
    // Unsorted input loads sorted, duplicates reduced to the latest day.
    assert_eq!(table.len(), 2);
    assert_eq!(table.row_call(0), "AA1AA");
    assert_eq!(table.row_call(1), "ZZ1ZZ");
    assert_eq!(
        table.last_upload_day("AA1AA"),
        Some(day_number(2026, 12, 1))
    );
}

#[test]
fn parse_rejects_malformed_input() {
    let cases: &[&[u8]] = &[
        b"",
        b"\n",
        b"<html><body>Service unavailable</body></html>\n",
        b"DL1ABC,2026-12-07\n",
        b"DL1ABC,2026-12-07,15:21:03,extra\n",
        b"DL1//ABC,2026-12-07,15:21:03\n",
        b"/DL1ABC,2026-12-07,15:21:03\n",
        b"DL1ABC/,2026-12-07,15:21:03\n",
        b"DL1ABC,2026-13-07,15:21:03\n",
        b"DL1ABC,2026-02-30,15:21:03\n",
        b"DL1ABC,2026-12-7,15:21:03\n",
        b"DL1ABC,2026-12-07,25:21:03\n",
        b"DL1ABC,2026-12-07,15:61:03\n",
        b"DL1ABC,2026-12-07,15:21:03\nOK1XX,NOT-A-DATE,15:21:03\n",
    ];
    for case in cases {
        assert!(
            ActivityTable::parse(case).is_err(),
            "accepted malformed input: {case:?}"
        );
    }
    // LF and CRLF endings are both accepted, as is a trailing newline.
    assert!(ActivityTable::parse(b"DL1ABC,2026-12-07,15:21:03\r\n").is_ok());
    assert!(ActivityTable::parse(b"DL1ABC,2026-12-07,15:21:03\n").is_ok());
    // A prefix-portable form is a valid callsign.
    assert!(ActivityTable::parse(b"2A/DJ6AU,2026-12-07,15:21:03\n").is_ok());
}

#[test]
fn parse_rejects_non_utf8() {
    assert!(ActivityTable::parse(&[0xff, 0xfe, b'\n']).is_err());
}

#[test]
fn read_saved_caps_at_the_byte_limit() {
    let dir = tempfile::tempdir().unwrap();
    let over = vec![b'A'; MAX_CSV_BYTES + 1];
    std::fs::write(cache_path(dir.path()), &over).unwrap();
    let err = read_saved(&cache_path(dir.path())).unwrap_err();
    assert!(err.to_string().contains("exceeds"), "{err}");
    std::fs::write(cache_path(dir.path()), FIXTURE.as_bytes()).unwrap();
    let bytes = read_saved(&cache_path(dir.path())).unwrap();
    assert_eq!(bytes, FIXTURE.as_bytes());
}
