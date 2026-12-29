use super::*;
#[test]
fn current_schema_version_is_2() {
    assert_eq!(BaselineCache::CURRENT_SCHEMA_VERSION, 2);
}
#[test]
fn schema_1_cache_json_deserialises_with_empty_annotations() {
    let d: BaselineDecode =
        serde_json::from_str(r#"{"message":"CQ W1AW FN31","freq_hz":1500,"dt_s":0,"snr_db":-10}"#)
            .unwrap();
    assert!(d.annotations.is_empty());
}
#[test]
fn annotations_serialise_only_when_present() {
    let mut d = BaselineDecode {
        message: "CQ W1AW FN31".into(),
        annotations: vec![],
        freq_hz: 1500.0,
        dt_s: 0.0,
        snr_db: -10.0,
    };
    assert!(serde_json::to_value(&d)
        .unwrap()
        .get("annotations")
        .is_none());
    d.annotations = vec!["?".into(), "a1".into()];
    assert_eq!(
        serde_json::to_value(&d).unwrap()["annotations"],
        serde_json::json!(["?", "a1"])
    );
}
#[test]
fn is_current_accepts_only_a_readable_current_schema_cache() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("cache.json");
    assert!(!BaselineCache::is_current(&p));
    std::fs::write(&p, "bad json").unwrap();
    assert!(!BaselineCache::is_current(&p));
    let mut c = BaselineCache {
        schema_version: 1,
        wav_path: "x".into(),
        wav_sha256: "x".into(),
        decoder_identity: "jt9".into(),
        decodes: vec![],
        elapsed_seconds: 0.0,
    };
    std::fs::write(&p, serde_json::to_vec(&c).unwrap()).unwrap();
    assert!(!BaselineCache::is_current(&p));
    c.schema_version = 2;
    std::fs::write(&p, serde_json::to_vec(&c).unwrap()).unwrap();
    assert!(BaselineCache::is_current(&p));
}
