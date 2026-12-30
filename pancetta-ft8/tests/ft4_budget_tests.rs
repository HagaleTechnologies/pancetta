//! PAN-591/PAN-600: the FT4 native decode pass and AP retries keep to the budget.
//!
//! Before PAN-591 the budget checks inside the 21-trial FFT timing sweep
//! applied to FT8 only, so every FT4 floor candidate whose coarse attempt
//! failed ran its whole sweep at every budget. These tests pin:
//!
//! - the unlimited-budget FT4 decode set (texts, AP levels, SNR, frequency,
//!   time offset) against a baseline frozen on the PARENT revision, at a
//!   1-thread and a 4-thread rayon pool, plus one FT8 entry and the FT8
//!   stage-label sequence (FT8 is unchanged, I22);
//! - an expired budget on FT4 runs zero sweep trials but still delivers
//!   the coarse decodes;
//! - each FT4 pass reports one `S1-sweep` row between `S1-floor` and
//!   `S2-rest`;
//! - PAN-600 expired AP budgets admit no BP retries, and unlimited budgets
//!   report the retry work and preserve the frozen AP decodes.
//!
//! FT4 audio is synthesised (no FT4 WAV fixture is committed): GFSK
//! signals from the production encoder and modulator, scaled to an SNR in
//! a 2500 Hz reference bandwidth, over Gaussian noise from a local
//! splitmix64 generator, in the station's 84,000-sample FT4 window.
//!
//! Bless the baseline on the parent revision only:
//!
//! ```text
//! PANCETTA_BLESS_FT4_BUDGET_BASELINE=1 PANCETTA_FT4_BUDGET_BASELINE_REV=$(git rev-parse HEAD) \
//!     cargo test -p pancetta-ft8 --test ft4_budget_tests
//! ```
//!
//! By default SNR, frequency and time offset compare within 0.05 so another
//! CPU's floating point does not fail CI; `PANCETTA_FT4_BUDGET_EXACT=1`
//! compares the 3-decimal strings exactly (run it on the blessing host).

use pancetta_ft8::{
    ApContext, DecodeBudget, DecodeBudgetReport, DecodedMessage, Ft8Config, Ft8Decoder, Ft8Encoder,
    Ft8Modulator, MyCallAp, Protocol, ProtocolParams, RecentCallAp, BASE_FREQUENCY, SAMPLE_RATE,
};
use std::time::Instant;

/// The station's FT4 decode window: 0.5 s lead plus the 6.5 s decode phase.
const FT4_SLOT_SAMPLES: usize = 84_000;
/// Signals start at this lead-in plus their dt.
const LEAD_SECS: f64 = 0.5;
/// FT8 fixture cut, the production FT8 shape used by the FT8 baselines.
const FT8_SAMPLES: usize = 151_680;
/// Default tolerance for SNR, frequency and time offset.
const TOLERANCE: f64 = 0.05;

const BASELINE_FILE: &str = "tests/fixtures/ft4_budget_baseline.json";

// ---------------------------------------------------------------------------
// Synthesis
// ---------------------------------------------------------------------------

/// splitmix64 with Box-Muller: a local, seeded generator so the audio does
/// not depend on the `rand` crate's API or version.
struct SplitMix(u64);

impl SplitMix {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    fn pick(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn gauss(&mut self) -> f64 {
        let u1 = self.unit().max(1e-300);
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

struct SignalSpec {
    text: String,
    freq_hz: f64,
    dt: f64,
    snr_db: f64,
}

fn random_call(rng: &mut SplitMix) -> String {
    const PREFIX: [&str; 6] = ["K", "W", "N", "AA", "KD", "WB"];
    let letters = |rng: &mut SplitMix| (b'A' + rng.pick(26) as u8) as char;
    format!(
        "{}{}{}{}{}",
        PREFIX[rng.pick(PREFIX.len())],
        rng.pick(10),
        letters(rng),
        letters(rng),
        letters(rng)
    )
}

fn random_grid(rng: &mut SplitMix) -> String {
    let field = |rng: &mut SplitMix| (b'A' + rng.pick(18) as u8) as char;
    format!(
        "{}{}{}{}",
        field(rng),
        field(rng),
        rng.pick(10),
        rng.pick(10)
    )
}

/// Signals spread across 300-2700 Hz with +/-20 Hz jitter, dt uniform in
/// +/-0.2 s, SNR uniform in `[snr_lo, snr_hi]`. With `to_call` the
/// messages are addressed to that callsign; otherwise they are CQs.
fn signal_specs(
    rng: &mut SplitMix,
    count: usize,
    snr_lo: f64,
    snr_hi: f64,
    to_call: Option<&str>,
) -> Vec<SignalSpec> {
    let span = 2400.0 / count as f64;
    (0..count)
        .map(|i| {
            let call = random_call(rng);
            let grid = random_grid(rng);
            let text = match to_call {
                Some(to) => format!("{to} {call} {grid}"),
                None => format!("CQ {call} {grid}"),
            };
            SignalSpec {
                text,
                freq_hz: 300.0 + (i as f64 + 0.5) * span + rng.range(-20.0, 20.0),
                dt: rng.range(-0.2, 0.2),
                snr_db: rng.range(snr_lo, snr_hi),
            }
        })
        .collect()
}

/// One FT4 slot: every signal scaled to its SNR (2500 Hz reference
/// bandwidth) over unit-variance Gaussian noise, then the whole slot
/// scaled to a comfortable audio level.
fn synth_ft4_slot(signals: &[SignalSpec], rng: &mut SplitMix) -> Vec<f32> {
    let params = ProtocolParams::ft4();
    let mut mix: Vec<f64> = (0..FT4_SLOT_SAMPLES).map(|_| rng.gauss()).collect();
    for s in signals {
        let mut encoder = Ft8Encoder::with_protocol(ProtocolParams::ft4());
        let symbols = encoder
            .encode_message_protocol(&s.text, None)
            .unwrap_or_else(|e| panic!("FT4-encode {:?}: {e}", s.text));
        let mut modulator = Ft8Modulator::new_default().expect("modulator");
        let wave = modulator
            .modulate_symbols_protocol(&symbols, s.freq_hz - BASE_FREQUENCY, &params)
            .expect("modulate");
        let p_sig = wave.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / wave.len() as f64;
        // Unit noise variance in 6000 Hz: P_target = (2500 / 6000) * 10^(snr/10).
        let p_target = (2500.0 / (SAMPLE_RATE as f64 / 2.0)) * 10f64.powf(s.snr_db / 10.0);
        let gain = (p_target / p_sig).sqrt();
        let start = ((LEAD_SECS + s.dt) * SAMPLE_RATE as f64).round() as usize;
        for (k, &x) in wave.iter().enumerate() {
            if let Some(slot) = mix.get_mut(start + k) {
                *slot += gain * x as f64;
            }
        }
    }
    mix.iter().map(|&x| (x * 0.05) as f32).collect()
}

struct Ft4Case {
    slots: Vec<Vec<f32>>,
    texts: Vec<Vec<String>>,
    ap: ApContext,
}

/// `ft4_cq`: 4 slots x 10 CQ signals at -20 ... -6 dB, default AP context.
/// `boost` raises the first `boost` signals of every slot to -4 dB.
fn ft4_cq_case(boost: usize) -> Ft4Case {
    let mut rng = SplitMix(20_261_224);
    let mut slots = Vec::new();
    let mut texts = Vec::new();
    for _ in 0..4 {
        let mut specs = signal_specs(&mut rng, 10, -20.0, -6.0, None);
        for s in specs.iter_mut().take(boost) {
            s.snr_db = -4.0;
        }
        texts.push(specs.iter().map(|s| s.text.clone()).collect());
        slots.push(synth_ft4_slot(&specs, &mut rng));
    }
    Ft4Case {
        slots,
        texts,
        ap: ApContext::default(),
    }
}

/// `ft4_ap`: 2 slots x 10 signals addressed to K1ABC at -20 ... -10 dB,
/// AP context holding my call K1ABC and 20 recent calls (the slot's
/// senders plus unrelated calls).
fn ft4_ap_case() -> Ft4Case {
    let mut rng = SplitMix(20_261_225);
    let mut slots = Vec::new();
    let mut texts = Vec::new();
    let mut senders = Vec::new();
    for _ in 0..2 {
        let specs = signal_specs(&mut rng, 10, -20.0, -10.0, Some("K1ABC"));
        senders.extend(
            specs
                .iter()
                .map(|s| s.text.split_whitespace().nth(1).unwrap().to_string()),
        );
        texts.push(specs.iter().map(|s| s.text.clone()).collect());
        slots.push(synth_ft4_slot(&specs, &mut rng));
    }
    let mut recent: Vec<RecentCallAp> = senders
        .iter()
        .take(10)
        .filter_map(|c| RecentCallAp::new(c, -15.0))
        .collect();
    while recent.len() < 20 {
        let call = random_call(&mut rng);
        if let Some(r) = RecentCallAp::new(&call, -15.0) {
            recent.push(r);
        }
    }
    let ap = ApContext {
        my_call: MyCallAp::new("K1ABC"),
        recent_calls: recent,
        ..ApContext::default()
    };
    Ft4Case { slots, texts, ap }
}

fn ft8_wsjt_samples() -> Vec<f32> {
    let path = format!(
        "{}/tests/fixtures/wav/wsjt/210703_133430.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    let reader = hound::WavReader::open(&path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    let mut samples: Vec<f32> = reader
        .into_samples::<i16>()
        .map(|s| s.unwrap() as f32 / 32768.0)
        .collect();
    samples.resize(FT8_SAMPLES, 0.0);
    samples
}

// ---------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------

fn decoder_for(protocol: Protocol) -> Ft8Decoder {
    Ft8Decoder::new(Ft8Config {
        protocol,
        max_decode_passes: 1,
        ..Ft8Config::default()
    })
    .expect("decoder")
}

fn decode_slot(
    protocol: Protocol,
    samples: &[f32],
    ap: &ApContext,
    budget: DecodeBudget,
) -> (Vec<DecodedMessage>, DecodeBudgetReport) {
    decoder_for(protocol)
        .decode_window_with_ap_scoped_partner_budgeted(samples, ap, None, None, budget)
        .expect("decode")
}

fn in_pool<T: Send>(threads: usize, f: impl FnOnce() -> T + Send) -> T {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("rayon pool")
        .install(f)
}

/// `slot|text|ap_level|snr|freq|dt`, sorted.
fn digest(slot: usize, msgs: &[DecodedMessage]) -> Vec<String> {
    let mut out: Vec<String> = msgs
        .iter()
        .map(|m| {
            format!(
                "{slot}|{}|{}|{:.3}|{:.3}|{:.3}",
                m.text, m.ap_level, m.snr_db, m.frequency_offset, m.time_offset
            )
        })
        .collect();
    out.sort();
    out
}

fn unlimited_digest(protocol: Protocol, slots: &[Vec<f32>], ap: &ApContext) -> Vec<String> {
    slots
        .iter()
        .enumerate()
        .flat_map(|(i, s)| {
            digest(
                i,
                &decode_slot(protocol, s, ap, DecodeBudget::unlimited()).0,
            )
        })
        .collect()
}

fn stage_labels(report: &DecodeBudgetReport) -> Vec<String> {
    report.stages.iter().map(|s| s.0.to_string()).collect()
}

fn row<'a>(report: &'a DecodeBudgetReport, label: &str) -> &'a (&'static str, u32, u32, u32) {
    report
        .stages
        .iter()
        .find(|s| s.0 == label)
        .unwrap_or_else(|| panic!("no {label} row: {:?}", report.stages))
}

/// Compare a digest against its baseline: texts, AP levels and slots
/// exactly; SNR, frequency and time offset within [`TOLERANCE`] unless
/// `PANCETTA_FT4_BUDGET_EXACT=1`.
fn assert_digest_matches(case: &str, threads: usize, actual: &[String], expected: &[String]) {
    let exact = std::env::var("PANCETTA_FT4_BUDGET_EXACT").as_deref() == Ok("1");
    if exact {
        assert_eq!(actual, expected, "{case} @ {threads} threads (exact)");
        return;
    }
    assert_eq!(
        actual.len(),
        expected.len(),
        "{case} @ {threads} threads: decode count\nactual: {actual:#?}\nexpected: {expected:#?}"
    );
    for (a, e) in actual.iter().zip(expected) {
        let af: Vec<&str> = a.split('|').collect();
        let ef: Vec<&str> = e.split('|').collect();
        assert_eq!(af.len(), 6, "{a}");
        assert_eq!(ef.len(), 6, "{e}");
        assert_eq!(af[..3], ef[..3], "{case} @ {threads}: slot/text/ap_level");
        for k in 3..6 {
            let x: f64 = af[k].parse().expect("number");
            let y: f64 = ef[k].parse().expect("number");
            assert!(
                (x - y).abs() <= TOLERANCE,
                "{case} @ {threads}: field {k} {x} vs {y} ({a} vs {e})"
            );
        }
    }
}

fn baseline_path() -> String {
    format!("{}/{}", env!("CARGO_MANIFEST_DIR"), BASELINE_FILE)
}

fn blessing() -> bool {
    std::env::var("PANCETTA_BLESS_FT4_BUDGET_BASELINE").as_deref() == Ok("1")
}

fn as_strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|s| s.as_str().expect("string").to_string())
        .collect()
}

fn ft8_labels_at(budget: DecodeBudget) -> Vec<String> {
    let samples = ft8_wsjt_samples();
    let (_, report) = decode_slot(Protocol::Ft8, &samples, &ApContext::default(), budget);
    stage_labels(&report)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// AC3/AC4 (ticket scenario 3): with an unlimited budget, FT4 decodes
/// (neutral and addressed AP contexts) and one FT8 recording match the
/// baseline frozen on the parent revision, at 1 and 4 rayon threads.
#[test]
fn unlimited_ft4_decodes_match_frozen_baseline() {
    let cq = ft4_cq_case(0);
    let ap = ft4_ap_case();
    let ft8 = vec![ft8_wsjt_samples()];
    let neutral = ApContext::default();
    let cases: [(&str, Protocol, &[Vec<f32>], &ApContext); 3] = [
        ("ft4_cq", Protocol::Ft4, &cq.slots, &cq.ap),
        ("ft4_ap", Protocol::Ft4, &ap.slots, &ap.ap),
        ("ft8_wsjt", Protocol::Ft8, &ft8, &neutral),
    ];

    if blessing() {
        let rev = std::env::var("PANCETTA_FT4_BUDGET_BASELINE_REV")
            .expect("bless needs PANCETTA_FT4_BUDGET_BASELINE_REV=<parent sha>");
        assert!(
            rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()),
            "PANCETTA_FT4_BUDGET_BASELINE_REV must be a 40-hex sha, got {rev:?}"
        );
        let mut entries = serde_json::Map::new();
        for (name, protocol, slots, ctx) in cases {
            let one = in_pool(1, || unlimited_digest(protocol, slots, ctx));
            let four = in_pool(4, || unlimited_digest(protocol, slots, ctx));
            assert_eq!(one, four, "{name}: 1 and 4 threads must agree to bless");
            eprintln!("bless {name}: {} decodes", one.len());
            entries.insert(name.to_string(), serde_json::json!(one));
        }
        // The baseline must exercise the paths PAN-591 changes.
        let cq_unlimited = entries["ft4_cq"].as_array().unwrap().len();
        let cq_expired: usize = cq
            .slots
            .iter()
            .map(|s| {
                decode_slot(
                    Protocol::Ft4,
                    s,
                    &cq.ap,
                    DecodeBudget::until(Instant::now()),
                )
                .0
                .len()
            })
            .sum();
        assert!(
            cq_unlimited > cq_expired,
            "ft4_cq must decode more unlimited ({cq_unlimited}) than expired ({cq_expired})"
        );
        let ap_decodes = as_strings(&entries["ft4_ap"]);
        assert!(
            ap_decodes
                .iter()
                .any(|d| d.split('|').nth(2).is_some_and(|l| l != "0")),
            "ft4_ap must hold at least one AP decode: {ap_decodes:#?}"
        );
        let json = serde_json::json!({
            "source_revision": rev,
            "note": "PAN-591: unlimited-budget decodes `slot|text|ap_level|snr|freq|dt`, blessed on the parent revision",
            "cases": entries,
            "ft8_stage_labels": {
                "expired": ft8_labels_at(DecodeBudget::until(Instant::now())),
                "unlimited": ft8_labels_at(DecodeBudget::unlimited()),
            },
        });
        std::fs::write(
            baseline_path(),
            serde_json::to_string_pretty(&json).unwrap() + "\n",
        )
        .expect("write baseline");
        return;
    }

    let baseline: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(baseline_path()).expect("read FT4 budget baseline"),
    )
    .expect("baseline JSON");
    let rev = baseline["source_revision"]
        .as_str()
        .expect("source_revision");
    assert!(
        rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()),
        "source_revision must be a 40-hex sha, got {rev:?}"
    );
    for (name, protocol, slots, ctx) in cases {
        let expected = as_strings(&baseline["cases"][name]);
        assert!(!expected.is_empty(), "{name}: empty baseline");
        for threads in [1, 4] {
            let actual = in_pool(threads, || unlimited_digest(protocol, slots, ctx));
            assert_digest_matches(name, threads, &actual, &expected);
        }
    }
}

/// AC4: an FT8 budget report keeps the parent's stage-label sequence at an
/// expired and an unlimited budget, with no `S1-sweep` row.
#[test]
fn ft8_report_rows_are_unchanged() {
    if blessing() {
        // Written by `unlimited_ft4_decodes_match_frozen_baseline`.
        return;
    }
    let baseline: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(baseline_path()).expect("read FT4 budget baseline"),
    )
    .expect("baseline JSON");
    for (key, budget) in [
        ("expired", DecodeBudget::until(Instant::now())),
        ("unlimited", DecodeBudget::unlimited()),
    ] {
        let labels = ft8_labels_at(budget);
        assert!(
            !labels.iter().any(|l| l == "S1-sweep"),
            "{key}: FT8 must not report S1-sweep: {labels:?}"
        );
        assert_eq!(
            labels,
            as_strings(&baseline["ft8_stage_labels"][key]),
            "{key}: FT8 stage labels changed"
        );
    }
}

/// AC1: on FT4 an already-expired budget runs zero FFT sweep trials, yet
/// every floor candidate keeps its coarse attempt, so the strong signals
/// in each slot are still delivered.
#[test]
fn ft4_expired_budget_keeps_coarse_decodes_and_runs_no_sweep() {
    let case = ft4_cq_case(3);
    for (slot, (samples, texts)) in case.slots.iter().zip(&case.texts).enumerate() {
        let (msgs, report) = decode_slot(
            Protocol::Ft4,
            samples,
            &case.ap,
            DecodeBudget::until(Instant::now()),
        );
        assert!(report.budget_exhausted, "slot {slot}: {:?}", report.stages);
        let fallback = row(&report, "fft-fallback");
        assert_eq!(
            fallback.2, 0,
            "slot {slot}: an expired budget must run no sweep trials: {:?}",
            report.stages
        );
        assert!(
            fallback.3 > 0,
            "slot {slot}: refused sweeps must be counted: {:?}",
            report.stages
        );
        for strong in texts.iter().take(3) {
            assert!(
                msgs.iter().any(|m| &m.text == strong),
                "slot {slot}: strong signal {strong:?} must be delivered, got {:?}",
                msgs.iter().map(|m| &m.text).collect::<Vec<_>>()
            );
        }
    }
}

/// AC7: each FT4 pass reports exactly one `S1-sweep` row, directly after
/// `S1-floor` and directly before `S2-rest`, with one `fft-fallback` row.
/// At an expired budget `S2-rest` is skipped whole (it adds no sweep
/// refusals), so `S1-sweep`'s refusal count equals the `fft-fallback`
/// row's.
#[test]
fn ft4_report_has_one_s1_sweep_row_between_floor_and_rest() {
    let case = ft4_cq_case(0);
    let samples = &case.slots[0];
    for (key, budget) in [
        ("expired", DecodeBudget::until(Instant::now())),
        ("unlimited", DecodeBudget::unlimited()),
    ] {
        let (_, report) = decode_slot(Protocol::Ft4, samples, &case.ap, budget);
        let labels = stage_labels(&report);
        assert_eq!(
            labels.iter().filter(|l| *l == "S1-sweep").count(),
            1,
            "{key}: {labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|l| *l == "fft-fallback").count(),
            1,
            "{key}: {labels:?}"
        );
        let at = labels.iter().position(|l| l == "S1-sweep").unwrap();
        assert!(at > 0, "{key}: {labels:?}");
        assert_eq!(labels[at - 1], "S1-floor", "{key}: {labels:?}");
        assert_eq!(
            labels.get(at + 1).map(String::as_str),
            Some("S2-rest"),
            "{key}: {labels:?}"
        );
        assert_eq!(
            &labels[..6],
            [
                "S1-floor",
                "S1-sweep",
                "S2-rest",
                "ap-retry",
                "ap-retry-work",
                "fft-fallback"
            ]
        );
        let sweep = row(&report, "S1-sweep");
        let fallback = row(&report, "fft-fallback");
        if key == "expired" {
            assert_eq!(row(&report, "S2-rest").1, 0, "{key}: S2-rest skipped whole");
            assert_eq!(
                sweep.3, fallback.3,
                "{key}: S1-sweep refusals must equal the pass's: {:?}",
                report.stages
            );
            assert!(sweep.3 > 0, "{key}: {:?}", report.stages);
        } else {
            assert_eq!(sweep.3, 0, "{key}: unlimited never refuses");
        }
    }
}

#[test]
fn ft4_expired_budget_runs_no_ap_retries() {
    let case = ft4_ap_case();
    for (slot, samples) in case.slots.iter().enumerate() {
        let (with_ap, report) = decode_slot(
            Protocol::Ft4,
            samples,
            &case.ap,
            DecodeBudget::until(Instant::now()),
        );
        assert_eq!(row(&report, "ap-retry-work").2, 0, "slot {slot}");
        assert_eq!(row(&report, "ap-retry-work").3, 0, "slot {slot}");
        assert!(row(&report, "ap-retry").3 > 0, "slot {slot}");
        assert!(report.budget_exhausted);
        let (without_ap, _) = decode_slot(
            Protocol::Ft4,
            samples,
            &ApContext::default(),
            DecodeBudget::until(Instant::now()),
        );
        let mut a: Vec<_> = with_ap.iter().map(|m| m.text.as_str()).collect();
        let mut b: Vec<_> = without_ap.iter().map(|m| m.text.as_str()).collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b, "slot {slot}");
    }
}

#[test]
fn ft4_ap_retry_rows_count_the_retries() {
    let case = ft4_ap_case();
    let mut total_decodes = 0;
    for (slot, samples) in case.slots.iter().enumerate() {
        let (_, report) = decode_slot(Protocol::Ft4, samples, &case.ap, DecodeBudget::unlimited());
        let labels = stage_labels(&report);
        assert_eq!(labels.iter().filter(|l| *l == "ap-retry").count(), 1);
        assert_eq!(labels.iter().filter(|l| *l == "ap-retry-work").count(), 1);
        let at = labels.iter().position(|l| l == "ap-retry").unwrap();
        assert!(matches!(labels[at - 1].as_str(), "S2-rest" | "S1-sweep"));
        assert_eq!(labels[at + 1], "ap-retry-work");
        assert_eq!(labels[at + 2], "fft-fallback");
        let retries = row(&report, "ap-retry");
        let work = row(&report, "ap-retry-work");
        assert_eq!(retries.3, 0, "slot {slot}");
        assert!(work.2 > 0, "slot {slot}");
        assert!(
            42 * (work.2 - retries.2) <= work.3 && work.3 <= 42 * work.2,
            "slot {slot}: {:?}",
            report.stages
        );
        total_decodes += retries.2;
    }
    assert!(total_decodes >= 1);
    let neutral = ft4_cq_case(0);
    for budget in [
        DecodeBudget::until(Instant::now()),
        DecodeBudget::unlimited(),
    ] {
        let (_, report) = decode_slot(Protocol::Ft4, &neutral.slots[0], &neutral.ap, budget);
        assert_eq!(
            (
                row(&report, "ap-retry").1,
                row(&report, "ap-retry").2,
                row(&report, "ap-retry").3
            ),
            (0, 0, 0)
        );
        assert_eq!(
            (
                row(&report, "ap-retry-work").2,
                row(&report, "ap-retry-work").3
            ),
            (0, 0)
        );
    }
}
