#![warn(clippy::undocumented_unsafe_blocks)]
// Crate-level warn overrides command-line -D, so Clippy must also deny here.
#![cfg_attr(clippy, deny(clippy::undocumented_unsafe_blocks))]
//! # Pancetta - an FT8 station in one binary
//!
//! The main entry point: decoder, priority scoring, the QSO state machine,
//! rig control through rigctld, and per-QSO logbook upload in one process.
//! What each capability has been proven to do: README.md § Capability status.

#![allow(dead_code, unused_imports)]

use anyhow::{Context, Result};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use pancetta_config::Config;
use pancetta_core::time::UtcTimestamp;
use pancetta_qso::logbook_lock::{LogbookGuard, LogbookLock};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::signal;
use tracing::{debug, error, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

use pancetta_lib::coordinator::ApplicationCoordinator;

mod completions;
mod doctor;
mod mic_access;
mod responsibility;
mod support_bundle;

/// PAN-377: one build identity in the CLI, info and startup log.
const VERSION_LINE: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("PANCETTA_GIT_SHA"),
    " ",
    env!("PANCETTA_BUILD_DATE"),
    " ",
    env!("PANCETTA_BUILD_TARGET"),
    ")"
);

/// Pancetta - High-Performance Amateur Radio FT8 Processing Application
#[derive(Clone, Parser)]
#[command(name = "pancetta")]
#[command(version = VERSION_LINE)]
#[command(about = "A full FT8 station in one binary — decode, score, work, log")]
#[command(long_about = r#"
Pancetta is an FT8 station in one binary: decoder, priority scoring, the
QSO state machine, rig control through rigctld, and per-QSO logbook upload.
FT4 is supported too.

Run it with no command to start the station in the terminal UI
(--headless logs instead). The first run starts the setup wizard;
`pancetta doctor` checks config, clock, audio, decoder and rig.

Configuration is read at startup. While Pancetta runs, only remote-access
consent switches and revocations apply live (remote-TX consent on or off,
allow-list removals, disabling the station agent); any other change needs
a restart.

What works, how it was tested, and on which radio: the "Capability status"
section of README.md, shipped with every release. Measured decoder
performance: docs/decoder-comparison.md in the source repository.
"#)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Configuration file path
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Keep this station's config, logbook, logs, keys and upload queue in DIR
    /// instead of ~/.pancetta. Give each station its own directory.
    //
    // An OS-string parser, not clap's `PathBuf` one, so an empty value reaches
    // `resolve_flag` and fails with "--data-dir must name a directory".
    #[arg(long, global = true, value_name = "DIR",
        value_parser = clap::builder::TypedValueParser::map(
            clap::builder::OsStringValueParser::new(), PathBuf::from))]
    data_dir: Option<PathBuf>,

    /// Audio input device name or index
    #[arg(short, long, global = true)]
    audio_device: Option<String>,

    /// Enable debug logging
    #[arg(short, long, global = true)]
    debug: bool,

    /// Enable verbose logging (overrides debug)
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Log output format: text, or json (one JSON object per line in the log
    /// file, and on stderr with --headless)
    #[arg(long, default_value = "text", global = true)]
    log_format: LogFormat,

    /// Disable audio processing (useful for testing)
    #[arg(long, global = true)]
    no_audio: bool,

    /// Disable TUI (run in headless mode)
    #[arg(long, global = true)]
    headless: bool,

    /// Plain text interface for screen readers: one line per event, typed commands, no full-screen view
    #[arg(long, global = true, conflicts_with_all = ["headless", "wav"])]
    plain: bool,

    /// Measure receive gain for 1..3600 seconds (600 when omitted).
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "600",
        value_parser = clap::value_parser!(u64).range(1..=3600),
        requires_all = ["headless", "gain_sweep_report"],
        conflicts_with_all = ["wav", "replay", "no_audio", "test_tx"])]
    gain_sweep_seconds: Option<u64>,

    /// New JSON destination for the receive-gain report; existing files are refused.
    #[arg(long, global = true, requires_all = ["gain_sweep_seconds", "headless"])]
    gain_sweep_report: Option<PathBuf>,

    /// WAV file to decode (enables playback mode — decodes and exits)
    #[arg(long, global = true)]
    wav: Option<PathBuf>,

    /// Directory of sequential WAV captures to replay through the full
    /// pipeline (audio → DSP → FT8 → QSO → TUI) at real-time cadence, as if
    /// it were live audio. Files are read in filename order. Exits on its
    /// own a few seconds after the last file is exhausted. Unlike --wav,
    /// this runs the complete pipeline (TUI, QSO engine, priority scoring),
    /// not just the decoder -- intended for demos and scripted recordings.
    /// Cannot be combined with --wav, --no-audio, or --test-tx.
    //
    // The `conflicts_with_all` is load-bearing, not cosmetic:
    //
    // - `no_audio`: the early return in
    //   `coordinator::audio::start_audio_pipeline` precedes the replay
    //   branch, so the combination silently swallowed `--replay` -- no
    //   feeder was spawned, nothing ever set the shutdown signal, and the
    //   process hung forever instead of self-terminating as `--replay`
    //   promises.
    // - `wav`: `ApplicationCoordinator::run` checks `wav_path` first and
    //   returns through `run_wav_playback` before the replay branch is ever
    //   reached, so `--wav X --replay Y` silently ran single-file playback and
    //   ignored the requested replay pipeline -- an undocumented precedence
    //   between two modes that do genuinely different things (decode-and-exit
    //   vs. full pipeline at real-time cadence).
    // - `test_tx`: the test-TX task unconditionally sets the shutdown signal
    //   35s after injecting its frame, which truncates any replay corpus
    //   longer than that (including the bundled 75s demo corpus) before its
    //   final decodes, while the test itself can't validate real TX because
    //   replay deliberately skips Hamlib startup (see
    //   `ApplicationCoordinator::run`) -- so the combination is dead weight
    //   at best and misleading at worst.
    //
    // Rejecting these pairs at parse time turns that hang / truncation into a
    // clear error.
    #[arg(long, global = true, conflicts_with_all = ["wav", "no_audio", "test_tx"])]
    replay: Option<PathBuf>,

    /// Inject a single TransmitRequest after startup, then shutdown when it
    /// completes. For coordinator TX validation. Example:
    ///   pancetta --headless --test-tx "N0CALL N0CALL 73"
    #[arg(long, global = true)]
    test_tx: Option<String>,

    /// Audio frequency offset (Hz) for --test-tx
    // No `requires = "test_tx"`: clap checks `requires` per command level
    // before it propagates globals, so it rejected
    // `pancetta --test-tx X run --test-tx-offset 900`. `main()` checks
    // `test_tx_offset_without_test_tx` after propagation instead (PAN-334).
    #[arg(long, default_value_t = 1500.0, global = true)]
    test_tx_offset: f64,
}

#[derive(Clone, Subcommand)]
enum Commands {
    /// Run the station (the same as giving no subcommand)
    Run,
    /// List audio input and output devices
    TestAudio(TestAudioArgs),
    /// Validate configuration files
    Config(ConfigArgs),
    /// Show system information and capabilities
    Info,
    /// Benchmark decoder against ft8_lib reference
    BenchmarkDecode(BenchmarkDecodeArgs),
    /// Interactive setup wizard for station, audio, rig, and PTT
    Setup,
    /// Check station health: config, clock, audio, decoder, rig — with a
    /// printed fix for every failure. Run this before your first session.
    Doctor {
        /// Emit one JSON report instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Write one redacted .tar.gz for a bug report: doctor report, config,
    /// version and recent logs
    ///
    /// The bundle holds an offline `pancetta doctor --json` report, the
    /// configuration pancetta loads with every password, token, API key,
    /// custom-service value, the webhook URL and the ntfy topic replaced by
    /// <redacted>, version details, the pancetta.log files changed in the
    /// last 24 hours (at most 20 MiB in all) and a manifest. Those secret
    /// values and your home directory are also removed from every file.
    /// Nothing is uploaded and nothing else is written; an existing file is
    /// never replaced.
    SupportBundle(SupportBundleArgs),
    /// Test rig connection (serial port, CAT, PTT)
    TestRig(TestRigArgs),
    /// Export logged QSOs from your logbook (~/.pancetta/qsos.adi) to ADIF
    ///
    /// With --data-dir, these files are in that directory instead.
    Export(ExportArgs),
    /// Count QSOs, calls, DXCC entities, grids and US states per band
    ///
    /// Reads your logbook (~/.pancetta/qsos.adi, or the one in --data-dir)
    /// and changes nothing, so it can run while the station is on the air.
    Stats(StatsArgs),
    /// Import contacts from another logger's ADIF (.adi) file into your logbook
    ///
    /// Contacts are appended to ~/.pancetta/qsos.adi with every field kept as
    /// written. A contact already in your logbook (same callsign, band and
    /// mode, starting within 30 minutes) is skipped, as is one repeated in the
    /// file. Before anything is written, the logbook is copied to
    /// ~/.pancetta/qsos.adi.bak (or the next free .bak.N), and the import saves
    /// a receipt in ~/.pancetta/imports/ that --undo uses to remove exactly the
    /// contacts it added. Use --dry-run to see the result first; it changes
    /// nothing. With --data-dir, these files are in that directory instead.
    //
    // "30 minutes" is `pancetta_qso::adif_import::DUPLICATE_WINDOW_MINUTES`;
    // `import_duplicate_window_is_thirty_minutes` keeps the two in step.
    Import(ImportArgs),
    /// Merge a LoTW confirmation report into existing contacts; restart to apply
    ImportConfirmations(ImportConfirmationsArgs),
    /// Pair this station's agent with cqdx (remote-rig-control device enrollment)
    Pair(PairArgs),
    /// Show this station's agent identity and fingerprint words, for TOFU
    /// comparison against a client (e.g. panino) — read-only, no network
    /// calls. Safe to re-run anytime, including before ever pairing.
    Identity(IdentityArgs),
    /// Trust a client device key locally for remote TX eligibility
    TrustClient(TrustClientArgs),
    /// Remove a client's local TX trust
    UntrustClient(UntrustClientArgs),
    /// Print a shell completion script to standard output
    ///
    /// zsh: save the output as `_pancetta` in a directory on your `fpath`, or add
    /// `source <(pancetta completions zsh)` to ~/.zshrc after `compinit`.
    ///
    /// bash: add `source <(pancetta completions bash)` to ~/.bashrc, or save the
    /// output as ~/.local/share/bash-completion/completions/pancetta.
    ///
    /// PowerShell (Windows PowerShell 5.1 and PowerShell 7+): add the line
    /// `pancetta completions powershell | Out-String | Invoke-Expression` to
    /// $PROFILE, then open a new shell.
    Completions(CompletionsArgs),
}

#[derive(Clone, Args)]
struct CompletionsArgs {
    /// Shell to print the completion script for
    #[arg(value_enum)]
    shell: completions::Shell,
}

#[derive(Clone, Args)]
struct SupportBundleArgs {
    /// Where to write the bundle (.tar.gz). An existing file is never replaced
    #[arg(short, long, value_name = "FILE")]
    output: PathBuf,
}

#[derive(Clone, Args)]
struct TrustClientArgs {
    #[arg(allow_hyphen_values = true)]
    key_id: String,
    #[arg(long)]
    key_file: PathBuf,
    #[arg(long)]
    force: bool,
}
#[derive(Clone, Args)]
struct UntrustClientArgs {
    #[arg(allow_hyphen_values = true)]
    key_id: String,
}

#[derive(Clone, Args)]
struct IdentityArgs {
    /// Number of fingerprint words to print (default: 12, the ceremony's
    /// standard count).
    #[arg(long, default_value = "12")]
    words: usize,
}

#[derive(Clone, Args)]
struct TestRigArgs {
    /// Test PTT by keying TX for 1 second (use with caution!)
    #[arg(long)]
    ptt: bool,
}

#[derive(Clone, Args)]
struct PairArgs {
    /// Single-use pairing code from the cqdx web UI
    #[arg(required = true)]
    code: String,

    /// Human-readable name for this agent shown in cqdx's device list
    #[arg(long)]
    name: Option<String>,

    /// Platform identifier sent during enrollment (default: this OS)
    #[arg(long)]
    platform: Option<String>,

    /// Override the pairing API base URL (default: config's
    /// network.station_agent.pairing_api_url, e.g. "https://cqdx.io/api/v1")
    #[arg(long)]
    pairing_api_url: Option<String>,

    /// Re-pair even if this station already has a paired identity (overwrites
    /// the existing paired.json)
    #[arg(long)]
    force: bool,
}

#[derive(Clone, Args)]
struct ExportArgs {
    /// File to write the ADIF export to (.adi); standard output when omitted
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// ADIF logbook to read (default: ~/.pancetta/qsos.adi)
    #[arg(long)]
    logbook: Option<PathBuf>,

    /// Only QSOs on or after this UTC date (QSO_DATE)
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_export_date)]
    since: Option<jiff::civil::Date>,

    /// Only QSOs on this band, e.g. 20m (BAND, else the band FREQ falls in)
    #[arg(long, value_parser = parse_export_band)]
    band: Option<pancetta_core::Band>,

    /// Only QSOs in this mode, e.g. FT8 (MODE or SUBMODE, ignoring case)
    #[arg(long)]
    mode: Option<String>,

    /// Only QSOs whose callsign contains this text (ignoring case)
    #[arg(long)]
    callsign: Option<String>,
}

#[derive(Clone, Args)]
struct StatsArgs {
    /// Only QSOs on or after this UTC date (QSO_DATE)
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_export_date)]
    since: Option<jiff::civil::Date>,
    /// Print one JSON object instead of text
    #[arg(long)]
    json: bool,
}

fn parse_export_date(value: &str) -> std::result::Result<jiff::civil::Date, String> {
    let date = jiff::civil::Date::strptime("%Y-%m-%d", value).map_err(|e| e.to_string())?;
    if date.strftime("%Y-%m-%d").to_string() != value {
        return Err("use YYYY-MM-DD".into());
    }
    Ok(date)
}

fn parse_export_band(value: &str) -> std::result::Result<pancetta_core::Band, String> {
    value.to_lowercase().parse().map_err(|_| {
        format!(
            "unknown band '{value}'; use one of {}",
            pancetta_core::Band::all()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

#[derive(Clone, Args)]
struct ImportConfirmationsArgs {
    /// Your LoTW ADIF confirmation report
    file: PathBuf,
}

#[derive(Clone, Args)]
struct ImportArgs {
    /// ADIF file to import (.adi), e.g. an export from WSJT-X, N1MM, LoTW or QRZ
    #[arg(required_unless_present = "undo")]
    file: Option<PathBuf>,

    /// Show what would be added, skipped as duplicates, or rejected, without
    /// changing your logbook
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Undo an earlier import: remove exactly the contacts it added and keep
    /// every contact logged since. RECEIPT is the file that import named
    #[arg(long, value_name = "RECEIPT", conflicts_with_all = ["file", "dry_run"])]
    undo: Option<PathBuf>,
}

#[derive(Clone, Args)]
struct TestAudioArgs {
    /// List available audio devices (also what `test-audio` does with no flag)
    #[arg(short, long)]
    list: bool,
}

#[derive(Clone, Args)]
struct ConfigArgs {
    /// Validate configuration and exit
    #[arg(long)]
    validate: bool,

    /// Show current configuration
    #[arg(short, long)]
    show: bool,

    /// Generate default configuration file
    #[arg(short, long)]
    generate: Option<PathBuf>,
}

#[derive(Clone, Args)]
struct BenchmarkDecodeArgs {
    /// Path to a WAV file or directory of WAV files
    #[arg(required = true)]
    path: String,

    /// Output format: "text" or "json"
    #[arg(long, default_value = "text", value_parser = ["text", "json"])]
    format: String,
}

impl Cli {
    /// Headless JSON logging: the console layer writes JSON objects to stderr.
    fn json_console(&self) -> bool {
        self.headless && matches!(self.log_format, LogFormat::Json)
    }
}

#[derive(Clone, Copy, Debug)]
enum LogFormat {
    Text,
    Json,
}

impl std::str::FromStr for LogFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "text" => Ok(LogFormat::Text),
            "json" => Ok(LogFormat::Json),
            _ => Err(format!("Invalid log format: {}", s)),
        }
    }
}

impl std::fmt::Display for LogFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogFormat::Text => write!(f, "text"),
            LogFormat::Json => write!(f, "json"),
        }
    }
}

fn main() -> Result<()> {
    let matches = Cli::command().get_matches();
    let mut cli =
        Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.format(&mut Cli::command()).exit());
    if test_tx_offset_without_test_tx(&cli, &matches) {
        clap::Error::raw(
            clap::error::ErrorKind::MissingRequiredArgument,
            "--test-tx-offset requires --test-tx\n",
        )
        .exit();
    }
    if cli.gain_sweep_seconds.is_some()
        && cli
            .command
            .as_ref()
            .is_some_and(|command| !matches!(command, Commands::Run))
    {
        clap::Error::raw(
            clap::error::ErrorKind::ArgumentConflict,
            "gain sweep flags require the receiving service, not this subcommand",
        )
        .exit();
    }
    if let Some(flag) = receiving_service_flag_on_subcommand(&cli) {
        clap::Error::raw(
            clap::error::ErrorKind::ArgumentConflict,
            format!(
                "{flag} applies only to the receiving service (`pancetta` or `pancetta run`), \
                 not this subcommand\n"
            ),
        )
        .exit();
    }

    // PAN-376: resolve `--data-dir` once, before the macOS relaunch, so a bad
    // value fails like other flag errors. Memory only: nothing opens a file.
    if let Some(raw) = cli.data_dir.take() {
        // Same home lookup as the default data directory: `dirs`, then `$HOME`.
        let home = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let resolved =
            pancetta_core::data_dir::resolve_flag(&raw, home.as_deref()).unwrap_or_else(|e| {
                clap::Error::raw(clap::error::ErrorKind::ValueValidation, format!("{e}\n")).exit()
            });
        // `main()` is the only setter, so this cannot already be set.
        let _ = pancetta_core::data_dir::set_process_data_dir(resolved.clone());
        cli.data_dir = Some(resolved);
    }

    // Completion output needs no logging, config, audio, or responsibility relaunch.
    if let Some(Commands::Completions(args)) = &cli.command {
        return completions_command(args);
    }
    // PAN-568: a support bundle writes only its output file, so it returns
    // before logging (which would append to the logs it collects), the
    // runtime, audio, the rig and the macOS relaunch.
    if let Some(Commands::SupportBundle(args)) = &cli.command {
        return support_bundle_command(args, &cli);
    }
    responsibility::prepare(opens_microphone(&cli, stub_audio_requested()));
    async_main(cli)
}

/// Whether this run is a live station that must hold the data directory's
/// instance lock (PAN-376): no subcommand or `run`, and not `--wav` or
/// `--replay`. Subcommands (`import`, `export`, `doctor`, `setup`, …) never
/// take it, so `pancetta import` beside a running station keeps working
/// (PAN-214).
fn takes_instance_lock(cli: &Cli) -> bool {
    matches!(cli.command, None | Some(Commands::Run)) && cli.wav.is_none() && cli.replay.is_none()
}

/// The first receiving-service flag given with a subcommand that never reads
/// it. These flags are `global`, so every subcommand's `--help` lists them;
/// rejecting them keeps `pancetta info --wav x.wav` from silently ignoring
/// `--wav` (PAN-334). A lone `--test-tx-offset` is caught first by
/// `test_tx_offset_without_test_tx`.
fn receiving_service_flag_on_subcommand(cli: &Cli) -> Option<&'static str> {
    if cli
        .command
        .as_ref()
        .is_none_or(|c| matches!(c, Commands::Run))
    {
        return None;
    }
    [
        (cli.audio_device.is_some(), "--audio-device"),
        (cli.no_audio, "--no-audio"),
        (cli.wav.is_some(), "--wav"),
        (cli.replay.is_some(), "--replay"),
        (cli.test_tx.is_some(), "--test-tx"),
        (cli.plain, "--plain"),
    ]
    .into_iter()
    .find_map(|(given, flag)| given.then_some(flag))
}

/// `--test-tx-offset` typed without `--test-tx`, at any position. Clap has
/// already copied global values between the top level and the subcommand, so
/// `--test-tx` before `run` and `--test-tx-offset` after it (or the reverse)
/// is accepted.
fn test_tx_offset_without_test_tx(cli: &Cli, matches: &clap::ArgMatches) -> bool {
    cli.test_tx.is_none()
        && matches.value_source("test_tx_offset") == Some(clap::parser::ValueSource::CommandLine)
}

/// `PANCETTA_STUB_AUDIO` makes the audio pipeline synthesize a tone instead
/// of opening a capture device (`coordinator/audio.rs`), with the same test.
fn stub_audio_requested() -> bool {
    std::env::var("PANCETTA_STUB_AUDIO").is_ok()
}

/// Whether the receiving service will open a real capture device: not with
/// `--no-audio`, a WAV file, a replay, or stub audio.
fn live_capture(cli: &Cli, stub_audio: bool) -> bool {
    !stub_audio && !cli.no_audio && cli.wav.is_none() && cli.replay.is_none()
}

fn opens_microphone(cli: &Cli, stub_audio: bool) -> bool {
    match cli.command.as_ref() {
        Some(Commands::Doctor { .. }) => true,
        None | Some(Commands::Run) => live_capture(cli, stub_audio),
        _ => false,
    }
}

#[tokio::main]
async fn async_main(cli: Cli) -> Result<()> {
    // Local maintenance needs neither station startup nor logging/config discovery.
    if let Some(Commands::ImportConfirmations(args)) = &cli.command {
        return import_confirmations_command(args.clone()).await;
    }
    // PAN-574: `stats` creates no file, so it returns before the log file.
    if let Some(Commands::Stats(args)) = &cli.command {
        return stats_command(args.clone()).await;
    }
    // PAN-376: a live station holds the data directory's instance lock for the
    // whole of `async_main`. It is taken before logging starts and before the
    // TUI takes the terminal, so a refused second station writes nothing into
    // the running station's log.
    let _instance_lock = takes_instance_lock(&cli)
        .then(|| {
            pancetta_lib::instance_lock::InstanceLock::acquire(&pancetta_core::data_dir::current())
        })
        .transpose()?;

    // Initialize logging first
    let _log_guard = init_logging(&cli, cli.headless)?;

    install_panic_hook();

    info!(
        "Starting Pancetta v{} - High-Performance Amateur Radio FT8 Processing",
        VERSION_LINE
    );
    info!(
        "Data directory: {}",
        pancetta_core::data_dir::current().display()
    );
    // PAN-588: a development build completes fewer decode trials per budget.
    if pancetta_lib::build_profile::is_development_build() {
        warn!("{}", pancetta_tui::readiness::DEVELOPMENT_BUILD_DETAIL);
    }

    responsibility::log_outcome();

    // Handle subcommands
    if let Some(ref command) = cli.command {
        return handle_command(command.clone(), &cli).await;
    }

    // Run main application
    run_application(cli).await
}

async fn run_application(cli: Cli) -> Result<()> {
    if let Some(path) = &cli.gain_sweep_report {
        if path.symlink_metadata().is_ok() {
            anyhow::bail!(
                "Sweep failed: report path already exists: {}",
                path.display()
            );
        }
    }
    let sweep_requested = cli.gain_sweep_seconds.is_some();
    let gain_options = cli.gain_sweep_seconds.zip(cli.gain_sweep_report.clone());
    // Load configuration
    let (config, config_warnings, loaded_config_files) =
        load_configuration_with_warnings(&cli).await?;

    info!("Configuration loaded successfully");
    debug!("Configuration: {}", config.summary());

    // Validate configuration
    config
        .validate()
        .context("Configuration validation failed")?;

    // Create shutdown signal handler
    let shutdown = Arc::new(AtomicBool::new(false));

    // Register SIGTERM before coordinator startup so service stops use cleanup.
    #[cfg(unix)]
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())
        .context("Failed to listen for SIGTERM")?;

    // Route OS signals through the coordinator's shared shutdown flag.
    let interrupted = Arc::new(AtomicBool::new(false));
    let interrupted_for_signals = interrupted.clone();
    let shutdown_for_signals = shutdown.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        tokio::select! {
            result = signal::ctrl_c() => {
                if let Err(e) = result {
                    error!("Failed to listen for ctrl+c: {}", e);
                }
                info!("Received Ctrl+C, initiating graceful shutdown");
            }
            _ = terminate.recv() => {}
        }
        #[cfg(not(unix))]
        {
            if let Err(e) = signal::ctrl_c().await {
                error!("Failed to listen for ctrl+c: {}", e);
            }
            info!("Received Ctrl+C, initiating graceful shutdown");
        }
        interrupted_for_signals.store(true, Ordering::Release);
        shutdown_for_signals.store(true, Ordering::Release);
    });

    // PAN-264: wait before opening audio, with station shutdown handling already active.
    let live_audio = live_capture(&cli, stub_audio_requested());
    if mic_access::gate_required(responsibility::outcome(), live_audio)
        && mic_access::wait_for_station_approval(&shutdown, cli.headless).await
            == mic_access::GateResult::Stopped
    {
        info!("Stopped while waiting for microphone approval");
        if sweep_requested && interrupted.load(Ordering::Acquire) {
            std::process::exit(130);
        }
        return Ok(());
    }

    // PAN-62: resolve BEFORE `cli` is partially moved into the fields below.
    let tx_drive_config_path = loaded_config_files
        .last()
        .map(|path| std::path::absolute(path).unwrap_or_else(|_| path.clone()))
        .unwrap_or_else(|| config_write_path(&cli));
    let config_write_path = config_write_path(&cli);
    let config_write_is_toml = config_write_is_toml(&cli);
    // PAN-103: config reloads watch and read the path as given, so a
    // symlinked config repointed at a new file is picked up.
    let config_watch_path = config_raw_path(&cli);
    let cli_config_given = cli.config.clone();

    // Create application coordinator
    let mut coordinator = ApplicationCoordinator::new(
        config,
        cli.audio_device,
        cli.no_audio,
        cli.headless,
        cli.wav,
        cli.replay,
        cli.test_tx,
        cli.test_tx_offset,
        shutdown.clone(),
        config_warnings,
        config_write_path,
        config_write_is_toml,
        // PAN-270: no home override in production — the session-state
        // resolver falls back to the process data directory (PAN-376).
        None,
    )
    .await?;
    coordinator.set_tx_drive_config_path(tx_drive_config_path);
    // PAN-571: `--plain` replaces the full-screen TUI at its one spawn site.
    coordinator.set_plain_front_end(cli.plain);
    if let Some((seconds, path)) = gain_options {
        coordinator.configure_gain_sweep(seconds, path)?;
    }
    coordinator.set_config_watch_path(config_watch_path);
    if cli_config_given.is_none() {
        // PAN-103: without `--config`, startup merged every discovered config
        // source and the watched file is only one of them. Reloads load and
        // validate the merged configuration the same way. The merged result
        // carries fresh load metadata (timestamp, instance id) every time;
        // it is dropped so it never reads as an edit.
        // PAN-376: with `--data-dir`, reloads search only that directory too.
        let reload_dir = cli.data_dir.clone();
        coordinator.set_config_reload_loader(move || {
            let (mut config, warnings, _) =
                discovered_config_with_warnings_and_files(reload_dir.as_deref())
                    .map_err(|e| e.to_string())?;
            config.metadata = None;
            Ok((config, warnings))
        });
    }

    info!("Application coordinator initialized");

    // Start the application
    let result = coordinator.run().await;

    // Handle shutdown
    match &result {
        Ok(_) => {
            info!("Application completed successfully");
        }
        Err(e) => {
            error!("Application error: {}", e);
            // Ensure graceful shutdown even on error
            shutdown.store(true, Ordering::Release);
        }
    }

    // Clean shutdown
    info!("Performing cleanup...");
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
    info!("Pancetta shutdown complete");

    if sweep_requested && interrupted.load(Ordering::Acquire) {
        std::process::exit(130);
    }

    // Propagate the coordinator's outcome so a genuine application error
    // (e.g. `--replay` pointed at an empty/invalid directory) surfaces as a
    // non-zero exit code instead of being logged and silently discarded.
    result
}

async fn handle_command(command: Commands, cli: &Cli) -> Result<()> {
    match command {
        Commands::Run => {
            // Run main application with current CLI
            run_application(cli.clone()).await
        }
        Commands::TestAudio(args) => test_audio_command(args).await,
        Commands::Config(args) => config_command(args, cli).await,
        Commands::Info => info_command().await,
        Commands::BenchmarkDecode(args) => benchmark_decode_command(args).await,
        Commands::Setup => setup_command().await,
        Commands::Doctor { json } => doctor_command(cli, json).await,
        Commands::TestRig(args) => test_rig_command(args, cli).await,
        Commands::Export(args) => export_command(args).await,
        Commands::Stats(args) => stats_command(args).await,
        Commands::ImportConfirmations(args) => import_confirmations_command(args).await,
        Commands::Import(args) => match args.undo.clone() {
            Some(receipt) => undo_import_command(receipt).await,
            None => import_command(args).await,
        },
        Commands::Pair(args) => pair_command(args, cli).await,
        Commands::Identity(args) => identity_command(args, cli).await,
        Commands::TrustClient(args) => trust_client_command(args, cli).await,
        Commands::UntrustClient(args) => untrust_client_command(args, cli).await,
        Commands::Completions(args) => completions_command(&args),
        // PAN-568: `main()` returns before this arm is ever reached; a
        // support bundle is dispatched in `main()`, before logging starts.
        Commands::SupportBundle(args) => support_bundle_command(&args, cli),
    }
}

/// Print the station's fingerprint words for `agent_key_id` (dispensa
/// Q-0039) — the TOFU-ceremony comparison an operator reads against panino's
/// "Station identity" panel before clicking "Words match — trust this
/// station." Falls back to a plain warning (never panics/aborts the pair
/// flow) if the keyId is somehow malformed, since this is a display nicety
/// layered on top of an already-completed pairing, not load-bearing for it.
fn print_fingerprint_words(agent_key_id: &str, count: usize) {
    match pancetta_agent::fingerprint::fingerprint_words(agent_key_id, count) {
        Ok(words) => {
            println!("Fingerprint words: {}", words.join(" "));
            println!(
                "  Compare these against panino's \"Station identity\" panel before trusting."
            );
        }
        Err(e) => {
            eprintln!("  (could not render fingerprint words: {e})");
        }
    }
}

/// Resolve the agent key directory: explicit config override, else the
/// platform default (`~/.pancetta/agent-keys` or similar — see
/// `default_key_dir`). Shared by `pair` and `identity` so both commands
/// agree on where the station's identity lives.
fn resolve_key_dir(sa_cfg: &pancetta_config::network::StationAgentConfig) -> PathBuf {
    sa_cfg
        .key_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(pancetta_lib::coordinator::station_agent::default_key_dir)
}

/// Show this station's agent identity and fingerprint words (dispensa
/// Q-0039 follow-up): read-only, no network calls, safe to re-run anytime.
/// Loads (or, on first run, generates + persists) the local `AgentIdentity`
/// — the same identity `pancetta pair` would use — so an operator can check
/// their station's words before ever pairing, or re-check them later
/// without needing a pairing code or `--force`.
async fn identity_command(args: IdentityArgs, cli: &Cli) -> Result<()> {
    use pancetta_agent::keys::AgentIdentity;
    use pancetta_agent::pairing::PairedState;

    let config = load_configuration(cli).await?;
    let sa_cfg = &config.network.station_agent;
    let key_dir = resolve_key_dir(sa_cfg);

    let identity = AgentIdentity::load_or_generate(&key_dir)
        .context("failed to load/generate agent identity")?;
    let key_id = identity.key_id();

    println!();
    println!("=== Pancetta Station Identity ===");
    println!();
    println!("Key dir:   {}", key_dir.display());
    println!("Key ID:    {key_id}");
    print_fingerprint_words(&key_id, args.words);
    println!();

    match PairedState::load(&key_dir) {
        Ok(paired) => {
            println!("Paired: yes ({} pinned IdP key(s)).", paired.idp_keys.len());
        }
        Err(_) => {
            println!(
                "Paired: no — run `{} pair <code>` to enroll with cqdx.",
                pancetta_invocation(cli.data_dir.as_deref())
            );
        }
    }
    println!();

    Ok(())
}

async fn trust_client_command(args: TrustClientArgs, cli: &Cli) -> Result<()> {
    use base64::Engine as _;
    let config = load_configuration(cli).await?;
    let key_dir = resolve_key_dir(&config.network.station_agent);
    let result = (|| -> Result<[u8; 32]> {
        pancetta_agent::trust::validate_key_id(&args.key_id)?;
        let bytes = std::fs::read(&args.key_file)
            .with_context(|| format!("cannot read {}", args.key_file.display()))?;
        Ok(pancetta_agent::trust::write_client_device_key(
            &key_dir,
            &args.key_id,
            &bytes,
            args.force,
        )?)
    })();
    let raw = match result {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
    };
    let words = pancetta_agent::fingerprint::key_material_words(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw),
        12,
    )?;
    println!("=== Pancetta Station Trust Client ===\n\nKey dir:  {}\nClient:   {}\nWrote:    clients/{}.pub (mode 0600)\n", key_dir.display(), args.key_id, args.key_id);
    println!("Device-key words: {}", words.join(" "));
    println!("Compare these against the client's own device-key words before it transmits.\n");
    println!("TX arming needs this file AND an owner edge on cqdx (or a tx_allow_list entry\nin static mode). The station picks changes up on its next authorization poll\nor trust refresh (default 45 s).");
    Ok(())
}

async fn untrust_client_command(args: UntrustClientArgs, cli: &Cli) -> Result<()> {
    let config = load_configuration(cli).await?;
    let key_dir = resolve_key_dir(&config.network.station_agent);
    match pancetta_agent::trust::remove_client_device_key(&key_dir, &args.key_id) {
        Ok(false) => println!(
            "No local trust file for {} (nothing to remove).",
            args.key_id
        ),
        Ok(true) => {
            println!("=== Pancetta Station Untrust Client ===\n\nKey dir:  {}\nClient:   {}\nRemoved:  clients/{}.pub\n", key_dir.display(), args.key_id, args.key_id);
            println!("The client is disarmed on the next poll or trust refresh and any in-flight\nframe is dropped. It stays connected for read and status until you also\nremove its edge on cqdx (or its tx_allow_list entry).");
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
    Ok(())
}

/// Run the agent enrollment (pairing) flow against cqdx: `enroll` (POST
/// `/pair/agent`) → PoP-sign the challenge → `complete` (POST
/// `/pair/agent/complete`), then persist the resulting `PairedState` (pinned
/// IdP keys) to the agent's key directory so `station_agent` picks it up on
/// next start. Thin CLI wrapper around already-tested `pancetta_agent`
/// library calls — no new protocol logic here.
async fn pair_command(args: PairArgs, cli: &Cli) -> Result<()> {
    use pancetta_agent::keys::AgentIdentity;
    use pancetta_agent::pairing::{PairedState, PairingClient};
    use pancetta_lib::coordinator::station_agent::net::ReqwestPairingHttp;

    println!();
    println!("=== Pancetta Station-Agent Pairing ===");
    println!();

    let config = load_configuration(cli).await?;
    let sa_cfg = &config.network.station_agent;

    let pairing_api_url = args
        .pairing_api_url
        .clone()
        .or_else(|| sa_cfg.pairing_api_url.clone())
        .filter(|s| !s.is_empty());
    let Some(pairing_api_url) = pairing_api_url else {
        eprintln!("No pairing API URL configured.");
        eprintln!(
            "Set network.station_agent.pairing_api_url in your config (e.g. \
             \"https://cqdx.io/api/v1\"), or pass --pairing-api-url."
        );
        std::process::exit(1);
    };
    // Config-sourced URLs were already validated during load. Recheck only
    // overrides so loopback warnings are emitted once per field validation.
    if args.pairing_api_url.is_some() {
        pancetta_config::StationAgentConfig::validate_pairing_api_url(&pairing_api_url)?;
    }
    let origin = sa_cfg.pairing_origin.clone();

    let key_dir = resolve_key_dir(sa_cfg);

    if !args.force {
        if let Ok(existing) = PairedState::load(&key_dir) {
            eprintln!(
                "This station is already paired (agent_key_id = {}).",
                existing.agent_key_id
            );
            print_fingerprint_words(&existing.agent_key_id, 12);
            eprintln!(
                "Re-run with --force to overwrite {}/paired.json with a new pairing.",
                key_dir.display()
            );
            std::process::exit(1);
        }
    }

    println!("Pairing API:  {pairing_api_url}");
    println!("Key dir:      {}", key_dir.display());
    println!();

    print!("[1/3] Loading (or generating) agent identity... ");
    let identity = AgentIdentity::load_or_generate(&key_dir)
        .context("failed to load/generate agent identity")?;
    let key_id = identity.key_id();
    println!("OK (keyId = {key_id})");

    let platform = args
        .platform
        .clone()
        .unwrap_or_else(|| format!("pancetta-{}", std::env::consts::OS));

    print!("[2/3] Enrolling with cqdx... ");
    let http = ReqwestPairingHttp::new(pairing_api_url, origin);
    let client = PairingClient::new(http, identity);
    let code = args.code.clone();
    let name = args.name.clone();
    // `enroll` synchronously blocks on HTTP via `Handle::block_on` internally
    // (see net.rs's doc) — that's only safe off the async worker threads, so
    // it runs on the blocking-thread pool rather than being awaited directly.
    let enroll_result =
        tokio::task::spawn_blocking(move || client.enroll(&code, name, Some(platform)))
            .await
            .context("pairing task panicked")?;
    let paired = match enroll_result {
        Ok(p) => {
            println!("OK");
            p
        }
        Err(e) => {
            println!("FAILED");
            eprintln!();
            eprintln!("  {e}");
            std::process::exit(1);
        }
    };

    print!("[3/3] Persisting paired state... ");
    paired
        .persist(&key_dir)
        .context("failed to persist paired state")?;
    println!("OK");

    println!();
    println!("Paired. agent_key_id = {}", paired.agent_key_id);
    println!("Pinned {} IdP key(s).", paired.idp_keys.len());
    print_fingerprint_words(&paired.agent_key_id, 12);
    println!();
    println!("Next steps:");
    println!("  1. Set network.station_agent.enabled = true in your config.");
    println!(
        "  2. Add the client's keyId to network.station_agent.tx_allow_list \
         once the client (panino) has paired."
    );
    println!("  3. Restart pancetta to connect to the relay.");
    Ok(())
}

/// The data directory (`~/.pancetta` unless `--data-dir`, PAN-376): where
/// the logbook (`qsos.adi`) and its search index (`qso.db`) live, the same
/// directory the coordinator logs into.
fn pancetta_data_dir() -> PathBuf {
    pancetta_core::data_dir::current()
}

/// The files `pancetta import`, `--undo` and `export` work on, all in
/// [`pancetta_data_dir`] (PAN-214).
struct LogbookPaths {
    /// The logbook, `qsos.adi`.
    adif: PathBuf,
    /// Its search index, `qso.db`.
    db: PathBuf,
    /// Where each import saves the receipt `--undo` reads.
    imports: PathBuf,
}

impl LogbookPaths {
    fn new() -> Self {
        let dir = pancetta_data_dir();
        Self {
            adif: dir.join("qsos.adi"),
            db: dir.join("qso.db"),
            imports: dir.join("imports"),
        }
    }
}

/// Merge confirmations while holding the same lock as the live ADIF writer.
async fn import_confirmations_command(args: ImportConfirmationsArgs) -> Result<()> {
    use pancetta_qso::adif_confirmations::plan_confirmations;
    use pancetta_qso::adif_log_writer::replace_logbook_bytes;
    use pancetta_qso::async_database::QsoDatabase;
    let report = std::fs::read(&args.file)
        .map_err(|_| anyhow::anyhow!("Cannot read confirmation report {}.", args.file.display()))?;
    let paths = LogbookPaths::new();
    if !paths.adif.exists() {
        anyhow::bail!(
            "Logbook not found at {}; import your contacts first.",
            paths.adif.display()
        );
    }
    let lock = LogbookLock::open(&paths.adif)
        .with_context(|| format!("Cannot lock {}; nothing was changed.", paths.adif.display()))?;
    let _turn = lock
        .lock_within(std::time::Duration::from_secs(60), || {
            eprintln!("Waiting for the logbook lock...");
        })
        .await
        .context("Cannot lock the logbook; nothing was changed.")?
        .ok_or_else(|| anyhow::anyhow!("Logbook is busy; nothing was changed."))?;
    let before = std::fs::read(&paths.adif)
        .context("Cannot safely read the logbook; nothing was changed.")?;
    let plan = plan_confirmations(&before, &report).map_err(anyhow::Error::msg)?;
    let backup = if plan.updated_qsos > 0 {
        let backup = create_backup(&paths.adif)?;
        let verified = std::fs::read(&backup).with_context(|| {
            format!(
                "Cannot verify backup {}; nothing was changed.",
                backup.display()
            )
        })?;
        if verified != before {
            anyhow::bail!(
                "Backup {} differs from the logbook; nothing was changed.",
                backup.display()
            );
        }
        let marker = QsoDatabase::rebuild_marker(&paths.db);
        mark_index_incomplete(&marker, "LoTW confirmation import")
            .with_context(|| format!("Cannot write {}; nothing was changed.", marker.display()))?;
        replace_logbook_bytes(&paths.adif, &before, &plan.patched).map_err(|e| {
            anyhow::anyhow!(
                "Cannot write {}: {e}. Recovery copy: {}. Rebuild marker retained.",
                paths.adif.display(),
                backup.display()
            )
        })?;
        Some(backup)
    } else {
        None
    };
    for (record, reason) in &plan.diagnostics {
        eprintln!("Record {record}: {reason}; skipped.");
    }
    println!("LoTW confirmations: {} records, {} updated QSO, {} unchanged, {} unmatched, {} ambiguous, {} invalid.",
        plan.records, plan.updated_qsos, plan.unchanged, plan.unmatched, plan.ambiguous, plan.invalid);
    if let Some(backup) = backup {
        println!("Backup: {}", backup.display());
        println!("Restart Pancetta to rebuild the logbook index and apply confirmations.");
    } else {
        println!("No logbook changes.");
    }
    Ok(())
}

async fn export_command(args: ExportArgs) -> Result<()> {
    use pancetta_qso::adif::{AdifFile, AdifProcessor};
    use pancetta_qso::adif_export::{plan_export, ExportFilter};
    use std::io::Write;

    let paths = LogbookPaths::new();
    let logbook = args.logbook.unwrap_or_else(|| paths.adif.clone());
    if !logbook.exists() {
        // Only the default logbook path can be awaiting the qso.db migration,
        // and only it is created by running pancetta.
        if logbook != paths.adif {
            anyhow::bail!("Logbook not found at {}.", logbook.display());
        }
        if paths.db.exists() {
            return Err(refuse_unmigrated_index(&logbook, &paths.db, "export"));
        }
        anyhow::bail!(
            "Logbook not found at {}.\nRun pancetta to log some QSOs first.",
            logbook.display()
        );
    }
    let status = |line: &str| {
        if args.output.is_some() {
            println!("{line}");
        } else {
            eprintln!("{line}");
        }
    };
    status(&format!("Reading logbook: {}", logbook.display()));
    let bytes = tokio::fs::read(&logbook)
        .await
        .with_context(|| format!("Cannot read your logbook {}", logbook.display()))?;
    let processor = AdifProcessor::new();
    let filter = ExportFilter {
        since: args.since,
        band: args.band,
        mode: args.mode,
        callsign: args.callsign,
    };
    let plan = plan_export(&processor, &processor.parse_bytes(&bytes), &filter);
    for record in &plan.unreadable {
        let call = record
            .call
            .as_ref()
            .map(|c| format!(" ({})", printable(c)))
            .unwrap_or_default();
        eprintln!(
            "Record {}{}: {}; skipped.",
            record.record_number,
            call,
            printable(&record.reason)
        );
    }
    let mut found = format!("Found {} QSO(s) in logbook", plan.read);
    if !filter.is_empty() {
        let mut filters = Vec::new();
        if let Some(date) = filter.since {
            filters.push(format!("--since {date}"));
        }
        if let Some(band) = filter.band {
            filters.push(format!("--band {band}"));
        }
        if let Some(mode) = &filter.mode {
            filters.push(format!("--mode {}", printable(mode)));
        }
        if let Some(call) = &filter.callsign {
            filters.push(format!("--callsign {}", printable(call)));
        }
        found += &format!("; {} match {}", plan.records.len(), filters.join(" "));
    }
    if !plan.unreadable.is_empty() {
        found += &format!(
            "; skipped {} unreadable record{}",
            plan.unreadable.len(),
            if plan.unreadable.len() == 1 { "" } else { "s" }
        );
    }
    status(&found);
    if plan.records.is_empty() {
        status("Nothing to export.");
        return Ok(());
    }
    let count = plan.records.len();
    let content = processor
        .generate_string(&AdifFile {
            header: Default::default(),
            records: plan.records,
        })
        .context("Failed to generate ADIF")?;
    let destination = if let Some(output) = &args.output {
        // Open without truncating, then compare file identities so symlinks
        // and hard links cannot turn an export into a source-logbook rewrite.
        let source = same_file::Handle::from_path(&logbook)
            .with_context(|| format!("Cannot identify your logbook {}", logbook.display()))?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(output)
            .with_context(|| format!("Failed to open {}", output.display()))?;
        let destination = same_file::Handle::from_file(file.try_clone()?)?;
        anyhow::ensure!(
            source != destination,
            "Output refers to the source logbook {}; choose a different output file.",
            logbook.display()
        );
        file.set_len(0)
            .and_then(|()| file.write_all(content.as_bytes()))
            .with_context(|| format!("Failed to write {}", output.display()))?;
        output.display().to_string()
    } else {
        std::io::stdout()
            .lock()
            .write_all(content.as_bytes())
            .context("Failed to write ADIF to standard output")?;
        "standard output".into()
    };
    status(&format!(
        "Exported {count} QSO(s) to {destination} ({} bytes)",
        content.len()
    ));
    Ok(())
}

/// PAN-574: Opens nothing for writing and takes no instance lock.
async fn stats_command(args: StatsArgs) -> Result<()> {
    use pancetta_qso::adif::AdifProcessor;
    use pancetta_qso::statistics::log_stats;
    let paths = LogbookPaths::new();
    let bytes = match tokio::fs::read(&paths.adif).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if paths.db.exists() {
                return Err(refuse_unmigrated_index(
                    &paths.adif,
                    &paths.db,
                    "stats command",
                ));
            }
            Vec::new()
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Cannot read your logbook {}", paths.adif.display()))
        }
    };
    let processor = AdifProcessor::new();
    let parsed = processor.parse_bytes(&bytes);
    let stats = log_stats(&processor, &parsed, args.since);
    let any_readable = parsed.records.len() > stats.unreadable.len();
    for record in &stats.unreadable {
        let call = record
            .call
            .as_ref()
            .map(|c| format!(" ({})", printable(c)))
            .unwrap_or_default();
        eprintln!(
            "Record {}{}: {}; skipped.",
            record.record_number,
            call,
            printable(&record.reason)
        );
    }
    let empty = stats.total.qsos == 0;
    let empty_line = args.since.filter(|_| any_readable).map_or_else(
        || "no contacts logged".to_string(),
        |date| format!("no contacts logged since {date}"),
    );
    if args.json {
        println!("{}", serde_json::to_string(&stats)?);
        if empty {
            eprintln!("{empty_line}");
        }
    } else if empty {
        println!("{empty_line}");
    } else {
        println!("Logbook: {}", paths.adif.display());
        for line in stats.text_lines() {
            println!("{}", printable(&line));
        }
    }
    Ok(())
}

/// How `pancetta import` ended, which decides the closing lines of
/// [`format_import_report`].
enum ImportOutcome<'a> {
    /// `--dry-run`: nothing was written.
    DryRun,
    /// No new contacts: no backup was made and nothing was written.
    NothingAdded,
    /// The new contacts were appended and indexed; `receipt` is what
    /// `--undo` reads to remove exactly them (PAN-214).
    Added { receipt: &'a Path },
}

/// At most this many unreadable records are listed one by one.
const IMPORT_UNREADABLE_LISTED: usize = 20;

/// How long `pancetta import` (and `--undo`) waits for its turn at the logbook.
const IMPORT_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Which command is waiting for the logbook, for the closing words of its
/// refusals (PAN-214).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    /// `pancetta import <FILE>`.
    Import,
    /// `pancetta import --undo <RECEIPT>`.
    Undo,
}

impl Verb {
    /// `this import` / `this undo`.
    fn task(self) -> &'static str {
        match self {
            Verb::Import => "this import",
            Verb::Undo => "this undo",
        }
    }

    /// What a refusal left as it was.
    fn unchanged(self) -> &'static str {
        match self {
            Verb::Import => "nothing was imported.",
            Verb::Undo => "nothing was changed.",
        }
    }
}

/// The refusal when the logbook lock cannot be opened or taken.
fn cannot_lock(adif: &Path, verb: Verb) -> String {
    format!(
        "Cannot lock your logbook {} for {}; {}",
        adif.display(),
        verb.task(),
        verb.unchanged()
    )
}

/// Wait for the logbook lock, printing the waiting line on the first busy try;
/// refuse, changing nothing, once `wait` passes. The refusal names
/// [`IMPORT_LOCK_WAIT`], the wait both commands use, whatever `wait` is
/// (PAN-214).
async fn wait_for_logbook<'a>(
    lock: &'a LogbookLock,
    adif: &Path,
    wait: std::time::Duration,
    verb: Verb,
) -> Result<LogbookGuard<'a>> {
    let turn = lock
        .lock_within(wait, || {
            println!(
                "Waiting for Pancetta to finish writing to {}...",
                adif.display()
            )
        })
        .await
        .with_context(|| cannot_lock(adif, verb))?;
    turn.ok_or_else(|| {
        anyhow::anyhow!(
            "{} stayed busy for {} seconds (is another `pancetta import` running?); {}",
            adif.display(),
            IMPORT_LOCK_WAIT.as_secs(),
            verb.unchanged()
        )
    })
}

/// The logbook's bytes, or `None` when there is no logbook yet.
fn read_logbook(adif: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(adif) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Cannot read your logbook {}", adif.display())),
    }
}

/// The refusal for an index (`qso.db`) without the logbook (`qsos.adi`) it
/// is built from: startup has not yet moved the log into the logbook.
fn refuse_unmigrated_index(adif: &Path, db: &Path, verb: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "Pancetta has not yet moved your log from {} into {}. Start Pancetta once so it \
         can do that, then run this {verb} again.",
        db.display(),
        adif.display()
    )
}

/// `pancetta import <FILE> [--dry-run]` (PAN-127): append the new contacts
/// from another logger's ADIF file to `~/.pancetta/qsos.adi`, verbatim, and
/// index them into `~/.pancetta/qso.db`. Duplicates and unreadable records
/// are decided by [`pancetta_qso::adif_import::plan_import`]. The plan is
/// made without the logbook lock, so a dry run changes nothing; the lock is
/// then held from re-checking the plan against the logbook, through the
/// verified backup and the receipt, to the append, so no live QSO lands
/// inside the imported block (PAN-214).
async fn import_command(args: ImportArgs) -> Result<()> {
    use pancetta_qso::adif::AdifProcessor;
    use pancetta_qso::adif_import::{plan_import, ImportReceipt, RECEIPT_VERSION};
    use pancetta_qso::adif_log_writer::{prepare_import_block, write_import_block};
    use pancetta_qso::async_database::QsoDatabase;

    let Some(file) = args.file.as_deref() else {
        anyhow::bail!("Name the ADIF file to import, or use --undo <RECEIPT>");
    };
    let LogbookPaths { adif, db, imports } = LogbookPaths::new();
    let processor = AdifProcessor::new();

    let bytes = std::fs::read(file)
        .with_context(|| format!("Cannot read import file {}", file.display()))?;
    let incoming = processor.parse_bytes(&bytes);
    if incoming.records.is_empty() {
        anyhow::bail!(
            "No ADIF records found in {} — is it an ADIF (.adi) file?",
            file.display()
        );
    }

    let adif_exists = adif.exists();
    if !adif_exists && db.exists() {
        return Err(refuse_unmigrated_index(&adif, &db, "import"));
    }

    let logbook_bytes = if adif_exists {
        Some(
            std::fs::read(&adif)
                .with_context(|| format!("Cannot read your logbook {}", adif.display()))?,
        )
    } else {
        None
    };
    let logbook = logbook_bytes.as_deref().map(|b| processor.parse_bytes(b));
    let plan = plan_import(&processor, &incoming, logbook.as_ref());
    print!("{}", format_import_header(file, &adif, &plan, adif_exists));

    if args.dry_run {
        print!("{}", format_import_report(&plan, ImportOutcome::DryRun));
        return Ok(());
    }
    if plan.to_add.is_empty() {
        print!(
            "{}",
            format_import_report(&plan, ImportOutcome::NothingAdded)
        );
        return Ok(());
    }

    // From here to the append, Pancetta's live logging waits for its turn,
    // so the logbook cannot change under the plan (PAN-214).
    let lock = LogbookLock::open(&adif).with_context(|| cannot_lock(&adif, Verb::Import))?;
    let turn = wait_for_logbook(&lock, &adif, IMPORT_LOCK_WAIT, Verb::Import).await?;
    let current = read_logbook(&adif)?;
    let db_existed = db.exists();
    if current.is_none() && db_existed {
        return Err(refuse_unmigrated_index(&adif, &db, "import"));
    }
    let planned = logbook_bytes.as_deref().unwrap_or_default();
    let now = current.as_deref().unwrap_or_default();
    if !now.starts_with(planned) {
        anyhow::bail!(
            "Your logbook {} changed while this import was being planned; nothing was \
             imported. Run the import again.",
            adif.display()
        );
    }
    // Contacts the station logged since the plan was made were never
    // checked for duplicates: replan against them before writing.
    let plan = replan_after_logbook_growth(&processor, &incoming, now, planned, plan);
    if plan.to_add.is_empty() {
        print!(
            "{}",
            format_import_report(&plan, ImportOutcome::NothingAdded)
        );
        return Ok(());
    }

    // Back up before the first write, and check the copy really holds the
    // logbook the plan was checked against. Under the lock nothing else
    // writes it, so the copy must be exactly those bytes.
    let backup = match &current {
        Some(now) => {
            let bak = create_backup(&adif)?;
            let copied = std::fs::read(&bak)
                .with_context(|| format!("Cannot read the backup {}", bak.display()))?;
            if copied != *now {
                anyhow::bail!(
                    "The backup {} does not match your logbook; nothing was imported.",
                    bak.display()
                );
            }
            println!("{}", import_header_line("Backup:", bak.display()));
            Some(bak)
        }
        None => {
            println!("{}", import_header_line("Backup:", "none (new logbook)"));
            None
        }
    };

    // The receipt is on disk before the append, so appended contacts always
    // have one; it is removed again whenever nothing was appended (PAN-214).
    let block = prepare_import_block(&adif, &processor, &plan.to_add)
        .with_context(|| format!("Failed to add contacts to {}", adif.display()))?;
    let receipt = ImportReceipt {
        version: RECEIPT_VERSION,
        logbook: adif.clone(),
        import_file: std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf()),
        imported_at: UtcTimestamp::now(),
        contacts: plan.to_add.len(),
        backup,
        offset: block.offset,
        added: block.added.clone(),
        undone_at: None,
    };
    let receipt_path = write_import_receipt(&imports, &receipt).with_context(|| {
        format!(
            "Cannot save the undo receipt in {}; nothing was imported.",
            imports.display()
        )
    })?;

    // Marked before the first write and cleared only once every new row is
    // indexed (and the index was current to begin with), so an import
    // stopped part-way still gets its index rebuilt at the next start. A
    // marker left by an earlier interrupted import is not ours to clear: its
    // missing rows are not among the ones added here. Nor is ours once an
    // undo or another import has asked for a rebuild while this one indexed.
    let marker = QsoDatabase::rebuild_marker(&db);
    let marker_owner = format!("import {}", receipt_path.display());
    let marked_here = match mark_index_incomplete(&marker, &marker_owner) {
        Ok(created) => created,
        Err(e) => {
            let _ = std::fs::remove_file(&receipt_path);
            return Err(e).with_context(|| format!("Cannot write {}", marker.display()));
        }
    };

    if let Err(e) = write_import_block(&adif, &block) {
        // The write can fail after part of the block (or all of it, on a
        // failed fsync) reached the logbook. The receipt goes only once the
        // logbook is back to what it was before; otherwise it stays, so the
        // operator is not told nothing was added while contacts were.
        // A refusal because the logbook moved (a live QSO written anyway
        // after its wait) wrote nothing, and trimming would drop that QSO.
        let before = block.offset - block.header.as_ref().map_or(0, |h| h.len() as u64);
        let wrote_nothing = matches!(e, pancetta_qso::AdifLogError::LogbookMoved { .. });
        if wrote_nothing || roll_back_import_block(&adif, before, current.is_some()) {
            let _ = std::fs::remove_file(&receipt_path);
            return Err(e).with_context(|| format!("Failed to add contacts to {}", adif.display()));
        }
        let before_import = match &receipt.backup {
            Some(bak) => format!(
                "your logbook as it was before this import is {}",
                bak.display()
            ),
            None => "there was no logbook before this import".to_string(),
        };
        return Err(e).with_context(|| {
            format!(
                "Failed to add contacts to {}, and what was written could not be taken back \
                 out; {before_import}. The import receipt {} was kept.",
                adif.display(),
                receipt_path.display()
            )
        });
    }
    // Indexing can take a while; the station may log again meanwhile.
    drop(turn);
    drop(lock);

    let indexed = index_imported_contacts(&processor, &plan.to_add, &adif, &db, db_existed).await;
    if marked_here && indexed.is_ok() {
        clear_own_index_marker(&adif, &marker, &marker_owner).await;
    }
    print!(
        "{}",
        format_import_report(
            &plan,
            ImportOutcome::Added {
                receipt: &receipt_path,
            },
        )
    );
    if let Err(e) = indexed {
        anyhow::bail!(
            "Your contacts were added to {adif}, but Pancetta's search index {db} could not be \
             updated ({e}). With Pancetta stopped, delete {db}; Pancetta rebuilds it from {adif} \
             at its next start.",
            adif = adif.display(),
            db = db.display(),
        );
    }
    Ok(())
}

/// `logbook` is the logbook as it stands once [`import_command`] holds the
/// lock. When it is longer than `before` — the bytes the plan was built
/// against — the running station completed a QSO after the plan was made
/// that was never checked for duplicates, so the plan is rebuilt against
/// it: an incoming record matching that contact must be skipped, not
/// appended a second time. An unchanged logbook returns the plan as it came
/// (PAN-127, PAN-214).
fn replan_after_logbook_growth(
    processor: &pancetta_qso::adif::AdifProcessor,
    incoming: &pancetta_qso::adif::AdifParse,
    copied: &[u8],
    before: &[u8],
    plan: pancetta_qso::adif_import::ImportPlan,
) -> pancetta_qso::adif_import::ImportPlan {
    if copied.len() <= before.len() {
        return plan;
    }
    let grown = processor.parse_bytes(copied);
    pancetta_qso::adif_import::plan_import(processor, incoming, Some(&grown))
}

/// Take a block write that failed part-way back out of the logbook: under
/// the lock only this import wrote past `before`, so the logbook goes back
/// to exactly that length, or away when it did not exist before the import.
/// Returns whether the logbook is as it was (PAN-214).
fn roll_back_import_block(adif: &Path, before: u64, existed: bool) -> bool {
    let len = match std::fs::metadata(adif) {
        Ok(meta) => meta.len(),
        Err(e) => return !existed && e.kind() == std::io::ErrorKind::NotFound,
    };
    if !existed {
        return std::fs::remove_file(adif).is_ok();
    }
    len == before
        || std::fs::OpenOptions::new()
            .write(true)
            .open(adif)
            .and_then(|file| {
                file.set_len(before)?;
                file.sync_all()
            })
            .is_ok()
}

/// Save `receipt` in `dir` as `import-YYYYMMDD-HHMMSS.json` (UTC, from its
/// `imported_at`), or the first free `-2`, `-3`, ... `-100` variant, and
/// return its path. Like [`create_backup`], each name is created
/// exclusively, so an earlier receipt or a symlink planted at the name is
/// never followed or overwritten; owner-only (0600) on Unix. It is flushed
/// to disk before returning: the append that follows relies on it (PAN-214).
fn write_import_receipt(
    dir: &Path,
    receipt: &pancetta_qso::adif_import::ImportReceipt,
) -> Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    let stem = format!("import-{}", receipt.imported_at.strftime("%Y%m%d-%H%M%S"));
    let json = receipt.to_json();
    for n in 1..=100 {
        let path = if n == 1 {
            dir.join(format!("{stem}.json"))
        } else {
            dir.join(format!("{stem}-{n}.json"))
        };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("Failed to create {}", path.display()))
            }
        };
        if let Err(e) = file
            .write_all(json.as_bytes())
            .and_then(|()| file.sync_all())
        {
            // Ours: created exclusively above.
            let _ = std::fs::remove_file(&path);
            return Err(e).with_context(|| format!("Failed to write {}", path.display()));
        }
        // On Unix a new file's name is durable only once its directory is
        // flushed; best effort, as Windows cannot open a directory.
        #[cfg(unix)]
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
        return Ok(path);
    }
    anyhow::bail!(
        "{stem}.json and {stem}-2.json to {stem}-100.json all exist in {}",
        dir.display()
    )
}

/// Replace the receipt at `path` with `receipt`: written to `<path>.tmp`,
/// flushed, then renamed over, so a crash leaves the old receipt or the new
/// one, never half of one (PAN-214).
fn rewrite_import_receipt(
    path: &Path,
    receipt: &pancetta_qso::adif_import::ImportReceipt,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A leftover (or planted) `.tmp` is removed rather than written through.
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options.open(&tmp).and_then(|mut file| {
        file.write_all(receipt.to_json().as_bytes())?;
        file.sync_all()
    });
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// Why `pancetta import --undo` left the logbook alone (PAN-214).
enum UndoRefusal<'a> {
    /// The receipt is marked undone, at this time.
    AlreadyUndone(UtcTimestamp),
    /// The receipt names `receipt`, not this Pancetta's logbook `logbook`.
    OtherLogbook {
        receipt: &'a Path,
        logbook: &'a Path,
    },
    /// The imported block is no longer in the logbook byte for byte;
    /// `backup` is the logbook as it was before the import, if there was one.
    BlockNotFound { backup: Option<&'a Path> },
}

impl std::fmt::Display for UndoRefusal<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UndoRefusal::AlreadyUndone(at) => write!(
                f,
                "This import was already undone at {}; your logbook was not changed.",
                at.strftime("%Y-%m-%d %H:%M UTC")
            ),
            UndoRefusal::OtherLogbook { receipt, logbook } => write!(
                f,
                "This receipt belongs to the logbook {}, not {}; nothing was changed.",
                receipt.display(),
                logbook.display()
            ),
            UndoRefusal::BlockNotFound { backup } => {
                f.write_str(
                    "Your logbook no longer holds the contacts this import added exactly as \
                     they were added, so they cannot be removed automatically; nothing was \
                     changed.",
                )?;
                match backup {
                    Some(bak) => write!(
                        f,
                        " Your logbook as it was before the import is {}.",
                        bak.display()
                    ),
                    None => f.write_str(" There was no logbook before this import."),
                }
            }
        }
    }
}

/// `pancetta import --undo <RECEIPT>` (PAN-214): remove exactly the block of
/// contacts an earlier import appended, as its receipt recorded it, and keep
/// every contact logged before or after it. It runs while Pancetta does:
/// under the logbook lock it rewrites `qsos.adi` in place, so the station's
/// append handle stays valid, and it marks the index for a rebuild at the
/// next start instead of touching a `qso.db` the station holds.
async fn undo_import_command(receipt_path: PathBuf) -> Result<()> {
    use pancetta_qso::adif::AdifProcessor;
    use pancetta_qso::adif_import::{ImportReceipt, ReceiptError};
    use pancetta_qso::adif_log_writer::{locate_import_block, remove_import_block};
    use pancetta_qso::async_database::QsoDatabase;

    let LogbookPaths { adif, db, .. } = LogbookPaths::new();
    let bytes = std::fs::read(&receipt_path)
        .with_context(|| format!("Cannot read import receipt {}", receipt_path.display()))?;
    let mut receipt = match ImportReceipt::from_json(&bytes) {
        Ok(receipt) => receipt,
        Err(ReceiptError::NotAReceipt(_)) => {
            anyhow::bail!(
                "{} is not a pancetta import receipt",
                receipt_path.display()
            )
        }
        Err(ReceiptError::UnsupportedVersion(version)) => anyhow::bail!(
            "{} is a version {version} import receipt, which this Pancetta cannot undo; \
             nothing was changed.",
            receipt_path.display()
        ),
    };
    if let Some(at) = receipt.undone_at {
        anyhow::bail!("{}", UndoRefusal::AlreadyUndone(at));
    }
    if receipt.logbook != adif {
        anyhow::bail!(
            "{}",
            UndoRefusal::OtherLogbook {
                receipt: &receipt.logbook,
                logbook: &adif,
            }
        );
    }

    let lock = LogbookLock::open(&adif).with_context(|| cannot_lock(&adif, Verb::Undo))?;
    let turn = wait_for_logbook(&lock, &adif, IMPORT_LOCK_WAIT, Verb::Undo).await?;
    let current = read_logbook(&adif)?.unwrap_or_default();
    let Some(at) = locate_import_block(&current, receipt.offset, &receipt.added) else {
        anyhow::bail!(
            "{}",
            UndoRefusal::BlockNotFound {
                backup: receipt.backup.as_deref(),
            }
        );
    };
    let len = receipt.added.len();

    let bak = create_backup(&adif)?;
    let copied =
        std::fs::read(&bak).with_context(|| format!("Cannot read the backup {}", bak.display()))?;
    if copied != current {
        anyhow::bail!(
            "The backup {} does not match your logbook; nothing was changed.",
            bak.display()
        );
    }
    // Marked before the rewrite, so a failure to mark changes nothing; a
    // rebuild of an index that turns out current is harmless. An existing
    // marker is taken over, so an import still indexing (its index may not
    // exist yet) cannot clear it.
    let marker = QsoDatabase::rebuild_marker(&db);
    if db.exists() || marker.exists() {
        mark_index_incomplete(&marker, &format!("undo {}", receipt_path.display()))
            .with_context(|| format!("Cannot write {}; nothing was changed.", marker.display()))?;
    }
    remove_import_block(&adif, &current, at, len).with_context(|| {
        format!(
            "Failed to remove the imported contacts from {}; your logbook as it was before \
             this undo is {}",
            adif.display(),
            bak.display()
        )
    })?;
    drop(turn);
    drop(lock);

    let kept = AdifProcessor::new()
        .parse_bytes(&current[at + len..])
        .records
        .len();
    receipt.undone_at = Some(UtcTimestamp::now());
    let marked = rewrite_import_receipt(&receipt_path, &receipt);
    print!("{}", format_undo_report(&receipt, &adif, &bak, kept));
    if let Err(e) = marked {
        anyhow::bail!(
            "The imported contacts were removed, but {} could not be marked as undone ({e}).",
            receipt_path.display()
        );
    }
    Ok(())
}

/// What `pancetta import --undo` did: the import it undid, the logbook, the
/// copy taken just before the rewrite, and the counts (PAN-214).
fn format_undo_report(
    receipt: &pancetta_qso::adif_import::ImportReceipt,
    adif: &Path,
    backup: &Path,
    kept: usize,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        import_header_line(
            "Import:",
            format!(
                "{} ({}, added {})",
                receipt.import_file.display(),
                count_of(receipt.contacts, "contact", "contacts"),
                receipt.imported_at.strftime("%Y-%m-%d %H:%M UTC")
            )
        )
    );
    let _ = writeln!(out, "{}", import_header_line("Logbook:", adif.display()));
    let _ = writeln!(out, "{}", import_header_line("Backup:", backup.display()));
    out.push('\n');
    let _ = writeln!(out, "  {:<20}{}", "Removed:", receipt.contacts);
    let _ = writeln!(out, "  {:<20}{}", "Logged since, kept:", kept);
    out.push('\n');
    out.push_str(
        "Pancetta drops the removed contacts from its search index and its worked-station history the next time it starts.\n",
    );
    out
}

/// Index the contacts `import_command` just appended. An existing index only
/// gets the new rows: a running Pancetta may hold it open, and a rebuild
/// replaces the file. A missing one is built from the whole logbook, the same
/// way startup rebuilds it.
async fn index_imported_contacts(
    processor: &pancetta_qso::adif::AdifProcessor,
    records: &[pancetta_qso::adif::AdifRecord],
    adif: &Path,
    db: &Path,
    db_existed: bool,
) -> std::result::Result<(), pancetta_qso::async_database::AsyncDatabaseError> {
    use pancetta_qso::async_database::QsoDatabase;
    if db_existed {
        let index = QsoDatabase::open(db).await?;
        let inserted = index.insert_adif_records(processor, records).await;
        index.close().await;
        inserted?;
    } else {
        QsoDatabase::replay_from_adif(db, adif).await?.close().await;
    }
    Ok(())
}

/// Create the index's rebuild marker holding `owner`, and flush it to disk.
/// Returns whether this call created it; `false` means one was already there,
/// and `owner` then replaces what it held, so whoever created it sees that a
/// later rebuild request arrived and leaves it for the next start. Callers
/// hold the logbook lock (PAN-214).
fn mark_index_incomplete(marker: &Path, owner: &str) -> std::io::Result<bool> {
    // A new logbook's directory may not exist yet.
    let dir = marker.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let created = match write_marker_file(marker, owner) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Taken over by renaming a new file onto it, so a symlink planted
            // at the marker is replaced, never followed, and the marker never
            // reads as empty.
            let mut tmp = marker.as_os_str().to_owned();
            tmp.push(".tmp");
            let tmp = PathBuf::from(tmp);
            let _ = std::fs::remove_file(&tmp);
            write_marker_file(&tmp, owner)?;
            if let Err(e) = std::fs::rename(&tmp, marker) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            false
        }
        Err(e) => return Err(e),
    };
    // On Unix a new or renamed file's name is durable only once its
    // directory is flushed; best effort, as Windows cannot open a directory.
    #[cfg(unix)]
    let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    Ok(created)
}

/// Create `path` exclusively, holding `owner` and a newline (so a torn write
/// never reads as a whole owner), flushed to disk.
fn write_marker_file(path: &Path, owner: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(format!("{owner}\n").as_bytes())?;
    file.sync_all()
}

/// Remove the rebuild marker `import_command` created, but only while it
/// still holds `owner`: an undo or another import that asked for a rebuild
/// while this import indexed rewrote it, and the index then still holds
/// contacts the logbook lost, or misses some it gained. Checked and removed
/// under the logbook lock, which every rebuild request holds; when the lock
/// stays busy, the marker is left and the next start rebuilds the index,
/// which is harmless (PAN-214).
async fn clear_own_index_marker(adif: &Path, marker: &Path, owner: &str) {
    let Ok(lock) = LogbookLock::open(adif) else {
        return;
    };
    let Ok(Some(_turn)) = lock.lock_within(IMPORT_LOCK_WAIT, || {}).await else {
        return;
    };
    if std::fs::read(marker).is_ok_and(|held| held == format!("{owner}\n").as_bytes()) {
        let _ = std::fs::remove_file(marker);
    }
}

/// One `Import file:` / `Logbook:` / `Backup:` line, values aligned.
fn import_header_line(label: &str, value: impl std::fmt::Display) -> String {
    format!("{:<13}{}", label, value)
}

/// `1 record`, `2 records`.
fn count_of(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Text from the import file or the logbook (a CALL, a BAND, a parser
/// message quoting a field spec) with control characters escaped, so a
/// crafted file cannot drive the terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The `Import file:` and `Logbook:` lines, plus a warning when logbook
/// records could not be read (and so were not used to find duplicates).
fn format_import_header(
    file: &Path,
    adif: &Path,
    plan: &pancetta_qso::adif_import::ImportPlan,
    logbook_exists: bool,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let records = count_of(plan.records_in_file, "record", "records");
    let _ = writeln!(
        out,
        "{}",
        import_header_line("Import file:", format!("{} ({records})", file.display()))
    );
    let logbook = if logbook_exists {
        count_of(plan.logbook_contacts, "contact", "contacts")
    } else {
        "new".to_string()
    };
    let _ = writeln!(
        out,
        "{}",
        import_header_line("Logbook:", format!("{} ({logbook})", adif.display()))
    );
    if plan.logbook_unreadable > 0 {
        let _ = writeln!(
            out,
            "Warning: {} record(s) in your logbook could not be read and were not used to \
             find duplicates.",
            plan.logbook_unreadable
        );
    }
    out
}

/// The counts, the records that could not be read (the first
/// [`IMPORT_UNREADABLE_LISTED`]) and the closing lines, starting with the
/// blank line that separates them from the header.
fn format_import_report(
    plan: &pancetta_qso::adif_import::ImportPlan,
    outcome: ImportOutcome<'_>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("\n");
    let added_label = if matches!(outcome, ImportOutcome::DryRun) {
        out.push_str("Dry run: nothing was changed.\n");
        "Would add:"
    } else {
        "Added:"
    };
    let _ = writeln!(out, "  {:<20}{}", added_label, plan.to_add.len());

    let duplicates = plan.duplicates_in_logbook + plan.duplicates_in_file;
    let _ = write!(out, "  {:<20}{}", "Duplicates skipped:", duplicates);
    let mut detail = Vec::new();
    if plan.duplicates_in_logbook > 0 {
        detail.push(format!(
            "{} already in your logbook",
            plan.duplicates_in_logbook
        ));
    }
    if plan.duplicates_in_file > 0 {
        detail.push(format!("{} repeated in the file", plan.duplicates_in_file));
    }
    if !detail.is_empty() {
        let _ = write!(out, "  ({})", detail.join(", "));
    }
    out.push('\n');
    let _ = writeln!(out, "  {:<20}{}", "Could not read:", plan.unreadable.len());

    if !plan.unreadable.is_empty() {
        out.push_str("\nRecords that could not be read:\n");
        for record in plan.unreadable.iter().take(IMPORT_UNREADABLE_LISTED) {
            let reason = printable(&record.reason);
            let _ = match &record.call {
                Some(call) => writeln!(
                    out,
                    "  record {} ({}): {reason}",
                    record.record_number,
                    printable(call)
                ),
                None => writeln!(out, "  record {}: {reason}", record.record_number),
            };
        }
        if plan.unreadable.len() > IMPORT_UNREADABLE_LISTED {
            let _ = writeln!(
                out,
                "  ...and {} more",
                plan.unreadable.len() - IMPORT_UNREADABLE_LISTED
            );
        }
    }

    out.push('\n');
    match outcome {
        ImportOutcome::DryRun => {
            let _ = match plan.to_add.len() {
                0 => writeln!(out, "Nothing to add."),
                1 => writeln!(out, "Run again without --dry-run to add this contact."),
                n => writeln!(
                    out,
                    "Run again without --dry-run to add these {n} contacts."
                ),
            };
        }
        ImportOutcome::NothingAdded => {
            out.push_str("Nothing to add; your logbook was not changed.\n");
        }
        ImportOutcome::Added { receipt } => {
            out.push_str(
                "Pancetta loads the imported contacts into its worked-station history the \
                 next time it starts.\n",
            );
            let _ = writeln!(
                out,
                "To undo this import, run: pancetta import --undo {}",
                shell_arg(receipt)
            );
            out.push_str(
                "Undoing removes only what this import added; contacts Pancetta logs in the \
                 meantime stay in your logbook.\n",
            );
        }
    }
    out
}

/// `path` as one shell argument: bare when it holds only
/// `[A-Za-z0-9._/\:-]`, otherwise in double quotes (a Windows profile
/// directory with a space) (PAN-214).
fn shell_arg(path: &Path) -> String {
    let text = path.display().to_string();
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/\\:-".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text
    } else {
        format!("\"{text}\"")
    }
}

async fn test_audio_command(_args: TestAudioArgs) -> Result<()> {
    // Listing is the whole command; `--list` stays for existing scripts and docs.
    // `pancetta doctor` checks the configured input's level (PAN-334).
    list_audio_devices();
    Ok(())
}

/// Print the available audio input and output devices, flagging the system
/// default in each list. Backs the `pancetta test-audio --list` command and
/// the misconfig hint shown when TX audio is routed to the system default
/// output instead of an explicit rig CODEC.
fn list_audio_devices() {
    let inputs = pancetta_audio::device::list_input_devices();
    let outputs = pancetta_audio::device::list_output_devices();

    println!("Audio input devices:");
    if inputs.is_empty() {
        println!("  (none found)");
    } else {
        for (name, is_default) in &inputs {
            let mark = if *is_default { " (system default)" } else { "" };
            println!("  - {name}{mark}");
        }
    }

    println!();
    println!("Audio output devices:");
    if outputs.is_empty() {
        println!("  (none found)");
    } else {
        for (name, is_default) in &outputs {
            let mark = if *is_default { " (system default)" } else { "" };
            println!("  - {name}{mark}");
        }
    }

    println!();
    println!(
        "Set the rig's CODEC in ~/.pancetta/pancetta.toml under [audio] \
         input_device / output_device."
    );
}

async fn config_command(args: ConfigArgs, cli: &Cli) -> Result<()> {
    if args.validate {
        return config_validate(cli);
    }

    if args.show {
        // Same non-interactive loader as `--validate`: never runs a wizard,
        // and a config file that fails to load is an error naming it. The
        // loader is deliberately unvalidated, so validate here: a config that
        // startup rejects must not exit 0 from `--show` either.
        let (config, report) = load_config_report(cli)?;
        for w in &report.warnings {
            eprintln!("WARNING: {w}");
        }
        config.validate()?;
        println!("{}", config.summary());
        return Ok(());
    }

    if let Some(output_path) = args.generate {
        // The same header-annotated, drift-tested text as
        // pancetta-config/defaults.toml (no random [metadata] block), written
        // owner-only into a created-if-missing directory like every other
        // config save.
        Config::save_defaults_toml(&output_path)
            .with_context(|| format!("Failed to write {}", output_path.display()))?;
        println!("Generated default configuration: {}", output_path.display());
        info!("Default configuration saved to: {}", output_path.display());
        return Ok(());
    }

    println!("Use --help for config command options");
    Ok(())
}

async fn info_command() -> Result<()> {
    println!("Pancetta System Information");
    println!("===========================");
    println!("Version: {}", env!("CARGO_PKG_VERSION"));
    println!("Commit: {}", env!("PANCETTA_GIT_SHA"));
    println!("Build date: {}", env!("PANCETTA_BUILD_DATE"));
    println!("Target: {}", env!("PANCETTA_BUILD_TARGET"));
    println!(
        "Build profile: {}",
        pancetta_lib::build_profile::profile_label(pancetta_lib::build_profile::BUILD_PROFILE)
    );
    println!();

    // System information
    println!("System:");
    println!("  OS: {}", std::env::consts::OS);
    println!("  Architecture: {}", std::env::consts::ARCH);
    println!("  CPU cores: {}", num_cpus::get());
    #[cfg(target_os = "macos")]
    println!(
        "  {}",
        mic_access::identity_line(mic_access::embedded_identity().as_ref())
    );
    println!();

    // Component versions
    println!("Components:");
    println!("  pancetta-dsp: {}", pancetta_dsp::VERSION);
    println!(
        "  ft8_lib C decoder: {}",
        if pancetta_ft8::ft8lib_is_available() {
            "native-C"
        } else {
            "STUB (pure-Rust only — degraded decode recall; fix: git submodule update --init, then rebuild)"
        }
    );
    println!();

    // Audio devices require the audio subsystem — enumerate via `pancetta test-audio --list`.
    println!("Audio devices: (run `pancetta test-audio --list`)");

    Ok(())
}

async fn benchmark_decode_command(args: BenchmarkDecodeArgs) -> Result<()> {
    use pancetta_ft8::benchmark::{compare_results, decode_wav_to_results, BenchmarkResult};
    use std::path::Path;

    let path = Path::new(&args.path);

    // Collect WAV files to process
    let wav_files: Vec<String> = if path.is_dir() {
        let mut files: Vec<String> = std::fs::read_dir(path)
            .with_context(|| format!("Cannot read directory: {}", args.path))?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("wav") {
                    p.to_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
            .collect();
        files.sort();
        files
    } else {
        vec![args.path.clone()]
    };

    if wav_files.is_empty() {
        eprintln!("No WAV files found at: {}", args.path);
        std::process::exit(1);
    }

    // Decode each file
    let mut results: Vec<BenchmarkResult> = Vec::new();
    for wav_path in &wav_files {
        eprint!("Decoding {} ...", wav_path);
        match decode_wav_to_results(wav_path) {
            Ok(result) => {
                eprintln!(
                    " pancetta={} ft8lib={} ({:.0}ms)",
                    result.pancetta_decodes.len(),
                    result.ft8lib_decodes.len(),
                    result.processing_time_ms
                );
                results.push(result);
            }
            Err(e) => {
                eprintln!(" ERROR: {}", e);
            }
        }
    }

    // Aggregate and report
    let summary = compare_results(&results);

    match args.format.as_str() {
        "json" => {
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        _ => {
            println!();
            println!("=== Decoder Benchmark Summary ===");
            println!("Files processed : {}", summary.total_files);
            println!("Pancetta decodes: {}", summary.pancetta_total);
            println!("ft8_lib decodes : {}", summary.ft8lib_total);
            println!("Both decoded    : {}", summary.both_decoded);
            println!("Pancetta only   : {}", summary.pancetta_only);
            println!("ft8_lib only    : {}", summary.ft8lib_only);
            println!("Parity          : {:.1}%", summary.parity_percent);

            if !summary.per_file.is_empty() {
                println!();
                println!("Per-file breakdown:");
                for r in &summary.per_file {
                    println!(
                        "  {} — pancetta={} ft8lib={} ({:.0}ms)",
                        r.file_path,
                        r.pancetta_decodes.len(),
                        r.ft8lib_decodes.len(),
                        r.processing_time_ms
                    );
                }
            }
        }
    }

    Ok(())
}

/// Load the effective configuration for `config --validate` / `--show`
/// WITHOUT validating it and WITHOUT any wizard (PAN-90): the explicit
/// `--config` file if given, else every file on the default search path.
/// A config file that exists but fails to load is an error naming it.
fn load_config_report(
    cli: &Cli,
) -> Result<(Config, pancetta_config::LoadReport), pancetta_config::ConfigError> {
    match &cli.config {
        Some(path) => Config::load_from_file_with_report(path),
        None => discovered_config_unvalidated(cli.data_dir.as_deref()),
    }
}

/// Discover and merge config files without `--config` (PAN-376): with
/// `--data-dir` the data directory is the only search directory, otherwise
/// the default six-place search. Embedded defaults and `PANCETTA_*`
/// environment overrides apply either way.
fn discovered_config_with_warnings_and_files(
    data_dir: Option<&Path>,
) -> pancetta_config::ConfigResult<(Config, Vec<String>, Vec<PathBuf>)> {
    match data_dir {
        Some(dir) => Config::load_from_dir_with_warnings_and_files(dir),
        None => Config::load_default_with_warnings_and_files(),
    }
}

/// Like [`discovered_config_with_warnings_and_files`], without validation and with the
/// load report `config --validate` prints.
fn discovered_config_unvalidated(
    data_dir: Option<&Path>,
) -> pancetta_config::ConfigResult<(Config, pancetta_config::LoadReport)> {
    match data_dir {
        Some(dir) => Config::load_from_dir_unvalidated(dir),
        None => Config::load_default_unvalidated(),
    }
}

/// How to spell a `pancetta` command in a hint: with `--data-dir D` when the
/// operator gave one (PAN-376), so the hint acts on the same station.
fn pancetta_invocation(data_dir: Option<&Path>) -> String {
    match data_dir {
        // Quote a path with whitespace so the hint still pastes as one
        // argument.
        Some(dir) if dir.to_string_lossy().contains(char::is_whitespace) => {
            format!("pancetta --data-dir \"{}\"", dir.display())
        }
        Some(dir) => format!("pancetta --data-dir {}", dir.display()),
        None => "pancetta".to_string(),
    }
}

/// `pancetta config --validate` (PAN-90): report which file(s) were read
/// (or that none was found), any load warnings, then validate. Exits
/// non-zero (via `Err`) on any load or validation failure; never prompts.
fn config_validate(cli: &Cli) -> Result<()> {
    let (config, report) = match load_config_report(cli) {
        Ok(pair) => pair,
        Err(e) => {
            if let pancetta_config::ConfigError::FileLoad { path, .. } = &e {
                println!("Config file: {} — FAILED TO LOAD", path.display());
            }
            println!("Configuration validation: FAIL");
            error!("Configuration error: {}", e);
            return Err(e.into());
        }
    };
    print!(
        "{}",
        format_load_report(
            &report,
            &default_pancetta_toml_path(),
            cli.data_dir.as_deref()
        )
    );
    match config.validate() {
        Ok(()) => {
            println!("Configuration validation: PASS");
            info!("Configuration is valid");
            Ok(())
        }
        Err(e) => {
            println!("Configuration validation: FAIL");
            error!("Configuration error: {}", e);
            Err(e.into())
        }
    }
}

/// The operator-facing "what did this load read" text printed by
/// `config --validate`: the file(s) in merge order, or -- when none was
/// found -- every directory searched plus a note that built-in defaults
/// apply; then any load warnings as `WARNING:` lines.
fn format_load_report(
    report: &pancetta_config::LoadReport,
    default_path: &Path,
    data_dir: Option<&Path>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if report.files.is_empty() {
        let _ = writeln!(
            out,
            "No config file found. Searched these directories (lowest to highest \
             precedence) for pancetta.toml, config.toml, pancetta.json, config.json:"
        );
        for dir in &report.searched {
            let _ = writeln!(out, "  {}", dir.display());
        }
        let _ = writeln!(
            out,
            "Using built-in defaults (callsign N0CALL). Run `{} setup` to create {}.",
            pancetta_invocation(data_dir),
            default_path.display()
        );
    } else {
        for file in &report.files {
            let _ = writeln!(out, "Config file: {}", file.display());
        }
        if report.files.len() > 1 {
            let _ = writeln!(out, "(later files override earlier ones)");
        }
    }
    for w in &report.warnings {
        let _ = writeln!(out, "WARNING: {w}");
    }
    out
}

async fn load_configuration(cli: &Cli) -> Result<Config> {
    let (config, _warnings, _files) = load_configuration_with_warnings(cli).await?;
    Ok(config)
}

/// The default `pancetta.toml` location used when no `--config <path>` is
/// given -- `pancetta.toml` in the data directory (`~/.pancetta` unless
/// `--data-dir`, PAN-376).
fn default_pancetta_toml_path() -> PathBuf {
    pancetta_core::data_dir::current().join("pancetta.toml")
}

/// The `--config <path>` if the operator passed one, else the default
/// `pancetta.toml` location -- WITHOUT resolving symlinks. The exact same
/// raw path `load_configuration_with_warnings` passes to
/// `Config::load_from_file`. Shared by `config_write_path` (which makes it
/// absolute without resolving symlinks) and
/// `config_write_is_toml` (which must NOT resolve symlinks -- see its own
/// doc comment).
fn config_raw_path(cli: &Cli) -> PathBuf {
    cli.config
        .clone()
        .unwrap_or_else(default_pancetta_toml_path)
}

/// PAN-62: the config file the rig-picker/bookmark handlers
/// (`tui_relay.rs`'s SelectDevice/SelectRig/SaveRigBookmark/
/// DeleteRigBookmark) persist to -- the explicit `--config <path>` if the
/// operator passed one, matching what `load_configuration_with_warnings`
/// actually loaded from; otherwise the same default `pancetta.toml`
/// location that function falls back to.
///
/// PAN-200: keep the as-given path, made absolute without resolving a
/// symlink. The TUI write worker resolves the current target for each save,
/// so a repointed link is followed. Its atomic rename still replaces the
/// target rather than the link (PAN-62 review round 1). A missing default
/// config on first run remains writable at its original path.
fn config_write_path(cli: &Cli) -> PathBuf {
    let raw = config_raw_path(cli);
    std::path::absolute(&raw).unwrap_or(raw)
}

/// Whether the rig-picker/bookmark handlers may persist at all -- `false`
/// for a JSON `--config` file, since the targeted setters
/// (`set_audio_devices_in_file` etc.) only understand TOML.
///
/// PAN-62 review round 2 (Codex P1): format MUST be detected from
/// `config_raw_path` (the same raw path `load_configuration_with_warnings`
/// actually parsed), never the current target of `config_write_path` --
/// a symlink whose own name's extension disagrees with its real target's
/// extension (e.g. `pancetta.toml` -> `managed-config.json`, containing
/// genuinely valid TOML) would otherwise be misclassified: the picker
/// would reject a config that actually loaded fine.
///
/// Computed ONCE here at startup, not per-keypress inside `tui_relay.rs`'s
/// relay loop (round 2's second P1: that loop must never perform
/// synchronous disk I/O, since it also services
/// OperatorEmergencyStop/StopTx/TogglePtt/AbortQso and a stalled
/// filesystem would suspend all of them).
fn config_write_is_toml(cli: &Cli) -> bool {
    !pancetta_config::path_is_json_format(&config_raw_path(cli))
}

/// Like [`load_configuration`] but also returns non-fatal config-load warnings
/// (e.g. an unknown section or misspelled key). The warnings are printed to
/// the console here and also returned so they can be surfaced in the TUI. A
/// config file that fails to load is an error, never a warning (PAN-90).
async fn load_configuration_with_warnings(
    cli: &Cli,
) -> Result<(Config, Vec<String>, Vec<PathBuf>)> {
    let mut loaded_files = Vec::new();
    let (mut config, warnings) = if let Some(config_path) = &cli.config {
        // PAN-90: the warnings-returning loader, so an explicit `--config`
        // file's unknown-key warnings reach the console and the TUI too.
        Config::load_from_file_with_warnings(config_path)
            .with_context(|| format!("Failed to load config from {}", config_path.display()))?
    } else {
        match discovered_config_with_warnings_and_files(cli.data_dir.as_deref()) {
            Ok((config, warnings, files)) => {
                loaded_files = files;
                (config, warnings)
            }
            Err(e)
                if offer_wizard_on_load_failure(
                    cli.headless,
                    cli.wav.is_some(),
                    cli.replay.is_some(),
                    std::io::stdin().is_terminal(),
                ) =>
            {
                eprintln!();
                eprintln!("ERROR: your saved configuration failed to load:");
                eprintln!("  {e}");
                let Some(failed_path) = config_file_to_repair(&e, cli.data_dir.as_deref()) else {
                    eprintln!(
                        "Could not tell which config file to fix; run \
                         `{} config --validate` to list them and edit by hand.",
                        pancetta_invocation(cli.data_dir.as_deref())
                    );
                    return Err(anyhow::anyhow!(e)).context("Failed to load default configuration");
                };
                eprintln!("  (file: {})", failed_path.display());
                eprintln!();
                if prompt_yes_no(
                    "Re-run first-time setup? (overwrites the broken config on save)",
                    false,
                )? {
                    let defaults = Config::default();
                    // Pass the actual failed file so saving can back it up.
                    // JSON recovery writes a sibling TOML file that discovery
                    // selects before JSON in the same search directory.
                    match run_first_time_setup(&defaults, &failed_path, true)? {
                        Some(fixed) => {
                            // Codex P1 on #705: keep the contributing files, so F7/F8
                            // saves go to the recovered source that wins, not a fallback.
                            let (config, warnings, files) = config_after_recovery(fixed, || {
                                discovered_config_with_warnings_and_files(cli.data_dir.as_deref())
                            });
                            loaded_files = files;
                            (config, warnings)
                        }
                        None => {
                            return Err(anyhow::anyhow!(e))
                                .context("Failed to load default configuration")
                        }
                    }
                } else {
                    eprintln!("Edit the file by hand, or delete it to start fresh.");
                    return Err(anyhow::anyhow!(e)).context("Failed to load default configuration");
                }
            }
            Err(e) => {
                return Err(anyhow::anyhow!(e)).context("Failed to load default configuration")
            }
        }
    };

    // Surface load warnings (unknown sections/keys) to the console at startup
    // so a typo is never a silent no-op.
    for w in &warnings {
        // A JSON console prints the `warn!` itself; a plain copy would break
        // its one-object-per-line stream (PAN-334).
        if !cli.json_console() {
            eprintln!("WARNING: {w}");
        }
        warn!("{w}");
    }

    // First-run setup: if callsign is still the default, prompt the user.
    // Only run when stdin is a TTY — non-interactive invocations (config --show,
    // piped input) must not trigger the wizard or overwrite the config.
    // `--wav` and `--replay` are both file-fed, unattended runs (scripted demos,
    // VHS recordings, integration tests): a modal wizard would hijack them even
    // on a TTY, so both suppress it.
    let is_interactive = std::io::stdin().is_terminal();
    if config.station.callsign == "N0CALL"
        && !cli.headless
        && cli.wav.is_none()
        && cli.replay.is_none()
        && is_interactive
    {
        if let Some(updated) = run_first_time_setup(&config, &default_pancetta_toml_path(), false)?
        {
            config = updated;
        }
    }

    Ok((config, warnings, loaded_files))
}

/// The de-brick wizard offer fires only for interactive TUI launches —
/// exactly the same gate as the first-run wizard's `is_interactive` check.
/// `wav`/`replay` are file-fed unattended modes; neither may be interrupted
/// by a prompt.
fn offer_wizard_on_load_failure(
    headless: bool,
    wav: bool,
    replay: bool,
    interactive: bool,
) -> bool {
    !headless && !wav && !replay && interactive
}

/// The config file the de-brick wizard should rewrite for load error `e`:
/// the file that failed to load or, when the merged config failed
/// validation, the one discovered file that fails validation on its own.
/// `None` when no single file can be blamed (several invalid files, an
/// invalid environment override, or a failure only the merge produces).
fn config_file_to_repair(
    e: &pancetta_config::ConfigError,
    data_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let pancetta_config::ConfigError::FileLoad { path, .. } = e {
        return Some(path.clone());
    }
    let (_, report) = discovered_config_unvalidated(data_dir).ok()?;
    sole_invalid_config_file(&report.files)
}

/// The configuration to run on after the de-brick wizard: every discovered
/// file reloaded through `reload`, i.e. exactly what the next start reads, so
/// the other valid files' settings apply now and not only after a restart.
/// A warning names the sections where other files change the wizard's
/// `fixed` values. When the reload still fails (the operator declined to
/// save, or another file is broken too) this warns and falls back to `fixed`.
/// The reload's contributing files come back in precedence order, so live
/// targeted writes (TX drive) reach the file that won; the fallback has none
/// and those writes use the default config path.
fn config_after_recovery(
    fixed: Config,
    reload: impl FnOnce() -> pancetta_config::ConfigResult<(Config, Vec<String>, Vec<PathBuf>)>,
) -> (Config, Vec<String>, Vec<PathBuf>) {
    match reload() {
        Ok((config, mut warnings, files)) => {
            let changed = sections_that_differ(&fixed, &config);
            if !changed.is_empty() {
                warnings.push(format!(
                    "Other config files change {} after setup; this session uses the \
                     merged values (run `pancetta config --validate` to list the files read)",
                    changed.join(", ")
                ));
            }
            (config, warnings, files)
        }
        Err(e) => (
            fixed,
            vec![format!(
                "The configuration on disk still does not load ({e}); this session runs \
                 on the setup values only"
            )],
            Vec::new(),
        ),
    }
}

/// Top-level sections (`[station]`, `[audio]`, ...) whose values differ
/// between `a` and `b`. `metadata` is ignored.
fn sections_that_differ(a: &Config, b: &Config) -> Vec<String> {
    let (Ok(serde_json::Value::Object(a)), Ok(serde_json::Value::Object(b))) =
        (serde_json::to_value(a), serde_json::to_value(b))
    else {
        return Vec::new();
    };
    a.iter()
        .filter(|(k, v)| k.as_str() != "metadata" && b.get(k.as_str()) != Some(*v))
        .map(|(k, _)| format!("[{k}]"))
        .collect()
}

/// The only one of `files` that does not load and validate on its own.
fn sole_invalid_config_file(files: &[PathBuf]) -> Option<PathBuf> {
    let mut invalid = files.iter().filter(|p| {
        Config::load_from_file(p)
            .and_then(|c| c.validate())
            .is_err()
    });
    let first = invalid.next()?;
    invalid.next().is_none().then(|| first.clone())
}

/// Interactive first-run setup wizard.
/// Prompts for callsign, grid square, and saves the config file to
/// `config_path` (a sibling TOML file when recovering JSON). `from_defaults`
/// is set when `config` did not come from `config_path` (de-brick recovery):
/// saving then always keeps the existing file as a backup.
fn run_first_time_setup(
    config: &Config,
    config_path: &Path,
    from_defaults: bool,
) -> Result<Option<Config>> {
    let save_path = wizard_save_path(config_path);
    println!();
    println!("=== Pancetta First-Run Setup ===");
    println!();
    println!("No station configuration found. Let's set up the basics.");
    println!("(Press Enter to skip any field and use the default.)");
    println!();

    let mut new_config = config.clone();
    setup_station(&mut new_config)?;

    // Audio-device setup is the #1 cause of a silent "I see no decodes" first
    // run (wrong/default input, or TX audio routed to laptop speakers). Offer it
    // right here in the first-run flow rather than only via `pancetta setup`.
    if prompt_yes_no(
        "Configure audio input/output devices now? (recommended)",
        true,
    )? {
        setup_audio(&mut new_config)?;
    }

    // Rig / CAT control — the other half of the on-air path. Skippable:
    // decode-only needs no rig, and the rig interface stays disabled by
    // default (safe-by-default posture). Reuses the exact same helpers as
    // `pancetta setup`, including serial-port enumeration.
    if prompt_yes_no(
        "Configure rig CAT control now? (skip = decode-only for now)",
        false,
    )? {
        setup_rig(&mut new_config)?;
        if new_config.rig.interface.enabled {
            setup_ptt(&mut new_config)?;
            setup_frequency(&mut new_config)?;
        }
    }

    if let Err(e) = new_config.validate() {
        println!();
        println!("WARNING: configuration is still invalid ({e}).");
        println!("Not saving — fix the value and re-run, or edit the file by hand.");
        return Ok(None);
    }

    if prompt_yes_no(
        &format!("Save configuration to {}?", save_path.display()),
        true,
    )? {
        if let Some(config_dir) = save_path.parent() {
            if !config_dir.as_os_str().is_empty() {
                std::fs::create_dir_all(config_dir)?;
            }
        }
        let backup = persist_wizard_config(&new_config, config_path, from_defaults)?;
        print_backup_notice(backup.as_deref());
        println!("Configuration saved to {}", save_path.display());
    }

    println!();
    println!(
        "Station: {} / {} / {}W",
        new_config.station.callsign, new_config.station.grid_square, new_config.station.power_watts
    );
    if new_config.rig.interface.enabled {
        println!(
            "Rig:     {} on {} @ {} (PTT: {})",
            new_config.rig.model,
            new_config.rig.interface.port,
            new_config.rig.interface.baud_rate,
            wizard_ptt_summary(&new_config.rig.ptt)
        );
        println!("         Verify the link any time with: pancetta test-rig");
    } else if matches!(
        new_config.rig.ptt.method,
        pancetta_config::rig::PttMethod::Vox
    ) {
        // PAN-618: a rig-off VOX profile keys on audio; the dial is set by
        // hand (Shift+F).
        println!("Rig:     disabled");
        println!("PTT:     {}", wizard_ptt_summary(&new_config.rig.ptt));
    } else {
        println!("Rig:     not configured — decode-only (no PTT).");
        println!("         To set up CAT later: pancetta setup");
    }
    println!("Setup complete! Starting Pancetta...");
    println!();

    Ok(Some(new_config))
}

// ---------------------------------------------------------------------------
// Setup wizard helpers
// ---------------------------------------------------------------------------

fn prompt_line(prompt: &str) -> Result<String> {
    use std::io::{self, Write};
    print!("{}", prompt);
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input.trim().to_string())
}

fn prompt_yes_no(prompt: &str, default_yes: bool) -> Result<bool> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    let input = prompt_line(&format!("{} {}: ", prompt, hint))?;
    if input.is_empty() {
        return Ok(default_yes);
    }
    Ok(input.to_lowercase().starts_with('y'))
}

fn prompt_choice(prompt: &str, max: usize) -> Result<Option<usize>> {
    let input = prompt_line(prompt)?;
    if input.is_empty() {
        return Ok(None);
    }
    match input.parse::<usize>() {
        Ok(n) if n >= 1 && n <= max => Ok(Some(n)),
        _ => {
            println!("  Invalid choice, keeping current setting.");
            Ok(None)
        }
    }
}

/// Maidenhead normalization: field+square uppercase (chars 0-3), subsquare
/// lowercase (chars 4-5), extended digits (6-7) untouched. Matches what
/// `pancetta-config`'s `validate_grid_square` requires.
fn normalize_grid(raw: &str) -> String {
    raw.trim()
        .char_indices()
        .map(|(i, c)| {
            if i < 4 {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum StationField {
    Callsign,
    Grid,
}

/// Apply a station-field edit on a clone and run full config validation.
/// Returns the updated Config on success, a user-facing message on failure.
/// Field-level validators in pancetta-config are private by design; whole-
/// config validate() is the public contract.
fn try_set_station_field(
    config: &Config,
    field: StationField,
    value: &str,
) -> std::result::Result<Config, String> {
    let mut candidate = config.clone();
    match field {
        StationField::Callsign => {
            candidate.station.callsign = value.trim().to_uppercase();
        }
        StationField::Grid => {
            candidate.station.grid_square = normalize_grid(value);
        }
    }
    candidate
        .validate()
        .map_err(|e| format!("{e}"))
        .map(|()| candidate)
}

fn setup_station(config: &mut Config) -> Result<()> {
    println!("--- Station ---");
    println!();

    loop {
        let input = prompt_line(&format!("  Callsign [{}]: ", config.station.callsign))?;
        if input.is_empty() {
            break;
        }
        match try_set_station_field(config, StationField::Callsign, &input) {
            Ok(updated) => {
                *config = updated;
                break;
            }
            Err(e) => {
                println!("  Invalid callsign ({e}). Example: K5ARH — try again or Enter to skip.")
            }
        }
    }

    loop {
        let input = prompt_line(&format!("  Grid square [{}]: ", config.station.grid_square))?;
        if input.is_empty() {
            break;
        }
        match try_set_station_field(config, StationField::Grid, &input) {
            Ok(updated) => {
                *config = updated;
                break;
            }
            Err(e) => println!(
                "  Invalid grid ({e}). Example: FN42 or FN42ab — try again or Enter to skip."
            ),
        }
    }

    let input = prompt_line(&format!(
        "  TX power watts [{}]: ",
        config.station.power_watts
    ))?;
    if !input.is_empty() {
        if let Ok(p) = input.parse::<u32>() {
            config.station.power_watts = p;
        } else {
            println!("  Invalid number, keeping {}W.", config.station.power_watts);
        }
    }

    println!();
    Ok(())
}

fn setup_audio(config: &mut Config) -> Result<()> {
    println!("--- Audio Devices ---");
    println!();

    match pancetta_audio::device::AudioDeviceManager::new() {
        Ok(mgr) => {
            let devices = mgr.list_devices();

            // Input devices
            let inputs: Vec<_> = devices
                .iter()
                .filter(|(_, info)| info.supports_input)
                .collect();
            if inputs.is_empty() {
                println!("  No input devices found.");
            } else {
                println!("  Input devices:");
                for (i, (_, info)) in inputs.iter().enumerate() {
                    let marker = if info.is_default_input {
                        " (system default)"
                    } else {
                        ""
                    };
                    println!("    [{}] {}{}", i + 1, info.name, marker);
                }
                let current = &config.audio.input_device;
                if let Some(choice) = prompt_choice(
                    &format!("  Select input device [current: {}]: ", current),
                    inputs.len(),
                )? {
                    config.audio.input_device = inputs[choice - 1].1.name.clone();
                }
            }
            println!();

            // Output devices
            let outputs: Vec<_> = devices
                .iter()
                .filter(|(_, info)| info.supports_output)
                .collect();
            if outputs.is_empty() {
                println!("  No output devices found.");
            } else {
                println!("  Output devices:");
                for (i, (_, info)) in outputs.iter().enumerate() {
                    let marker = if info.is_default_output {
                        " (system default)"
                    } else {
                        ""
                    };
                    println!("    [{}] {}{}", i + 1, info.name, marker);
                }
                let current = &config.audio.output_device;
                if let Some(choice) = prompt_choice(
                    &format!("  Select output device [current: {}]: ", current),
                    outputs.len(),
                )? {
                    config.audio.output_device = outputs[choice - 1].1.name.clone();
                }
            }
        }
        Err(e) => {
            println!("  Could not enumerate audio devices: {}", e);
            println!("  You can manually enter device names.");
            let input = prompt_line(&format!("  Input device [{}]: ", config.audio.input_device))?;
            if !input.is_empty() {
                config.audio.input_device = input;
            }
            let input = prompt_line(&format!(
                "  Output device [{}]: ",
                config.audio.output_device
            ))?;
            if !input.is_empty() {
                config.audio.output_device = input;
            }
        }
    }

    println!();
    Ok(())
}

fn setup_rig(config: &mut Config) -> Result<()> {
    println!("--- Rig Control ---");
    println!();

    let currently_enabled = config.rig.interface.enabled;
    if !prompt_yes_no("  Enable rig control?", currently_enabled)? {
        config.rig.interface.enabled = false;
        println!("  Rig control disabled.");
        println!();
        return Ok(());
    }
    config.rig.interface.enabled = true;

    // Rig model
    let input = prompt_line(&format!("  Rig model [{}]: ", config.rig.model))?;
    if !input.is_empty() {
        config.rig.model = input;
    }

    // Serial port
    println!();
    match serialport::available_ports() {
        Ok(ports) if !ports.is_empty() => {
            println!("  Available serial ports:");
            for (i, port) in ports.iter().enumerate() {
                let detail = match &port.port_type {
                    serialport::SerialPortType::UsbPort(usb) => {
                        let product = usb.product.as_deref().unwrap_or("Unknown");
                        let mfg = usb.manufacturer.as_deref().unwrap_or("");
                        if mfg.is_empty() {
                            product.to_string()
                        } else {
                            format!("{} ({})", product, mfg)
                        }
                    }
                    serialport::SerialPortType::BluetoothPort => "Bluetooth".to_string(),
                    serialport::SerialPortType::PciPort => "PCI".to_string(),
                    _ => String::new(),
                };
                if detail.is_empty() {
                    println!("    [{}] {}", i + 1, port.port_name);
                } else {
                    println!("    [{}] {} — {}", i + 1, port.port_name, detail);
                }
            }
            if let Some(choice) = prompt_choice(
                &format!(
                    "  Select serial port [current: {}]: ",
                    config.rig.interface.port
                ),
                ports.len(),
            )? {
                config.rig.interface.port = ports[choice - 1].port_name.clone();
            }
        }
        _ => {
            println!("  No serial ports detected (or enumeration failed).");
            let input = prompt_line(&format!(
                "  Serial port path [{}]: ",
                config.rig.interface.port
            ))?;
            if !input.is_empty() {
                config.rig.interface.port = input;
            }
        }
    }

    // Baud rate
    println!();
    let baud_rates = [4800u32, 9600, 19200, 38400, 57600, 115200];
    println!("  Baud rates:");
    for (i, rate) in baud_rates.iter().enumerate() {
        let marker = if *rate == config.rig.interface.baud_rate {
            " (current)"
        } else {
            ""
        };
        println!("    [{}] {}{}", i + 1, rate, marker);
    }
    if let Some(choice) = prompt_choice("  Select baud rate: ", baud_rates.len())? {
        config.rig.interface.baud_rate = baud_rates[choice - 1];
    }

    println!();
    Ok(())
}

/// PAN-618: the wizard's label for VOX, also its summary row.
const WIZARD_VOX_LABEL: &str = "VOX (the interface keys on audio)";

/// PAN-357, PAN-476, PAN-618: the PTT methods the wizard offers, each one
/// with a keying path. New methods go at the end, so existing ordinals stay.
fn wizard_ptt_methods() -> [(pancetta_config::rig::PttMethod, &'static str); 6] {
    use pancetta_config::rig::PttMethod;
    [
        (
            PttMethod::None,
            "None (default: key through rigctld, same as CAT)",
        ),
        (PttMethod::Cat, "CAT (key through rigctld)"),
        (
            PttMethod::SerialRts,
            "Serial RTS (a serial port's RTS line keys the rig; may be the CAT port)",
        ),
        (
            PttMethod::SerialDtr,
            "Serial DTR (a serial port's DTR line keys the rig; may be the CAT port)",
        ),
        (
            PttMethod::Cm108,
            "CM108 (a CM108 sound card's GPIO keys the rig)",
        ),
        (PttMethod::Vox, WIZARD_VOX_LABEL),
    ]
}

/// PAN-476: the wizard's device prompt for a PTT method that needs
/// `rig.ptt.device`, or `None` when the method needs no device.
fn wizard_ptt_device_prompt(method: &pancetta_config::rig::PttMethod) -> Option<&'static str> {
    use pancetta_config::rig::PttMethod;
    match method {
        PttMethod::SerialRts => Some("Serial PTT port, whose RTS line keys the rig"),
        PttMethod::SerialDtr => Some("Serial PTT port, whose DTR line keys the rig"),
        PttMethod::Cm108 => Some("CM108 HID device, for example /dev/hidraw0"),
        _ => None,
    }
}

/// PAN-476: the note the wizard prints after a PTT choice that managed
/// rigctld keys, or `None` for one CAT or pancetta's own line keys.
fn wizard_rigctld_note(config: &Config) -> Option<String> {
    match pancetta_lib::coordinator::ptt_route(&config.rig, true) {
        pancetta_lib::coordinator::PttRoute::Rigctld(ptt) => Some(format!(
            "Pancetta keys this through the rigctld it starts ({ptt}). Stop any other rigctld \
             on that port first."
        )),
        _ => None,
    }
}

/// PAN-357: `config` with the wizard's PTT method and device applied, or the
/// validation sentence when those settings cannot key the rig.
fn apply_wizard_ptt_choice(
    config: &Config,
    method: pancetta_config::rig::PttMethod,
    device: Option<String>,
) -> Result<Config, String> {
    let mut candidate = config.clone();
    candidate.rig.ptt.method = method;
    candidate.rig.ptt.device = device;
    match candidate.rig.ptt.refusal(&candidate.rig.interface) {
        Some(reason) => Err(reason),
        None => Ok(candidate),
    }
}

/// The PTT method as the wizard summaries show it; a method with a PTT
/// device (serial RTS, serial DTR, CM108) names it.
fn wizard_ptt_summary(ptt: &pancetta_config::rig::PttConfig) -> String {
    if matches!(ptt.method, pancetta_config::rig::PttMethod::Vox) {
        WIZARD_VOX_LABEL.to_string()
    } else if wizard_ptt_device_prompt(&ptt.method).is_some() {
        let device = ptt.device.as_deref().map(str::trim).unwrap_or("");
        let device = if device.is_empty() { "not set" } else { device };
        format!("{:?} ({device})", ptt.method)
    } else {
        format!("{:?}", ptt.method)
    }
}

fn setup_ptt(config: &mut Config) -> Result<()> {
    println!("--- PTT Control ---");
    println!();

    let methods = wizard_ptt_methods();

    for (i, (_, desc)) in methods.iter().enumerate() {
        println!("    [{}] {}", i + 1, desc);
    }

    let previous = config.rig.ptt.method.clone();
    if let Some(choice) = prompt_choice(
        &format!("  Select PTT method [current: {:?}]: ", previous),
        methods.len(),
    )? {
        let method = methods[choice - 1].0.clone();
        let mut device = config.rig.ptt.device.clone();
        if let Some(prompt) = wizard_ptt_device_prompt(&method) {
            let current = device.as_deref().map(str::trim).unwrap_or("");
            let current = if current.is_empty() {
                "not set"
            } else {
                current
            };
            let input = prompt_line(&format!("  {prompt} [current: {current}]: "))?;
            // An empty answer keeps the current device.
            if !input.is_empty() {
                device = Some(input);
            }
        }
        match apply_wizard_ptt_choice(config, method, device) {
            Ok(updated) => {
                if let Some(note) = wizard_rigctld_note(&updated) {
                    println!("  {note}");
                }
                config.rig.ptt = updated.rig.ptt;
            }
            Err(reason) => {
                println!("  {reason}");
                println!("  PTT method left as {previous:?}.");
            }
        }
    }

    println!();
    Ok(())
}

fn setup_frequency(config: &mut Config) -> Result<()> {
    println!("--- Frequency Control ---");
    println!();

    config.rig.frequency.control_enabled = prompt_yes_no(
        "  Enable frequency control?",
        config.rig.frequency.control_enabled,
    )?;

    if config.rig.frequency.control_enabled {
        config.rig.frequency.follow_rig =
            prompt_yes_no("  Follow rig frequency?", config.rig.frequency.follow_rig)?;
    }

    println!();
    Ok(())
}

/// `<path>.bak` -- where [`persist_wizard_config`] keeps a config file that
/// does not load before writing a fresh one ([`create_backup`] moves on to
/// `<path>.bak.1`, `.bak.2`, ... when that name is taken).
fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    path.with_file_name(name)
}

/// Copy `path` to the first free name of `<path>.bak`, `<path>.bak.1`, ...
/// `<path>.bak.99` and return it. Each name is created exclusively
/// (`create_new`, i.e. `O_CREAT | O_EXCL`), so a file or symlink already
/// there -- an earlier backup, or a symlink another user of a shared
/// directory planted at the predictable name -- is never followed or
/// overwritten. Owner-only (0600) on Unix, like the config itself
/// (plaintext credentials); elsewhere it inherits the directory's ACL.
fn create_backup(path: &Path) -> Result<PathBuf> {
    use std::io::Write;
    let contents =
        std::fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let first = backup_path(path);
    for n in 0..100 {
        let bak = if n == 0 {
            first.clone()
        } else {
            let mut name = first.clone().into_os_string();
            name.push(format!(".{n}"));
            PathBuf::from(name)
        };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&bak) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("Failed to create backup {}", bak.display()))
            }
        };
        if let Err(e) = file.write_all(&contents).and_then(|()| file.sync_all()) {
            // Ours: created exclusively above.
            let _ = std::fs::remove_file(&bak);
            return Err(e).with_context(|| {
                format!("Failed to back up {} to {}", path.display(), bak.display())
            });
        }
        return Ok(bak);
    }
    anyhow::bail!(
        "Failed to back up {}: {} and .bak.1 to .bak.99 beside it all exist",
        path.display(),
        first.display()
    )
}

/// The wizard writes TOML. Recover JSON beside the failed file so discovery
/// uses the replacement in the same search directory.
fn wizard_save_path(path: &Path) -> PathBuf {
    if pancetta_config::path_is_json_format(path) {
        path.with_extension("toml")
    } else {
        path.to_path_buf()
    }
}

/// Persist a wizard-edited config (`pancetta setup`, the first-run wizard)
/// to `path` without destroying the operator's file (PAN-90): only keys that
/// differ from the file / the defaults are written, and comments survive
/// ([`Config::save_changes_to_file`]). A file that exists but does not load,
/// or any existing file when `from_defaults` (merging a defaults-based config
/// would reset every setting the file holds), is first kept as a backup
/// ([`create_backup`]: `<path>.bak`, or the next free `<path>.bak.N`), then
/// replaced by a fresh minimal file. Failed JSON is removed only after its
/// sibling TOML file is saved. Returns the backup path when one was made.
fn persist_wizard_config(
    config: &Config,
    path: &Path,
    from_defaults: bool,
) -> Result<Option<PathBuf>> {
    let save_path = wizard_save_path(path);
    let mut backup = None;
    if path.exists() && (from_defaults || Config::load_from_file(path).is_err()) {
        let bak = create_backup(path)?;
        if save_path == path {
            std::fs::remove_file(path)
                .with_context(|| format!("Failed to replace {}", path.display()))?;
        }
        backup = Some(bak);
    }
    config
        .save_changes_to_file(&save_path)
        .with_context(|| format!("Failed to save config to {}", save_path.display()))?;
    if save_path != path && backup.is_some() {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to replace {}", path.display()))?;
    }
    Ok(backup)
}

fn print_backup_notice(backup: Option<&Path>) {
    if let Some(bak) = backup {
        println!(
            "Your previous config did not load; it was kept as {}",
            bak.display()
        );
    }
}

async fn setup_command() -> Result<()> {
    println!();
    println!("=== Pancetta Setup Wizard ===");
    println!("Press Enter to keep the current value for any field.");
    println!();

    // Load existing config or defaults
    let config_dir = pancetta_core::data_dir::current();
    let config_path = config_dir.join("pancetta.toml");
    let mut config = if config_path.exists() {
        match Config::load_from_file(&config_path) {
            Ok(config) => config,
            Err(e) => {
                println!(
                    "Existing config at {} does not load: {e}",
                    config_path.display()
                );
                println!(
                    "Setup will start from defaults; on save the old file is kept as {} \
                     (or {}.N if that name is taken).",
                    backup_path(&config_path).display(),
                    backup_path(&config_path).display()
                );
                println!();
                Config::default()
            }
        }
    } else {
        Config::default()
    };

    setup_station(&mut config)?;
    setup_audio(&mut config)?;
    setup_rig(&mut config)?;
    setup_ptt(&mut config)?;
    setup_frequency(&mut config)?;

    // Summary
    println!("=== Summary ===");
    println!(
        "  Station:   {} / {} / {}W",
        config.station.callsign, config.station.grid_square, config.station.power_watts
    );
    println!("  Audio in:  {}", config.audio.input_device);
    println!("  Audio out: {}", config.audio.output_device);
    if config.rig.interface.enabled {
        println!(
            "  Rig:       {} on {} @ {}",
            config.rig.model, config.rig.interface.port, config.rig.interface.baud_rate
        );
        println!("  PTT:       {}", wizard_ptt_summary(&config.rig.ptt));
        println!(
            "  Freq ctrl: {}",
            if config.rig.frequency.control_enabled {
                "enabled"
            } else {
                "disabled"
            }
        );
    } else {
        println!("  Rig:       disabled");
        // PAN-618: a rig-off VOX profile still transmits, keyed by audio.
        if matches!(config.rig.ptt.method, pancetta_config::rig::PttMethod::Vox) {
            println!("  PTT:       {}", wizard_ptt_summary(&config.rig.ptt));
        }
    }
    println!();

    if prompt_yes_no(&format!("Save to {}?", config_path.display()), true)? {
        std::fs::create_dir_all(&config_dir)?;
        let backup = persist_wizard_config(&config, &config_path, false)?;
        print_backup_notice(backup.as_deref());
        println!("Configuration saved to {}", config_path.display());
    }

    println!();
    Ok(())
}

async fn doctor_command(cli: &Cli, json: bool) -> Result<()> {
    use std::io::Write;
    let ctx = doctor::build_ctx(cli.config.clone());
    let report = doctor::DoctorReport::collect(&ctx);
    {
        let mut stdout = std::io::stdout().lock();
        if json {
            serde_json::to_writer(&mut stdout, &report)?;
            writeln!(stdout)?;
        } else {
            write!(stdout, "{}", report.text())?;
        }
        stdout.flush()?;
    }
    if report.exit_code != 0 {
        std::process::exit(report.exit_code);
    }
    Ok(())
}

/// `pancetta support-bundle` (PAN-568): collect the redacted bundle and
/// write it. Never replaces an existing file; never uploads anything; opens
/// no network socket, rigctld connection, audio device or instance lock,
/// and returns before logging starts, so it does not append to the logs it
/// collects.
fn support_bundle_command(args: &SupportBundleArgs, cli: &Cli) -> Result<()> {
    let output = &args.output;
    if output.symlink_metadata().is_ok() {
        anyhow::bail!(
            "{} already exists; support-bundle never replaces a file. Choose another --output path.",
            output.display()
        );
    }
    let effective = load_config_report(cli);
    let home = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from));
    let request = support_bundle::Request {
        data_dir: pancetta_core::data_dir::current(),
        config_override: cli.config.clone(),
        effective,
        home,
        now: std::time::SystemTime::now(),
        version_line: VERSION_LINE.to_string(),
        max_total_bytes: support_bundle::MAX_TOTAL_BYTES,
        max_log_age: support_bundle::MAX_LOG_AGE,
    };
    let bundle = support_bundle::collect(&request);
    support_bundle::write(output, &bundle)?;
    print!("{}", support_bundle::summary(&bundle, output));
    Ok(())
}

async fn test_rig_command(args: TestRigArgs, cli: &Cli) -> Result<()> {
    test_rig_inner(args, cli)
        .await
        .map_err(|e| anyhow::anyhow!("Rig test failed: {e:#}"))
}

async fn test_rig_inner(args: TestRigArgs, cli: &Cli) -> Result<()> {
    use pancetta_config::rig::PttMethod;
    use pancetta_hamlib::{PttState, RigControl, RigctldClient, RigctldConfig, Vfo};
    use std::io::Write;

    println!("=== Pancetta Rig Test ===");
    let config = load_configuration(cli).await?;
    anyhow::ensure!(
        config.rig.interface.enabled,
        "rig control is disabled; set rig.interface.enabled = true"
    );
    let endpoint = RigctldConfig {
        host: std::env::var("RIGCTLD_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port: std::env::var("RIGCTLD_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(4532),
        // A diagnostic must not replay an ambiguous key-down.
        retry_count: 1,
        ..Default::default()
    };
    let address = format!("{}:{}", endpoint.host, endpoint.port);
    println!("Rig model:  {}", config.rig.model);
    println!("rigctld:    {address}");
    println!("PTT method: {:?}", config.rig.ptt.method);
    // PAN-357, PAN-476: the serial methods name a port, CM108 a HID device.
    let ptt_device = config
        .rig
        .ptt
        .device
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let shown = if ptt_device.is_empty() {
        "not set"
    } else {
        ptt_device
    };
    match config.rig.ptt.method {
        PttMethod::SerialRts | PttMethod::SerialDtr => println!("PTT port:   {shown}"),
        PttMethod::Cm108 => println!("PTT device: {shown}"),
        _ => {}
    }
    let rig = RigctldClient::new(endpoint);
    print!("[1/3] Connecting to rigctld... ");
    std::io::stdout().flush()?;
    if let Err(e) = rig.connect().await {
        println!("FAILED");
        anyhow::bail!("cannot connect to rigctld at {address}: {e:#}");
    }
    println!("OK");
    print!("[2/3] Reading frequency... ");
    std::io::stdout().flush()?;
    let frequency = match rig.get_frequency(Vfo::Current).await {
        Ok(f) => f,
        Err(e) => {
            println!("FAILED");
            anyhow::bail!("cannot read frequency: {e:#}");
        }
    };
    println!("OK ({frequency} Hz)");
    // PAN-618: the same route the station uses; a VOX interface keys on
    // transmit audio, so there is no PTT line or CAT keying to pulse.
    let audio_keyed = matches!(
        pancetta_lib::coordinator::ptt_route(&config.rig, true),
        pancetta_lib::coordinator::PttRoute::AudioOnly
    );
    if args.ptt && audio_keyed {
        println!("[3/3] PTT test: skipped (the interface keys on audio)");
    } else if args.ptt {
        anyhow::ensure!(
            matches!(
                config.rig.ptt.method,
                PttMethod::Cat | PttMethod::SerialRts | PttMethod::SerialDtr | PttMethod::Cm108
            ),
            "PTT method {:?} cannot be tested by this command",
            config.rig.ptt.method
        );
        if let Some(reason) = config.rig.ptt.refusal(&config.rig.interface) {
            anyhow::bail!("{reason}");
        }
        println!("[3/3] Testing PTT...");
        std::io::stdout().flush()?;
        // Unlike the coordinator, this command has no polling cache.
        let dial = rig
            .get_frequency(Vfo::Current)
            .await
            .context("cannot read fresh frequency")?;
        let (split, _) = rig
            .get_split()
            .await
            .context("cannot determine split TX frequency")?;
        let split_dial = if split {
            let f = rig
                .get_split_freq()
                .await
                .context("cannot determine split TX frequency")?;
            anyhow::ensure!(
                f != 0,
                "cannot determine split TX frequency: unknown frequency"
            );
            f
        } else {
            0
        };
        let rf = test_rig_admit_ptt(dial, split_dial, &config.rig.frequency.band_plan)?;
        println!("       Band-plan check: OK ({rf} Hz)");
        // Register the handler before key-down so Ctrl+C during I/O also cleans up.
        let interrupted = signal::ctrl_c();
        tokio::pin!(interrupted);
        // Poll once to install Tokio's process signal handler.
        tokio::select! {
            biased;
            result = &mut interrupted => {
                result.context("cannot install interrupt handler")?;
                anyhow::bail!("PTT test interrupted");
            }
            _ = std::future::ready(()) => {}
        }
        // PAN-476: the same route the station uses picks the keying path.
        use pancetta_lib::coordinator::PttRoute;
        match pancetta_lib::coordinator::ptt_route(&config.rig, true) {
            PttRoute::Cat => test_rig_cat_pulse(&rig, &mut interrupted).await?,
            PttRoute::Line(device) => {
                // Opens with RTS low.
                let mut port = pancetta_lib::coordinator::open_serial_rts_port(&device)?;
                test_rig_rts_pulse(
                    |on| port.write_request_to_send(on).map_err(Into::into),
                    &mut interrupted,
                )
                .await?;
            }
            PttRoute::Rigctld(ptt) => {
                println!(
                    "       Keyed by rigctld: this command cannot check that it runs with {ptt}"
                );
                test_rig_cat_pulse(&rig, &mut interrupted).await?;
            }
            PttRoute::Refused(reason) => anyhow::bail!("{reason}"),
            // Handled above, before any pulse admission.
            PttRoute::AudioOnly => {
                anyhow::bail!("the interface keys on audio (VOX); there is no PTT to pulse")
            }
        }
    } else {
        println!("[3/3] PTT test: skipped (use --ptt to test)");
    }
    println!("Rig test complete.");
    Ok(())
}

/// `test-rig --ptt`: key through rigctld with `T 1`, hold for 1 s, and unkey
/// with `T 0`, whatever happened in between.
async fn test_rig_cat_pulse(
    rig: &pancetta_hamlib::RigctldClient,
    interrupted: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<()> {
    use pancetta_hamlib::{PttState, RigControl, Vfo};
    use std::io::Write;
    let on = rig.set_ptt(Vfo::Current, PttState::On).await;
    let pulse = if on.is_ok() {
        // Closed output must never unwind past the unkey below.
        let _ = writeln!(std::io::stdout(), "       PTT ON for 1 second");
        std::io::stdout().flush().ok();
        test_rig_hold(interrupted).await
    } else {
        Ok(())
    };
    // The client command timeout bounds this cleanup, including after an
    // ambiguous key-down failure or an interrupt.
    let off = rig.set_ptt(Vfo::Current, PttState::Off).await;
    test_rig_pulse_result("PTT", on, off, pulse)?;
    println!("       PTT OFF");
    Ok(())
}

/// Gate shared by CAT and serial RTS; a diagnostic must never skip an unknown dial.
fn test_rig_admit_ptt(
    dial: u64,
    split: u64,
    plan: &pancetta_config::BandPlanConfig,
) -> Result<u64> {
    let rf = pancetta_qso::qso_manager::effective_tx_dial(dial, split);
    anyhow::ensure!(rf != 0, "cannot determine TX frequency: unknown frequency");
    if let Some(reason) = pancetta_lib::coordinator::tx_band_plan_mute_reason(rf as f64, 0.0, plan)
    {
        anyhow::bail!("{reason}");
    }
    Ok(rf)
}

async fn test_rig_hold(
    interrupted: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<()> {
    tokio::select! {
        result = interrupted => {
            result.context("cannot receive interrupt")?;
            anyhow::bail!("PTT test interrupted");
        }
        _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => Ok(()),
    }
}

fn test_rig_pulse_result(
    label: &str,
    on: Result<()>,
    off: Result<()>,
    pulse: Result<()>,
) -> Result<()> {
    if let Err(off) = off {
        let prior = on
            .err()
            .map(|e| format!("{label} ON failed: {e:#}; "))
            .unwrap_or_default();
        anyhow::bail!("{prior}{label} OFF failed; rig may still be keyed: {off:#}");
    }
    on.with_context(|| format!("{label} ON failed"))?;
    pulse
}

async fn test_rig_rts_pulse(
    mut set_rts: impl FnMut(bool) -> Result<()>,
    interrupted: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<()> {
    let on = set_rts(true);
    let pulse = if on.is_ok() {
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "       RTS ON for 1 second");
        std::io::stdout().flush().ok();
        test_rig_hold(interrupted).await
    } else {
        Ok(())
    };
    let off = set_rts(false);
    test_rig_pulse_result("RTS", on, off, pulse)?;
    println!("       RTS OFF");
    Ok(())
}

#[cfg(test)]
mod test_rig_tests {
    use super::*;

    #[test]
    fn test_rig_unknown_and_cat_serial_admission() {
        let plan = pancetta_config::BandPlanConfig::default();
        // Both methods use this exact gate before opening/asserting PTT.
        for _method in ["Cat", "SerialRts"] {
            assert!(test_rig_admit_ptt(0, 0, &plan).is_err());
            assert!(test_rig_admit_ptt(14_074_000, 30_000_000, &plan).is_err());
            assert_eq!(
                test_rig_admit_ptt(30_000_000, 14_074_000, &plan).unwrap(),
                14_074_000
            );
        }
        let bypass = pancetta_config::BandPlanConfig {
            edge_warnings: false,
            ..plan
        };
        assert!(test_rig_admit_ptt(0, 0, &bypass).is_err());
    }

    #[tokio::test]
    async fn test_rig_serial_errors_attempt_cleanup() {
        for (on_error, off_error) in [(true, false), (false, true), (true, true)] {
            let mut calls = Vec::new();
            let result = test_rig_rts_pulse(
                |on| {
                    calls.push(on);
                    if (on && on_error) || (!on && off_error) {
                        anyhow::bail!("fake serial error");
                    }
                    Ok(())
                },
                std::future::pending(),
            )
            .await;
            let error = format!("{:#}", result.unwrap_err());
            assert_eq!(calls, [true, false]);
            if on_error {
                assert!(error.contains("RTS ON failed"));
            }
            if off_error {
                assert!(error.contains("RTS OFF failed; rig may still be keyed"));
            }
        }
    }
}

/// Install a process-wide panic hook so a panic ANYWHERE (including inside a
/// spawned component task — qso/hamlib/autonomous/etc. currently have no
/// `catch_unwind` at all) is guaranteed to reach the file log, not just
/// stderr.
///
/// docs/task-supervision-plan.md problem statement: "no `set_panic_hook`
/// anywhere" — a panic in a background task previously produced only the
/// default Rust panic message on stderr, which is INVISIBLE under the TUI
/// (which owns the terminal via an alternate screen) and easily missed even
/// headless. The task then silently dies: `check_task_handles` polls
/// `is_finished()`, marks it `Failed`, and nothing ever inspected WHY.
///
/// This does not change panic behavior (still `panic = "unwind"`, still
/// unwinds only the panicking task/thread — the process survives) and does
/// not attempt recovery; it only guarantees the panic is *logged with full
/// context* and *counted*, chaining onto the default hook so interactive
/// `cargo run` still shows the familiar stderr message too.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Restore only when this panic is on the process-exit path: the
        // main thread's unwind is the only one that takes the process
        // down, so the terminal must be back before the diagnostic is
        // printed. Panics on every other thread are survived by design —
        // the FT8 decode loop catches them (`catch_unwind` in
        // `coordinator/ft8.rs`, a `spawn_blocking` thread) and the
        // supervisor restarts panicked component tasks — while the TUI
        // keeps running on its relay thread; restoring there would drop
        // the alternate screen and raw mode mid-session with
        // `TERMINAL_OWNED` left permanently false.
        if std::thread::current().name() == Some("main") {
            pancetta_tui::tui_runner::restore_terminal();
        }
        let n = pancetta_lib::coordinator::record_panic();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown location>".to_string());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_string());
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        error!(
            target: "panic",
            "PANIC #{n} on thread '{thread_name}' at {location}: {payload}"
        );
        default_hook(info);
    }));
}

fn init_logging(cli: &Cli, headless: bool) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let log_level = if cli.verbose {
        "trace"
    } else if cli.debug {
        "debug"
    } else {
        "info"
    };

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("pancetta={},warn", log_level)));

    // Set up file logging with daily rotation to <data-dir>/logs/
    // (`~/.pancetta/logs/` unless `--data-dir`, PAN-376)
    let log_dir = pancetta_core::data_dir::current().join("logs");

    // Create log directory (ignore errors — file logging is best-effort)
    let _ = std::fs::create_dir_all(&log_dir);

    // Daily rotation with a retention cap so an always-on appliance doesn't
    // accumulate one log file per day forever (security review §5.4). Keep ~2
    // weeks; fall back to the uncapped daily appender if the builder fails.
    let file_appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("pancetta.log")
        .max_log_files(14)
        .build(&log_dir)
        .unwrap_or_else(|_| tracing_appender::rolling::daily(&log_dir, "pancetta.log"));
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    // `--log-format json` (PAN-334): the text and JSON formatters are different
    // types, so each sink gets one `Option` per format and exactly one is `Some`.
    let json = matches!(cli.log_format, LogFormat::Json);
    let file_text = (!json).then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(non_blocking.clone())
            .with_ansi(false)
            .with_target(true)
            .with_thread_ids(true)
    });
    let file_json = json.then(|| {
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(non_blocking)
            .with_ansi(false)
            .with_target(true)
            .with_thread_ids(true)
    });

    // Console layer — only when running headless (TUI owns stdout otherwise)
    let source_location = cli.debug || cli.verbose;
    let console_text = (headless && !json).then(|| {
        tracing_subscriber::fmt::layer()
            .with_target(false)
            .with_writer(
                if cli.gain_sweep_seconds.is_some()
                    || matches!(cli.command, Some(Commands::Doctor { json: true }))
                {
                    tracing_subscriber::fmt::writer::BoxMakeWriter::new(std::io::stderr)
                } else {
                    tracing_subscriber::fmt::writer::BoxMakeWriter::new(std::io::stdout)
                },
            )
            .with_thread_ids(true)
            .with_file(source_location)
            .with_line_number(source_location)
    });
    // JSON lines always go to stderr, so stdout keeps only command output
    // (`--wav` decode lines, the gain-sweep report).
    let console_json = (headless && json).then(|| {
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .with_target(true)
            .with_thread_ids(true)
            .with_file(source_location)
            .with_line_number(source_location)
    });

    tracing_subscriber::registry()
        .with(env_filter)
        .with(console_text)
        .with(console_json)
        .with(file_text)
        .with(file_json)
        .init();

    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_cmd::Command;
    use predicates::prelude::*;

    // ---- PAN-90: wizard saves keep the operator's file ----

    #[test]
    fn persist_wizard_config_recovers_discovered_json() {
        for filename in ["config.json", "pancetta.json"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(filename);
            let broken = "{broken json";
            std::fs::write(&path, broken).unwrap();
            let loader =
                pancetta_config::ConfigLoader::with_search_paths(vec![dir.path().to_path_buf()])
                    .unwrap();
            assert!(loader.load().is_err());

            let mut config = Config::default();
            config.station.callsign = "K1ABC".to_string();
            let backup = persist_wizard_config(&config, &path, false)
                .unwrap()
                .unwrap();
            assert_eq!(backup, dir.path().join(format!("{filename}.bak")));
            assert_eq!(std::fs::read_to_string(backup).unwrap(), broken);
            let recovered = loader.load().expect("recovery must survive discovery");
            assert_eq!(recovered.station.callsign, "K1ABC");
            assert_eq!(loader.loaded_files(), vec![path.with_extension("toml")]);
            assert!(!path.exists());
        }
    }

    #[test]
    fn persist_wizard_config_backs_up_a_file_that_does_not_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[station\n").unwrap();
        let mut config = Config::default();
        config.station.callsign = "K1ABC".to_string();
        let backup = persist_wizard_config(&config, &path, false).unwrap();
        let bak = dir.path().join("pancetta.toml.bak");
        assert_eq!(backup.as_deref(), Some(bak.as_path()));
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "[station\n");
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.station.callsign, "K1ABC");
    }

    /// PAN-90 review (Codex P1): the backup name is predictable, and a
    /// config directory can be shared, so another user can plant
    /// `<config>.bak` as a symlink. The backup must never follow
    /// it (writing the plaintext config into the symlink's target), and must
    /// not be readable by anyone but the owner.
    #[cfg(unix)]
    #[test]
    fn persist_wizard_config_never_follows_a_symlink_planted_at_the_backup_name() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[station\n").unwrap();
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "do not touch").unwrap();
        let planted = dir.path().join("pancetta.toml.bak");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        // A dangling symlink: following it would create a file wherever the
        // planter chose.
        let dangling_target = dir.path().join("created-by-pancetta.txt");
        let dangling = dir.path().join("pancetta.toml.bak.1");
        std::os::unix::fs::symlink(&dangling_target, &dangling).unwrap();

        let mut config = Config::default();
        config.station.callsign = "K1ABC".to_string();
        let backup = persist_wizard_config(&config, &path, false)
            .unwrap()
            .unwrap();

        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "do not touch");
        assert!(!dangling_target.exists());
        for link in [&planted, &dangling] {
            assert!(std::fs::symlink_metadata(link)
                .unwrap()
                .file_type()
                .is_symlink());
        }
        assert_eq!(backup, dir.path().join("pancetta.toml.bak.2"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "[station\n");
        let mode = std::fs::metadata(&backup).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "backup mode {mode:o} is not owner-only");
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.station.callsign, "K1ABC");
    }

    #[test]
    fn persist_wizard_config_backs_up_a_loading_file_when_recovering_from_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        let original =
            "[station]\ngrid_square = \"FN42\"\n[autonomous]\ncq_after_idle_cycles = 0\n";
        std::fs::write(&path, original).unwrap();
        assert!(Config::load_from_file(&path).is_ok());
        let mut config = Config::default();
        config.station.callsign = "K1ABC".to_string();
        let backup = persist_wizard_config(&config, &path, true).unwrap();
        let bak = dir.path().join("pancetta.toml.bak");
        assert_eq!(backup.as_deref(), Some(bak.as_path()));
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), original);
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.station.callsign, "K1ABC");
        reloaded.validate().unwrap();
    }

    #[test]
    fn sole_invalid_config_file_blames_only_an_unambiguous_file() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.toml");
        let bad = dir.path().join("bad.toml");
        let bad2 = dir.path().join("bad2.toml");
        std::fs::write(&good, "[station]\ngrid_square = \"FN42\"\n").unwrap();
        std::fs::write(&bad, "[autonomous]\ncq_after_idle_cycles = 0\n").unwrap();
        std::fs::write(&bad2, "[autonomous]\ncq_after_idle_cycles = 0\n").unwrap();
        assert_eq!(
            sole_invalid_config_file(&[bad.clone(), good.clone()]),
            Some(bad.clone())
        );
        assert_eq!(sole_invalid_config_file(std::slice::from_ref(&good)), None);
        assert_eq!(sole_invalid_config_file(&[bad, good, bad2]), None);
    }

    #[test]
    fn config_after_recovery_reloads_every_discovered_file() {
        // Discovery stops on a broken low-precedence file; after the wizard
        // repairs it, the session must run on what the next start reads,
        // including the higher valid file, not on the wizard's config alone.
        let low = tempfile::tempdir().unwrap();
        let high = tempfile::tempdir().unwrap();
        let broken = low.path().join("pancetta.toml");
        std::fs::write(&broken, "[station\n").unwrap();
        std::fs::write(
            high.path().join("pancetta.toml"),
            "[station]\ncallsign = \"K1ABC\"\n[audio]\ninput_device = \"USB Audio CODEC\"\n",
        )
        .unwrap();
        let loader = pancetta_config::ConfigLoader::with_search_paths(vec![
            low.path().to_path_buf(),
            high.path().to_path_buf(),
        ])
        .unwrap();
        assert!(loader.load().is_err());

        let mut fixed = Config::default();
        fixed.station.callsign = "W1AW".to_string();
        persist_wizard_config(&fixed, &broken, true).unwrap();

        let (config, warnings, files) = config_after_recovery(fixed, || {
            let config = loader.load()?;
            Ok((config, loader.load_warnings(), loader.loaded_files()))
        });
        let next_start = loader.load().unwrap();
        assert_eq!(config.station.callsign, next_start.station.callsign);
        assert_eq!(config.station.callsign, "K1ABC");
        assert_eq!(config.audio.input_device, "USB Audio CODEC");
        // The operator is told the wizard's values did not all survive.
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("[audio], [station]"), "{warnings:?}");
        // Both files come back, the higher-precedence one last, so a live
        // drive save targets the file whose value the next start reads.
        assert_eq!(files.len(), 2, "{files:?}");
        assert_eq!(files.last(), Some(&high.path().join("pancetta.toml")));
    }

    #[test]
    fn config_after_recovery_is_quiet_for_a_single_repaired_file() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("pancetta.toml");
        std::fs::write(&broken, "[station\n").unwrap();
        let loader =
            pancetta_config::ConfigLoader::with_search_paths(vec![dir.path().to_path_buf()])
                .unwrap();
        let mut fixed = Config::default();
        fixed.station.callsign = "W1AW".to_string();
        fixed.audio.input_device = "USB Audio CODEC".to_string();
        persist_wizard_config(&fixed, &broken, true).unwrap();

        let (config, warnings, files) = config_after_recovery(fixed, || {
            let config = loader.load()?;
            Ok((config, loader.load_warnings(), loader.loaded_files()))
        });
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.station.callsign, "W1AW");
        assert_eq!(files, vec![broken]);
    }

    #[test]
    fn config_after_recovery_falls_back_when_the_reload_fails() {
        let mut fixed = Config::default();
        fixed.station.callsign = "W1AW".to_string();
        let (config, warnings, files) = config_after_recovery(fixed, || {
            Err(pancetta_config::ConfigError::Validation(
                "still broken".into(),
            ))
        });
        assert_eq!(config.station.callsign, "W1AW");
        // A warning, not just stderr: the TUI takes over the terminal.
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("still broken"), "{warnings:?}");
        assert!(files.is_empty(), "{files:?}");
    }

    #[test]
    fn persist_wizard_config_merges_when_the_file_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        let original = "# K1ABC home station\n[station]\ncallsign = \"K1ABC\"   # licensed 2019\n";
        std::fs::write(&path, original).unwrap();
        let mut config = Config::load_from_file(&path).unwrap();
        config.audio.input_device = "USB Audio CODEC".to_string();
        let backup = persist_wizard_config(&config, &path, false).unwrap();
        assert!(backup.is_none());
        assert!(!dir.path().join("pancetta.toml.bak").exists());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original), "{text}");
        assert!(
            text.contains("input_device = \"USB Audio CODEC\""),
            "{text}"
        );
    }

    // ---- PAN-90: `config --validate` load report ----

    #[test]
    fn format_load_report_lists_files_in_merge_order() {
        let report = pancetta_config::LoadReport {
            files: vec![
                PathBuf::from("/home/op/.pancetta/pancetta.toml"),
                PathBuf::from("/home/op/.config/pancetta/config.toml"),
            ],
            searched: vec![],
            warnings: vec![],
        };
        let text = format_load_report(&report, Path::new("/home/op/.pancetta/pancetta.toml"), None);
        assert_eq!(
            text,
            "Config file: /home/op/.pancetta/pancetta.toml\n\
             Config file: /home/op/.config/pancetta/config.toml\n\
             (later files override earlier ones)\n"
        );
    }

    #[test]
    fn format_load_report_with_no_files_lists_search_dirs_and_defaults_note() {
        // PAN-360: even a searched directory that happens to be the cwd is
        // listed plainly; the report never tags the current directory.
        let cwd = std::env::current_dir().expect("test process has a cwd");
        let report = pancetta_config::LoadReport {
            files: vec![],
            searched: vec![
                PathBuf::from("/etc/pancetta"),
                PathBuf::from("/home/op/.pancetta"),
                cwd.clone(),
            ],
            warnings: vec![],
        };
        let text = format_load_report(&report, Path::new("/home/op/.pancetta/pancetta.toml"), None);
        assert!(text.starts_with("No config file found. Searched these directories"));
        assert!(
            text.contains(&format!(
                "\n  /etc/pancetta\n  /home/op/.pancetta\n  {}\n",
                cwd.display()
            )),
            "{text}"
        );
        assert!(!text.contains("(current directory)"), "{text}");
        assert!(
            text.contains(
                "Using built-in defaults (callsign N0CALL). Run `pancetta setup` to create \
                 /home/op/.pancetta/pancetta.toml."
            ),
            "{text}"
        );
    }

    #[test]
    fn format_load_report_prints_warnings_as_warning_lines() {
        let report = pancetta_config::LoadReport {
            files: vec![PathBuf::from("/home/op/.pancetta/pancetta.toml")],
            searched: vec![],
            warnings: vec!["Unknown config key `enable` in [network.wsjtx_udp]".to_string()],
        };
        let text = format_load_report(&report, Path::new("/x"), None);
        assert_eq!(
            text,
            "Config file: /home/op/.pancetta/pancetta.toml\n\
             WARNING: Unknown config key `enable` in [network.wsjtx_udp]\n"
        );
    }

    /// docs/task-supervision-plan.md item 4: a panic must be counted and
    /// logged (not just chained to the default hook silently). Uses a
    /// before/after delta rather than an absolute count since the underlying
    /// counter (a private static in `coordinator/health.rs`, read via the
    /// re-exported `pancetta_lib::coordinator::panic_count()`) is
    /// process-global and other tests in this binary may also panic
    /// concurrently.
    #[test]
    fn panic_hook_counts_and_survives_via_catch_unwind() {
        install_panic_hook();
        let before = pancetta_lib::coordinator::panic_count();
        let result = std::panic::catch_unwind(|| {
            panic!("test panic for install_panic_hook coverage");
        });
        assert!(result.is_err(), "catch_unwind should observe the panic");
        let after = pancetta_lib::coordinator::panic_count();
        assert!(
            after > before,
            "panic_count() must increase after a panic (before={before}, after={after})"
        );
    }

    #[test]
    fn test_cli_help() {
        let mut cmd = Command::cargo_bin("pancetta").unwrap();
        cmd.arg("--help");
        // PAN-124: the help points at the capability matrix, states the
        // live-apply scope, and makes none of the removed unmeasured claims.
        cmd.assert()
            .success()
            .stdout(predicate::str::contains("Capability status"))
            .stdout(predicate::str::contains("only remote-access"))
            .stdout(predicate::str::contains("Hot-reload configuration support").not())
            .stdout(predicate::str::contains(">95%").not());
    }

    /// `test-audio --list` enumerates devices and exits 0 (the previous stub
    /// printed "not implemented" and exited 1). We don't assert specific device
    /// names — CI hosts vary — only that the command succeeds and prints the
    /// input/output section headers.
    #[test]
    fn test_cli_test_audio_list_runs() {
        let mut cmd = Command::cargo_bin("pancetta").unwrap();
        cmd.args(["test-audio", "--list"]);
        cmd.assert()
            .success()
            .stdout(predicate::str::contains("Audio input devices:"))
            .stdout(predicate::str::contains("Audio output devices:"));
    }

    #[test]
    fn test_cli_version() {
        let mut cmd = Command::cargo_bin("pancetta").unwrap();
        cmd.arg("--version");
        cmd.assert()
            .success()
            .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));
    }

    #[tokio::test]
    async fn test_config_validation() {
        let config = Config::default();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_log_format_parsing() {
        assert!(matches!(
            "text".parse::<LogFormat>().unwrap(),
            LogFormat::Text
        ));
        assert!(matches!(
            "json".parse::<LogFormat>().unwrap(),
            LogFormat::Json
        ));
        assert!("invalid".parse::<LogFormat>().is_err());
    }

    /// PAN-62: an operator running `--config <custom-path>` must have the
    /// rig-picker/bookmark handlers persist to that same file, not the
    /// hardcoded `~/.pancetta/pancetta.toml` `load_configuration_with_warnings`
    /// only falls back to when NO `--config` flag is given.
    #[test]
    fn config_write_path_uses_the_explicit_config_flag_when_given() {
        let cli = Cli::try_parse_from(["pancetta", "--config", "/tmp/custom-pancetta.toml"])
            .expect("valid CLI args");
        assert_eq!(
            config_write_path(&cli),
            PathBuf::from("/tmp/custom-pancetta.toml")
        );
    }

    /// Without `--config`, the write target must match the same default
    /// `~/.pancetta/pancetta.toml` location `load_configuration_with_warnings`
    /// falls back to (unchanged pre-PAN-62 behavior).
    #[test]
    fn config_write_path_falls_back_to_the_default_pancetta_toml_location() {
        let cli = Cli::try_parse_from(["pancetta"]).expect("valid CLI args");
        assert_eq!(config_write_path(&cli), default_pancetta_toml_path());
    }

    /// PAN-62 review round 1: an atomic picker/bookmark write must resolve
    /// the symlink before replacing its target, leaving the link in place.
    /// PAN-200 keeps the link path here so the write worker can resolve its
    /// current target after a dotfiles manager repoints it.
    #[cfg(unix)]
    #[test]
    fn config_write_path_keeps_a_symlinked_config_flag_as_given() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-pancetta.toml");
        std::fs::write(&real, "").unwrap();
        let link = dir.path().join("pancetta.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let cli = Cli::try_parse_from(["pancetta", "--config", link.to_str().unwrap()])
            .expect("valid CLI args");
        assert_eq!(config_write_path(&cli), link);
    }

    #[test]
    fn config_write_path_makes_a_relative_config_flag_absolute() {
        let cli = Cli::try_parse_from(["pancetta", "--config", "rel-pancetta.toml"])
            .expect("valid CLI args");
        assert_eq!(
            config_write_path(&cli),
            std::env::current_dir().unwrap().join("rel-pancetta.toml")
        );
    }

    /// A `--config` path that doesn't exist yet (nothing to canonicalize)
    /// must be used as given, not treated as an error.
    #[test]
    fn config_write_path_uses_a_nonexistent_config_flag_path_as_given() {
        let cli =
            Cli::try_parse_from(["pancetta", "--config", "/tmp/does-not-exist-pancetta.toml"])
                .expect("valid CLI args");
        assert_eq!(
            config_write_path(&cli),
            PathBuf::from("/tmp/does-not-exist-pancetta.toml")
        );
    }

    /// PAN-62 review round 2 (Codex P1): `load_configuration_with_warnings`
    /// detects format from the RAW `--config` path (never resolving
    /// symlinks), so `config_write_is_toml` must do the same -- otherwise a
    /// symlink named `pancetta.toml` pointing at a real file named
    /// `managed-config.json` (containing genuinely valid TOML -- a
    /// dotfiles-managed target with a format-agnostic real filename) loads
    /// fine as TOML but the picker would wrongly reject it as JSON because
    /// the symlink target ends in `.json`.
    #[cfg(unix)]
    #[test]
    fn config_write_is_toml_uses_the_symlinks_own_name_not_its_real_targets() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("managed-config.json");
        std::fs::write(&real, "station = \"K1ABC\"\n").unwrap();
        let link = dir.path().join("pancetta.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let cli = Cli::try_parse_from(["pancetta", "--config", link.to_str().unwrap()])
            .expect("valid CLI args");
        assert!(
            config_write_is_toml(&cli),
            "format must be detected from the symlink's own .toml name, matching \
             what load_configuration_with_warnings actually parsed it as"
        );
    }

    // ---- PAN-127: `pancetta import` output wording ----

    use pancetta_qso::adif::{AdifProcessor, AdifRecord};
    use pancetta_qso::adif_import::{ImportPlan, UnreadableRecord};

    const IMPORT_FILE: &str = "/home/op/wsjtx_log.adi";
    const LOGBOOK: &str = "/home/op/.pancetta/qsos.adi";
    const BACKUP: &str = "/home/op/.pancetta/qsos.adi.bak";
    const RECEIPT: &str = "/home/op/.pancetta/imports/import-20261026-101500.json";

    fn records(n: usize) -> Vec<AdifRecord> {
        vec![
            AdifRecord {
                fields: std::collections::HashMap::new(),
            };
            n
        ]
    }

    fn missing_date(record_number: usize) -> UnreadableRecord {
        UnreadableRecord {
            record_number,
            call: Some("K1ABC".to_string()),
            reason: "Missing required field: QSO_DATE".to_string(),
        }
    }

    /// The example in the plan's "Design for review": 5 records, 2 new, 1
    /// already logged, 1 repeated in the file, 1 without QSO_DATE.
    fn design_plan() -> ImportPlan {
        ImportPlan {
            records_in_file: 5,
            to_add: records(2),
            duplicates_in_logbook: 1,
            duplicates_in_file: 1,
            unreadable: vec![missing_date(4)],
            logbook_contacts: 2,
            logbook_unreadable: 0,
        }
    }

    fn header(plan: &ImportPlan, logbook_exists: bool) -> String {
        format_import_header(
            Path::new(IMPORT_FILE),
            Path::new(LOGBOOK),
            plan,
            logbook_exists,
        )
    }

    fn added(receipt: &'static str) -> ImportOutcome<'static> {
        ImportOutcome::Added {
            receipt: Path::new(receipt),
        }
    }

    /// A backup longer than the bytes the plan was built from means the
    /// running station completed a QSO between the read and the copy: the
    /// replan must check incoming records against those contacts too, or a
    /// matching one is appended a second time (PAN-127).
    #[test]
    fn replan_after_logbook_growth_skips_a_contact_logged_meanwhile() {
        let processor = AdifProcessor::new();
        let before: &[u8] = b"pancetta log\n<EOH>\n<CALL:5>KA1AA <QSO_DATE:8>20231201 \
             <TIME_ON:6>090000 <MODE:3>FT8 <BAND:3>20M <EOR>\n";
        let logged_meanwhile: &[u8] =
            b"<CALL:4>W1AW <QSO_DATE:8>20240101 <TIME_ON:6>120000 <MODE:3>FT8 <BAND:3>20M <EOR>\n";
        let grown = [before, logged_meanwhile].concat();
        let incoming = processor.parse_bytes(
            b"WSJT-X export<EOH>\n<call:4>W1AW <qso_date:8>20240101 <time_on:4>1205 \
              <mode:3>FT8 <band:3>20m <eor>\n<call:5>K1ABC <qso_date:8>20240101 \
              <time_on:6>121500 <mode:3>FT8 <band:3>20m <eor>\n",
        );
        let plan_against = |logbook: &[u8]| {
            let parsed = processor.parse_bytes(logbook);
            pancetta_qso::adif_import::plan_import(&processor, &incoming, Some(&parsed))
        };

        let stale = plan_against(before);
        assert_eq!(stale.to_add.len(), 2);
        assert_eq!(stale.duplicates_in_logbook, 0);

        // An unchanged logbook returns the plan as it came.
        let unchanged = replan_after_logbook_growth(
            &processor,
            &incoming,
            before,
            before,
            plan_against(before),
        );
        assert_eq!(unchanged.to_add.len(), 2);
        assert_eq!(unchanged.duplicates_in_logbook, 0);

        // The W1AW the station logged meanwhile is now a duplicate of the
        // incoming W1AW, so only K1ABC is added.
        let replanned = replan_after_logbook_growth(
            &processor,
            &incoming,
            &grown,
            before,
            plan_against(before),
        );
        assert_eq!(replanned.to_add.len(), 1);
        assert_eq!(replanned.to_add[0].fields["CALL"].value, "K1ABC");
        assert_eq!(replanned.duplicates_in_logbook, 1);
    }

    #[test]
    fn import_report_dry_run_matches_the_design() {
        let plan = design_plan();
        let text = header(&plan, true) + &format_import_report(&plan, ImportOutcome::DryRun);
        assert_eq!(
            text,
            concat!(
                "Import file: /home/op/wsjtx_log.adi (5 records)\n",
                "Logbook:     /home/op/.pancetta/qsos.adi (2 contacts)\n",
                "\n",
                "Dry run: nothing was changed.\n",
                "  Would add:          2\n",
                "  Duplicates skipped: 2  (1 already in your logbook, 1 repeated in the file)\n",
                "  Could not read:     1\n",
                "\n",
                "Records that could not be read:\n",
                "  record 4 (K1ABC): Missing required field: QSO_DATE\n",
                "\n",
                "Run again without --dry-run to add these 2 contacts.\n",
            )
        );
    }

    #[test]
    fn import_report_added_matches_the_design() {
        let plan = design_plan();
        let text = header(&plan, true)
            + &import_header_line("Backup:", BACKUP)
            + "\n"
            + &format_import_report(&plan, added(RECEIPT));
        assert_eq!(
            text,
            concat!(
                "Import file: /home/op/wsjtx_log.adi (5 records)\n",
                "Logbook:     /home/op/.pancetta/qsos.adi (2 contacts)\n",
                "Backup:      /home/op/.pancetta/qsos.adi.bak\n",
                "\n",
                "  Added:              2\n",
                "  Duplicates skipped: 2  (1 already in your logbook, 1 repeated in the file)\n",
                "  Could not read:     1\n",
                "\n",
                "Records that could not be read:\n",
                "  record 4 (K1ABC): Missing required field: QSO_DATE\n",
                "\n",
                "Pancetta loads the imported contacts into its worked-station history the next \
                 time it starts.\n",
                "To undo this import, run: pancetta import --undo \
                 /home/op/.pancetta/imports/import-20261026-101500.json\n",
                "Undoing removes only what this import added; contacts Pancetta logs in the \
                 meantime stay in your logbook.\n",
            )
        );
    }

    /// A new logbook gets the same receipt-based undo as an existing one:
    /// deleting qsos.adi would also delete contacts logged since (PAN-214).
    #[test]
    fn import_report_new_logbook_offers_the_same_undo() {
        let plan = ImportPlan {
            logbook_contacts: 0,
            ..design_plan()
        };
        let text = header(&plan, false)
            + &import_header_line("Backup:", "none (new logbook)")
            + "\n"
            + &format_import_report(&plan, added(RECEIPT));
        assert!(
            text.contains("Logbook:     /home/op/.pancetta/qsos.adi (new)\n"),
            "{text}"
        );
        assert!(text.contains("Backup:      none (new logbook)\n"), "{text}");
        assert!(
            text.ends_with(concat!(
                "To undo this import, run: pancetta import --undo \
                 /home/op/.pancetta/imports/import-20261026-101500.json\n",
                "Undoing removes only what this import added; contacts Pancetta logs in the \
                 meantime stay in your logbook.\n",
            )),
            "{text}"
        );
        assert!(!text.contains(" copy "), "{text}");
        assert!(!text.contains("delete"), "{text}");
    }

    /// The printed undo is meant to be pasted into a shell, so a receipt
    /// path with a space (a Windows profile directory) is quoted, and an
    /// ordinary one is left bare (PAN-214).
    #[test]
    fn import_report_quotes_a_receipt_path_with_a_space() {
        let spaced = r"C:\Users\Jo Op\.pancetta\imports\import-20261026-101500.json";
        let text = format_import_report(&design_plan(), added(spaced));
        assert!(
            text.contains(
                "To undo this import, run: pancetta import --undo \
                 \"C:\\Users\\Jo Op\\.pancetta\\imports\\import-20261026-101500.json\"\n"
            ),
            "{text}"
        );
        assert_eq!(shell_arg(Path::new(RECEIPT)), RECEIPT);
        let windows = r"C:\Users\JoOp\.pancetta\imports\import-20261026-101500-2.json";
        assert_eq!(shell_arg(Path::new(windows)), windows);
        assert_eq!(
            shell_arg(Path::new("/home/o'p/r.json")),
            "\"/home/o'p/r.json\""
        );
    }

    /// The receipt the `undo_*` tests read back: two contacts from LoTW,
    /// imported at the time the Design for review shows.
    fn design_receipt() -> pancetta_qso::adif_import::ImportReceipt {
        pancetta_qso::adif_import::ImportReceipt {
            version: pancetta_qso::adif_import::RECEIPT_VERSION,
            logbook: PathBuf::from(LOGBOOK),
            import_file: PathBuf::from("/home/op/lotw.adi"),
            imported_at: UtcTimestamp::from_ymd_hms(2026, 10, 26, 10, 15, 0).unwrap(),
            contacts: 2,
            backup: Some(PathBuf::from(BACKUP)),
            offset: 153,
            added: String::new(),
            undone_at: None,
        }
    }

    #[test]
    fn undo_report_matches_the_design() {
        let text = format_undo_report(
            &design_receipt(),
            Path::new(LOGBOOK),
            Path::new("/home/op/.pancetta/qsos.adi.bak.1"),
            1,
        );
        assert_eq!(
            text,
            concat!(
                "Import:      /home/op/lotw.adi (2 contacts, added 2026-10-26 10:15 UTC)\n",
                "Logbook:     /home/op/.pancetta/qsos.adi\n",
                "Backup:      /home/op/.pancetta/qsos.adi.bak.1\n",
                "\n",
                "  Removed:            2\n",
                "  Logged since, kept: 1\n",
                "\n",
                "Pancetta drops the removed contacts from its search index and its worked-station history the next time it starts.\n",
            )
        );
        // Undo works while Pancetta runs; it never tells the operator to stop it.
        assert!(!text.contains("stop"), "{text}");
    }

    #[test]
    fn undo_errors_match_the_design() {
        let undone = UtcTimestamp::from_ymd_hms(2026, 10, 26, 10, 20, 0).unwrap();
        assert_eq!(
            UndoRefusal::AlreadyUndone(undone).to_string(),
            "This import was already undone at 2026-10-26 10:20 UTC; your logbook was not changed."
        );
        assert_eq!(
            UndoRefusal::OtherLogbook {
                receipt: Path::new("/other/.pancetta/qsos.adi"),
                logbook: Path::new(LOGBOOK),
            }
            .to_string(),
            "This receipt belongs to the logbook /other/.pancetta/qsos.adi, not \
             /home/op/.pancetta/qsos.adi; nothing was changed."
        );
        let not_found = "Your logbook no longer holds the contacts this import added exactly as \
                         they were added, so they cannot be removed automatically; nothing was \
                         changed.";
        assert_eq!(
            UndoRefusal::BlockNotFound {
                backup: Some(Path::new(BACKUP)),
            }
            .to_string(),
            format!(
                "{not_found} Your logbook as it was before the import is \
                 /home/op/.pancetta/qsos.adi.bak."
            )
        );
        assert_eq!(
            UndoRefusal::BlockNotFound { backup: None }.to_string(),
            format!("{not_found} There was no logbook before this import.")
        );
    }

    /// The refusal names the commands' real 30 s wait, whatever wait the
    /// caller passed (here a short one, so the test is quick) (PAN-214).
    #[tokio::test]
    async fn waiting_for_the_logbook_gives_up_with_the_designed_error() {
        use pancetta_qso::logbook_lock::LogbookLock;
        let dir = tempfile::tempdir().unwrap();
        let adif = dir.path().join("qsos.adi");
        let holder = LogbookLock::open(&adif).unwrap();
        let _held = holder
            .try_lock()
            .unwrap()
            .expect("nobody else holds the lock");
        let waiter = LogbookLock::open(&adif).unwrap();
        let short = std::time::Duration::from_millis(150);

        for (verb, unchanged) in [
            (Verb::Import, "nothing was imported."),
            (Verb::Undo, "nothing was changed."),
        ] {
            let refusal = match wait_for_logbook(&waiter, &adif, short, verb).await {
                Ok(_) => panic!("the lock is held, so the wait must give up"),
                Err(e) => e.to_string(),
            };
            assert_eq!(
                refusal,
                format!(
                    "{} stayed busy for 30 seconds (is another `pancetta import` running?); \
                     {unchanged}",
                    adif.display()
                )
            );
        }
    }

    /// An undo that runs while an import is still indexing finds the
    /// import's rebuild marker already there. The import must then leave it
    /// when it finishes: the undo's rewrite of the logbook can be older than
    /// the import's index commit, so the marker is the only thing left that
    /// makes the next start drop the removed contacts (PAN-214).
    #[tokio::test]
    async fn an_import_leaves_a_rebuild_marker_another_request_took_over() {
        let dir = tempfile::tempdir().unwrap();
        let adif = dir.path().join("qsos.adi");
        let marker = dir.path().join("qso.db.rebuild");

        assert!(mark_index_incomplete(&marker, "import a.json").unwrap());
        assert!(!mark_index_incomplete(&marker, "undo b.json").unwrap());
        clear_own_index_marker(&adif, &marker, "import a.json").await;
        assert!(
            marker.exists(),
            "the undo's rebuild request must survive the import's cleanup"
        );

        let own = dir.path().join("own.rebuild");
        assert!(mark_index_incomplete(&own, "import c.json").unwrap());
        clear_own_index_marker(&adif, &own, "import c.json").await;
        assert!(
            !own.exists(),
            "an untouched marker is the import's to clear"
        );
    }

    /// Taking over a marker never writes through a symlink planted at it.
    #[cfg(unix)]
    #[test]
    fn taking_over_a_rebuild_marker_never_follows_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("unrelated.txt");
        std::fs::write(&target, "keep me").unwrap();
        let marker = dir.path().join("qso.db.rebuild");
        std::os::unix::fs::symlink(&target, &marker).unwrap();

        assert!(!mark_index_incomplete(&marker, "undo b.json").unwrap());

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
        assert!(!std::fs::symlink_metadata(&marker)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "undo b.json\n");
    }

    #[test]
    fn import_report_nothing_to_add() {
        let plan = ImportPlan {
            records_in_file: 5,
            to_add: Vec::new(),
            duplicates_in_logbook: 4,
            duplicates_in_file: 0,
            unreadable: vec![missing_date(4)],
            logbook_contacts: 6,
            logbook_unreadable: 0,
        };
        let text = header(&plan, true) + &format_import_report(&plan, ImportOutcome::NothingAdded);
        assert_eq!(
            text,
            concat!(
                "Import file: /home/op/wsjtx_log.adi (5 records)\n",
                "Logbook:     /home/op/.pancetta/qsos.adi (6 contacts)\n",
                "\n",
                "  Added:              0\n",
                "  Duplicates skipped: 4  (4 already in your logbook)\n",
                "  Could not read:     1\n",
                "\n",
                "Records that could not be read:\n",
                "  record 4 (K1ABC): Missing required field: QSO_DATE\n",
                "\n",
                "Nothing to add; your logbook was not changed.\n",
            )
        );
        // An empty preview ends the same way, without the "not changed" part.
        let preview = format_import_report(&plan, ImportOutcome::DryRun);
        assert!(preview.ends_with("\n\nNothing to add.\n"), "{preview}");
    }

    #[test]
    fn import_report_omits_duplicate_detail_when_zero() {
        let none = ImportPlan {
            to_add: records(3),
            records_in_file: 3,
            ..ImportPlan::default()
        };
        let text = format_import_report(&none, ImportOutcome::DryRun);
        assert!(text.contains("  Duplicates skipped: 0\n"), "{text}");
        assert!(!text.contains('('), "{text}");
        assert!(text.contains("  Could not read:     0\n"), "{text}");
        assert!(!text.contains("Records that could not be read"), "{text}");

        let in_file_only = ImportPlan {
            duplicates_in_file: 1,
            ..ImportPlan::default()
        };
        let text = format_import_report(&in_file_only, ImportOutcome::DryRun);
        assert!(
            text.contains("  Duplicates skipped: 1  (1 repeated in the file)\n"),
            "{text}"
        );
    }

    #[test]
    fn import_report_caps_the_unreadable_list_at_20() {
        let plan = ImportPlan {
            records_in_file: 23,
            unreadable: (1..=23)
                .map(|n| UnreadableRecord {
                    record_number: n,
                    call: None,
                    reason: "Invalid field format: CALL:x".to_string(),
                })
                .collect(),
            ..ImportPlan::default()
        };
        let text = format_import_report(&plan, ImportOutcome::DryRun);
        assert!(text.contains("  Could not read:     23\n"), "{text}");
        assert_eq!(text.matches("  record ").count(), 20, "{text}");
        assert!(
            text.contains("  record 20: Invalid field format: CALL:x\n  ...and 3 more\n"),
            "{text}"
        );
        assert!(!text.contains("record 21"), "{text}");
    }

    #[test]
    fn import_report_pluralises() {
        let plan = ImportPlan {
            records_in_file: 1,
            to_add: records(1),
            logbook_contacts: 1,
            ..ImportPlan::default()
        };
        let text = header(&plan, true) + &format_import_report(&plan, ImportOutcome::DryRun);
        assert!(
            text.contains("Import file: /home/op/wsjtx_log.adi (1 record)\n"),
            "{text}"
        );
        assert!(
            text.contains("Logbook:     /home/op/.pancetta/qsos.adi (1 contact)\n"),
            "{text}"
        );
        assert!(
            text.ends_with("\nRun again without --dry-run to add this contact.\n"),
            "{text}"
        );
    }

    #[test]
    fn import_header_warns_about_unreadable_logbook_records() {
        let plan = ImportPlan {
            logbook_unreadable: 3,
            ..design_plan()
        };
        assert!(header(&plan, true).ends_with(concat!(
            "Logbook:     /home/op/.pancetta/qsos.adi (2 contacts)\n",
            "Warning: 3 record(s) in your logbook could not be read and were not used to \
             find duplicates.\n",
        )));
        assert!(!header(&design_plan(), true).contains("Warning"));
    }

    /// The import file is untrusted text: a CALL or field spec holding an
    /// escape sequence must not reach the terminal raw.
    #[test]
    fn import_report_escapes_control_characters_from_the_file() {
        let plan = ImportPlan {
            unreadable: vec![UnreadableRecord {
                record_number: 2,
                call: Some("K1\u{1b}[2J".to_string()),
                reason: "Invalid field format: CALL:\nx".to_string(),
            }],
            ..ImportPlan::default()
        };
        let text = format_import_report(&plan, ImportOutcome::DryRun);
        assert!(!text.contains('\u{1b}'), "{text}");
        assert!(
            text.contains("  record 2 (K1\\u{1b}[2J): Invalid field format: CALL:\\nx\n"),
            "{text}"
        );
    }

    /// The help text promises the duplicate window in words; it must name
    /// the planner's real value.
    #[test]
    fn import_help_states_the_duplicate_window() {
        use clap::CommandFactory;
        let mut cli = Cli::command();
        let help = cli
            .find_subcommand_mut("import")
            .expect("import subcommand")
            .render_long_help()
            .to_string();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            help.contains(&format!(
                "within {} minutes",
                pancetta_qso::adif_import::DUPLICATE_WINDOW_MINUTES
            )),
            "{help}"
        );
        assert!(help.contains("~/.pancetta/qsos.adi.bak"), "{help}");
        assert!(help.contains("-n, --dry-run"), "{help}");
        assert!(help.contains("receipt in ~/.pancetta/imports/"), "{help}");
        assert!(help.contains("--undo <RECEIPT>"), "{help}");
    }

    #[test]
    fn import_duplicate_window_is_thirty_minutes() {
        assert_eq!(pancetta_qso::adif_import::DUPLICATE_WINDOW_MINUTES, 30);
    }
}

#[cfg(test)]
#[path = "main/tests/instance_lock_command_tests.rs"]
mod instance_lock_command_tests;

#[cfg(test)]
#[path = "main/tests/data_dir_hint_tests.rs"]
mod data_dir_hint_tests;

#[cfg(test)]
#[path = "main/tests/vox_setup_tests.rs"]
mod vox_setup_tests;

#[cfg(test)]
mod wizard_validation_tests {
    use super::*;
    use pancetta_config::Config;

    #[test]
    fn normalize_grid_uppercases_field_lowercases_subsquare() {
        assert_eq!(normalize_grid("fn42"), "FN42");
        assert_eq!(normalize_grid("fn42AB"), "FN42ab");
        assert_eq!(normalize_grid("FN42ab"), "FN42ab");
        assert_eq!(normalize_grid("fn42ab19"), "FN42ab19");
    }

    #[test]
    fn try_set_station_field_accepts_valid_and_rejects_invalid() {
        let cfg = Config::default();
        // Valid callsign, any case
        let ok = try_set_station_field(&cfg, StationField::Callsign, "k5arh").unwrap();
        assert_eq!(ok.station.callsign, "K5ARH");
        // Letters-only callsign must be rejected (validator requires a digit)
        assert!(try_set_station_field(&cfg, StationField::Callsign, "KARH").is_err());
        // Lowercase grid input must be normalized then accepted
        let ok = try_set_station_field(&cfg, StationField::Grid, "fn42").unwrap();
        assert_eq!(ok.station.grid_square, "FN42");
        // Garbage grid must be rejected, not stored
        assert!(try_set_station_field(&cfg, StationField::Grid, "12ab").is_err());
        assert!(try_set_station_field(&cfg, StationField::Grid, "FN4").is_err());
    }

    #[test]
    fn debrick_gate_only_fires_interactive_tui_runs() {
        assert!(offer_wizard_on_load_failure(false, false, false, true));
        assert!(!offer_wizard_on_load_failure(true, false, false, true)); // headless
        assert!(!offer_wizard_on_load_failure(false, true, false, true)); // --wav
        assert!(!offer_wizard_on_load_failure(false, false, true, true)); // --replay
        assert!(!offer_wizard_on_load_failure(false, false, false, false)); // piped stdin
    }

    // Regression test for the run_first_time_setup validate-then-Ok(Some(..))
    // bug: power_watts is a plain struct field (not routed through
    // try_set_station_field's own validate-and-reject loop like callsign/grid
    // are), so an out-of-range value typed at that prompt used to slip past
    // the wizard's final validate() check and become a live, invalid
    // in-memory config. This confirms the validator this fix relies on
    // actually rejects such a config, so run_first_time_setup's `Ok(None)`
    // branch is reachable and correct.
    #[test]
    fn out_of_range_power_watts_fails_config_validate() {
        let mut cfg = Config::default();
        cfg.station.power_watts = 0;
        assert!(cfg.validate().is_err());

        let mut cfg = Config::default();
        cfg.station.power_watts = 5000;
        assert!(cfg.validate().is_err());
    }

    /// PAN-357 AC11: the wizard lists only methods that key the rig.
    #[test]
    fn wizard_offers_only_implemented_ptt_methods() {
        use pancetta_config::rig::PttMethod;
        assert_eq!(
            wizard_ptt_methods(),
            [
                (
                    PttMethod::None,
                    "None (default: key through rigctld, same as CAT)"
                ),
                (PttMethod::Cat, "CAT (key through rigctld)"),
                (
                    PttMethod::SerialRts,
                    "Serial RTS (a serial port's RTS line keys the rig; may be the CAT port)"
                ),
                (
                    PttMethod::SerialDtr,
                    "Serial DTR (a serial port's DTR line keys the rig; may be the CAT port)"
                ),
                (
                    PttMethod::Cm108,
                    "CM108 (a CM108 sound card's GPIO keys the rig)"
                ),
                (PttMethod::Vox, "VOX (the interface keys on audio)"),
            ]
        );
    }

    /// PAN-357 AC11, PAN-476: a Serial RTS choice without a PTT port is not
    /// kept; one on the CAT port or a separate port is.
    #[test]
    fn wizard_serial_rts_choice_accepts_the_cat_port() {
        use pancetta_config::rig::PttMethod;
        let mut cfg = Config::default();
        cfg.rig.interface.enabled = true;
        cfg.rig.interface.port = "/dev/ttyUSB0".to_string();
        let needs_device = "rig.ptt.method = \"serial_rts\" needs rig.ptt.device, the serial \
                            port whose RTS line keys the rig.";
        for device in [None, Some(String::new()), Some("   ".to_string())] {
            assert_eq!(
                apply_wizard_ptt_choice(&cfg, PttMethod::SerialRts, device.clone()).unwrap_err(),
                needs_device,
                "device {device:?}"
            );
        }
        let shared =
            apply_wizard_ptt_choice(&cfg, PttMethod::SerialRts, Some("/dev/ttyUSB0".to_string()))
                .expect("serial_rts on the CAT port is kept (PAN-476)");
        assert_eq!(shared.rig.ptt.device.as_deref(), Some("/dev/ttyUSB0"));
        let chosen =
            apply_wizard_ptt_choice(&cfg, PttMethod::SerialRts, Some("/dev/ttyUSB1".to_string()))
                .unwrap();
        assert_eq!(chosen.rig.ptt.method, PttMethod::SerialRts);
        assert_eq!(chosen.rig.ptt.device.as_deref(), Some("/dev/ttyUSB1"));
        assert_eq!(
            wizard_ptt_summary(&chosen.rig.ptt),
            "SerialRts (/dev/ttyUSB1)"
        );
        assert_eq!(wizard_ptt_summary(&cfg.rig.ptt), "None");
    }

    /// PAN-476: CM108 and Serial DTR need a device; CM108 refuses the CAT
    /// port, and both name their device in the summary.
    #[test]
    fn wizard_cm108_and_dtr_choices_need_a_device() {
        use pancetta_config::rig::PttMethod;
        let mut cfg = Config::default();
        cfg.rig.interface.enabled = true;
        cfg.rig.interface.port = "/dev/ttyUSB0".to_string();
        for device in [None, Some(String::new()), Some("   ".to_string())] {
            assert_eq!(
                apply_wizard_ptt_choice(&cfg, PttMethod::Cm108, device.clone()).unwrap_err(),
                "rig.ptt.method = \"cm108\" needs rig.ptt.device, the CM108 HID device whose \
                 GPIO keys the rig (for example /dev/hidraw0).",
                "device {device:?}"
            );
            assert_eq!(
                apply_wizard_ptt_choice(&cfg, PttMethod::SerialDtr, device.clone()).unwrap_err(),
                "rig.ptt.method = \"serial_dtr\" needs rig.ptt.device, the serial port whose \
                 DTR line keys the rig.",
                "device {device:?}"
            );
        }
        assert_eq!(
            apply_wizard_ptt_choice(&cfg, PttMethod::Cm108, Some("/dev/ttyUSB0".to_string()))
                .unwrap_err(),
            "rig.ptt.device = \"/dev/ttyUSB0\" is the CAT port (rig.interface.port). cm108 \
             needs the CM108 HID device (for example /dev/hidraw0), not a serial port."
        );
        let cm108 =
            apply_wizard_ptt_choice(&cfg, PttMethod::Cm108, Some("/dev/hidraw0".to_string()))
                .unwrap();
        assert_eq!(wizard_ptt_summary(&cm108.rig.ptt), "Cm108 (/dev/hidraw0)");
        let dtr =
            apply_wizard_ptt_choice(&cfg, PttMethod::SerialDtr, Some("/dev/ttyUSB1".to_string()))
                .unwrap();
        assert_eq!(wizard_ptt_summary(&dtr.rig.ptt), "SerialDtr (/dev/ttyUSB1)");
        assert!(
            apply_wizard_ptt_choice(&cfg, PttMethod::SerialDtr, Some("/dev/ttyUSB0".to_string()))
                .is_ok(),
            "serial_dtr may use the CAT port"
        );
    }

    /// PAN-476: the device prompt follows the method, and the rigctld note
    /// prints only for choices managed rigctld keys.
    #[test]
    fn wizard_device_prompt_and_rigctld_note_follow_the_method() {
        use pancetta_config::rig::PttMethod;
        assert_eq!(
            wizard_ptt_device_prompt(&PttMethod::SerialRts),
            Some("Serial PTT port, whose RTS line keys the rig")
        );
        assert_eq!(
            wizard_ptt_device_prompt(&PttMethod::SerialDtr),
            Some("Serial PTT port, whose DTR line keys the rig")
        );
        assert_eq!(
            wizard_ptt_device_prompt(&PttMethod::Cm108),
            Some("CM108 HID device, for example /dev/hidraw0")
        );
        for method in [PttMethod::None, PttMethod::Cat] {
            assert_eq!(wizard_ptt_device_prompt(&method), None, "{method:?}");
        }

        let mut cfg = Config::default();
        cfg.rig.interface.enabled = true;
        cfg.rig.interface.port = "/dev/ttyUSB0".to_string();
        let with = |method: PttMethod, device: Option<&str>| {
            apply_wizard_ptt_choice(&cfg, method, device.map(str::to_string)).unwrap()
        };
        assert_eq!(
            wizard_rigctld_note(&with(PttMethod::Cm108, Some("/dev/hidraw0"))).as_deref(),
            Some(
                "Pancetta keys this through the rigctld it starts (-P CM108 -p /dev/hidraw0). \
                 Stop any other rigctld on that port first."
            )
        );
        assert_eq!(
            wizard_rigctld_note(&with(PttMethod::SerialDtr, Some("/dev/ttyUSB1"))).as_deref(),
            Some(
                "Pancetta keys this through the rigctld it starts (-P DTR -p /dev/ttyUSB1). \
                 Stop any other rigctld on that port first."
            )
        );
        assert_eq!(
            wizard_rigctld_note(&with(PttMethod::SerialRts, Some("/dev/ttyUSB0"))).as_deref(),
            Some(
                "Pancetta keys this through the rigctld it starts (-P RTS -p /dev/ttyUSB0). \
                 Stop any other rigctld on that port first."
            )
        );
        for (method, device) in [
            (PttMethod::SerialRts, Some("/dev/ttyUSB1")),
            (PttMethod::Cat, None),
            (PttMethod::None, None),
        ] {
            assert_eq!(
                wizard_rigctld_note(&with(method.clone(), device)),
                None,
                "{method:?}"
            );
        }
    }
}

#[cfg(test)]
mod microphone_command_tests {
    use super::*;
    #[test]
    fn opens_microphone_only_for_live_capture_commands() {
        for args in [
            vec![],
            vec!["--headless"],
            vec!["run"],
            vec!["--headless", "--test-tx", "N0CALL N0CALL 73"],
            vec!["doctor"],
            vec!["doctor", "--json"],
        ] {
            let cli = Cli::try_parse_from(std::iter::once("pancetta").chain(args)).unwrap();
            assert!(opens_microphone(&cli, false));
        }
        for args in [
            vec!["--no-audio"],
            vec!["--headless", "--no-audio"],
            vec!["--wav", "x.wav"],
            vec!["--replay", "dir"],
            vec!["info"],
            vec!["setup"],
            vec!["test-audio", "--list"],
            vec!["config", "--show"],
            vec!["completions", "zsh"],
            vec!["completions", "bash"],
            vec!["completions", "powershell"],
        ] {
            let cli = Cli::try_parse_from(std::iter::once("pancetta").chain(args)).unwrap();
            assert!(!opens_microphone(&cli, false));
        }
    }

    /// Stub audio synthesizes a tone without a capture device, so a stub run
    /// neither relaunches for microphone identity nor waits for approval.
    /// `doctor` still probes the real device.
    #[test]
    fn stub_audio_never_opens_the_microphone_for_the_service() {
        for args in [vec![], vec!["--headless"], vec!["run"]] {
            let cli = Cli::try_parse_from(std::iter::once("pancetta").chain(args)).unwrap();
            assert!(!opens_microphone(&cli, true));
            assert!(!live_capture(&cli, true));
            assert!(live_capture(&cli, false));
        }
        let doctor = Cli::try_parse_from(["pancetta", "doctor"]).unwrap();
        assert!(opens_microphone(&doctor, true));
    }
}

#[cfg(all(test, unix))]
mod pan333_panic_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};

    fn isolated(mode: &str) -> std::process::Output {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pan333_panic_tests::pan333_hook_child",
                "--nocapture",
            ])
            .env("PAN333_HOOK_CHILD", mode)
            .output()
            .unwrap()
    }

    #[test]
    fn pan333_headless_restore_is_noop() {
        let output = isolated("headless");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.stdout.contains(&0x1b));
        assert!(!output.stderr.contains(&0x1b));
    }

    #[test]
    fn pan333_panic_restores_before_diagnostic() {
        let output = isolated("active");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Validate round 1 finding (`main.rs` panic hook): a panic on a
    /// non-main thread is caught or supervised and the process keeps
    /// running the TUI; the hook must not restore the terminal under it.
    #[test]
    fn pan333_worker_panic_keeps_terminal_for_running_tui() {
        let output = isolated("worker");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn pan333_hook_child() {
        let Ok(mode) = std::env::var("PAN333_HOOK_CHILD") else {
            return;
        };
        if mode == "headless" {
            pancetta_tui::tui_runner::restore_terminal();
            return;
        }
        // SAFETY: openpty receives writable fd slots and a valid winsize; null
        // name/termios pointers request defaults. Success is checked before using
        // the fds, which become uniquely owned Files. dup saves stdin/stdout before
        // dup2 redirects them in this isolated child process.
        let (mut master, slave, saved_stdout, saved_stdin) = unsafe {
            let (mut master, mut slave) = (0, 0);
            let mut size = libc::winsize {
                ws_row: 40,
                ws_col: 120,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut size
                ),
                0
            );
            libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK);
            let saved = libc::dup(1);
            assert!(saved >= 0);
            let saved_stdin = libc::dup(0);
            assert!(saved_stdin >= 0);
            assert_eq!(libc::dup2(slave, 0), 0);
            assert_eq!(libc::dup2(slave, 1), 1);
            (
                std::fs::File::from_raw_fd(master),
                std::fs::File::from_raw_fd(slave),
                saved,
                saved_stdin,
            )
        };
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = stop.clone();
        let reader = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let mut output = Vec::new();
            let mut scan = 0;
            loop {
                let mut buf = [0; 4096];
                match master.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        output.extend_from_slice(&buf[..n]);
                        while let Some(i) = output[scan..].windows(4).position(|s| s == b"\x1b[6n")
                        {
                            scan += i + 4;
                            master.write_all(b"\x1b[1;1R").unwrap();
                        }
                    }
                    _ if reader_stop.load(Ordering::Acquire) => break,
                    _ => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(15));
            }
            (output, master)
        });
        let rt = tokio::runtime::Runtime::new().unwrap();
        let runner = rt.block_on(async {
            let config = pancetta_tui::Config::default();
            let app = Arc::new(tokio::sync::RwLock::new(
                pancetta_tui::App::new(config.clone(), None).await.unwrap(),
            ));
            let (_tx, rx) = crossbeam_channel::unbounded();
            let (tx, _rx) = crossbeam_channel::unbounded();
            pancetta_tui::tui_runner::TuiRunner::new(
                app,
                config,
                rx,
                tx,
                Arc::new(AtomicBool::new(false)),
                Arc::new(std::sync::atomic::AtomicU64::new(0)),
            )
            .unwrap()
        });
        let before = pancetta_lib::coordinator::panic_count();
        // The captured default hook proves chaining happens after restoration.
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            std::io::stdout()
                .write_all(b"PAN333_DEFAULT_DIAGNOSTIC")
                .unwrap();
            default_hook(info);
        }));
        install_panic_hook();
        if mode == "worker" {
            // A non-main-thread panic that the process survives: the hook
            // must count it but leave the terminal to the running TUI.
            std::thread::Builder::new()
                .name("pan333-worker".to_string())
                .spawn(|| {
                    assert!(std::panic::catch_unwind(|| panic!("worker panic")).is_err());
                })
                .unwrap()
                .join()
                .unwrap();
            assert_eq!(pancetta_lib::coordinator::panic_count(), before + 1);
            // Raw mode must still be active: the hook skipped restoration,
            // so the TUI keeps its alternate screen and input handling.
            // SAFETY: termios contains integer fields and arrays, all valid when zeroed.
            let mut term = unsafe { std::mem::zeroed::<libc::termios>() };
            // SAFETY: slave owns an open PTY fd and term is writable for the call.
            assert_eq!(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut term) }, 0);
            assert_eq!(
                term.c_lflag & libc::ICANON,
                0,
                "hook restored the terminal under the still-running TUI"
            );
        } else {
            // The hook restores only on the process-exit path, so the panic
            // must come from a thread named like the main thread; libtest
            // runs this test on a thread named after the test itself.
            std::thread::Builder::new()
                .name("main".to_string())
                .spawn(|| {
                    assert!(std::panic::catch_unwind(|| panic!("simulated panic")).is_err());
                })
                .unwrap()
                .join()
                .unwrap();
            assert_eq!(pancetta_lib::coordinator::panic_count(), before + 1);
        }
        drop(runner);
        std::io::stdout().flush().unwrap();
        // SAFETY: saved_stdout and saved_stdin are live dup-owned fds. Restore
        // their standard descriptors before closing each saved fd exactly once.
        unsafe {
            libc::dup2(saved_stdout, 1);
            libc::close(saved_stdout);
            libc::dup2(saved_stdin, 0);
            libc::close(saved_stdin);
        }
        stop.store(true, Ordering::Release);
        let (output, _master) = reader.join().unwrap();
        let output = String::from_utf8_lossy(&output).into_owned();
        let diagnostic = output.find("PAN333_DEFAULT_DIAGNOSTIC").unwrap();
        if mode == "worker" {
            // The hook restored nothing during the panic: the alternate
            // screen is left only by the runner's own teardown (drop),
            // which still owns the terminal, so it comes after the
            // diagnostic instead of before it.
            assert!(diagnostic < output.find("\x1b[?1049l").unwrap(), "{output}");
        } else {
            assert!(output.find("\x1b[?1049l").unwrap() < diagnostic, "{output}");
            assert!(output.find("\x1b[?25h").unwrap() < diagnostic, "{output}");
        }
        // SAFETY: termios contains integer fields and arrays, all valid when zeroed.
        let mut term = unsafe { std::mem::zeroed::<libc::termios>() };
        // SAFETY: slave owns an open PTY fd and term is writable for the call.
        assert_eq!(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut term) }, 0);
        assert_ne!(term.c_lflag & libc::ICANON, 0);
    }
}

#[cfg(test)]
mod docs_cli_drift;

fn completions_command(args: &CompletionsArgs) -> Result<()> {
    completions::write_script(
        &mut std::io::stdout().lock(),
        &completions::script(args.shell, Cli::command()),
    )?;
    Ok(())
}

#[cfg(test)]
mod build_identity;
