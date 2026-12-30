use super::*;
#[test]
fn annotation_counts_serialise_when_set_and_are_omitted_when_none() {
    let mut tier = TierResult::default();
    let v = serde_json::to_value(&tier).unwrap();
    assert!(v.get("truths_with_annotations").is_none());
    tier.truths_with_annotations = Some(4);
    tier.annotated_truths_recovered = Some(1);
    let v = serde_json::to_value(&tier).unwrap();
    assert_eq!(v["truths_with_annotations"], 4);
    assert_eq!(v["annotated_truths_recovered"], 1);
}
#[test]
fn scorecard_tier_without_annotation_counts_deserialises() {
    let tier: TierResult = serde_json::from_str(r#"{"wavs_processed":5}"#).unwrap();
    assert_eq!(tier.truths_with_annotations, None);
    assert_eq!(tier.annotated_truths_recovered, None);
}
