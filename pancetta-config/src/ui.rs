//! UI preferences configuration module
//!
//! This module handles user interface preferences including themes, layouts,
//! window management, accessibility settings, and visual customization options.

use crate::{ConfigError, ConfigResult, ConfigSection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The TUI colour palette selected by `[ui] theme` and
/// `[ui.accessibility] high_contrast` (PAN-387).
///
/// The serde form keeps the Rust variant names (`"Dark"`, `"Light"`,
/// `"HighContrast"`), so the TUI's own on-disk config keeps its wire form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ThemeName {
    /// Today's dark palette (the default).
    #[default]
    Dark,
    /// Dark text on a white page.
    Light,
    /// Named ANSI-16 colours at 4.5:1 or better, distinct style per meaning.
    HighContrast,
}

impl ThemeName {
    /// Every theme, in display order.
    pub const ALL: [ThemeName; 3] = [ThemeName::Dark, ThemeName::Light, ThemeName::HighContrast];

    /// The canonical config label.
    pub const fn as_str(self) -> &'static str {
        match self {
            ThemeName::Dark => "dark",
            ThemeName::Light => "light",
            ThemeName::HighContrast => "high-contrast",
        }
    }

    /// Parse a `[ui] theme` label. Trimmed and case-insensitive; empty and
    /// `default` mean Dark; `high-contrast`, `high_contrast` and
    /// `highcontrast` are the same. Unknown labels give `None`.
    pub fn from_label(label: &str) -> Option<ThemeName> {
        // Only the documented spellings: a typo such as `da-rk` must warn,
        // not load silently.
        match label.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "dark" => Some(ThemeName::Dark),
            "light" => Some(ThemeName::Light),
            "high-contrast" | "high_contrast" | "highcontrast" => Some(ThemeName::HighContrast),
            _ => None,
        }
    }
}

impl UiConfig {
    /// The theme the TUI should draw with: `accessibility.high_contrast`
    /// wins, then the `theme` label, then Dark for an unknown label.
    pub fn theme_name(&self) -> ThemeName {
        if self.accessibility.high_contrast {
            return ThemeName::HighContrast;
        }
        ThemeName::from_label(&self.theme).unwrap_or_default()
    }

    /// The load warning for an unknown `theme` label, `None` when the label
    /// is accepted.
    pub fn theme_warning(&self) -> Option<String> {
        match ThemeName::from_label(&self.theme) {
            Some(_) => None,
            None => Some(format!(
                "Unknown ui.theme \"{}\"; using the {} theme. Valid values: dark, light, high-contrast.",
                self.theme,
                self.theme_name().as_str()
            )),
        }
    }
}

/// User interface configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
// Container-level serde default: omitted fields fall back to defaults rather
// than failing to deserialize a partial config.
#[serde(default)]
pub struct UiConfig {
    /// Color theme settings
    pub theme: String,

    /// UI layout configuration
    pub layout: String,

    /// Window management settings
    pub window: WindowConfig,

    /// Font and typography settings
    pub typography: TypographyConfig,

    /// Color scheme customization
    pub colors: ColorSchemeConfig,

    /// Widget and panel settings
    pub panels: PanelConfig,

    /// Accessibility settings
    pub accessibility: AccessibilityConfig,

    /// Animation and transition settings
    pub animations: AnimationConfig,

    /// Toolbar and menu customization
    pub toolbars: ToolbarConfig,

    /// Status bar configuration
    pub status_bar: StatusBarConfig,

    /// Waterfall and spectrum display settings
    pub spectrum: SpectrumDisplayConfig,

    /// `[ui.waterfall]`: the Monitor-view waterfall palette and display gain
    /// (PAN-389). This is the live table the TUI reads; it is distinct from
    /// the inert `[ui.spectrum.waterfall]` schema.
    pub waterfall: WaterfallDisplayConfig,

    /// Custom UI components
    #[serde(default)]
    pub custom_widgets: HashMap<String, WidgetConfig>,
}

/// Lowest accepted `[ui.waterfall] gain_db` (PAN-389).
pub const WATERFALL_GAIN_DB_MIN: f32 = -12.0;

/// Highest accepted `[ui.waterfall] gain_db` (PAN-389).
pub const WATERFALL_GAIN_DB_MAX: f32 = 12.0;

/// Colour palette for the TUI waterfall (`[ui.waterfall] palette`, PAN-389).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaterfallPalette {
    /// Grayscale ramp, the historical look (default).
    #[default]
    Classic,
    /// Four blue steps.
    Spectrum,
    /// Three-step heat ramp.
    Thermal,
    /// Perceptually uniform viridis ramp.
    Viridis,
}

impl WaterfallPalette {
    /// Every palette, in cycle order.
    pub const ALL: [WaterfallPalette; 4] = [
        WaterfallPalette::Classic,
        WaterfallPalette::Spectrum,
        WaterfallPalette::Thermal,
        WaterfallPalette::Viridis,
    ];

    /// The config / session-file label (`classic`, `spectrum`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            WaterfallPalette::Classic => "classic",
            WaterfallPalette::Spectrum => "spectrum",
            WaterfallPalette::Thermal => "thermal",
            WaterfallPalette::Viridis => "viridis",
        }
    }

    /// Parse a label written by [`as_str`](Self::as_str).
    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == label)
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|p| *p == self)
            .unwrap_or_default()
    }

    /// The next palette in cycle order, wrapping.
    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// The previous palette in cycle order, wrapping.
    pub fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// `[ui.waterfall]`: palette and display gain for the TUI waterfall (PAN-389).
///
/// Gain is applied at render time only: positive values brighten, showing the
/// noise floor `gain_db` dB higher on the waterfall's 12 dB colour scale.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaterfallDisplayConfig {
    /// Colour palette (`classic`, `spectrum`, `thermal`, `viridis`).
    pub palette: WaterfallPalette,

    /// Display gain in dB, from -12.0 to 12.0. Positive brightens.
    pub gain_db: f32,
}

impl Default for WaterfallDisplayConfig {
    fn default() -> Self {
        Self {
            palette: WaterfallPalette::Classic,
            gain_db: 0.0,
        }
    }
}

/// Format a waterfall gain for display: `0 dB`, `+6 dB`, `-3 dB`, `+2.5 dB`.
pub fn format_gain_db(db: f32) -> String {
    if db.abs() < 0.05 {
        "0 dB".to_string()
    } else if (db - db.round()).abs() < 0.05 {
        format!("{:+.0} dB", db.round())
    } else {
        format!("{db:+.1} dB")
    }
}

/// Window management configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    /// Default window width
    pub width: u32,

    /// Default window height
    pub height: u32,

    /// Default window position X
    pub position_x: Option<i32>,

    /// Default window position Y
    pub position_y: Option<i32>,

    /// Window state (normal, maximized, minimized)
    pub state: WindowState,
}

/// Window state options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowState {
    Normal,
    Maximized,
    Minimized,
    Fullscreen,
}

/// Typography and font configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct TypographyConfig {
    /// Font weights
    pub font_weights: FontWeightConfig,
}

/// Font weight configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FontWeightConfig {
    /// Normal text weight
    pub normal: u16,

    /// Bold text weight
    pub bold: u16,

    /// Light text weight
    pub light: u16,

    /// Heavy text weight
    pub heavy: u16,
}

/// Color scheme configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorSchemeConfig {
    /// Primary colors
    pub primary: ColorPalette,

    /// Secondary colors
    pub secondary: ColorPalette,

    /// Background colors
    pub background: BackgroundColors,

    /// Text colors
    pub text: TextColors,

    /// Border and separator colors
    pub borders: BorderColors,

    /// Status and alert colors
    pub status: StatusColors,

    /// Custom color definitions
    #[serde(default)]
    pub custom_colors: HashMap<String, String>,
}

/// Color palette definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorPalette {
    /// Base color
    pub base: String,

    /// Light variant
    pub light: String,

    /// Dark variant
    pub dark: String,

    /// Contrast color
    pub contrast: String,
}

/// Background color configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundColors {
    /// Main background
    pub primary: String,

    /// Secondary background
    pub secondary: String,

    /// Panel background
    pub panel: String,

    /// Input field background
    pub input: String,

    /// Selected item background
    pub selected: String,
}

/// Text color configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TextColors {
    /// Primary text color
    pub primary: String,

    /// Secondary text color
    pub secondary: String,

    /// Disabled text color
    pub disabled: String,

    /// Link text color
    pub link: String,

    /// Selected text color
    pub selected: String,

    /// Placeholder text color
    pub placeholder: String,
}

/// Border color configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderColors {
    /// Normal border color
    pub normal: String,

    /// Focus border color
    pub focus: String,

    /// Error border color
    pub error: String,

    /// Success border color
    pub success: String,

    /// Warning border color
    pub warning: String,
}

/// Status and alert color configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusColors {
    /// Success/OK status
    pub success: String,

    /// Warning status
    pub warning: String,

    /// Error status
    pub error: String,

    /// Information status
    pub info: String,

    /// Connected status
    pub connected: String,

    /// Disconnected status
    pub disconnected: String,

    /// Transmitting status
    pub transmitting: String,

    /// Receiving status
    pub receiving: String,
}

/// Panel layout and management configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct PanelConfig {
    /// Panel docking settings
    pub docking: DockingConfig,

    /// Panel sizing and spacing
    pub sizing: PanelSizingConfig,
}

/// Panel definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelDefinition {
    /// Panel identifier
    pub id: String,

    /// Display name
    pub name: String,

    /// Panel type
    pub panel_type: PanelType,

    /// Default position
    pub default_position: PanelPosition,

    /// Default size
    pub default_size: PanelSize,

    /// Can be closed by user
    pub closeable: bool,

    /// Can be moved/docked
    pub moveable: bool,

    /// Can be resized
    pub resizable: bool,
}

/// Panel types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelType {
    /// Spectrum/waterfall display
    Spectrum,

    /// Logging panel
    Logging,

    /// Rig control panel
    RigControl,

    /// Audio controls
    AudioControl,

    /// Band/frequency selection
    BandControl,

    /// Memory channels
    Memory,

    /// QSO details
    QsoDetails,

    /// Macro/function keys
    Macros,

    /// Status information
    Status,

    /// Custom panel
    Custom,
}

/// Panel position
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelPosition {
    Left,
    Right,
    Top,
    Bottom,
    Center,
    Floating,
}

/// Panel size definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelSize {
    /// Width in pixels or percentage
    pub width: SizeSpec,

    /// Height in pixels or percentage
    pub height: SizeSpec,

    /// Minimum width
    pub min_width: Option<u32>,

    /// Minimum height
    pub min_height: Option<u32>,

    /// Maximum width
    pub max_width: Option<u32>,

    /// Maximum height
    pub max_height: Option<u32>,
}

/// Size specification (pixels or percentage)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SizeSpec {
    /// Absolute size in pixels
    Pixels(u32),

    /// Percentage of available space
    Percentage(f32),
}

/// Panel docking configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DockingConfig {
    /// Enable panel docking
    pub enabled: bool,

    /// Docking sensitivity in pixels
    pub sensitivity: u32,

    /// Docking zones
    pub zones: Vec<DockingZone>,
}

/// Docking zone definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockingZone {
    /// Zone name
    pub name: String,

    /// Zone area
    pub area: ZoneArea,

    /// Maximum panels in zone
    pub max_panels: u8,

    /// Panel arrangement in zone
    pub arrangement: ZoneArrangement,
}

/// Zone area specification
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneArea {
    /// X position (pixels or percentage)
    pub x: SizeSpec,

    /// Y position (pixels or percentage)
    pub y: SizeSpec,

    /// Width (pixels or percentage)
    pub width: SizeSpec,

    /// Height (pixels or percentage)
    pub height: SizeSpec,
}

/// Panel arrangement in zones
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZoneArrangement {
    /// Horizontal tabs
    Tabbed,

    /// Vertical stack
    Stacked,

    /// Side by side
    Horizontal,

    /// Grid layout
    Grid,
}

/// Panel sizing configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelSizingConfig {
    /// Default panel spacing
    pub spacing: u32,
}

/// Accessibility configuration
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessibilityConfig {
    /// High contrast mode
    pub high_contrast: bool,

    /// Keyboard navigation
    pub keyboard_navigation: KeyboardNavigationConfig,
}

/// Keyboard navigation configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardNavigationConfig {
    /// Enable keyboard navigation
    pub enabled: bool,
}

/// Tab order configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabOrderConfig {
    /// Left to right, top to bottom
    Standard,

    /// Logical grouping
    Logical,

    /// Custom order
    Custom,
}

/// Animation configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationConfig {
    /// Enable animations
    pub enabled: bool,

    /// Easing functions
    pub easing: EasingConfig,
}

/// Easing configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EasingConfig {
    /// Default easing function
    pub default: EasingFunction,

    /// Fade in/out easing
    pub fade: EasingFunction,
}

/// Easing function types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EasingFunction {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    EaseInBack,
    EaseOutBack,
    EaseInOutBack,
    EaseInElastic,
    EaseOutElastic,
    EaseInOutElastic,
}

/// Toolbar configuration
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolbarConfig {
    /// Toolbar customization
    pub customization: ToolbarCustomizationConfig,
}

/// Toolbar definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolbarDefinition {
    /// Toolbar identifier
    pub id: String,

    /// Display name
    pub name: String,

    /// Toolbar position
    pub position: ToolbarPosition,

    /// Toolbar items
    pub items: Vec<ToolbarItem>,

    /// Show text labels
    pub show_labels: bool,

    /// Icon size
    pub icon_size: IconSize,
}

/// Toolbar position
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolbarPosition {
    Top,
    Bottom,
    Left,
    Right,
    Floating,
}

/// Toolbar item definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolbarItem {
    /// Item identifier
    pub id: String,

    /// Item type
    pub item_type: ToolbarItemType,

    /// Display text
    pub text: Option<String>,

    /// Icon name
    pub icon: Option<String>,

    /// Tooltip text
    pub tooltip: Option<String>,

    /// Action command
    pub action: Option<String>,

    /// Item enabled state
    pub enabled: bool,

    /// Item visibility
    pub visible: bool,
}

/// Toolbar item types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolbarItemType {
    Button,
    Toggle,
    Dropdown,
    Separator,
    Spacer,
    Text,
    Progress,
    Custom,
}

/// Icon size options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconSize {
    Small,  // 16x16
    Medium, // 24x24
    Large,  // 32x32
    XLarge, // 48x48
}

/// Toolbar customization configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolbarCustomizationConfig {
    /// Allow toolbar customization
    pub enabled: bool,
}

/// Status bar configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusBarConfig {
    /// Show status bar
    pub visible: bool,

    /// Status bar position
    pub position: StatusBarPosition,

    /// Status bar items
    pub items: Vec<StatusBarItem>,
}

/// Status bar position
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusBarPosition {
    Top,
    Bottom,
}

/// Status bar item definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusBarItem {
    /// Item identifier
    pub id: String,

    /// Item type
    pub item_type: StatusBarItemType,

    /// Display format
    pub format: Option<String>,

    /// Item width
    pub width: Option<u32>,

    /// Item alignment
    pub alignment: ItemAlignment,

    /// Item priority (for overflow)
    pub priority: u8,

    /// Item visibility
    pub visible: bool,
}

/// Status bar item types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusBarItemType {
    Text,
    Clock,
    Frequency,
    Mode,
    Power,
    SWR,
    SignalLevel,
    Progress,
    Connection,
    Custom,
}

/// Item alignment options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemAlignment {
    Left,
    Center,
    Right,
}

/// Spectrum display configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SpectrumDisplayConfig {
    /// Spectrum display mode
    pub mode: SpectrumMode,

    /// FFT size
    pub fft_size: u32,

    /// Averaging factor
    pub averaging: f32,

    /// Waterfall settings
    pub waterfall: WaterfallConfig,

    /// Frequency axis settings
    pub frequency_axis: FrequencyAxisConfig,

    /// Amplitude axis settings
    pub amplitude_axis: AmplitudeAxisConfig,

    /// Grid settings
    pub grid: GridConfig,

    /// Marker settings
    pub markers: MarkerConfig,
}

/// Spectrum display modes
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpectrumMode {
    /// Spectrum only
    Spectrum,

    /// Waterfall only
    Waterfall,

    /// Both spectrum and waterfall
    Combined,

    /// Oscilloscope mode
    Oscilloscope,
}

/// Waterfall configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WaterfallConfig {
    /// Waterfall height in pixels
    pub height: u32,

    /// Contrast adjustment
    pub contrast: f32,
}

/// Color mapping for waterfall
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMapping {
    Grayscale,
    Rainbow,
    Heat,
    Cool,
    Plasma,
    Custom,
}

/// Frequency units
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FrequencyUnits {
    Hz,
    Khz,
    Mhz,
    Ghz,
}

/// Frequency axis configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FrequencyAxisConfig {
    /// Show frequency axis
    pub visible: bool,

    /// Frequency units
    pub units: FrequencyUnits,
}

/// Amplitude units
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AmplitudeUnits {
    /// Decibels
    Db,

    /// Decibels relative to milliwatt
    Dbm,

    /// Decibels relative to microvolt
    Dbuv,

    /// Linear scale
    Linear,
}

/// Amplitude scale types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AmplitudeScale {
    Linear,
    Logarithmic,
}

/// Amplitude axis configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AmplitudeAxisConfig {
    /// Show amplitude axis
    pub visible: bool,

    /// Amplitude units
    pub units: AmplitudeUnits,

    /// Scale type
    pub scale: AmplitudeScale,
}

/// Grid configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GridConfig {
    /// Show grid lines
    pub visible: bool,
}

/// Line style options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineStyle {
    Solid,
    Dashed,
    Dotted,
    DashDot,
}

/// Marker configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MarkerConfig {
    /// Show frequency markers
    pub visible: bool,

    /// Marker color
    pub color: String,

    /// Marker width
    pub width: f32,

    /// Marker style
    pub style: MarkerStyle,
}

/// Marker style options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkerStyle {
    Line,
    Arrow,
    Triangle,
    Circle,
    Square,
}

/// Custom widget configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetConfig {
    /// Widget type
    pub widget_type: String,

    /// Widget properties
    pub properties: HashMap<String, serde_json::Value>,

    /// Widget position
    pub position: Option<WidgetPosition>,

    /// Widget size
    pub size: Option<WidgetSize>,

    /// Widget visibility
    pub visible: bool,
}

/// Widget position
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetPosition {
    pub x: i32,
    pub y: i32,
}

/// Widget size
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetSize {
    pub width: u32,
    pub height: u32,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "default".to_string(),
            layout: "standard".to_string(),
            window: WindowConfig::default(),
            typography: TypographyConfig::default(),
            colors: ColorSchemeConfig::default(),
            panels: PanelConfig::default(),
            accessibility: AccessibilityConfig::default(),
            animations: AnimationConfig::default(),
            toolbars: ToolbarConfig::default(),
            status_bar: StatusBarConfig::default(),
            spectrum: SpectrumDisplayConfig::default(),
            waterfall: WaterfallDisplayConfig::default(),
            custom_widgets: HashMap::new(),
        }
    }
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            width: 1200,
            height: 800,
            position_x: None,
            position_y: None,
            state: WindowState::Normal,
        }
    }
}

impl Default for FontWeightConfig {
    fn default() -> Self {
        Self {
            normal: 400,
            bold: 600,
            light: 300,
            heavy: 700,
        }
    }
}

impl Default for ColorSchemeConfig {
    fn default() -> Self {
        Self {
            primary: ColorPalette::default(),
            secondary: ColorPalette {
                base: "#6b7280".to_string(),
                light: "#9ca3af".to_string(),
                dark: "#374151".to_string(),
                contrast: "#ffffff".to_string(),
            },
            background: BackgroundColors::default(),
            text: TextColors::default(),
            borders: BorderColors::default(),
            status: StatusColors::default(),
            custom_colors: HashMap::new(),
        }
    }
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self {
            base: "#3b82f6".to_string(),
            light: "#60a5fa".to_string(),
            dark: "#1d4ed8".to_string(),
            contrast: "#ffffff".to_string(),
        }
    }
}

impl Default for BackgroundColors {
    fn default() -> Self {
        Self {
            primary: "#ffffff".to_string(),
            secondary: "#f9fafb".to_string(),
            panel: "#f3f4f6".to_string(),
            input: "#ffffff".to_string(),
            selected: "#dbeafe".to_string(),
        }
    }
}

impl Default for TextColors {
    fn default() -> Self {
        Self {
            primary: "#111827".to_string(),
            secondary: "#6b7280".to_string(),
            disabled: "#d1d5db".to_string(),
            link: "#3b82f6".to_string(),
            selected: "#1e40af".to_string(),
            placeholder: "#9ca3af".to_string(),
        }
    }
}

impl Default for BorderColors {
    fn default() -> Self {
        Self {
            normal: "#d1d5db".to_string(),
            focus: "#3b82f6".to_string(),
            error: "#ef4444".to_string(),
            success: "#10b981".to_string(),
            warning: "#f59e0b".to_string(),
        }
    }
}

impl Default for StatusColors {
    fn default() -> Self {
        Self {
            success: "#10b981".to_string(),
            warning: "#f59e0b".to_string(),
            error: "#ef4444".to_string(),
            info: "#3b82f6".to_string(),
            connected: "#10b981".to_string(),
            disconnected: "#6b7280".to_string(),
            transmitting: "#ef4444".to_string(),
            receiving: "#10b981".to_string(),
        }
    }
}

impl Default for DockingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sensitivity: 20,
            zones: vec![],
        }
    }
}

impl Default for PanelSizingConfig {
    fn default() -> Self {
        Self { spacing: 4 }
    }
}

impl Default for KeyboardNavigationConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Default for AnimationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            easing: EasingConfig::default(),
        }
    }
}

impl Default for EasingConfig {
    fn default() -> Self {
        Self {
            default: EasingFunction::EaseInOut,
            fade: EasingFunction::Linear,
        }
    }
}

impl Default for ToolbarCustomizationConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Default for StatusBarConfig {
    fn default() -> Self {
        Self {
            visible: true,
            position: StatusBarPosition::Bottom,
            items: vec![
                StatusBarItem {
                    id: "frequency".to_string(),
                    item_type: StatusBarItemType::Frequency,
                    format: Some("{:.3} MHz".to_string()),
                    width: Some(100),
                    alignment: ItemAlignment::Left,
                    priority: 10,
                    visible: true,
                },
                StatusBarItem {
                    id: "mode".to_string(),
                    item_type: StatusBarItemType::Mode,
                    format: None,
                    width: Some(60),
                    alignment: ItemAlignment::Left,
                    priority: 9,
                    visible: true,
                },
                StatusBarItem {
                    id: "connection".to_string(),
                    item_type: StatusBarItemType::Connection,
                    format: None,
                    width: Some(80),
                    alignment: ItemAlignment::Right,
                    priority: 8,
                    visible: true,
                },
            ],
        }
    }
}

impl Default for SpectrumDisplayConfig {
    fn default() -> Self {
        Self {
            mode: SpectrumMode::Combined,
            fft_size: 2048,
            averaging: 0.8,
            waterfall: WaterfallConfig::default(),
            frequency_axis: FrequencyAxisConfig::default(),
            amplitude_axis: AmplitudeAxisConfig::default(),
            grid: GridConfig::default(),
            markers: MarkerConfig::default(),
        }
    }
}

impl Default for WaterfallConfig {
    fn default() -> Self {
        Self {
            height: 200,
            contrast: 1.0,
        }
    }
}

impl Default for FrequencyAxisConfig {
    fn default() -> Self {
        Self {
            visible: true,
            units: FrequencyUnits::Mhz,
        }
    }
}

impl Default for AmplitudeAxisConfig {
    fn default() -> Self {
        Self {
            visible: true,
            units: AmplitudeUnits::Dbm,
            scale: AmplitudeScale::Logarithmic,
        }
    }
}

impl Default for GridConfig {
    fn default() -> Self {
        Self { visible: true }
    }
}

impl Default for MarkerConfig {
    fn default() -> Self {
        Self {
            visible: true,
            color: "#ef4444".to_string(),
            width: 2.0,
            style: MarkerStyle::Line,
        }
    }
}

impl ConfigSection for UiConfig {
    fn validate_section(&self) -> ConfigResult<()> {
        // Validate window dimensions
        if self.window.width == 0 || self.window.height == 0 {
            return Err(ConfigError::InvalidValue {
                field: "window.dimensions".to_string(),
                value: format!("{}x{}", self.window.width, self.window.height),
            });
        }

        // Validate spectrum settings
        if !self.spectrum.fft_size.is_power_of_two() || self.spectrum.fft_size < 128 {
            return Err(ConfigError::InvalidValue {
                field: "spectrum.fft_size".to_string(),
                value: self.spectrum.fft_size.to_string(),
            });
        }

        if self.spectrum.averaging < 0.0 || self.spectrum.averaging > 1.0 {
            return Err(ConfigError::InvalidValue {
                field: "spectrum.averaging".to_string(),
                value: self.spectrum.averaging.to_string(),
            });
        }

        // PAN-389: the waterfall display gain must be finite and within ±12 dB.
        let gain = self.waterfall.gain_db;
        if !gain.is_finite() || !(WATERFALL_GAIN_DB_MIN..=WATERFALL_GAIN_DB_MAX).contains(&gain) {
            return Err(ConfigError::InvalidValue {
                field: "ui.waterfall.gain_db".to_string(),
                value: gain.to_string(),
            });
        }

        Ok(())
    }

    fn merge_with(&mut self, other: Self) {
        // Always take the other value — only skip empty strings so an unset
        // higher-priority layer doesn't clobber a lower one. Every field must
        // be carried here (these nested sections are inert today, but the
        // `merge_with_carries_every_field` guardrail in lib.rs makes it safe to
        // wire them up later without silently dropping them to defaults).
        if !other.theme.is_empty() {
            self.theme = other.theme;
        }

        if !other.layout.is_empty() {
            self.layout = other.layout;
        }

        // The nested display sections don't implement `ConfigSection`; take
        // them wholesale so higher-priority layers fully override them.
        self.window = other.window;
        self.typography = other.typography;
        self.colors = other.colors;
        self.panels = other.panels;
        // PAN-387: `high_contrast` is an accessibility need and is read at
        // runtime. A higher layer that never mentions it (the environment
        // layer, or a file with no `[ui.accessibility]`) carries the serde
        // default `false`, so taking `accessibility` wholesale would drop a
        // lower layer's `true`. Once any layer asks for it, keep it.
        let high_contrast = self.accessibility.high_contrast || other.accessibility.high_contrast;
        self.accessibility = other.accessibility;
        self.accessibility.high_contrast = high_contrast;
        self.animations = other.animations;
        self.toolbars = other.toolbars;
        self.status_bar = other.status_bar;
        self.spectrum = other.spectrum;
        self.waterfall = other.waterfall;

        // Merge custom widgets
        self.custom_widgets.extend(other.custom_widgets);
    }
}

#[cfg(test)]
mod pan387_theme_tests {
    use super::*;

    #[test]
    fn theme_name_from_label_accepts_documented_spellings() {
        for label in ["", "default", "dark", " Dark ", "DARK"] {
            assert_eq!(
                ThemeName::from_label(label),
                Some(ThemeName::Dark),
                "{label:?}"
            );
        }
        for label in ["light", "LIGHT", " Light"] {
            assert_eq!(
                ThemeName::from_label(label),
                Some(ThemeName::Light),
                "{label:?}"
            );
        }
        for label in [
            "high-contrast",
            "high_contrast",
            "highcontrast",
            "HighContrast",
        ] {
            assert_eq!(
                ThemeName::from_label(label),
                Some(ThemeName::HighContrast),
                "{label:?}"
            );
        }
        assert_eq!(ThemeName::from_label("solarized"), None);
        for typo in ["da-rk", "l_ight", "high contrast", "high--contrast"] {
            assert_eq!(ThemeName::from_label(typo), None, "{typo:?}");
        }
        for name in ThemeName::ALL {
            assert_eq!(ThemeName::from_label(name.as_str()), Some(name));
        }
    }

    #[test]
    fn high_contrast_flag_selects_high_contrast() {
        for label in ["light", "solarized", "dark"] {
            let mut ui = UiConfig {
                theme: label.to_string(),
                ..UiConfig::default()
            };
            ui.accessibility.high_contrast = true;
            assert_eq!(ui.theme_name(), ThemeName::HighContrast, "{label}");
        }
        let ui = UiConfig {
            theme: "light".to_string(),
            ..UiConfig::default()
        };
        assert_eq!(ui.theme_name(), ThemeName::Light);
        assert_eq!(UiConfig::default().theme_name(), ThemeName::Dark);
    }

    #[test]
    fn merge_keeps_a_lower_layer_high_contrast_request() {
        let mut lower = UiConfig::default();
        lower.accessibility.high_contrast = true;
        lower.merge_with(UiConfig::default());
        assert!(lower.accessibility.high_contrast);
        assert_eq!(lower.theme_name(), ThemeName::HighContrast);

        let mut base = UiConfig::default();
        let mut upper = UiConfig::default();
        upper.accessibility.high_contrast = true;
        base.merge_with(upper);
        assert!(base.accessibility.high_contrast);
    }

    #[test]
    fn theme_warning_names_the_palette_actually_used() {
        let mut ui = UiConfig {
            theme: "solarized".to_string(),
            ..UiConfig::default()
        };
        ui.accessibility.high_contrast = true;
        assert_eq!(
            ui.theme_warning().as_deref(),
            Some(
                "Unknown ui.theme \"solarized\"; using the high-contrast theme. Valid values: dark, light, high-contrast."
            )
        );
    }

    #[test]
    fn theme_warning_names_unknown_values_only() {
        let ui = UiConfig {
            theme: "solarized".to_string(),
            ..UiConfig::default()
        };
        assert_eq!(
            ui.theme_warning().as_deref(),
            Some(
                "Unknown ui.theme \"solarized\"; using the dark theme. Valid values: dark, light, high-contrast."
            )
        );
        assert_eq!(ui.theme_name(), ThemeName::Dark);
        for label in [
            "",
            "default",
            "dark",
            "light",
            "high-contrast",
            "high_contrast",
            "HighContrast",
        ] {
            let ui = UiConfig {
                theme: label.to_string(),
                ..UiConfig::default()
            };
            assert_eq!(ui.theme_warning(), None, "{label:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_ui_config() {
        let config = UiConfig::default();
        assert_eq!(config.theme, "default");
        assert_eq!(config.layout, "standard");
        assert!(config.validate_section().is_ok());
    }

    #[test]
    fn test_window_validation() {
        let mut config = UiConfig::default();

        // Valid window dimensions
        assert!(config.validate_section().is_ok());

        // Invalid window dimensions
        config.window.width = 0;
        assert!(config.validate_section().is_err());

        // Invalid transparency
        config.window.width = 1200; // Reset to valid
    }

    #[test]
    fn test_spectrum_validation() {
        let mut config = UiConfig::default();

        // Valid FFT size
        config.spectrum.fft_size = 2048;
        assert!(config.validate_section().is_ok());

        // Invalid FFT size (not power of 2)
        config.spectrum.fft_size = 2000;
        assert!(config.validate_section().is_err());

        // Invalid averaging
        config.spectrum.fft_size = 2048; // Reset to valid
        config.spectrum.averaging = 1.5;
        assert!(config.validate_section().is_err());
    }

    #[test]
    fn test_color_scheme() {
        let config = UiConfig::default();
        assert_eq!(config.colors.primary.base, "#3b82f6");
        assert_eq!(config.colors.status.connected, "#10b981");
        assert_eq!(config.colors.status.transmitting, "#ef4444");
    }
}

#[cfg(test)]
#[path = "ui/tests/waterfall_palette_tests.rs"]
mod waterfall_palette_tests;
