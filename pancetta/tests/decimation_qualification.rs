//! PAN-320 qualification-record guard (AC6): the committed
//! `docs/measurements/PAN-320-decimation.json` must accurately reflect the
//! available evidence *and* the shipped default in `AudioConfig`.
//!
//! A pending record (status `pending_station_captures`, null measured
//! totals, `subsample` selected) passes this readiness check with the
//! default false — but it is an implementation checkpoint, not a
//! completed station qualification. A complete record selects `fir31`
//! iff its FIR total is strictly greater; a tie must keep `subsample`.
//! Fabricated records the validator rejects: pending-with-zero-totals, a
//! `fir31` default without complete coverage, totals inconsistent with
//! the decode delta, and a tie selecting FIR.

use pancetta_config::AudioConfig;

const REPORT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../docs/measurements/PAN-320-decimation.json"
);

#[derive(Debug, PartialEq)]
enum Verdict {
    Pending {
        selected: String,
    },
    Complete {
        selected: String,
        sub: u64,
        fir: u64,
    },
}

/// Validate a qualification record's internal consistency and return its
/// decision. Errors name the fabrication.
fn validate(value: &serde_json::Value) -> Result<Verdict, String> {
    let status = value["status"]
        .as_str()
        .ok_or("missing status")?
        .to_string();
    let selected = value["decision"]["selected_default"]
        .as_str()
        .ok_or("missing decision.selected_default")?
        .to_string();
    if selected != "subsample" && selected != "fir31" {
        return Err(format!("unknown selected_default {selected:?}"));
    }
    let sub = value["decision"]["subsample_total"].as_u64();
    let fir = value["decision"]["fir31_total"].as_u64();
    let delta = value["decision"]["decode_delta"].as_i64();

    match status.as_str() {
        "pending_station_captures" => {
            // A pending record must carry null totals — zeros would be a
            // fabricated "measured" zero-decode experiment — and cannot
            // already select the FIR.
            if value["decision"]["subsample_total"].is_number()
                || value["decision"]["fir31_total"].is_number()
            {
                return Err(
                    "pending record carries numeric totals (fabricated measurement)".into(),
                );
            }
            if selected == "fir31" {
                return Err("pending record selects fir31 without any measurement".into());
            }
            Ok(Verdict::Pending { selected })
        }
        "complete" => {
            let (Some(sub), Some(fir)) = (sub, fir) else {
                return Err("complete record missing totals".into());
            };
            let Some(delta) = delta else {
                return Err("complete record missing decode_delta".into());
            };
            if delta != fir as i64 - sub as i64 {
                return Err(format!(
                    "decode_delta {delta} inconsistent with totals {sub}/{fir}"
                ));
            }
            if value["synthetic"] != false {
                return Err("complete record is synthetic".into());
            }
            let captures = value["manifest"]["captures"]
                .as_array()
                .ok_or("complete record missing manifest captures")?;
            for condition in ["quiet", "busy", "tx_desense"] {
                let matching: Vec<_> = captures
                    .iter()
                    .filter(|c| c["condition"].as_str() == Some(condition))
                    .collect();
                if matching.is_empty() {
                    return Err(format!("manifest missing {condition} capture"));
                }
                for capture in matching {
                    let hash = capture["sha256"].as_str().unwrap_or("");
                    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(format!("manifest {condition} capture has malformed sha256"));
                    }
                }
                if !value["per_condition"][condition].is_object() {
                    return Err(format!("missing per_condition.{condition}"));
                }
            }
            let mut per_sub = 0u64;
            let mut per_fir = 0u64;
            for condition in ["quiet", "busy", "tx_desense"] {
                let scope = &value["per_condition"][condition];
                per_sub = per_sub
                    .checked_add(
                        scope["subsample"]
                            .as_u64()
                            .ok_or(format!("per_condition.{condition}.subsample missing"))?,
                    )
                    .ok_or("per_condition subsample count overflow")?;
                per_fir = per_fir
                    .checked_add(
                        scope["fir31"]
                            .as_u64()
                            .ok_or(format!("per_condition.{condition}.fir31 missing"))?,
                    )
                    .ok_or("per_condition fir31 count overflow")?;
            }
            if per_sub != sub || per_fir != fir {
                return Err("per_condition counts differ from decision totals".into());
            }
            if value["aggregate"]["subsample"].as_u64() != Some(sub)
                || value["aggregate"]["fir31"].as_u64() != Some(fir)
            {
                return Err("aggregate counts differ from decision totals".into());
            }
            // The strict count rule: fir31 iff strictly greater.
            let expected = if fir > sub { "fir31" } else { "subsample" };
            if selected != expected {
                return Err(format!(
                    "totals {sub}/{fir} select {expected}, record says {selected}"
                ));
            }
            Ok(Verdict::Complete { selected, sub, fir })
        }
        other => Err(format!("unknown status {other:?}")),
    }
}

/// The committed report must match the shipped default: pending (or a
/// complete record whose totals keep subsample) ⇒ `false`; a complete
/// record with a strictly greater FIR total ⇒ `true`.
#[test]
fn qualification_record_matches_shipped_default() {
    let text =
        std::fs::read_to_string(REPORT).unwrap_or_else(|e| panic!("cannot read {REPORT}: {e}"));
    let value: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{REPORT} is not valid JSON: {e}"));
    let verdict = validate(&value).unwrap_or_else(|e| panic!("invalid qualification record: {e}"));

    let shipped = AudioConfig::default().decimation_antialias_filter;
    match verdict {
        Verdict::Pending { selected } => {
            assert_eq!(selected, "subsample");
            assert!(
                !shipped,
                "pending qualification must ship the subsample default (false)"
            );
        }
        Verdict::Complete { selected, sub, fir } => {
            let expected = selected == "fir31";
            assert_eq!(
                shipped, expected,
                "shipped default must match the complete record ({sub}/{fir} -> {selected})"
            );
        }
    }

    // The report's synthetic labelling: a station record is not synthetic.
    assert_eq!(
        value["synthetic"], false,
        "station record must not be synthetic"
    );
}

/// The decision rule on fabricated records: every one is rejected.
#[test]
fn qualification_validator_rejects_fabrications() {
    let base = serde_json::json!({
        "status": "pending_station_captures",
        "synthetic": false,
        "decision": {
            "selected_default": "subsample",
            "subsample_total": null,
            "fir31_total": null,
            "decode_delta": null,
        }
    });
    assert!(matches!(validate(&base).unwrap(), Verdict::Pending { .. }));

    // Pending with fabricated zero totals.
    let mut bad = base.clone();
    bad["decision"]["subsample_total"] = 0.into();
    bad["decision"]["fir31_total"] = 0.into();
    assert!(validate(&bad).is_err(), "pending zero totals");

    // Pending selecting fir31.
    let mut bad = base.clone();
    bad["decision"]["selected_default"] = "fir31".into();
    assert!(validate(&bad).is_err(), "pending fir31");

    // fir31 default without complete coverage.
    let bad = serde_json::json!({
        "status": "complete",
        "decision": {
            "selected_default": "fir31",
            "subsample_total": null,
            "fir31_total": 10,
            "decode_delta": null,
        }
    });
    assert!(validate(&bad).is_err(), "fir31 without totals");

    fn complete(sub: u64, fir: u64) -> serde_json::Value {
        serde_json::json!({
            "status": "complete", "synthetic": false,
            "decision": { "selected_default": if fir > sub { "fir31" } else { "subsample" },
                "subsample_total": sub, "fir31_total": fir, "decode_delta": fir as i64 - sub as i64 },
            "manifest": {"version": 1, "captures": [
                {"path":"q.wav", "condition":"quiet", "sha256":"a".repeat(64), "lead_seconds":0.5},
                {"path":"b.wav", "condition":"busy", "sha256":"b".repeat(64), "lead_seconds":0.5},
                {"path":"t.wav", "condition":"tx_desense", "sha256":"c".repeat(64), "lead_seconds":0.5}
            ]},
            "per_condition": {
                "quiet":{"subsample":sub,"fir31":fir},
                "busy":{"subsample":0,"fir31":0},
                "tx_desense":{"subsample":0,"fir31":0}
            },
            "aggregate":{"subsample":sub,"fir31":fir}
        })
    }
    for (sub, fir) in [(12, 11), (11, 12), (12, 12)] {
        assert!(validate(&complete(sub, fir)).is_ok());
    }
    let good = complete(11, 12);
    for (label, change, expected) in [
        (
            "synthetic",
            ("synthetic", serde_json::json!(true)),
            "synthetic",
        ),
        (
            "missing capture",
            (
                "manifest.captures",
                serde_json::json!([
                    good["manifest"]["captures"][0],
                    good["manifest"]["captures"][1]
                ]),
            ),
            "tx_desense",
        ),
        (
            "malformed hash",
            ("manifest.captures.0.sha256", serde_json::json!("bad")),
            "sha256",
        ),
        (
            "missing condition",
            ("per_condition.busy", serde_json::Value::Null),
            "per_condition.busy",
        ),
        (
            "bad per-condition sum",
            ("per_condition.quiet.fir31", serde_json::json!(11)),
            "per_condition counts",
        ),
        (
            "bad aggregate",
            ("aggregate.fir31", serde_json::json!(11)),
            "aggregate counts",
        ),
        (
            "count overflow",
            ("per_condition.busy.subsample", serde_json::json!(u64::MAX)),
            "overflow",
        ),
        (
            "bad delta",
            ("decision.decode_delta", serde_json::json!(0)),
            "decode_delta",
        ),
        (
            "tie selecting FIR",
            ("decision.selected_default", serde_json::json!("fir31")),
            "select subsample",
        ),
    ] {
        let mut bad = if label == "tie selecting FIR" {
            complete(12, 12)
        } else {
            good.clone()
        };
        let parts: Vec<_> = change.0.split('.').collect();
        let mut target = &mut bad;
        for part in &parts[..parts.len() - 1] {
            target = if let Ok(index) = part.parse::<usize>() {
                &mut target[index]
            } else {
                &mut target[*part]
            };
        }
        target[parts[parts.len() - 1]] = change.1;
        let error = validate(&bad).unwrap_err();
        assert!(error.contains(expected), "{label}: {error}");
    }
}
