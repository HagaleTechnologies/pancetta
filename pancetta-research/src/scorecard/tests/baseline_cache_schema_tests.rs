use super::*;
#[test]
fn baseline_cache_schema_serialises_only_when_set() {
    let mut tier = TierResult::default();
    let v = serde_json::to_value(&tier).unwrap();
    assert!(v.get("baseline_cache_schema").is_none(), "{v}");
    tier.baseline_cache_schema = Some(2);
    let v = serde_json::to_value(&tier).unwrap();
    assert_eq!(v["baseline_cache_schema"], 2);
}
#[test]
fn tier_without_baseline_cache_schema_deserialises() {
    let tier: TierResult =
        serde_json::from_str(r#"{"wavs_processed":5,"truths_with_annotations":3}"#).unwrap();
    assert_eq!(tier.baseline_cache_schema, None);
    assert_eq!(tier.truths_with_annotations, Some(3));
}
