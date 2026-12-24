//! PAN-582: corpus discovery, WAV validation and window geometry for the
//! `opt_profile` collector.

use std::path::Path;

use pancetta_ft8::Protocol;

use super::*;

#[test]
fn default_corpus_is_the_13_fixtures_sorted() {
    let root = default_corpus_dir();
    let found = discover(&root);
    let rels: Vec<&str> = found.iter().map(|(r, _)| r.as_str()).collect();
    let expected = [
        "basicft8/170923_082000.wav",
        "basicft8/170923_082015.wav",
        "basicft8/170923_082030.wav",
        "basicft8/170923_082045.wav",
        "basicft8/live_now.wav",
        "generated/ft8_cq.wav",
        "generated/ft8_report.wav",
        "generated/ft8_rr73.wav",
        "jtdx/000000_000001.wav",
        "jtdx/190227_155815.wav",
        "wsjt/170709_135615.wav",
        "wsjt/181201_180245.wav",
        "wsjt/210703_133430.wav",
    ];
    assert_eq!(rels, expected);
}

#[test]
fn production_window_truncates_never_pads() {
    // FT8: 162,000.
    assert_eq!(
        decoded_samples(WindowSpec::Production, Protocol::Ft8, 180_000),
        162_000
    );
    // A short input stays whole: never padded.
    assert_eq!(
        decoded_samples(WindowSpec::Production, Protocol::Ft8, 100_000),
        100_000
    );
    // FT4: 84,000.
    assert_eq!(
        decoded_samples(WindowSpec::Production, Protocol::Ft4, 90_000),
        84_000
    );
    assert_eq!(
        decoded_samples(WindowSpec::Production, Protocol::Ft4, 10_000),
        10_000
    );
    // Recorded: everything; explicit N: truncated.
    assert_eq!(
        decoded_samples(WindowSpec::Recorded, Protocol::Ft8, 180_000),
        180_000
    );
    assert_eq!(
        decoded_samples(WindowSpec::Samples(151_680), Protocol::Ft8, 180_000),
        151_680
    );
}

fn write_wav(path: &Path, sample_rate: u32, channels: u16, bits: u16, float: bool) {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: bits,
        sample_format: if float {
            hound::SampleFormat::Float
        } else {
            hound::SampleFormat::Int
        },
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create wav");
    match (float, bits) {
        (true, 32) => {
            for i in 0..1200i32 {
                writer.write_sample(i as f32 / 1000.0).expect("sample");
            }
        }
        (false, 16) => {
            for i in 0..1200i16 {
                writer.write_sample(i).expect("sample");
            }
        }
        (false, 24) => {
            for i in 0..1200i32 {
                writer.write_sample(i).expect("sample");
            }
        }
        other => panic!("unsupported test wav shape {other:?}"),
    }
    writer.finalize().expect("finalize");
}

#[test]
fn rejects_non_12k_or_stereo() {
    let dir = std::env::temp_dir();
    // Stereo.
    let stereo = dir.join("pan582_stereo.wav");
    write_wav(&stereo, 12_000, 2, 16, false);
    let err = load_wav(&stereo).expect_err("stereo refused");
    assert!(err.contains("pan582_stereo.wav"), "names the file: {err}");
    assert!(err.contains("mono"));
    // Wrong rate.
    let rate = dir.join("pan582_rate.wav");
    write_wav(&rate, 48_000, 1, 16, false);
    let err = load_wav(&rate).expect_err("rate refused");
    assert!(err.contains("pan582_rate.wav"), "names the file: {err}");
    assert!(err.contains("48000"));
    // Accepted forms: 16-bit int and 32-bit float mono at 12 kHz.
    let int16 = dir.join("pan582_int16.wav");
    write_wav(&int16, 12_000, 1, 16, false);
    let samples = load_wav(&int16).expect("16-bit int accepted");
    assert_eq!(samples.len(), 1200);
    let float32 = dir.join("pan582_float32.wav");
    write_wav(&float32, 12_000, 1, 32, true);
    let samples = load_wav(&float32).expect("32-bit float accepted");
    assert_eq!(samples.len(), 1200);
    // Unsupported depth.
    let int24 = dir.join("pan582_int24.wav");
    write_wav(&int24, 12_000, 1, 24, false);
    let err = load_wav(&int24).expect_err("24-bit refused");
    assert!(err.contains("pan582_int24.wav"), "names the file: {err}");
}

#[test]
fn empty_directory_is_usage_error() {
    let dir = std::env::temp_dir().join("pan582_empty_dir");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let err = load_corpus(&dir).expect_err("empty corpus refused");
    assert!(err.contains("no .wav recordings"));
}

#[test]
fn corpus_is_loaded_with_identity() {
    let root = default_corpus_dir();
    let recordings = load_corpus(&root).expect("fixtures load");
    assert_eq!(recordings.len(), 13);
    // Every fixture is 180,000 samples and carries a sha256.
    for rec in &recordings {
        assert_eq!(rec.samples.len(), 180_000, "{}", rec.rel_path);
        assert_eq!(rec.sha256.len(), 64, "{}", rec.rel_path);
    }
}
