//! Lock-free ringbuffer communication for real-time audio threads
//!
//! Provides zero-allocation, lock-free communication between the main thread
//! and the real-time audio callback thread.
//!
//! The ring buffer carries raw `f32` samples rather than heap-allocated
//! `AudioSample` structs, so the audio callback never touches the allocator.

use atomic::{Atomic, Ordering};
use ringbuf::{
    traits::{Consumer, Observer, Producer, Split},
    HeapRb,
};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

/// Size constraints for real-time audio processing
pub const DEFAULT_AUDIO_BUFFER_SIZE: usize = 8192; // ~170ms at 48kHz mono – enough to absorb jitter
pub const DEFAULT_LATENCY_BUFFER_SIZE: usize = 256; // Enough for several seconds of latency measurements
pub const MAX_AUDIO_BUFFER_SIZE: usize = 65536; // Hard limit to prevent excessive memory usage

/// Buffer size for TX audio output. A full FT8 transmission is 12.64s of
/// 48kHz mono = 606,720 samples. The output ring buffer must hold a complete
/// transmission so `queue_output` can push the entire waveform in one call
/// without dropping samples (the cpal callback drains in real time). Sized
/// with ~3 seconds of cushion above the 12.64s TX duration.
pub const OUTPUT_AUDIO_BUFFER_SIZE: usize = 786_432; // ~16s at 48kHz mono

/// Whether the first sample at a queued output mark has been removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMarkState {
    /// The callback has not reached the sample yet.
    Waiting,
    /// A pop consumed the sample for playback.
    Played,
    /// A flush discarded the sample before playback.
    Discarded,
}

/// Shared atomic state accessible from both producer and consumer sides.
#[derive(Clone)]
pub struct AudioCommShared {
    /// Atomic flag for clean shutdown
    pub should_stop: Arc<Atomic<bool>>,
    /// Atomic flag set when the audio stream reports an error (e.g. device disconnect)
    pub stream_error: Arc<Atomic<bool>>,
    /// Atomic counter for dropped samples (individual f32 values)
    pub dropped_samples: Arc<Atomic<u64>>,
    /// Atomic counter for processed samples (individual f32 values)
    pub processed_samples: Arc<Atomic<u64>>,
    /// Monotonic flush-request token. The producer side bumps this via
    /// `request_flush`; the consumer side (audio callback) observes
    /// `flush_requested != flush_completed`, clears the ring buffer, then
    /// bumps `flush_completed` to match. Never touches the ring buffer
    /// directly from the producer thread — SPSC safety (see
    /// docs/superpowers/specs/2026-07-22-mid-tx-abort-restart-design.md).
    flush_requested: Arc<Atomic<u64>>,
    /// See `flush_requested`.
    flush_completed: Arc<Atomic<u64>>,
    /// PAN-115: number of times the cpal OUTPUT callback has run. Written only
    /// by that callback, read by the coordinator's output watchdog to decide
    /// whether the output device is still pulling samples. A liveness counter,
    /// not a sample count.
    output_callbacks: Arc<Atomic<u64>>,
    /// One-based first sample of the tracked buffer; written by the producer.
    play_mark: Arc<Atomic<u64>>,
    /// Last mark crossed by a pop; written only by the consumer.
    play_mark_started: Arc<Atomic<u64>>,
    /// Cumulative samples popped or cleared; written only by the consumer.
    retired_samples: Arc<Atomic<u64>>,
    /// PAN-618: the station-wide TX halt generation, shared with the
    /// coordinator's emergency halt. `None` (the default) leaves the ring
    /// ungated, exactly as before PAN-618.
    halt_generation: Option<Arc<AtomicU64>>,
    /// PAN-618: the halt generation the samples in the ring were admitted
    /// under. Written by the producer only after the previous samples are
    /// confirmed flushed. While it is below `halt_generation` the callback
    /// discards the ring and outputs silence.
    armed_generation: Arc<AtomicU64>,
}

/// PAN-618: how the producer treats one play tagged with the halt generation
/// sampled at TX admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayAdmission {
    /// Queue it as usual: the ring is ungated, the play is untagged, or it
    /// belongs to the generation already armed.
    Admitted,
    /// A halt happened after the play was admitted: never queue it.
    Stale,
    /// A newer generation than the ring's: flush the ring, confirm the
    /// flush, then arm this generation before queueing.
    FlushThenArm(u64),
}

impl AudioCommShared {
    fn new(halt_generation: Option<Arc<AtomicU64>>) -> Self {
        // A fresh ring holds nothing stale: arm the current generation.
        let armed = halt_generation
            .as_ref()
            .map_or(0, |h| h.load(std::sync::atomic::Ordering::Acquire));
        Self {
            halt_generation,
            armed_generation: Arc::new(AtomicU64::new(armed)),
            should_stop: Arc::new(Atomic::new(false)),
            stream_error: Arc::new(Atomic::new(false)),
            dropped_samples: Arc::new(Atomic::new(0)),
            processed_samples: Arc::new(Atomic::new(0)),
            flush_requested: Arc::new(Atomic::new(0)),
            flush_completed: Arc::new(Atomic::new(0)),
            output_callbacks: Arc::new(Atomic::new(0)),
            play_mark: Arc::new(Atomic::new(0)),
            play_mark_started: Arc::new(Atomic::new(0)),
            retired_samples: Arc::new(Atomic::new(0)),
        }
    }

    /// Arm before pushing the buffer. Only one mark is tracked at a time.
    pub fn arm_play_mark(&self, mark: u64) {
        self.play_mark.store(mark, Ordering::Release);
    }

    /// Load the retirement publication before its associated start flag.
    pub fn play_mark_state(&self, mark: u64) -> OutputMarkState {
        if self.retired_samples.load(Ordering::Acquire) < mark {
            OutputMarkState::Waiting
        } else if self.play_mark_started.load(Ordering::Acquire) == mark {
            OutputMarkState::Played
        } else {
            OutputMarkState::Discarded
        }
    }

    /// PAN-618: whether the station halt generation moved past the samples
    /// queued in this ring. Always `false` for an ungated ring.
    pub fn output_halted(&self) -> bool {
        self.halt_generation.as_ref().is_some_and(|halt| {
            self.armed_generation
                .load(std::sync::atomic::Ordering::Acquire)
                < halt.load(std::sync::atomic::Ordering::Acquire)
        })
    }

    /// PAN-618: classify a play tagged with `generation`, the halt
    /// generation the TX worker sampled at admission.
    pub fn admit_play(&self, generation: Option<u64>) -> PlayAdmission {
        let (Some(halt), Some(generation)) = (self.halt_generation.as_ref(), generation) else {
            return PlayAdmission::Admitted;
        };
        if generation < halt.load(std::sync::atomic::Ordering::Acquire) {
            PlayAdmission::Stale
        } else if generation
            > self
                .armed_generation
                .load(std::sync::atomic::Ordering::Acquire)
        {
            PlayAdmission::FlushThenArm(generation)
        } else {
            PlayAdmission::Admitted
        }
    }

    /// PAN-618: arm `generation` for the samples queued next. Call only
    /// after a flush of the previous samples was confirmed. Never moves the
    /// armed generation backwards.
    pub fn arm_generation(&self, generation: u64) {
        self.armed_generation
            .fetch_max(generation, std::sync::atomic::Ordering::AcqRel);
    }

    /// Signal the audio thread to stop processing
    pub fn stop(&self) {
        self.should_stop.store(true, Ordering::Release);
    }

    /// Check if the audio thread should stop processing
    pub fn should_stop(&self) -> bool {
        self.should_stop.load(Ordering::Acquire)
    }

    /// Set the stream error flag (called from the audio error callback)
    pub fn set_stream_error(&self) {
        self.stream_error.store(true, Ordering::Release);
    }

    /// Check whether the audio stream has reported an error (e.g. device disconnect)
    pub fn has_stream_error(&self) -> bool {
        self.stream_error.load(Ordering::Acquire)
    }

    /// Clear the stream-error flag (docs/audio-robustness-plan.md item 2).
    ///
    /// Only `set` existed before — once `stream_error` latched `true`,
    /// `process_audio` returned `Err` on EVERY subsequent poll forever, with
    /// no way to reset the flag on the EXISTING `AudioCommShared` short of
    /// building a whole new stream manager. Called by the coordinator's
    /// recovery path after a successful device reopen.
    pub fn clear_stream_error(&self) {
        self.stream_error.store(false, Ordering::Release);
    }

    /// Request that the consumer side discard all currently-buffered audio
    /// samples before it next drains. Returns a token; pass it to
    /// `is_flush_completed` to know when the flush has actually happened.
    pub fn request_flush(&self) -> u64 {
        self.flush_requested.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Whether the flush identified by `token` (the return value of a prior
    /// `request_flush` call) has been carried out by the consumer side.
    pub fn is_flush_completed(&self, token: u64) -> bool {
        self.flush_completed.load(Ordering::Acquire) >= token
    }

    /// PAN-115: record one run of the cpal output callback. RT-safe: a single
    /// relaxed increment, no allocation, lock or clock read.
    pub fn record_output_callback(&self) {
        self.output_callbacks.fetch_add(1, Ordering::Relaxed);
    }

    /// PAN-115: how many times the output callback has run since this shared
    /// state was created (see [`record_output_callback`](Self::record_output_callback)).
    pub fn output_callbacks(&self) -> u64 {
        self.output_callbacks.load(Ordering::Relaxed)
    }

    /// Get the number of dropped samples
    pub fn dropped_samples(&self) -> u64 {
        self.dropped_samples.load(Ordering::Relaxed)
    }

    /// Get the number of processed samples
    pub fn processed_samples(&self) -> u64 {
        self.processed_samples.load(Ordering::Relaxed)
    }

    /// Get statistics about dropped vs processed samples
    pub fn get_drop_rate(&self) -> f64 {
        let dropped = self.dropped_samples.load(Ordering::Relaxed) as f64;
        let processed = self.processed_samples.load(Ordering::Relaxed) as f64;
        let total = dropped + processed;

        if total > 0.0 {
            (dropped / total) * 100.0
        } else {
            0.0
        }
    }

    /// Reset counters (for testing)
    pub fn reset_counters(&self) {
        self.dropped_samples.store(0, Ordering::Relaxed);
        self.processed_samples.store(0, Ordering::Relaxed);
    }
}

/// Producer half of the audio communication channel.
///
/// Owned by the real-time audio callback thread. All operations are lock-free.
pub struct AudioProducer {
    pushed: u64,
    /// Lock-free producer for raw f32 audio samples
    audio_producer: <HeapRb<f32> as Split>::Prod,
    /// Lock-free producer for latency measurements
    latency_producer: <HeapRb<u64> as Split>::Prod,
    /// Shared atomic state
    pub shared: AudioCommShared,
}

impl AudioProducer {
    /// Push a slice of raw f32 samples into the ring buffer (lock-free, no allocation).
    ///
    /// Returns the number of samples actually written. Samples that don't fit
    /// are counted as dropped.
    pub fn push_audio_slice(&mut self, data: &[f32]) -> usize {
        let written = self.audio_producer.push_slice(data);
        self.pushed += written as u64;
        let dropped = data.len() - written;
        if dropped > 0 {
            self.shared
                .dropped_samples
                .fetch_add(dropped as u64, Ordering::Relaxed);
        }
        self.shared
            .processed_samples
            .fetch_add(written as u64, Ordering::Relaxed);
        written
    }

    /// Cumulative samples actually written, including samples later flushed.
    pub fn pushed_total(&self) -> u64 {
        self.pushed
    }

    /// Space available for the producer's next write.
    pub fn vacant_len(&self) -> usize {
        self.audio_producer.vacant_len()
    }

    /// Try to push a latency measurement (lock-free, non-blocking)
    pub fn push_latency(&mut self, latency_ns: u64) -> Result<(), u64> {
        self.latency_producer.try_push(latency_ns)
    }

    /// Get the number of audio samples currently occupying the ring buffer
    /// (i.e. pushed but not yet drained by the output callback). Mirrors
    /// `AudioConsumer::audio_samples_available`.
    pub fn occupied_len(&self) -> usize {
        self.audio_producer.occupied_len()
    }
}

/// Consumer half of the audio communication channel.
///
/// Owned by the processing thread. All operations are lock-free.
pub struct AudioConsumer {
    retired: u64,
    /// Lock-free consumer for raw f32 audio samples
    audio_consumer: <HeapRb<f32> as Split>::Cons,
    /// Lock-free consumer for latency measurements
    latency_consumer: <HeapRb<u64> as Split>::Cons,
    /// Shared atomic state
    pub shared: AudioCommShared,
}

impl AudioConsumer {
    /// Pop up to `buf.len()` raw f32 samples from the ring buffer.
    ///
    /// Returns the number of samples actually read.
    pub fn pop_audio_slice(&mut self, buf: &mut [f32]) -> usize {
        let read = self.audio_consumer.pop_slice(buf);
        self.retire(read, true);
        read
    }

    fn retire(&mut self, removed: usize, played: bool) {
        if removed == 0 {
            return;
        }
        let before = self.retired;
        self.retired += removed as u64;
        // A removed sample was published after its producer armed the mark.
        let mark = self.shared.play_mark.load(Ordering::Acquire);
        if played && mark > before && mark <= self.retired {
            self.shared.play_mark_started.store(mark, Ordering::Release);
        }
        self.shared
            .retired_samples
            .store(self.retired, Ordering::Release);
    }

    /// If a flush was requested since the last check, discard all currently
    /// buffered samples and acknowledge completion. Called once per output
    /// callback invocation, before draining audio for playback, so a mid-TX
    /// re-key (docs/superpowers/specs/2026-07-22-mid-tx-abort-restart-design.md)
    /// never plays stale samples left over from an aborted transmission.
    pub fn drain_pending_flush(&mut self) {
        let requested = self.shared.flush_requested.load(Ordering::Acquire);
        let completed = self.shared.flush_completed.load(Ordering::Acquire);
        if requested != completed {
            let cleared = self.audio_consumer.clear();
            self.retire(cleared, false);
            self.shared
                .flush_completed
                .store(requested, Ordering::Release);
        }
    }

    /// PAN-618: if a station halt moved past the queued samples' generation,
    /// discard every buffered sample without marking it played and return
    /// `true`, so the callback outputs a silent buffer. Lock-free, no
    /// allocation. Called once per output callback, after
    /// [`drain_pending_flush`](Self::drain_pending_flush) and before any pop.
    pub fn discard_if_halted(&mut self) -> bool {
        // Count the queued samples before reading the generations. The
        // producer arms a new generation before it pushes, so samples it
        // pushes after this count belong to the armed generation and must
        // survive; discard only the counted ones.
        let queued = self.audio_consumer.occupied_len();
        if !self.shared.output_halted() {
            return false;
        }
        let cleared = self.audio_consumer.skip(queued);
        self.retire(cleared, false);
        true
    }

    /// Get the number of available audio samples (individual f32 values) in the buffer.
    pub fn audio_samples_available(&self) -> usize {
        self.audio_consumer.occupied_len()
    }

    /// Get the audio buffer capacity.
    pub fn audio_buffer_capacity(&self) -> usize {
        self.audio_consumer.capacity().get()
    }

    /// Get the number of available latency measurements in the buffer.
    pub fn latency_measurements_available(&self) -> usize {
        self.latency_consumer.occupied_len()
    }

    /// Try to pop a latency measurement (lock-free, non-blocking)
    pub fn pop_latency(&mut self) -> Option<u64> {
        self.latency_consumer.try_pop()
    }

    /// Get buffer usage statistics
    pub fn get_buffer_stats(&self) -> BufferStats {
        let audio_occupied = self.audio_consumer.occupied_len();
        let audio_capacity = self.audio_consumer.capacity().get();
        let latency_occupied = self.latency_consumer.occupied_len();

        BufferStats {
            audio_buffer_used: audio_occupied,
            audio_buffer_capacity: audio_capacity,
            audio_buffer_usage_percent: if audio_capacity > 0 {
                (audio_occupied as f64 / audio_capacity as f64) * 100.0
            } else {
                0.0
            },
            latency_buffer_used: latency_occupied,
            dropped_samples: self.shared.dropped_samples.load(Ordering::Relaxed),
            processed_samples: self.shared.processed_samples.load(Ordering::Relaxed),
        }
    }
}

/// Create a matched pair of lock-free audio producer and consumer.
///
/// # Parameters
/// - `audio_buffer_size`: Size of the audio sample ring buffer in f32 values
/// - `latency_buffer_size`: Size of the latency measurement ring buffer
pub fn audio_comm_pair(
    audio_buffer_size: usize,
    latency_buffer_size: usize,
) -> (AudioProducer, AudioConsumer) {
    audio_comm_pair_with_halt_gate(audio_buffer_size, latency_buffer_size, None)
}

/// [`audio_comm_pair`] whose consumer goes silent once the station halt
/// generation moves past the queued samples (PAN-618). `None` is
/// [`audio_comm_pair`].
pub fn audio_comm_pair_with_halt_gate(
    audio_buffer_size: usize,
    latency_buffer_size: usize,
    halt_generation: Option<Arc<AtomicU64>>,
) -> (AudioProducer, AudioConsumer) {
    let audio_rb = HeapRb::<f32>::new(audio_buffer_size);
    let (audio_prod, audio_cons) = audio_rb.split();

    let latency_rb = HeapRb::<u64>::new(latency_buffer_size);
    let (latency_prod, latency_cons) = latency_rb.split();

    let shared = AudioCommShared::new(halt_generation);

    let producer = AudioProducer {
        pushed: 0,
        audio_producer: audio_prod,
        latency_producer: latency_prod,
        shared: shared.clone(),
    };

    let consumer = AudioConsumer {
        retired: 0,
        audio_consumer: audio_cons,
        latency_consumer: latency_cons,
        shared,
    };

    (producer, consumer)
}

/// Buffer usage statistics
#[derive(Debug, Clone)]
pub struct BufferStats {
    /// Number of audio samples currently in buffer
    pub audio_buffer_used: usize,
    /// Total audio buffer capacity
    pub audio_buffer_capacity: usize,
    /// Audio buffer usage as percentage
    pub audio_buffer_usage_percent: f64,
    /// Number of latency measurements currently in buffer
    pub latency_buffer_used: usize,
    /// Total number of dropped samples
    pub dropped_samples: u64,
    /// Total number of processed samples
    pub processed_samples: u64,
}

impl BufferStats {
    /// Check if the audio buffer is nearly full (>80%)
    pub fn is_audio_buffer_nearly_full(&self) -> bool {
        self.audio_buffer_usage_percent > 80.0
    }

    /// Check if there are buffer overruns happening
    pub fn has_buffer_overruns(&self) -> bool {
        self.dropped_samples > 0
    }

    /// Get the sample drop rate as a percentage
    pub fn drop_rate_percent(&self) -> f64 {
        let total = self.dropped_samples + self.processed_samples;
        if total > 0 {
            (self.dropped_samples as f64 / total as f64) * 100.0
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_mark_is_played_once_a_pop_takes_its_first_sample() {
        let (mut p, mut c) = audio_comm_pair(64, 8);
        assert_eq!(p.push_audio_slice(&[0.1; 3]), 3);
        let mark = p.pushed_total() + 1;
        p.shared.arm_play_mark(mark);
        assert_eq!(p.push_audio_slice(&[0.9; 5]), 5);
        assert_eq!(p.shared.play_mark_state(mark), OutputMarkState::Waiting);
        let mut buf = [0.0; 2];
        c.pop_audio_slice(&mut buf);
        assert_eq!(p.shared.play_mark_state(mark), OutputMarkState::Waiting);
        c.pop_audio_slice(&mut buf);
        assert_eq!(p.shared.play_mark_state(mark), OutputMarkState::Played);
        p.shared.request_flush();
        c.drain_pending_flush();
        assert_eq!(p.shared.play_mark_state(mark), OutputMarkState::Played);
    }

    #[test]
    fn a_flush_that_clears_the_marked_sample_reports_discarded() {
        let (mut p, mut c) = audio_comm_pair(64, 8);
        p.shared.arm_play_mark(1);
        p.push_audio_slice(&[0.9; 5]);
        p.shared.request_flush();
        c.drain_pending_flush();
        assert_eq!(p.shared.play_mark_state(1), OutputMarkState::Discarded);
    }

    #[test]
    fn a_late_flush_discards_a_buffer_pushed_after_the_flush_request() {
        let (mut p, mut c) = audio_comm_pair(64, 8);
        p.shared.request_flush();
        p.shared.arm_play_mark(1);
        p.push_audio_slice(&[0.9; 5]);
        c.drain_pending_flush();
        c.pop_audio_slice(&mut [0.0; 5]);
        assert_eq!(p.shared.play_mark_state(1), OutputMarkState::Discarded);
    }

    #[test]
    fn pops_on_an_unmarked_ring_never_report_a_start() {
        let (mut p, mut c) = audio_comm_pair(64, 8);
        p.push_audio_slice(&[0.9; 5]);
        c.pop_audio_slice(&mut [0.0; 5]);
        assert_eq!(p.shared.play_mark_started.load(Ordering::Acquire), 0);
    }

    #[test]
    fn producer_and_consumer_positions_agree_across_pushes_pops_and_clears() {
        let (mut p, mut c) = audio_comm_pair(8, 8);
        for _ in 0..10 {
            assert_eq!(p.push_audio_slice(&[0.5; 10]), 8);
            c.pop_audio_slice(&mut [0.0; 3]);
            p.shared.request_flush();
            c.drain_pending_flush();
            assert_eq!(
                p.pushed_total(),
                p.shared.retired_samples.load(Ordering::Acquire)
            );
        }
    }

    #[test]
    fn output_callback_count_starts_at_zero_and_counts_each_record() {
        let (_p, c) = audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);
        assert_eq!(c.shared.output_callbacks(), 0);
        c.shared.record_output_callback();
        c.shared.record_output_callback();
        assert_eq!(c.shared.output_callbacks(), 2);
    }

    #[test]
    fn test_audio_comm_creation() {
        let (_producer, consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);
        assert_eq!(consumer.audio_samples_available(), 0);
        assert_eq!(consumer.latency_measurements_available(), 0);
        assert!(!consumer.shared.should_stop());
    }

    /// docs/audio-robustness-plan.md item 2: `clear_stream_error` must
    /// actually reset the flag, not just exist as a no-op stub.
    #[test]
    fn clear_stream_error_resets_the_flag() {
        let (_producer, consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);
        assert!(!consumer.shared.has_stream_error());
        consumer.shared.set_stream_error();
        assert!(consumer.shared.has_stream_error());
        consumer.shared.clear_stream_error();
        assert!(!consumer.shared.has_stream_error());
    }

    #[test]
    fn test_audio_sample_transfer() {
        let (mut producer, mut consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);

        let data = [0.1f32, 0.2, 0.3, 0.4];
        let written = producer.push_audio_slice(&data);
        assert_eq!(written, 4);
        assert_eq!(consumer.audio_samples_available(), 4);

        let mut buf = [0.0f32; 4];
        let read = consumer.pop_audio_slice(&mut buf);
        assert_eq!(read, 4);
        assert_eq!(buf, data);
        assert_eq!(consumer.audio_samples_available(), 0);
    }

    #[test]
    fn flush_request_drains_buffered_samples() {
        let (mut producer, mut consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);

        producer.push_audio_slice(&[0.1f32, 0.2, 0.3, 0.4]);
        assert_eq!(consumer.audio_samples_available(), 4);

        let token = producer.shared.request_flush();
        assert!(!producer.shared.is_flush_completed(token));

        consumer.drain_pending_flush();

        assert_eq!(consumer.audio_samples_available(), 0);
        assert!(producer.shared.is_flush_completed(token));
    }

    #[test]
    fn drain_pending_flush_is_a_no_op_without_a_request() {
        let (mut producer, mut consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);
        producer.push_audio_slice(&[0.5f32, 0.6]);
        consumer.drain_pending_flush();
        assert_eq!(consumer.audio_samples_available(), 2);
    }

    #[test]
    fn test_buffer_overflow() {
        let (mut producer, consumer) = audio_comm_pair(4, DEFAULT_LATENCY_BUFFER_SIZE);

        // Write more samples than capacity
        let data = [0.1f32, 0.2, 0.3, 0.4, 0.5, 0.6];
        let written = producer.push_audio_slice(&data);

        // Ring buffer capacity is 4, so at most 4 written
        assert!(written <= 4);
        let stats = consumer.get_buffer_stats();
        assert!(stats.dropped_samples > 0);
    }

    #[test]
    fn test_latency_measurement() {
        let (mut producer, mut consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);

        let latency_ns = 500_000u64; // 0.5ms
        assert!(producer.push_latency(latency_ns).is_ok());
        assert_eq!(consumer.latency_measurements_available(), 1);

        let received = consumer.pop_latency().unwrap();
        assert_eq!(received, latency_ns);
        assert_eq!(consumer.latency_measurements_available(), 0);
    }

    #[test]
    fn test_stop_signal() {
        let (producer, consumer) =
            audio_comm_pair(DEFAULT_AUDIO_BUFFER_SIZE, DEFAULT_LATENCY_BUFFER_SIZE);

        assert!(!consumer.shared.should_stop());
        producer.shared.stop();
        assert!(consumer.shared.should_stop());
    }

    #[test]
    fn test_buffer_stats() {
        let (mut producer, consumer) = audio_comm_pair(10, DEFAULT_LATENCY_BUFFER_SIZE);

        let stats = consumer.get_buffer_stats();
        assert_eq!(stats.audio_buffer_capacity, 10);
        assert_eq!(stats.audio_buffer_used, 0);
        assert_eq!(stats.audio_buffer_usage_percent, 0.0);

        // Push 9 samples (90%)
        let data = [1.0f32; 9];
        producer.push_audio_slice(&data);

        let stats = consumer.get_buffer_stats();
        assert_eq!(stats.audio_buffer_used, 9);
        assert_eq!(stats.audio_buffer_usage_percent, 90.0);
        assert!(stats.is_audio_buffer_nearly_full());
    }
}
