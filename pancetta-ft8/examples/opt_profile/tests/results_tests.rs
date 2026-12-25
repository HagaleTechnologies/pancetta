//! PAN-582: JSON building and stage aggregation.

use super::*;

fn window_with_stages(path: &str, stages: &[(&'static str, u32, u32, u32)]) -> WindowRecord {
    WindowRecord {
        path: path.to_string(),
        stages: stages.to_vec(),
        ..WindowRecord::default()
    }
}

#[test]
fn stage_rows_sum_per_label_across_windows_and_passes() {
    let records = vec![
        // One window whose report lists the same label twice (two
        // multipass passes in one window).
        window_with_stages(
            "a.wav",
            &[
                ("S1-floor", 10, 1, 0),
                ("S1-floor", 5, 1, 2),
                ("S2-rest", 7, 3, 4),
            ],
        ),
        // A second window with the same labels.
        window_with_stages(
            "b.wav",
            &[("S1-floor", 100, 10, 20), ("S2-rest", 70, 30, 40)],
        ),
    ];
    let rows = sum_stages(&records);
    assert_eq!(
        rows,
        vec![
            StageRow {
                label: "S1-floor".to_string(),
                elapsed_ms: 115,
                done: 12,
                skipped: 22
            },
            StageRow {
                label: "S2-rest".to_string(),
                elapsed_ms: 77,
                done: 33,
                skipped: 44
            },
        ]
    );
    // First-seen label order, no duplicates.
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, vec!["S1-floor", "S2-rest"]);
}

#[test]
fn messages_serialize_full_precision() {
    let entry = super::super::window::DecodeEntry {
        text: "IE2JUO ZP1EUJ R HL33".to_string(),
        snr_db: -12.7f32,
        freq_hz: 2615.63f64,
        dt_s: 0.5f64,
    };
    let json = serde_json::to_string(&json!({
        "text": entry.text,
        "snr_db": entry.snr_db,
        "freq_hz": entry.freq_hz,
        "dt_s": entry.dt_s,
    }))
    .expect("serialize");
    let back: serde_json::Value = serde_json::from_str(&json).expect("parse");
    // The f32 SNR round-trips exactly through the JSON text.
    let snr = back["snr_db"].as_f64().expect("snr") as f32;
    assert_eq!(snr, entry.snr_db);
    let freq = back["freq_hz"].as_f64().expect("freq");
    assert_eq!(freq, entry.freq_hz);
    let text = back["text"].as_str().expect("text");
    assert_eq!(text, "IE2JUO ZP1EUJ R HL33");
}

#[test]
fn pass_json_carries_every_window() {
    let records = vec![
        window_with_stages("a.wav", &[("S1-floor", 10, 1, 0)]),
        window_with_stages("b.wav", &[("S1-floor", 10, 1, 0)]),
    ];
    let value = build_pass_json(0, &records, serde_json::Value::Null);
    assert_eq!(value["budget_ms"], 0);
    assert_eq!(value["windows"].as_array().expect("windows").len(), 2);
    assert_eq!(value["windows"][0]["path"], "a.wav");
    assert!(value["counters"].is_null());
}

#[test]
fn stage_table_includes_every_label() {
    // Every label any window published appears in the aggregate.
    let records = vec![
        window_with_stages(
            "a.wav",
            &[
                ("S1-floor", 1, 1, 0),
                ("fft-fallback", 2, 3, 4),
                ("S4-cross-cycle", 3, 5, 6),
            ],
        ),
        window_with_stages("b.wav", &[("S5-multipass", 4, 7, 8), ("S7-a7", 5, 9, 1)]),
    ];
    let rows = sum_stages(&records);
    let labels: Vec<String> = rows.iter().map(|r| r.label.clone()).collect();
    for label in [
        "S1-floor",
        "fft-fallback",
        "S4-cross-cycle",
        "S5-multipass",
        "S7-a7",
    ] {
        assert!(labels.contains(&label.to_string()), "missing {label}");
    }
}

fn run_with(live_recall: LiveRecallFields<'_>) -> serde_json::Value {
    build_run_json(
        "adhoc",
        "rev",
        "id",
        serde_json::Value::Null,
        Protocol::Ft8,
        Mode::Prod,
        WindowSpec::Recorded,
        &[0, 1000],
        50,
        serde_json::json!([]),
        &[],
        live_recall,
    )
}

#[test]
fn config_records_station_preset() {
    let deep = super::super::presets::find_preset("deep").expect("deep");
    let run = run_with(LiveRecallFields {
        station_preset: Some(&deep),
        candidates: None,
    });
    assert_eq!(run["config"]["station_preset"], "deep");
    assert_eq!(run["config"]["station_preset_budget_ms"], 1000);
    let overrides = &run["config"]["decoder_overrides"];
    assert_eq!(overrides["impulse_robust_llr"], 6.0);
    assert_eq!(overrides["max_decode_passes"], 1);
    assert_eq!(overrides["fine_sync_enabled"], false);
    assert_eq!(overrides["time_varying_subtraction_enabled"], false);

    // Without the flag both keys are present and null.
    let plain = run_with(LiveRecallFields::default());
    let config = plain["config"].as_object().expect("config");
    assert!(config.contains_key("station_preset"));
    assert!(config.contains_key("decoder_overrides"));
    assert!(plain["config"]["station_preset"].is_null());
    assert!(plain["config"]["decoder_overrides"].is_null());
}

#[test]
fn candidates_null_without_the_flag() {
    let plain = run_with(LiveRecallFields::default());
    assert!(plain.as_object().expect("run").contains_key("candidates"));
    assert!(plain["candidates"].is_null());

    let with = run_with(LiveRecallFields {
        station_preset: None,
        candidates: Some(serde_json::json!([{"path": "a.wav"}])),
    });
    assert_eq!(with["candidates"][0]["path"], "a.wav");
}
