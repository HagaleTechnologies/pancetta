// PAN-618 (AC6, AC7): the output callback on a ring gated on the station
// halt generation goes silent at the first callback after a halt, and an
// aborted waveform never resumes.
use super::fill_output_buffer;
use crate::{audio_comm_pair_with_halt_gate, OutputMarkState, PlayAdmission};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[test]
fn vox_output_halt_discards_before_the_next_pop() {
    let halt = Arc::new(AtomicU64::new(0));
    let (mut p, mut c) = audio_comm_pair_with_halt_gate(64, 8, Some(halt.clone()));
    p.shared.arm_play_mark(1);
    p.push_audio_slice(&[0.5; 16]);
    let mut out = [0.0; 4];
    fill_output_buffer(&mut c, &p.shared, &mut out);
    assert_eq!(out, [0.5; 4], "before the halt the frame plays");

    // Halt with nothing else running: no flush request, no worker.
    p.shared.arm_play_mark(17);
    p.push_audio_slice(&[0.7; 4]);
    halt.fetch_add(1, Ordering::AcqRel);
    let mut out = [9.0; 4];
    fill_output_buffer(&mut c, &p.shared, &mut out);
    assert_eq!(out, [0.0; 4], "the very next callback is silent");
    assert_eq!(c.audio_samples_available(), 0, "the buffered frame is gone");
    assert_eq!(p.shared.play_mark_state(17), OutputMarkState::Discarded);
    assert_eq!(p.shared.output_callbacks(), 2, "the heartbeat still counts");

    // Untagged samples pushed after the halt stay silent too.
    p.push_audio_slice(&[0.3; 4]);
    let mut out = [9.0; 4];
    fill_output_buffer(&mut c, &p.shared, &mut out);
    assert_eq!(out, [0.0; 4]);
}

#[test]
fn vox_output_halt_rejects_the_old_generation_and_plays_a_new_one() {
    let halt = Arc::new(AtomicU64::new(3));
    let (mut p, mut c) = audio_comm_pair_with_halt_gate(64, 8, Some(halt.clone()));
    assert_eq!(p.shared.admit_play(Some(3)), PlayAdmission::Admitted);
    p.push_audio_slice(&[0.5; 8]);
    halt.fetch_add(1, Ordering::AcqRel);
    // The old waveform, re-sent after the halt, is never admitted.
    assert_eq!(p.shared.admit_play(Some(3)), PlayAdmission::Stale);
    // A play admitted after the halt flushes, arms and plays.
    assert_eq!(p.shared.admit_play(Some(4)), PlayAdmission::FlushThenArm(4));
    let token = p.shared.request_flush();
    let mut out = [9.0; 4];
    fill_output_buffer(&mut c, &p.shared, &mut out);
    assert_eq!(out, [0.0; 4]);
    assert!(p.shared.is_flush_completed(token));
    p.shared.arm_generation(4);
    p.push_audio_slice(&[0.25; 4]);
    let mut out = [9.0; 4];
    fill_output_buffer(&mut c, &p.shared, &mut out);
    assert_eq!(out, [0.25; 4], "the fresh admitted waveform plays");
    // Ungated rings and untagged plays are unchanged.
    assert_eq!(p.shared.admit_play(None), PlayAdmission::Admitted);
    let (ungated, _) = crate::audio_comm_pair(8, 8);
    assert_eq!(ungated.shared.admit_play(Some(0)), PlayAdmission::Admitted);
    assert!(!ungated.shared.output_halted());
}
