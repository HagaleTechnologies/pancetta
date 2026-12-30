#![forbid(unsafe_code)]
//! # pancetta-config
//!
//! TOML-based configuration with hot-reload — used by all crates at startup.
//!
//! A comprehensive configuration management system for Pancetta amateur radio software
//! that provides hierarchical configuration loading, hot-reload capability, and
//! structured settings management.
//!
//! ## Data Flow
//! config file (TOML) -> **pancetta-config** -> every other crate (read at startup / on file change)
//!
//! ## Key Types
//! - [`Config`] -- top-level configuration struct (station, audio, rig, network, UI)
//! - [`ConfigManager`] -- loads configuration and broadcasts hot-reload events
//! - [`ConfigError`] -- configuration-specific error type
//! - [`StationConfig`] -- callsign, grid square, operating preferences
//! - [`AudioConfig`] -- input/output device selection, sample rates
//!
//! ## Crate Relationships
//! - Receives from: filesystem (TOML config files)
//! - Sends to: all crates (`pancetta-audio`, `pancetta-ft8`, `pancetta-qso`,
//!   `pancetta-hamlib`, `pancetta-dx`, `pancetta-cqdx`, `pancetta`)
//!
//! ## Features
//!
//! - **Hierarchical Configuration**: Merges configuration from defaults → system → user → CLI
//! - **Hot Reload**: Automatically reloads configuration when files change
//! - **Type Safety**: Strongly typed configuration structures with validation
//! - **TOML Format**: Human-readable configuration files
//! - **Modular Design**: Separate modules for different configuration domains
//!
//! ## Usage
//!
//! ```rust,ignore
//! use pancetta_config::{Config, ConfigManager, ConfigError};
//!
//! // Load configuration with defaults
//! let config = Config::load_default()?;
//!
//! // Create a configuration manager with hot-reload
//! let mut manager = ConfigManager::new()?;
//! manager.start_watching()?;
//!
//! // Access configuration sections
//! println!("Callsign: {}", config.station.callsign);
//! println!("Audio device: {}", config.audio.input_device);
//! ```

#![allow(missing_docs)] // TODO: documentation pass pending — see CONTRIBUTING.md

use pancetta_core::time::UtcTimestamp;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;
use tracing::{debug, info};

// Re-export all configuration modules
pub mod alerts;
pub mod audio;
pub mod autonomous;
pub mod contest;
pub mod database;
pub mod decode_history;
pub mod decoder;
pub mod duplicate_check;
pub mod fox;
pub mod hot_reload;
pub mod hound;
pub mod loader;
pub mod logging;
pub mod network;
pub mod never_call;
pub mod rig;
pub mod secrets;
pub mod station;
pub mod tx_placement;
pub mod ui;
pub mod watchlist;

pub use alerts::*;
pub use audio::*;
pub use autonomous::*;
pub use contest::*;
pub use database::*;
pub use decode_history::*;
pub use decoder::*;
pub use duplicate_check::*;
pub use fox::*;
pub use hound::*;
pub use loader::*;
pub use logging::*;
pub use network::*;
pub use never_call::*;
pub use rig::*;
pub use secrets::describe_load_failure;
pub use station::*;
pub use tx_placement::*;
pub use ui::*;
pub use watchlist::*;

/// Configuration error types
#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("TOML parsing error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("JSON parsing error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("File watcher error: {0}")]
    Watcher(#[from] notify::Error),

    #[error("Configuration file not found: {0}")]
    FileNotFound(PathBuf),

    /// An optional source that is intentionally inactive this run (e.g. the
    /// command-line source when CLI parsing lives in `main.rs`, or the
    /// environment source when no `PANCETTA_*` vars are set). NOT a parse
    /// failure — the loader skips it quietly rather than warning the operator.
    #[error("Configuration source skipped: {0}")]
    SourceSkipped(String),

    #[error("Invalid configuration value: {field} = {value}")]
    InvalidValue { field: String, value: String },

    #[error("Missing required configuration: {0}")]
    MissingRequired(String),

    /// A config file that exists failed to load (syntax error, wrong type,
    /// unreadable). Always fatal (PAN-90): pancetta never silently runs on
    /// defaults in place of a file the operator wrote. The inner error is
    /// named `reason`, not `source`, so `anyhow` doesn't print it twice.
    #[error("config file {} failed to load: {reason}", path.display())]
    FileLoad {
        path: PathBuf,
        reason: Box<ConfigError>,
    },
}

/// What a configuration load actually read (PAN-90), so
/// `pancetta config --validate` can say "my file parsed" rather than only
/// "the effective config validates".
#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    /// Config files read, in merge order (later entries override earlier
    /// ones). Empty when no config file was found.
    pub files: Vec<PathBuf>,
    /// Directories searched, lowest to highest precedence. Empty for an
    /// explicit `--config` file.
    pub searched: Vec<PathBuf>,
    /// Non-fatal load warnings (unknown sections/keys, ...).
    pub warnings: Vec<String>,
}

/// Result type for configuration operations
pub type ConfigResult<T> = Result<T, ConfigError>;

/// Main configuration structure that combines all settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Station configuration (callsign, grid, power)
    #[serde(default)]
    pub station: StationConfig,

    /// Audio device and processing settings
    #[serde(default)]
    pub audio: AudioConfig,

    /// Rig control and interface settings
    #[serde(default)]
    pub rig: RigConfig,

    /// User interface preferences
    #[serde(default)]
    pub ui: UiConfig,

    /// Network services configuration
    #[serde(default)]
    pub network: NetworkConfig,

    /// Autonomous operator configuration
    #[serde(default)]
    pub autonomous: AutonomousConfig,

    #[serde(default)]
    pub alerts: AlertsConfig,
    #[serde(default)]
    pub watchlist: WatchlistConfig,
    /// Stations pancetta never calls or answers (PAN-565).
    #[serde(default)]
    pub never_call: NeverCallConfig,

    /// Hound (DXpedition chaser) audio-region configuration
    #[serde(default)]
    pub hound: hound::HoundConfig,

    /// Fox (DXpedition operator) configuration
    #[serde(default)]
    pub fox: fox::FoxConfig,

    /// TX-placement instrument configuration (opt-in auto-repark)
    #[serde(default)]
    pub tx_placement: tx_placement::TxPlacementConfig,

    /// Decoder effort/budget configuration
    #[serde(default)]
    pub decoder: decoder::DecoderConfig,

    /// Duplicate-QSO checking (don't call the same station twice)
    #[serde(default)]
    pub duplicate_checking: duplicate_check::DuplicateCheckingConfig,

    /// Database / QSO-log persistence (Layer 2 timeline persistence)
    #[serde(default)]
    pub database: database::DatabaseConfig,

    /// Attribution preferences for new logbook records.
    #[serde(default)]
    pub logging: LoggingConfig,

    /// Monthly WSJT-X style ALL.TXT decode and TX history (PAN-567).
    #[serde(default)]
    pub decode_history: decode_history::DecodeHistoryConfig,

    /// Contest scoring (PAN-50). Optional startup-only opt-in; absent means
    /// contest scoring is disabled and nothing changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contest: Option<contest::ContestScoringConfig>,

    /// Metadata about the configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ConfigMetadata>,
}

/// Configuration metadata for tracking and debugging
#[derive(Debug, Clone, Serialize, Deserialize)]
///
/// Field-level `#[serde(default)]` (not a container default, and no `Default`
/// impl) so a partial `[metadata]` table from an old example file parses
/// instead of failing the load (PAN-90). `Config` itself deliberately has no
/// container default: `Config::default()` mints a random `instance_id`, and a
/// file without `[metadata]` must keep deserializing to `metadata: None`.
pub struct ConfigMetadata {
    /// Configuration schema version
    #[serde(default)]
    pub version: String,

    /// When this configuration was last modified
    #[serde(default)]
    pub last_modified: Option<UtcTimestamp>,

    /// Source files that contributed to this configuration
    #[serde(default)]
    pub sources: Vec<PathBuf>,

    /// Unique identifier for this configuration instance (nil when omitted)
    #[serde(default)]
    pub instance_id: uuid::Uuid,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            station: StationConfig::default(),
            audio: AudioConfig::default(),
            rig: RigConfig::default(),
            ui: UiConfig::default(),
            network: NetworkConfig::default(),
            autonomous: AutonomousConfig::default(),
            alerts: AlertsConfig::default(),
            watchlist: WatchlistConfig::default(),
            never_call: NeverCallConfig::default(),
            hound: hound::HoundConfig::default(),
            fox: fox::FoxConfig::default(),
            tx_placement: tx_placement::TxPlacementConfig::default(),
            decoder: decoder::DecoderConfig::default(),
            duplicate_checking: duplicate_check::DuplicateCheckingConfig::default(),
            database: database::DatabaseConfig::default(),
            logging: LoggingConfig::default(),
            decode_history: decode_history::DecodeHistoryConfig::default(),
            contest: None,
            metadata: Some(ConfigMetadata {
                version: "1.0".to_string(),
                last_modified: Some(UtcTimestamp::now()),
                sources: vec![],
                instance_id: uuid::Uuid::new_v4(),
            }),
        }
    }
}

/// Whether `parent` is the application-owned data directory (`~/.pancetta`,
/// or the `--data-dir` directory, PAN-376), as opposed to an arbitrary custom
/// `--config` parent this crate doesn't own. `app_dir` is taken explicitly
/// (rather than reading the process data directory internally) purely for
/// testability; production code passes
/// `pancetta_core::data_dir::try_current()`.
// rationale: only the cfg(unix) directory hardening calls it; its unit test runs everywhere
#[cfg_attr(not(unix), allow(dead_code))]
fn is_app_data_dir(parent: &std::path::Path, app_dir: Option<&std::path::Path>) -> bool {
    app_dir == Some(parent)
}

/// Push the `[ui] theme` load warning (PAN-387) when the label is unknown.
/// Every config loader that returns warnings calls this once, so an unknown
/// theme is never silent.
fn append_theme_warning(config: &Config, warnings: &mut Vec<String>) {
    if let Some(warning) = config.ui.theme_warning() {
        warnings.push(warning);
    }
}

/// Push the PAN-385 warning for a `[[autonomous.band_plan]]` that cannot act
/// because `autonomous.band_hopping.enabled` is off. Called beside
/// [`append_theme_warning`] by every config loader that returns warnings.
fn append_band_plan_warning(config: &Config, warnings: &mut Vec<String>) {
    if let Some(warning) = config.autonomous.band_plan_warning() {
        warnings.push(warning);
    }
}

/// Push one PAN-565 warning per `[watchlist] pinned` call that is also on
/// the never-call list (never-call wins). Called beside
/// [`append_band_plan_warning`] by every config loader that returns warnings.
fn append_never_call_overlap_warning(config: &Config, warnings: &mut Vec<String>) {
    warnings.extend(
        config
            .never_call
            .watchlist_overlap_warnings(&config.watchlist),
    );
}

impl Config {
    /// Bound a finite legacy TX gain after all config layers have merged.
    /// Invalid values remain untouched so validation can name the field.
    pub fn clamp_tx_drive(&mut self) -> Option<String> {
        let levels = &mut self.audio.levels;
        if !levels.output_gain_db.is_finite()
            || !levels.output_gain_ceiling_db.is_finite()
            || !(-20.0..=5.0).contains(&levels.output_gain_ceiling_db)
            || !levels.output_gain_floor_db.is_finite()
            || !(-20.0..=levels.output_gain_ceiling_db).contains(&levels.output_gain_floor_db)
        {
            return None;
        }
        let raw = levels.output_gain_db;
        let applied = raw.clamp(levels.output_gain_floor_db, levels.output_gain_ceiling_db);
        if raw == applied {
            return None;
        }
        levels.output_gain_db = applied;
        Some(format!(
            "audio.levels.output_gain_db {raw} dB is outside the selectable range; using {applied} dB"
        ))
    }

    /// Load configuration using the default search paths and hierarchy
    pub fn load_default() -> ConfigResult<Self> {
        let loader = ConfigLoader::new()?;
        loader.load()
    }

    /// Load configuration using the default search paths and hierarchy,
    /// additionally returning any non-fatal load warnings (e.g. an unknown
    /// section or key). The caller should surface these to the operator so a
    /// typo is never invisible. A clean load returns an empty warnings vec.
    /// A discovered config file that fails to load is an error
    /// ([`ConfigError::FileLoad`]), never a warning.
    pub fn load_default_with_warnings() -> ConfigResult<(Self, Vec<String>)> {
        let (config, warnings, _) = Self::load_default_with_warnings_and_files()?;
        Ok((config, warnings))
    }

    /// Load the effective config and report its contributing files in
    /// precedence order, so live targeted writes can use the source that won.
    pub fn load_default_with_warnings_and_files() -> ConfigResult<(Self, Vec<String>, Vec<PathBuf>)>
    {
        let loader = ConfigLoader::new()?;
        let config = loader.load()?;
        let mut warnings = loader.load_warnings();
        append_theme_warning(&config, &mut warnings);
        append_band_plan_warning(&config, &mut warnings);
        append_never_call_overlap_warning(&config, &mut warnings);
        Ok((config, warnings, loader.loaded_files()))
    }

    /// Like [`load_default_with_warnings`](Self::load_default_with_warnings),
    /// but the only config search directory is `dir` (PAN-376: `pancetta
    /// --data-dir DIR` without `--config`). Embedded defaults and `PANCETTA_*`
    /// environment overrides still apply.
    pub fn load_from_dir_with_warnings(dir: &std::path::Path) -> ConfigResult<(Self, Vec<String>)> {
        let (config, warnings, _) = Self::load_from_dir_with_warnings_and_files(dir)?;
        Ok((config, warnings))
    }

    /// Load from one directory and report its contributing files in precedence order.
    pub fn load_from_dir_with_warnings_and_files(
        dir: &std::path::Path,
    ) -> ConfigResult<(Self, Vec<String>, Vec<PathBuf>)> {
        let loader = ConfigLoader::with_search_paths(vec![dir.to_path_buf()])?;
        let config = loader.load()?;
        let mut warnings = loader.load_warnings();
        append_theme_warning(&config, &mut warnings);
        append_band_plan_warning(&config, &mut warnings);
        append_never_call_overlap_warning(&config, &mut warnings);
        Ok((config, warnings, loader.loaded_files()))
    }

    /// Like [`load_default_unvalidated`](Self::load_default_unvalidated), but
    /// the only config search directory is `dir` (PAN-376).
    pub fn load_from_dir_unvalidated(dir: &std::path::Path) -> ConfigResult<(Self, LoadReport)> {
        let loader = ConfigLoader::with_search_paths(vec![dir.to_path_buf()])?;
        let config = loader.load_merged()?;
        let mut warnings = loader.load_warnings();
        append_theme_warning(&config, &mut warnings);
        append_band_plan_warning(&config, &mut warnings);
        append_never_call_overlap_warning(&config, &mut warnings);
        let report = LoadReport {
            files: loader.loaded_files(),
            searched: loader.search_paths().to_vec(),
            warnings,
        };
        Ok((config, report))
    }

    /// Discover and merge the config files on the default search path
    /// WITHOUT running [`validate`](Self::validate): `pancetta config
    /// --validate` needs the report even when validation then fails. A file
    /// that exists but fails to load is fatal ([`ConfigError::FileLoad`]).
    pub fn load_default_unvalidated() -> ConfigResult<(Self, LoadReport)> {
        let loader = ConfigLoader::new()?;
        let config = loader.load_merged()?;
        let mut warnings = loader.load_warnings();
        append_theme_warning(&config, &mut warnings);
        append_band_plan_warning(&config, &mut warnings);
        append_never_call_overlap_warning(&config, &mut warnings);
        let report = LoadReport {
            files: loader.loaded_files(),
            searched: loader.search_paths().to_vec(),
            warnings,
        };
        Ok((config, report))
    }

    /// Load exactly one explicit config file (no validation), reporting it.
    /// Parse and IO errors are wrapped in [`ConfigError::FileLoad`] so the
    /// caller can name the failing file.
    pub fn load_from_file_with_report<P: AsRef<std::path::Path>>(
        path: P,
    ) -> ConfigResult<(Self, LoadReport)> {
        let path = path.as_ref();
        let wrap = |e: ConfigError| ConfigError::FileLoad {
            path: path.to_path_buf(),
            reason: Box::new(e),
        };
        let loader = ConfigLoader::new().map_err(wrap)?;
        let config = loader.load_from_file(path).map_err(wrap)?;
        let mut warnings = loader.load_warnings();
        append_theme_warning(&config, &mut warnings);
        append_band_plan_warning(&config, &mut warnings);
        append_never_call_overlap_warning(&config, &mut warnings);
        let report = LoadReport {
            files: vec![path.to_path_buf()],
            searched: Vec::new(),
            warnings,
        };
        Ok((config, report))
    }

    /// Load configuration from a specific file
    pub fn load_from_file<P: AsRef<std::path::Path>>(path: P) -> ConfigResult<Self> {
        let loader = ConfigLoader::new()?;
        let mut config = loader.load_from_file(path)?;
        if let Some(warning) = config.clamp_tx_drive() {
            tracing::warn!("{warning}");
        }
        Ok(config)
    }

    /// Load configuration from a specific file, additionally returning any
    /// non-fatal load warnings (e.g. an unrecognized top-level config
    /// section). See [`load_default_with_warnings`](Self::load_default_with_warnings)
    /// for the equivalent startup-path variant — this is the one hot-reload
    /// callers should use so the same warnings that reach the TUI at startup
    /// also reach it on a live reload.
    pub fn load_from_file_with_warnings<P: AsRef<std::path::Path>>(
        path: P,
    ) -> ConfigResult<(Self, Vec<String>)> {
        let loader = ConfigLoader::new()?;
        let mut config = loader.load_from_file(path)?;
        let mut warnings = loader.load_warnings();
        if let Some(warning) = config.clamp_tx_drive() {
            tracing::warn!("{warning}");
            warnings.push(warning);
        }
        append_theme_warning(&config, &mut warnings);
        append_band_plan_warning(&config, &mut warnings);
        append_never_call_overlap_warning(&config, &mut warnings);
        Ok((config, warnings))
    }

    /// Validate the entire configuration
    pub fn validate(&self) -> ConfigResult<()> {
        debug!("Validating configuration");

        // Validate each section
        self.station.validate_section()?;
        self.audio.validate_section()?;
        self.rig.validate_section()?;
        if self.audio.auto_drive.enabled {
            let configured = self.rig.power_control.protection.max_alc;
            let limit = if configured.is_finite() && configured > 0.0 && configured < 1.0 {
                configured
            } else {
                rig::DEFAULT_MAX_ALC
            };
            if self.audio.auto_drive.alc_onset >= limit {
                return Err(ConfigError::InvalidValue {
                    field: "audio.auto_drive.alc_onset".into(),
                    value: self.audio.auto_drive.alc_onset.to_string(),
                });
            }
        }
        self.ui.validate_section()?;
        self.network.validate_section()?;
        self.autonomous.validate_section()?;
        self.alerts.validate_section()?;
        self.watchlist.validate_section()?;
        self.never_call.validate_section()?;
        self.hound.validate_section()?;
        self.fox.validate_section()?;
        self.tx_placement.validate_section()?;
        self.decoder.validate_section()?;
        self.duplicate_checking.validate_section()?;
        self.database.validate_section()?;
        self.logging.validate_section()?;
        self.decode_history.validate_section()?;

        if let Some(contest) = &self.contest {
            contest.validate_section()?;
        }

        info!("Configuration validation successful");
        Ok(())
    }

    /// Merge this configuration with another, with the other taking precedence
    pub fn merge_with(&mut self, other: Config) {
        debug!("Merging configuration");

        self.station.merge_with(other.station);
        self.audio.merge_with(other.audio);
        self.rig.merge_with(other.rig);
        self.ui.merge_with(other.ui);
        self.network.merge_with(other.network);
        self.autonomous.merge_with(other.autonomous);
        self.alerts.merge_with(other.alerts);
        self.watchlist.merge_with(other.watchlist);
        self.never_call.merge_with(other.never_call);
        self.hound.merge_with(other.hound);
        self.fox.merge_with(other.fox);
        self.tx_placement.merge_with(other.tx_placement);
        self.decoder.merge_with(other.decoder);
        self.duplicate_checking.merge_with(other.duplicate_checking);
        self.database.merge_with(other.database);
        self.logging.merge_with(other.logging);
        self.decode_history.merge_with(other.decode_history);

        // [contest] replaces as a unit; an overlay without the section leaves
        // the base's contest untouched (absent ≠ disabled — the explicit
        // opt-out is `enabled = false`).
        if other.contest.is_some() {
            self.contest = other.contest;
        }

        // Update metadata
        if let Some(ref mut metadata) = self.metadata {
            metadata.last_modified = Some(UtcTimestamp::now());
            if let Some(other_metadata) = other.metadata {
                metadata.sources.extend(other_metadata.sources);
            }
        }
    }

    /// Write `contents` verbatim to `path` so a crash mid-write can never
    /// truncate the destination (PAN-305): missing parent directories are
    /// created, the text is written to a randomly-named exclusive temporary
    /// sibling in the same directory, that file is synced, and it then
    /// atomically replaces the destination via `rename`.
    ///
    /// On Unix the temporary sibling is created `0o600` (owner-only from the
    /// first byte) and the rename preserves that mode, so every file this
    /// writes is owner-only. A parent directory this method just created —
    /// or the application-owned data directory (`~/.pancetta`, or the
    /// `--data-dir` directory, PAN-376) — is forced
    /// to `0o700` (best effort); a pre-existing custom parent is left at
    /// whatever mode its owner intended. On non-Unix the per-user ACL
    /// restricts access; the write is still atomic (temp + rename).
    ///
    /// This guarantees atomicity against process interruption: a reader
    /// either sees the complete previous contents or the complete new
    /// contents, never an empty or partial file. It does NOT promise
    /// power-loss durability of the directory entry (the parent directory
    /// is not fsynced).
    pub fn write_secure_atomic(path: &std::path::Path, contents: &str) -> ConfigResult<()> {
        Self::write_secure_atomic_with_hook(path, contents, || Ok(()))
    }

    /// The shared atomic-write implementation behind
    /// [`Config::write_secure_atomic`], with a hook invoked after the
    /// temporary sibling is fully written and synced but BEFORE it replaces
    /// `path` (PAN-305). Production callers use the no-hook public method;
    /// unit tests use this seam to deterministically park a child process at
    /// the pre-replacement crash boundary or inject an I/O failure, keeping
    /// that orchestration out of the public API.
    fn write_secure_atomic_with_hook(
        path: &std::path::Path,
        contents: &str,
        before_replace: impl FnOnce() -> std::io::Result<()>,
    ) -> ConfigResult<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                // PAN-62 review round 1 (Codex P1), refined round 2 (Codex
                // P1): harden a directory WE just created, OR the default
                // application-owned `~/.pancetta` directory even if it
                // pre-existed (an older install's lax chmod, or an
                // accidental chmod, must not permanently escape hardening
                // -- the 0600 file alone doesn't protect its own directory
                // entry from another local user with write access to a
                // world-writable parent). An arbitrary CUSTOM `--config`
                // parent that already existed is left alone either way --
                // it was already set up however its owner (an operator or
                // admin, not pancetta) intended, and pancetta doesn't own it.
                let parent_existed = parent.exists();
                std::fs::create_dir_all(parent)?;
                #[cfg(unix)]
                {
                    if !parent_existed
                        || is_app_data_dir(
                            parent,
                            pancetta_core::data_dir::try_current().as_deref(),
                        )
                    {
                        use std::os::unix::fs::PermissionsExt;
                        // Best-effort. Ignore failure — the 0600 file is
                        // the real guarantee.
                        let _ = std::fs::set_permissions(
                            parent,
                            std::fs::Permissions::from_mode(0o700),
                        );
                    }
                }
            }
        }

        // PAN-62 review round 3 (Codex P1): a hand-rolled `<path>.tmp`
        // sibling is a PREDICTABLE name -- in a pre-existing group/world-
        // writable custom parent (exactly the case the block above
        // deliberately leaves writable by other users), another writer
        // could pre-create that exact name as a symlink to any file the
        // pancetta user can write, and a plain `OpenOptions::create(true)`
        // (no `O_EXCL`, no no-follow) would follow it -- writing the
        // plaintext config, credentials included, straight through the
        // symlink before the final rename ever ran. `tempfile` creates a
        // randomly-named file exclusively (`O_CREAT | O_EXCL` on Unix),
        // which can never resolve to an attacker-planted symlink at a
        // guessable name -- eliminating this attack class outright rather
        // than patching around each new angle on it.
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Owner-only from the outset so the secret is never momentarily
            // world-readable between create and chmod.
            builder.permissions(std::fs::Permissions::from_mode(0o600));
        }
        let mut tmp = builder.tempfile_in(dir)?;
        {
            use std::io::Write;
            tmp.write_all(contents.as_bytes())?;
            tmp.as_file().sync_all()?;
        }
        // PAN-305 test seam: the single point where the synced-but-not-yet-
        // replaced boundary is observable. A hook failure aborts the write
        // BEFORE the destination is touched, so the previous contents
        // survive intact.
        before_replace()?;
        // Atomic replace (same `rename` guarantee as before). On failure,
        // `PersistError` hands back the still-unpersisted `NamedTempFile`,
        // which cleans itself up on drop -- no manual `remove_file` needed.
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Save configuration to a file in TOML format.
    ///
    /// The file holds plaintext credentials (logbook passwords, the cqdx
    /// PAT), so it is written through [`Config::write_secure_atomic`]:
    /// owner-only (`0o600`) from the first byte and atomically, so the
    /// contents are never group/other-readable and a crash mid-write can
    /// never truncate the operator's config. This also closes the
    /// *silent-reversion* trap where an operator who hand-`chmod 600`'d the
    /// file lost it the next time pancetta rewrote it.
    pub fn save_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> ConfigResult<()> {
        let path = path.as_ref();
        debug!("Saving configuration to: {}", path.display());

        // Serialize to TOML
        let toml_string = toml::to_string_pretty(self)
            .map_err(|e| ConfigError::Validation(format!("Failed to serialize config: {}", e)))?;

        // Write owner-only + atomically (this file holds plaintext credentials).
        Self::write_secure_atomic(path, &toml_string)?;

        info!("Configuration saved to: {}", path.display());
        Ok(())
    }

    /// Header of [`Config::defaults_toml`]: reads correctly both as the
    /// checked-in `pancetta-config/defaults.toml` and as the output of
    /// `pancetta config --generate`.
    const DEFAULTS_TOML_HEADER: &'static str = "\
# Full pancetta configuration schema with every default value — you only need the keys you change.
# Generated from Config::default(), the runtime source of truth; any key you
# leave out of your config keeps the default shown here. Annotated key
# documentation: docs/CONFIG.md. (In the repo, pancetta-config/defaults.toml is
# generated and never read by the loader; do not edit it by hand.)
# Regenerate: PANCETTA_REGEN_DOCS=1 cargo test -p pancetta-config --test defaults_drift
";

    /// The full configuration schema with every default value, as
    /// header-annotated TOML with deterministic key order and no
    /// `[metadata]` block. This is exactly `pancetta-config/defaults.toml`
    /// (drift-tested) and what `pancetta config --generate` writes.
    pub fn defaults_toml() -> String {
        // metadata carries a fresh uuid + timestamp per construction — per-run
        // noise, not schema. Config's serde skips it when None.
        let cfg = Config {
            metadata: None,
            ..Default::default()
        };
        let table =
            Self::stable_toml_table(&cfg).expect("Config::default() must convert to a TOML table");
        let body = toml::to_string_pretty(&table)
            .expect("Config must serialize to TOML")
            .replace("[autonomous]\n", "[autonomous]\n# pounce_min_tier = \"atno\" # Optional; supersedes numeric pounce thresholds\n");
        format!("{}\n{}", Self::DEFAULTS_TOML_HEADER, body)
    }

    /// Write [`defaults_toml`](Self::defaults_toml) to `path` (`pancetta
    /// config --generate`) the way [`save_to_file`](Self::save_to_file)
    /// writes: owner-only, atomic, creating missing parent directories.
    /// Operators add credentials to this file next.
    pub fn save_defaults_toml<P: AsRef<std::path::Path>>(path: P) -> ConfigResult<()> {
        Self::write_secure_atomic(path.as_ref(), &Self::defaults_toml())
    }

    /// `config` (metadata excluded) as a `toml::Table` with deterministic
    /// key order.
    ///
    /// Routed through `toml::Value` (not `toml::to_string_pretty(&cfg)`
    /// directly): `Config::network::custom_services` is a
    /// `HashMap<String, CustomServiceConfig>` (src/network.rs); serde's std-HashMap
    /// `Serialize` impl iterates in the map's own randomized-hasher order, so
    /// serializing the struct straight to TOML text renders that one table's
    /// key order differently on every process run. `toml::map::Map` (backing
    /// `Value::Table`; this workspace does not enable the `toml` crate's
    /// `preserve_order` feature) is BTreeMap-backed, so bouncing through
    /// `Value` sorts every table's keys deterministically.
    fn stable_toml_table(config: &Config) -> ConfigResult<toml::Table> {
        let mut config = config.clone();
        config.metadata = None;
        match toml::Value::try_from(&config) {
            Ok(toml::Value::Table(t)) => Ok(t),
            Ok(_) => Err(ConfigError::Validation(
                "Config did not serialize to a TOML table".to_string(),
            )),
            Err(e) => Err(ConfigError::Validation(format!(
                "Failed to serialize config: {}",
                e
            ))),
        }
    }

    /// Persist this configuration into `path` WITHOUT rewriting the whole
    /// file (PAN-90): only keys whose value differs from what the file
    /// already says are touched, a key the file does not set is added only
    /// when it differs from the default, and nothing is ever removed. The
    /// operator's comments, key order and unknown keys survive (edited via
    /// `toml_edit`), and defaults are not pinned into the file, so later
    /// default changes still reach the operator. A missing file starts from
    /// an empty document. An existing file that is not valid TOML is an
    /// error and is left untouched (the caller decides whether to back it
    /// up and start fresh).
    pub fn save_changes_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> ConfigResult<()> {
        let path = path.as_ref();
        debug!("Saving configuration changes to: {}", path.display());
        let not_toml = |e: &dyn std::fmt::Display| {
            ConfigError::Validation(format!(
                "existing config at {} is not valid TOML: {}",
                path.display(),
                e
            ))
        };
        let (mut doc, current) = match std::fs::read_to_string(path) {
            Ok(contents) => {
                let doc = contents
                    .parse::<toml_edit::DocumentMut>()
                    .map_err(|e| not_toml(&e))?;
                let current = contents.parse::<toml::Table>().map_err(|e| not_toml(&e))?;
                (doc, current)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (toml_edit::DocumentMut::new(), toml::Table::new())
            }
            Err(e) => return Err(e.into()),
        };
        let desired = Self::stable_toml_table(self)?;
        let defaults = Self::stable_toml_table(&Config::default())?;
        Self::merge_changes(
            doc.as_item_mut(),
            &desired,
            Some(&current),
            Some(&defaults),
            "",
        )?;
        // Owner-only + atomic (this file holds plaintext credentials).
        Self::write_secure_atomic(path, &doc.to_string())?;
        info!("Configuration changes saved to: {}", path.display());
        Ok(())
    }

    /// Recursive half of [`Config::save_changes_to_file`]. `doc` is the
    /// editable table at `table_path`; `current` / `defaults` are what the
    /// file currently says and the default at the same path. Tables recurse;
    /// scalars and arrays (including arrays of tables) are leaves.
    fn merge_changes(
        doc: &mut toml_edit::Item,
        desired: &toml::Table,
        current: Option<&toml::Table>,
        defaults: Option<&toml::Table>,
        table_path: &str,
    ) -> ConfigResult<()> {
        for (key, want) in desired {
            let have = current.and_then(|c| c.get(key));
            let default = defaults.and_then(|d| d.get(key));
            let path = if table_path.is_empty() {
                key.clone()
            } else {
                format!("{table_path}.{key}")
            };
            if let toml::Value::Table(want_table) = want {
                // Nothing to write below a table the file doesn't have and
                // whose content is all-default.
                if have.is_none() && default == Some(want) {
                    continue;
                }
                let child = Self::edit_table_at(doc, &[key.as_str()], table_path)?;
                Self::merge_changes(
                    child,
                    want_table,
                    have.and_then(|v| v.as_table()),
                    default.and_then(|v| v.as_table()),
                    &path,
                )?;
                continue;
            }
            let write = match have {
                Some(h) => h != want,
                None => default != Some(want),
            };
            if write {
                let table = doc.as_table_like_mut().ok_or_else(|| {
                    ConfigError::Validation(format!("[{table_path}] in config is not a table"))
                })?;
                Self::set_edit_leaf(table, key, want)?;
            }
        }
        Ok(())
    }

    /// The editable table at `path` below `item`, creating missing tables
    /// (implicit standard tables, or inline tables inside an inline table).
    /// `base` names `item` in error messages.
    fn edit_table_at<'a>(
        mut item: &'a mut toml_edit::Item,
        path: &[&str],
        base: &str,
    ) -> ConfigResult<&'a mut toml_edit::Item> {
        let mut name = base.to_string();
        for key in path {
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(key);
            let inline = item.is_inline_table();
            let table = item.as_table_like_mut().ok_or_else(|| {
                ConfigError::Validation(format!(
                    "[{}] in config is not a table",
                    name.rsplit_once('.').map_or("", |(p, _)| p)
                ))
            })?;
            if !table.contains_key(key) {
                let new = if inline {
                    toml_edit::Item::Value(toml_edit::Value::InlineTable(Default::default()))
                } else {
                    let mut t = toml_edit::Table::new();
                    t.set_implicit(true);
                    toml_edit::Item::Table(t)
                };
                table.insert(key, new);
            }
            item = table.get_mut(key).expect("just inserted");
            if !item.is_table_like() {
                return Err(ConfigError::Validation(format!(
                    "[{name}] in config is not a table"
                )));
            }
        }
        Ok(item)
    }

    /// Set `key = value` in `table`, keeping an existing value's comments
    /// (its decor) and the key's position.
    fn set_edit_leaf(
        table: &mut dyn toml_edit::TableLike,
        key: &str,
        value: &toml::Value,
    ) -> ConfigResult<()> {
        let mut wrapper = toml::Table::new();
        wrapper.insert("v".to_string(), value.clone());
        let text = toml::to_string(&wrapper)
            .map_err(|e| ConfigError::Validation(format!("Failed to serialize config: {}", e)))?;
        let new = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| ConfigError::Validation(format!("Failed to serialize config: {}", e)))?
            .remove("v")
            .ok_or_else(|| ConfigError::Validation("Failed to serialize config".to_string()))?;
        let mut new = new;
        // Tables parsed from the scratch document carry ITS positions; clear
        // them so they render after their parent in the operator's file.
        Self::clear_table_positions(&mut new);
        match table.get_mut(key) {
            Some(existing) => {
                if let Some(old) = existing.as_value() {
                    // Replacing a value (possibly inside an inline table):
                    // keep it a value (an array of tables becomes an array
                    // of inline tables) and keep its comments.
                    let mut new_value = new.into_value().map_err(|_| {
                        ConfigError::Validation("Failed to serialize config".to_string())
                    })?;
                    *new_value.decor_mut() = old.decor().clone();
                    *existing = toml_edit::Item::Value(new_value);
                } else {
                    *existing = new;
                }
            }
            None => {
                // An inline table's `insert` converts to a value itself.
                table.insert(key, new);
            }
        }
        Ok(())
    }

    /// Reset the document position of every standard table in `item`.
    fn clear_table_positions(item: &mut toml_edit::Item) {
        match item {
            toml_edit::Item::Table(table) => {
                table.set_position(None);
                for (_, child) in table.iter_mut() {
                    Self::clear_table_positions(child);
                }
            }
            toml_edit::Item::ArrayOfTables(array) => {
                for table in array.iter_mut() {
                    table.set_position(None);
                    for (_, child) in table.iter_mut() {
                        Self::clear_table_positions(child);
                    }
                }
            }
            _ => {}
        }
    }

    /// Read `path` as an editable TOML document (comments and key order
    /// kept), or an empty document when the file does not exist yet.
    fn read_edit_doc(path: &std::path::Path) -> ConfigResult<toml_edit::DocumentMut> {
        match std::fs::read_to_string(path) {
            Ok(contents) => contents
                .parse::<toml_edit::DocumentMut>()
                .map_err(|e| ConfigError::Validation(format!("Failed to parse config: {}", e))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(toml_edit::DocumentMut::new()),
            Err(e) => Err(e.into()),
        }
    }

    /// Save only the selected TX audio drive. The caller serializes this with
    /// other config writes and resolves any symlink before entering here.
    pub fn save_output_gain_db(path: &std::path::Path, is_toml: bool, db: f32) -> ConfigResult<()> {
        if !db.is_finite() || !(-20.0..=5.0).contains(&db) {
            return Err(ConfigError::InvalidValue {
                field: "audio.levels.output_gain_db".into(),
                value: db.to_string(),
            });
        }
        if is_toml {
            let mut doc = Self::read_edit_doc(path)?;
            let levels = Self::edit_table_at(doc.as_item_mut(), &["audio", "levels"], "")?
                .as_table_like_mut()
                .expect("edit_table_at returns a table");
            Self::set_edit_leaf(levels, "output_gain_db", &toml::Value::Float(db as f64))?;
            Self::write_secure_atomic(path, &doc.to_string())
        } else {
            let mut doc: serde_json::Value = match std::fs::read_to_string(path) {
                Ok(contents) => serde_json::from_str(&contents)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
                Err(e) => return Err(e.into()),
            };
            let mut parent = &mut doc;
            for key in ["audio", "levels"] {
                let map = parent.as_object_mut().ok_or_else(|| {
                    ConfigError::Validation(format!("[{key}] parent in config is not an object"))
                })?;
                parent = map.entry(key).or_insert_with(|| serde_json::json!({}));
            }
            let map = parent.as_object_mut().ok_or_else(|| {
                ConfigError::Validation("[audio.levels] in config is not an object".into())
            })?;
            map.insert("output_gain_db".into(), serde_json::json!(db));
            Self::write_secure_atomic(path, &serde_json::to_string_pretty(&doc)?)
        }
    }

    /// Targeted persist of the audio input/output device names into an
    /// existing config TOML, without clobbering unrelated keys.
    ///
    /// Used by the TUI device picker: the operator chooses an output (and
    /// optionally input) device and we write just `[audio] output_device`
    /// / `input_device` back to `~/.pancetta/pancetta.toml`. The file is
    /// edited as a `toml_edit` document, so every other section, value,
    /// comment and the key order the operator has are preserved verbatim
    /// (PAN-90). `None` arguments are left untouched. If the file does not
    /// yet exist, a minimal one is created containing only the `[audio]`
    /// section (the loader fills the rest from defaults).
    pub fn set_audio_devices_in_file<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        input_device: Option<&str>,
        output_device: Option<&str>,
    ) -> ConfigResult<()> {
        let path = path.as_ref();
        let mut doc = Self::read_edit_doc(path)?;
        let audio = Self::edit_table_at(doc.as_item_mut(), &["audio"], "")?
            .as_table_like_mut()
            .expect("edit_table_at returns a table");
        if let Some(out) = output_device {
            Self::set_edit_leaf(audio, "output_device", &toml::Value::String(out.into()))?;
        }
        if let Some(inp) = input_device {
            Self::set_edit_leaf(audio, "input_device", &toml::Value::String(inp.into()))?;
        }

        // Owner-only + atomic — same guarantee as save_to_file, and critically
        // this path (the TUI device picker) previously re-wrote the file at
        // umask default, silently undoing any `chmod 600` the operator applied.
        Self::write_secure_atomic(path, &doc.to_string())?;
        info!("Audio device selection persisted to: {}", path.display());
        Ok(())
    }

    /// Persist a live rig-config switch (model / serial port / baud rate /
    /// PTT method) into the config file at `path`, preserving every other
    /// key and comment. Mirrors [`Config::set_audio_devices_in_file`]'s
    /// targeted-write pattern (PAN-59: the operator picks a new rig from the
    /// running TUI the same way they already pick a new audio device).
    pub fn set_rig_in_file<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        model: &str,
        port: &str,
        baud_rate: u32,
        ptt_method: crate::rig::PttMethod,
    ) -> ConfigResult<()> {
        let path = path.as_ref();
        let mut doc = Self::read_edit_doc(path)?;
        let ptt_value = toml::Value::try_from(&ptt_method).map_err(|e| {
            ConfigError::Validation(format!("Failed to serialize PTT method: {}", e))
        })?;

        let rig = Self::edit_table_at(doc.as_item_mut(), &["rig"], "")?;
        Self::set_edit_leaf(
            rig.as_table_like_mut().expect("table"),
            "model",
            &toml::Value::String(model.into()),
        )?;
        let interface = Self::edit_table_at(rig, &["interface"], "rig")?
            .as_table_like_mut()
            .expect("table");
        Self::set_edit_leaf(interface, "port", &toml::Value::String(port.into()))?;
        Self::set_edit_leaf(
            interface,
            "baud_rate",
            &toml::Value::Integer(baud_rate as i64),
        )?;
        let rig = Self::edit_table_at(doc.as_item_mut(), &["rig"], "")?;
        let ptt = Self::edit_table_at(rig, &["ptt"], "rig")?
            .as_table_like_mut()
            .expect("table");
        Self::set_edit_leaf(ptt, "method", &ptt_value)?;

        Self::write_secure_atomic(path, &doc.to_string())?;
        info!("Rig configuration persisted to: {}", path.display());
        Ok(())
    }

    /// Persist the operator's saved rig-config bookmarks (PAN-61) into the
    /// config file at `path`, preserving every other key and comment. Writes
    /// the WHOLE given list every call (replace, not append/diff) — callers
    /// always pass the full post-mutation list. Mirrors
    /// [`Config::set_rig_in_file`]'s targeted-write pattern.
    pub fn set_rig_bookmarks_in_file<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        bookmarks: &[crate::rig::RigBookmark],
    ) -> ConfigResult<()> {
        let path = path.as_ref();
        let mut doc = Self::read_edit_doc(path)?;
        let bookmarks_value = toml::Value::try_from(bookmarks).map_err(|e| {
            ConfigError::Validation(format!("Failed to serialize rig bookmarks: {}", e))
        })?;
        let rig = Self::edit_table_at(doc.as_item_mut(), &["rig"], "")?
            .as_table_like_mut()
            .expect("table");
        Self::set_edit_leaf(rig, "bookmarks", &bookmarks_value)?;

        Self::write_secure_atomic(path, &doc.to_string())?;
        info!("Rig bookmarks persisted to: {}", path.display());
        Ok(())
    }

    /// Replace operator pins while preserving other config keys and comments.
    pub fn set_watchlist_pinned_in_file<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        pinned: &[String],
    ) -> ConfigResult<()> {
        let path = path.as_ref();
        let mut doc = Self::read_edit_doc(path)?;
        let table = Self::edit_table_at(doc.as_item_mut(), &["watchlist"], "")?
            .as_table_like_mut()
            .expect("table");
        let value = toml::Value::Array(pinned.iter().cloned().map(toml::Value::String).collect());
        Self::set_edit_leaf(table, "pinned", &value)?;
        Self::write_secure_atomic(path, &doc.to_string())?;
        Ok(())
    }

    /// PAN-589: append one never-call entry to the file's own
    /// `[never_call] calls` array, keeping every entry already there, the
    /// file's comments and its other keys. Creates the section, and the
    /// file, when absent.
    ///
    /// It never writes the running list back: the running list can hold
    /// entries the file removed (a reload unions them), so only the new
    /// entry is pushed. Returns `Ok(false)`, writing nothing, when an entry
    /// equal after normalization is already in the file. A malformed entry,
    /// or a `calls` value that is not an array of strings, is an error and
    /// writes nothing. The caller serializes this with other config writes
    /// and resolves any symlink before entering here.
    pub fn add_never_call_in_file<P: AsRef<std::path::Path>>(
        path: P,
        entry: &str,
    ) -> ConfigResult<bool> {
        let path = path.as_ref();
        let entry = pancetta_core::never_call::normalize_entry(entry).map_err(|e| {
            ConfigError::InvalidValue {
                field: "never_call.calls".into(),
                value: e.entry,
            }
        })?;
        let mut doc = Self::read_edit_doc(path)?;
        let table = Self::edit_table_at(doc.as_item_mut(), &["never_call"], "")?
            .as_table_like_mut()
            .expect("table");
        let not_string_array = || {
            ConfigError::Validation("never_call.calls in config is not an array of strings".into())
        };
        match table.get_mut("calls") {
            None => {
                let value = toml::Value::Array(vec![toml::Value::String(entry.clone())]);
                Self::set_edit_leaf(table, "calls", &value)?;
            }
            Some(item) => {
                let array = item.as_array_mut().ok_or_else(not_string_array)?;
                let mut present = false;
                for element in array.iter() {
                    let text = element.as_str().ok_or_else(not_string_array)?;
                    if pancetta_core::never_call::normalize_entry(text).is_ok_and(|e| e == entry) {
                        present = true;
                    }
                }
                if present {
                    return Ok(false);
                }
                array.push(entry.as_str());
            }
        }
        Self::write_secure_atomic(path, &doc.to_string())?;
        info!(
            "Never-call entry {} persisted to: {}",
            entry,
            path.display()
        );
        Ok(true)
    }

    /// Replace the full per-band receive-gain map, preserving unrelated
    /// configuration and comments through the secure atomic writer.
    pub fn set_rig_receive_gain_presets_in_file<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        presets: &std::collections::HashMap<String, crate::rig::ReceiveGainPreset>,
    ) -> ConfigResult<()> {
        let path = path.as_ref();
        let mut doc = Self::read_edit_doc(path)?;
        let value = toml::Value::try_from(presets).map_err(|e| {
            ConfigError::Validation(format!("Failed to serialize receive-gain presets: {}", e))
        })?;
        let rig = Self::edit_table_at(doc.as_item_mut(), &["rig"], "")?
            .as_table_like_mut()
            .expect("table");
        Self::set_edit_leaf(rig, "receive_gain_presets", &value)?;
        Self::write_secure_atomic(path, &doc.to_string())?;
        Ok(())
    }

    /// Get a summary of the current configuration
    pub fn summary(&self) -> String {
        format!(
            "Pancetta Configuration Summary:\n\
             - Station: {} ({})\n\
             - Audio: {} → {}\n\
             - Rig: {} @ {}\n\
             - UI: {} theme, {} layout\n\
             - Network: PSKReporter={}, cqdx.io={}",
            self.station.callsign,
            self.station.grid_square,
            self.audio.input_device,
            self.audio.output_device,
            self.rig.model,
            self.rig.interface.port,
            self.ui.theme,
            self.ui.layout,
            if self.network.psk_reporter.enabled {
                "enabled"
            } else {
                "disabled"
            },
            if self.network.cqdx.enabled {
                "enabled"
            } else {
                "disabled"
            }
        )
    }
}

/// Trait for configuration sections that can be merged and validated
pub trait ConfigSection: Default + Clone {
    /// Validate this configuration section
    fn validate_section(&self) -> ConfigResult<()> {
        Ok(())
    }

    /// Merge this section with another, with the other taking precedence
    fn merge_with(&mut self, other: Self);
}

#[cfg(test)]
mod pan387_theme_warning_tests {
    use super::*;

    #[test]
    fn append_theme_warning_adds_one_warning_for_an_unknown_theme() {
        let mut config = Config::default();
        config.ui.theme = "solarized".to_string();
        let mut warnings = vec!["existing".to_string()];
        append_theme_warning(&config, &mut warnings);
        assert_eq!(
            warnings,
            vec![
                "existing".to_string(),
                "Unknown ui.theme \"solarized\"; using the dark theme. Valid values: dark, light, high-contrast."
                    .to_string()
            ]
        );

        for label in ["light", "default"] {
            let mut config = Config::default();
            config.ui.theme = label.to_string();
            let mut warnings = Vec::new();
            append_theme_warning(&config, &mut warnings);
            assert!(warnings.is_empty(), "{label}");
        }
        let mut warnings = Vec::new();
        append_theme_warning(&Config::default(), &mut warnings);
        assert!(warnings.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    /// PAN-90: the TUI rig picker writes only `[rig.interface] port/baud_rate`
    /// and `[rig.ptt] method`. Before partial tables parsed, the next load
    /// failed with `missing field 'data_bits'` (silently replaced by defaults
    /// at startup); with file-load errors now fatal it would brick startup.
    #[test]
    fn set_rig_in_file_on_a_minimal_config_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[station]\ncallsign = \"K1ABC\"\n").unwrap();
        Config::default()
            .set_rig_in_file(
                &path,
                "FTdx10",
                "/dev/ttyUSB0",
                38400,
                crate::rig::PttMethod::Cat,
            )
            .unwrap();
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.rig.interface.port, "/dev/ttyUSB0");
        assert_eq!(reloaded.station.callsign, "K1ABC");
    }

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.station.callsign, "N0CALL");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_config_serialization() {
        let config = Config::default();
        let toml_str = toml::to_string(&config).unwrap();
        let deserialized: Config = toml::from_str(&toml_str).unwrap();

        assert_eq!(config.station.callsign, deserialized.station.callsign);
    }

    /// The config file holds plaintext credentials, so save_to_file must write
    /// it owner-only (0600) and atomically, and must re-establish 0600 on a
    /// rewrite (the silent-reversion fix).
    #[cfg(unix)]
    #[test]
    fn save_to_file_is_owner_only_and_atomic() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("pancetta.toml");

        let config = Config::default();
        config.save_to_file(&path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "config file must be owner-only, got {mode:o}");
        // Parent dir locked to the owner.
        let dmode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dmode, 0o700, "config dir must be 0700, got {dmode:o}");
        // No leftover temp sibling.
        assert!(!path.with_file_name("pancetta.toml.tmp").exists());

        // Operator hardens further, then a rewrite must NOT loosen it back.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        config
            .set_audio_devices_in_file(&path, None, Some("Rig CODEC"))
            .unwrap();
        let mode2 = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode2, 0o600, "rewrite must restore 0600, got {mode2:o}");
        // Round-trips and preserved the device write.
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.audio.output_device, "Rig CODEC");
    }

    /// PAN-62 review round 1 (Codex P1): a custom `--config` path's parent
    /// directory may be a shared location (`/srv/shared`, a dotfiles repo
    /// checkout) the operator deliberately left at some non-0700 mode.
    /// `write_secure_atomic` must only force 0700 on a directory IT just
    /// created, never on one that already existed -- otherwise the first
    /// picker/bookmark save silently locks other users/services out of a
    /// directory pancetta doesn't own.
    #[cfg(unix)]
    #[test]
    fn save_to_file_preserves_permissions_of_a_preexisting_parent_dir() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // Parent already exists (unlike `save_to_file_is_owner_only_and_atomic`'s
        // freshly-created "nested" dir) with an explicit, non-0700 mode --
        // simulating a shared directory pancetta does not own.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("pancetta.toml");

        Config::default().save_to_file(&path).unwrap();

        let dmode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            dmode, 0o755,
            "a pre-existing parent dir's permissions must be left alone, got {dmode:o}"
        );
        // The file itself is still owner-only regardless.
        let fmode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            fmode, 0o600,
            "config file must still be owner-only, got {fmode:o}"
        );
    }

    /// PAN-62 review round 3 (Codex P1): the old hand-rolled `<path>.tmp`
    /// temp sibling was a PREDICTABLE name -- in a pre-existing
    /// group/world-writable custom parent (exactly the case the round-1/
    /// round-2 permission fixes deliberately leave writable by other
    /// users), another directory writer could pre-place that exact name
    /// as a symlink to any file the pancetta user can write. The old
    /// `OpenOptions::create(true)` (no `O_EXCL`/no-follow) would follow
    /// it, overwriting the symlink's target -- credentials and all --
    /// before the final rename replaced the symlink itself. Plant that
    /// exact attack and confirm the "victim" file is never touched.
    #[cfg(unix)]
    #[test]
    fn save_to_file_never_follows_a_symlink_planted_at_the_old_predictable_temp_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "do not touch").unwrap();
        let predictable_tmp = dir.path().join("pancetta.toml.tmp");
        std::os::unix::fs::symlink(&victim, &predictable_tmp).unwrap();

        Config::default().save_to_file(&path).unwrap();

        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "do not touch",
            "a symlink planted at the old predictable temp name must never be \
             followed/overwritten"
        );
        assert!(
            path.exists(),
            "the actual config file must still be written"
        );
        assert!(
            std::fs::symlink_metadata(&predictable_tmp)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the planted symlink itself must be left exactly as it was"
        );
    }

    /// PAN-305 AC1: a writer killed after the temporary sibling is synced
    /// but before the atomic replacement must leave the destination exactly
    /// as it was — `042`, which loads as 42 — never an empty or partial
    /// file. A write that completes the replacement contains `43`.
    ///
    /// The vulnerable interval is entered deterministically: this test
    /// re-executes its own binary as a child that runs the SHARED atomic
    /// write implementation with a hook parking it right after `sync_all`.
    /// The child announces the pre-replacement boundary through a marker
    /// file and blocks; the parent waits for that explicit signal (bounded),
    /// then kills and reaps the child. No timed sleep guesses at the
    /// interval. A killed child may leave its temporary sibling behind; that
    /// cleanup is not part of the serial guarantee.
    #[test]
    fn serial_atomic_write_survives_interrupted_replace() {
        use std::time::{Duration, Instant};

        // Child role: re-executed test binary parks at the crash boundary.
        if let (Ok(target), Ok(marker)) = (
            std::env::var("PAN305_CHILD_INTERRUPT_TARGET"),
            std::env::var("PAN305_CHILD_INTERRUPT_MARKER"),
        ) {
            let _ =
                Config::write_secure_atomic_with_hook(std::path::Path::new(&target), "43", || {
                    std::fs::write(&marker, b"pre-replacement boundary reached").ok();
                    // Block until the parent kills us: the sibling is synced
                    // but the rename has NOT happened.
                    loop {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
            // Unreachable while parked; a clean exit keeps a broken harness
            // from hanging instead of failing.
            std::process::exit(0);
        }

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("contest_serial.txt");
        std::fs::write(&target, "042").unwrap();
        let marker = dir.path().join("boundary.marker");

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("tests::serial_atomic_write_survives_interrupted_replace")
            .env("PAN305_CHILD_INTERRUPT_TARGET", &target)
            .env("PAN305_CHILD_INTERRUPT_MARKER", &marker)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("child writer must spawn");

        // Bounded wait for the explicit boundary announcement.
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut early_exit: Option<std::process::ExitStatus> = None;
        let announced = loop {
            if marker.exists() {
                break true;
            }
            if let Ok(Some(status)) = child.try_wait() {
                early_exit = Some(status);
                break false;
            }
            if Instant::now() > deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // Always clean up the child: killed while parked, reaped either way.
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            announced,
            "child writer never announced the pre-replacement boundary \
             (early exit: {early_exit:?})"
        );

        let after = std::fs::read_to_string(&target).unwrap();
        assert_eq!(
            after.trim(),
            "042",
            "an interrupted replace must leave exactly the previous serial, got {after:?}"
        );
        assert_eq!(
            after.trim().parse::<u32>().unwrap(),
            42,
            "the preserved bytes must load as 42"
        );

        // A completed replacement contains the next serial, which loads as 43.
        Config::write_secure_atomic(&target, "43").unwrap();
        let done = std::fs::read_to_string(&target).unwrap();
        assert_eq!(
            done.trim().parse::<u32>().unwrap(),
            43,
            "a completed replacement must contain the next serial, got {done:?}"
        );
    }

    /// PAN-305 AC2: a write that fails before the replacement must surface
    /// the failure and leave the previous value's bytes unchanged. The hook
    /// injects an I/O error at the synced-but-not-replaced boundary; the
    /// production hook (a no-op) can never fail there.
    #[test]
    fn serial_atomic_write_failure_preserves_previous_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("contest_serial.txt");
        std::fs::write(&path, "042").unwrap();

        let err = Config::write_secure_atomic_with_hook(&path, "43", || {
            Err(std::io::Error::other("injected pre-replacement failure"))
        })
        .unwrap_err();

        assert!(
            matches!(err, ConfigError::Io(_)),
            "the injected hook failure must surface as the write's error, got {err:?}"
        );
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            after, "042",
            "a failure before replacement must preserve the previous bytes, got {after:?}"
        );
        assert_eq!(
            after.trim().parse::<u32>().unwrap(),
            42,
            "the preserved bytes must load as 42"
        );
    }

    /// PAN-62 review round 2 (Codex P1): the round-1 "only harden a
    /// freshly-created parent" fix also suppressed re-hardening of a
    /// PRE-EXISTING default `~/.pancetta` directory left lax by an older
    /// install or an accidental `chmod` -- that directory is
    /// application-owned and must always be forced back to 0700,
    /// regardless of whether this call created it. Only an arbitrary
    /// CUSTOM `--config` parent (one pancetta doesn't own) should be left
    /// alone when it already existed. `home_dir` is passed explicitly
    /// since `dirs::home_dir()` can't be faked in a test process.
    #[test]
    fn is_app_data_dir_matches_only_the_app_data_dir() {
        let home = std::path::Path::new("/home/operator");
        let app_dir = home.join(".pancetta");
        assert!(
            is_app_data_dir(&home.join(".pancetta"), Some(&app_dir)),
            "the default app-owned directory must be recognized"
        );
        assert!(
            !is_app_data_dir(&home.join("shared-configs"), Some(&app_dir)),
            "a different directory under home must NOT be treated as app-owned"
        );
        assert!(
            !is_app_data_dir(std::path::Path::new("/srv/shared"), Some(&app_dir)),
            "an unrelated custom directory must NOT be treated as app-owned"
        );
        assert!(
            !is_app_data_dir(&home.join(".pancetta"), None),
            "with no resolvable data dir, nothing can be recognized as app-owned"
        );
    }

    #[test]
    fn test_config_save_load() {
        let config = Config::default();
        let temp_file = NamedTempFile::new().unwrap();

        // Save configuration
        config.save_to_file(temp_file.path()).unwrap();

        // Load configuration
        let loaded_config = Config::load_from_file(temp_file.path()).unwrap();
        assert_eq!(config.station.callsign, loaded_config.station.callsign);
    }

    #[test]
    fn test_config_merge() {
        let mut config1 = Config::default();
        let mut config2 = Config::default();

        config2.station.callsign = "K1ABC".to_string();
        config2.station.power_watts = 50;

        config1.merge_with(config2);

        assert_eq!(config1.station.callsign, "K1ABC");
        assert_eq!(config1.station.power_watts, 50);
    }

    #[test]
    fn test_config_summary() {
        let config = Config::default();
        let summary = config.summary();
        assert!(summary.contains("N0CALL"));
        assert!(summary.contains("Pancetta Configuration Summary"));
    }

    /// Targeted device persist writes output_device under [audio] and does
    /// not clobber unrelated keys the operator already set.
    #[test]
    fn set_audio_devices_in_file_writes_output_and_preserves_other_keys() {
        let temp = NamedTempFile::new().unwrap();
        // Pre-existing config with a custom station callsign + a custom
        // audio sample_rate that must survive the targeted write.
        std::fs::write(
            temp.path(),
            "[station]\ncallsign = \"K5ARH\"\n\n[audio]\nsample_rate = 48000\ninput_device = \"OldMic\"\n",
        )
        .unwrap();

        let config = Config::default();
        config
            .set_audio_devices_in_file(temp.path(), None, Some("USB Codec"))
            .unwrap();

        let written = std::fs::read_to_string(temp.path()).unwrap();
        let parsed: toml::Table = written.parse().unwrap();
        let audio = parsed["audio"].as_table().unwrap();
        assert_eq!(
            audio["output_device"].as_str(),
            Some("USB Codec"),
            "output_device must be written"
        );
        // Unrelated keys preserved.
        assert_eq!(audio["sample_rate"].as_integer(), Some(48000));
        assert_eq!(audio["input_device"].as_str(), Some("OldMic"));
        assert_eq!(
            parsed["station"].as_table().unwrap()["callsign"].as_str(),
            Some("K5ARH")
        );
    }

    /// A partial config (only [station]) must merge OVER defaults rather than
    /// failing to deserialize and silently reverting EVERYTHING to defaults.
    /// This is the serde(default) fix: the missing sections fill from defaults
    /// while the present one keeps its values.
    #[test]
    fn partial_config_only_station_keeps_callsign_and_defaults_elsewhere() {
        let toml = "[station]\ncallsign = \"K5ARH\"\ngrid_square = \"EM00\"\n";
        let parsed: Config = toml::from_str(toml).expect("partial config must deserialize");
        // The present section is honored.
        assert_eq!(parsed.station.callsign, "K5ARH");
        assert_eq!(parsed.station.grid_square, "EM00");
        // Missing sections fall back to defaults (NOT a deserialize failure).
        let defaults = Config::default();
        assert_eq!(parsed.audio.sample_rate, defaults.audio.sample_rate);
        assert_eq!(parsed.rig.model, defaults.rig.model);
        assert_eq!(parsed.ui.theme, defaults.ui.theme);
    }

    /// An [audio]-only file (the device-picker persistence shape) must load —
    /// previously it failed because the other four sections were required,
    /// which broke launch after the picker wrote it.
    #[test]
    fn audio_only_config_loads_with_defaults_elsewhere() {
        let toml = "[audio]\noutput_device = \"USB Codec\"\ninput_device = \"USB Codec\"\n";
        let parsed: Config = toml::from_str(toml).expect("[audio]-only config must deserialize");
        assert_eq!(parsed.audio.output_device, "USB Codec");
        assert_eq!(parsed.audio.input_device, "USB Codec");
        // Default callsign etc. fill in — no panic, no required-field error.
        assert_eq!(parsed.station.callsign, Config::default().station.callsign);
    }

    /// Round-trip an [audio]-only file through the device-picker persist helper,
    /// then load it back as a full Config (relies on the serde-default fix).
    #[test]
    fn audio_only_file_roundtrips_through_loader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        // Persist an [audio]-only file (no pre-existing file).
        Config::default()
            .set_audio_devices_in_file(&path, Some("Mic Z"), Some("Spk Z"))
            .unwrap();
        // The written file is [audio]-only...
        let raw = std::fs::read_to_string(&path).unwrap();
        let table: toml::Table = raw.parse().unwrap();
        assert!(table.contains_key("audio"));
        assert!(!table.contains_key("station"));
        // ...and it still loads into a full Config thanks to serde(default).
        let loaded = Config::load_from_file(&path).unwrap();
        assert_eq!(loaded.audio.output_device, "Spk Z");
        assert_eq!(loaded.audio.input_device, "Mic Z");
        assert_eq!(loaded.station.callsign, Config::default().station.callsign);
    }

    /// Writing into a non-existent file creates a minimal [audio] section.
    #[test]
    fn set_audio_devices_in_file_creates_minimal_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("pancetta.toml");
        let config = Config::default();
        config
            .set_audio_devices_in_file(&path, Some("Mic X"), Some("Spk Y"))
            .unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Table = written.parse().unwrap();
        let audio = parsed["audio"].as_table().unwrap();
        assert_eq!(audio["output_device"].as_str(), Some("Spk Y"));
        assert_eq!(audio["input_device"].as_str(), Some("Mic X"));
    }

    #[test]
    fn set_rig_in_file_writes_all_four_fields_and_preserves_other_keys() {
        let temp = NamedTempFile::new().unwrap();
        std::fs::write(
            temp.path(),
            "[station]\ncallsign = \"K5ARH\"\n\n[rig]\nmodel = \"OldRig\"\n\n[rig.interface]\nport = \"/dev/ttyUSB0\"\nbaud_rate = 9600\nenabled = true\n\n[rig.ptt]\nmethod = \"none\"\n",
        )
        .unwrap();

        let config = Config::default();
        config
            .set_rig_in_file(
                temp.path(),
                "IC-7300",
                "/dev/ttyUSB1",
                38400,
                crate::rig::PttMethod::Cat,
            )
            .unwrap();

        let written = std::fs::read_to_string(temp.path()).unwrap();
        let parsed: toml::Table = written.parse().unwrap();

        let rig = parsed["rig"].as_table().unwrap();
        assert_eq!(rig["model"].as_str(), Some("IC-7300"));

        let interface = rig["interface"].as_table().unwrap();
        assert_eq!(interface["port"].as_str(), Some("/dev/ttyUSB1"));
        assert_eq!(interface["baud_rate"].as_integer(), Some(38400));

        let ptt = rig["ptt"].as_table().unwrap();
        assert_eq!(ptt["method"].as_str(), Some("cat"));

        // Unrelated keys preserved.
        assert_eq!(
            parsed["station"].as_table().unwrap()["callsign"].as_str(),
            Some("K5ARH")
        );
    }

    #[test]
    fn set_rig_in_file_creates_minimal_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("pancetta.toml");
        let config = Config::default();
        config
            .set_rig_in_file(
                &path,
                "FTdx10",
                "/dev/cu.usbserial-01A6218A1",
                38400,
                crate::rig::PttMethod::Serial,
            )
            .unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Table = written.parse().unwrap();
        let rig = parsed["rig"].as_table().unwrap();
        assert_eq!(rig["model"].as_str(), Some("FTdx10"));
        assert_eq!(
            rig["interface"].as_table().unwrap()["port"].as_str(),
            Some("/dev/cu.usbserial-01A6218A1")
        );
        assert_eq!(
            rig["ptt"].as_table().unwrap()["method"].as_str(),
            Some("serial")
        );
    }

    #[test]
    fn set_rig_bookmarks_in_file_writes_array_and_preserves_other_keys() {
        let temp = NamedTempFile::new().unwrap();
        std::fs::write(
            temp.path(),
            "[station]\ncallsign = \"K5ARH\"\n\n[rig]\nmodel = \"FTdx10\"\n",
        )
        .unwrap();

        let config = Config::default();
        let bookmarks = vec![
            crate::rig::RigBookmark {
                name: "Shack".to_string(),
                model: "FTdx10".to_string(),
                port: "/dev/ttyUSB0".to_string(),
                baud_rate: 38400,
                ptt_method: crate::rig::PttMethod::Cat,
            },
            crate::rig::RigBookmark {
                name: "Portable".to_string(),
                model: "IC-7300".to_string(),
                port: "/dev/ttyUSB1".to_string(),
                baud_rate: 19200,
                ptt_method: crate::rig::PttMethod::Vox,
            },
        ];
        config
            .set_rig_bookmarks_in_file(temp.path(), &bookmarks)
            .unwrap();

        let written = std::fs::read_to_string(temp.path()).unwrap();
        let parsed: toml::Table = written.parse().unwrap();
        let rig = parsed["rig"].as_table().unwrap();
        // Unrelated rig key preserved.
        assert_eq!(rig["model"].as_str(), Some("FTdx10"));

        let bookmarks_array = rig["bookmarks"].as_array().unwrap();
        assert_eq!(bookmarks_array.len(), 2);
        let shack = bookmarks_array[0].as_table().unwrap();
        assert_eq!(shack["name"].as_str(), Some("Shack"));
        assert_eq!(shack["port"].as_str(), Some("/dev/ttyUSB0"));
        assert_eq!(shack["baud_rate"].as_integer(), Some(38400));
        assert_eq!(shack["ptt_method"].as_str(), Some("cat"));

        // Unrelated top-level key preserved.
        assert_eq!(
            parsed["station"].as_table().unwrap()["callsign"].as_str(),
            Some("K5ARH")
        );
    }

    #[test]
    fn set_rig_bookmarks_in_file_creates_minimal_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("pancetta.toml");
        let config = Config::default();
        let bookmarks = vec![crate::rig::RigBookmark {
            name: "Shack".to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: crate::rig::PttMethod::None,
        }];
        config.set_rig_bookmarks_in_file(&path, &bookmarks).unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Table = written.parse().unwrap();
        let rig = parsed["rig"].as_table().unwrap();
        let bookmarks_array = rig["bookmarks"].as_array().unwrap();
        assert_eq!(bookmarks_array.len(), 1);
        assert_eq!(
            bookmarks_array[0].as_table().unwrap()["name"].as_str(),
            Some("Shack")
        );
    }

    #[test]
    fn set_rig_bookmarks_in_file_overwrites_previous_list() {
        let temp = NamedTempFile::new().unwrap();
        let config = Config::default();
        config
            .set_rig_bookmarks_in_file(
                temp.path(),
                &[crate::rig::RigBookmark {
                    name: "Old".to_string(),
                    model: "OldRig".to_string(),
                    port: "/dev/ttyUSB0".to_string(),
                    baud_rate: 9600,
                    ptt_method: crate::rig::PttMethod::None,
                }],
            )
            .unwrap();
        config.set_rig_bookmarks_in_file(temp.path(), &[]).unwrap();

        let written = std::fs::read_to_string(temp.path()).unwrap();
        let parsed: toml::Table = written.parse().unwrap();
        let rig = parsed["rig"].as_table().unwrap();
        assert_eq!(rig["bookmarks"].as_array().unwrap().len(), 0);
    }

    // ---- PAN-90: writes keep the operator's file ----

    fn stable(config: &Config) -> String {
        toml::to_string_pretty(&Config::stable_toml_table(config).unwrap()).unwrap()
    }

    fn bookmark(name: &str) -> crate::rig::RigBookmark {
        crate::rig::RigBookmark {
            name: name.to_string(),
            model: "FTdx10".to_string(),
            port: "/dev/ttyUSB0".to_string(),
            baud_rate: 38400,
            ptt_method: crate::rig::PttMethod::Cat,
        }
    }

    #[test]
    fn save_changes_to_new_file_writes_only_non_default_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        let mut config = Config::default();
        config.station.callsign = "K1ABC".to_string();
        config.station.grid_square = "FN31".to_string();
        config.audio.input_device = "USB Audio CODEC".to_string();
        config.save_changes_to_file(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("[metadata]"), "{text}");
        let parsed: toml::Table = text.parse().unwrap();
        let keys: Vec<String> = parsed
            .iter()
            .flat_map(|(section, v)| {
                v.as_table()
                    .unwrap()
                    .keys()
                    .map(move |k| format!("{section}.{k}"))
            })
            .collect();
        assert_eq!(
            keys,
            vec![
                "audio.input_device",
                "station.callsign",
                "station.grid_square"
            ],
            "{text}"
        );
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(stable(&reloaded), stable(&config));
    }

    #[test]
    fn save_changes_preserves_comments_and_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        let original = "# K1ABC home station\n[station]\ncallsign = \"K1ABC\"   # licensed 2019\ngrid_square = \"FN42\"\n\n[custom]\nx = 1\n";
        std::fs::write(&path, original).unwrap();
        let mut config = Config::load_from_file(&path).unwrap();
        config.audio.input_device = "USB Audio CODEC".to_string();
        config.save_changes_to_file(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original), "{text}");
        assert!(
            text.contains("[audio]\ninput_device = \"USB Audio CODEC\""),
            "{text}"
        );
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.audio.input_device, "USB Audio CODEC");
        assert_eq!(reloaded.station.callsign, "K1ABC");
    }

    #[test]
    fn save_changes_updates_an_existing_key_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(
            &path,
            "[station]\ncallsign = \"K1ABC\"   # licensed 2019\ngrid_square = \"FN42\"\n",
        )
        .unwrap();
        let mut config = Config::load_from_file(&path).unwrap();
        config.station.callsign = "W1XYZ".to_string();
        config.save_changes_to_file(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "[station]\ncallsign = \"W1XYZ\"   # licensed 2019\ngrid_square = \"FN42\"\n"
        );
    }

    #[test]
    fn save_changes_keeps_explicit_default_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        let default_power = StationConfig::default().power_watts;
        let original = format!("[station]\ncallsign = \"K1ABC\"\npower_watts = {default_power}\n");
        std::fs::write(&path, &original).unwrap();
        let mut config = Config::load_from_file(&path).unwrap();
        config.audio.output_device = "Rig CODEC".to_string();
        config.save_changes_to_file(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(&original), "{text}");
        assert!(text.contains(&format!("power_watts = {default_power}")));
    }

    #[test]
    fn save_changes_handles_arrays_of_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "# my rigs\n[station]\ncallsign = \"K1ABC\"\n").unwrap();
        let mut config = Config::load_from_file(&path).unwrap();
        config.rig.bookmarks = Some(vec![bookmark("Shack"), bookmark("Portable")]);
        config.save_changes_to_file(&path).unwrap();
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(stable(&reloaded), stable(&config));
        assert_eq!(reloaded.rig.effective_bookmarks().len(), 2);

        // Changing the list again replaces it whole.
        config.rig.bookmarks = Some(vec![bookmark("Only")]);
        config.save_changes_to_file(&path).unwrap();
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(stable(&reloaded), stable(&config));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# my rigs\n"), "{text}");
    }

    #[test]
    fn save_changes_rejects_an_unparseable_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[station\n").unwrap();
        let err = Config::default().save_changes_to_file(&path).unwrap_err();
        assert!(err.to_string().contains("is not valid TOML"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[station\n");
    }

    const COMMENTED: &str =
        "# K1ABC home station\n[station]\ncallsign = \"K1ABC\"   # licensed 2019\n\n[rig]\nmodel = \"FTdx10\"\n";

    #[test]
    fn set_audio_devices_in_file_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, COMMENTED).unwrap();
        Config::default()
            .set_audio_devices_in_file(&path, Some("In"), Some("Out"))
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(COMMENTED), "{text}");
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.audio.input_device, "In");
        assert_eq!(reloaded.audio.output_device, "Out");
    }

    #[test]
    fn set_rig_in_file_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, COMMENTED).unwrap();
        Config::default()
            .set_rig_in_file(
                &path,
                "IC-7300",
                "/dev/ttyUSB1",
                19200,
                crate::rig::PttMethod::Vox,
            )
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with(
                "# K1ABC home station\n[station]\ncallsign = \"K1ABC\"   # licensed 2019\n"
            ),
            "{text}"
        );
        // Section order kept: [station] still before [rig].
        assert!(text.find("[station]").unwrap() < text.find("[rig]").unwrap());
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.rig.model, "IC-7300");
        assert_eq!(reloaded.rig.interface.port, "/dev/ttyUSB1");
    }

    #[test]
    fn set_rig_bookmarks_in_file_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, COMMENTED).unwrap();
        Config::default()
            .set_rig_bookmarks_in_file(&path, &[bookmark("Shack")])
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(COMMENTED), "{text}");
        let reloaded = Config::load_from_file(&path).unwrap();
        assert_eq!(reloaded.rig.effective_bookmarks().len(), 1);
    }

    #[test]
    fn receive_gain_startup_loader_accepts_documented_config_and_rejects_typo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gain.toml");
        let contents = "[station]\ncallsign = \"K1ABC\"\ngrid_square = \"FN31\"\n[rig.receive_gain_presets.\"10m\"]\npreamp_db = 10\nattenuator_db = 6\n[rig.receive_gain_presets.\"40m\"]\npreamp_db = 0\nattenuator_db = 12\n";
        std::fs::write(&path, contents).unwrap();
        let loaded = Config::load_from_file(&path).unwrap();
        loaded.validate().unwrap();
        assert_eq!(
            loaded.rig.receive_gain_presets.unwrap()["40m"].attenuator_db,
            12
        );
        std::fs::write(&path, contents.replace("10m", "11m")).unwrap();
        assert!(Config::load_from_file(&path)
            .unwrap()
            .validate()
            .unwrap_err()
            .to_string()
            .contains("11m"));
    }

    #[test]
    fn receive_gain_writer_preserves_comments_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, COMMENTED).unwrap();
        let presets = std::collections::HashMap::from([(
            "15m".to_string(),
            crate::rig::ReceiveGainPreset {
                preamp_db: 20,
                attenuator_db: 0,
            },
        )]);
        Config::default()
            .set_rig_receive_gain_presets_in_file(&path, &presets)
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(COMMENTED), "{text}");
        let loaded = Config::load_from_file(&path).unwrap();
        assert_eq!(loaded.rig.receive_gain_presets.as_ref(), Some(&presets));
        Config::default()
            .set_rig_receive_gain_presets_in_file(&path, &std::collections::HashMap::new())
            .unwrap();
        assert!(Config::load_from_file(&path)
            .unwrap()
            .rig
            .receive_gain_presets
            .unwrap()
            .is_empty());
    }

    #[test]
    fn defaults_toml_matches_checked_in_file() {
        let checked_in =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/defaults.toml")).unwrap();
        let generated = Config::defaults_toml();
        assert_eq!(generated, checked_in);
        assert!(!generated.contains("[metadata]"));
    }
}

#[cfg(test)]
#[path = "lib/tests/data_dir_hardening_tests.rs"]
mod data_dir_hardening_tests;

/// Structural guardrail against the "field silently dropped by `merge_with`"
/// bug class (see the 2026-07-05 CLAUDE.md entry and the
/// `merge_with_carries_over_*` regression tests in network.rs / station.rs).
///
/// A `ConfigSection::merge_with` that is not a plain `*self = other` is a
/// hand-maintained list of per-field lines, so a field added to its struct
/// later is easily forgotten. The parse and validation passes both succeed and
/// only the *merge* silently reverts the field to its compiled-in default. The
/// field-specific regression tests only guard the fields someone thought to
/// list; this test is structural. `merge_rules_tests` (PAN-371) pins what each
/// field does when the base is populated.
///
/// For each config type we build a *fully non-default* instance by serializing
/// its `Default`, then perturbing every scalar leaf to a different, non-empty,
/// non-zero value (and overriding the enum / `Option` leaves that can't be
/// perturbed blindly). Merging that source into a fresh default must reproduce
/// the source **exactly** (`serde_json::to_value(&merged) == to_value(&source)`).
/// A field missing its merge line reverts to default in `merged` and the
/// whole-value comparison fails — naming that class of bug at the type level
/// instead of one field at a time.
#[cfg(test)]
mod merge_guard {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde::Serialize;
    use serde_json::{json, Value};
    use std::collections::HashSet;

    #[derive(Clone)]
    pub(super) enum Seg {
        Key(String),
        Idx(usize),
    }

    /// Collect paths to every scalar (bool / number / string) leaf. `null` and
    /// empty containers carry no type information, so they're skipped here and
    /// handled via the per-type `overrides` instead.
    pub(super) fn collect_leaves(v: &Value, path: &mut Vec<Seg>, out: &mut Vec<Vec<Seg>>) {
        match v {
            Value::Object(m) => {
                for (k, val) in m {
                    path.push(Seg::Key(k.clone()));
                    collect_leaves(val, path, out);
                    path.pop();
                }
            }
            Value::Array(a) => {
                for (i, val) in a.iter().enumerate() {
                    path.push(Seg::Idx(i));
                    collect_leaves(val, path, out);
                    path.pop();
                }
            }
            Value::Bool(_) | Value::Number(_) | Value::String(_) => out.push(path.clone()),
            Value::Null => {}
        }
    }

    pub(super) fn get_path<'a>(root: &'a Value, path: &[Seg]) -> Option<&'a Value> {
        let mut cur = root;
        for seg in path {
            cur = match seg {
                Seg::Key(k) => cur.as_object()?.get(k)?,
                Seg::Idx(i) => cur.as_array()?.get(*i)?,
            };
        }
        Some(cur)
    }

    pub(super) fn set_path(root: &mut Value, path: &[Seg], nv: Value) {
        let mut cur = root;
        for (i, seg) in path.iter().enumerate() {
            let last = i + 1 == path.len();
            match seg {
                Seg::Key(k) => {
                    let obj = cur.as_object_mut().expect("object on path");
                    if last {
                        obj.insert(k.clone(), nv);
                        return;
                    }
                    cur = obj.get_mut(k).expect("key on path");
                }
                Seg::Idx(idx) => {
                    let arr = cur.as_array_mut().expect("array on path");
                    if last {
                        arr[*idx] = nv;
                        return;
                    }
                    cur = arr.get_mut(*idx).expect("index on path");
                }
            }
        }
    }

    /// Which probe values `build_source_probed` writes. `Base` is the
    /// default-base guard's probe. `Overlay` (PAN-371) differs from `Base` at
    /// every string and number leaf and leaves booleans at their default, so a
    /// populated base and a populated overlay disagree wherever they can.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Probe {
        Base,
        Overlay,
    }

    /// A different, non-empty, non-zero value for a scalar leaf. Non-zero /
    /// non-empty matters because several `merge_with` impls skip empty/zero
    /// `other` values, so a zero would be legitimately ignored and mask a real
    /// drop. Numbers stay within their original type's range.
    fn perturb_scalar(v: &Value, probe: Probe) -> Value {
        if probe == Probe::Overlay {
            return match v {
                Value::Number(n) => {
                    if let Some(u) = n.as_u64() {
                        Value::from(if u <= 2 { u + 3 } else { u - 2 })
                    } else if let Some(i) = n.as_i64() {
                        Value::from(if (0..=2).contains(&i) { i + 3 } else { i - 2 })
                    } else if let Some(f) = n.as_f64() {
                        Value::from(if f == 0.0 {
                            3.0
                        } else if f > 0.0 {
                            f + 2.0
                        } else {
                            f - 2.0
                        })
                    } else {
                        v.clone()
                    }
                }
                Value::String(_) => Value::String("MERGE_GUARD_OVERLAY".to_string()),
                other => other.clone(),
            };
        }
        match v {
            Value::Bool(b) => Value::Bool(!b),
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    Value::from(if u <= 1 { u + 2 } else { u - 1 })
                } else if let Some(i) = n.as_i64() {
                    Value::from(if i <= 1 { i + 2 } else { i - 1 })
                } else if let Some(f) = n.as_f64() {
                    Value::from(if f == 0.0 {
                        2.0
                    } else if f > 0.0 {
                        f + 1.0
                    } else {
                        f - 1.0
                    })
                } else {
                    v.clone()
                }
            }
            Value::String(_) => Value::String("MERGE_GUARD_PROBE".to_string()),
            other => other.clone(),
        }
    }

    /// Build a fully-non-default `T`. Each scalar leaf is perturbed only if the
    /// perturbation still deserializes (so enum-as-string leaves, which would
    /// otherwise become an invalid variant, are left at their default and must
    /// be handled via `overrides`). `overrides` sets top-level enum / `Option`
    /// leaves to a valid, non-default value.
    fn build_source<T>(overrides: &[(&str, Value)]) -> T
    where
        T: Default + Serialize + DeserializeOwned,
    {
        build_source_probed(overrides, Probe::Base)
    }

    /// `build_source` with a chosen probe (PAN-371 populated-base guard).
    pub(super) fn build_source_probed<T>(overrides: &[(&str, Value)], probe: Probe) -> T
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let mut working = serde_json::to_value(T::default()).expect("serialize default");
        let override_keys: HashSet<&str> = overrides.iter().map(|(k, _)| *k).collect();
        {
            let obj = working
                .as_object_mut()
                .expect("config must serialize to a JSON object");
            for (k, v) in overrides {
                obj.insert((*k).to_string(), v.clone());
            }
        }

        let mut paths = Vec::new();
        collect_leaves(&working, &mut Vec::new(), &mut paths);

        for path in &paths {
            if let Some(Seg::Key(k)) = path.first() {
                if override_keys.contains(k.as_str()) {
                    continue;
                }
            }
            let cur = get_path(&working, path).expect("path exists");
            let candidate = perturb_scalar(cur, probe);
            if &candidate == cur {
                continue;
            }
            let mut trial = working.clone();
            set_path(&mut trial, path, candidate);
            if serde_json::from_value::<T>(trial.clone()).is_ok() {
                working = trial;
            }
            // else: enum-as-string / otherwise-constrained leaf — leave as-is.
        }

        serde_json::from_value::<T>(working).expect("perturbed config must deserialize")
    }

    /// The core assertion: merging a fully-non-default `source` into a default
    /// must reproduce `source` field-for-field.
    fn assert_carries_all<T>(
        type_name: &str,
        overrides: &[(&str, Value)],
        merge: impl Fn(&mut T, T),
    ) where
        T: Default + Clone + Serialize + DeserializeOwned,
    {
        let source = build_source::<T>(overrides);
        let source_json = serde_json::to_value(&source).unwrap();
        let default_json = serde_json::to_value(T::default()).unwrap();
        assert_ne!(
            source_json, default_json,
            "{type_name}: test setup bug — perturbed source is identical to default"
        );

        let mut merged = T::default();
        merge(&mut merged, source.clone());
        let merged_json = serde_json::to_value(&merged).unwrap();

        assert_eq!(
            merged_json, source_json,
            "{type_name}::merge_with dropped a field. Merging a fully-non-default source \
             into a default must reproduce the source exactly; a struct field without a \
             matching `self.x = other.x` line reverts to its default here."
        );
    }

    #[test]
    fn merge_with_carries_every_field() {
        assert_carries_all::<network::RemoteGatewayConfig>(
            "RemoteGatewayConfig",
            &[
                ("auth_token", json!("t".repeat(40))),
                ("allowed_origins", json!(["http://localhost:8081"])),
            ],
            |a, b| a.merge_with(b),
        );
        assert_carries_all::<network::NetworkConfig>("NetworkConfig", &[], |a, b| a.merge_with(b));

        assert_carries_all::<station::StationConfig>(
            "StationConfig",
            &[
                (
                    "coordinates",
                    json!({"latitude": 12.5, "longitude": -34.5, "elevation_meters": 56.5}),
                ),
                ("operator_name", json!("Op Name")),
                ("contest_category", json!("SINGLE-OP")),
                ("my_sig", json!("POTA")),
                ("my_sig_info", json!("K-1234")),
                ("tx_self_parity", json!("even")),
            ],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<audio::AudioConfig>("AudioConfig", &[], |a, b| a.merge_with(b));

        assert_carries_all::<ui::UiConfig>(
            "UiConfig",
            &[("waterfall", json!({"palette": "viridis", "gain_db": 7.5}))],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<rig::RigConfig>(
            "RigConfig",
            &[
                ("data_mode", json!("PKTUSB")),
                ("data_passband_hz", json!(3000)),
                (
                    "bookmarks",
                    json!([{
                        "name": "Shack",
                        "model": "FTdx10",
                        "port": "/dev/ttyUSB0",
                        "baud_rate": 38400,
                        "ptt_method": "cat",
                    }]),
                ),
                (
                    "receive_gain_presets",
                    json!({ "10m": { "preamp_db": 10, "attenuator_db": 6 } }),
                ),
            ],
            |a, b| a.merge_with(b),
        );

        // CatInterfaceConfig has an inherent `merge_with` (not a ConfigSection
        // impl) and was one of the audited-inert gaps now closed.
        assert_carries_all::<rig::CatInterfaceConfig>(
            "CatInterfaceConfig",
            &[
                ("stop_bits", json!("two")),
                ("parity", json!("even")),
                ("flow_control", json!("hardware")),
                ("protocol", json!("yaesu")),
            ],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<decoder::DecoderConfig>(
            "DecoderConfig",
            &[("effort", json!("eco")), ("budget_ms", json!(4321))],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<autonomous::AutonomousConfig>(
            "AutonomousConfig",
            &[
                ("needed_means", json!("unconfirmed")),
                ("slot_parity", json!("even")),
                ("unattended_policy", json!("respond_only")),
                ("pounce_min_tier", json!("atno")),
                (
                    "band_plan",
                    json!([{"utc": "00:00-06:00", "bands": ["40m", "80m"]}]),
                ),
            ],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<AlertsConfig>(
            "AlertsConfig",
            &[
                (
                    "bell",
                    json!({"enabled":true,"min_tier":"standard","on_called":true,"on_logged":true}),
                ),
                (
                    "ntfy",
                    json!({"enabled":true,"min_tier":"special_station","server":"https://localhost","topic":"dx","on_called":true,"on_logged":true,"on_health":true}),
                ),
                (
                    "webhook",
                    json!({"enabled":true,"min_tier":"per_band_dxcc_new","url":"https://localhost/hook","allow_private_targets":true,"max_per_minute":30,"on_called":true,"on_logged":true,"on_health":true}),
                ),
            ],
            |a, b| a.merge_with(b),
        );
        assert_carries_all::<WatchlistConfig>(
            "WatchlistConfig",
            &[("pinned", json!(["VP8PJ"]))],
            |a, b| a.merge_with(b),
        );
        assert_carries_all::<NeverCallConfig>(
            "NeverCallConfig",
            &[("calls", json!(["DL1ABC", "X9*"]))],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<fox::FoxConfig>("FoxConfig", &[], |a, b| a.merge_with(b));

        assert_carries_all::<hound::HoundConfig>("HoundConfig", &[], |a, b| a.merge_with(b));

        assert_carries_all::<tx_placement::TxPlacementConfig>("TxPlacementConfig", &[], |a, b| {
            a.merge_with(b)
        });

        assert_carries_all::<duplicate_check::DuplicateCheckingConfig>(
            "DuplicateCheckingConfig",
            &[],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<network::WsjtxUdpConfig>(
            "WsjtxUdpConfig",
            &[("allowed_request_hosts", json!(["example.com"]))],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<LoggingConfig>(
            "LoggingConfig",
            &[("n1mm_udp", json!("127.0.0.1:12060"))],
            |a, b| a.merge_with(b),
        );
        assert_carries_all::<database::DatabaseConfig>("DatabaseConfig", &[], |a, b| {
            a.merge_with(b)
        });
        assert_carries_all::<decode_history::DecodeHistoryConfig>(
            "DecodeHistoryConfig",
            &[],
            |a, b| a.merge_with(b),
        );

        assert_carries_all::<contest::ContestScoringConfig>(
            "ContestScoringConfig",
            &[
                ("instance_id", json!("KSQP-2026-K5ARH")),
                ("profile_id", json!("us-state-qso-party")),
                ("rules_id", json!("ksqp-ft-2026")),
                ("operator_region", json!("TX")),
                (
                    "periods",
                    json!([{ "start": "2026-08-29T14:00:00Z", "end": "2026-08-30T02:00:00Z" }]),
                ),
            ],
            |a, b| a.merge_with(b),
        );
    }
}

#[cfg(test)]
#[path = "lib/tests/merge_rules_tests.rs"]
mod merge_rules_tests;
