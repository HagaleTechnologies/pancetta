// PAN-607.
use super::novel_classification_tests::{decode, StubDecoder};
use super::*;
use pancetta_research::chrono_replay::{ChronoReplayEntry, ChronoReplayManifest};
use pancetta_research::curated::{CuratedEntry, CuratedManifest, ScoreBreakdown};
use std::collections::HashMap;

const SHA: &str = "963b1b883c546e5e0a383c7152e64f11439ebe42b9fa3f0fd14e444aab955f57";
fn setup(schema: u32) -> (tempfile::TempDir, PathBuf, PathBuf, StubDecoder) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let wav = root.join("test.wav");
    std::fs::write(&wav, b"not real audio").unwrap();
    let cache = BaselineCache {
        schema_version: schema,
        wav_path: wav.display().to_string(),
        wav_sha256: SHA.into(),
        decoder_identity: "jt9".into(),
        decodes: pancetta_research::jt9_output::parse_jt9_stdout(
            include_str!("../../../../../scripts/tests/fixtures/live_recall/000000_000001.jt9.txt"),
            Mode::Ft8,
        ),
        elapsed_seconds: 0.0,
    };
    let cache_path = root
        .join("research/baselines/ft8")
        .join(format!("{SHA}.json"));
    std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
    std::fs::write(cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();
    let curated = CuratedManifest {
        schema_version: 1,
        label: "test".into(),
        generated_at: "2026-07-07T00:00:00Z".into(),
        scoring_decoder: "stub".into(),
        entries: vec![CuratedEntry {
            wav_path: wav.clone(),
            wav_sha256: SHA.into(),
            interest_score: 0.0,
            score_breakdown: ScoreBreakdown::default(),
        }],
    };
    let cp = root.join("curated.json");
    curated.save(&cp).unwrap();
    let chrono = ChronoReplayManifest {
        schema_version: 1,
        label: "test".into(),
        generated_at: "2026-07-07T00:00:00Z".into(),
        source_session_label: "test".into(),
        first_wav_timestamp: "2026-07-07T00:00:00Z".into(),
        last_wav_timestamp: "2026-07-07T00:00:00Z".into(),
        span_seconds: 0.0,
        entries: vec![ChronoReplayEntry {
            wav_path: wav,
            wav_sha256: SHA.into(),
            slot_index: 0,
            wav_timestamp: "2026-07-07T00:00:00Z".into(),
        }],
    };
    let hp = root.join("chrono.json");
    chrono.save(&hp).unwrap();
    let decoder = StubDecoder {
        responses: HashMap::from([(
            "test.wav".to_string(),
            vec![decode("CQ KB8CR EM79"), decode("CQ KV4AJ EM87")],
        )]),
    };
    (dir, cp, hp, decoder)
}
fn assert_counts(t: TierResult) {
    assert_eq!(t.truth_decodes_total, Some(5));
    assert_eq!(t.truth_decodes_recovered, Some(2));
    assert_eq!(t.novel_decodes, Some(0));
    assert_eq!(t.truths_with_annotations, Some(4));
    assert_eq!(t.annotated_truths_recovered, Some(1));
}
#[test]
fn curated_tier_recovers_an_annotated_truth_by_its_message() {
    let (d, cp, _, decoder) = setup(2);
    assert_counts(run_curated_tier(&decoder, d.path(), &cp, None, None).unwrap());
}
#[test]
fn chrono_replay_tier_recovers_an_annotated_truth_by_its_message() {
    let (d, _, hp, decoder) = setup(2);
    assert_counts(run_chrono_replay_tier(&decoder, d.path(), &hp, None, None).unwrap());
}
#[test]
fn chrono_replay_tier_refuses_a_schema_1_cache() {
    let (d, _, hp, decoder) = setup(1);
    let e = run_chrono_replay_tier(&decoder, d.path(), &hp, None, None)
        .unwrap_err()
        .to_string();
    assert!(e.contains("schema_version 1 != 2"));
    assert!(e.contains("rerun baseline"));
}
