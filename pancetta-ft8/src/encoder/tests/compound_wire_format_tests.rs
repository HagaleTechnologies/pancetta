use super::*;

#[test]
fn test_encode_message_report_to_compound_call_uses_hash22() {
    let mut encoder = Ft8Encoder::new();
    let result = encoder.encode_message("YS/WE9G K5ARH -12", None);
    assert!(result.is_ok());
    assert_eq!(
        encoder.try_encode_standard("YS/WE9G K5ARH -12").unwrap()[9] & 0x18,
        0x08
    );
}

#[test]
fn compound_reference_payloads_match_selected_wire_format() {
    let encoder = Ft8Encoder::new();
    for row in include_str!("../../../tests/fixtures/compound_callsign_wire.tsv")
        .lines()
        .skip(1)
    {
        let mut fields = row.split('\t');
        let text = fields.next().unwrap();
        let _type = fields.next().unwrap();
        let hex = fields.next().unwrap();
        let payload = encoder.select_payload(text).unwrap();
        let actual: String = payload.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(actual, hex, "{text}");
        let mut api = Ft8Encoder::new();
        assert_eq!(
            api.encode_message_protocol(text, None).unwrap(),
            api.encode_message(text, None).unwrap().to_vec(),
            "protocol entry point diverged for {text}"
        );
    }
}

#[test]
fn malformed_bracketed_call_never_falls_back_to_type4() {
    let mut encoder = Ft8Encoder::new();
    assert!(encoder.encode_message("VP2V/WE9G <W5AU 73", None).is_err());
    assert!(encoder.encode_message("VP2V/WE9G W5AU> 73", None).is_err());
}
