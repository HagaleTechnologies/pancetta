use super::*;

fn payload(hex: &str) -> BitVec {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    (0..77)
        .map(|i| bytes[i / 8] & (0x80 >> (i % 8)) != 0)
        .collect()
}

#[test]
fn type1_hash22_resolves_in_either_slot() {
    let mut parser = MessageParser::new();
    parser.add_callsign("VP2V/WE9G");
    let opening = parser
        .parse_payload(&payload("02050db0608f13883688"))
        .unwrap();
    assert_eq!(opening.to_string(), "<VP2V/WE9G> W5AU EM10");
    let report = parser
        .parse_payload(&payload("0c11e27010286d9faa48"))
        .unwrap();
    assert_eq!(report.to_string(), "W5AU <VP2V/WE9G> -10");
    assert_eq!(report.signal_report, Some(-10));
    let ack = parser
        .parse_payload(&payload("02050db0608f13bfaa48"))
        .unwrap();
    assert_eq!(ack.to_string(), "<VP2V/WE9G> W5AU R-10");
}

#[test]
fn missing_or_collided_hash22_stays_unresolved() {
    let vector = payload("02050db0608f13883688");
    let empty = MessageParser::new().parse_payload(&vector).unwrap();
    assert!(empty.to_string().starts_with("<..."));

    // A real collision removes the bucket rather than choosing an identity.
    let mut seen = std::collections::HashMap::new();
    let (first, second) = (0..200_000u32)
        .find_map(|i| {
            let call = format!("K{:05X}A", i.wrapping_mul(0x9E37) & 0xFFFFF);
            let hash = hash22(&call);
            seen.insert(hash, call.clone())
                .filter(|prior| prior != &call)
                .map(|prior| (prior, call))
        })
        .expect("22-bit birthday collision");
    let mut parser = MessageParser::new();
    parser.add_callsign(&first);
    parser.add_callsign(&second);
    assert_eq!(parser.hash_table.lookup_22bit_hash(hash22(&first)), None);
    let mut collided = vector;
    let slot = 2_063_592 + hash22(&first);
    for bit in 0..28 {
        collided.set(bit, slot & (1 << (27 - bit)) != 0);
    }
    let unresolved = parser.parse_payload(&collided).unwrap();
    assert!(unresolved.to_string().starts_with("<..."));
}

#[test]
fn wrapped_hash_report_preserves_signed_value() {
    let mut parser = MessageParser::new();
    parser.add_callsign("VP2V/WE9G");
    for (hex, report) in [
        ("02050db0608f139fb948", 50),
        ("02050db0608f13bfb988", -50),
        ("02050db0608f13bfbe48", -31),
    ] {
        let message = parser.parse_payload(&payload(hex)).unwrap();
        assert_eq!(message.signal_report, Some(report));
        assert!(parser.is_plausible(&message));
    }
}

fn set_field(bits: &mut BitVec, start: usize, width: usize, value: u32) {
    for i in 0..width {
        bits.set(start + i, value & (1 << (width - 1 - i)) != 0);
    }
}

#[test]
fn resolved_compound_hash_with_portable_partner_is_plausible() {
    let mut parser = MessageParser::new();
    parser.add_callsign("VP2V/WE9G");
    let mut vector = payload("02050db0608f13883688");
    vector.set(57, true); // ipb: W5AU -> W5AU/P
    let message = parser.parse_payload(&vector).unwrap();
    assert_eq!(message.to_string(), "<VP2V/WE9G> W5AU/P EM10");
    assert!(parser.is_plausible(&message));
}

#[test]
fn two_packed_portable_calls_stay_implausible() {
    let parser = MessageParser::new();
    let mut vector = payload("02050db0608f13883688");
    let (k1abc, _) = crate::encoder::pack28("K1ABC").unwrap();
    set_field(&mut vector, 0, 28, k1abc);
    vector.set(28, true); // ipa
    vector.set(57, true); // ipb
    let message = parser.parse_payload(&vector).unwrap();
    assert_eq!(message.to_string(), "K1ABC/P W5AU/P EM10");
    assert!(!parser.is_plausible(&message));
}
