//! Audio configuration module
//!
//! This module handles audio device selection, sample rates, buffer sizes,
//! and audio processing parameters for real-time amateur radio applications.

use crate::{ConfigError, ConfigResult, ConfigSection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The `[audio] sample_rate` values the receiver can use, in Hz.
///
/// The receive path does not resample. It reaches FT8's 12000 Hz by dividing
/// the capture rate by a whole number (4, 8 or 16), so the rate must be a whole
/// multiple of 12000 Hz. `AudioConfig::validate_section` accepts exactly these
/// rates, and every one of them passes the coordinator's
/// `dsp_supports_input_rate` guard (PAN-619).
pub const SUPPORTED_SAMPLE_RATES: [u32; 3] = [48_000, 96_000, 192_000];

/// The one operator sentence for an `[audio] sample_rate` the receiver cannot
/// use. Config validation, `pancetta doctor`, the receive worker and the
/// `--replay` fail-fast all print it (PAN-619).
pub fn unsupported_sample_rate_message(rate: u32) -> String {
    format!(
        "[audio] sample_rate = {rate} is not supported. The receiver needs a whole multiple \
         of 12000 Hz: use 48000 (the default), 96000 or 192000."
    )
}

/// Audio system configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
// Container-level serde default: omitted fields in a partial [audio] section
// fall back to defaults instead of failing to deserialize (which would revert
// the whole config). Lets an [audio]-only device-picker file load cleanly.
#[serde(default)]
pub struct AudioConfig {
    /// Input audio device name or ID
    pub input_device: String,

    /// Output audio device name or ID
    pub output_device: String,

    /// Capture sample rate in Hz: one of [`SUPPORTED_SAMPLE_RATES`].
    pub sample_rate: u32,

    /// Buffer size in samples (affects latency)
    pub buffer_size: u32,

    /// Number of input channels
    pub input_channels: u8,

    /// Number of output channels
    pub output_channels: u8,

    /// Enable the unity-gain FIR anti-alias filter for 48 kHz to 12 kHz
    /// receive decimation. Set false to use the original subsampler.
    /// Restart required. Other supported input rates retain their existing
    /// path. The shipped default is false until station recordings show a
    /// strictly larger merged decode count with the filter.
    pub decimation_antialias_filter: bool,

    /// Audio processing chain configuration
    pub processing: AudioProcessingConfig,

    /// Noise reduction settings
    pub noise_reduction: NoiseReductionConfig,

    /// Audio routing configuration
    pub routing: AudioRoutingConfig,

    /// Recording settings
    pub recording: RecordingConfig,

    /// Monitoring and level settings
    pub levels: AudioLevelsConfig,

    /// Per-band automatic TX audio drive policy.
    pub auto_drive: AutoDriveConfig,

    /// Custom audio device parameters
    #[serde(default)]
    pub device_parameters: HashMap<String, String>,
}

/// Audio processing chain configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioProcessingConfig {
    /// Enable/disable audio processing
    pub enabled: bool,

    /// Bandwidth filter settings
    pub bandwidth: BandwidthConfig,

    /// Audio compression settings
    pub compression: CompressionConfig,

    /// Equalizer settings
    pub equalizer: EqualizerConfig,
}

/// Bandwidth filter configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BandwidthConfig {
    /// Enable bandwidth filtering
    pub enabled: bool,

    /// Filter type (butterworth, chebyshev, etc.)
    pub filter_type: String,

    /// Filter order
    pub order: u8,
}

/// Audio compression configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CompressionConfig {
    /// Enable audio compression
    pub enabled: bool,

    /// Compression ratio (e.g., 4.0 for 4:1)
    pub ratio: f32,

    /// Threshold in dB
    pub threshold_db: f32,
}

/// Equalizer configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EqualizerConfig {
    /// Enable equalizer
    pub enabled: bool,

    /// EQ bands configuration
    pub bands: Vec<EqBand>,
}

/// Individual equalizer band
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EqBand {
    /// Center frequency in Hz
    pub frequency: f32,

    /// Gain in dB
    pub gain_db: f32,

    /// Q factor (bandwidth)
    pub q_factor: f32,

    /// Band type (peak, shelf, etc.)
    pub band_type: EqBandType,
}

/// Equalizer band types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EqBandType {
    /// Peaking/bell filter
    Peak,

    /// Low shelf filter
    LowShelf,

    /// High shelf filter
    HighShelf,

    /// Low pass filter
    LowPass,

    /// High pass filter
    HighPass,

    /// Notch filter
    Notch,
}

/// Noise reduction configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NoiseReductionConfig {
    /// Enable noise reduction
    pub enabled: bool,

    /// Noise reduction algorithm
    pub algorithm: NoiseReductionAlgorithm,

    /// Spectral subtraction parameters
    pub spectral_subtraction: SpectralSubtractionConfig,
}

/// Noise reduction algorithms
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseReductionAlgorithm {
    /// Simple noise gate
    NoiseGate,

    /// Spectral subtraction
    SpectralSubtraction,

    /// Wiener filtering
    WienerFilter,

    /// Adaptive noise reduction
    Adaptive,

    /// Multi-band noise reduction
    MultiBand,
}

/// Spectral subtraction configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpectralSubtractionConfig {
    /// Over-subtraction factor
    pub alpha: f32,

    /// Spectral floor factor
    pub beta: f32,

    /// Frame size for FFT
    pub frame_size: u32,
}

/// Audio routing configuration
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioRoutingConfig {
    /// Monitor routing
    pub monitor_routing: MonitorConfig,

    /// Sidetone configuration
    pub sidetone: SidetoneConfig,
}

/// Audio routing definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioRoute {
    /// Source channel/device
    pub source: String,

    /// Destination channel/device
    pub destination: String,

    /// Gain in dB
    pub gain_db: f32,

    /// Enable/disable this route
    pub enabled: bool,
}

/// Monitor configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    /// Enable monitoring
    pub enabled: bool,

    /// Monitor level (0.0 to 1.0)
    pub level: f32,

    /// Monitor source
    pub source: MonitorSource,

    /// Monitor destination
    pub destination: String,
}

/// Monitor source options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MonitorSource {
    /// Monitor input signal
    Input,

    /// Monitor processed signal
    Processed,

    /// Monitor output signal
    Output,

    /// Monitor transmit signal
    Transmit,
}

/// Sidetone configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SidetoneConfig {
    /// Enable sidetone
    pub enabled: bool,

    /// Sidetone frequency in Hz
    pub frequency: f32,

    /// Sidetone level (0.0 to 1.0)
    pub level: f32,

    /// Sidetone shape (sine, square, etc.)
    pub shape: SidetoneShape,
}

/// Sidetone waveform shapes
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidetoneShape {
    /// Pure sine wave
    Sine,

    /// Square wave
    Square,

    /// Sawtooth wave
    Sawtooth,

    /// Triangle wave
    Triangle,
}

/// Audio recording configuration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingConfig {
    /// Write every live decode window to `directory` as a 12 kHz mono WAV
    /// (10 GB cap, oldest evicted first). Off by default; `--replay` and
    /// `--no-audio` runs never record, whatever this says (PAN-125).
    pub auto_record: bool,

    /// Minutes of raw 48 kHz capture after each start (PAN-393): one WAV per
    /// FT8 slot of the undecimated capture stream, into `raw48/` inside
    /// `directory`. 0 (the default) is off. Read only when `auto_record` is
    /// on, the run has live audio and `[audio] sample_rate` is 48000.
    pub raw_capture_minutes: u32,

    /// Where recordings go; created if missing. A leading `~` is expanded
    /// by pancetta itself (the loader never expands values); `~user` is not.
    /// Omitted or empty means `<data-dir>/recordings`.
    pub directory: String,
}

/// Audio levels and metering configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioLevelsConfig {
    /// Input level adjustment in dB
    pub input_gain_db: f32,

    /// Output level adjustment in dB
    pub output_gain_db: f32,

    /// Lowest selectable TX audio drive.
    pub output_gain_floor_db: f32,

    /// Highest selectable TX audio drive in dB, relative to the 0.5 baseline.
    pub output_gain_ceiling_db: f32,
}

/// Automatic TX drive policy. Values are applied at startup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoDriveConfig {
    pub enabled: bool,
    pub alc_onset: f32,
    pub step_up_db: f32,
    pub step_down_db: f32,
    pub start_db: f32,
}

impl Default for AutoDriveConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            alc_onset: 0.10,
            step_up_db: 0.5,
            step_down_db: 2.0,
            start_db: -6.0,
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            input_device: "default".to_string(),
            output_device: "default".to_string(),
            sample_rate: 48000,
            buffer_size: 512,
            input_channels: 2,
            output_channels: 2,
            decimation_antialias_filter: false,
            processing: AudioProcessingConfig::default(),
            noise_reduction: NoiseReductionConfig::default(),
            routing: AudioRoutingConfig::default(),
            recording: RecordingConfig::default(),
            levels: AudioLevelsConfig::default(),
            auto_drive: AutoDriveConfig::default(),
            device_parameters: HashMap::new(),
        }
    }
}

impl Default for AudioProcessingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bandwidth: BandwidthConfig::default(),
            compression: CompressionConfig::default(),
            equalizer: EqualizerConfig::default(),
        }
    }
}

impl Default for BandwidthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            filter_type: "butterworth".to_string(),
            order: 6,
        }
    }
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ratio: 3.0,
            threshold_db: -20.0,
        }
    }
}

impl Default for EqualizerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bands: vec![
                EqBand {
                    frequency: 300.0,
                    gain_db: 0.0,
                    q_factor: 1.0,
                    band_type: EqBandType::HighPass,
                },
                EqBand {
                    frequency: 3000.0,
                    gain_db: 0.0,
                    q_factor: 1.0,
                    band_type: EqBandType::LowPass,
                },
            ],
        }
    }
}

impl Default for NoiseReductionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            algorithm: NoiseReductionAlgorithm::NoiseGate,
            spectral_subtraction: SpectralSubtractionConfig::default(),
        }
    }
}

impl Default for SpectralSubtractionConfig {
    fn default() -> Self {
        Self {
            alpha: 2.0,
            beta: 0.01,
            frame_size: 1024,
        }
    }
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            level: 0.5,
            source: MonitorSource::Processed,
            destination: "default".to_string(),
        }
    }
}

impl Default for SidetoneConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            frequency: 600.0,
            level: 0.3,
            shape: SidetoneShape::Sine,
        }
    }
}

impl Default for AudioLevelsConfig {
    fn default() -> Self {
        Self {
            input_gain_db: 0.0,
            output_gain_db: 0.0,
            output_gain_floor_db: -20.0,
            output_gain_ceiling_db: 0.0,
        }
    }
}

impl ConfigSection for AudioConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        if !self.levels.output_gain_ceiling_db.is_finite()
            || !(-20.0..=5.0).contains(&self.levels.output_gain_ceiling_db)
        {
            return Err(ConfigError::InvalidValue {
                field: "audio.levels.output_gain_ceiling_db".into(),
                value: self.levels.output_gain_ceiling_db.to_string(),
            });
        }
        if !self.levels.output_gain_floor_db.is_finite()
            || !(-20.0..=self.levels.output_gain_ceiling_db)
                .contains(&self.levels.output_gain_floor_db)
        {
            return Err(ConfigError::InvalidValue {
                field: "audio.levels.output_gain_floor_db".into(),
                value: self.levels.output_gain_floor_db.to_string(),
            });
        }
        if !self.levels.output_gain_db.is_finite() {
            return Err(ConfigError::InvalidValue {
                field: "audio.levels.output_gain_db".into(),
                value: self.levels.output_gain_db.to_string(),
            });
        }
        for (field, value) in [
            ("audio.auto_drive.alc_onset", self.auto_drive.alc_onset),
            ("audio.auto_drive.step_up_db", self.auto_drive.step_up_db),
            (
                "audio.auto_drive.step_down_db",
                self.auto_drive.step_down_db,
            ),
            ("audio.auto_drive.start_db", self.auto_drive.start_db),
        ] {
            if !value.is_finite()
                || (field == "audio.auto_drive.alc_onset" && value < 0.0)
                || ((field == "audio.auto_drive.step_up_db"
                    || field == "audio.auto_drive.step_down_db")
                    && value <= 0.0)
            {
                return Err(ConfigError::InvalidValue {
                    field: field.into(),
                    value: value.to_string(),
                });
            }
        }
        // Validate sample rate: only rates the receiver can decimate to 12000 Hz
        // by a whole number (PAN-619).
        if !SUPPORTED_SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(ConfigError::Validation(unsupported_sample_rate_message(
                self.sample_rate,
            )));
        }

        // Validate buffer size (must be power of 2)
        if !self.buffer_size.is_power_of_two() || self.buffer_size < 32 || self.buffer_size > 8192 {
            return Err(ConfigError::InvalidValue {
                field: "buffer_size".to_string(),
                value: self.buffer_size.to_string(),
            });
        }

        // Validate channel counts
        if self.input_channels == 0 || self.input_channels > 32 {
            return Err(ConfigError::InvalidValue {
                field: "input_channels".to_string(),
                value: self.input_channels.to_string(),
            });
        }

        if self.output_channels == 0 || self.output_channels > 32 {
            return Err(ConfigError::InvalidValue {
                field: "output_channels".to_string(),
                value: self.output_channels.to_string(),
            });
        }

        // Validate compression settings
        if self.processing.compression.enabled
            && (self.processing.compression.ratio < 1.0 || self.processing.compression.ratio > 20.0)
        {
            return Err(ConfigError::InvalidValue {
                field: "compression.ratio".to_string(),
                value: self.processing.compression.ratio.to_string(),
            });
        }

        Ok(())
    }

    fn merge_with(&mut self, other: Self) {
        // Always take the other value — the layered config system handles
        // priority. Only skip truly empty/zero values that indicate "unset".
        if !other.input_device.is_empty() {
            self.input_device = other.input_device;
        }

        if !other.output_device.is_empty() {
            self.output_device = other.output_device;
        }

        if other.sample_rate != 0 {
            self.sample_rate = other.sample_rate;
        }

        if other.buffer_size != 0 {
            self.buffer_size = other.buffer_size;
        }

        if other.input_channels != 0 {
            self.input_channels = other.input_channels;
        }

        if other.output_channels != 0 {
            self.output_channels = other.output_channels;
        }

        // PAN-320: explicit assignment either way — `false` in the overlay
        // is a real operator choice (revert to subsampling), not "unset".
        self.decimation_antialias_filter = other.decimation_antialias_filter;

        // Merge complex structures
        self.processing.merge_with(other.processing);
        self.noise_reduction.merge_with(other.noise_reduction);
        self.routing.merge_with(other.routing);
        self.recording.merge_with(other.recording);
        self.levels.merge_with(other.levels);
        self.auto_drive = other.auto_drive;

        // Merge custom parameters
        self.device_parameters.extend(other.device_parameters);
    }
}

// Implement merge methods for nested configurations
impl AudioProcessingConfig {
    fn merge_with(&mut self, other: Self) {
        // Always take the other value for all fields
        *self = other;
    }
}

impl NoiseReductionConfig {
    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

impl AudioRoutingConfig {
    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

impl RecordingConfig {
    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

impl AudioLevelsConfig {
    fn merge_with(&mut self, other: Self) {
        *self = other;
    }
}

#[cfg(test)]
#[path = "audio/tests/tx_drive_tests.rs"]
mod tx_drive_tests;

#[cfg(test)]
// rationale: test-only builder structs assigned field-by-field after
// default(); sequential assignment reads clearer than a struct-update splat.
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn test_default_audio_config() {
        let config = AudioConfig::default();
        assert_eq!(config.sample_rate, 48000);
        assert_eq!(config.buffer_size, 512);
        assert!(config.validate_section().is_ok());
    }

    /// PAN-320: the `[audio] decimation_antialias_filter` flag parses both
    /// literals, defaults to the evidence-selected value (false until
    /// station recordings show the FIR strictly ahead), and `merge_with`
    /// carries both `true` and `false` — an overlay `false` is a real
    /// operator choice, not "unset".
    #[test]
    fn decimation_flag_parse_default_and_merge() {
        assert!(!AudioConfig::default().decimation_antialias_filter);

        let parse =
            |text: &str| toml::from_str::<AudioConfig>(text).expect("[audio] snippet must parse");

        let enabled = parse("decimation_antialias_filter = true");
        assert!(enabled.decimation_antialias_filter);

        let disabled = parse("decimation_antialias_filter = false");
        assert!(!disabled.decimation_antialias_filter);

        // Omitted key: the container-level serde default supplies the
        // evidence-selected default.
        let omitted = parse("sample_rate = 48000");
        assert!(!omitted.decimation_antialias_filter);

        // merge_with carries both values explicitly.
        let mut base = AudioConfig::default();
        base.decimation_antialias_filter = true;
        let mut overlay = AudioConfig::default();
        overlay.decimation_antialias_filter = false;
        base.merge_with(overlay);
        assert!(!base.decimation_antialias_filter, "false overlay must win");

        let mut base = AudioConfig::default();
        let mut overlay = AudioConfig::default();
        overlay.decimation_antialias_filter = true;
        base.merge_with(overlay);
        assert!(base.decimation_antialias_filter, "true overlay must win");
    }

    #[test]
    fn test_sample_rate_validation() {
        let mut config = AudioConfig::default();

        // Accepted: exactly the rates the receiver can decimate to 12000 Hz.
        for rate in [48_000, 96_000, 192_000] {
            config.sample_rate = rate;
            assert!(config.validate_section().is_ok(), "{rate} Hz must validate");
        }

        // Rejected (PAN-619): every rate the old list accepted that is not a
        // whole multiple of 12000 Hz, plus multiples outside the list and junk.
        for rate in [
            8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 44_100, 88_200, 176_400, 12_345,
        ] {
            config.sample_rate = rate;
            let err = config
                .validate_section()
                .expect_err("an unusable sample rate must fail validation");
            assert!(
                matches!(&err, ConfigError::Validation(msg) if *msg == unsupported_sample_rate_message(rate)),
                "{rate} Hz must fail with the shared sentence, got {err:?}"
            );
            let text = err.to_string();
            assert_eq!(
                text,
                format!(
                    "Validation error: {}",
                    unsupported_sample_rate_message(rate)
                )
            );
            for usable in ["48000", "96000", "192000"] {
                assert!(text.contains(usable), "{text:?} must name {usable}");
            }
            assert!(
                text.contains(&rate.to_string()),
                "{text:?} must name {rate}"
            );
        }
    }

    #[test]
    fn test_buffer_size_validation() {
        let mut config = AudioConfig::default();

        // Valid buffer sizes (powers of 2)
        config.buffer_size = 256;
        assert!(config.validate_section().is_ok());

        config.buffer_size = 1024;
        assert!(config.validate_section().is_ok());

        // Invalid buffer size (not power of 2)
        config.buffer_size = 333;
        assert!(config.validate_section().is_err());

        // Invalid buffer size (too small)
        config.buffer_size = 16;
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn test_compression_config() {
        let compression = CompressionConfig::default();
        assert_eq!(compression.ratio, 3.0);
        assert_eq!(compression.threshold_db, -20.0);
        assert!(!compression.enabled);
    }

    #[test]
    fn raw_capture_minutes_defaults_to_off() {
        assert_eq!(RecordingConfig::default().raw_capture_minutes, 0);
    }

    #[test]
    fn raw_capture_minutes_parses_from_toml() {
        let cfg: RecordingConfig = toml::from_str("raw_capture_minutes = 30").unwrap();
        assert_eq!(cfg.raw_capture_minutes, 30);
        assert!(!cfg.auto_record, "other keys keep their defaults");
    }
}
