// PAN-607.
use super::novel_classification_tests::{decode, StubDecoder};
use super::*;
use pancetta_research::chrono_replay::{ChronoReplayEntry, ChronoReplayManifest};
use pancetta_research::curated::{CuratedEntry, CuratedManifest, ScoreBreakdown};
use pancetta_research::BaselineDecode;
use std::collections::HashMap;

const SHA: &str = "963b1b883c546e5e0a383c7152e64f11439ebe42b9fa3f0fd14e444aab955f57";
fn setup(schema: u32) -> (tempfile::TempDir, PathBuf, PathBuf, StubDecoder) {
    setup_with(
        schema,
        pancetta_research::jt9_output::parse_jt9_stdout(
            include_str!("../../../../../scripts/tests/fixtures/live_recall/000000_000001.jt9.txt"),
            Mode::Ft8,
        ),
        &["CQ KB8CR EM79", "CQ KV4AJ EM87"],
    )
}
fn setup_with(
    schema: u32,
    decodes: Vec<BaselineDecode>,
    ours: &[&str],
) -> (tempfile::TempDir, PathBuf, PathBuf, StubDecoder) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let wav = root.join("test.wav");
    std::fs::write(&wav, b"not real audio").unwrap();
    let cache = BaselineCache {
        schema_version: schema,
        wav_path: wav.display().to_string(),
        wav_sha256: SHA.into(),
        decoder_identity: "jt9".into(),
        decodes,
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
            ours.iter().map(|m| decode(m)).collect(),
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
    // PAN-679: `compare` reads this to tell caches of different schemas apart.
    assert_eq!(
        t.baseline_cache_schema,
        Some(BaselineCache::CURRENT_SCHEMA_VERSION)
    );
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
// PAN-679: an empty tier scored no truths, so it names no cache schema.
#[test]
fn an_empty_curated_tier_records_no_baseline_schema() {
    let dir = tempfile::tempdir().unwrap();
    let cp = dir.path().join("curated.json");
    CuratedManifest {
        schema_version: 1,
        label: "empty".into(),
        generated_at: "2026-07-07T00:00:00Z".into(),
        scoring_decoder: "stub".into(),
        entries: vec![],
    }
    .save(&cp)
    .unwrap();
    let decoder = StubDecoder {
        responses: HashMap::new(),
    };
    let t = run_curated_tier(&decoder, dir.path(), &cp, None, None).unwrap();
    assert_eq!(t.wavs_processed, 0);
    assert_eq!(t.baseline_cache_schema, None);
    assert_eq!(t.truths_with_annotations, None);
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
// PAN-678: how the PAN-607 fix moves recall and the novel count, as
// `docs/decoder-comparison.md`'s Methodology section states it.
const ANNOTATED: &str = "000001 -21  0.2  500 ~  CQ KB8CR EM79                       ? a1";
const CLEAN: &str = "000001 -15  0.2 1000 ~  CQ KB8CR EM79";
/// (recovered, novel) on a cache written before PAN-607, whose message kept
/// jt9's tokens, and then on one written by `parse_jt9_stdout`.
fn counts_before_and_after(jt9: &[&str], ours: &[&str]) -> ((u32, u32), (u32, u32)) {
    let after = pancetta_research::jt9_output::parse_jt9_stdout(&jt9.join("\n"), Mode::Ft8);
    let before = after
        .iter()
        .zip(jt9)
        .map(|(d, line)| BaselineDecode {
            message: line
                .split_whitespace()
                .skip(5)
                .collect::<Vec<_>>()
                .join(" "),
            annotations: Vec::new(),
            ..d.clone()
        })
        .collect();
    let score = |decodes| {
        let (d, cp, _, decoder) = setup_with(2, decodes, ours);
        let t = run_curated_tier(&decoder, d.path(), &cp, None, None).unwrap();
        (t.truth_decodes_recovered.unwrap(), t.novel_decodes.unwrap())
    };
    (score(before), score(after))
}
#[test]
fn one_annotated_row_decoded_once_moves_recall_and_novel_by_one() {
    let r = counts_before_and_after(&[ANNOTATED], &["CQ KB8CR EM79"]);
    assert_eq!(r, ((0, 1), (1, 0)));
}
#[test]
fn an_annotated_row_with_a_clean_twin_adds_recall_but_not_novel() {
    let r = counts_before_and_after(&[ANNOTATED, CLEAN], &["CQ KB8CR EM79"]);
    assert_eq!(r, ((1, 0), (2, 0)));
}
#[test]
fn two_annotated_rows_of_one_text_add_two_recovered_for_one_novel() {
    let r = counts_before_and_after(&[ANNOTATED, ANNOTATED], &["CQ KB8CR EM79"]);
    assert_eq!(r, ((0, 1), (2, 0)));
}
#[test]
fn a_text_decoded_twice_leaves_novel_twice_for_one_recovered_truth() {
    let r = counts_before_and_after(&[ANNOTATED], &["CQ KB8CR EM79", "CQ KB8CR EM79"]);
    assert_eq!(r, ((0, 2), (1, 0)));
}
#[test]
fn an_undecoded_annotated_row_changes_neither_count() {
    let r = counts_before_and_after(&[ANNOTATED], &["CQ KV4AJ EM87"]);
    assert_eq!(r, ((0, 1), (0, 1)));
}
