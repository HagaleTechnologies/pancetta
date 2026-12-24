// PAN-569: parsing PSKReporter reception-report replies.
use super::*;

const SCENARIO: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/pskreporter_heard_by_scenario.xml"
));
const EDGE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/pskreporter_heard_by_edge_cases.xml"
));

fn at(secs: i64) -> UtcTimestamp {
    UtcTimestamp::from_second(secs).unwrap()
}

fn report(
    call: &str,
    locator: Option<&str>,
    frequency_hz: u64,
    snr_db: Option<i32>,
    secs: i64,
) -> HeardByReport {
    HeardByReport {
        receiver_callsign: call.to_string(),
        receiver_locator: locator.map(str::to_string),
        frequency_hz,
        snr_db,
        heard_at: at(secs),
    }
}

fn wrap(records: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<receptionReports>\n{records}\n</receptionReports>\n")
}

fn record(call: &str, secs: i64) -> String {
    format!(
        "<receptionReport receiverCallsign=\"{call}\" receiverLocator=\"FN31\" \
         senderCallsign=\"K5TEST\" frequency=\"14075000\" flowStartSeconds=\"{secs}\" sNR=\"-3\"/>"
    )
}

#[test]
fn scenario_reply_has_g4aaa_and_ja1bbb() {
    let reply = parse_reply(SCENARIO, "K5TEST").unwrap();
    assert_eq!(reply.total, 2);
    assert_eq!(
        reply.reports,
        vec![
            report(
                "G4AAA",
                Some("IO91wm"),
                14_075_123,
                Some(-10),
                1_797_968_880
            ),
            report(
                "JA1BBB",
                Some("PM95vq"),
                14_075_130,
                Some(-18),
                1_797_968_820
            ),
        ]
    );
    // 19:48:00 and 19:47:00 UTC.
    assert_eq!(
        (
            reply.reports[0].heard_at.hour(),
            reply.reports[0].heard_at.minute()
        ),
        (19, 48)
    );
    assert_eq!(
        (
            reply.reports[1].heard_at.hour(),
            reply.reports[1].heard_at.minute()
        ),
        (19, 47)
    );
}

#[test]
fn edge_reply_keeps_valid_reports_and_drops_hostile_ones() {
    let reply = parse_reply(EDGE, "K5TEST").unwrap();
    assert_eq!(reply.total, 6);
    assert_eq!(
        reply.reports,
        vec![
            report(
                "K1DDD-1",
                Some("FN42ab"),
                14_075_140,
                Some(-5),
                1_797_968_925
            ),
            // The newer G4AAA wins over the older duplicate at -20 dB.
            report(
                "G4AAA",
                Some("IO91wm"),
                14_075_123,
                Some(-10),
                1_797_968_880
            ),
            // The locator is kept as sent; the coordinator finds it invalid.
            report("W5FFF", Some("ZZ99"), 14_075_110, Some(-21), 1_797_968_850),
            report(
                "JA1BBB",
                Some("PM95vq"),
                14_075_130,
                Some(-18),
                1_797_968_820
            ),
            report("DL4EEE", Some("JO31"), 7_075_000, Some(-12), 1_797_968_700),
            // No sNR attribute: unknown SNR.
            report("VE3CCC", Some("FN03hp"), 14_075_100, None, 1_797_968_580),
        ]
    );
    for r in &reply.reports {
        assert!(!r.receiver_callsign.chars().any(char::is_control), "{r:?}");
    }
    assert!(EDGE.contains('\u{1b}'), "the fixture must hold a raw ESC");
    assert!(EDGE.contains("receiverRegion=\"&lt;script&gt;"));
}

#[test]
fn character_reference_escapes_are_rejected() {
    let xml = wrap(
        &[
            record("EVIL&#27;[31m", 1_797_968_000),
            record("HEX&#x1B;X", 1_797_968_001),
            record("RAW\u{1b}[0mX", 1_797_968_002),
            record("TAB&#9;X", 1_797_968_003),
            record("AMP&amp;X", 1_797_968_004),
            record("OK1AA", 1_797_968_005),
        ]
        .join("\n"),
    );
    let reply = parse_reply(&xml, "K5TEST").unwrap();
    assert_eq!(reply.total, 1);
    assert_eq!(reply.reports.len(), 1);
    assert_eq!(reply.reports[0].receiver_callsign, "OK1AA");
}

#[test]
fn a_receiver_on_two_bands_keeps_one_report_per_band() {
    // A band hop inside the window: JA1BBB heard us on 20m, then on 40m.
    // The newer 40m report must not hide the 20m one; a second 20m report
    // still collapses to the newest.
    let xml = wrap(
        &[
            record("JA1BBB", 1_797_968_100),
            record("JA1BBB", 1_797_968_000),
            record("JA1BBB", 1_797_968_400).replace("14075000", "7075000"),
        ]
        .join("\n"),
    );
    let reply = parse_reply(&xml, "K5TEST").unwrap();
    assert_eq!(reply.total, 2);
    assert_eq!(
        reply
            .reports
            .iter()
            .map(|r| (r.frequency_hz, r.heard_at))
            .collect::<Vec<_>>(),
        vec![
            (7_075_000, at(1_797_968_400)),
            (14_075_000, at(1_797_968_100)),
        ]
    );
}

#[test]
fn reports_are_capped_at_500_and_total_is_kept() {
    let records: Vec<String> = (0..600)
        .map(|i| record(&format!("R{i:04}"), 1_797_960_000 + i))
        .collect();
    let reply = parse_reply(&wrap(&records.join("\n")), "K5TEST").unwrap();
    assert_eq!(reply.total, 600);
    assert_eq!(reply.reports.len(), MAX_REPORTS);
    assert_eq!(reply.reports[0].receiver_callsign, "R0599");
    assert_eq!(reply.reports[MAX_REPORTS - 1].receiver_callsign, "R0100");
}

#[test]
fn a_page_that_is_not_reception_reports_is_an_error() {
    for page in [
        "<!DOCTYPE html>\n<html><head><title>Service Unavailable</title></head>\
         <body><p>Try later</p></body></html>",
        "Service temporarily unavailable",
        "",
        "<receptionReport receiverCallsign=\"G4AAA\" senderCallsign=\"K5TEST\" \
         frequency=\"14075123\" flowStartSeconds=\"1797968880\"/>",
    ] {
        assert!(parse_reply(page, "K5TEST").is_err(), "accepted {page:?}");
    }
}

#[test]
fn an_empty_reply_is_zero_reports() {
    let reply = parse_reply("<receptionReports></receptionReports>", "K5TEST").unwrap();
    assert_eq!(
        reply,
        HeardByReply {
            reports: vec![],
            total: 0
        }
    );
    let measured = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<receptionReports>\n\
                    <lastSequenceNumber value=\"1\"/>\n<maxFlowStartSeconds value=\"0\"/>\n\
                    </receptionReports>\n";
    let reply = parse_reply(measured, "K5TEST").unwrap();
    assert_eq!(reply.total, 0);
    assert!(reply.reports.is_empty());
}

#[test]
fn sender_match_ignores_case_and_other_senders_are_dropped() {
    let xml = wrap(&format!(
        "{}\n<receptionReport receiverCallsign=\"OK1GGG\" senderCallsign=\"K5OTHER\" \
         frequency=\"14075000\" flowStartSeconds=\"1797968000\"/>",
        record("G4AAA", 1_797_968_100).replace("K5TEST", "k5test")
    ));
    let reply = parse_reply(&xml, "K5TEST").unwrap();
    assert_eq!(reply.total, 1);
    assert_eq!(reply.reports[0].receiver_callsign, "G4AAA");
}

#[test]
fn callsign_rule_table() {
    let cases: &[(&str, Option<&str>)] = &[
        ("G4AAA", Some("G4AAA")),
        (" g4aaa ", Some("G4AAA")),
        ("K1DDD-1", Some("K1DDD-1")),
        ("VP2E/W1AW", Some("VP2E/W1AW")),
        ("ABCDEFGHIJKLMNOPQRST", Some("ABCDEFGHIJKLMNOPQRST")),
        ("ABCDEFGHIJKLMNOPQRSTU", None),
        ("", None),
        ("   ", None),
        ("EVIL\u{1b}[31m", None),
        ("RAW\u{1b}X", None),
        ("W1 AW", None),
        ("<b>W1AW", None),
        ("W1AW\u{7f}", None),
        ("ŁÓDŹ1", None),
        ("W1AW\u{202e}", None),
    ];
    for (raw, want) in cases {
        assert_eq!(
            sanitize_receiver_callsign(raw).as_deref(),
            *want,
            "input {raw:?}"
        );
    }
}
