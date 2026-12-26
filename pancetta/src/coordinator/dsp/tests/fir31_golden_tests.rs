//! PAN-624 invariant: with `[audio] decimation_antialias_filter = true` at
//! 48 kHz, the station's FIR decimation of a recorded window is
//! bit-identical to the output captured before PAN-624 cut `pancetta-dsp`
//! down to the decimator.
//!
//! The 48 kHz window is a recorded 12 kHz FT8 slot held for four samples,
//! plus LCG noise for out-of-band energy. It uses only integer arithmetic
//! and exact or correctly rounded f32 operations, so the input carries no
//! platform libm. The expected values were measured on the pre-PAN-624 tree.

use super::DecimationStage;
use pancetta_config::AudioConfig;

const RECORDING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../pancetta-ft8/tests/fixtures/wav/basicft8/170923_082000.wav"
);

/// FNV-1a 64 of the 12 kHz output's f32 bit patterns (little-endian),
/// measured on the tree before PAN-624.
const GOLDEN_FNV1A: u64 = 0xefe3_8c90_5c2e_1d89;
const GOLDEN_LEN: usize = 180_000;
/// The default `[audio] buffer_size`: one 512-frame batch per callback.
const BATCH: usize = 512;

fn window_48k() -> Vec<f32> {
    let samples: Vec<i16> = hound::WavReader::open(RECORDING)
        .expect("recorded fixture opens")
        .samples::<i16>()
        .map(|s| s.expect("16-bit PCM sample"))
        .collect();
    assert_eq!(samples.len(), 180_000, "one 15 s slot at 12 kHz");
    let mut state: u64 = 0x5EED_0624;
    let mut out = Vec::with_capacity(samples.len() * 4);
    for &s in &samples {
        for _ in 0..4 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let noise = ((state >> 40) as f32 / 16_777_216.0 - 0.5) * 0.2;
            out.push(s as f32 / 32_768.0 + noise);
        }
    }
    out
}

fn fnv1a(samples: &[f32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in samples.iter().flat_map(|x| x.to_bits().to_le_bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[test]
fn fir31_decimation_of_a_recorded_window_is_bit_identical() {
    let audio: AudioConfig =
        toml::from_str("decimation_antialias_filter = true\n").expect("partial [audio] parses");
    assert_eq!(audio.sample_rate, 48_000);
    let mut stage = DecimationStage::new(audio.sample_rate, audio.decimation_antialias_filter);
    assert_eq!(stage.label(), "fir31");

    let input = window_48k();
    let mut out = Vec::new();
    for batch in input.chunks(BATCH) {
        stage.process(batch, &mut out);
    }
    assert_eq!(out.len(), GOLDEN_LEN);
    assert_eq!(
        fnv1a(&out),
        GOLDEN_FNV1A,
        "the 12 kHz samples changed: the opt-in FIR decimator must stay bit-identical (PAN-624)"
    );
}
