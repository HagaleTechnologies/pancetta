//! PAN-533: the untimed candidate pass.

use std::path::Path;

use pancetta_ft8::{Ft8Config, Ft8Decoder, Protocol};

use super::super::args::{Mode, WindowSpec};
use super::super::corpus::{load_wav, sha256_hex, Recording};
use super::super::cost::InstructionsState;
use super::super::presets::{config_for, find_preset};
use super::super::window::decode_one_window;
use super::*;

fn recording(rel: &str) -> Recording {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/wav")
        .join(rel);
    let bytes = std::fs::read(&path).expect("fixture bytes");
    Recording {
        rel_path: rel.to_string(),
        samples: load_wav(&path).expect("fixture wav"),
        sha256: sha256_hex(&bytes),
    }
}

fn deep_config() -> Ft8Config {
    let deep = find_preset("deep").expect("deep");
    config_for(
        Some(&deep),
        Protocol::Ft8,
        Ft8Config::default().ldpc_iterations,
        Ft8Config::default().bp_early_stop,
    )
}

fn unavailable() -> InstructionsState {
    InstructionsState::Unavailable {
        reason: "test".to_string(),
    }
}

#[test]
fn candidate_pass_texts_match_the_unlimited_native_set() {
    // Sorted corpus order, as the collector walks it.
    let recordings = vec![
        recording("basicft8/live_now.wav"),
        recording("jtdx/190227_155815.wav"),
    ];
    let config = deep_config();

    // The unlimited budget pass: one persistent native decoder, the
    // production window path.
    let mut native = Ft8Decoder::new(config.clone()).expect("decoder");
    let mut unlimited = Vec::new();
    for r in &recordings {
        let record = decode_one_window(
            &mut native,
            &config,
            Mode::Prod,
            &r.rel_path,
            &r.samples,
            0,
            &unavailable(),
        );
        unlimited.push(
            record
                .native
                .iter()
                .map(|e| e.text.clone())
                .collect::<Vec<_>>(),
        );
    }

    let entries = candidate_pass(&recordings, WindowSpec::Recorded, &config).expect("pass");
    assert_eq!(entries.len(), 2);
    for (entry, want) in entries.iter().zip(unlimited.iter()) {
        assert!(!want.is_empty(), "{} decodes nothing", entry.path);
        assert_eq!(&entry.native_texts, want, "{}", entry.path);
        assert!(entry.native_raw_candidates > 0);
        assert!(!entry.native_candidates.is_empty());
        assert_eq!(entry.ft8lib_seeds.len(), FT8LIB_DECODE_CANDIDATES);
    }
}

#[test]
fn every_reference_decode_sits_on_a_seed() {
    let r = recording("jtdx/190227_155815.wav");
    let config = deep_config();
    let reference = Ft8Decoder::new(config.clone()).expect("reference decoder");
    let decodes = reference
        .decode_window_ft8lib_with_context_and_capture(&r.samples, Protocol::Ft8)
        .0;
    assert!(!decodes.is_empty());
    let entries =
        candidate_pass(std::slice::from_ref(&r), WindowSpec::Recorded, &config).expect("pass");
    let seeds = &entries[0].ft8lib_seeds;
    for d in &decodes {
        let on_seed = seeds.iter().any(|s| {
            (s.freq_hz - d.frequency_offset).abs() <= 0.01
                && (s.dt_s - d.time_offset).abs() <= 0.001
        });
        assert!(
            on_seed,
            "{:?} at {} Hz {} s sits on no seed",
            d.text, d.frequency_offset, d.time_offset
        );
    }
}

#[test]
fn every_native_decode_has_a_decoded_candidate_record() {
    let r = recording("jtdx/190227_155815.wav");
    let config = deep_config();
    let mut native = Ft8Decoder::new(config.clone()).expect("decoder");
    let record = decode_one_window(
        &mut native,
        &config,
        Mode::Native,
        &r.rel_path,
        &r.samples,
        0,
        &unavailable(),
    );
    assert!(!record.native.is_empty());
    let entries =
        candidate_pass(std::slice::from_ref(&r), WindowSpec::Recorded, &config).expect("pass");
    let candidates = &entries[0].native_candidates;
    // Nearly every native decode sits on a `decoded == true` record from
    // the dump, the property the stage split relies on. Not every one: a
    // decode from a stage outside the per-candidate loop has no such
    // record. Measured on this window: `GD3YUM YB0BTA OI33` sits on a
    // candidate with `decoded == false` (a later stage recovered it), and
    // `IE2JUO ZP1EUJ R HL33` at 2106.25 Hz, 1.36 s sits on no candidate.
    let near = |c: &SyncCandidateRecord, d: &super::super::window::DecodeEntry| {
        (c.freq_hz - d.freq_hz).abs() <= 0.5 && (c.dt_s - d.dt_s).abs() <= 0.05
    };
    let decoded_records = record
        .native
        .iter()
        .filter(|d| candidates.iter().any(|c| c.decoded && near(c, d)))
        .count();
    eprintln!(
        "decoded records {decoded_records} of {} native decodes",
        record.native.len()
    );
    assert!(
        decoded_records * 10 >= record.native.len() * 9,
        "only {decoded_records} of {} native decodes have a decoded candidate record",
        record.native.len()
    );
}
