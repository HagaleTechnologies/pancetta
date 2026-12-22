//! PAN-565: the autonomous never-call skip reads "on never-call list" in
//! Diagnostics (AC1).
use super::{skip_reason_key, skip_record_diagnostic};

fn record(call: &str, entry: &str) -> pancetta_qso::CqSkipRecord {
    pancetta_qso::CqSkipRecord {
        callsign: Some(call.into()),
        reason: pancetta_qso::SkipReason::NeverCall {
            entry: entry.into(),
        },
    }
}

#[test]
fn never_call_diagnostic_says_on_never_call_list() {
    let r = record("DL1ABC", "DL1ABC");
    let d = skip_record_diagnostic(&r);
    assert_eq!(d.text, "Skipped CQ from DL1ABC — on never-call list");
    assert_eq!(d.target, "qso.autonomous");
    assert_eq!(d.level, pancetta_core::DiagnosticLevel::Info);
    assert_eq!(skip_reason_key(&r.reason), "never_call");
}

#[test]
fn prefix_hit_diagnostic_names_the_entry() {
    let d = skip_record_diagnostic(&record("X91AA", "X9*"));
    assert_eq!(d.text, "Skipped CQ from X91AA — on never-call list (X9*)");
    let d = skip_record_diagnostic(&record("DL1ABC/P", "DL1ABC"));
    assert_eq!(
        d.text,
        "Skipped CQ from DL1ABC/P — on never-call list (DL1ABC)"
    );
}
