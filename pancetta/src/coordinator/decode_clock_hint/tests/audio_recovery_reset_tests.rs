//! PAN-578: a successful automatic audio recovery rebuilds the input stream
//! (`reopen_devices(None, None, true)`), so capture latency may change
//! exactly as on a live device switch. The rebuild must bump
//! `audio_input_generation`, or `DecodeClockHint::observe_window` keeps and
//! mixes timing evidence captured with the old stream and a stale warning can
//! survive the five-minute history window. The bump sits inside the audio
//! thread's non-Send error path, which no unit harness drives, so this guard
//! pins the source the same way `display_only_guard_tests.rs` pins the
//! module's API.

#[test]
fn auto_recovery_rebuild_bumps_the_audio_input_generation() {
    let source = include_str!("../../audio.rs");

    let recovery = source
        .find("reopen_devices(None, None, true)")
        .expect("the audio loop's automatic recovery reopen call");

    let after_recovery = &source[recovery..];
    let ok_arm = after_recovery
        .find("Ok(()) => {")
        .expect("the auto-recovery reopen must keep its Ok arm");
    let err_arm = after_recovery[ok_arm..]
        .find("Err(reopen_err) => {")
        .expect("the auto-recovery reopen must keep its Err arm");
    let ok_body = &after_recovery[ok_arm..ok_arm + err_arm];

    assert!(
        ok_body.contains("audio_input_generation.fetch_add(1,"),
        "a successful auto-recovery rebuild must advance \
         audio_input_generation so the decode clock hint drops the old \
         stream's timing evidence (PAN-578)"
    );
}
