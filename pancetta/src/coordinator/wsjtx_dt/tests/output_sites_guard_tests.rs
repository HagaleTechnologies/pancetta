#[test]
fn conversion_never_writes_a_decode() {
    let source = include_str!("../../wsjtx_dt.rs")
        .split("#[cfg(test)]")
        .next()
        .unwrap();
    assert!(!source.contains("&mut DecodedMessage"));
    assert!(!source.contains("time_offset ="));
    assert!(!source.contains("time_offset -= "));
}
#[test]
fn outputs_convert_through_wsjtx_dt() {
    for source in [
        include_str!("../../tui_relay.rs"),
        include_str!("../../wsjtx_udp/mod.rs"),
        include_str!("../../decode_history.rs"),
    ] {
        let source: String = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(source.contains("wsjtx_scale_dt_s("));
        for old in [
            "delta_time: decoded_msg.time_offset",
            "delta_time: d.time_offset",
            "dt_s: decode.time_offset",
        ] {
            assert!(!source.contains(old));
        }
    }
}
