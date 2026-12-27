//! PAN-578 / I51: under `--replay` the recorded WAVs flow through the same
//! DSP and FT8 decode loop as live audio (`start_replay_pipeline` feeds
//! `audio_to_dsp_tx`, the channel a real capture device feeds), and replay
//! leaves the SNTP monitor off (`ClockStatus::NotMonitored`). The decode
//! thread's `observe_window` call must therefore sit inside the
//! `!replay_mode` gate captured at thread start, so a recording's timing can
//! never claim the current clock is wrong. The wiring itself lives in a
//! non-Send thread closure no unit harness drives, so this guard pins the
//! source, the same way `display_only_guard_tests.rs` pins the module's API.

#[test]
fn decode_thread_observes_the_hint_only_for_live_audio() {
    let source = include_str!("../../ft8.rs");

    let call = source
        .find(".observe_window(")
        .expect("ft8.rs must still feed the clock hint from the decode loop");

    let before_call = &source[..call];
    let guard = before_call.rfind("if !replay_mode {").expect(
        "the decode loop's observe_window must sit inside the `!replay_mode` \
         gate so --replay never populates the hint table (PAN-578 / I51)",
    );

    // The call must be INSIDE the guard's block: no closing brace may sit
    // between the gate and the call.
    let between = &source[guard..call];
    assert!(
        !between.contains('}'),
        "observe_window must sit inside the `!replay_mode` block, not after it"
    );

    // The gate reads a flag captured once at thread start from
    // `replay_mode()`, not re-derived per window.
    let capture = before_call
        .rfind("let replay_mode = self.replay_mode();")
        .expect("the decode thread must capture `replay_mode()` at thread start");
    assert!(
        capture < guard,
        "the replay_mode capture must precede the gate"
    );
}
