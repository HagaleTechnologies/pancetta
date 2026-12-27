//! `redact_all` (PAN-568): whole-text redaction without the display trim
//! and clip of [`crate::error_redaction::sanitize_error_body`].

use crate::error_redaction::redact_all;

#[test]
fn redacts_every_occurrence_without_trimming_or_clipping() {
    let pad = "x".repeat(250);
    let text = format!("  {pad} token-hunter2 token-hunter2 {pad}  ");
    let (out, count) = redact_all(&text, &["hunter2"]);
    // Leading and trailing whitespace survives, and the text is far past the
    // 200-character display clip, yet it comes back whole.
    assert!(out.starts_with("  "));
    assert!(out.ends_with("  "));
    assert_eq!(
        out.len(),
        text.len() - 2 * "hunter2".len() + 2 * "<redacted>".len()
    );
    assert!(!out.contains("hunter2"));
    assert_eq!(out.matches("<redacted>").count(), 2);
    assert_eq!(count, 2);
    // The cqdx personal-access-token rule still applies whole-text.
    let (out, count) = redact_all("a pat_abc123 b", &[]);
    assert_eq!(out, "a pat_***REDACTED*** b");
    assert_eq!(count, 1);
    // No secrets: nothing changes, nothing counted.
    let (out, count) = redact_all("  keep me  ", &["", "missing"]);
    assert_eq!(out, "  keep me  ");
    assert_eq!(count, 0);
}

#[test]
fn overlapping_secrets_leave_no_tail() {
    // `cdefgh` starts inside `abcdef`; the merged span emits one marker and
    // no fragment of either secret survives.
    let (out, count) = redact_all("xxabcdefghxx", &["abcdef", "cdefgh"]);
    assert_eq!(out, "xx<redacted>xx");
    assert_eq!(count, 1);
}

#[test]
fn sanitize_error_body_output_is_unchanged_by_the_split() {
    // The display wrapper keeps its trim and clip on top of `redact_all`.
    let long = format!("  {} hunter2 {}", "y".repeat(300), "z".repeat(50));
    let (whole, _) = redact_all(&long, &["hunter2"]);
    let displayed = crate::error_redaction::sanitize_error_body(&long, &["hunter2"]);
    let expected = {
        let trimmed = whole.trim();
        let mut clipped: String = trimmed.chars().take(200).collect();
        if trimmed.chars().count() > 200 {
            clipped.push('…');
        }
        clipped
    };
    assert_eq!(displayed, expected);
}
