//! PAN-582: the local decoder cost gate's collector example.
//!
//! Two forms:
//!
//! * flag mode — the collector `opt_gate.py run` drives: one invocation
//!   decodes the whole corpus once per budget through the production
//!   window path and writes one JSON result file (schema 1);
//! * the legacy positional form from the 2026-12-23 optimization profile
//!   (`<wav-dir> <prod|native|ref> <budget-ms> <repeat> [out.tsv]`),
//!   which prints per-window, `SUMMARY` and `STAGE` lines and writes the
//!   4-column TSV, taking its thread count from `RAYON_NUM_THREADS`.
//!
//! PAN-533 adds two opt-in flags to flag mode: `--station-preset` builds
//! both decoders from a station decoder preset (`presets.rs`), and
//! `--candidates` adds an untimed candidate pass (`candidates.rs`) that
//! `scripts/live_recall.py` reads to split recall misses by stage.
//!
//! PAN-585 adds `--bp-early-stop on|off` (the LDPC early-stop kill switch,
//! native decoder only, recorded in the run's config identity) and the
//! `PANCETTA_BP_PROBE_OUT` environment variable, which opens the
//! `decode-counters` BP trajectory probe at that path for the whole run.
//! Built with `--cfg opt_profile_pre_pan585` (as `opt_gate.py run --base`
//! does for a base whose library predates PAN-585), the collector leaves
//! out every PAN-585 library item: the switch is ignored and recorded as
//! `null`, the probe is refused and `bp_failed_iterations` is `null`.
//!
//! Internal tooling only: local runs, never in required CI.

// `opt_profile_pre_pan585` is set only by `opt_gate.py run --base` (see
// above); no manifest declares it, because a base's manifest cannot.
#![allow(unexpected_cfgs)]

mod args;
mod candidates;
mod corpus;
mod cost;
mod counters;
mod presets;
mod results;
mod window;

use std::io::Write;
use std::path::{Path, PathBuf};

use pancetta_ft8::{Ft8Config, Ft8Decoder, Protocol};
use serde_json::json;

use args::{Args, Cli, WindowSpec};

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cli = match args::parse(&argv) {
        Ok(cli) => cli,
        Err(e) => {
            eprintln!("opt_profile: {e}");
            std::process::exit(2);
        }
    };
    // PAN-585: open the BP trajectory probe once, before any decode.
    let probe_open = match counters::enable_probe_from_env() {
        Ok(Some(path)) => {
            eprintln!(
                "opt_profile: BP probe writing to {} ({})",
                path.display(),
                counters::BP_PROBE_ENV
            );
            true
        }
        Ok(None) => false,
        Err(e) => die2(e),
    };
    match cli {
        Cli::Flags(a) => run_collector(a),
        Cli::Legacy(l) => run_legacy(l),
    }
    // Close the probe explicitly on the success path. A probe write that
    // failed during the run fails the run: the probe file is incomplete.
    if probe_open {
        match counters::disable_probe() {
            Ok(runs) => eprintln!("opt_profile: BP probe complete, {runs} runs"),
            Err(e) => {
                eprintln!("opt_profile: {e}");
                std::process::exit(1);
            }
        }
    }
}

fn die2(msg: String) -> ! {
    eprintln!("opt_profile: {msg}");
    std::process::exit(2);
}

fn build_native_decoder(config: &Ft8Config) -> Ft8Decoder {
    Ft8Decoder::new(config.clone())
        .unwrap_or_else(|e| die2(format!("cannot build the native decoder: {e}")))
}

fn run_collector(a: Args) {
    args::check_reference_decoder(pancetta_ft8::ft8lib_is_available())
        .unwrap_or_else(|e| die2(e.0));
    args::check_ft4_corpus(a.protocol, a.corpus.as_deref()).unwrap_or_else(|e| die2(e.0));

    // Open the instruction counter and self-test it BEFORE the rayon pool
    // exists: the counter is inherited by threads created after the open.
    let instructions = cost::InstructionsState::open_and_self_test();
    match instructions.self_test_instructions() {
        Some(count) => {
            eprintln!("opt_profile: instruction counter self-test: {count} instructions")
        }
        None => eprintln!(
            "opt_profile: instructions unavailable: {}",
            instructions.reason().unwrap_or("unknown")
        ),
    }

    rayon::ThreadPoolBuilder::new()
        .num_threads(a.threads)
        .build_global()
        .unwrap_or_else(|e| die2(format!("cannot build the rayon pool: {e}")));

    let root: PathBuf = a
        .corpus
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(corpus::default_corpus_dir);
    let recordings = corpus::load_corpus(&root).unwrap_or_else(|e| die2(e));

    let ldpc_iterations = a
        .ldpc_iterations
        .unwrap_or_else(|| Ft8Config::default().ldpc_iterations);
    // PAN-533: both decoders come from the same preset config; only the
    // native decoder takes --ldpc-iterations, as before, and (PAN-585)
    // --bp-early-stop.
    let preset = a.station_preset.as_deref().map(|name| {
        presets::find_preset(name)
            .unwrap_or_else(|| die2(format!("unknown station preset {name:?}")))
    });
    let native_config = presets::config_for(
        preset.as_ref(),
        a.protocol,
        ldpc_iterations,
        a.bp_early_stop,
    );
    let reference_config = presets::config_for(
        preset.as_ref(),
        a.protocol,
        Ft8Config::default().ldpc_iterations,
        presets::default_bp_early_stop(),
    );
    let host = host_json(&a, &instructions);

    // One untimed warmup decode of the first window with throwaway
    // decoders, so first-window page faults and lazy allocations do not
    // land in the first measured window.
    {
        let mut warm_native = build_native_decoder(&native_config);
        let samples = window_samples_of(&recordings[0], a.window, a.protocol);
        let _ = window::decode_one_window(
            &mut warm_native,
            &reference_config,
            a.mode,
            &recordings[0].rel_path,
            &recordings[0].samples[..samples],
            0,
            &instructions,
        );
    }

    let mut passes = Vec::with_capacity(a.budgets_ms.len());
    for &budget_ms in &a.budgets_ms {
        let mut native = build_native_decoder(&native_config);
        counters::reset();
        let mut records = Vec::with_capacity(recordings.len());
        for recording in &recordings {
            let samples = window_samples_of(recording, a.window, a.protocol);
            let record = window::decode_one_window(
                &mut native,
                &reference_config,
                a.mode,
                &recording.rel_path,
                &recording.samples[..samples],
                budget_ms,
                &instructions,
            );
            eprintln!(
                "opt_profile: {budget_ms:>4} ms  {path}  ref={r} native={n} delivered={d} cpu={cpu:.0} ms",
                path = record.path,
                r = record.reference.len(),
                n = record.native.len(),
                d = record.delivered.len(),
                cpu = record.cpu_ms,
            );
            records.push(record);
        }
        passes.push(results::build_pass_json(
            budget_ms,
            &records,
            counters::snapshot_json(),
        ));
    }

    // PAN-533: the untimed candidate pass, after every budget pass so it
    // touches no cost field.
    let candidates_json = if a.candidates {
        eprintln!("opt_profile: candidate pass (unlimited, untimed)");
        let entries = candidates::candidate_pass(&recordings, a.window, &native_config)
            .unwrap_or_else(|e| die2(e));
        Some(candidates::candidates_json(&entries))
    } else {
        None
    };

    let recordings_json = json!(recordings
        .iter()
        .map(|r| {
            json!({
                "path": r.rel_path,
                "sha256": r.sha256,
                "samples": r.samples.len(),
                "decoded_samples": window_samples_of(r, a.window, a.protocol),
            })
        })
        .collect::<Vec<_>>());
    let revision = a.revision.clone().unwrap_or_else(git_revision);
    let collector_id = a
        .collector_id
        .clone()
        .unwrap_or_else(|| "adhoc".to_string());
    let mut run = results::build_run_json(
        &a.label,
        &revision,
        &collector_id,
        host,
        a.protocol,
        a.mode,
        a.window,
        &a.budgets_ms,
        ldpc_iterations,
        recordings_json,
        &passes,
        results::LiveRecallFields {
            station_preset: preset.as_ref(),
            candidates: candidates_json,
        },
    );
    // PAN-585: the early-stop switch is part of the config identity, next
    // to ldpc_iterations (opt_gate.py lets it differ only between sides).
    // `null` when the library predates PAN-585 and has no rule.
    run["config"]["bp_early_stop"] = json!(presets::library_bp_early_stop(a.bp_early_stop));

    let text =
        serde_json::to_string_pretty(&run).unwrap_or_else(|e| die2(format!("serialize: {e}")));
    match &a.json {
        Some(path) => {
            std::fs::write(path, &text)
                .unwrap_or_else(|e| die2(format!("cannot write {path}: {e}")));
            eprintln!("opt_profile: wrote {} bytes to {path}", text.len());
        }
        None => println!("{text}"),
    }
}

fn window_samples_of(recording: &corpus::Recording, spec: WindowSpec, protocol: Protocol) -> usize {
    corpus::decoded_samples(spec, protocol, recording.samples.len())
}

fn host_json(a: &Args, instructions: &cost::InstructionsState) -> serde_json::Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu_model": cpu_model(),
        "rustc": rustc_version(),
        "rayon_threads": a.threads,
        "debug_assertions": cfg!(debug_assertions),
        "cpu_source": cost::cpu_source_name(),
        "instructions": {
            "available": instructions.available(),
            "reason": instructions.reason(),
            "multiplexed": instructions.multiplexed(),
        },
        "ft8lib_available": pancetta_ft8::ft8lib_is_available(),
    })
}

fn cpu_model() -> String {
    if cfg!(target_os = "linux") {
        if let Ok(info) = std::fs::read_to_string("/proc/cpuinfo") {
            for line in info.lines() {
                if let Some(rest) = line.strip_prefix("model name") {
                    if let Some(v) = rest.split(':').nth(1) {
                        return v.trim().to_string();
                    }
                }
            }
        }
    }
    if cfg!(target_os = "macos") {
        if let Ok(out) = std::process::Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
        }
    }
    "unknown".to_string()
}

fn rustc_version() -> String {
    std::process::Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into()))
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn git_revision() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

/// The legacy positional form: the 2026-12-23 profile's command. No
/// `build_global`, so `RAYON_NUM_THREADS` sets the pool width.
fn run_legacy(l: args::LegacyArgs) {
    args::check_reference_decoder(pancetta_ft8::ft8lib_is_available())
        .unwrap_or_else(|e| die2(e.0));
    let root = Path::new(&l.wav_dir).to_path_buf();
    let recordings = corpus::load_corpus(&root).unwrap_or_else(|e| die2(e));
    let runs = l.repeat.max(1);

    let mut last_records: Vec<window::WindowRecord> = Vec::new();
    for run in 0..runs {
        let legacy_config = presets::config_for(
            None,
            Protocol::Ft8,
            Ft8Config::default().ldpc_iterations,
            presets::default_bp_early_stop(),
        );
        let mut native = build_native_decoder(&legacy_config);
        let instructions = cost::InstructionsState::Unavailable {
            reason: "legacy mode does not count instructions".to_string(),
        };
        let mut records = Vec::with_capacity(recordings.len());
        for recording in &recordings {
            // Legacy mode decodes each recording as recorded, like the
            // ticket's original example.
            let samples = &recording.samples[..];
            let record = window::decode_one_window(
                &mut native,
                &legacy_config,
                l.mode,
                &recording.rel_path,
                samples,
                l.budget_ms,
                &instructions,
            );
            println!(
                "{path}  ref={r} native={n} delivered={d} cpu={cpu:.0} ms wall={wall:.0} ms",
                path = record.path,
                r = record.reference.len(),
                n = record.native.len(),
                d = record.delivered.len(),
                cpu = record.cpu_ms,
                wall = record.wall_ms,
            );
            records.push(record);
        }
        if runs > 1 {
            eprintln!("opt_profile: legacy run {}/{}", run + 1, runs);
        }
        last_records = records;
    }

    let (ref_total, native_total, delivered_total, cpu_total) =
        last_records
            .iter()
            .fold((0usize, 0usize, 0usize, 0.0), |acc, r| {
                (
                    acc.0 + r.reference.len(),
                    acc.1 + r.native.len(),
                    acc.2 + r.delivered.len(),
                    acc.3 + if r.cpu_ms.is_nan() { 0.0 } else { r.cpu_ms },
                )
            });
    let windows = last_records.len();
    let cpu_mean = if windows > 0 {
        cpu_total / windows as f64
    } else {
        0.0
    };
    println!(
        "SUMMARY windows={w} ref={r} native={n} delivered={d} cpu_mean={cpu:.0} ms budget={b} ms repeat={rep}",
        w = windows,
        r = ref_total,
        n = native_total,
        d = delivered_total,
        cpu = cpu_mean,
        b = l.budget_ms,
        rep = runs,
    );
    for row in results::sum_stages(&last_records) {
        println!(
            "STAGE {label} elapsed={ms} ms done={done} skipped={skipped}",
            label = row.label,
            ms = row.elapsed_ms,
            done = row.done,
            skipped = row.skipped,
        );
    }

    if let Some(out_tsv) = &l.out_tsv {
        let mut file = std::fs::File::create(out_tsv)
            .unwrap_or_else(|e| die2(format!("cannot create {out_tsv}: {e}")));
        for record in &last_records {
            for entry in &record.delivered {
                let line = format!(
                    "{name}\t{text}\t{snr:.1}\t{freq:.1}\n",
                    name = record.path,
                    text = entry.text,
                    snr = entry.snr_db,
                    freq = entry.freq_hz,
                );
                file.write_all(line.as_bytes())
                    .unwrap_or_else(|e| die2(format!("cannot write {out_tsv}: {e}")));
            }
        }
        eprintln!("opt_profile: wrote TSV to {out_tsv}");
    }
}
