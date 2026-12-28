//! Shared FT8 token vocabulary (PAN-330).
//!
//! One owner for the token-level policies that multiple crates previously
//! copied: whether a payload token is a *committed exchange* (report /
//! RR73 / RRR / 73 / RR), and the two *named* CQ-modifier policies —
//! what the encoder can pack versus what a decoded free-text CQ line may
//! carry. Recognition is deliberately separate from encodability: `12` is a
//! decoded CQ-zone modifier but is not directly packable, while `ABCD` packs
//! but is not a decoded whitelist token. Both facts are pinned by tests
//! below.
//!
//! [`cq_modifier`] reads that decoded modifier out of a CQ line for the
//! autonomous `CQ DX` / regional-CQ gate (PAN-292).

/// Is `tok` the payload of a committed exchange — the trailing token of a
/// standard FT8 exchange that commits or acknowledges a contact?
///
/// Recognizes (case-insensitively) `RR73`, `RRR`, `73`, `RR`, and signed
/// digit reports (`-12`, `+05`) with an optional leading `R` (`R-12`).
/// Grids, unsigned numbers, empty signs (`-`), and trailing junk are
/// rejected.
///
/// Moved from `pancetta_qso::autonomous::is_exchange_payload` (which
/// re-exports it) so the TUI's busy detector and the QSO engine share one
/// definition instead of verbatim copies (PAN-330).
pub fn is_exchange_payload(tok: &str) -> bool {
    let u = tok.to_uppercase();
    if u == "RR73" || u == "RRR" || u == "73" || u == "RR" {
        return true;
    }
    // Signal reports: "-12", "+05", "R-12", "R+05".
    let body = u.strip_prefix('R').unwrap_or(&u);
    if let Some(rest) = body.strip_prefix(['-', '+']) {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// Is `tok` the payload of a *closing* frame: `RR73`, `RRR`, `73` or `RR`
/// (case-insensitive)?
///
/// Every closing payload is an [`is_exchange_payload`]; the difference is
/// the signed report, which keeps an exchange open. PAN-572's manual busy
/// hold reads this to tell "the DX is still working someone" (a report)
/// from "the DX just finished with them" (a closing frame from the DX).
/// [`is_exchange_payload`] is unchanged, so the autonomous `DxBusy` skip and
/// the TUI's caller-busy detector keep counting closings as busy.
pub fn is_closing_payload(tok: &str) -> bool {
    let u = tok.to_uppercase();
    u == "RR73" || u == "RRR" || u == "73" || u == "RR"
}

/// Can the FT8 *encoder* pack `token` as a CQ modifier?
///
/// The packable policy (unchanged from `pancetta_ft8::encoder`'s private
/// `is_cq_modifier`): a nonempty token that is either one to four ASCII
/// uppercase letters (`DX`, `QRP`, `ABCD`) or exactly three ASCII digits
/// (`123`). Packing constraints are a property of the FT8 message format —
/// this says nothing about what a *decoded* line may carry; see
/// [`is_decoded_cq_modifier`].
pub fn is_packable_cq_modifier(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes.len() <= 4 && bytes.iter().all(|b| b.is_ascii_uppercase()) {
        return true;
    }
    bytes.len() == 3 && bytes.iter().all(|b| b.is_ascii_digit())
}

/// Is `token` a CQ modifier as it may appear in *decoded* free text?
///
/// The decoded policy (unchanged from the FT8 message validator's private
/// `is_valid_cq_modifier`, minus absence): a named whitelist seen in real
/// on-air traffic (`DX`, `NA`, `SA`, `EU`, `AS`, `AF`, `OC`, `QRP`, `POTA`,
/// `SOTA`, `FD`, `RU`, `TEST` — compared after ASCII case normalization),
/// or a short generic token of one to three ASCII letters or one to three
/// ASCII digits. An *empty* input is not a recognized token: modifier
/// absence stays a caller decision.
pub fn is_decoded_cq_modifier(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let upper: String = token.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "DX" | "NA"
            | "SA"
            | "EU"
            | "AS"
            | "AF"
            | "OC"
            | "QRP"
            | "POTA"
            | "SOTA"
            | "FD"
            | "RU"
            | "TEST"
    ) {
        return true;
    }
    let len = token.chars().count();
    if !(1..=4).contains(&len) {
        return false;
    }
    if len <= 3 && token.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    len <= 3 && token.chars().all(|c| c.is_ascii_alphabetic())
}

/// The CQ modifier of a decoded CQ line, as written: the second token of
/// `CQ <modifier> <call> …` when [`is_decoded_cq_modifier`] accepts it and a
/// further token follows. `None` for a plain `CQ <call> …`, a non-CQ line, or
/// a line with nothing after the modifier (PAN-292).
pub fn cq_modifier(text: &str) -> Option<&str> {
    let mut tokens = text.split_whitespace();
    if !tokens.next()?.eq_ignore_ascii_case("CQ") {
        return None;
    }
    let modifier = tokens.next()?;
    tokens.next()?;
    is_decoded_cq_modifier(modifier).then_some(modifier)
}

/// The rule a CQ modifier must meet, as the operator reads it (PAN-573).
pub const CQ_MODIFIER_RULE: &str =
    "A CQ modifier is 1 to 4 letters (DX, POTA) or exactly 3 digits (123)";

/// A CQ modifier the encoder cannot pack (PAN-573). `Display` states the
/// rule from [`CQ_MODIFIER_RULE`], so the TUI prompt, the coordinator and the
/// autonomous `cq_direction` path all explain a refusal the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CqModifierError {
    /// The normalised (trimmed, uppercased) text that was refused.
    pub input: String,
}

impl std::fmt::Display for CqModifierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(CQ_MODIFIER_RULE)
    }
}

impl std::error::Error for CqModifierError {}

/// The one validator for a CQ modifier we *send* (PAN-573): trims, ASCII
/// uppercases, maps empty to `Ok(None)` (no modifier, a plain CQ), and
/// otherwise accepts only what [`is_packable_cq_modifier`] accepts.
pub fn normalize_cq_modifier(raw: &str) -> Result<Option<String>, CqModifierError> {
    let normalized = raw.trim().to_ascii_uppercase();
    if normalized.is_empty() {
        return Ok(None);
    }
    if is_packable_cq_modifier(&normalized) {
        Ok(Some(normalized))
    } else {
        Err(CqModifierError { input: normalized })
    }
}

/// The one builder for the text of our own CQ (PAN-573):
/// `CQ [<modifier> ]<callsign>[ <grid>]`. The grid is cut to its four-character
/// field and uppercased (as the exchange renderer always has), and the
/// builder adds no delimiter after the last field. The callsign is inserted
/// verbatim and the assembled text is never trimmed, so a plain CQ
/// (`modifier: None`) renders byte-identically to the exchange text before
/// PAN-573, even for a padded callsign the exchange API accepts.
pub fn cq_text(modifier: Option<&str>, callsign: &str, grid: Option<&str>) -> String {
    let mut text = String::from("CQ ");
    if let Some(modifier) = modifier.map(str::trim).filter(|m| !m.is_empty()) {
        text.push_str(modifier);
        text.push(' ');
    }
    text.push_str(callsign);
    if let Some(grid) = grid.map(str::trim).filter(|g| !g.is_empty()) {
        text.push(' ');
        text.push_str(&grid.chars().take(4).collect::<String>().to_uppercase());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cq_modifier_table() {
        for ok in ["DX", "POTA", "123", "QRP"] {
            assert_eq!(normalize_cq_modifier(ok), Ok(Some(ok.to_string())), "{ok}");
        }
        assert_eq!(
            normalize_cq_modifier(" pota "),
            Ok(Some("POTA".to_string()))
        );
        assert_eq!(normalize_cq_modifier(""), Ok(None));
        assert_eq!(normalize_cq_modifier("   "), Ok(None));
        for bad in ["TOOLONG", "12", "9X"] {
            assert!(normalize_cq_modifier(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn cq_text_renders_all_shapes() {
        assert_eq!(
            cq_text(Some("POTA"), "K5ARH", Some("EM10")),
            "CQ POTA K5ARH EM10"
        );
        assert_eq!(cq_text(Some("DX"), "K5ARH", None), "CQ DX K5ARH");
        assert_eq!(cq_text(None, "K5ARH", Some("EM10")), "CQ K5ARH EM10");
        assert_eq!(cq_text(None, "K5ARH", None), "CQ K5ARH");
        assert_eq!(cq_text(None, "K5ARH", Some("em10aa")), "CQ K5ARH EM10");
    }

    /// A plain CQ keeps the exact bytes the exchange renderer produced before
    /// PAN-573 (`format!("CQ {}", callsign)`), including for a padded callsign
    /// the public exchange validator accepts. The builder must not trim.
    #[test]
    fn cq_text_plain_keeps_padded_callsign_bytes() {
        assert_eq!(cq_text(None, "W1ABC ", None), format!("CQ {}", "W1ABC "));
        assert_eq!(
            cq_text(None, "W1ABC ", Some("FN42")),
            format!("CQ {} {}", "W1ABC ", "FN42")
        );
    }

    #[test]
    fn cq_modifier_error_display_states_the_rule() {
        let err = normalize_cq_modifier("TOOLONG").unwrap_err();
        assert_eq!(
            err.to_string(),
            "A CQ modifier is 1 to 4 letters (DX, POTA) or exactly 3 digits (123)"
        );
    }

    #[test]
    fn cq_modifier_extraction_table() {
        for (text, expected) in [
            ("CQ DX W1ABC FN42", Some("DX")),
            ("cq dx w1abc fn42", Some("dx")),
            ("CQ EU DL1ABC", Some("EU")),
            ("CQ 123 K9ZZ EM48", Some("123")),
            ("CQ POTA K5ARH FN42", Some("POTA")),
            ("CQ W1ABC FN42", None),
            ("CQ W1ABC/P FN42", None),
            ("CQ DX", None),
            ("CQ ABCD K5ARH", None),
            ("CQDX W1ABC FN42", None),
            ("W1ABC K5ARH EM10", None),
            ("", None),
        ] {
            assert_eq!(cq_modifier(text), expected, "{text:?}");
        }
    }

    #[test]
    fn exchange_payload_table() {
        // Committed payloads (case-insensitive tokens and reports, optional R).
        for ok in [
            "RR73", "rr73", "RRR", "73", "RR", "-12", "+05", "R-12", "R+05", "R+5", "-0", "+00",
        ] {
            assert!(is_exchange_payload(ok), "expected committed: {ok:?}");
        }
        // Grids, unsigned numbers, empty signs, trailing junk, empty.
        for bad in [
            "FN42", "fn42", "RR7", "R", "", " ", "-", "+", "R+", "-12 ", "-1a", "12", "05",
            "R--12", "73x", "RR73RR73",
        ] {
            assert!(!is_exchange_payload(bad), "expected rejected: {bad:?}");
        }
    }

    #[test]
    fn cq_modifier_policy_table() {
        // Packable policy: 1-4 uppercase letters or exactly 3 digits.
        for ok in ["DX", "QRP", "NA", "ABCD", "A", "123"] {
            assert!(is_packable_cq_modifier(ok), "expected packable: {ok:?}");
        }
        for bad in [
            "", "dx", "Dx", "ABCDE", "12", "1234", "1", "AB1", "D-X", "DX ", "123 ", "Δ",
        ] {
            assert!(
                !is_packable_cq_modifier(bad),
                "expected unpackable: {bad:?}"
            );
        }
        // Decoded policy: named whitelist + 1-3 letters/digits, case-folded.
        for ok in [
            "DX", "dx", "Dx", "NA", "QRP", "POTA", "SOTA", "FD", "RU", "TEST", "AB", "A", "12",
            "123", "eu",
        ] {
            assert!(is_decoded_cq_modifier(ok), "expected decoded: {ok:?}");
        }
        for bad in ["", "ABCDE", "1234", "AB1", "AB CD", "POTAA", "Δ", "D-X"] {
            assert!(!is_decoded_cq_modifier(bad), "expected rejected: {bad:?}");
        }
        // The two policies deliberately diverge (PAN-330 decision 1):
        // `12` decodes but is not packable; `ABCD` packs but is not a
        // decoded whitelist/generic token.
        assert!(is_decoded_cq_modifier("12") && !is_packable_cq_modifier("12"));
        assert!(is_packable_cq_modifier("ABCD") && !is_decoded_cq_modifier("ABCD"));
    }

    #[test]
    fn callsign_token_table() {
        use crate::callsign::is_callsign_token;
        for ok in [
            "K5ARH",
            "DL1ABC",
            "EA8/K5ARH",
            "K5ARH/P",
            "VP2E/W5AU/P",
            "4X1RF",
            "k5arh",
            "FN42ab", // 6-char grid-shaped token: not a bare 4-char grid; the
                      // caller's grid/report disambiguation owns rejecting it
        ] {
            assert!(is_callsign_token(ok), "expected token: {ok:?}");
        }
        for bad in [
            "",
            "K5",           // too short (< 3)
            "123456789012", // too long (> 11)
            "FN42",         // bare 4-char grid shape is not a callsign
            "-12",          // report: no letter
            "R-12",
            "DX", // no digit
            "QRP",
            "73",
            "W1!",      // charset outside ASCII alphanumeric + '/'
            "W1 ",      // interior space
            "/K1ABC",   // empty leading slash component
            "K1ABC/",   // empty trailing slash component
            "K1ABC//P", // empty interior slash component
            "Δ5ARH",    // non-ASCII
        ] {
            assert!(!is_callsign_token(bad), "expected rejected: {bad:?}");
        }
    }
}

#[cfg(test)]
#[path = "ft8_tokens/tests/closing_payload_tests.rs"]
mod closing_payload_tests;
