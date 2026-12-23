//! PAN-571: typed command parsing.

use super::command::{band_candidates, parse, PlainCommand};

#[test]
fn parses_every_documented_command() {
    assert_eq!(parse("help"), PlainCommand::Help);
    assert_eq!(parse("?"), PlainCommand::Help);
    assert_eq!(parse("list"), PlainCommand::List);
    assert_eq!(parse("needed"), PlainCommand::Needed);
    assert_eq!(parse("call 3"), PlainCommand::Call(3));
    assert_eq!(parse("cq"), PlainCommand::Cq);
    assert_eq!(parse("stop"), PlainCommand::Stop);
    assert_eq!(parse("estop"), PlainCommand::EmergencyStop);
    assert_eq!(parse("band 20m"), PlainCommand::Band("20m".into()));
    assert_eq!(parse("band"), PlainCommand::BandUsage);
    assert_eq!(parse("status"), PlainCommand::Status);
    assert_eq!(parse("quiet"), PlainCommand::Quiet);
    assert_eq!(parse("all"), PlainCommand::All);
    assert_eq!(parse("quit"), PlainCommand::Quit);
    assert_eq!(parse(""), PlainCommand::Empty);
    assert_eq!(parse("fly"), PlainCommand::Unknown("fly".into()));
}

#[test]
#[allow(non_snake_case)] // the plan names the test after the inputs `20m`, `20M` and `20`
fn band_argument_accepts_20m_20M_and_20() {
    for arg in ["20m", "20M", "20"] {
        let candidates = band_candidates(arg);
        assert!(
            candidates.iter().any(|c| c.eq_ignore_ascii_case("20M")),
            "{arg}: {candidates:?}"
        );
    }
}

#[test]
fn call_without_a_number_is_a_usage_error() {
    assert_eq!(parse("call"), PlainCommand::CallUsage);
    assert_eq!(parse("call three"), PlainCommand::CallUsage);
    assert_eq!(parse("call 3 4"), PlainCommand::CallUsage);
}

#[test]
fn commands_ignore_case_and_surrounding_space() {
    assert_eq!(parse("  CALL 3  "), PlainCommand::Call(3));
    assert_eq!(parse("Stop"), PlainCommand::Stop);
    assert_eq!(parse("\tSTATUS "), PlainCommand::Status);
}
