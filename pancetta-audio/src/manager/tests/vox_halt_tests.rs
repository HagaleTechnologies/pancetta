// PAN-618 (AC7): on a ring gated on the station halt generation, a play
// admitted before a halt is never queued, and a play admitted after it
// queues only once the flush of the old samples is confirmed.
use super::AudioManagerConfig;
use crate::fill_output_buffer;
use crate::OutputMarkState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn queue_output_admitted_refuses_a_stale_play_and_arms_a_fresh_one() {
    let halt = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut manager = super::AudioManager::with_config(AudioManagerConfig {
        halt_generation: Some(halt.clone()),
        ..Default::default()
    })
    .expect("device-free construction");
    let mut consumer = manager
        .stream
        .as_mut()
        .unwrap()
        .take_output_consumer()
        .unwrap();
    let shared = consumer.shared.clone();
    let old = manager
        .queue_output_admitted(&[0.5; 8], 48_000, false, Some(0))
        .unwrap();
    assert!(old.mark.is_some());
    halt.fetch_add(1, Ordering::AcqRel);
    let mut out = [9.0; 4];
    fill_output_buffer(&mut consumer, &shared, &mut out);
    assert_eq!(out, [0.0; 4], "halted: silent");
    assert_eq!(
        manager.output_mark_state(old.mark.unwrap()),
        OutputMarkState::Discarded
    );

    let stale = manager
        .queue_output_admitted(&[0.5; 8], 48_000, false, Some(0))
        .unwrap();
    assert_eq!(stale.mark, None, "a pre-halt play is never queued");
    assert_eq!(manager.output_producer_occupied_len(), 0);

    // The fresh play's flush is serviced by a stand-in output callback.
    let stop = Arc::new(AtomicBool::new(false));
    let callback = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut played = Vec::new();
            while !stop.load(Ordering::Acquire) {
                let mut out = [0.0; 4];
                fill_output_buffer(&mut consumer, &shared, &mut out);
                played.extend_from_slice(&out);
                std::thread::sleep(Duration::from_micros(200));
            }
            played
        })
    };
    let fresh = manager
        .queue_output_admitted(&[0.25; 8], 48_000, false, Some(1))
        .unwrap();
    assert!(fresh.flush_completed);
    let mark = fresh.mark.expect("the fresh play is queued");
    let deadline = Instant::now() + Duration::from_secs(2);
    while manager.output_mark_state(mark) == OutputMarkState::Waiting && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    stop.store(true, Ordering::Release);
    let played = callback.join().unwrap();
    assert_eq!(manager.output_mark_state(mark), OutputMarkState::Played);
    assert_eq!(played.iter().filter(|&&s| s == 0.25).count(), 8);
    assert!(played.iter().all(|&s| s == 0.0 || s == 0.25));
}
