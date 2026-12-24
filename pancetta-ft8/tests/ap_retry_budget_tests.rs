//! PAN-592: the FT8 a-priori (AP) retry stage keeps to the decode budget.
//!
//! Before PAN-592 every FT8 candidate ran its AP retries (AP1, one AP2 per
//! recent call, AP3, the AP4 tokens, AP4) inside its ordinary attempt, so the
//! 50 unconditional `S1-floor` candidates spent up to 42 belief-propagation
//! (BP) runs each once the station had heard callsigns, with no budget check.
//! The retries now run in their own budget-gated `ap-retry` stage after
//! `S2-rest`, and two stage rows count them:
//!
//! * `("ap-retry", wall_ms, decodes, skipped)`
//! * `("ap-retry-work", worker_ms, candidates, bp_runs)`
//!
//! These tests assert counts, row shapes, texts and AP levels only, never a
//! host-specific elapsed time.
//!
//! `unlimited_ap_context_matches_frozen_baseline` compares the native decodes
//! of a fixed window sequence, with an unlimited budget, against
//! `tests/fixtures/ap_retry_baseline.json`, which was blessed on the parent
//! commit before the decoder change. Bless (on the parent only):
//!
//! ```sh
//! PANCETTA_BLESS_AP_RETRY_BASELINE=1 PANCETTA_AP_RETRY_BASELINE_REV=<parent sha> \
//!   cargo test -p pancetta-ft8 --test ap_retry_budget_tests unlimited_ap_context_matches_frozen_baseline
//! ```
//!
//! The default comparison is exact on texts and AP levels and within 0.05 on
//! SNR (dB) and frequency (Hz). `PANCETTA_AP_RETRY_EXACT=1` compares SNR and
//! frequency bit-exactly; use it on the host that blessed the file.

use pancetta_ft8::ap::{ApContext, MyCallAp, QsoAp, QsoApProgress, RecentCallAp};
use pancetta_ft8::{
    DecodeBudget, DecodeBudgetReport, DecodedMessage, Ft8Config, Ft8Decoder, Ft8Encoder,
    Ft8Modulator, Protocol, SAMPLE_RATE,
};
use std::collections::BTreeMap;
use std::time::Instant;

mod test_signal_generator;

/// The parent commit the frozen baseline was blessed on. The bless path
/// refuses any other revision, and the comparison asserts the file names it.
const AP_RETRY_BASELINE_REVISION: &str = "91d9951e4136e17197fc3842e62cc822d96b7425";

/// Window length the station hands the decoder (13.5 s at 12 kHz).
const STATION_WINDOW_SAMPLES: usize = 162_000;

const JTDX: &str = "jtdx/190227_155815.wav";
const LIVE_NOW: &str = "basicft8/live_now.wav";

const SAMPLES_PER_SYMBOL: usize = 1920;

/// Twenty plausible recent callsigns for the formula and expired-budget
/// tests. None of them needs to be on the air in the fixture.
const POOL_20: [&str; 20] = [
    "W1AW", "K2ABC", "N3XYZ", "W4QQ", "K5RT", "N6LL", "W7AB", "K8ZZ", "N9EE", "W0DX", "G4ABC",
    "F5XYZ", "DL1AA", "JA1BC", "VK2DE", "ZL3FG", "EA4HI", "I5JK", "PA0LM", "OH2NO",
];

fn fixture(subpath: &str) -> String {
    format!(
        "{}/tests/fixtures/wav/{}",
        env!("CARGO_MANIFEST_DIR"),
        subpath
    )
}

/// Read a fixture WAV padded or truncated to the station's window length.
fn read_station_window(subpath: &str) -> Vec<f32> {
    let reader = hound::WavReader::open(fixture(subpath))
        .unwrap_or_else(|e| panic!("failed to open {subpath}: {e}"));
    let spec = reader.spec();
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, SAMPLE_RATE);
    let mut samples: Vec<f32> = reader
        .into_samples::<i16>()
        .map(|s| s.expect("sample") as f32 / 32768.0)
        .collect();
    samples.resize(STATION_WINDOW_SAMPLES, 0.0);
    samples
}

fn sha256_hex(path: &str) -> String {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The weak `K1ABC W1AW RR73` burst signal of `ap_injection_ordering_tests`:
/// global noise plus a noise burst over the callsign-field data tones 7..26.
fn burst_signal() -> Vec<f32> {
    let text = "K1ABC W1AW RR73";
    let mut encoder = Ft8Encoder::new();
    let symbols = encoder.encode_message(text, None).expect("encode");
    let mut modulator = Ft8Modulator::new_default().expect("modulator");
    let mut audio = modulator.modulate_symbols(&symbols, 0.0).expect("modulate");
    audio.resize(pancetta_ft8::WINDOW_SAMPLES, 0.0);
    test_signal_generator::add_gaussian_noise(&mut audio, -28.0);
    let start = 7 * SAMPLES_PER_SYMBOL;
    let end = 26 * SAMPLES_PER_SYMBOL;
    test_signal_generator::add_gaussian_noise(&mut audio[start..end], -24.0);
    audio
}

/// The Standard preset's FT8 decoder config: defaults plus the
/// impulse-robust LLR knee the coordinator sets (`effort.rs`).
fn standard_config() -> Ft8Config {
    Ft8Config {
        impulse_robust_llr: Some(6.0),
        ..Ft8Config::default()
    }
}

fn my_call() -> MyCallAp {
    MyCallAp::new("K1ABC").expect("K1ABC encodes")
}

fn pool(calls: &[&str]) -> Vec<RecentCallAp> {
    calls
        .iter()
        .map(|c| RecentCallAp::new(c, -10.0).unwrap_or_else(|| panic!("{c} encodes")))
        .collect()
}

fn context(my: bool, calls: &[&str], qso: Option<&str>) -> ApContext {
    ApContext {
        my_call: my.then(my_call),
        recent_calls: pool(calls),
        active_qso: qso.map(|c| {
            QsoAp::new(c, QsoApProgress::WaitingForConfirmation).expect("partner encodes")
        }),
        active_qsos: vec![],
    }
}

fn decode(
    decoder: &mut Ft8Decoder,
    samples: &[f32],
    ap: &ApContext,
    budget: DecodeBudget,
) -> (Vec<DecodedMessage>, DecodeBudgetReport) {
    decoder
        .decode_window_with_ap_scoped_partner_budgeted(samples, ap, None, None, budget)
        .expect("decode")
}

/// All rows with `label`, in report order.
fn rows(report: &DecodeBudgetReport, label: &str) -> Vec<(u32, u32, u32)> {
    report
        .stages
        .iter()
        .filter(|(l, ..)| *l == label)
        .map(|(_, a, b, c)| (*a, *b, *c))
        .collect()
}

fn single_row(report: &DecodeBudgetReport, label: &str) -> (u32, u32, u32) {
    let found = rows(report, label);
    assert_eq!(
        found.len(),
        1,
        "expected exactly one {label} row, got {found:?} in {:?}",
        report.stages
    );
    found[0]
}

/// AC1: one `ap-retry` and one `ap-retry-work` row per FT8 pass, directly
/// after `S2-rest` (or `S1-floor` when the rest slice is empty), zeros with
/// no AP context, and counts that reset every window.
#[test]
fn ap_retry_rows_appear_once_per_pass_and_reset() {
    let samples = read_station_window(JTDX);
    let ap = context(true, &POOL_20[..4], None);

    let mut decoder = Ft8Decoder::new(standard_config()).expect("decoder");
    let (_, first) = decode(&mut decoder, &samples, &ap, DecodeBudget::unlimited());
    let (_, second) = decode(&mut decoder, &samples, &ap, DecodeBudget::unlimited());
    let first_work = single_row(&first, "ap-retry-work");
    let second_work = single_row(&second, "ap-retry-work");
    assert!(first_work.1 > 0, "my call + pool must retry candidates");
    assert_eq!(
        (first_work.1, first_work.2),
        (second_work.1, second_work.2),
        "counts reset every window: the same window decodes to the same counts"
    );
    assert_eq!(
        single_row(&first, "ap-retry").1,
        single_row(&second, "ap-retry").1
    );

    // Placement: the pair directly follows S2-rest (or S1-floor).
    for report in [&first, &second] {
        let labels: Vec<&str> = report.stages.iter().map(|(l, ..)| *l).collect();
        let at = labels
            .iter()
            .position(|l| *l == "ap-retry")
            .expect("ap-retry row");
        assert_eq!(labels[at + 1], "ap-retry-work", "{labels:?}");
        assert!(
            matches!(labels[at - 1], "S2-rest" | "S1-floor"),
            "ap-retry must follow S2-rest or S1-floor: {labels:?}"
        );
    }

    // One row pair per pass that ran.
    let two_pass = Ft8Config {
        max_decode_passes: 2,
        ..standard_config()
    };
    let mut decoder = Ft8Decoder::new(two_pass).expect("decoder");
    let (_, report) = decode(&mut decoder, &samples, &ap, DecodeBudget::unlimited());
    assert_eq!(
        rows(&report, "ap-retry").len() as u32,
        report.passes_run,
        "{:?}",
        report.stages
    );
    assert_eq!(
        rows(&report, "ap-retry-work").len() as u32,
        report.passes_run
    );

    // Zeros with no AP context.
    let mut decoder = Ft8Decoder::new(standard_config()).expect("decoder");
    let (_, report) = decode(
        &mut decoder,
        &samples,
        &ApContext::default(),
        DecodeBudget::unlimited(),
    );
    assert_eq!(single_row(&report, "ap-retry"), (0, 0, 0));
    let (_, candidates, bp_runs) = single_row(&report, "ap-retry-work");
    assert_eq!((candidates, bp_runs), (0, 0));
}

/// AC2: on the busy jtdx window with my call plus 20 calls and an unlimited
/// budget, every retried candidate costs 2 x (1 + 20) = 42 BP runs unless an
/// AP hypothesis decodes it first.
#[test]
fn busy_window_reports_the_bp_run_formula() {
    let samples = read_station_window(JTDX);
    let ap = context(true, &POOL_20, None);
    let mut decoder = Ft8Decoder::new(standard_config()).expect("decoder");
    let (_, report) = decode(&mut decoder, &samples, &ap, DecodeBudget::unlimited());

    let (_, decodes, skipped) = single_row(&report, "ap-retry");
    let (_, candidates, bp_runs) = single_row(&report, "ap-retry-work");
    assert!(
        candidates > 0,
        "a busy window has failed candidates to retry"
    );
    assert_eq!(skipped, 0, "an unlimited budget skips nothing");
    assert!(!report.budget_exhausted, "{:?}", report.stages);
    assert!(
        42 * (candidates - decodes) <= bp_runs && bp_runs <= 42 * candidates,
        "bp_runs={bp_runs} candidates={candidates} decodes={decodes}"
    );
}

/// AC3: with an already-expired budget no AP retry runs, the stage reports
/// the refused candidates, and the native texts equal those of the same
/// decode with no AP context.
#[test]
fn expired_budget_runs_no_ap_retries() {
    let samples = read_station_window(JTDX);
    let ap = context(true, &POOL_20, Some("W1AW"));

    let mut decoder = Ft8Decoder::new(standard_config()).expect("decoder");
    let (with_ap, report) = decode(
        &mut decoder,
        &samples,
        &ap,
        DecodeBudget::until(Instant::now()),
    );
    let (_, _, skipped) = single_row(&report, "ap-retry");
    let (_, candidates, bp_runs) = single_row(&report, "ap-retry-work");
    assert_eq!(candidates, 0, "{:?}", report.stages);
    assert_eq!(bp_runs, 0, "{:?}", report.stages);
    assert!(skipped > 0, "{:?}", report.stages);
    assert!(report.budget_exhausted);

    let mut decoder = Ft8Decoder::new(standard_config()).expect("decoder");
    let (without_ap, _) = decode(
        &mut decoder,
        &samples,
        &ApContext::default(),
        DecodeBudget::until(Instant::now()),
    );
    let mut a: Vec<&str> = with_ap.iter().map(|m| m.text.as_str()).collect();
    let mut b: Vec<&str> = without_ap.iter().map(|m| m.text.as_str()).collect();
    a.sort_unstable();
    b.sort_unstable();
    assert_eq!(a, b);
}

/// AC6: FT4 keeps the AP retry inside the candidate attempt and gets no new
/// stage rows.
#[test]
fn ft4_report_has_no_ap_retry_rows() {
    let config = Ft8Config {
        protocol: Protocol::Ft4,
        ..Ft8Config::default()
    };
    let mut decoder = Ft8Decoder::new(config).expect("ft4 decoder");
    let mut samples = vec![0.0f32; pancetta_ft8::WINDOW_SAMPLES];
    test_signal_generator::add_gaussian_noise(&mut samples, 0.0);
    let ap = context(true, &POOL_20, None);
    let (_, report) = decode(
        &mut decoder,
        &samples,
        &ap,
        DecodeBudget::until(Instant::now()),
    );
    assert!(
        !report
            .stages
            .iter()
            .any(|(l, ..)| l.starts_with("ap-retry")),
        "{:?}",
        report.stages
    );
}

// ---------------------------------------------------------------------------
// AC5: unlimited-budget identity against a baseline frozen on the parent.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct FrozenDecode {
    text: String,
    ap: u8,
    /// `{:?}` of the f32 SNR, so the exact bits round-trip.
    snr: String,
    /// `{:?}` of the f64 frequency offset.
    freq: String,
}

#[derive(Debug, Clone, PartialEq)]
struct FrozenWindow {
    label: String,
    source: String,
    source_sha256: String,
    ap_context: String,
    decodes: Vec<FrozenDecode>,
}

fn window_to_json(w: &FrozenWindow) -> serde_json::Value {
    serde_json::json!({
        "label": w.label,
        "source": w.source,
        "source_sha256": w.source_sha256,
        "ap_context": w.ap_context,
        "decodes": w.decodes.iter().map(|d| serde_json::json!({
            "text": d.text, "ap": d.ap, "snr": d.snr, "freq": d.freq,
        })).collect::<Vec<_>>(),
    })
}

fn str_field(v: &serde_json::Value, key: &str) -> String {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("baseline field {key} missing"))
        .to_string()
}

fn window_from_json(v: &serde_json::Value) -> FrozenWindow {
    FrozenWindow {
        label: str_field(v, "label"),
        source: str_field(v, "source"),
        source_sha256: str_field(v, "source_sha256"),
        ap_context: str_field(v, "ap_context"),
        decodes: v["decodes"]
            .as_array()
            .expect("decodes array")
            .iter()
            .map(|d| FrozenDecode {
                text: str_field(d, "text"),
                ap: d["ap"].as_u64().expect("ap") as u8,
                snr: str_field(d, "snr"),
                freq: str_field(d, "freq"),
            })
            .collect(),
    }
}

fn freeze(messages: &[DecodedMessage]) -> Vec<FrozenDecode> {
    let mut out: Vec<FrozenDecode> = messages
        .iter()
        .map(|m| FrozenDecode {
            text: m.text.clone(),
            ap: m.ap_level,
            snr: format!("{:?}", m.snr_db),
            freq: format!("{:?}", m.frequency_offset),
        })
        .collect();
    out.sort_by(|a, b| {
        a.text.cmp(&b.text).then_with(|| {
            let fa: f64 = a.freq.parse().unwrap_or(0.0);
            let fb: f64 = b.freq.parse().unwrap_or(0.0);
            fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    out
}

fn describe(ap: &ApContext) -> String {
    format!(
        "my_call={} recent=[{}] qso={}",
        ap.my_call.as_ref().map_or("-", |m| m.callsign.as_str()),
        ap.recent_calls
            .iter()
            .map(|r| r.callsign.as_str())
            .collect::<Vec<_>>()
            .join(","),
        ap.active_qso.as_ref().map_or("-".to_string(), |q| format!(
            "{}:{:?}",
            q.their_call, q.progress
        )),
    )
}

/// The recent pool the coordinator would build from `messages`: from-calls,
/// strongest SNR first, de-duplicated, at most 20.
fn pool_from(messages: &[DecodedMessage]) -> Vec<RecentCallAp> {
    let mut by_call: BTreeMap<String, f32> = BTreeMap::new();
    for m in messages {
        if let Some(call) = m.message.from_callsign.as_ref() {
            let e = by_call.entry(call.clone()).or_insert(f32::MIN);
            if m.snr_db > *e {
                *e = m.snr_db;
            }
        }
    }
    let mut ranked: Vec<(String, f32)> = by_call.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked
        .into_iter()
        .filter_map(|(c, snr)| RecentCallAp::new(&c, snr))
        .take(20)
        .collect()
}

fn run_identity_sequence() -> Vec<FrozenWindow> {
    let mut windows = Vec::new();

    // (a) Standard config, one long-lived decoder, pool from the previous
    // window's from-callsigns.
    let mut decoder = Ft8Decoder::new(standard_config()).expect("decoder");
    let mut recent: Vec<RecentCallAp> = Vec::new();
    for (i, path) in [JTDX, LIVE_NOW, JTDX, LIVE_NOW].iter().enumerate() {
        let samples = read_station_window(path);
        let ap = ApContext {
            my_call: Some(my_call()),
            recent_calls: recent.clone(),
            active_qso: None,
            active_qsos: vec![],
        };
        let (messages, _) = decode(&mut decoder, &samples, &ap, DecodeBudget::unlimited());
        windows.push(FrozenWindow {
            label: format!("standard-{i}"),
            source: path.to_string(),
            source_sha256: sha256_hex(&fixture(path)),
            ap_context: describe(&ap),
            decodes: freeze(&messages),
        });
        recent = pool_from(&messages);
    }

    // (b) default config, fresh decoder each time, on the burst signal.
    let audio = burst_signal();
    let recipe = "K1ABC W1AW RR73, global -28 dB, -24 dB over data tones 7..26";
    for (label, ap) in [
        ("burst-ap2", context(true, &["W1AW"], None)),
        ("burst-ap3", context(true, &[], Some("W1AW"))),
    ] {
        let mut decoder = Ft8Decoder::new(Ft8Config::default()).expect("decoder");
        let (messages, _) = decode(&mut decoder, &audio, &ap, DecodeBudget::unlimited());
        windows.push(FrozenWindow {
            label: label.to_string(),
            source: recipe.to_string(),
            source_sha256: "synthetic".to_string(),
            ap_context: describe(&ap),
            decodes: freeze(&messages),
        });
    }
    windows
}

fn baseline_path() -> String {
    format!(
        "{}/tests/fixtures/ap_retry_baseline.json",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// AC5: with an unlimited budget the native decodes match the baseline
/// frozen from the parent: texts and AP levels exactly, SNR and frequency
/// within 0.05 (bit-exactly under `PANCETTA_AP_RETRY_EXACT=1`).
#[test]
fn unlimited_ap_context_matches_frozen_baseline() {
    let windows = run_identity_sequence();

    // The baseline must exercise AP decodes.
    let level_in = |label: &str, level: u8| {
        windows.iter().find(|w| w.label == label).is_some_and(|w| {
            w.decodes
                .iter()
                .any(|d| d.text == "K1ABC W1AW RR73" && d.ap == level)
        })
    };
    assert!(level_in("burst-ap2", 2), "AP2 hit missing: {windows:#?}");
    assert!(level_in("burst-ap3", 3), "AP3 hit missing: {windows:#?}");

    if std::env::var("PANCETTA_BLESS_AP_RETRY_BASELINE").as_deref() == Ok("1") {
        let rev = std::env::var("PANCETTA_AP_RETRY_BASELINE_REV")
            .expect("blessing needs PANCETTA_AP_RETRY_BASELINE_REV=<parent sha>");
        assert_eq!(
            rev, AP_RETRY_BASELINE_REVISION,
            "the baseline is blessed only on the parent commit"
        );
        let baseline = serde_json::json!({
            "source_revision": rev,
            "arch": std::env::consts::ARCH,
            "windows": windows.iter().map(window_to_json).collect::<Vec<_>>(),
        });
        let json = serde_json::to_string_pretty(&baseline).expect("serialize") + "\n";
        std::fs::write(baseline_path(), json).expect("write baseline");
        return;
    }

    let text = std::fs::read_to_string(baseline_path()).expect("read ap_retry_baseline.json");
    let baseline: serde_json::Value = serde_json::from_str(&text).expect("parse baseline");
    assert_eq!(
        str_field(&baseline, "source_revision"),
        AP_RETRY_BASELINE_REVISION
    );
    let exact = std::env::var("PANCETTA_AP_RETRY_EXACT").as_deref() == Ok("1");
    let frozen: Vec<FrozenWindow> = baseline["windows"]
        .as_array()
        .expect("windows array")
        .iter()
        .map(window_from_json)
        .collect();

    assert_eq!(frozen.len(), windows.len());
    for (want, got) in frozen.iter().zip(&windows) {
        assert_eq!(want.label, got.label);
        assert_eq!(want.source_sha256, got.source_sha256, "{}", want.label);
        assert_eq!(want.ap_context, got.ap_context, "{}", want.label);
        let want_texts: Vec<(&str, u8)> = want
            .decodes
            .iter()
            .map(|d| (d.text.as_str(), d.ap))
            .collect();
        let got_texts: Vec<(&str, u8)> = got
            .decodes
            .iter()
            .map(|d| (d.text.as_str(), d.ap))
            .collect();
        assert_eq!(
            want_texts, got_texts,
            "texts/AP levels differ in {}",
            want.label
        );
        for (w, g) in want.decodes.iter().zip(&got.decodes) {
            if exact {
                assert_eq!(
                    (&w.snr, &w.freq),
                    (&g.snr, &g.freq),
                    "{} {}",
                    want.label,
                    w.text
                );
            } else {
                let ws: f64 = w.snr.parse().expect("snr");
                let gs: f64 = g.snr.parse().expect("snr");
                let wf: f64 = w.freq.parse().expect("freq");
                let gf: f64 = g.freq.parse().expect("freq");
                assert!(
                    (ws - gs).abs() <= 0.05,
                    "{} {}: snr {ws} vs {gs}",
                    want.label,
                    w.text
                );
                assert!(
                    (wf - gf).abs() <= 0.05,
                    "{} {}: freq {wf} vs {gf}",
                    want.label,
                    w.text
                );
            }
        }
    }
}
