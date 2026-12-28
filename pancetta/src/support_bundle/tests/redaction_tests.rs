//! Whole-text redaction over bundle members (PAN-568): secrets raw, JSON-
//! and TOML-escaped, and the home directory path and name.

use super::*;
use std::path::Path;

#[test]
fn home_path_becomes_tilde_and_name_is_replaced_as_a_whole_word() {
    let scrubber = Scrubber::from_values(Vec::new(), None, Some(Path::new("/home/al")));
    let (out, count) = scrubber.scrub(
        "Data directory: /home/al/.pancetta\nlog from /home/alice is not the home\nAl wrote: /home/al",
    );
    assert!(out.contains("~/.pancetta"));
    // A home `/home/al` leaves `/home/alice` alone.
    assert!(out.contains("/home/alice"));
    assert!(!out.contains("/home/al/"));
    // The trailing `/home/al` (nothing follows it) becomes `~`.
    assert!(out.ends_with("wrote: ~"));
    // `Al` matches `al` as a whole word, ignoring ASCII case.
    assert!(out.contains("<home> wrote: ~"));
    assert!(count >= 3);

    // `decoded` keeps its `ed` for a home named `ed`; the standalone `Ed`
    // is still the home.
    let ed = Scrubber::from_values(Vec::new(), None, Some(Path::new("/x/ed")));
    let (out, _) = ed.scrub("decoded and Ed");
    assert!(out.contains("decoded"));
    assert!(out.contains("decoded and <home>"), "out: {out}");
}

#[test]
fn secrets_are_removed_raw_json_and_toml_escaped() {
    // A value with `"`, `\` and a control character: the raw text appears
    // in a plain log line, the JSON-escaped text in a JSON log line.
    let secret = "se\"cret\\\u{7}x";
    let scrubber = Scrubber::from_values(vec![secret.to_string()], None, None);
    let json_form = serde_json::to_string(secret).unwrap();
    let json_form = &json_form[1..json_form.len() - 1];
    let text = format!("plain {secret} json \"{json_form}\" tail");
    let (out, count) = scrubber.scrub(&text);
    assert!(!out.contains("cret"), "left over: {out}");
    assert_eq!(out.matches("<redacted>").count(), 2, "out: {out}");
    assert!(count >= 2);

    // The escaped forms are part of the value set, so an escaped occurrence
    // is removed even when the raw value is not in the text.
    let (out, _) = scrubber.scrub(&format!("json line: {json_form}"));
    assert!(!out.contains("cret"));
}

#[test]
fn secret_inside_home_path_leaves_neither() {
    // Home `/home/s3cret`, secret `s3cret`: the value pass runs first, so
    // neither the secret nor the home name survives.
    let scrubber = Scrubber::from_values(
        vec!["s3cret".to_string()],
        None,
        Some(Path::new("/home/s3cret")),
    );
    let (out, _) = scrubber.scrub("path /home/s3cret/x and the name s3cret and /home/s3cretting");
    assert!(!out.contains("s3cret"), "left over: {out}");
    assert!(out.contains("/home/<redacted>/x"));
}

#[test]
fn home_with_trailing_separator_is_still_replaced() {
    for home in ["/home/al/", "/home/al//"] {
        let scrubber = Scrubber::from_values(Vec::new(), None, Some(Path::new(home)));
        let (out, count) = scrubber.scrub("open /home/al/.pancetta as Al, cwd /home/al");
        assert_eq!(out, "open ~/.pancetta as <home>, cwd ~", "home {home}");
        assert_eq!(count, 3);
    }

    // A root home has no name to hide and must not rewrite every separator.
    let root = Scrubber::from_values(Vec::new(), None, Some(Path::new("/")));
    let text = "open /var/log/x";
    assert_eq!(root.scrub(text), (text.to_string(), 0));
}
