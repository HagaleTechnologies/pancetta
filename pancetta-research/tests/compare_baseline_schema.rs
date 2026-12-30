//! PAN-679: `compare` warns, ahead of every delta and gate, when a tier both
//! scorecards share was scored against jt9 baseline caches of different
//! schemas, and prints exactly what it printed before when they match.

use pancetta_core::time::UtcTimestamp;
use pancetta_research::scorecard::{
    BuildInfo, CompositeInfo, ConfigInfo, GitInfo, HarnessInfo, RegressionFlags, Scorecard,
    TierResult,
};
use pancetta_research::Mode;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const HEADING: &str = "BASELINE CACHE SCHEMA MISMATCH:";
const UNRECORDED: &str = "unrecorded (predates PAN-607)";
const SCHEMA_2: &str = "schema 2 (40 of 60 annotated truths recovered)";

fn make_scorecard(tiers: BTreeMap<String, TierResult>) -> Scorecard {
    Scorecard {
        schema_version: Scorecard::CURRENT_SCHEMA_VERSION,
        generated_at: UtcTimestamp::now(),
        mode: Mode::Ft8,
        git: GitInfo {
            branch: "test".into(),
            head_sha: "abc1234".into(),
            main_merge_base: "abc1234".into(),
            dirty: false,
        },
        build: BuildInfo {
            rustc_version: "1.85.0".into(),
            release: true,
            features: vec![],
        },
        harness: HarnessInfo {
            harness_version: "test".into(),
            host: "linux/x86_64".into(),
            cores_used: 1,
            elapsed_seconds: 0.0,
        },
        config: ConfigInfo {
            decoder: json!({"placeholder": "config"}),
            seed: 42,
            tiers_run: tiers.keys().cloned().collect(),
            fp_filter_active: false,
        },
        tiers,
        composite: CompositeInfo {
            weights: BTreeMap::new(),
            score: 0.5,
            main_baseline_score: None,
            delta_vs_main: None,
        },
        regressions: RegressionFlags::default(),
        notes: String::new(),
        provenance: None,
    }
}

fn card_with(tiers: &[(&str, TierResult)]) -> Scorecard {
    make_scorecard(
        tiers
            .iter()
            .map(|(name, t)| ((*name).to_string(), t.clone()))
            .collect(),
    )
}

/// A curated-hard-200 tier as an `eval` older than PAN-607 wrote it.
fn legacy_hard_200() -> TierResult {
    TierResult {
        wavs_processed: 200,
        truth_decodes_total: Some(2001),
        truth_decodes_recovered: Some(1248),
        novels_unverified: Some(1795),
        wsjtx_decoded: Some(2001),
        ..Default::default()
    }
}

/// The same decoder on rebuilt caches: 40 annotated truths now match, and
/// 70 more unverified novels ride in on the doubled allowance.
fn post_607_hard_200() -> TierResult {
    TierResult {
        truth_decodes_recovered: Some(1288),
        novels_unverified: Some(1865),
        truths_with_annotations: Some(60),
        annotated_truths_recovered: Some(40),
        ..legacy_hard_200()
    }
}

fn recorded(v: u32) -> TierResult {
    TierResult {
        baseline_cache_schema: Some(v),
        ..post_607_hard_200()
    }
}

fn run(a: &Path, b: &Path) -> (String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_compare"))
        .arg(a)
        .arg(b)
        .arg("--no-bootstrap")
        .output()
        .expect("compare must run");
    (
        String::from_utf8(out.stdout).expect("compare stdout is UTF-8"),
        out.status.code(),
    )
}

fn compare_cards(a: &Scorecard, b: &Scorecard) -> (String, Option<i32>) {
    let dir = tempfile::tempdir().unwrap();
    let (pa, pb) = (dir.path().join("a.json"), dir.path().join("b.json"));
    a.save(&pa).unwrap();
    b.save(&pb).unwrap();
    run(&pa, &pb)
}

fn tier_line<'a>(stdout: &'a str, tier: &str) -> &'a str {
    stdout
        .lines()
        .find(|l| l.starts_with(&format!("  {tier} ")) && l.contains("A: "))
        .unwrap_or_else(|| panic!("no mismatch line for {tier}; got: {stdout}"))
}

#[test]
fn compare_warns_when_one_card_predates_pan_607() {
    let a = card_with(&[("curated-hard-200", legacy_hard_200())]);
    let b = card_with(&[("curated-hard-200", post_607_hard_200())]);

    let (stdout, code) = compare_cards(&a, &b);
    assert_eq!(
        code,
        Some(0),
        "the warning changes no exit code; got: {stdout}"
    );
    let heading = stdout
        .find(HEADING)
        .unwrap_or_else(|| panic!("no mismatch section; got: {stdout}"));
    let regressions = stdout.find("REGRESSIONS:").expect("REGRESSIONS section");
    assert!(
        heading < regressions,
        "warning must come first; got: {stdout}"
    );
    let line = tier_line(&stdout, "curated-hard-200");
    assert!(
        line.contains(&format!("A: {UNRECORDED}  B: {SCHEMA_2}")),
        "{line}"
    );

    let (swapped, code) = compare_cards(&b, &a);
    assert_eq!(code, Some(0), "{swapped}");
    let line = tier_line(&swapped, "curated-hard-200");
    assert!(
        line.contains(&format!("A: {SCHEMA_2}  B: {UNRECORDED}")),
        "{line}"
    );
}

#[test]
fn compare_warns_when_recorded_schemas_differ() {
    let a = card_with(&[("curated-hard-200", recorded(2))]);
    let b = card_with(&[("curated-hard-200", recorded(3))]);
    let (stdout, _) = compare_cards(&a, &b);
    assert!(stdout.contains(HEADING), "{stdout}");
    let line = tier_line(&stdout, "curated-hard-200");
    assert!(line.contains("A: schema 2"), "{line}");
    assert!(line.contains("B: schema 3"), "{line}");
}

#[test]
fn compare_warning_precedes_a_hard_gate_exit() {
    let noise = |fp| TierResult {
        wavs_processed: 1000,
        false_positives_total: Some(fp),
        ..Default::default()
    };
    let a = card_with(&[
        ("curated-hard-200", legacy_hard_200()),
        ("noise_1000", noise(0)),
    ]);
    let b = card_with(&[
        ("curated-hard-200", post_607_hard_200()),
        ("noise_1000", noise(3)),
    ]);
    let (stdout, code) = compare_cards(&a, &b);
    assert_eq!(code, Some(1), "{stdout}");
    let heading = stdout.find(HEADING).expect("mismatch section");
    let gate = stdout
        .find("HARD GATE FAILURE")
        .expect("FP hard-gate banner");
    assert!(
        heading < gate,
        "warning must precede the gate; got: {stdout}"
    );
}

/// Remove the three provenance keys from every tier, so the card reads as
/// one written before PAN-607.
fn strip_provenance(path: &Path) {
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for tier in v["tiers"].as_object_mut().unwrap().values_mut() {
        let tier = tier.as_object_mut().unwrap();
        for key in [
            "baseline_cache_schema",
            "truths_with_annotations",
            "annotated_truths_recovered",
        ] {
            tier.remove(key);
        }
    }
    std::fs::write(path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
}

#[test]
fn compare_output_is_unchanged_when_both_cards_share_a_schema() {
    // B gains 10 TP and 10 unverified novels: within every gate.
    let better = |t: TierResult| TierResult {
        truth_decodes_recovered: Some(1258),
        novels_unverified: Some(1805),
        ..t
    };
    let inferred_2 = post_607_hard_200;
    let cases = [
        (recorded(2), better(recorded(2))),
        (inferred_2(), better(recorded(2))),
    ];
    for (ta, tb) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (pa, pb) = (dir.path().join("a.json"), dir.path().join("b.json"));
        card_with(&[("curated-hard-200", ta)]).save(&pa).unwrap();
        card_with(&[("curated-hard-200", tb)]).save(&pb).unwrap();
        let (with_schema, code_with) = run(&pa, &pb);

        strip_provenance(&pa);
        strip_provenance(&pb);
        let (without, code_without) = run(&pa, &pb);

        assert!(
            !with_schema.contains("BASELINE CACHE SCHEMA"),
            "{with_schema}"
        );
        assert!(!without.contains("BASELINE CACHE SCHEMA"), "{without}");
        assert_eq!(with_schema, without);
        assert_eq!(code_with, code_without);
    }
}
