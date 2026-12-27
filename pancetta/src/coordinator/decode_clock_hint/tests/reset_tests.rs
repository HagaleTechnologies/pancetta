use super::*;

fn context(
    dial_hz: u64,
    protocol: Protocol,
    audio_input_generation: u64,
    clock_epoch: u64,
) -> WindowContext {
    WindowContext {
        dial_hz,
        protocol,
        audio_input_generation,
        clock_epoch,
    }
}
fn decode(call: &str) -> DecodedMessage {
    let mut message = pancetta_ft8::Ft8Message::default();
    message.from_callsign = Some(call.to_owned());
    DecodedMessage::new(message, -10.0, 1.0, 1500.0, 1.76)
}
fn window_decodes() -> Vec<DecodedMessage> {
    (0..8).map(|i| decode(&format!("N{i}"))).collect()
}
fn seed(hint: &mut DecodeClockHint, ctx: WindowContext, now: Instant) {
    hint.observe_window(ctx, &[], now);
    for i in 0..8 {
        hint.record_sighting(&format!("K{i}"), 1.1, now);
    }
    assert!(hint.evaluate(now).is_some());
}

#[test]
fn band_change_clears_history() {
    let now = Instant::now();
    let mut h = DecodeClockHint::default();
    seed(&mut h, context(14_074_000, Protocol::Ft8, 0, 0), now);
    h.observe_window(context(7_074_000, Protocol::Ft8, 0, 0), &[], now);
    assert!(h.evaluate(now).is_none());
}
#[test]
fn in_band_dial_move_keeps_history() {
    let now = Instant::now();
    let mut h = DecodeClockHint::default();
    seed(&mut h, context(14_074_000, Protocol::Ft8, 0, 0), now);
    h.observe_window(context(14_080_000, Protocol::Ft8, 0, 0), &[], now);
    assert!(h.evaluate(now).is_some());
}
#[test]
fn mode_change_clears_and_ft4_records_nothing() {
    let now = Instant::now();
    let mut h = DecodeClockHint::default();
    seed(&mut h, context(14_074_000, Protocol::Ft8, 0, 0), now);
    let ctx = context(14_074_000, Protocol::Ft4, 0, 0);
    h.observe_window(ctx, &window_decodes(), now);
    assert!(h.evaluate(now).is_none());
    h.observe_window(ctx, &window_decodes(), now);
    assert!(h.stations.is_empty());
}
#[test]
fn audio_device_change_clears_and_skips_the_window() {
    let now = Instant::now();
    let mut h = DecodeClockHint::default();
    seed(&mut h, context(14_074_000, Protocol::Ft8, 0, 0), now);
    h.observe_window(
        context(14_074_000, Protocol::Ft8, 1, 0),
        &window_decodes(),
        now,
    );
    assert!(h.evaluate(now).is_none());
}
#[test]
fn clock_step_clears_and_skips_the_window() {
    let now = Instant::now();
    let mut h = DecodeClockHint::default();
    seed(&mut h, context(14_074_000, Protocol::Ft8, 0, 0), now);
    h.observe_window(
        context(14_074_000, Protocol::Ft8, 0, 1),
        &window_decodes(),
        now,
    );
    assert!(h.evaluate(now).is_none());
}
#[test]
fn window_context_tracks_audio_generation_and_clock_epoch() {
    let generation = AtomicU64::new(0);
    let (sender, receiver) = watch::channel(None);
    let before = window_context(14_074_000, Protocol::Ft8, &generation, &receiver);
    generation.fetch_add(1, Ordering::AcqRel);
    assert_eq!(
        window_context(14_074_000, Protocol::Ft8, &generation, &receiver).audio_input_generation,
        1
    );
    sender.send_replace(Some(ClockEvent {
        epoch: 1,
        skew: jiff::SignedDuration::ZERO,
        observed_at: pancetta_core::time::UtcTimestamp::now(),
        slot_ns: 15_000_000_000,
        resync: true,
    }));
    assert_eq!(
        window_context(14_074_000, Protocol::Ft8, &generation, &receiver).clock_epoch,
        1
    );
    assert_eq!(before.clock_epoch, 0);
}
