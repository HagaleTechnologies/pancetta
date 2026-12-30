// PAN-607.
use super::*;

fn jt9_line(
    snr: i32,
    dt: f64,
    freq: u32,
    marker: char,
    msg: &str,
    nap: u8,
    low_quality: bool,
) -> String {
    let mut field = format!("{msg:<37}");
    if nap != 0 && low_quality {
        field.replace_range(36..37, "?");
    }
    let annot = if nap != 0 {
        format!("a{nap}")
    } else {
        "  ".to_string()
    };
    format!(
        "{:06}{:4}{:5.1}{:5} {}  {} {}",
        1, snr, dt, freq, marker, field, annot
    )
}

#[test]
fn ap_decode_with_low_confidence_mark_moves_both_tokens() {
    let line = jt9_line(-21, 0.2, 500, '~', "CQ KB8CR EM79", 1, true);
    assert_eq!(
        line,
        "000001 -21  0.2  500 ~  CQ KB8CR EM79                       ? a1"
    );
    let d = parse_jt9_line(&line, Mode::Ft8).unwrap();
    assert_eq!(d.message, "CQ KB8CR EM79");
    assert_eq!(d.annotations, ["?", "a1"]);
    assert_eq!((d.snr_db, d.dt_s, d.freq_hz), (-21.0, 0.2, 500.0));
}
#[test]
fn ap_decode_without_mark_moves_only_the_ap_token() {
    let d = parse_jt9_line(
        &jt9_line(-21, 0.3, 2600, '~', "CQ HB9EVC JN47", 1, false),
        Mode::Ft8,
    )
    .unwrap();
    assert_eq!(d.message, "CQ HB9EVC JN47");
    assert_eq!(d.annotations, ["a1"]);
}
#[test]
fn clean_decode_keeps_its_message_padded_or_not() {
    for line in [
        "000001 -21  0.2 1600 ~  CQ KV4AJ EM87".to_string(),
        jt9_line(-21, 0.2, 1600, '~', "CQ KV4AJ EM87", 0, false),
    ] {
        let d = parse_jt9_line(&line, Mode::Ft8).unwrap();
        assert_eq!(d.message, "CQ KV4AJ EM87");
        assert!(d.annotations.is_empty());
    }
}
#[test]
fn committed_jt9_outputs_split_as_expected() {
    let first = parse_jt9_stdout(
        include_str!("../../../../scripts/tests/fixtures/live_recall/000000_000001.jt9.txt"),
        Mode::Ft8,
    );
    assert_eq!(
        first.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
        [
            "CQ KB8CR EM79",
            "CQ HB9EVC JN47",
            "CQ KV4AJ EM87",
            "CQ W8SWR EN72",
            "CQ CO2VE EL83"
        ]
    );
    assert_eq!(
        first.iter().filter(|d| !d.annotations.is_empty()).count(),
        4
    );
    let second = parse_jt9_stdout(
        include_str!("../../../../scripts/tests/fixtures/live_recall/181201_180245.jt9.txt"),
        Mode::Ft8,
    );
    assert_eq!(second.len(), 22);
    assert!(second.iter().all(|d| d.annotations.is_empty()));
    for (line, decode) in
        include_str!("../../../../scripts/tests/fixtures/live_recall/181201_180245.jt9.txt")
            .lines()
            .filter(|line| line.contains(" ~ "))
            .zip(&second)
    {
        let fields: Vec<_> = line.split_whitespace().collect();
        assert_eq!(decode.message, fields[5..].join(" "));
    }
}
#[test]
fn free_text_question_mark_without_ap_token_stays_in_message() {
    for line in [
        "000001  -8  0.0 1500 ~  WHO IS THAT ?".to_string(),
        jt9_line(-8, 0.0, 1500, '~', "WHO IS THAT ?", 0, false),
    ] {
        let d = parse_jt9_line(&line, Mode::Ft8).unwrap();
        assert_eq!(d.message, "WHO IS THAT ?");
        assert!(d.annotations.is_empty());
    }
}
#[test]
fn uppercase_a_digit_token_is_message_text() {
    let d = parse_jt9_line("000001 -8 0.0 1500 ~ CQ W1AW A1", Mode::Ft8).unwrap();
    assert_eq!(d.message, "CQ W1AW A1");
    assert!(d.annotations.is_empty());
}
#[test]
fn full_width_messages_split_at_the_annotation_columns() {
    for len in [35, 36, 37] {
        let msg = "X".repeat(len);
        let d = parse_jt9_line(&jt9_line(-8, 0.0, 1500, '~', &msg, 1, true), Mode::Ft8).unwrap();
        assert_eq!(d.annotations, ["?", "a1"]);
        assert_eq!(
            d.message,
            if len == 37 {
                format!("{}", "X".repeat(36))
            } else {
                msg.clone()
            }
        );
        let d = parse_jt9_line(&jt9_line(-8, 0.0, 1500, '~', &msg, 1, false), Mode::Ft8).unwrap();
        assert_eq!(d.message, msg);
        assert_eq!(d.annotations, ["a1"]);
    }
}
#[test]
fn ft4_marker_parses_only_in_ft4_mode() {
    let line = jt9_line(-8, 0.0, 1500, '+', "CQ W1AW FN31", 1, false);
    assert!(parse_jt9_line(&line, Mode::Ft4).is_some());
    assert!(parse_jt9_line(&line, Mode::Ft8).is_none());
    let line = jt9_line(-8, 0.0, 1500, '~', "CQ W1AW FN31", 0, false);
    assert!(parse_jt9_line(&line, Mode::Ft4).is_none());
}
#[test]
fn non_decode_lines_are_ignored() {
    for line in [
        "<DecodeFinished>   0   5        0",
        "",
        "000001 xx 0.0 1500 ~ CQ W1AW",
    ] {
        assert!(parse_jt9_line(line, Mode::Ft8).is_none());
    }
}
