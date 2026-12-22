//! Configuration loader module
//!
//! This module handles hierarchical configuration loading, hot-reload capability,
//! file watching, and configuration merging from multiple sources.

const REMOVED_SECTIONS: &[&str] = &[
    "network.wspr",
    "network.web_api",
    "network.proxy",
    "network.tls",
    "network.rate_limiting",
    "network.dx_cluster.alerts",
    "ui.keyboard",
    "ui.accessibility.sound_feedback",
];

// PAN-410 and PAN-524: settings that were serialized but never consumed. Keep
// this list in sync with the removed schema so old files receive one actionable
// warning.
const REMOVED_SETTINGS: &[&str] = &[
    "audio.bit_depth",
    "audio.levels.meter_ballistics",
    "audio.levels.peak_clip_db",
    "audio.levels.peak_warning_db",
    "audio.levels.rms_target_db",
    "audio.noise_reduction.noise_gate_threshold_db",
    "audio.noise_reduction.spectral_subtraction.overlap",
    "audio.noise_reduction.strength",
    "audio.noise_reduction.wiener_filter",
    "audio.processing.bandwidth.bandwidth_hz",
    "audio.processing.bandwidth.center_frequency",
    "audio.processing.compression.attack_ms",
    "audio.processing.compression.knee_width_db",
    "audio.processing.compression.makeup_gain_db",
    "audio.processing.compression.release_ms",
    "audio.processing.emphasis",
    "audio.processing.equalizer.global_gain_db",
    "audio.processing.highpass_cutoff",
    "audio.processing.lowpass_cutoff",
    "audio.recording.bit_depth",
    "audio.recording.compression_level",
    "audio.recording.filename_pattern",
    "audio.recording.format",
    "audio.recording.max_length_minutes",
    "audio.recording.sample_rate",
    "audio.routing.input_routing",
    "audio.routing.output_routing",
    "network.dx_cluster.connection.auto_connect",
    "network.dx_cluster.connection.keepalive_interval_seconds",
    "network.dx_cluster.connection.reconnect_attempts",
    "network.dx_cluster.filtering.dxcc_filters",
    "network.psk_reporter.batch_size",
    "network.psk_reporter.filters.enabled_bands",
    "network.psk_reporter.filters.geographic",
    "network.psk_reporter.frequency_accuracy_hz",
    "network.psk_reporter.include_receives",
    "network.psk_reporter.include_transmits",
    "network.psk_reporter.max_age_hours",
    "network.psk_reporter.min_snr_db",
    "network.psk_reporter.server_url",
    "network.reliability.circuit_breaker.failure_threshold",
    "network.reliability.circuit_breaker.success_threshold",
    "network.reliability.connection_timeout_seconds",
    "network.reliability.health_check.interval_seconds",
    "network.reliability.health_check.unhealthy_threshold",
    "network.reliability.request_timeout_seconds",
    "rig.antenna_switching.antennas",
    "rig.antenna_switching.auto_rules",
    "rig.antenna_switching.switching_delay_ms",
    "rig.band_switching.auto_switching",
    "rig.band_switching.switching_delay_ms",
    "rig.frequency.memory_channels.auto_save",
    "rig.frequency.memory_channels.quick_memories",
    "rig.frequency.polling_interval_ms",
    "rig.interface.data_bits",
    "rig.interface.flow_control",
    "rig.interface.response_timeout_ms",
    "rig.interface.stop_bits",
    "rig.interface.termination",
    "rig.modes.filters",
    "rig.modes.supported_modes",
    "rig.power_control.default_level",
    "rig.power_control.protection.max_power_watts",
    "rig.power_control.protection.max_temperature_c",
    "rig.power_control.protection.temperature_protection",
    "rig.power_control.ramping.curve",
    "rig.power_control.ramping.ramp_down_ms",
    "rig.power_control.ramping.ramp_up_ms",
    "rig.ptt.tx_delay_ms",
    "rig.ptt.tx_tail_ms",
    "rig.ptt.vox.anti_vox",
    "rig.ptt.vox.delay_ms",
    "rig.rig_parameters.calibration.s_meter_calibration",
    "rig.rig_parameters.calibration.swr_calibration",
    "rig.rig_parameters.extended_features",
    "rig.rig_parameters.quirks",
    "rig.timing",
    "station.antennas",
    "ui.accessibility.keyboard_navigation.focus_ring_color",
    "ui.accessibility.keyboard_navigation.focus_ring_width",
    "ui.accessibility.keyboard_navigation.show_focus",
    "ui.accessibility.keyboard_navigation.tab_order",
    "ui.accessibility.large_fonts",
    "ui.accessibility.motion_sensitivity",
    "ui.accessibility.screen_reader",
    "ui.accessibility.visual_indicators",
    "ui.animations.duration_scale",
    "ui.animations.easing.button_hover",
    "ui.animations.easing.fade",
    "ui.animations.easing.panel_transition",
    "ui.animations.performance",
    "ui.animations.transitions",
    "ui.colors.background.hover",
    "ui.colors.primary.contrast",
    "ui.colors.primary.dark",
    "ui.colors.primary.light",
    "ui.colors.secondary.contrast",
    "ui.colors.secondary.dark",
    "ui.colors.secondary.light",
    "ui.colors.spectrum",
    "ui.colors.status.disconnected",
    "ui.colors.text.link",
    "ui.colors.text.placeholder",
    "ui.logging",
    "ui.panels.available_panels",
    "ui.panels.default_layout",
    "ui.panels.docking.sensitivity",
    "ui.panels.docking.show_guides",
    "ui.panels.docking.snap_to_edges",
    "ui.panels.sizing.border_width",
    "ui.panels.sizing.splitter_width",
    "ui.panels.sizing.tab_height",
    "ui.panels.sizing.title_bar_height",
    "ui.panels.visibility",
    "ui.spectrum.amplitude_axis.dynamic_range",
    "ui.spectrum.amplitude_axis.reference_level",
    "ui.spectrum.averaging",
    "ui.spectrum.frequency_axis.label_format",
    "ui.spectrum.frequency_axis.major_ticks",
    "ui.spectrum.frequency_axis.minor_ticks",
    "ui.spectrum.grid.line_style",
    "ui.spectrum.grid.line_width",
    "ui.spectrum.grid.major_color",
    "ui.spectrum.grid.minor_color",
    "ui.spectrum.markers.show_labels",
    "ui.spectrum.update_rate",
    "ui.spectrum.waterfall.brightness",
    "ui.spectrum.waterfall.color_mapping",
    "ui.spectrum.waterfall.contrast",
    "ui.spectrum.waterfall.scroll_speed",
    "ui.status_bar.show_progress",
    "ui.status_bar.update_interval_ms",
    "ui.toolbars.customization.allow_add_remove",
    "ui.toolbars.customization.allow_new_toolbars",
    "ui.toolbars.customization.allow_reorder",
    "ui.toolbars.customization.save_customizations",
    "ui.toolbars.toolbars",
    "ui.toolbars.visibility",
    "ui.typography.font_family",
    "ui.typography.font_size",
    "ui.typography.font_weights.heavy",
    "ui.typography.font_weights.light",
    "ui.typography.monospace_font",
    "ui.typography.monospace_size",
    "ui.typography.rendering",
    "ui.typography.scaling",
    "ui.window.always_on_top",
    "ui.window.decorations",
    "ui.window.multi_monitor",
    "ui.window.resizable",
    "ui.window.session",
    "ui.window.transparency",
];

use crate::{Config, ConfigError, ConfigResult};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use pancetta_core::time::UtcTimestamp;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;
use tracing::{debug, error, info, warn};

/// Whether `path` (with `content` already read from it) should be parsed
/// as JSON rather than TOML -- extension first (`.json`/`.toml` win
/// outright), then content-sniffing (does it start with `{`) for an
/// ambiguous or missing extension. Takes `content` directly rather than
/// reading `path` itself: [`ConfigLoader::load_from_file`] already has the
/// bytes it just parsed in hand, and a SECOND separate read here could
/// race a concurrent atomic file replace (PAN-62 review round 3, Codex
/// P2) -- applying a new generation's format decision to old-generation
/// bytes, corrupting a valid load into a spurious parse failure.
pub fn content_is_json_format(path: &Path, content: &str) -> bool {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("json") => true,
        Some("toml") => false,
        _ => content.trim_start().starts_with('{'),
    }
}

/// Whether `path` should be parsed/written as JSON rather than TOML --
/// same detection as [`content_is_json_format`], reading `path` itself for
/// the content-sniffing fallback. Exactly mirrors
/// [`ConfigLoader::load_from_file`]'s own format detection, so a
/// write-time format check (PAN-62 review round 1:
/// `pancetta/src/main.rs`'s `config_write_path`) never disagrees with what
/// was actually loaded. Prefer [`content_is_json_format`] when the content
/// has already been read (as `load_from_file` does), to avoid a second
/// read racing a concurrent atomic file replace. A path that can't be
/// read (e.g. a not-yet-created first-run default config) defaults to
/// TOML, matching `Config::write_secure_atomic`'s own TOML default
/// target.
pub fn path_is_json_format(path: &Path) -> bool {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("json") => true,
        Some("toml") => false,
        _ => match fs::read_to_string(path) {
            Ok(content) => content_is_json_format(path, &content),
            Err(_) => false,
        },
    }
}

/// Configuration loader with hierarchical loading and hot-reload support
pub struct ConfigLoader {
    /// Search paths for configuration files
    search_paths: Vec<PathBuf>,

    /// Current configuration
    current_config: Arc<RwLock<Config>>,

    /// File watcher for hot-reload
    watcher: Option<RecommendedWatcher>,

    /// Watched files and their last modification times
    watched_files: Arc<Mutex<HashMap<PathBuf, SystemTime>>>,

    /// Configuration sources in priority order
    sources: Vec<ConfigSource>,

    /// Hot-reload callback
    // rationale: a boxed `Fn` behind Arc<Mutex<Option<..>>> is the natural shape for
    // a shared, optional, hot-swappable callback; a type alias adds indirection.
    #[allow(clippy::type_complexity)]
    reload_callback: Arc<Mutex<Option<Box<dyn Fn(&Config) + Send + Sync>>>>,

    /// Cache for parsed configurations
    config_cache: Arc<Mutex<HashMap<PathBuf, (SystemTime, Config)>>>,

    /// Human-readable warnings accumulated during the last `load()` (e.g. an
    /// unknown section or key, or a non-file source that failed). Surfaced to
    /// the operator (console + TUI) so a typo is never invisible. A config
    /// FILE that fails to load is an error, not a warning (PAN-90).
    load_warnings: Arc<Mutex<Vec<String>>>,

    /// Config files actually read by the last `load()`, in merge order
    /// (later entries override earlier ones). Reported by
    /// `pancetta config --validate` so the operator can see which file(s)
    /// took effect.
    loaded_files: Arc<Mutex<Vec<PathBuf>>>,
}

/// Remove repeated paths, keeping each path's LAST occurrence (PAN-90).
///
/// On Linux `dirs::config_dir()` is `~/.config`, so `~/.config/pancetta`
/// appears twice in the default search list and an existing file there was
/// parsed twice. Keeping the last occurrence preserves today's effective
/// precedence (that directory stays highest).
pub fn dedup_keep_last(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for (i, p) in paths.iter().enumerate() {
        if !paths[i + 1..].contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// The built-in `defaults` source that `discover_sources` adds (PAN-360).
/// Its path, `defaults.toml`, is relative, so it is never read from disk
/// (that would read the current directory) and never reported as a loaded
/// file. A `defaults` source a caller adds with an absolute path is an
/// ordinary file.
fn is_embedded_defaults(source: &ConfigSource) -> bool {
    source.name == "defaults" && source.path.is_relative()
}

/// The shape of a raw JSON config as a TOML value, for the unknown-key
/// sweep: objects and arrays keep their keys and positions, and every scalar
/// (including `null`, which TOML lacks) becomes a placeholder, since the
/// sweep never reads scalar values.
fn json_shape(value: &serde_json::Value) -> toml::Value {
    match value {
        serde_json::Value::Object(o) => {
            toml::Value::Table(o.iter().map(|(k, v)| (k.clone(), json_shape(v))).collect())
        }
        serde_json::Value::Array(a) => toml::Value::Array(a.iter().map(json_shape).collect()),
        _ => toml::Value::Boolean(false),
    }
}

/// Configuration source definition
#[derive(Debug, Clone)]
pub struct ConfigSource {
    /// Source name for debugging
    pub name: String,

    /// Source path
    pub path: PathBuf,

    /// Source priority (higher = more important)
    pub priority: u8,

    /// Whether this source is required
    pub required: bool,

    /// Source type
    pub source_type: SourceType,
}

/// Configuration source types
#[derive(Debug, Clone)]
pub enum SourceType {
    /// TOML configuration file
    Toml,

    /// JSON configuration file
    Json,

    /// Environment variables
    Environment,

    /// Command line arguments
    CommandLine,

    /// Remote configuration (URL)
    Remote(String),
}

/// Configuration manager for hot-reload and watch functionality
pub struct ConfigManager {
    /// Configuration loader
    loader: ConfigLoader,

    /// Watch thread handle
    _watch_handle: Option<std::thread::JoinHandle<()>>,

    /// Manager state
    state: Arc<RwLock<ManagerState>>,
}

/// Manager state
#[derive(Debug)]
pub struct ManagerState {
    /// Whether watching is active
    watching: bool,

    /// Last reload time
    last_reload: SystemTime,

    /// Number of successful reloads
    reload_count: u64,

    /// Last error
    last_error: Option<String>,
}

impl ConfigLoader {
    /// Create a new configuration loader with default search paths
    pub fn new() -> ConfigResult<Self> {
        let mut search_paths = Vec::new();

        // Add standard search paths
        search_paths.extend(Self::get_default_search_paths()?);

        Ok(Self {
            search_paths,
            current_config: Arc::new(RwLock::new(Config::default())),
            watcher: None,
            watched_files: Arc::new(Mutex::new(HashMap::new())),
            sources: Vec::new(),
            reload_callback: Arc::new(Mutex::new(None)),
            config_cache: Arc::new(Mutex::new(HashMap::new())),
            load_warnings: Arc::new(Mutex::new(Vec::new())),
            loaded_files: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Create a configuration loader with custom search paths
    pub fn with_search_paths(paths: Vec<PathBuf>) -> ConfigResult<Self> {
        Ok(Self {
            search_paths: paths,
            current_config: Arc::new(RwLock::new(Config::default())),
            watcher: None,
            watched_files: Arc::new(Mutex::new(HashMap::new())),
            sources: Vec::new(),
            reload_callback: Arc::new(Mutex::new(None)),
            config_cache: Arc::new(Mutex::new(HashMap::new())),
            load_warnings: Arc::new(Mutex::new(Vec::new())),
            loaded_files: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Get default search paths for configuration files
    fn get_default_search_paths() -> ConfigResult<Vec<PathBuf>> {
        let mut paths = Vec::new();

        // PAN-360: never the current directory. A config file there is read
        // only when named with `--config`, so the station behaves the same
        // from every shell location.

        // User configuration directory
        if let Some(config_dir) = dirs::config_dir() {
            paths.push(config_dir.join("pancetta"));
        }

        // System configuration directory
        #[cfg(unix)]
        {
            paths.push(PathBuf::from("/etc/pancetta"));
            paths.push(PathBuf::from("/usr/local/etc/pancetta"));
        }

        #[cfg(windows)]
        {
            if let Some(program_data) = dirs::data_dir() {
                paths.push(program_data.join("Pancetta"));
            }
        }

        // Home directory
        if let Some(home_dir) = dirs::home_dir() {
            paths.extend(pancetta_core::data_dir::default_for_home(Some(&home_dir)));
            paths.push(home_dir.join(".config").join("pancetta"));
        }

        Ok(dedup_keep_last(paths))
    }

    /// The directories this loader searches, lowest to highest precedence.
    pub fn search_paths(&self) -> &[PathBuf] {
        &self.search_paths
    }

    /// Config files read by the last [`load`](Self::load) /
    /// [`load_merged`](Self::load_merged), in merge order (later wins).
    /// Empty when no config file was found.
    pub fn loaded_files(&self) -> Vec<PathBuf> {
        self.loaded_files
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default()
    }

    /// Emit a `warn!` line and record an operator-facing load warning.
    fn push_load_warning(&self, message: String) {
        warn!("{message}");
        if let Ok(mut wlist) = self.load_warnings.lock() {
            wlist.push(message);
        }
    }

    /// Add a configuration source
    pub fn add_source(&mut self, source: ConfigSource) {
        self.sources.push(source);
        // Sort sources by priority (highest first)
        self.sources.sort_by(|a, b| b.priority.cmp(&a.priority));
    }

    /// Load configuration from all sources using hierarchical merging
    pub fn load(&self) -> ConfigResult<Config> {
        let (mut config, sources) = self.load_merged_with_sources()?;

        if let Some(warning) = config.clamp_tx_drive() {
            self.push_load_warning(warning);
        }

        // Validate the final configuration
        config.validate()?;

        // Update metadata
        if let Some(ref mut metadata) = config.metadata {
            metadata.last_modified = Some(UtcTimestamp::now());
            metadata.sources = sources.iter().map(|s| s.path.clone()).collect();
        }

        // Store current configuration
        {
            let mut current = self.current_config.write().unwrap();
            *current = config.clone();
        }

        info!(
            "Configuration loaded successfully from {} sources",
            sources.len()
        );
        Ok(config)
    }

    /// Discover and merge every source WITHOUT running `validate()`.
    ///
    /// `pancetta config --validate` needs to report which file(s) were read
    /// even when validation then fails. A config file that exists but fails
    /// to load is fatal ([`ConfigError::FileLoad`] naming the file); only
    /// non-file sources keep the warn-and-continue path.
    pub fn load_merged(&self) -> ConfigResult<Config> {
        self.load_merged_with_sources().map(|(config, _)| config)
    }

    fn load_merged_with_sources(&self) -> ConfigResult<(Config, Vec<ConfigSource>)> {
        debug!("Loading configuration from all sources");

        // Fresh warning slate and file list for this load.
        if let Ok(mut w) = self.load_warnings.lock() {
            w.clear();
        }
        if let Ok(mut f) = self.loaded_files.lock() {
            f.clear();
        }

        // Start with default configuration
        let mut config = Config::default();

        // If no sources are configured, use default search
        let sources = if self.sources.is_empty() {
            self.discover_sources()?
        } else {
            self.sources.clone()
        };

        // Load and merge configurations in priority order (lowest to highest)
        let mut sorted_sources = sources.clone();
        sorted_sources.sort_by_key(|a| a.priority);

        for source in &sorted_sources {
            let result = if matches!(source.source_type, SourceType::Environment) {
                self.apply_environment(&mut config)
            } else {
                self.load_source(source).map(|source_config| {
                    config.merge_with(source_config);
                })
            };
            match result {
                Ok(()) => {
                    debug!("Loaded configuration from source: {}", source.name);
                    // Report real config files only; the built-in
                    // "defaults" source is not an operator file.
                    if matches!(source.source_type, SourceType::Toml | SourceType::Json)
                        && !is_embedded_defaults(source)
                        && source.path.exists()
                    {
                        if let Ok(mut f) = self.loaded_files.lock() {
                            f.push(source.path.clone());
                        }
                    }
                }
                Err(e) if source.required => {
                    error!(
                        "Failed to load required configuration source '{}': {}",
                        source.name, e
                    );
                    return Err(e);
                }
                Err(e)
                    if matches!(
                        e,
                        ConfigError::FileNotFound(_) | ConfigError::SourceSkipped(_)
                    ) =>
                {
                    // A missing optional file, or an intentionally-inactive
                    // source (CLI handled in main.rs; no PANCETTA_* env vars),
                    // is normal — stay quiet. These are NOT load failures.
                    debug!(
                        "Skipped optional configuration source '{}': {}",
                        source.name, e
                    );
                }
                Err(e) if matches!(source.source_type, SourceType::Toml | SourceType::Json) => {
                    // A config FILE that exists but fails to load (syntax
                    // error, wrong type, unreadable) is fatal (PAN-90). It
                    // used to be skipped with a warning, so the station
                    // silently ran on all-default settings (N0CALL) and
                    // `config --validate` still printed PASS.
                    error!(
                        "Config file '{}' failed to load: {}",
                        source.path.display(),
                        e
                    );
                    return Err(ConfigError::FileLoad {
                        path: source.path.clone(),
                        reason: Box::new(e),
                    });
                }
                Err(e) => {
                    // A non-file source (environment, remote) that failed:
                    // warn loudly AND record a human-readable warning the
                    // caller can surface (console + TUI), then continue.
                    self.push_load_warning(format!(
                        "Config '{}' failed to parse — using defaults for it ({})",
                        source.name, e
                    ));
                }
            }
        }

        Ok((config, sources))
    }

    /// Warnings accumulated during the last [`load`](Self::load) call (e.g. an
    /// unknown section or key, or a non-file source that failed and was
    /// skipped). Empty on a clean load.
    pub fn load_warnings(&self) -> Vec<String> {
        self.load_warnings
            .lock()
            .map(|w| w.clone())
            .unwrap_or_default()
    }

    /// Load configuration from a specific file
    pub fn load_from_file<P: AsRef<Path>>(&self, path: P) -> ConfigResult<Config> {
        let path = path.as_ref();
        debug!("Loading configuration from file: {}", path.display());

        // Check cache first
        if let Some((cached_time, cached_config)) = self.get_cached_config(path)? {
            if let Ok(modified) = fs::metadata(path)?.modified() {
                if modified < cached_time {
                    debug!("Using cached configuration for: {}", path.display());
                    return Ok(cached_config);
                }
            }
        }

        // Load and parse file
        let content = fs::read_to_string(path).map_err(ConfigError::Io)?;

        // PAN-62 review round 3 (Codex P2): format is detected from
        // `content` (already read above), never by re-reading `path` --
        // see `content_is_json_format`'s doc comment.
        let config = if content_is_json_format(path, &content) {
            self.parse_json(&content)?
        } else {
            self.parse_toml(&content)?
        };

        // Cache the result
        self.cache_config(path, config.clone())?;

        info!("Configuration loaded from file: {}", path.display());
        Ok(config)
    }

    /// Discover configuration sources in search paths
    fn discover_sources(&self) -> ConfigResult<Vec<ConfigSource>> {
        let mut sources = Vec::new();

        // Default configuration (embedded)
        sources.push(ConfigSource {
            name: "defaults".to_string(),
            path: PathBuf::from("defaults.toml"),
            priority: 0,
            required: false,
            source_type: SourceType::Toml,
        });

        // Search for configuration files in search paths
        for (index, search_path) in self.search_paths.iter().enumerate() {
            let config_files = [
                "pancetta.toml",
                "config.toml",
                "pancetta.json",
                "config.json",
            ];

            for config_file in &config_files {
                let config_path = search_path.join(config_file);
                if config_path.exists() {
                    let source_type = if config_file.ends_with(".json") {
                        SourceType::Json
                    } else {
                        SourceType::Toml
                    };

                    sources.push(ConfigSource {
                        name: format!("file:{}", config_path.display()),
                        path: config_path,
                        priority: (index + 1) as u8,
                        required: false,
                        source_type,
                    });

                    break; // Use first config file found in each path
                }
            }
        }

        // Environment variables
        sources.push(ConfigSource {
            name: "environment".to_string(),
            path: PathBuf::from("env"),
            priority: 100,
            required: false,
            source_type: SourceType::Environment,
        });

        // Command line arguments (if clap feature is enabled)
        #[cfg(feature = "cli")]
        {
            sources.push(ConfigSource {
                name: "command_line".to_string(),
                path: PathBuf::from("cli"),
                priority: 200,
                required: false,
                source_type: SourceType::CommandLine,
            });
        }

        debug!("Discovered {} configuration sources", sources.len());
        Ok(sources)
    }

    /// Load configuration from a specific source
    fn load_source(&self, source: &ConfigSource) -> ConfigResult<Config> {
        match &source.source_type {
            SourceType::Toml => {
                if is_embedded_defaults(source) {
                    // PAN-360: the built-in defaults are always the embedded
                    // ones. Their `defaults.toml` path is relative, so
                    // reading it from disk would read the current directory.
                    // A caller's absolute `defaults` file is still read below.
                    self.load_embedded_defaults()
                } else if source.path.exists() {
                    self.load_from_file(&source.path)
                } else if source.path.file_name() == Some(std::ffi::OsStr::new("defaults.toml")) {
                    // Load embedded defaults
                    self.load_embedded_defaults()
                } else {
                    Err(ConfigError::FileNotFound(source.path.clone()))
                }
            }
            SourceType::Json => {
                if source.path.exists() {
                    self.load_from_file(&source.path)
                } else {
                    Err(ConfigError::FileNotFound(source.path.clone()))
                }
            }
            // PAN-460: environment overrides are applied field by field in the
            // merge loop (`apply_environment`), never merged as a whole Config.
            SourceType::Environment => Err(ConfigError::SourceSkipped(
                "environment overrides are applied in the merge loop".to_string(),
            )),
            SourceType::CommandLine => self.load_from_command_line(),
            SourceType::Remote(url) => self.load_from_remote(url),
        }
    }

    /// Load embedded default configuration
    fn load_embedded_defaults(&self) -> ConfigResult<Config> {
        // This would typically load from an embedded resource
        // For now, return the default configuration
        debug!("Loading embedded default configuration");
        Ok(Config::default())
    }

    /// Apply environment variables at this source's priority without merging defaults.
    fn apply_environment(&self, config: &mut Config) -> ConfigResult<()> {
        debug!("Loading configuration from environment variables");
        let mut any_set = false;

        // Map environment variables to configuration fields
        if let Ok(callsign) = std::env::var("PANCETTA_CALLSIGN") {
            if !callsign.is_empty() {
                config.station.callsign = callsign;
            }
            any_set = true;
        }

        if let Ok(grid) = std::env::var("PANCETTA_GRID_SQUARE") {
            if !grid.is_empty() {
                config.station.grid_square = grid;
            }
            any_set = true;
        }

        if let Ok(power) = std::env::var("PANCETTA_POWER_WATTS") {
            if let Ok(power_val) = power.parse::<u32>() {
                if power_val != 0 {
                    config.station.power_watts = power_val;
                }
                any_set = true;
            }
        }

        if let Ok(cat_port) = std::env::var("PANCETTA_CAT_PORT") {
            if !cat_port.is_empty() {
                config.rig.interface.port = cat_port;
            }
            any_set = true;
        }

        if let Ok(cat_baud) = std::env::var("PANCETTA_CAT_BAUD") {
            if let Ok(baud_val) = cat_baud.parse::<u32>() {
                if baud_val != 0 {
                    config.rig.interface.baud_rate = baud_val;
                }
                any_set = true;
            }
        }

        if let Ok(audio_input) = std::env::var("PANCETTA_AUDIO_INPUT") {
            if !audio_input.is_empty() {
                config.audio.input_device = audio_input;
            }
            any_set = true;
        }

        if let Ok(audio_output) = std::env::var("PANCETTA_AUDIO_OUTPUT") {
            if !audio_output.is_empty() {
                config.audio.output_device = audio_output;
            }
            any_set = true;
        }

        if let Ok(sample_rate) = std::env::var("PANCETTA_SAMPLE_RATE") {
            if let Ok(rate_val) = sample_rate.parse::<u32>() {
                if rate_val != 0 {
                    config.audio.sample_rate = rate_val;
                }
                any_set = true;
            }
        }

        if let Ok(theme) = std::env::var("PANCETTA_THEME") {
            if !theme.is_empty() {
                config.ui.theme = theme;
            }
            any_set = true;
        }

        if any_set {
            debug!("Loaded configuration from environment variables");
            Ok(())
        } else {
            // No readable string or parsed number: skip quietly.
            Err(ConfigError::SourceSkipped(
                "no PANCETTA_* environment variables set".to_string(),
            ))
        }
    }

    /// Load configuration from command line arguments
    #[cfg(feature = "cli")]
    fn load_from_command_line(&self) -> ConfigResult<Config> {
        // CLI argument parsing is handled by main.rs via clap, not here.
        // Skip this source so defaults don't overwrite file-loaded values.
        // Intentional skip, not a parse failure (see SourceSkipped in `load`).
        Err(ConfigError::SourceSkipped(
            "CLI overrides are applied in main.rs, not the config loader".to_string(),
        ))
    }

    #[cfg(not(feature = "cli"))]
    fn load_from_command_line(&self) -> ConfigResult<Config> {
        // No CLI overrides available — skip this source so defaults
        // don't overwrite file-loaded values during merge. Intentional skip,
        // not a parse failure (see SourceSkipped in `load`).
        Err(ConfigError::SourceSkipped(
            "CLI config source not enabled".to_string(),
        ))
    }

    /// Load configuration from remote URL
    fn load_from_remote(&self, url: &str) -> ConfigResult<Config> {
        // Validate URL format (basic check: must start with http:// or https://)
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(ConfigError::Validation(format!(
                "Invalid remote URL format: '{}'. URL must start with http:// or https://. \
                 As a workaround, download the config file manually and place it at ~/.pancetta/pancetta.toml",
                url
            )));
        }

        Err(ConfigError::Validation(format!(
            "Remote configuration loading is not yet implemented for: {}. \
             Download the config file manually and place it at ~/.pancetta/pancetta.toml",
            url
        )))
    }

    /// Parse TOML configuration
    fn parse_toml(&self, content: &str) -> ConfigResult<Config> {
        // Tilde-only (`~`) expansion — deliberately NOT `shellexpand::full`,
        // which would also expand `$VAR` env references in the raw config text
        // and risk leaking secrets (e.g. tokens) into the parsed config and
        // downstream logs/errors. See security fix I-7.
        let expanded_content = shellexpand::tilde(content);

        let config: Config = toml::from_str(&expanded_content).map_err(ConfigError::Toml)?;

        // Serde silently drops unknown keys, so a misspelled or obsolete
        // section ([autonomous_operator], [priority_weights], ...) or key
        // (`enabeld`) used to be invisibly inert — and with partial tables
        // (every omitted key takes its default) a typo would otherwise be a
        // silent no-op. Sweep the file's keys at every depth against what
        // Config actually parsed and record a load-warning for each
        // stranger — load_warnings() surfaces these to console + TUI.
        self.warn_unknown_keys(&expanded_content, &config);

        Ok(config)
    }

    /// Top-level section names `Config` understands, derived from the struct
    /// itself. Materialize optional sections omitted by default serialization
    /// before taking the object keys, so opt-in sections remain recognized.
    fn known_top_level_keys() -> std::collections::BTreeSet<String> {
        let schema = Config {
            contest: Some(crate::contest::ContestScoringConfig::default()),
            ..Config::default()
        };
        serde_json::to_value(schema)
            .ok()
            .and_then(|v| {
                v.as_object()
                    .map(|o| o.keys().cloned().collect::<std::collections::BTreeSet<_>>())
            })
            .unwrap_or_default()
    }

    /// Compare the raw file's keys against what `Config` understands and
    /// record one load-warning per unknown key. Top level: unknown sections,
    /// checked against [`Self::known_top_level_keys`] (so `metadata` stays
    /// known even when absent). Nested: every key, at any depth, checked
    /// against `parsed` serialized to JSON — a key serde kept shows up there,
    /// a key serde dropped does not. Map-valued fields (e.g.
    /// `network.custom_services`) carry the user's own keys into `parsed`, so
    /// they are never reported. Non-fatal by design; a second-parse failure
    /// here is unreachable in practice (the typed parse already succeeded).
    ///
    /// Uses `toml::Table::from_str` (not `toml::Value::from_str`) — as of the
    /// `toml` 1.x crate, `Value`'s `FromStr` parses a single bare value, not
    /// a whole document, and fails on any multi-table file. `Table::from_str`
    /// parses the full document into its top-level key/value map.
    fn warn_unknown_keys(&self, content: &str, parsed: &Config) {
        let Ok(raw) = content.parse::<toml::Table>() else {
            return;
        };
        self.warn_unknown_in_table(&raw, parsed);
    }

    /// Body of [`Self::warn_unknown_keys`] over an already-parsed raw table
    /// (TOML, or the shape of a JSON document — see [`json_shape`]).
    fn warn_unknown_in_table(&self, raw: &toml::Table, parsed: &Config) {
        let known_top = Self::known_top_level_keys();
        let known = serde_json::to_value(parsed).unwrap_or_default();
        let mut removed = Vec::new();
        for (key, value) in raw {
            if !known_top.contains(key) {
                self.push_load_warning(format!(
                    "Unknown config section [{key}] — ignored (check spelling; see docs/CONFIG.md)"
                ));
                continue;
            }
            if let (toml::Value::Table(t), Some(k)) = (value, known.get(key)) {
                self.warn_unknown_nested(t, k, key, &mut removed);
            }
        }
        removed.sort();
        removed.dedup();
        match removed.len() {
            0 => {}
            1 => self.push_load_warning(format!(
                "1 setting in your config no longer exists and has no effect. Remove it: {}",
                removed[0]
            )),
            count => self.push_load_warning(format!(
                "{count} settings in your config no longer exist and have no effect. Remove them: {}",
                removed.join(", ")
            )),
        }
    }

    /// Recursive half of [`Self::warn_unknown_keys`]: `raw` is the file's
    /// table at `[table]`, `known` the parsed config's value at that path.
    fn warn_unknown_nested(
        &self,
        raw: &toml::Table,
        known: &serde_json::Value,
        table: &str,
        removed: &mut Vec<String>,
    ) {
        for (key, value) in raw {
            match known.get(key) {
                None if table == "audio" && key == "agc" => self.push_load_warning(
                    "The [audio.agc] automatic-gain setting no longer exists and has no effect. Remove this section from your config.".to_string(),
                ),
                None if REMOVED_SECTIONS.contains(&format!("{table}.{key}").as_str()) => self.push_load_warning(format!(
                    "The [{table}.{key}] section no longer exists and has no effect. Remove this section from your config."
                )),
                None if REMOVED_SETTINGS.contains(&format!("{table}.{key}").as_str()) => {
                    let path = format!("{table}.{key}");
                    removed.push(if matches!(value, toml::Value::Table(_)) {
                        format!("[{path}]")
                    } else {
                        path
                    });
                }
                None => self.push_load_warning(format!(
                    "Unknown config key `{key}` in [{table}] — ignored (check spelling; see docs/CONFIG.md)"
                )),
                Some(k) => match (value, k) {
                    (toml::Value::Table(t), serde_json::Value::Object(_)) => {
                        self.warn_unknown_nested(t, k, &format!("{table}.{key}"), removed)
                    }
                    (toml::Value::Array(items), serde_json::Value::Array(known_items)) => {
                        for (i, (item, ki)) in items.iter().zip(known_items).enumerate() {
                            if let toml::Value::Table(t) = item {
                                self.warn_unknown_nested(t, ki, &format!("{table}.{key}[{i}]"), removed);
                            }
                        }
                    }
                    _ => {}
                },
            }
        }
    }

    /// Parse JSON configuration
    fn parse_json(&self, content: &str) -> ConfigResult<Config> {
        // Tilde-only (`~`) expansion — see `parse_toml` and security fix I-7.
        let expanded_content = shellexpand::tilde(content);

        let config: Config = serde_json::from_str(&expanded_content).map_err(ConfigError::Json)?;

        // Partial tables apply to JSON too, so run the same unknown-key
        // sweep as `parse_toml` or a misspelled key is a silent no-op.
        if let Ok(raw) = serde_json::from_str::<serde_json::Value>(&expanded_content) {
            if let toml::Value::Table(raw) = json_shape(&raw) {
                self.warn_unknown_in_table(&raw, &config);
            }
        }

        Ok(config)
    }

    /// Get cached configuration for a file
    fn get_cached_config(&self, path: &Path) -> ConfigResult<Option<(SystemTime, Config)>> {
        let cache = self.config_cache.lock().unwrap();
        Ok(cache.get(path).cloned())
    }

    /// Cache configuration for a file
    fn cache_config(&self, path: &Path, config: Config) -> ConfigResult<()> {
        let modified = fs::metadata(path)?.modified()?;
        let mut cache = self.config_cache.lock().unwrap();
        cache.insert(path.to_path_buf(), (modified, config));
        Ok(())
    }

    /// Set up file watching for hot-reload
    pub fn setup_watching(&mut self) -> ConfigResult<()> {
        let (tx, rx) = std::sync::mpsc::channel();

        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| match res {
                Ok(event) => {
                    if let Err(e) = tx.send(event) {
                        error!("Failed to send file watch event: {}", e);
                    }
                }
                Err(e) => {
                    error!("File watch error: {}", e);
                }
            },
            notify::Config::default(),
        )?;

        // Watch all configuration files
        for source in &self.sources {
            if matches!(source.source_type, SourceType::Toml | SourceType::Json)
                && source.path.exists()
            {
                if let Some(parent) = source.path.parent() {
                    watcher.watch(parent, RecursiveMode::NonRecursive)?;
                    debug!("Watching directory: {}", parent.display());
                }
            }
        }

        // Also watch search paths
        for path in &self.search_paths {
            if path.exists() {
                watcher.watch(path, RecursiveMode::NonRecursive)?;
                debug!("Watching directory: {}", path.display());
            }
        }

        self.watcher = Some(watcher);

        // Start watching thread
        let current_config = Arc::clone(&self.current_config);
        let reload_callback = Arc::clone(&self.reload_callback);
        let watched_files = Arc::clone(&self.watched_files);
        let config_cache = Arc::clone(&self.config_cache);

        std::thread::spawn(move || {
            debug!("File watcher thread started");

            while let Ok(event) = rx.recv() {
                if let EventKind::Modify(_) = event.kind {
                    for path in event.paths {
                        if Self::is_config_file(&path) {
                            debug!("Configuration file changed: {}", path.display());

                            // Check if file was actually modified
                            if let Ok(metadata) = fs::metadata(&path) {
                                if let Ok(modified) = metadata.modified() {
                                    let mut files = watched_files.lock().unwrap();
                                    if let Some(&last_modified) = files.get(&path) {
                                        if modified <= last_modified {
                                            continue; // File not actually changed
                                        }
                                    }
                                    files.insert(path.clone(), modified);
                                }
                            }

                            // Clear cache for this file
                            {
                                let mut cache = config_cache.lock().unwrap();
                                cache.remove(&path);
                            }

                            // Reload config from disk BEFORE invoking the callback.
                            // The old code passed the pre-reload config to listeners.
                            let new_config = match fs::read_to_string(&path) {
                                Ok(content) => {
                                    let parsed = if path.extension().and_then(|e| e.to_str())
                                        == Some("json")
                                    {
                                        serde_json::from_str::<Config>(&content).ok()
                                    } else {
                                        toml::from_str::<Config>(&content).ok()
                                    };
                                    parsed
                                }
                                Err(e) => {
                                    warn!(
                                        "Failed to re-read config file {}: {}",
                                        path.display(),
                                        e
                                    );
                                    None
                                }
                            };

                            if let Some(config) = new_config {
                                // Update current_config with the freshly-loaded value
                                if let Ok(mut config_guard) = current_config.write() {
                                    *config_guard = config;
                                }
                            }

                            // Trigger reload callback with the now-updated config
                            if let Ok(callback_guard) = reload_callback.lock() {
                                if let Some(ref callback) = *callback_guard {
                                    if let Ok(config_guard) = current_config.read() {
                                        callback(&config_guard);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            debug!("File watcher thread ended");
        });

        info!("File watching enabled for configuration hot-reload");
        Ok(())
    }

    /// Check if a file is a configuration file
    fn is_config_file(path: &Path) -> bool {
        if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
            matches!(extension, "toml" | "json")
        } else {
            false
        }
    }

    /// Set callback for configuration reload events
    pub fn set_reload_callback<F>(&self, callback: F)
    where
        F: Fn(&Config) + Send + Sync + 'static,
    {
        let mut cb = self.reload_callback.lock().unwrap();
        *cb = Some(Box::new(callback));
    }

    /// Get current configuration
    pub fn get_current_config(&self) -> Config {
        let config = self.current_config.read().unwrap();
        config.clone()
    }

    /// Reload configuration manually
    pub fn reload(&self) -> ConfigResult<Config> {
        debug!("Manually reloading configuration");

        // Clear cache
        {
            let mut cache = self.config_cache.lock().unwrap();
            cache.clear();
        }

        // Reload configuration
        let config = self.load()?;

        // Trigger callback
        if let Ok(callback_guard) = self.reload_callback.lock() {
            if let Some(ref callback) = *callback_guard {
                callback(&config);
            }
        }

        Ok(config)
    }
}

impl ConfigManager {
    /// Create a new configuration manager
    pub fn new() -> ConfigResult<Self> {
        let loader = ConfigLoader::new()?;

        let state = Arc::new(RwLock::new(ManagerState {
            watching: false,
            last_reload: SystemTime::now(),
            reload_count: 0,
            last_error: None,
        }));

        Ok(Self {
            loader,
            _watch_handle: None,
            state,
        })
    }

    /// Start watching for configuration changes
    pub fn start_watching(&mut self) -> ConfigResult<()> {
        info!("Starting configuration watching");

        self.loader.setup_watching()?;
        let loader = &mut self.loader;

        // Set up reload callback
        let state = Arc::clone(&self.state);
        loader.set_reload_callback(move |_config| {
            let mut s = state.write().unwrap();
            s.last_reload = SystemTime::now();
            s.reload_count += 1;
            info!("Configuration reloaded (count: {})", s.reload_count);
        });

        {
            let mut state = self.state.write().unwrap();
            state.watching = true;
        }

        Ok(())
    }

    /// Stop watching for configuration changes
    pub fn stop_watching(&mut self) {
        info!("Stopping configuration watching");

        {
            let mut state = self.state.write().unwrap();
            state.watching = false;
        }

        // The watcher will be dropped when the loader is replaced
        self.loader = ConfigLoader::new().unwrap();
    }

    /// Get current manager state
    pub fn get_state(&self) -> ManagerState {
        let state = self.state.read().unwrap();
        ManagerState {
            watching: state.watching,
            last_reload: state.last_reload,
            reload_count: state.reload_count,
            last_error: state.last_error.clone(),
        }
    }

    /// Load configuration
    pub fn load_config(&self) -> ConfigResult<Config> {
        match self.loader.load() {
            Ok(config) => {
                let mut state = self.state.write().unwrap();
                state.last_error = None;
                Ok(config)
            }
            Err(e) => {
                let mut state = self.state.write().unwrap();
                state.last_error = Some(e.to_string());
                Err(e)
            }
        }
    }

    /// Get current configuration
    pub fn get_config(&self) -> Config {
        self.loader.get_current_config()
    }

    /// Reload configuration manually
    pub fn reload_config(&self) -> ConfigResult<Config> {
        match self.loader.reload() {
            Ok(config) => {
                let mut state = self.state.write().unwrap();
                state.last_reload = SystemTime::now();
                state.reload_count += 1;
                state.last_error = None;
                Ok(config)
            }
            Err(e) => {
                let mut state = self.state.write().unwrap();
                state.last_error = Some(e.to_string());
                Err(e)
            }
        }
    }
}

impl Default for ConfigLoader {
    fn default() -> Self {
        Self::new().unwrap()
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::new().unwrap()
    }
}

#[cfg(test)]
#[path = "loader/tests/data_dir_discovery_tests.rs"]
mod data_dir_discovery_tests;

#[cfg(test)]
#[path = "loader/tests/removed_settings_tests.rs"]
mod removed_settings_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{NamedTempFile, TempDir};

    #[test]
    fn test_config_loader_new() {
        let loader = ConfigLoader::new();
        assert!(loader.is_ok());
    }

    #[test]
    fn test_config_source_creation() {
        let source = ConfigSource {
            name: "test".to_string(),
            path: PathBuf::from("test.toml"),
            priority: 10,
            required: false,
            source_type: SourceType::Toml,
        };

        assert_eq!(source.name, "test");
        assert_eq!(source.priority, 10);
        assert!(!source.required);
    }

    #[test]
    fn test_parse_toml() {
        let loader = ConfigLoader::new().unwrap();
        let mut config = Config::default();
        config.station.callsign = "K1ABC".to_string();
        config.station.grid_square = "FN31pr".to_string();
        config.station.power_watts = 100;
        let toml_content = toml::to_string_pretty(&config).unwrap();

        let parsed = loader.parse_toml(&toml_content).unwrap();
        assert_eq!(parsed.station.callsign, "K1ABC");
        assert_eq!(parsed.station.grid_square, "FN31pr");
        assert_eq!(parsed.station.power_watts, 100);
    }

    /// PAN-62 review round 1 (Codex P2): `path_is_json_format` must agree
    /// with `load_from_file`'s own extension-then-content sniffing exactly
    /// -- a write-time format check that disagreed with the load-time
    /// detection could reject a config that actually loaded fine as TOML,
    /// or accept one that actually loaded as JSON.
    #[test]
    fn path_is_json_format_detects_by_extension_first() {
        let dir = TempDir::new().unwrap();
        let json_path = dir.path().join("config.json");
        std::fs::write(&json_path, "station = \"not actually json\"").unwrap();
        assert!(
            path_is_json_format(&json_path),
            ".json extension must win regardless of content"
        );

        let toml_path = dir.path().join("config.toml");
        std::fs::write(&toml_path, "{}").unwrap();
        assert!(
            !path_is_json_format(&toml_path),
            ".toml extension must win regardless of content"
        );
    }

    #[test]
    fn path_is_json_format_sniffs_content_when_extension_is_ambiguous() {
        let dir = TempDir::new().unwrap();
        let json_like = dir.path().join("config");
        std::fs::write(&json_like, "{\"station\": {}}").unwrap();
        assert!(
            path_is_json_format(&json_like),
            "extensionless content starting with '{{' must sniff as JSON"
        );

        let toml_like = dir.path().join("config2");
        std::fs::write(&toml_like, "[station]\ncallsign = \"K1ABC\"").unwrap();
        assert!(
            !path_is_json_format(&toml_like),
            "extensionless content not starting with '{{' must sniff as TOML"
        );
    }

    #[test]
    fn path_is_json_format_treats_a_nonexistent_path_as_toml() {
        let missing = std::path::Path::new("/nonexistent/pancetta-test-config.cfg");
        assert!(
            !path_is_json_format(missing),
            "a not-yet-created config (first run) must default to TOML, matching \
             write_secure_atomic's own TOML default target"
        );
    }

    /// PAN-62 review round 3 (Codex P2): `load_from_file` must detect
    /// format from the CONTENT IT ALREADY READ, not by re-opening the path
    /// a second time -- a second read racing a concurrent atomic file
    /// replace (an editor or config manager swapping in the other
    /// format) could apply the NEW generation's format decision to the
    /// OLD generation's bytes, corrupting a valid startup/hot-reload into
    /// a spurious parse failure. `content_is_json_format` takes the bytes
    /// directly; no I/O, no second read to race.
    #[test]
    fn content_is_json_format_extension_wins_regardless_of_content() {
        assert!(
            content_is_json_format(std::path::Path::new("config.json"), "not actually json"),
            ".json extension must win regardless of content"
        );
        assert!(
            !content_is_json_format(std::path::Path::new("config.toml"), "{}"),
            ".toml extension must win regardless of content"
        );
    }

    #[test]
    fn content_is_json_format_sniffs_the_given_content_when_extension_is_ambiguous() {
        assert!(
            content_is_json_format(std::path::Path::new("config"), "{\"station\": {}}"),
            "content starting with '{{' must sniff as JSON"
        );
        assert!(
            !content_is_json_format(
                std::path::Path::new("config"),
                "[station]\ncallsign = \"K1ABC\""
            ),
            "content not starting with '{{' must sniff as TOML"
        );
    }

    #[test]
    fn docs_psk_reporter_minimal_example_now_parses_with_defaults() {
        // Was `docs_psk_reporter_minimal_example_fails_without_full_fields`
        // -- a regression guard for the bug fixed in #151:
        // PskReporterConfig (and its nested ReporterInfo/PskReporterFilters/
        // GeographicFilters/DistanceFilters) had no per-field #[serde(default)],
        // so a partial table was a hard parse error instead of falling back
        // to defaults. Now that every field carries #[serde(default)],
        // a minimal table (just `enabled`, plus a nonexistent
        // `report_decodes` key -- silently ignored, this crate doesn't use
        // deny_unknown_fields) must parse, with everything else defaulted.
        let loader = ConfigLoader::new().unwrap();
        let toml_content = r#"
[network.psk_reporter]
enabled        = true
report_decodes = true
"#;
        let parsed = loader
            .parse_toml(toml_content)
            .expect("partial [network.psk_reporter] table must now parse");
        let expected = crate::network::PskReporterConfig {
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            parsed.network.psk_reporter.enabled, expected.enabled,
            "the one field present in the table must be honored"
        );
        assert_eq!(
            toml::to_string(&parsed.network.psk_reporter).unwrap(),
            toml::to_string(&expected).unwrap(),
            "every field absent from the table must fall back to PskReporterConfig::default()"
        );
    }

    #[test]
    fn docs_cqdx_minimal_example_parses_with_defaults() {
        // Regression guard for #151's CqdxConfig half of the fix: a partial
        // table (just enabled + token) must parse, with base_url/
        // poll_interval_secs falling back to CqdxConfig::default().
        let loader = ConfigLoader::new().unwrap();
        let toml_content = r#"
[network.cqdx]
enabled = true
token   = "pat_xxx"
"#;
        let parsed = loader
            .parse_toml(toml_content)
            .expect("partial [network.cqdx] table must parse");
        let expected = crate::network::CqdxConfig {
            enabled: true,
            token: Some("pat_xxx".to_string()),
            ..Default::default()
        };
        assert_eq!(
            toml::to_string(&parsed.network.cqdx).unwrap(),
            toml::to_string(&expected).unwrap(),
            "fields absent from the table must fall back to CqdxConfig::default()"
        );
    }

    #[test]
    fn docs_psk_reporter_full_example_parses() {
        // The exact "Customizing PSKReporter" block from CONFIG.md -- must
        // stay parseable and must match PskReporterConfig::default() field
        // for field (asserted below), since the doc claims these ARE the
        // real defaults.
        let loader = ConfigLoader::new().unwrap();
        let toml_content = r#"
[network.psk_reporter]
enabled                  = false
server_url               = "https://pskreporter.info/cgi-bin/pskdata.pl"
upload_interval_seconds  = 300
max_pending_reports      = 2000
batch_size               = 50
include_receives         = true
include_transmits        = true
min_snr_db               = -20.0
max_age_hours            = 24
frequency_accuracy_hz    = 1

[network.psk_reporter.reporter_info]
software_name    = "Pancetta"
software_version = "0.9.6"

[network.psk_reporter.filters]
enabled_modes = ["PSK31", "PSK63", "FT8", "FT4", "JS8"]
enabled_bands = ["40m", "30m", "20m", "17m", "15m", "12m", "10m", "6m"]

[network.psk_reporter.filters.geographic]
include_dxcc = []
exclude_dxcc = []
include_itu_zones = []
exclude_itu_zones = []
include_cq_zones = []
exclude_cq_zones = []

[network.psk_reporter.filters.geographic.distance]
great_circle = true
"#;
        let parsed = loader.parse_toml(toml_content).unwrap();
        // software_version is hardcoded "0.9.6" in the doc (informational
        // only, per the doc's own comment); everything else must match
        // Default::default() exactly, so compare with that field zeroed.
        let mut expected = crate::network::PskReporterConfig::default();
        expected.reporter_info.software_version = "0.9.6".to_string();
        assert_eq!(
            toml::to_string(&parsed.network.psk_reporter).unwrap(),
            toml::to_string(&expected).unwrap(),
            "CONFIG.md's psk_reporter block has drifted from PskReporterConfig::default()"
        );
    }

    #[test]
    fn psk_reporter_max_pending_reports_parses_from_a_partial_table() {
        let loader = ConfigLoader::new().unwrap();
        let parsed = loader
            .parse_toml("[network.psk_reporter]\nenabled = true\nmax_pending_reports = 500\n")
            .unwrap();
        assert_eq!(parsed.network.psk_reporter.max_pending_reports, 500);
        assert_eq!(parsed.network.psk_reporter.upload_interval_seconds, 300);
    }

    #[test]
    fn docs_cqdx_full_example_parses_and_matches_defaults() {
        // The exact [network.cqdx] block from CONFIG.md -- CqdxConfig also
        // has no per-field defaults (see the doc's note), so every field
        // must be present.
        //
        // `token` is the one field that's deliberately NOT byte-identical
        // to CqdxConfig::default() (which is `token: None`): TOML has no
        // way to write `None` for an Option<String>, so the doc shows
        // `token = ""` as a copy-paste-and-fill-in placeholder instead.
        // This is safe because the app's own gating treats them
        // identically -- qso.rs's cqdx-upload-client construction does
        // `cqdx_cfg.token.as_ref().filter(|t| !t.is_empty())`, so
        // `None` and `Some("")` both result in no client being built.
        let loader = ConfigLoader::new().unwrap();
        let toml_content = r#"
[network.cqdx]
enabled             = false
token               = ""
base_url            = "https://cqdx.io"
poll_interval_secs  = 30
"#;
        let parsed = loader.parse_toml(toml_content).unwrap();
        assert_eq!(parsed.network.cqdx.token.as_deref(), Some(""));

        // Every other field must match Default::default() exactly -- do a
        // full struct comparison (not per-field assertions, which is how
        // the previous version of this test missed that `token` doesn't
        // literally match) with `token` normalized to the same
        // representation on both sides first.
        let mut normalized = parsed.network.cqdx.clone();
        normalized.token = None;
        assert_eq!(
            toml::to_string(&normalized).unwrap(),
            toml::to_string(&crate::network::CqdxConfig::default()).unwrap(),
            "CONFIG.md's cqdx block (aside from the documented token placeholder) \
             has drifted from CqdxConfig::default()"
        );
    }

    #[test]
    fn docs_qrz_section_name_is_qrz_xml_not_qrz() {
        // Regression guard for a real bug: CONFIG.md used to document
        // `[network.qrz]`, but the real field/section is `qrz_xml` --
        // `NetworkConfig` has no `qrz` field at all, so `[network.qrz]` is
        // silently ignored as an unrecognized section (warned, not fatal)
        // and QRZ XML lookup never actually gets configured.
        let loader = ConfigLoader::new().unwrap();
        let wrong_section = loader
            .parse_toml(
                r#"
[network.qrz]
enabled  = true
username = "N0CALL"
password = "secret"
"#,
            )
            .unwrap();
        assert!(
            !wrong_section.network.qrz_xml.enabled,
            "a [network.qrz] section must NOT configure qrz_xml -- if this \
             now passes, NetworkConfig gained a real `qrz` field and \
             CONFIG.md's warning about the old wrong section name is stale"
        );

        // The corrected section name from CONFIG.md's example.
        let right_section = loader
            .parse_toml(
                r#"
[network.qrz_xml]
enabled  = true
username = "N0CALL"
password = "secret"
"#,
            )
            .unwrap();
        assert!(right_section.network.qrz_xml.enabled);
        assert_eq!(right_section.network.qrz_xml.username, "N0CALL");
    }

    #[test]
    fn docs_eqsl_example_parses_and_matches_defaults() {
        // The exact [network.eqsl] block from CONFIG.md. EqslConfig's
        // fields all carry #[serde(default)], so this isn't a
        // parse-failure regression guard like psk_reporter/cqdx -- it's a
        // guard against the section name or field names silently
        // typo'ing into an unrecognized-section warning (the same failure
        // class as the old [network.qrz] bug), which a partial-table-
        // tolerant struct wouldn't surface as a parse error.
        let loader = ConfigLoader::new().unwrap();
        let toml_content = r#"
[network.eqsl]
enabled      = false
username     = ""
password     = ""
qth_nickname = ""
"#;
        let parsed = loader.parse_toml(toml_content).unwrap();
        assert!(
            loader.load_warnings().is_empty(),
            "eqsl section name/fields must be recognized, not warned-about"
        );
        assert_eq!(
            toml::to_string(&parsed.network.eqsl).unwrap(),
            toml::to_string(&crate::network::EqslConfig::default()).unwrap(),
            "CONFIG.md's eqsl block has drifted from EqslConfig::default()"
        );
    }

    #[test]
    fn docs_wavelog_example_parses_without_warnings() {
        // PAN-570: the [network.wavelog] example is read from CONFIG.md
        // itself, so the doc and the parser cannot drift.
        const CONFIG_MD: &str =
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/CONFIG.md"));
        let start_marker = "```toml\n[network.wavelog]\nenabled               = true";
        let start = CONFIG_MD
            .find(start_marker)
            .expect("CONFIG.md has the [network.wavelog] example block")
            + "```toml\n".len();
        let len = CONFIG_MD[start..]
            .find("```")
            .expect("the example block is closed");
        let block = &CONFIG_MD[start..start + len];

        let loader = ConfigLoader::new().unwrap();
        let toml_content =
            format!("[station]\ncallsign = \"W1AW\"\ngrid_square = \"FN31\"\n\n{block}");
        let parsed = loader.parse_toml(&toml_content).unwrap();
        assert!(
            loader.load_warnings().is_empty(),
            "wavelog section name/fields must be recognized, not warned-about: {:?}",
            loader.load_warnings()
        );
        let wavelog = &parsed.network.wavelog;
        assert!(wavelog.enabled);
        assert_eq!(wavelog.station_profile_id, 1);
        assert!(wavelog.allow_private_targets);
        parsed
            .validate()
            .expect("the CONFIG.md wavelog example validates");
    }

    #[test]
    fn test_unknown_top_level_section_warns() {
        let loader = ConfigLoader::new().unwrap();
        // The exact ghost sections CONFIG.md used to document.
        let toml_content = r#"
[autonomous_operator]
enabled = true

[priority_weights]
snr = 0.05

[station]
callsign = "N0CALL"
"#;
        let parsed = loader.parse_toml(toml_content);
        assert!(parsed.is_ok(), "unknown keys must stay non-fatal");
        let warnings = loader.load_warnings();
        assert_eq!(
            warnings.len(),
            2,
            "one warning per unknown section: {warnings:?}"
        );
        assert!(warnings.iter().any(|w| w.contains("autonomous_operator")));
        assert!(warnings.iter().any(|w| w.contains("priority_weights")));
    }

    #[test]
    fn optional_contest_section_is_known_even_when_disabled() {
        let loader = ConfigLoader::new().unwrap();
        let config = loader.parse_toml("[contest]\nenabled = false\n").unwrap();
        assert!(!config.contest.unwrap().enabled);
        assert!(loader.load_warnings().is_empty());
    }

    #[test]
    fn test_known_top_level_sections_do_not_warn() {
        let loader = ConfigLoader::new().unwrap();
        // `[station]` covers "known section, partial fields parse fine";
        // `[duplicate_checking]` covers "the Task 5 addition is recognized
        // as a known section" (spelled out in full from before PAN-90 made
        // every table accept a partial table).
        let toml_content = r#"
[station]
callsign = "N0CALL"

[duplicate_checking]
enabled = true
time_window_hours = 24
check_frequency = true
"#;
        loader.parse_toml(toml_content).unwrap();
        assert!(loader.load_warnings().is_empty());
    }

    #[test]
    fn test_parse_json() {
        let loader = ConfigLoader::new().unwrap();
        let mut config = Config::default();
        config.station.callsign = "K1ABC".to_string();
        config.station.grid_square = "FN31pr".to_string();
        config.station.power_watts = 100;
        let json_content = serde_json::to_string_pretty(&config).unwrap();

        let parsed = loader.parse_json(&json_content).unwrap();
        assert_eq!(parsed.station.callsign, "K1ABC");
        assert_eq!(parsed.station.grid_square, "FN31pr");
        assert_eq!(parsed.station.power_watts, 100);
    }

    #[test]
    fn test_load_from_file() {
        let loader = ConfigLoader::new().unwrap();

        // Create temporary config file with a complete valid config
        let mut config = Config::default();
        config.station.callsign = "K1TEST".to_string();
        config.station.grid_square = "FN42aa".to_string();
        config.station.power_watts = 50;
        let toml_content = toml::to_string_pretty(&config).unwrap();

        let mut temp_file = NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut temp_file, toml_content.as_bytes()).unwrap();

        let loaded = loader.load_from_file(temp_file.path()).unwrap();
        assert_eq!(loaded.station.callsign, "K1TEST");
        assert_eq!(loaded.station.grid_square, "FN42aa");
        assert_eq!(loaded.station.power_watts, 50);
    }

    #[test]
    fn test_config_manager() {
        let manager = ConfigManager::new().unwrap();
        let state = manager.get_state();
        assert!(!state.watching);
        assert_eq!(state.reload_count, 0);
    }

    /// The intentionally-inactive sources (command-line — handled in main.rs;
    /// environment — when no PANCETTA_* vars are set) must be skipped QUIETLY.
    /// They previously returned `Validation` and tripped the loader's
    /// "failed to parse — using defaults" warning, which surfaced to the
    /// console + TUI on every launch as a spurious `command_line` error.
    #[test]
    fn skipped_sources_do_not_raise_parse_warnings() {
        let loader = ConfigLoader::new().unwrap();
        // load() may Ok (defaults validate) or surface real file warnings, but
        // it must never warn about the intentionally-skipped sources.
        let _ = loader.load();
        let warnings = loader.load_warnings();
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("command_line") || w.contains("environment")),
            "intentional source skips must not surface as parse warnings: {warnings:?}"
        );
    }

    /// `SourceSkipped` is distinct from a real parse/validation failure so the
    /// loader can branch on it.
    #[test]
    fn source_skipped_is_not_file_not_found_or_validation() {
        let skipped = ConfigError::SourceSkipped("x".into());
        assert!(matches!(skipped, ConfigError::SourceSkipped(_)));
        assert!(!matches!(skipped, ConfigError::Validation(_)));
    }

    #[test]
    fn test_source_priority_sorting() {
        let mut loader = ConfigLoader::new().unwrap();

        // Add sources with different priorities
        loader.add_source(ConfigSource {
            name: "low".to_string(),
            path: PathBuf::from("low.toml"),
            priority: 1,
            required: false,
            source_type: SourceType::Toml,
        });

        loader.add_source(ConfigSource {
            name: "high".to_string(),
            path: PathBuf::from("high.toml"),
            priority: 10,
            required: false,
            source_type: SourceType::Toml,
        });

        loader.add_source(ConfigSource {
            name: "medium".to_string(),
            path: PathBuf::from("medium.toml"),
            priority: 5,
            required: false,
            source_type: SourceType::Toml,
        });

        // Verify sources are sorted by priority (highest first)
        assert_eq!(loader.sources[0].name, "high");
        assert_eq!(loader.sources[1].name, "medium");
        assert_eq!(loader.sources[2].name, "low");
    }

    /// PAN-63 regression: `load()` merges sources lowest-to-highest
    /// priority. If a lower-priority source has bookmarks and the
    /// higher-priority source explicitly saved an empty list (exactly what
    /// the TUI writes to the user's config on "delete last bookmark"), the
    /// merged result must show zero bookmarks -- not silently revive the
    /// lower-priority source's list.
    #[test]
    fn load_merges_explicit_empty_bookmarks_over_lower_priority_source() {
        let dir = TempDir::new().unwrap();
        let low_path = dir.path().join("low.toml");
        let high_path = dir.path().join("high.toml");
        std::fs::write(
            &low_path,
            r#"
[[rig.bookmarks]]
name = "FromLowPrioritySource"
model = "FTdx10"
port = "/dev/ttyUSB0"
baud_rate = 38400
ptt_method = "none"
"#,
        )
        .unwrap();
        std::fs::write(
            &high_path,
            r#"
[rig]
bookmarks = []
"#,
        )
        .unwrap();

        let mut loader = ConfigLoader::new().unwrap();
        loader.add_source(ConfigSource {
            name: "low".to_string(),
            path: low_path,
            priority: 1,
            required: true,
            source_type: SourceType::Toml,
        });
        loader.add_source(ConfigSource {
            name: "high".to_string(),
            path: high_path,
            priority: 10,
            required: true,
            source_type: SourceType::Toml,
        });

        let config = loader.load().unwrap();
        assert!(
            config.rig.effective_bookmarks().is_empty(),
            "the higher-priority source's explicit empty bookmarks list must \
             win over the lower-priority source's saved bookmark, got: {:?}",
            config.rig.effective_bookmarks()
        );
    }

    #[test]
    fn test_shell_expansion() {
        let loader = ConfigLoader::new().unwrap();

        // Start with a valid default config and verify that parse_toml
        // successfully processes path expansion on the TOML content.
        // Note: parse_toml uses tilde-only (`~`) expansion via
        // `shellexpand::tilde`, which operates on the raw TOML text. It
        // expands ONLY a `~` at the very start of the input (never `$VAR`
        // env references — see security fix I-7), so `~` inside quoted
        // string values is left untouched.
        let mut config = Config::default();
        config.audio.recording.directory = "~/Documents/Recordings".to_string();
        let toml_content = toml::to_string_pretty(&config).unwrap();

        let parsed = loader.parse_toml(&toml_content);
        assert!(parsed.is_ok(), "parse_toml failed: {:?}", parsed.err());

        // Verify parse_toml ran path expansion without errors and
        // produced a valid config.
        let parsed = parsed.unwrap();
        assert_eq!(parsed.station.callsign, config.station.callsign);
    }

    #[test]
    fn test_no_env_var_expansion_in_config_values() {
        // Security fix I-7: `$VAR` env references in config values must be
        // passed through LITERALLY and never expanded (the old
        // `shellexpand::full` would have substituted the env value,
        // leaking secrets into the parsed config and downstream logs).
        let loader = ConfigLoader::new().unwrap();

        // Set a distinctive env var that, if expanded, would corrupt the
        // value (and in the real leak, would inject a secret).
        let var_name = "PANCETTA_I7_TEST_SECRET";
        std::env::set_var(var_name, "leaked-secret-value");

        let mut config = Config::default();
        // A config value that textually references the env var.
        config.audio.recording.directory = format!("/recordings/${}", var_name);
        let toml_content = toml::to_string_pretty(&config).unwrap();

        let parsed = loader
            .parse_toml(&toml_content)
            .expect("parse_toml should succeed");

        // The `$VAR` reference must survive verbatim — NOT be expanded to
        // the env value.
        assert_eq!(
            parsed.audio.recording.directory,
            format!("/recordings/${}", var_name),
            "$VAR in config value must be passed through literally (no env-var expansion)"
        );
        assert!(
            !parsed
                .audio
                .recording
                .directory
                .contains("leaked-secret-value"),
            "env-var value leaked into parsed config — secret-leak regression"
        );

        std::env::remove_var(var_name);
    }

    #[test]
    fn test_leading_tilde_still_expands() {
        // The legitimate use case (the original intent of the call) — a
        // leading `~` in the raw input expands to the home directory.
        let loader = ConfigLoader::new().unwrap();
        let home = dirs::home_dir().expect("home dir available in test env");

        // `shellexpand::tilde` only expands a `~` at the very start of the
        // input, so build a raw document that begins with `~`.
        let raw = format!(
            "~/.pancetta\n{}",
            toml::to_string_pretty(&Config::default()).unwrap()
        );
        let expanded = shellexpand::tilde(&raw);
        assert!(
            expanded.starts_with(&home.to_string_lossy().to_string()),
            "leading ~ should expand to home dir, got: {}",
            &expanded[..expanded.len().min(80)]
        );

        // Sanity: parse_toml on a normal default config still succeeds.
        let toml_content = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(loader.parse_toml(&toml_content).is_ok());
    }

    #[test]
    fn test_config_caching() {
        let loader = ConfigLoader::new().unwrap();

        // Create temporary config file with a complete valid config
        let mut config = Config::default();
        config.station.callsign = "K1CACHE".to_string();
        let toml_content = toml::to_string_pretty(&config).unwrap();

        let mut temp_file = NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut temp_file, toml_content.as_bytes()).unwrap();

        // First load should cache the result
        let config1 = loader.load_from_file(temp_file.path()).unwrap();
        assert_eq!(config1.station.callsign, "K1CACHE");

        // Second load should use cache (verify by checking cache)
        let cache_result = loader.get_cached_config(temp_file.path()).unwrap();
        assert!(cache_result.is_some());

        let config2 = loader.load_from_file(temp_file.path()).unwrap();
        assert_eq!(config2.station.callsign, "K1CACHE");
    }

    #[test]
    fn test_is_config_file() {
        assert!(ConfigLoader::is_config_file(&PathBuf::from("config.toml")));
        assert!(ConfigLoader::is_config_file(&PathBuf::from(
            "settings.json"
        )));
        assert!(!ConfigLoader::is_config_file(&PathBuf::from("readme.txt")));
        assert!(!ConfigLoader::is_config_file(&PathBuf::from("script.sh")));
    }

    // ---- PAN-90: unknown keys at any depth are warned ----

    #[test]
    fn unknown_nested_key_warns() {
        let loader = ConfigLoader::new().unwrap();
        let parsed = loader.parse_toml("[network.wsjtx_udp]\nenable = true\n");
        assert!(parsed.is_ok(), "unknown keys must stay non-fatal");
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`enable`"), "{warnings:?}");
        assert!(warnings[0].contains("[network.wsjtx_udp]"), "{warnings:?}");
    }

    #[test]
    fn unknown_nested_key_in_json_warns() {
        let loader = ConfigLoader::new().unwrap();
        let parsed = loader.parse_json(r#"{"network":{"wsjtx_udp":{"enable":true}}}"#);
        assert!(parsed.is_ok(), "unknown keys must stay non-fatal");
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`enable`"), "{warnings:?}");
        assert!(warnings[0].contains("[network.wsjtx_udp]"), "{warnings:?}");

        let clean = ConfigLoader::new().unwrap();
        let full = serde_json::to_string(&Config::default()).unwrap();
        clean.parse_json(&full).unwrap();
        assert!(
            clean.load_warnings().is_empty(),
            "{:?}",
            clean.load_warnings()
        );
    }

    #[test]
    fn unknown_key_in_deep_table_warns() {
        let loader = ConfigLoader::new().unwrap();
        loader
            .parse_toml("[autonomous.priorities]\nneeded_dxc = 0.5\n")
            .unwrap();
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`needed_dxc`"), "{warnings:?}");
        assert!(
            warnings[0].contains("[autonomous.priorities]"),
            "{warnings:?}"
        );
    }

    #[test]
    fn unknown_key_inside_array_of_tables_warns() {
        let loader = ConfigLoader::new().unwrap();
        loader
            .parse_toml(
                r#"
[[network.dx_cluster.servers]]
name = "Primary"
hostname = "cluster.example"
port = 7300
server_type = "dx_spider"
auth_required = false
priority = 1
gainn = 2.0
"#,
            )
            .unwrap();
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`gainn`"), "{warnings:?}");
        assert!(
            warnings[0].contains("network.dx_cluster.servers[0]"),
            "{warnings:?}"
        );
    }

    #[test]
    fn obsolete_nested_section_warns() {
        let loader = ConfigLoader::new().unwrap();
        loader
            .parse_toml("[network.qrz]\nenabled = true\n")
            .unwrap();
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("`qrz`"), "{warnings:?}");
        assert!(warnings[0].contains("[network]"), "{warnings:?}");
    }

    const LEGACY_SECTIONS: &[&str] = &[
        "network.wspr",
        "network.web_api",
        "network.proxy",
        "network.tls",
        "network.rate_limiting",
        "network.dx_cluster.alerts",
        "ui.keyboard",
        "ui.accessibility.sound_feedback",
    ];

    const LEGACY_CONFIG: &str = r#"
[station]
callsign = "W1AW"
grid_square = "FN31"
[network.wspr]
enabled = true
database_url = "https://example.com/wspr"
[network.wspr.filtering]
min_snr = -30
[network.web_api]
enabled = true
port = 8080
[network.web_api.authentication]
required = true
[network.proxy]
enabled = true
server = "localhost"
port = 8080
[network.tls]
verify_certificates = true
min_version = "tls12"
[network.rate_limiting]
enabled = true
[network.rate_limiting.global]
requests_per_minute = 60
[network.dx_cluster.alerts]
visual_alerts = true
audio_alerts = false
[network.dx_cluster.alerts.sounds]
volume = 0.5
[ui.keyboard]
show_hints = true
[ui.keyboard.shortcuts.custom]
keys = "Ctrl+M"
action = "app.custom"
description = "Custom shortcut"
context = "global"
enabled = true
[ui.accessibility.sound_feedback]
enabled = true
volume = 0.5
"#;

    fn assert_removed_warnings(loader: &ConfigLoader, config: &Config) {
        config.validate().unwrap();
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), LEGACY_SECTIONS.len(), "{warnings:?}");
        for section in LEGACY_SECTIONS {
            let expected = format!("The [{section}] section no longer exists and has no effect. Remove this section from your config.");
            assert_eq!(
                warnings.iter().filter(|w| **w == expected).count(),
                1,
                "{warnings:?}"
            );
        }
    }

    #[test]
    fn removed_sections_toml_loads_with_one_warning_each() {
        let loader = ConfigLoader::new().unwrap();
        let config = loader.parse_toml(LEGACY_CONFIG).unwrap();
        assert_removed_warnings(&loader, &config);
    }

    #[test]
    fn removed_sections_json_loads_with_one_warning_each() {
        let raw: toml::Table = LEGACY_CONFIG.parse().unwrap();
        let loader = ConfigLoader::new().unwrap();
        let config = loader
            .parse_json(&serde_json::to_string(&raw).unwrap())
            .unwrap();
        assert_removed_warnings(&loader, &config);
    }

    #[test]
    fn removed_audio_agc_and_wspr_warn_independently() {
        let loader = ConfigLoader::new().unwrap();
        let config = loader.parse_toml("[station]\ncallsign = \"W1AW\"\ngrid_square = \"FN31\"\n[audio.agc]\nenabled = true\n[network.wspr]\nenabled = true\n").unwrap();
        config.validate().unwrap();
        let warnings = loader.load_warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().any(|w| w == REMOVED_AGC_WARNING));
        assert!(warnings
            .iter()
            .any(|w| w.contains("[network.wspr] section no longer exists")));
    }

    #[test]
    fn absent_removed_sections_have_no_warning() {
        for json in [false, true] {
            let loader = ConfigLoader::new().unwrap();
            if json {
                loader.parse_json("{}").unwrap();
            } else {
                loader.parse_toml("").unwrap();
            }
            assert!(loader.load_warnings().is_empty());
        }
    }

    #[test]
    fn serialized_config_has_no_removed_sections() {
        for text in [
            Config::defaults_toml(),
            toml::to_string(&Config::default()).unwrap(),
        ] {
            for section in LEGACY_SECTIONS {
                assert!(!text.contains(&format!("[{section}]")), "{section}");
            }
        }
    }

    const REMOVED_AGC_WARNING: &str = "The [audio.agc] automatic-gain setting no longer exists and has no effect. Remove this section from your config.";

    #[test]
    fn removed_audio_agc_toml_loads_with_one_warning() {
        for agc in [
            "enabled = true\nmode = \"fast\"\ntarget_level_db = -20.0\nmax_gain_db = 30.0\nattack_time_ms = 1.0\ndecay_time_ms = 500.0\nhang_time_ms = 200.0\nthreshold_db = -60.0",
            "enabled = false\nmode = \"obsolete-mode\"\nmax_gain_db = -999.0",
        ] {
            let loader = ConfigLoader::new().unwrap();
            let config = loader.parse_toml(&format!(
                "[station]\ncallsign = \"W1AW\"\ngrid_square = \"FN31\"\n[audio.levels]\ninput_gain_db = 3.0\n[audio.agc]\n{agc}\n"
            )).unwrap();
            config.validate().unwrap();
            assert_eq!(loader.load_warnings(), vec![REMOVED_AGC_WARNING]);
            assert_eq!(config.audio.levels.input_gain_db, 3.0);
            assert!(serde_json::to_value(&config).unwrap()["audio"].get("agc").is_none());
            assert!(!toml::to_string(&config).unwrap().contains("[audio.agc]"));
        }
    }

    #[test]
    fn removed_audio_agc_json_loads_with_one_warning() {
        let loader = ConfigLoader::new().unwrap();
        let config = loader
            .parse_json(
                r#"{
            "station": {"callsign": "W1AW", "grid_square": "FN31"},
            "audio": {
                "levels": {"input_gain_db": 3.0},
                "agc": {"enabled": true, "mode": "obsolete-mode", "max_gain_db": -999.0}
            }
        }"#,
            )
            .unwrap();
        config.validate().unwrap();
        assert_eq!(loader.load_warnings(), vec![REMOVED_AGC_WARNING]);
        assert_eq!(config.audio.levels.input_gain_db, 3.0);
        assert!(serde_json::to_value(&config).unwrap()["audio"]
            .get("agc")
            .is_none());
    }

    #[test]
    fn absent_audio_agc_has_no_warning() {
        for json in [false, true] {
            let loader = ConfigLoader::new().unwrap();
            if json {
                loader.parse_json("{}").unwrap();
            } else {
                loader.parse_toml("").unwrap();
            }
            assert!(loader.load_warnings().is_empty());
        }
    }

    #[test]
    fn defaults_toml_has_no_unknown_keys() {
        let (_, warnings) = Config::load_from_file_with_warnings(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/defaults.toml"
        ))
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn generated_config_with_metadata_has_no_unknown_keys() {
        let loader = ConfigLoader::new().unwrap();
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(text.contains("[metadata]"));
        loader.parse_toml(&text).unwrap();
        let warnings = loader.load_warnings();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn map_valued_keys_are_not_unknown() {
        let loader = ConfigLoader::new().unwrap();
        let parsed = loader
            .parse_toml(
                r#"
[network.custom_services.my_custom]
name = "custom"
url = "https://example.com"
service_type = "custom"
headers = {}
parameters = {}
enabled = true
"#,
            )
            .unwrap();
        assert!(parsed.network.custom_services.contains_key("my_custom"));
        let warnings = loader.load_warnings();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    // ---- PAN-90: a discovered config file that fails to load is fatal ----

    fn loader_over(dir: &Path) -> ConfigLoader {
        ConfigLoader::with_search_paths(vec![dir.to_path_buf()]).unwrap()
    }

    #[test]
    fn pan120_discovered_unattended_policy_reaches_effective_config() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(
            &path,
            "[autonomous]\nunattended_policy = \"respond_only\"\n",
        )
        .unwrap();
        let loader = loader_over(dir.path());
        let config = loader.load().unwrap();
        assert_eq!(
            config.autonomous.unattended_policy,
            crate::UnattendedPolicy::RespondOnly
        );
        assert_eq!(loader.loaded_files(), vec![path]);
        assert!(
            loader.load_warnings().is_empty(),
            "{:?}",
            loader.load_warnings()
        );
    }

    #[test]
    fn pan120_discovered_invalid_unattended_policy_is_fatal() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[autonomous]\nunattended_policy = \"answer_cq\"\n").unwrap();
        match loader_over(dir.path()).load() {
            Err(ConfigError::FileLoad {
                path: loaded_path,
                reason,
            }) => {
                assert_eq!(loaded_path, path);
                let error = reason.to_string();
                for expected in ["answer_cq", "off", "respond_only"] {
                    assert!(error.contains(expected), "{error}");
                }
            }
            other => panic!("expected FileLoad, got {other:?}"),
        }
    }

    #[test]
    fn discovered_file_with_syntax_error_is_fatal() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[station\n").unwrap();
        match loader_over(dir.path()).load() {
            Err(ConfigError::FileLoad { path: p, .. }) => assert_eq!(p, path),
            other => panic!("expected FileLoad, got {other:?}"),
        }
    }

    #[test]
    fn discovered_file_with_type_error_is_fatal() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[autonomous]\nenabled = \"yes\"\n").unwrap();
        assert!(matches!(
            loader_over(dir.path()).load(),
            Err(ConfigError::FileLoad { .. })
        ));
    }

    #[test]
    fn discovered_partial_recipe_loads() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[autonomous]\nenabled = true\n").unwrap();
        let loader = loader_over(dir.path());
        let config = loader.load().unwrap();
        assert!(config.autonomous.enabled);
        assert_eq!(loader.loaded_files(), vec![path]);
        assert!(
            loader.load_warnings().is_empty(),
            "{:?}",
            loader.load_warnings()
        );
    }

    #[test]
    fn no_discovered_file_loads_defaults() {
        let dir = TempDir::new().unwrap();
        let loader = loader_over(dir.path());
        let config = loader.load().unwrap();
        assert_eq!(config.station.callsign, Config::default().station.callsign);
        assert!(loader.loaded_files().is_empty());
        assert_eq!(loader.search_paths(), &[dir.path().to_path_buf()]);
    }

    #[test]
    fn non_file_source_failure_stays_non_fatal() {
        let mut loader = ConfigLoader::new().unwrap();
        loader.add_source(ConfigSource {
            name: "remote".to_string(),
            path: PathBuf::from("remote"),
            priority: 1,
            required: false,
            source_type: SourceType::Remote("ftp://x".to_string()),
        });
        assert!(loader.load().is_ok());
        let warnings = loader.load_warnings();
        assert!(
            warnings.iter().any(|w| w.contains("failed to parse")),
            "{warnings:?}"
        );
    }

    #[test]
    fn dedup_search_paths_keeps_last_occurrence() {
        let (a, b, c) = (
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        );
        assert_eq!(
            dedup_keep_last(vec![a.clone(), b.clone(), a.clone(), c.clone()]),
            vec![b, a, c]
        );
    }

    #[test]
    fn file_load_error_names_the_path() {
        let e = ConfigError::FileLoad {
            path: PathBuf::from("/home/op/.pancetta/pancetta.toml"),
            reason: Box::new(ConfigError::Validation("boom".into())),
        };
        assert!(
            e.to_string()
                .starts_with("config file /home/op/.pancetta/pancetta.toml failed to load:"),
            "{e}"
        );
    }

    #[test]
    fn missing_required_source_is_still_an_error() {
        let mut loader = ConfigLoader::with_search_paths(vec![]).unwrap();
        loader.add_source(ConfigSource {
            name: "required".to_string(),
            path: PathBuf::from("/nonexistent/pancetta-required.toml"),
            priority: 1,
            required: true,
            source_type: SourceType::Toml,
        });
        assert!(matches!(loader.load(), Err(ConfigError::FileNotFound(_))));
    }
}
