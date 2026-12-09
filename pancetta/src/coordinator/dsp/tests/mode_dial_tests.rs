// PAN-532 (AC2): after an FT4 -> FT8 switch and its confirmed retune from
// 14.080 to 14.074 MHz, the first complete FT8 slot decodes under the new
// dial and no audio captured before the transition reaches the window.
//
// Driven through the PAN-70 capture harness: the production dial guard
// (`apply_dial_change`), the production mode guard decision
// (`mode_flush_decision`) with the same buffer flush and slot-timer
// re-anchor the DSP loop performs, the real FT8 timing, slot scheduler and
// decoder, on a `ManualClock`. Nothing sleeps and no rig is involved.

use super::*;
use pancetta_config::OperatingMode;

/// The 20m FT4 and FT8 standard dials.
const DIAL_FT4: u64 = 14_080_000;
const DIAL_FT8: u64 = 14_074_000;
/// Shift+M is accepted in the batch ending 1.0 s into the capture (104.0 s).
const SWITCH_AT_SAMPLE: usize = SR;
/// Hamlib publishes the confirmed dial in the batch ending at 104.3 s, after
/// the write and its matching readback.
const CONFIRM_AT_SAMPLE: usize = SR + 3 * BATCH;

/// `text` modulated `offset_hz` over the 1500 Hz base.
fn audio_at(text: &str, offset_hz: f64) -> Vec<f32> {
    let symbols = Ft8Encoder::new()
        .encode_message(text, None)
        .expect("fixture message encodes");
    Ft8Modulator::new_default()
        .expect("modulator")
        .modulate_symbols(&symbols, offset_hz)
        .expect("fixture message modulates")
}

#[test]
fn first_full_ft8_window_decodes_after_mode_retune() {
    assert_eq!(
        crate::coordinator::mode_dial::retune_target(
            DIAL_FT4,
            OperatingMode::Ft4,
            OperatingMode::Ft8
        ),
        Some(DIAL_FT8),
        "fixture premise: the switch retunes 14.080 to 14.074 MHz"
    );
    // 15 s from 103 s: old audio on the FT4 dial from the capture start, the
    // FT8 message on the first full slot after confirmation (105 s).
    let mut audio = vec![0.0f32; 15 * SR];
    let old = audio_at("CQ W1OLD FN42", -300.0);
    audio[..old.len()].copy_from_slice(&old);
    let new = audio_at("CQ K5ARH EM12", 500.0);
    let at = ((SLOT1_SECS - START_SECS) * SR as f64).round() as usize;
    assert!(
        at >= CONFIRM_AT_SAMPLE,
        "the slot starts after confirmation"
    );
    for (dst, src) in audio[at..at + new.len()].iter_mut().zip(&new) {
        *dst += src;
    }

    let mut cap = Capture::new(DIAL_FT4);
<<<<<<< HEAD
    let publication = crate::coordinator::mode_dial::ModeDialState::default();
    let old_poll_epoch = publication.dial_epoch();
    let old_poll_sample = DIAL_FT4;
    let stale_at = ((SLOT1_SECS + 1.0 - START_SECS) * SR as f64).round() as usize;
=======
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
    let timing = Capture::timing();
    let mut cached_mode = OperatingMode::Ft4.as_u8();
    let mut emitted = Vec::new();
    for (i, batch) in audio.chunks(BATCH).enumerate() {
        let end = (i + 1) * BATCH;
<<<<<<< HEAD
        if end == SWITCH_AT_SAMPLE {
            publication.bump_dial_epoch();
        }
        if end == CONFIRM_AT_SAMPLE {
            publication.publish_confirmed_dial(&cap.live_dial_hz, DIAL_FT8);
        }
        if end == stale_at {
            // A 500 ms poll interval lets DSP observe the stale sample
            // before any fresh CAT read can correct it.
            assert!(!publication.publish_polled_dial(
                old_poll_epoch,
                &cap.live_dial_hz,
                old_poll_sample,
            ));
        }
        if end == stale_at + 5 * BATCH {
            assert!(publication.publish_polled_dial(
                publication.dial_epoch(),
                &cap.live_dial_hz,
                DIAL_FT8,
            ));
        }
=======
        // The Hamlib component stores the dial only once the rig confirms it.
        let dial = if end >= CONFIRM_AT_SAMPLE {
            DIAL_FT8
        } else {
            DIAL_FT4
        };
        cap.live_dial_hz.store(dial, Ordering::Relaxed);
>>>>>>> 6d44d40321cbee7c6835c5f7d182da4f47a20d15
        emitted.extend(cap.step(batch, end));
        let mode = if end >= SWITCH_AT_SAMPLE {
            OperatingMode::Ft8
        } else {
            OperatingMode::Ft4
        };
        if super::super::mode_flush_decision(cached_mode, mode.as_u8()) {
            // The DSP loop's mode guard: flush and re-anchor on FT8 timing.
            cap.ft8_buffer.clear();
            cap.last_live_wf_samples = 0;
            cap.bin_history.clear();
            cap.timer = pancetta_core::slot_timer::SlotTimer::new(
                &cap.clock.read(),
                timing.decode_phase,
                timing.slot_ns,
            );
            cached_mode = mode.as_u8();
        }
        if end == CONFIRM_AT_SAMPLE {
            assert!(
                cap.ft8_buffer.is_empty(),
                "the confirmed dial flushes every sample captured before it"
            );
            assert_eq!(cap.last_known_dial_hz, DIAL_FT8);
        }
    }

    assert_eq!(emitted.len(), 1, "one window, at the first FT8 deadline");
    let first = &emitted[0];
    assert_eq!(
        first.window.slot.start,
        utc(SLOT1_SECS),
        "first full FT8 slot"
    );
    assert_eq!(first.window.dial_hz, DIAL_FT8);
    assert!(first.heard("K5ARH"), "decodes: {:?}", first.texts);
    assert!(
        !first.heard("W1OLD"),
        "pre-transition audio leaked: {:?}",
        first.texts
    );
}
