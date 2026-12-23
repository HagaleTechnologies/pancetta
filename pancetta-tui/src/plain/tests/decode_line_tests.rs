//! PAN-571: decodes read as plain lines.

use super::session_tests::{decode, feed_period, front_end, lines};
use super::text::{decode_line, snr_words, DecodeFlags};
use super::*;

#[test]
fn snr_words_cover_negative_zero_and_positive() {
    assert_eq!(snr_words(-7), "minus 7 dB");
    assert_eq!(snr_words(0), "zero dB");
    assert_eq!(snr_words(3), "plus 3 dB");
}

#[test]
fn decode_line_orders_caller_country_snr_and_need_flags() {
    let flags = DecodeFlags {
        calling_us: true,
        country: Some("Japan".into()),
        needed: true,
        atno: true,
    };
    assert_eq!(
        decode_line(Some(8), "K5ARH JA1XYZ PM95", -3, &flags),
        "8. K5ARH JA1XYZ PM95, calling you, Japan, minus 3 dB, needed, all-time new one"
    );
}

#[test]
fn decode_without_known_country_omits_it() {
    assert_eq!(
        decode_line(Some(2), "CQ ZZ9ZZZ", 5, &DecodeFlags::default()),
        "2. CQ ZZ9ZZZ, plus 5 dB"
    );
}

fn ascii_only(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|b| *b == b'\n' || (0x20..=0x7e).contains(b))
}

#[tokio::test]
async fn cq_decode_reads_as_one_plain_line_with_country_and_snr_words() {
    let (mut fe, _rx, _) = front_end().await;
    let mut d = decode("CQ DL1ABC JO31", "DL1ABC", -7);
    d.needed = true;
    feed_period(&mut fe, vec![d]).await;
    let bytes = fe.out.clone();
    assert!(ascii_only(&bytes));
    let out = lines(fe);
    assert_eq!(out.len(), 1, "{out:?}");
    let line = &out[0];
    assert!(line.contains("CQ DL1ABC"), "{line}");
    assert!(line.contains("Germany"), "{line}");
    assert!(line.contains("minus 7"), "{line}");
    assert_eq!(
        line,
        "1. CQ DL1ABC JO31, Fed. Rep. of Germany, minus 7 dB, needed"
    );
}

#[tokio::test]
async fn all_mode_reads_a_decode_that_is_not_needed() {
    let (mut fe, _rx, _) = front_end().await;
    fe.on_input(InputEvent::Line("all".into()));
    let skip = fe.out.len();
    feed_period(&mut fe, vec![decode("CQ DL1ABC JO31", "DL1ABC", -7)]).await;
    let bytes = fe.out[skip..].to_vec();
    assert!(ascii_only(&bytes));
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        "1. CQ DL1ABC JO31, Fed. Rep. of Germany, minus 7 dB\n"
    );
}
