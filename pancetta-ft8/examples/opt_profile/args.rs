//! PAN-582: flag and legacy positional argument parsing for the local
//! `opt_profile` collector. std only, in the style of
//! `pan313_fallback_eval.rs`'s hand-rolled parser.

use pancetta_ft8::Protocol;

/// Which window geometry each recording is decoded at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSpec {
    /// Every recording decoded with all of its samples.
    Recorded,
    /// The station's production window: truncated to 162,000 samples
    /// (FT8) or 84,000 (FT4), never padded.
    Production,
    /// A caller-picked sample count, truncated, never padded.
    Samples(usize),
}

/// Which decode passes run per window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Reference pass overlapped with the budgeted native pass (the
    /// production path).
    Prod,
    /// Native pass only.
    Native,
    /// Reference pass only.
    Ref,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Prod => "prod",
            Mode::Native => "native",
            Mode::Ref => "ref",
        }
    }

    fn parse(s: &str) -> Option<Mode> {
        match s {
            "prod" => Some(Mode::Prod),
            "native" => Some(Mode::Native),
            "ref" => Some(Mode::Ref),
            _ => None,
        }
    }
}

/// One fully parsed flag-mode invocation.
#[derive(Debug, Clone)]
pub struct Args {
    pub corpus: Option<String>,
    pub protocol: Protocol,
    pub window: WindowSpec,
    pub budgets_ms: Vec<u64>,
    pub mode: Mode,
    pub threads: usize,
    pub ldpc_iterations: Option<usize>,
    /// PAN-585: the LDPC early-stop rule (`Ft8Config::bp_early_stop`) for
    /// the native decoder; `--bp-early-stop off` is the kill switch.
    pub bp_early_stop: bool,
    pub label: String,
    pub revision: Option<String>,
    pub collector_id: Option<String>,
    pub json: Option<String>,
    /// PAN-533: build both decoders from this station preset
    /// (`station_presets.json`). `None` keeps the plain default config.
    pub station_preset: Option<String>,
    /// PAN-533: add the untimed candidate pass (`candidates.rs`).
    pub candidates: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            corpus: None,
            protocol: Protocol::Ft8,
            window: WindowSpec::Recorded,
            budgets_ms: default_budgets_ms(Protocol::Ft8),
            mode: Mode::Prod,
            threads: 1,
            ldpc_iterations: None,
            bp_early_stop: true,
            label: "adhoc".to_string(),
            revision: None,
            collector_id: None,
            json: None,
            station_preset: None,
            candidates: false,
        }
    }
}

/// The legacy positional form from the 2026-12-23 optimization profile:
/// `<wav-dir> <prod|native|ref> <budget-ms> <repeat> [out.tsv]`.
#[derive(Debug, Clone)]
pub struct LegacyArgs {
    pub wav_dir: String,
    pub mode: Mode,
    pub budget_ms: u64,
    pub repeat: usize,
    pub out_tsv: Option<String>,
}

/// The parsed command line: flag mode (the collector) or the legacy
/// positional form (the ticket's reproduction command).
#[derive(Debug, Clone)]
pub enum Cli {
    Flags(Args),
    Legacy(LegacyArgs),
}

/// A usage error: printed to stderr, exit code 2.
#[derive(Debug, Clone)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Default budget list per protocol, in ms; 0 is the unlimited budget.
/// FT8: unlimited, 1000 ms (Deep), 250 ms (Standard). FT4: unlimited,
/// 800 ms (the FT4 ceiling), 250 ms.
pub fn default_budgets_ms(protocol: Protocol) -> Vec<u64> {
    match protocol {
        Protocol::Ft4 => vec![0, 800, 250],
        _ => vec![0, 1000, 250],
    }
}

/// The station's production window length in samples (never padded).
pub fn production_window_samples(protocol: Protocol) -> usize {
    match protocol {
        Protocol::Ft4 => 84_000,
        _ => 162_000,
    }
}

fn parse_window(s: &str) -> Result<WindowSpec, UsageError> {
    match s {
        "recorded" => Ok(WindowSpec::Recorded),
        "production" => Ok(WindowSpec::Production),
        other => other
            .parse::<usize>()
            .map(WindowSpec::Samples)
            .map_err(|_| {
                UsageError(format!(
                    "--window must be recorded, production or a sample count, got {other:?}"
                ))
            }),
    }
}

fn parse_budgets(s: &str) -> Result<Vec<u64>, UsageError> {
    let mut out = Vec::new();
    for token in s.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let ms = if token.eq_ignore_ascii_case("unlimited") {
            0
        } else {
            token.parse::<u64>().map_err(|_| {
                UsageError(format!(
                    "--budgets must be a comma-separated list of milliseconds or 'unlimited', got {s:?}"
                ))
            })?
        };
        out.push(ms);
    }
    if out.is_empty() {
        return Err(UsageError(
            "--budgets needs at least one budget (unlimited, 1000, 250)".to_string(),
        ));
    }
    Ok(out)
}

/// Parse the command line (arguments after the binary name).
pub fn parse(argv: &[String]) -> Result<Cli, UsageError> {
    if argv.is_empty() {
        return Err(UsageError(usage_text()));
    }
    // The legacy positional form: the first argument is a path, never a
    // flag.
    if !argv[0].starts_with("--") {
        return parse_legacy(argv);
    }
    parse_flags(argv)
}

fn usage_text() -> String {
    "opt_profile [--corpus DIR] [--protocol ft8|ft4] [--window recorded|production|N] \
[--budgets unlimited,1000,250] [--mode prod|native|ref] [--threads N] \
[--ldpc-iterations N] [--bp-early-stop on|off] [--label base|head] [--revision SHA] [--collector-id ID] [--json PATH] \
[--station-preset eco|standard|deep] [--candidates]\
\nlegacy: opt_profile <wav-dir> <prod|native|ref> <budget-ms> <repeat> [out.tsv]"
        .to_string()
}

fn parse_legacy(argv: &[String]) -> Result<Cli, UsageError> {
    if argv.len() < 4 {
        return Err(UsageError(format!(
            "legacy form needs <wav-dir> <prod|native|ref> <budget-ms> <repeat> [out.tsv]; got {} arguments",
            argv.len()
        )));
    }
    let mode = Mode::parse(&argv[1]).ok_or_else(|| {
        UsageError(format!(
            "legacy mode must be prod, native or ref, got {:?}",
            argv[1]
        ))
    })?;
    let budget_ms = argv[2].parse::<u64>().map_err(|_| {
        UsageError(format!(
            "legacy budget-ms must be an integer, got {:?}",
            argv[2]
        ))
    })?;
    let repeat = argv[3].parse::<usize>().map_err(|_| {
        UsageError(format!(
            "legacy repeat must be an integer, got {:?}",
            argv[3]
        ))
    })?;
    if argv.len() > 5 {
        return Err(UsageError(format!(
            "legacy form takes at most 5 arguments, got {}",
            argv.len()
        )));
    }
    let out_tsv = argv.get(4).cloned();
    Ok(Cli::Legacy(LegacyArgs {
        wav_dir: argv[0].clone(),
        mode,
        budget_ms,
        repeat,
        out_tsv,
    }))
}

fn parse_flags(argv: &[String]) -> Result<Cli, UsageError> {
    let mut args = Args::default();
    let mut budgets_set = false;
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].as_str();
        macro_rules! value {
            () => {{
                i += 1;
                argv.get(i)
                    .ok_or_else(|| UsageError(format!("{flag} needs a value")))?
                    .clone()
            }};
        }
        match flag {
            "--corpus" => args.corpus = Some(value!()),
            "--protocol" => {
                let v = value!();
                args.protocol = match v.as_str() {
                    "ft8" => Protocol::Ft8,
                    "ft4" => Protocol::Ft4,
                    other => {
                        return Err(UsageError(format!(
                            "--protocol must be ft8 or ft4, got {other:?}"
                        )))
                    }
                };
            }
            "--window" => {
                let v = value!();
                args.window = parse_window(&v)?;
            }
            "--budgets" => {
                let v = value!();
                args.budgets_ms = parse_budgets(&v)?;
                budgets_set = true;
            }
            "--mode" => {
                let v = value!();
                args.mode = Mode::parse(&v).ok_or_else(|| {
                    UsageError(format!("--mode must be prod, native or ref, got {v:?}"))
                })?;
            }
            "--threads" => {
                let v = value!();
                args.threads = v.parse::<usize>().map_err(|_| {
                    UsageError(format!("--threads must be a positive integer, got {v:?}"))
                })?;
                if args.threads == 0 {
                    return Err(UsageError("--threads must be at least 1".to_string()));
                }
            }
            "--ldpc-iterations" => {
                let v = value!();
                args.ldpc_iterations = Some(v.parse::<usize>().map_err(|_| {
                    UsageError(format!("--ldpc-iterations must be an integer, got {v:?}"))
                })?);
            }
            "--bp-early-stop" => {
                let v = value!();
                args.bp_early_stop = match v.as_str() {
                    "on" => true,
                    "off" => false,
                    other => {
                        return Err(UsageError(format!(
                            "--bp-early-stop must be on or off, got {other:?}"
                        )))
                    }
                };
            }
            "--label" => args.label = value!(),
            "--revision" => args.revision = Some(value!()),
            "--collector-id" => args.collector_id = Some(value!()),
            "--json" => args.json = Some(value!()),
            "--station-preset" => args.station_preset = Some(value!()),
            "--candidates" => args.candidates = true,
            other => {
                return Err(UsageError(format!(
                    "unknown flag {other:?}; {}",
                    usage_text()
                )))
            }
        }
        i += 1;
    }
    // PAN-533: the station preset and the candidate pass are FT8 only (the
    // preset table holds the FT8 overrides; the seeds are FT8 seeds).
    let preset_budget_ms = match &args.station_preset {
        Some(name) => {
            if args.protocol != Protocol::Ft8 {
                return Err(UsageError(
                    "--station-preset is FT8 only (the table holds the FT8 overrides)".to_string(),
                ));
            }
            let preset = super::presets::find_preset(name).ok_or_else(|| {
                UsageError(format!(
                    "--station-preset must be one of {}, got {name:?}",
                    super::presets::preset_names().join(", ")
                ))
            })?;
            Some(preset.budget_ms)
        }
        None => None,
    };
    if args.candidates && args.protocol != Protocol::Ft8 {
        return Err(UsageError("--candidates is FT8 only".to_string()));
    }
    // The protocol's own default budget list applies unless --budgets
    // overrode it (order-independent). A station preset without --budgets
    // runs unlimited plus the preset's own budget.
    if !budgets_set {
        args.budgets_ms = match preset_budget_ms {
            Some(ms) => vec![0, ms],
            None => default_budgets_ms(args.protocol),
        };
    }
    Ok(Cli::Flags(args))
}

/// PAN-582: the collector refuses a stub build (no ft8_lib reference
/// decoder) instead of silently reporting 0 reference decodes.
pub fn check_reference_decoder(available: bool) -> Result<(), UsageError> {
    if available {
        Ok(())
    } else {
        Err(UsageError(
            "this is a stub build: the ft8_lib reference decoder is unavailable; \
run git submodule update --init --recursive and rebuild"
                .to_string(),
        ))
    }
}

/// With no `--corpus`, FT4 has no recordings in the repository (the
/// default fixture corpus is FT8-only), so it is a usage error.
pub fn check_ft4_corpus(protocol: Protocol, corpus: Option<&str>) -> Result<(), UsageError> {
    if protocol == Protocol::Ft4 && corpus.is_none() {
        Err(UsageError(
            "no FT4 recordings in the repository; pass --corpus <dir>".to_string(),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/args_tests.rs"]
mod args_tests;
