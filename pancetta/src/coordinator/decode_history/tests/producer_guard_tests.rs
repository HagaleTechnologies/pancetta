//! PAN-567 (I47): Rx history lines come only from the native decode loop's
//! `relay_native_decode`, never from a path that also carries external
//! WSJT-X decodes.

/// `source` without its `//` comment lines.
fn code_lines(source: &str) -> impl Iterator<Item = (usize, &str)> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
}

#[test]
fn rx_lines_come_only_from_the_native_decode_loop() {
    let ft8 = include_str!("../../ft8.rs");
    let rx_sites: Vec<(usize, &str)> = code_lines(ft8)
        .filter(|(_, line)| line.contains("HistoryLine::rx("))
        .collect();
    assert_eq!(
        rx_sites.len(),
        1,
        "ft8.rs builds Rx lines once: {rx_sites:?}"
    );
    let helper = ft8
        .find("fn relay_native_decode(")
        .expect("ft8.rs defines relay_native_decode");
    let rx_at = ft8.find("HistoryLine::rx(").unwrap();
    assert!(
        rx_at > helper,
        "the Rx line is built inside relay_native_decode"
    );
    assert!(
        code_lines(ft8).any(|(_, line)| line.trim_start().starts_with("relay_native_decode(")),
        "the decode loop calls relay_native_decode"
    );

    let forbidden = ["decode_history", "DecodeHistory", "HistoryLine"];
    for (name, source) in [
        ("tui_relay.rs", include_str!("../../tui_relay.rs")),
        ("pipeline.rs", include_str!("../../pipeline.rs")),
        (
            "wsjtx_udp/ingest.rs",
            include_str!("../../wsjtx_udp/ingest.rs"),
        ),
    ] {
        for (n, line) in code_lines(source) {
            for token in forbidden {
                assert!(
                    !line.contains(token),
                    "{name}:{} names `{token}`: {line}",
                    n + 1
                );
            }
        }
    }
}
