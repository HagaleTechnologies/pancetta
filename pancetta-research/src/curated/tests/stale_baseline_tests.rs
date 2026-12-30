use super::*;
#[test]
fn preflight_rejects_schema_1_cache_with_rebuild_hint() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("x.wav");
    std::fs::write(&wav, b"wav").unwrap();
    let sha = Sha256::digest(b"wav")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let entry = CuratedEntry {
        wav_path: wav,
        wav_sha256: sha.clone(),
        interest_score: 0.0,
        score_breakdown: ScoreBreakdown::default(),
    };
    let cache = crate::BaselineCache {
        schema_version: 1,
        wav_path: "x.wav".into(),
        wav_sha256: sha.clone(),
        decoder_identity: "jt9".into(),
        decodes: vec![],
        elapsed_seconds: 0.0,
    };
    std::fs::write(
        dir.path().join(format!("{sha}.json")),
        serde_json::to_vec(&cache).unwrap(),
    )
    .unwrap();
    let e = preflight_curated_corpus(&[entry], dir.path())
        .unwrap_err()
        .to_string();
    assert!(e.contains("baseline cache schema_version 1 != 2 (expected)"));
    assert!(e.contains("rerun baseline for this tier to rebuild it"));
}
