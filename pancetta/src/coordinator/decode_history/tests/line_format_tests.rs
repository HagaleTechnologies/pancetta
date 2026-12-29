//! PAN-567: the WSJT-X 2.7.0 `ALL.TXT` line layout (`MainWindow::write_all`),
//! pinned byte for byte, and the monthly file name.

use super::*;
use crate::coordinator::tx_log::TxFrameRecord;
use crate::message_bus::TxOrigin;
use pancetta_ft8::{DecodedMessage, Ft8Message, Protocol};

fn at(h: u32, m: u32, s: u32) -> UtcTimestamp {
    UtcTimestamp::from_ymd_hms(2027, 1, 5, h, m, s).unwrap()
}

fn at_ms(h: u32, m: u32, s: u32, ms: i64) -> UtcTimestamp {
    UtcTimestamp::from_millisecond(at(h, m, s).as_millisecond() + ms).unwrap()
}

fn decode(protocol: Protocol, text: &str, snr_db: f32, dt: f64, hz: f64) -> DecodedMessage {
    let mut d = DecodedMessage::new(
        Ft8Message::from_text(text),
        snr_db,
        1.0,
        hz,
        dt + if protocol == Protocol::Ft8 { 0.5 } else { 0.0 },
    );
    d.stamp_decode_origin(0);
    d.text = text.to_string();
    d
}

fn rx(
    utc: UtcTimestamp,
    dial_hz: u64,
    protocol: Protocol,
    text: &str,
    snr: f32,
    dt: f64,
    hz: f64,
) -> String {
    format_line(&HistoryLine::rx(
        utc,
        dial_hz,
        protocol,
        &decode(protocol, text, snr, dt, hz),
    ))
}

fn tx(utc: UtcTimestamp, protocol: Protocol, dial_hz: u64, offset: f64, text: &str) -> String {
    format_line(&HistoryLine::tx(&TxFrameRecord::new(
        utc,
        protocol,
        dial_hz,
        offset,
        text.into(),
        TxOrigin::Local,
        None,
    )))
}

#[test]
fn scenario_rx_line_matches_the_ticket_and_published_layout() {
    assert_eq!(
        rx(
            at(12, 30, 15),
            14_074_000,
            Protocol::Ft8,
            "CQ DL1ABC JO31",
            -7.0,
            0.2,
            1450.0
        ),
        "270105_123015    14.074 Rx FT8     -7  0.2 1450 CQ DL1ABC JO31"
    );
}

#[test]
fn lines_match_the_all_txt_golden() {
    let lines = [
        rx(
            at(12, 30, 15),
            14_074_000,
            Protocol::Ft8,
            "CQ DL1ABC JO31",
            -7.0,
            0.2,
            1450.0,
        ),
        rx(
            at_ms(12, 30, 7, 500),
            14_080_000,
            Protocol::Ft4,
            "K5TEST DL1ABC R-12",
            -12.0,
            -0.3,
            2210.0,
        ),
        tx(
            at_ms(12, 30, 30, 512),
            Protocol::Ft8,
            14_074_000,
            1450.0,
            "DL1ABC K5TEST EM10",
        ),
        rx(
            at(12, 30, 45),
            0,
            Protocol::Ft8,
            "CQ K1ABC FN42",
            -24.2,
            -0.04,
            300.4,
        ),
        rx(
            at(12, 31, 0),
            7_074_000,
            Protocol::Ft8,
            "CQ K1ABC FN42",
            -7.5,
            1.26,
            2999.5,
        ),
        rx(
            at(12, 31, 15),
            50_313_000,
            Protocol::Ft8,
            "W1AW K5TEST R+05",
            12.4,
            0.0,
            615.0,
        ),
        tx(
            at_ms(12, 31, 22, 600),
            Protocol::Ft4,
            14_080_000,
            2210.0,
            "K5TEST DL1ABC RR73",
        ),
        rx(
            at(12, 31, 30),
            144_174_000,
            Protocol::Ft8,
            "CQ\tK1ABC FN42 \u{7}",
            -3.0,
            0.1,
            1000.0,
        ),
    ];
    let mut joined = lines.join("\n");
    joined.push('\n');
    assert_eq!(joined, include_str!("fixtures/all_txt.golden"));
}

#[test]
fn ft4_decode_is_labelled_ft4() {
    let ft4 = rx(
        at_ms(12, 30, 7, 500),
        14_080_000,
        Protocol::Ft4,
        "K5TEST DL1ABC R-12",
        -12.0,
        -0.3,
        2210.0,
    );
    let ft8 = rx(
        at(12, 30, 15),
        14_074_000,
        Protocol::Ft8,
        "CQ DL1ABC JO31",
        -7.0,
        0.2,
        1450.0,
    );
    assert_eq!(&ft4[23..33], " Rx FT4   ");
    assert_eq!(&ft8[23..33], " Rx FT8   ");
    // Columns after the mode: SNR (33..37), DT (37..42), Hz (42..47), text.
    assert_eq!(&ft4[33..37], " -12");
    assert_eq!(&ft4[37..42], " -0.3");
    assert_eq!(&ft4[42..47], " 2210");
    assert_eq!(&ft4[48..], "K5TEST DL1ABC R-12");
    assert_eq!(&ft8[48..], "CQ DL1ABC JO31");
}

#[test]
fn tx_line_uses_zero_snr_and_dt_and_the_tx_offset() {
    // Dial 0 is the unknown-dial sentinel: the record stores `None`.
    let line = tx(
        at_ms(12, 30, 30, 512),
        Protocol::Ft8,
        0,
        1450.0,
        "DL1ABC K5TEST EM10",
    );
    assert_eq!(
        line,
        "270105_123030     0.000 Tx FT8      0  0.0 1450 DL1ABC K5TEST EM10"
    );
}

#[test]
fn file_name_is_the_utc_month_of_the_line() {
    assert_eq!(
        file_name_for(UtcTimestamp::from_ymd_hms(2027, 1, 31, 23, 59, 45).unwrap()),
        "2027-01-ALL.TXT"
    );
    assert_eq!(
        file_name_for(UtcTimestamp::from_ymd_hms(2027, 2, 1, 0, 0, 0).unwrap()),
        "2027-02-ALL.TXT"
    );
}

#[test]
fn ft8_rx_dt_is_on_wsjtx_scale_for_both_backends() {
    use crate::coordinator::wsjtx_dt::test_support::{backend_decodes, synthesized_ft8_window};
    for (_, d) in backend_decodes(&synthesized_ft8_window("CQ DL1ABC JO31", 1450.0, 0.5)) {
        if d.text != "CQ DL1ABC JO31" {
            continue;
        }
        let line = format_line(&HistoryLine::rx(
            at(12, 30, 15),
            14_074_000,
            Protocol::Ft8,
            &d,
        ));
        let dt: f64 = line[37..42].trim().parse().unwrap();
        assert!(dt.abs() <= 0.1, "{line}");
    }
}
