//! PAN-572: the closing-payload rule beside the shared exchange rule.

use super::*;

#[test]
fn closing_payload_table() {
    for ok in ["RR73", "rr73", "RRR", "73", "RR", "rr", "Rr73"] {
        assert!(is_closing_payload(ok), "expected closing: {ok:?}");
    }
    for bad in [
        "-12", "R-12", "+05", "R+05", "FN42", "RR7", "R", "", " ", "73x", "RR73RR73",
    ] {
        assert!(!is_closing_payload(bad), "expected not closing: {bad:?}");
    }
}

#[test]
fn closing_tokens_are_the_non_report_exchange_payloads() {
    // The same token list `exchange_payload_table` pins, plus its rejects.
    let tokens = [
        "RR73", "rr73", "RRR", "73", "RR", "-12", "+05", "R-12", "R+05", "R+5", "-0", "+00",
        "FN42", "fn42", "RR7", "R", "", " ", "-", "+", "R+", "-12 ", "-1a", "12", "05", "R--12",
        "73x", "RR73RR73",
    ];
    for tok in tokens {
        if is_closing_payload(tok) {
            assert!(
                is_exchange_payload(tok),
                "closing implies exchange: {tok:?}"
            );
        }
        if is_exchange_payload(tok) {
            let u = tok.to_uppercase();
            let body = u.strip_prefix('R').unwrap_or(&u);
            let signed_report = body.starts_with(['-', '+']);
            assert_eq!(
                is_closing_payload(tok),
                !signed_report,
                "an exchange token is closing exactly when it is not a signed report: {tok:?}"
            );
        }
    }
}
