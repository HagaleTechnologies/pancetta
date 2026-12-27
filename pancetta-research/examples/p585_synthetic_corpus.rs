//! p585_synthetic_corpus — PAN-585 synthetic corpus generator (local-only).
//!
//! Writes a deterministic corpus of synthetic FT8 or FT4 slots for refitting
//! the BP early-stop checkpoint ladder (`scripts/bp_early_stop_refit.py`):
//! one 12 kHz mono 16-bit WAV per slot (`slot_000.wav`, `slot_001.wav`, ...)
//! at full slot length (FT8 180,000 samples, FT4 84,000 samples) and a
//! `truth.tsv` with header `slot\tmessage\tsnr_db`, one row per signal,
//! where `slot` is the WAV file stem (`slot_000`).
//!
//! Synthesis follows `ft4_budget_probe.rs` exactly: the same SplitMix
//! generator, `CQ <call> <grid>` messages, encoder and modulator calls,
//! unit-variance AWGN with the signal scaled to the drawn SNR in a 2500 Hz
//! reference bandwidth, audio offsets on an even grid across 300-2700 Hz
//! with a random jitter that never lets two signals overlap, and a random
//! time offset of +/-0.2 s around the protocol's lead (0.5 s FT8, 0.3 s FT4).
//! The output depends only on the flags, so the same `--seed` always writes
//! byte-identical files.
//!
//! Flags:
//!   --protocol ft8|ft4   protocol (default ft8)
//!   --slots N            slot count (default 40)
//!   --per-slot N         signals per slot (default 14)
//!   --snr-min DB         lowest SNR, dB in 2500 Hz (default -24)
//!   --snr-max DB         highest SNR (default -10)
//!   --seed N             synthesis seed (default 20261226)
//!   --out DIR            output directory (required; created if missing)
//!
//! Example:
//!   cargo run --release -p pancetta-research --example p585_synthetic_corpus -- \
//!     --protocol ft8 --slots 40 --per-slot 14 --snr-min -24 --snr-max -10 \
//!     --seed 20261226 --out /tmp/p585/synthA

use anyhow::{bail, Context, Result};
use pancetta_ft8::{Ft8Encoder, Ft8Modulator, ProtocolParams, BASE_FREQUENCY, SAMPLE_RATE};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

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

struct Args {
    ft8: bool,
    slots: usize,
    per_slot: usize,
    snr_min: f64,
    snr_max: f64,
    seed: u64,
    out: PathBuf,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        ft8: true,
        slots: 40,
        per_slot: 14,
        snr_min: -24.0,
        snr_max: -10.0,
        seed: 20_261_226,
        out: PathBuf::new(),
    };
    let mut out = None;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().with_context(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--protocol" => {
                args.ft8 = match value()?.to_ascii_lowercase().as_str() {
                    "ft8" => true,
                    "ft4" => false,
                    other => bail!("--protocol must be ft8 or ft4, got {other}"),
                }
            }
            "--slots" => args.slots = value()?.parse().context("--slots")?,
            "--per-slot" => args.per_slot = value()?.parse().context("--per-slot")?,
            "--snr-min" => args.snr_min = value()?.parse().context("--snr-min")?,
            "--snr-max" => args.snr_max = value()?.parse().context("--snr-max")?,
            "--seed" => args.seed = value()?.parse().context("--seed")?,
            "--out" => out = Some(PathBuf::from(value()?)),
            "-h" | "--help" => {
                println!(
                    "usage: p585_synthetic_corpus --protocol ft8|ft4 --slots N --per-slot N \
                     --snr-min DB --snr-max DB --seed N --out DIR"
                );
                std::process::exit(0);
            }
            other => bail!("unknown flag {other}"),
        }
    }
    args.out = out.context("--out DIR is required")?;
    if args.per_slot == 0 {
        bail!("--per-slot must be at least 1");
    }
    if args.snr_max < args.snr_min {
        bail!("--snr-max must not be below --snr-min");
    }
    Ok(args)
}

fn write_wav(path: &Path, samples: &[f32]) -> Result<()> {
    let mut w = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .with_context(|| format!("create {}", path.display()))?;
    for &s in samples {
        let v = (s as f64 * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        w.write_sample(v)?;
    }
    w.finalize()?;
    Ok(())
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let params = if args.ft8 {
        ProtocolParams::ft8()
    } else {
        ProtocolParams::ft4()
    };
    let slot_len: usize = if args.ft8 { 180_000 } else { 84_000 };
    let lead = if args.ft8 { 0.5 } else { 0.3 };
    // Occupied bandwidth: 8 tones x 6.25 Hz (FT8), 4 tones x 20.833 Hz (FT4).
    let bandwidth = if args.ft8 { 50.0 } else { 83.4 };
    let span = 2400.0 / args.per_slot as f64;
    if span <= bandwidth + 2.0 {
        bail!(
            "--per-slot {} leaves {span:.1} Hz per signal, not enough for {bandwidth} Hz \
             signals without overlap",
            args.per_slot
        );
    }
    // Jitter as ft4_budget_probe (+/-20 Hz), narrowed so neighbours never overlap.
    let jitter = 20.0f64.min((span - bandwidth - 2.0) / 2.0);

    std::fs::create_dir_all(&args.out).with_context(|| format!("create {}", args.out.display()))?;
    let truth_path = args.out.join("truth.tsv");
    let mut truth = std::io::BufWriter::new(
        std::fs::File::create(&truth_path)
            .with_context(|| format!("create {}", truth_path.display()))?,
    );
    writeln!(truth, "slot\tmessage\tsnr_db")?;

    let mut rng = SplitMix(args.seed);
    let mut rows = 0usize;
    for s in 0..args.slots {
        let stem = format!("slot_{s:03}");
        let mut mix: Vec<f64> = (0..slot_len).map(|_| rng.gauss()).collect();
        let mut calls = BTreeSet::new();
        for i in 0..args.per_slot {
            let mut call = random_call(&mut rng);
            while !calls.insert(call.clone()) {
                call = random_call(&mut rng);
            }
            let grid = random_grid(&mut rng);
            let text = format!("CQ {call} {grid}");
            let freq = 300.0 + (i as f64 + 0.5) * span + rng.range(-jitter, jitter);
            let dt = rng.range(-0.2, 0.2);
            let snr = rng.range(args.snr_min, args.snr_max);
            let mut enc = Ft8Encoder::with_protocol(params.clone());
            let symbols = enc
                .encode_message_protocol(&text, None)
                .with_context(|| format!("encode {text:?}"))?;
            let mut m = Ft8Modulator::new_default().context("modulator")?;
            let wave = m
                .modulate_symbols_protocol(&symbols, freq - BASE_FREQUENCY, &params)
                .with_context(|| format!("modulate {text:?}"))?;
            let p_sig = wave.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / wave.len() as f64;
            let p_target = (2500.0 / (SAMPLE_RATE as f64 / 2.0)) * 10f64.powf(snr / 10.0);
            let gain = (p_target / p_sig).sqrt();
            let start = ((lead + dt) * SAMPLE_RATE as f64).round() as usize;
            for (k, &x) in wave.iter().enumerate() {
                if let Some(v) = mix.get_mut(start + k) {
                    *v += gain * x as f64;
                }
            }
            writeln!(truth, "{stem}\t{text}\t{snr:.1}")?;
            rows += 1;
        }
        let samples: Vec<f32> = mix.iter().map(|&x| (x * 0.05) as f32).collect();
        write_wav(&args.out.join(format!("{stem}.wav")), &samples)?;
    }
    truth.flush()?;
    println!(
        "protocol={} slots={} per_slot={} snr={}..{} seed={} slot_len={} truth_rows={} out={}",
        if args.ft8 { "ft8" } else { "ft4" },
        args.slots,
        args.per_slot,
        args.snr_min,
        args.snr_max,
        args.seed,
        slot_len,
        rows,
        args.out.display()
    );
    Ok(())
}
