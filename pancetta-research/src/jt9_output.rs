//! Shared jt9 stdout parser for baseline caches and decoder examples.
use crate::{BaselineDecode, Mode};

/// Task W0.4 (2026-07-07): the submode marker column (5th field) jt9
/// emits differs per mode — confirmed empirically against the installed
/// WSJT-X binary: FT8 decodes are marked `~`, FT4 decodes `+` (e.g.
/// `000000 -14 -0.1 1552 +  CQ K1AAA FN42`). Not documented in `jt9
/// --help`; verified by running `jt9 -8`/`jt9 -5` over real generated
/// WAVs of each mode during this task.
pub fn jt9_submode_marker(mode: Mode) -> &'static str {
    match mode {
        Mode::Ft8 => "~",
        Mode::Ft4 => "+",
    }
}

/// Split annotations written by jt9 format 1001. Its `nap` branch writes
/// `aN` and may put `?` in the last message column. A free-text `?` stays
/// in the message when no AP token follows it.
pub fn split_jt9_annotations(text: &str) -> (String, Vec<String>) {
    let mut parts: Vec<&str> = text.split_whitespace().collect();
    let mut annotations = Vec::new();
    if parts.len() >= 2
        && parts.last().is_some_and(|s| {
            let b = s.as_bytes();
            b.len() == 2 && b[0] == b'a' && b[1].is_ascii_digit()
        })
    {
        let ap = parts.pop().unwrap();
        if parts.last() == Some(&"?") {
            parts.pop();
            annotations.push("?".to_string());
        } else if let Some(last) = parts.last_mut() {
            if last.len() > 1 && last.ends_with('?') {
                *last = &last[..last.len() - 1];
                annotations.push("?".to_string());
            }
        }
        annotations.push(ap.to_string());
    }
    (parts.join(" "), annotations)
}

/// Parse one jt9 decode line, ignoring status and malformed lines.
pub fn parse_jt9_line(line: &str, mode: Mode) -> Option<BaselineDecode> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 6 || parts[4] != jt9_submode_marker(mode) {
        return None;
    }
    let snr_db = parts[1].parse().ok()?;
    let dt_s = parts[2].parse().ok()?;
    let freq_hz = parts[3].parse().ok()?;
    let (message, annotations) = split_jt9_annotations(&parts[5..].join(" "));
    if message.is_empty() {
        return None;
    }
    Some(BaselineDecode {
        message,
        annotations,
        freq_hz,
        dt_s,
        snr_db,
    })
}

pub fn parse_jt9_stdout(stdout: &str, mode: Mode) -> Vec<BaselineDecode> {
    stdout
        .lines()
        .filter_map(|line| parse_jt9_line(line, mode))
        .collect()
}

#[cfg(test)]
#[path = "jt9_output/tests/annotation_split_tests.rs"]
mod annotation_split_tests;
