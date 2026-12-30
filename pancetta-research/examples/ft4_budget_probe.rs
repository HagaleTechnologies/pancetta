//! ft4_budget_probe — PAN-591 evidence probe (local-only).
//!
//! Decodes FT4 (or FT8) slots through the production budgeted entry point
//! `decode_window_with_ap_scoped_partner_budgeted` at a list of decode
//! budgets and prints, per budget: mean and p95 native-pass wall time,
//! native decode count, `ap_decodes` (native AP-level > 0), FFT sweep trials (the `fft-fallback` row), summed
//! sweep worker ms, a digest of every `text|snr|freq|dt`, and with
//! `MERGE_REF=1` the delivered count (reference texts united with native
//! texts) and how many texts native adds over the reference. The union
//! approximates the station's `merge_ft8lib_first` plus
//! `drop_unresolved_hash_twins`.
//!
//! Slots are synthetic by default (seeded, every true text known), or
//! every 12 kHz mono WAV under `CORPUS`.
//!
//! Environment:
//!   PROTO       ft4 (default) or ft8
//!   SLOTS       synthetic slot count (default 6)
//!   SIGNALS     signals per synthetic slot (default 8)
//!   SNR_LO      lowest SNR, dB in 2500 Hz (default -16)
//!   SNR_HI      highest SNR (default -4)
//!   SEED        synthesis seed (default 20261224)
//!   SLOT_LEN    samples per slot (default 84000 FT4, 180000 FT8)
//!   BUDGETS     comma list of ms; 0 = unlimited (default 1,250,800,0)
//!   AP          recent-call count; setting it adds my call K1ABC
//!   TO_MY       1 = synthetic messages addressed to K1ABC (else CQ)
//!   MY_EVERY    every n-th synthetic message addressed to K1ABC (default 0)
//!   MERGE_REF   1 = also run the ft8_lib reference decoder and merge
//!   PRINT_TEXTS 1 = print every native text per slot and budget
//!   PRINT_STAGES 1 = print native elapsed nanoseconds and stage rows per slot and budget
//!   CORPUS      directory of WAVs (walked recursively, sorted)
//!   EVERY_NTH   keep every n-th corpus file (default 1)
//!
//! Example (the ticket's 60-slot sample on a Pi 5):
//!   CORPUS=/Volumes/data/pancetta-corpus/ft4/20m_20261220_15 EVERY_NTH=8 \
//!   MERGE_REF=1 BUDGETS=1,250,800,0 RAYON_NUM_THREADS=4 \
//!   cargo run --release -p pancetta-research --example ft4_budget_probe

use pancetta_ft8::ft8_lib_ffi::{ft8lib_decode_audio_protocol, ftx_protocol_t};
use pancetta_ft8::{
    ApContext, DecodeBudget, Ft8Config, Ft8Decoder, Ft8Encoder, Ft8Modulator, MyCallAp, Protocol,
    ProtocolParams, RecentCallAp, BASE_FREQUENCY, SAMPLE_RATE,
};
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct SplitMix(u64);

impl SplitMix {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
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

fn env_or<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn flag(key: &str) -> bool {
    std::env::var(key).as_deref() == Ok("1")
}

fn random_call(rng: &mut SplitMix) -> String {
    const PREFIX: [&str; 6] = ["K", "W", "N", "AA", "KD", "WB"];
    let l = |rng: &mut SplitMix| (b'A' + rng.pick(26) as u8) as char;
    format!(
        "{}{}{}{}{}",
        PREFIX[rng.pick(PREFIX.len())],
        rng.pick(10),
        l(rng),
        l(rng),
        l(rng)
    )
}

fn random_grid(rng: &mut SplitMix) -> String {
    let f = |rng: &mut SplitMix| (b'A' + rng.pick(18) as u8) as char;
    format!("{}{}{}{}", f(rng), f(rng), rng.pick(10), rng.pick(10))
}

struct Slot {
    name: String,
    samples: Vec<f32>,
    truth: Vec<String>,
}

fn synth_slots(params: &ProtocolParams, slot_len: usize, lead: f64) -> (Vec<Slot>, Vec<String>) {
    let slots: usize = env_or("SLOTS", 6);
    let signals: usize = env_or("SIGNALS", 8);
    let snr_lo: f64 = env_or("SNR_LO", -16.0);
    let snr_hi: f64 = env_or("SNR_HI", -4.0);
    let to_my = flag("TO_MY");
    let my_every: usize = env_or("MY_EVERY", 0);
    let mut rng = SplitMix(env_or("SEED", 20_261_224u64));
    let mut senders = Vec::new();
    let mut out = Vec::new();
    for s in 0..slots {
        let mut mix: Vec<f64> = (0..slot_len).map(|_| rng.gauss()).collect();
        let mut truth = Vec::new();
        let span = 2400.0 / signals as f64;
        for i in 0..signals {
            let call = random_call(&mut rng);
            let grid = random_grid(&mut rng);
            let text = if to_my || (my_every > 0 && i % my_every == 0) {
                format!("K1ABC {call} {grid}")
            } else {
                format!("CQ {call} {grid}")
            };
            senders.push(call);
            let freq = 300.0 + (i as f64 + 0.5) * span + rng.range(-20.0, 20.0);
            let dt = rng.range(-0.2, 0.2);
            let snr = rng.range(snr_lo, snr_hi);
            let mut enc = Ft8Encoder::with_protocol(params.clone());
            let symbols = enc.encode_message_protocol(&text, None).expect("encode");
            let mut m = Ft8Modulator::new_default().expect("modulator");
            let wave = m
                .modulate_symbols_protocol(&symbols, freq - BASE_FREQUENCY, params)
                .expect("modulate");
            let p_sig = wave.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / wave.len() as f64;
            let p_target = (2500.0 / (SAMPLE_RATE as f64 / 2.0)) * 10f64.powf(snr / 10.0);
            let gain = (p_target / p_sig).sqrt();
            let start = ((lead + dt) * SAMPLE_RATE as f64).round() as usize;
            for (k, &x) in wave.iter().enumerate() {
                if let Some(v) = mix.get_mut(start + k) {
                    *v += gain * x as f64;
                }
            }
            truth.push(text);
        }
        out.push(Slot {
            name: format!("synth{s}"),
            samples: mix.iter().map(|&x| (x * 0.05) as f32).collect(),
            truth,
        });
    }
    (out, senders)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
            out.push(p);
        }
    }
}

fn corpus_slots(dir: &str, slot_len: usize) -> Vec<Slot> {
    let every: usize = env_or("EVERY_NTH", 1usize).max(1);
    let mut files = Vec::new();
    walk(Path::new(dir), &mut files);
    files
        .into_iter()
        .step_by(every)
        .filter_map(|p| {
            let reader = hound::WavReader::open(&p).ok()?;
            let spec = reader.spec();
            if spec.channels != 1 || spec.sample_rate != SAMPLE_RATE {
                eprintln!("skip {} (not 12 kHz mono)", p.display());
                return None;
            }
            let mut samples: Vec<f32> = reader
                .into_samples::<i16>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / 32768.0)
                .collect();
            samples.resize(slot_len, 0.0);
            Some(Slot {
                name: p.display().to_string(),
                samples,
                truth: Vec::new(),
            })
        })
        .collect()
}

fn main() {
    let ft8 = std::env::var("PROTO").as_deref() == Ok("ft8");
    let (protocol, params, ftx) = if ft8 {
        (
            Protocol::Ft8,
            ProtocolParams::ft8(),
            ftx_protocol_t::FTX_PROTOCOL_FT8,
        )
    } else {
        (
            Protocol::Ft4,
            ProtocolParams::ft4(),
            ftx_protocol_t::FTX_PROTOCOL_FT4,
        )
    };
    let slot_len: usize = env_or("SLOT_LEN", if ft8 { 180_000 } else { 84_000 });
    let lead = if ft8 { 0.5 } else { 0.3 };
    let (slots, senders) = match std::env::var("CORPUS") {
        Ok(dir) => (corpus_slots(&dir, slot_len), Vec::new()),
        Err(_) => synth_slots(&params, slot_len, lead),
    };
    let mut ap = ApContext::default();
    if let Ok(n) = std::env::var("AP").map(|v| v.parse::<usize>().unwrap_or(0)) {
        ap.my_call = MyCallAp::new("K1ABC");
        let mut rng = SplitMix(7);
        let mut calls: Vec<String> = senders.iter().take(n / 2).cloned().collect();
        while calls.len() < n {
            calls.push(random_call(&mut rng));
        }
        ap.recent_calls = calls
            .iter()
            .filter_map(|c| RecentCallAp::new(c, -15.0))
            .collect();
    }
    let budgets: Vec<u64> = std::env::var("BUDGETS")
        .unwrap_or_else(|_| "1,250,800,0".into())
        .split(',')
        .filter_map(|b| b.trim().parse().ok())
        .collect();
    let merge_ref = flag("MERGE_REF");
    let print_texts = flag("PRINT_TEXTS");
    let print_stages = flag("PRINT_STAGES");

    println!(
        "proto={} slots={} slot_len={} threads={} ap={} merge_ref={}",
        if ft8 { "ft8" } else { "ft4" },
        slots.len(),
        slot_len,
        rayon::current_num_threads(),
        ap.recent_calls.len(),
        merge_ref
    );

    let reference: Vec<BTreeSet<String>> = if merge_ref {
        slots
            .iter()
            .map(|s| {
                ft8lib_decode_audio_protocol(&s.samples, ftx)
                    .into_iter()
                    .map(|r| r.0.trim().to_string())
                    .collect()
            })
            .collect()
    } else {
        Vec::new()
    };
    if merge_ref {
        let n: usize = reference.iter().map(BTreeSet::len).sum();
        println!("reference texts={n}");
    }

    for &budget_ms in &budgets {
        let mut times = Vec::new();
        let mut decodes = 0usize;
        let mut ap_decodes = 0usize;
        let mut trials = 0u64;
        let mut sweep_ms = 0u64;
        let mut delivered = 0usize;
        let mut added = 0usize;
        let mut digest_lines = Vec::new();
        for (i, slot) in slots.iter().enumerate() {
            let mut decoder = Ft8Decoder::new(Ft8Config {
                protocol,
                max_decode_passes: 1,
                ..Ft8Config::default()
            })
            .expect("decoder");
            let budget = if budget_ms == 0 {
                DecodeBudget::unlimited()
            } else {
                DecodeBudget::until(Instant::now() + Duration::from_millis(budget_ms))
            };
            let start = Instant::now();
            let (msgs, report) = decoder
                .decode_window_with_ap_scoped_partner_budgeted(
                    &slot.samples,
                    &ap,
                    None,
                    None,
                    budget,
                )
                .expect("decode");
            let native_elapsed = start.elapsed();
            times.push(native_elapsed.as_secs_f64() * 1000.0);
            decodes += msgs.len();
            ap_decodes += msgs.iter().filter(|m| m.ap_level > 0).count();
            for st in &report.stages {
                if st.0 == "fft-fallback" {
                    trials += st.2 as u64;
                    sweep_ms += st.1 as u64;
                }
            }
            if print_stages {
                println!(
                    "  slot budget_ms={budget_ms} native_ns={} name={:?} stages={:?}",
                    native_elapsed.as_nanos(),
                    slot.name,
                    report.stages
                );
            }
            let native: BTreeSet<String> = msgs.iter().map(|m| m.text.trim().to_string()).collect();
            for m in &msgs {
                digest_lines.push(format!(
                    "{i}|{}|{:.3}|{:.3}|{:.3}",
                    m.text, m.snr_db, m.frequency_offset, m.time_offset
                ));
            }
            if merge_ref {
                let union: BTreeSet<&String> = reference[i].iter().chain(native.iter()).collect();
                delivered += union.len();
                added += native.difference(&reference[i]).count();
            }
            if print_texts {
                for t in &native {
                    let truth = if slot.truth.is_empty() {
                        "?"
                    } else if slot.truth.contains(t) {
                        "true"
                    } else {
                        "false"
                    };
                    let src = if merge_ref && reference[i].contains(t) {
                        "ref+native"
                    } else {
                        "native"
                    };
                    println!("  text {budget_ms} {} {t:?} {src} {truth}", slot.name);
                }
            }
        }
        digest_lines.sort();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        digest_lines.hash(&mut h);
        let mut sorted = times.clone();
        sorted.sort_by(f64::total_cmp);
        let mean = times.iter().sum::<f64>() / times.len().max(1) as f64;
        let p95 = sorted
            .get(((sorted.len() as f64 * 0.95).ceil() as usize).saturating_sub(1))
            .copied()
            .unwrap_or(0.0);
        let max = sorted.last().copied().unwrap_or(0.0);
        print!(
            "budget={budget_ms} mean_ms={mean:.0} p95_ms={p95:.0} max_ms={max:.0} decodes={decodes} ap_decodes={ap_decodes} \
             sweep_trials={trials} sweep_cpu_ms={sweep_ms} digest={:016x}",
            h.finish()
        );
        if merge_ref {
            print!(" delivered={delivered} native_added={added}");
        }
        println!();
    }
}
