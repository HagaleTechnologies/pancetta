#[test]
fn hint_module_names_no_clock_tx_or_bus_api() {
    let source = include_str!("../../decode_clock_hint.rs");
    for line in source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
    {
        for forbidden in [
            "ClockSkewShared",
            ".set_warning(",
            ".set_status(",
            "MessageBus",
            ".send_message",
            "tx_policy",
            "tx_mute_causes",
            "SlotClock",
            "send_ptt_command",
        ] {
            assert!(!line.contains(forbidden), "forbidden API: {forbidden}");
        }
    }
}
