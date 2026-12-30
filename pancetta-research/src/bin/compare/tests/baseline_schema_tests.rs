// PAN-679: classify each side's jt9 baseline cache schema and name the
// shared tiers whose two sides differ.
use super::tests::card;
use super::*;

const TIER: &str = "curated-hard-200";
const UNRECORDED: &str = "unrecorded (predates PAN-607)";

fn legacy() -> TierResult {
    TierResult {
        wavs_processed: 200,
        truth_decodes_recovered: Some(1248),
        wsjtx_decoded: Some(2001),
        novels_unverified: Some(1795),
        ..Default::default()
    }
}

fn inferred_2() -> TierResult {
    TierResult {
        truths_with_annotations: Some(60),
        annotated_truths_recovered: Some(40),
        ..legacy()
    }
}

fn recorded(v: u32) -> TierResult {
    TierResult {
        baseline_cache_schema: Some(v),
        ..inferred_2()
    }
}

fn pair(tiers_a: &[(&str, TierResult)], tiers_b: &[(&str, TierResult)]) -> (Scorecard, Scorecard) {
    let mut a = card("h", 4, 1.0);
    let mut b = card("h", 4, 1.0);
    for (name, t) in tiers_a {
        a.tiers.insert((*name).to_string(), t.clone());
    }
    for (name, t) in tiers_b {
        b.tiers.insert((*name).to_string(), t.clone());
    }
    (a, b)
}

fn line(tier: &str, label_a: &str, label_b: &str) -> String {
    format!("  {:<20}  A: {}  B: {}", tier, label_a, label_b)
}

#[test]
fn recorded_schema_wins_over_the_inference() {
    let t = TierResult {
        baseline_cache_schema: Some(3),
        truths_with_annotations: Some(1),
        ..Default::default()
    };
    assert_eq!(baseline_schema(&t), BaselineSchema::Schema(3));
}

#[test]
fn truths_with_annotations_alone_means_schema_2() {
    assert_eq!(PAN_607_BASELINE_SCHEMA, 2);
    let t = TierResult {
        truths_with_annotations: Some(1),
        ..Default::default()
    };
    assert_eq!(baseline_schema(&t), BaselineSchema::Schema(2));
}

#[test]
fn a_jt9_tier_without_either_field_is_unrecorded() {
    let wsjtx = TierResult {
        wsjtx_decoded: Some(10),
        ..Default::default()
    };
    assert_eq!(baseline_schema(&wsjtx), BaselineSchema::Unrecorded);
    let unverified = TierResult {
        novels_unverified: Some(5),
        ..Default::default()
    };
    assert_eq!(baseline_schema(&unverified), BaselineSchema::Unrecorded);
}

#[test]
fn synth_fixture_noise_and_empty_tiers_are_not_scored() {
    let tiers = [
        TierResult::default(),
        TierResult {
            snr_at_50pct_recovery_db: Some(-18.0),
            truth_decodes_recovered: Some(40),
            ..Default::default()
        },
        TierResult {
            pass_rate: Some(1.0),
            ..Default::default()
        },
        TierResult {
            false_positives_total: Some(0),
            ..Default::default()
        },
    ];
    for t in &tiers {
        assert_eq!(baseline_schema(t), BaselineSchema::NotScored, "{t:?}");
    }
}

#[test]
fn mismatch_lines_name_the_tier_and_both_sides() {
    let schema_2 = "schema 2 (40 of 60 annotated truths recovered)";
    let schema_3 = "schema 3 (40 of 60 annotated truths recovered)";
    let cases = [
        (legacy(), inferred_2(), line(TIER, UNRECORDED, schema_2)),
        (inferred_2(), legacy(), line(TIER, schema_2, UNRECORDED)),
        (recorded(2), recorded(3), line(TIER, schema_2, schema_3)),
    ];
    for (ta, tb, want) in cases {
        let (a, b) = pair(&[(TIER, ta)], &[(TIER, tb)]);
        assert_eq!(baseline_schema_mismatches(&a, &b), vec![want]);
    }
}

#[test]
fn a_schema_without_both_counters_is_labelled_by_its_number_alone() {
    let t = TierResult {
        baseline_cache_schema: Some(3),
        truths_with_annotations: Some(60),
        ..legacy()
    };
    assert_eq!(baseline_schema_label(&t), "schema 3");
}

#[test]
fn same_schema_pairs_report_no_mismatch() {
    let not_scored = TierResult {
        false_positives_total: Some(0),
        ..Default::default()
    };
    let cases = [
        (recorded(2), recorded(2)),
        (inferred_2(), recorded(2)),
        (recorded(2), inferred_2()),
        (legacy(), legacy()),
        (not_scored.clone(), legacy()),
        (legacy(), not_scored.clone()),
        (not_scored.clone(), recorded(2)),
        (recorded(2), not_scored.clone()),
        (not_scored.clone(), not_scored.clone()),
    ];
    for (ta, tb) in cases {
        let (a, b) = pair(&[(TIER, ta.clone())], &[(TIER, tb.clone())]);
        assert!(
            baseline_schema_mismatches(&a, &b).is_empty(),
            "{ta:?} vs {tb:?}"
        );
    }
    // A tier on one side only is a coverage difference, not a schema one.
    let (a, b) = pair(&[(TIER, legacy())], &[("wild-50", recorded(2))]);
    assert!(baseline_schema_mismatches(&a, &b).is_empty());
    assert!(baseline_schema_mismatches(&b, &a).is_empty());
}

#[test]
fn only_mismatched_tiers_are_listed_in_tier_order() {
    let (a, b) = pair(
        &[
            ("wild-50", legacy()),
            ("curated-hard-200", recorded(2)),
            ("curated-hard-1000", legacy()),
        ],
        &[
            ("curated-hard-1000", recorded(2)),
            ("wild-50", inferred_2()),
            ("curated-hard-200", inferred_2()),
        ],
    );
    let got = baseline_schema_mismatches(&a, &b);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[0].starts_with("  curated-hard-1000 "), "{got:?}");
    assert!(got[1].starts_with("  wild-50 "), "{got:?}");
}
