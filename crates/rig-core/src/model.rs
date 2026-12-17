use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

pub const MIN_SLOTS: usize = 1;
pub const DEFAULT_SLOTS: usize = 12;
pub const MAX_SLOTS: usize = 32;

/// Plugin host format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginFormat {
    Builtin,
    Au,
    Vst3,
    Lv2,
}

impl PluginFormat {
    pub fn label(self) -> &'static str {
        match self {
            PluginFormat::Builtin => "DSP",
            PluginFormat::Au => "AU",
            PluginFormat::Vst3 => "VST3",
            PluginFormat::Lv2 => "LV2",
        }
    }
}

/// Visual and functional gear category & color role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginCategory {
    Dynamics,
    Distortion,
    Amp,
    Cab,
    Eq,
    Modulation,
    Delay,
    Reverb,
    Pitch,
    Utility,
    Other,
}

impl PluginCategory {
    /// Heuristic auto-categorization from plugin name & manufacturer.
    pub fn infer(name: &str, manufacturer: &str) -> Self {
        let s = format!("{} {}", name, manufacturer).to_lowercase();
        if s.contains("reverb") || s.contains("verb") || s.contains("hall") || s.contains("plate") || s.contains("spring") {
            Self::Reverb
        } else if s.contains("delay") || s.contains("echo") || s.contains("tape") {
            Self::Delay
        } else if s.contains("chorus") || s.contains("flang") || s.contains("phas") || s.contains("trem") || s.contains("vibr") || s.contains("rotary") || s.contains("ringmod") || s.contains("ring mod") || s.contains("autopan") {
            Self::Modulation
        } else if s.contains("cab") || s.contains("ir ") || s.contains("convolution") || s.contains("impulse") {
            Self::Cab
        } else if s.contains("comp") || s.contains("gate") || s.contains("limit") || s.contains("agc") || s.contains("ratio") || s.contains("dynamic") {
            Self::Dynamics
        } else if s.contains("amp") || s.contains("neural") || s.contains("head") || s.contains("combo") || s.contains("preamp") {
            Self::Amp
        } else if s.contains("drive") || s.contains("dist") || s.contains("fuzz") || s.contains("overdrive") || s.contains("saturat") || s.contains("wavefold") || s.contains("waveshap") || s.contains("bit") || s.contains("boost") {
            Self::Distortion
        } else if s.contains("eq") || s.contains("filter") || s.contains("wah") || s.contains("bandpass") || s.contains("hipass") || s.contains("lowpass") || s.contains("highpass") {
            Self::Eq
        } else if s.contains("pitch") || s.contains("octave") || s.contains("tune") || s.contains("wham") || s.contains("harmon") || s.contains("freqshifter") {
            Self::Pitch
        } else if s.contains("util") || s.contains("gain") || s.contains("volume") || s.contains("meter") || s.contains("analyz") || s.contains("scope") || s.contains("tuner") || s.contains("matrix") || s.contains("stereo") || s.contains("metro") {
            Self::Utility
        } else {
            Self::Other
        }
    }
}

/// Discovered plugin catalog entry (saved in plugins.json).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginDescriptor {
    pub uid: String,
    pub name: String,
    pub manufacturer: String,
    pub format: PluginFormat,
    pub category: PluginCategory,
    pub path: String,
    pub version: String,
    pub is_instrument: bool,
    pub has_gui: bool,
    #[serde(default)]
    pub favorite: bool,
}

fn default_param_kind() -> String {
    "continuous".into()
}

/// Metadata for a single exposed parameter of a plugin or built-in block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParameterDescriptor {
    pub index: usize,
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default_value: f32,
    pub value: f32,
    pub unit: String,
    #[serde(default)]
    pub is_toggle: bool,
    /// "continuous", "toggle", or "choice"
    #[serde(default = "default_param_kind")]
    pub kind: String,
    /// Discrete option labels for "choice" (or "toggle") parameters (e.g. reverb modes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_strings: Vec<String>,
    /// Normalized 0..=1 target value for each option in `value_strings`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_norms: Vec<f32>,
    /// Live plugin-formatted display string for the current value (e.g. "250.0 ms", "Gemini").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_value: Option<String>,
}

impl Default for ParameterDescriptor {
    fn default() -> Self {
        Self {
            index: 0,
            name: String::new(),
            min: 0.0,
            max: 1.0,
            default_value: 0.0,
            value: 0.0,
            unit: String::new(),
            is_toggle: false,
            kind: "continuous".into(),
            value_strings: Vec::new(),
            value_norms: Vec::new(),
            display_value: None,
        }
    }
}

/// Factory preset info exposed by a loaded plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginPresetInfo {
    pub index: usize,
    pub name: String,
    pub preset_number: i32,
}

/// Compact stereo waveform & metadata preview for convolution IR blocks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IrPreviewInfo {
    pub source_name: String,
    pub is_external: bool,
    pub duration_secs: f32,
    pub sample_rate: u32,
    pub source_sample_rate: u32,
    pub channels: u16,
    /// 128 normalized envelope peak values (0.0..=1.0) for the left channel.
    pub peaks_l: Vec<f32>,
    /// 128 normalized envelope peak values (0.0..=1.0) for the right channel.
    pub peaks_r: Vec<f32>,
}

/// Signal chain routing topology (12 slots total, 0-indexed 0..12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingTopology {
    /// IN -> [0..12] -> OUT
    Straight,
    /// IN -> [0..4] -> Split(A: [4..8], B: [8..10]) -> MIX -> [10..12] -> OUT
    MiddleSplit442,
    /// IN -> [0..3] -> Split(A: [3..6], B: [6..9]) -> MIX -> [9..12] -> OUT
    MiddleSplit333,
    /// IN -> [0..5] -> Split(A: [5..7], B: [7..9]) -> MIX -> [9..12] -> OUT
    MiddleSplit522,
    /// IN -> Split(A: [0..6], B: [6..12]) -> MIX -> OUT
    ImmediateSplit,
}

impl Default for RoutingTopology {
    fn default() -> Self {
        Self::Straight
    }
}

/// Computed slot ranges for a topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingLayout {
    pub pre_end: usize,
    pub a_end: usize,
    pub b_end: usize,
    pub post_end: usize,
}

impl RoutingTopology {
    pub fn layout(self) -> RoutingLayout {
        match self {
            RoutingTopology::Straight => RoutingLayout {
                pre_end: 12,
                a_end: 12,
                b_end: 12,
                post_end: 12,
            },
            RoutingTopology::MiddleSplit442 => RoutingLayout {
                pre_end: 4,
                a_end: 8,
                b_end: 10,
                post_end: 12,
            },
            RoutingTopology::MiddleSplit333 => RoutingLayout {
                pre_end: 3,
                a_end: 6,
                b_end: 9,
                post_end: 12,
            },
            RoutingTopology::MiddleSplit522 => RoutingLayout {
                pre_end: 5,
                a_end: 7,
                b_end: 9,
                post_end: 12,
            },
            RoutingTopology::ImmediateSplit => RoutingLayout {
                pre_end: 0,
                a_end: 6,
                b_end: 12,
                post_end: 12,
            },
        }
    }

    pub fn has_split(self) -> bool {
        !matches!(self, RoutingTopology::Straight)
    }
}

/// Per-slot Rust utility strip processed around every plugin/block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotStrip {
    /// Wet/dry mix (0.0 = 100% dry, 1.0 = 100% wet).
    pub mix: f32,
    /// Pre-block input gain in dB (-18.0..+18.0).
    #[serde(default)]
    pub input_gain_db: f32,
    /// Output trim in dB (-24.0..+12.0).
    pub level_db: f32,
    /// Invert left phase.
    pub phase_l: bool,
    /// Invert right phase.
    pub phase_r: bool,
    /// Enable slot EQ.
    pub eq_enabled: bool,
    /// High-pass cutoff Hz (20..500).
    pub low_cut_hz: f32,
    /// Low-pass cutoff Hz (1500..20000).
    pub high_cut_hz: f32,
    /// Mid-band frequency Hz (100..8000).
    pub mid_freq_hz: f32,
    /// Mid-band gain dB (-12..+12).
    pub mid_gain_db: f32,
    /// Mid-band Q (0.3..6.0).
    pub mid_q: f32,
}

impl Default for SlotStrip {
    fn default() -> Self {
        Self {
            mix: 1.0,
            input_gain_db: 0.0,
            level_db: 0.0,
            phase_l: false,
            phase_r: false,
            eq_enabled: false,
            low_cut_hz: 20.0,
            high_cut_hz: 20000.0,
            mid_freq_hz: 800.0,
            mid_gain_db: 0.0,
            mid_q: 0.7,
        }
    }
}

/// User-defined or curated control-type override for a plugin parameter.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ParamOverride {
    /// "continuous", "toggle", or "choice" (empty = auto / plugin default).
    #[serde(default)]
    pub kind: String,
    /// Discrete labels for "toggle" (2 labels: [off, on]) or "choice" (2+ labels).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_strings: Vec<String>,
    /// Optional explicit normalized values (0..1) corresponding to `value_strings`.
    /// When empty, evenly spaced values `i / (len - 1)` are used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_norms: Vec<f32>,
}

impl ParamOverride {
    pub fn is_empty(&self) -> bool {
        self.kind.trim().is_empty()
    }

    pub fn apply_to(&self, p: &mut ParameterDescriptor) {
        match self.kind.trim().to_ascii_lowercase().as_str() {
            "toggle" => {
                p.kind = "toggle".into();
                p.is_toggle = true;
                p.value_strings = if self.value_strings.len() >= 2 {
                    self.value_strings[..2].to_vec()
                } else {
                    vec!["Off".into(), "On".into()]
                };
                p.value_norms = if self.value_norms.len() == 2 {
                    self.value_norms.clone()
                } else {
                    vec![0.0, 1.0]
                };
            }
            "choice" if self.value_strings.len() >= 2 => {
                let n = self.value_strings.len();
                p.kind = "choice".into();
                p.is_toggle = false;
                p.value_strings = self.value_strings.clone();
                p.value_norms = if self.value_norms.len() == n {
                    self.value_norms.clone()
                } else {
                    (0..n).map(|k| k as f32 / (n - 1) as f32).collect()
                };
            }
            "continuous" => {
                p.kind = "continuous".into();
                p.is_toggle = false;
                p.value_strings.clear();
                p.value_norms.clear();
            }
            _ => {}
        }
    }
}

/// Reference to the plugin or built-in DSP block loaded in a slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotBlock {
    pub plugin_uid: String,
    pub name: String,
    /// Optional user-defined custom label (e.g., "OD", "Morning Glory") displayed instead of `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    /// Optional user-defined icon/category override (e.g., show Drive/Fuzz icon on a NAM OD capture).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_category: Option<PluginCategory>,
    /// Optional user-defined accent color override (hex, e.g. "#f59e0b").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_color: Option<String>,
    pub manufacturer: String,
    pub format: PluginFormat,
    pub category: PluginCategory,
    /// Whether the block is currently active (true) or bypassed (false).
    pub enabled: bool,
    /// Signal lane when placed inside a Signal Splitter -> Signal Mixer section (0 = Main/Path A, 1 = Path B).
    #[serde(default)]
    pub lane: u8,
    /// Per-slot wet/dry, level, phase, EQ strip.
    #[serde(default)]
    pub strip: SlotStrip,
    /// Normalized parameter values (param index -> 0.0..=1.0).
    #[serde(default)]
    pub params: HashMap<usize, f32>,
    /// User-pinned parameter indices shown prominently at the top of the editor.
    #[serde(default)]
    pub pinned_params: Vec<usize>,
    /// Optional user-defined custom labels for plugin parameters (param index -> custom name).
    #[serde(default)]
    pub param_labels: HashMap<usize, String>,
    /// Optional per-rig parameter control type overrides (toggle / choice / continuous).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub param_overrides: HashMap<usize, ParamOverride>,
    /// Base64-encoded opaque plugin binary state chunk (AU plist / VST3 stream).
    #[serde(default)]
    pub state_b64: Option<String>,
    /// Optional external file path (e.g. `.wav` IR or `.nam` model for built-in loaders).
    #[serde(default)]
    pub file_path: Option<String>,
    /// Optional label of currently selected factory preset.
    #[serde(default)]
    pub preset_name: Option<String>,
}

impl SlotBlock {
    pub fn display_name(&self) -> &str {
        self.custom_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.name)
    }

    pub fn display_category(&self) -> PluginCategory {
        self.custom_category.unwrap_or(self.category)
    }

    pub fn is_split(&self) -> bool {
        self.plugin_uid == "builtin:split"
    }

    pub fn is_mix(&self) -> bool {
        self.plugin_uid == "builtin:mix"
    }
}

/// A globally saved reusable plugin/block preset (stored under `block_presets/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPreset {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub block: SlotBlock,
}

/// Compact metadata for a saved block preset, included in `FullStateDto` without heavy plugin state blobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPresetSummary {
    pub id: String,
    pub name: String,
    pub plugin_uid: String,
    pub plugin_name: String,
    pub category: PluginCategory,
    pub format: PluginFormat,
    pub created_at: DateTime<Utc>,
}

impl BlockPreset {
    pub fn new(name: impl Into<String>, block: SlotBlock) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            created_at: Utc::now(),
            block,
        }
    }

    pub fn summary(&self) -> BlockPresetSummary {
        BlockPresetSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            plugin_uid: self.block.plugin_uid.clone(),
            plugin_name: self.block.name.clone(),
            category: self.block.category,
            format: self.block.format,
            created_at: self.created_at,
        }
    }
}

/// Rig Input stage configuration (Input Gain + Noise Gate).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputConfig {
    /// Input trim in dB (-18..+18).
    pub gain_db: f32,
    /// Treat mono guitar input (copy selected input channel to stereo L+R).
    pub mono_to_stereo: bool,
    pub gate_enabled: bool,
    /// Noise gate threshold in dB (-90..-10).
    pub gate_threshold_db: f32,
    /// Noise gate release time in ms (10..500).
    pub gate_release_ms: f32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            mono_to_stereo: true,
            gate_enabled: true,
            gate_threshold_db: -58.0,
            gate_release_ms: 80.0,
        }
    }
}

/// Parallel Split MIX node configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MixConfig {
    /// Path A level in dB (-60..+6).
    pub level_a_db: f32,
    /// Path B level in dB (-60..+6).
    pub level_b_db: f32,
    /// Path A pan (-1.0 left .. +1.0 right).
    pub pan_a: f32,
    /// Path B pan (-1.0 left .. +1.0 right).
    pub pan_b: f32,
    /// Invert Path B polarity.
    pub invert_b: bool,
}

impl Default for MixConfig {
    fn default() -> Self {
        Self {
            level_a_db: 0.0,
            level_b_db: 0.0,
            pan_a: 0.0,
            pan_b: 0.0,
            invert_b: false,
        }
    }
}

/// Rig Output stage configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Master rig output trim in dB (-24..+12).
    pub level_db: f32,
    /// Stereo output balance (-1.0..+1.0).
    pub pan: f32,
    /// Soft clip protection at 0 dBFS.
    pub limiter_enabled: bool,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            level_db: 0.0,
            pan: 0.0,
            limiter_enabled: true,
        }
    }
}

/// 4-Band Global Parametric EQ band.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EqBand {
    pub enabled: bool,
    pub freq_hz: f32,
    pub gain_db: f32,
    pub q: f32,
    /// "low_shelf", "high_shelf", "peak", "low_cut", "high_cut"
    pub mode: String,
}

/// Global 4-Band Parametric EQ configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalEqConfig {
    pub enabled: bool,
    pub master_gain_db: f32,
    pub bands: [EqBand; 4],
}

/// User-saved Global EQ preset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalEqPreset {
    pub id: String,
    pub name: String,
    pub eq: GlobalEqConfig,
}

impl Default for GlobalEqConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            master_gain_db: 0.0,
            bands: [
                EqBand { enabled: true, freq_hz: 100.0, gain_db: 0.0, q: 0.7, mode: "low_shelf".into() },
                EqBand { enabled: true, freq_hz: 400.0, gain_db: 0.0, q: 1.0, mode: "peak".into() },
                EqBand { enabled: true, freq_hz: 1600.0, gain_db: 0.0, q: 1.0, mode: "peak".into() },
                EqBand { enabled: true, freq_hz: 5500.0, gain_db: 0.0, q: 0.7, mode: "high_shelf".into() },
            ],
        }
    }
}

/// Per-slot desired state inside a Scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneSlotState {
    NoChange,
    On,
    Off,
}

pub const MIN_FOOTSWITCHES: usize = 1;
pub const MAX_FOOTSWITCHES: usize = 16;
pub const MAX_EXPRESSION_PEDALS: usize = 2;

/// Footswitch / Scene pad assignment (1 to 16 pads in Performance Mode).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootswitchAssignment {
    pub index: usize,
    pub label: String,
    /// Hex color for the LED bar (e.g. "#3ddc97").
    pub color: String,
    /// "stomp" (toggles single slot), "scene" (applies multi-slot scene), or "none".
    pub mode: String,
    /// Target slot index when mode == "stomp".
    pub target_slot: Option<usize>,
    /// Per-slot state map when mode == "scene".
    #[serde(default)]
    pub scene_slots: HashMap<usize, SceneSlotState>,
}

impl FootswitchAssignment {
    pub fn default_bank(count: usize) -> Vec<Self> {
        let count = count.clamp(MIN_FOOTSWITCHES, MAX_FOOTSWITCHES);
        let palette = [
            "#3ddc97", "#3b82f6", "#f59e0b", "#ec4899", "#a855f7", "#ef4444", "#06b6d4", "#84cc16",
            "#14b8a6", "#f97316", "#6366f1", "#eab308", "#f43f5e", "#10b981", "#0ea5e9", "#d946ef",
        ];
        (0..count)
            .map(|i| Self {
                index: i,
                label: format!("FS {}", i + 1),
                color: palette[i % palette.len()].into(),
                mode: "none".into(),
                target_slot: None,
                scene_slots: HashMap::new(),
            })
            .collect()
    }
}

fn default_exp_value() -> f32 {
    1.0
}

fn default_auto_engage_mode() -> String {
    "heel_down".into()
}

fn default_auto_engage_position() -> f32 {
    0.05
}

fn default_auto_engage_delay_ms() -> u32 {
    300
}

/// Expression pedal assignment (0 to 2 pedals per rig: EXP 1, EXP 2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpressionPedalAssignment {
    pub index: usize,
    pub label: String,
    /// Hex color for the pedal meter / accent bar.
    pub color: String,
    /// "output_level" (master output dB), "slot_param" (plugin/DSP knob), or "none".
    pub mode: String,
    /// Target slot index when mode == "slot_param".
    pub target_slot: Option<usize>,
    /// Target parameter index when mode == "slot_param".
    pub target_param: Option<usize>,
    /// Heel position (0.0..=1.0 for slot_param, or dB e.g. -48.0..=12.0 for output_level).
    pub min_value: f32,
    /// Toe position (0.0..=1.0 for slot_param, or dB e.g. -48.0..=12.0 for output_level).
    pub max_value: f32,
    /// Last normalized pedal position (0.0 = heel, 1.0 = toe).
    #[serde(default = "default_exp_value")]
    pub value: f32,
    /// Automatically engage target slot when leaving the park zone, and bypass after returning.
    #[serde(default)]
    pub auto_engage: bool,
    /// "heel_down" (bypass at heel <= position) or "toe_down" (bypass at toe >= position).
    #[serde(default = "default_auto_engage_mode")]
    pub auto_engage_mode: String,
    /// Normalized threshold (0.0..=1.0, e.g. 0.05 for heel-down or 0.95 for toe-down).
    #[serde(default = "default_auto_engage_position")]
    pub auto_engage_position: f32,
    /// Delay in milliseconds before bypassing after entering the park zone (0..=2000).
    #[serde(default = "default_auto_engage_delay_ms")]
    pub auto_engage_delay_ms: u32,
}

impl ExpressionPedalAssignment {
    pub fn default_pedal(index: usize) -> Self {
        if index == 0 {
            Self {
                index,
                label: "EXP 1".into(),
                color: "#3ddc97".into(),
                mode: "output_level".into(),
                target_slot: None,
                target_param: None,
                min_value: -48.0,
                max_value: 0.0,
                value: 1.0,
                auto_engage: false,
                auto_engage_mode: default_auto_engage_mode(),
                auto_engage_position: default_auto_engage_position(),
                auto_engage_delay_ms: default_auto_engage_delay_ms(),
            }
        } else {
            Self {
                index,
                label: format!("EXP {}", index + 1),
                color: "#3b82f6".into(),
                mode: "none".into(),
                target_slot: None,
                target_param: None,
                min_value: 0.0,
                max_value: 1.0,
                value: 0.5,
                auto_engage: false,
                auto_engage_mode: default_auto_engage_mode(),
                auto_engage_position: default_auto_engage_position(),
                auto_engage_delay_ms: default_auto_engage_delay_ms(),
            }
        }
    }
}

/// MIDI target action bound via MIDI Learn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MidiTarget {
    RigPrev,
    RigNext,
    LoadRig { rig_id: String },
    SelectSetlist { setlist_id: Option<String> },
    Footswitch { index: usize },
    ExpressionPedal { index: usize },
    SlotBypass { slot: usize },
    /// Quick-learn target: assigns an available (or auto-added, up to 16) rig footswitch to toggle
    /// `slot` and binds (or reuses) the learned MIDI trigger -> `Footswitch { index }`.
    QuickSlotFootswitch { slot: usize },
    SlotParam { slot: usize, param_index: usize, min: f32, max: f32 },
    TapTempo,
    TunerToggle,
    OutputLevel { min_db: f32, max_db: f32 },
}

/// Incoming MIDI message matcher.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MidiTrigger {
    Cc { channel: u8, controller: u8 },
    Note { channel: u8, note: u8 },
    ProgramChange { channel: u8, program: u8 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MidiBinding {
    pub id: String,
    pub label: String,
    pub trigger: MidiTrigger,
    pub target: MidiTarget,
}

/// Complete saved Guitar Rig document (`.rig.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rig {
    pub id: String,
    pub name: String,
    pub color: String,
    pub tempo_bpm: f32,
    #[serde(default)]
    pub routing: RoutingTopology,
    #[serde(default)]
    pub input: InputConfig,
    #[serde(default)]
    pub mix: MixConfig,
    #[serde(default)]
    pub output: OutputConfig,
    /// When true, switching into this rig flushes all delay/reverb tails from the previous rig.
    #[serde(default)]
    pub clear_spillover: bool,
    /// Optional default DI loop WAV associated with this rig (portable relative path like
    /// `"di/Short Rhythm.wav"` or absolute path). Auto-selected when loading this rig if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_di_wav: Option<String>,
    /// Fixed 12-slot signal chain (None = empty slot).
    pub slots: Vec<Option<SlotBlock>>,
    #[serde(default)]
    pub footswitches: Vec<FootswitchAssignment>,
    #[serde(default)]
    pub expression_pedals: Vec<ExpressionPedalAssignment>,
    #[serde(default)]
    pub updated_at: DateTime<Utc>,
}

impl Rig {
    pub fn new_empty(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            color: "#3ddc97".into(),
            tempo_bpm: 120.0,
            routing: RoutingTopology::Straight,
            input: InputConfig::default(),
            mix: MixConfig::default(),
            output: OutputConfig::default(),
            clear_spillover: false,
            default_di_wav: None,
            slots: vec![None; DEFAULT_SLOTS],
            footswitches: FootswitchAssignment::default_bank(6),
            expression_pedals: Vec::new(),
            updated_at: Utc::now(),
        }
    }

    /// Ensure invariants (slot count, 1..=10 footswitches, 0..=2 expression pedals).
    pub fn normalize(&mut self) {
        if self.slots.len() < MIN_SLOTS {
            self.slots.resize(MIN_SLOTS, None);
        } else if self.slots.len() > MAX_SLOTS {
            self.slots.truncate(MAX_SLOTS);
        }
        self.routing = RoutingTopology::Straight;
        if self.footswitches.is_empty() {
            self.footswitches = FootswitchAssignment::default_bank(6);
        } else if self.footswitches.len() > MAX_FOOTSWITCHES {
            self.footswitches.truncate(MAX_FOOTSWITCHES);
        }
        for (i, fs) in self.footswitches.iter_mut().enumerate() {
            fs.index = i;
        }
        if self.expression_pedals.len() > MAX_EXPRESSION_PEDALS {
            self.expression_pedals.truncate(MAX_EXPRESSION_PEDALS);
        }
        for (i, ep) in self.expression_pedals.iter_mut().enumerate() {
            ep.index = i;
            ep.value = ep.value.clamp(0.0, 1.0);
            ep.auto_engage_position = ep.auto_engage_position.clamp(0.0, 1.0);
            ep.auto_engage_delay_ms = ep.auto_engage_delay_ms.min(2000);
            if ep.auto_engage_mode != "heel_down" && ep.auto_engage_mode != "toe_down" {
                ep.auto_engage_mode = default_auto_engage_mode();
            }
        }
        self.tempo_bpm = self.tempo_bpm.clamp(30.0, 260.0);
    }
}

/// Ordered collection of Rigs (`.setlist.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Setlist {
    pub id: String,
    pub name: String,
    pub rig_ids: Vec<String>,
}

fn default_midi_pc_mode() -> String {
    "setlist".into()
}

fn default_ui_mode() -> String {
    "advanced".into()
}

fn default_true() -> bool {
    true
}

/// Configurable visibility profile for Simple or Advanced UI mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiVisibilityConfig {
    /// Collapse configuration buttons (Audio, MIDI, EQ, Tempo, LAN, Controls, Theme, Save As) into a single Menu dropdown.
    #[serde(default)]
    pub compact_top_menu: bool,
    /// Show secondary labels/badges on signal chain plugin slots (format, quality, FS badge, hint, Trim Empty).
    #[serde(default = "default_true")]
    pub show_slot_badges: bool,
    /// Show the DI Loop audition/record strip in the signal chain toolbar.
    #[serde(default = "default_true")]
    pub show_di_loop: bool,
    /// Show level meters (toolbar meters, per-slot IN/OUT meter + Unity Match, IN/OUT meter cards).
    #[serde(default = "default_true")]
    pub show_meters: bool,
    /// Show the live CPU usage pill & per-slot profiler.
    #[serde(default = "default_true")]
    pub show_cpu: bool,
    /// Show Preset controls (factory preset dropdown & ★ Presets button) in the block editor.
    #[serde(default = "default_true")]
    pub show_editor_presets: bool,
    /// Show slot navigation & management buttons (<, >, + Before, + After, Clear, Remove Slot) in the block editor.
    #[serde(default = "default_true")]
    pub show_editor_slot_nav: bool,
    /// Show Map Knobs / Reset Names buttons in the block editor.
    #[serde(default = "default_true")]
    pub show_map_knobs: bool,
    /// Show the Slot EQ & Mix Strip section in the block editor.
    #[serde(default = "default_true")]
    pub show_slot_strip: bool,
}

impl UiVisibilityConfig {
    pub fn advanced_default() -> Self {
        Self {
            compact_top_menu: false,
            show_slot_badges: true,
            show_di_loop: true,
            show_meters: true,
            show_cpu: true,
            show_editor_presets: true,
            show_editor_slot_nav: true,
            show_map_knobs: true,
            show_slot_strip: true,
        }
    }

    pub fn simple_default() -> Self {
        Self {
            compact_top_menu: true,
            show_slot_badges: false,
            show_di_loop: false,
            show_meters: false,
            show_cpu: false,
            show_editor_presets: false,
            show_editor_slot_nav: false,
            show_map_knobs: false,
            show_slot_strip: false,
        }
    }
}

impl Default for UiVisibilityConfig {
    fn default() -> Self {
        Self::advanced_default()
    }
}

/// Separate persisted UI visibility profiles for Advanced and Simple modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiProfilesConfig {
    #[serde(default = "UiVisibilityConfig::advanced_default")]
    pub advanced: UiVisibilityConfig,
    #[serde(default = "UiVisibilityConfig::simple_default")]
    pub simple: UiVisibilityConfig,
}

impl Default for UiProfilesConfig {
    fn default() -> Self {
        Self {
            advanced: UiVisibilityConfig::advanced_default(),
            simple: UiVisibilityConfig::simple_default(),
        }
    }
}

/// Persistent application settings (`config.json`).
/// User-defined plugin substitution rule applied during cross-platform rig sync
/// (e.g. mapping a macOS-only AU plugin to a Linux VST3, LV2, or built-in DSP block)
/// to an installed Linux VST3, LV2, or built-in block).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginSubstitutionRule {
    /// Source plugin display name (matched case-insensitively on alphanumeric characters).
    pub source_name: String,
    /// Optional source format filter (`None` matches any format: AU, VST3, LV2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_format: Option<PluginFormat>,
    /// Target local plugin UID on this device (e.g. `"vst3:..."`, `"lv2:..."`, `"builtin:reverb"`).
    pub target_uid: String,
    /// Cached target display name for UI display.
    #[serde(default)]
    pub target_name: String,
    /// Cached target format badge for UI display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_format: Option<PluginFormat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub input_channel: usize,
    pub sample_rate: u32,
    pub buffer_size: u32,
    /// ALSA hardware periods per buffer (2, 3, or 4) for Direct ALSA on Linux (default 2).
    #[serde(default = "default_periods")]
    pub periods: u32,
    pub midi_input_port: Option<String>,
    pub lan_enabled: bool,
    pub lan_port: u16,
    pub theme: String,
    #[serde(default)]
    pub global_eq: GlobalEqConfig,
    #[serde(default)]
    pub global_eq_presets: Vec<GlobalEqPreset>,
    #[serde(default)]
    pub midi_bindings: Vec<MidiBinding>,
    /// Program Change auto-recall mode: "setlist", "all_rigs", or "bindings_only".
    #[serde(default = "default_midi_pc_mode")]
    pub midi_pc_mode: String,
    /// MIDI channel filter for Program Change auto-recall (0 = Omni, 1..=16 = specific channel).
    #[serde(default)]
    pub midi_pc_channel: u8,
    pub last_rig_id: Option<String>,
    pub last_setlist_id: Option<String>,
    #[serde(default)]
    pub test_wav_path: Option<String>,
    /// Last up to 7 played dry DI `.wav` loop file paths (newest first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_di_wavs: Vec<String>,
    #[serde(default)]
    pub favorite_plugins: Vec<String>,
    #[serde(default)]
    pub recent_plugins: Vec<String>,
    /// Optional global per-plugin parameter control type overrides (plugin UID -> param index -> override).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub plugin_param_overrides: HashMap<String, HashMap<usize, ParamOverride>>,
    /// User-configured library folders scanned for `.nam` amp captures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nam_library_dirs: Vec<String>,
    /// User-configured library folders scanned for `.wav` cabinet impulse responses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ir_library_dirs: Vec<String>,
    /// User-favorited `.nam` / `.wav` capture file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favorite_captures: Vec<String>,
    /// Most-recently loaded `.nam` / `.wav` capture file paths (newest first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_captures: Vec<String>,
    /// Enable live level meters (toolbar, stereo popover, IN/OUT panels, per-slot meters).
    /// Disable to eliminate all metering DSP & WebView repaint overhead on low-power machines.
    #[serde(default = "default_meters_enabled")]
    pub meters_enabled: bool,
    /// Active UI mode: "advanced" (full studio interface) or "simple" (streamlined pedalboard).
    #[serde(default = "default_ui_mode")]
    pub ui_mode: String,
    /// Independent visibility configurations for the Advanced and Simple UI modes.
    #[serde(default)]
    pub ui_profiles: UiProfilesConfig,
    /// Last connected LAN sync peer URL (e.g. "http://rig-unit.local:8787").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_peer_url: Option<String>,
    /// User-defined cross-platform plugin substitution rules applied when importing synced rigs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync_plugin_substitutions: Vec<PluginSubstitutionRule>,
}

impl AppConfig {
    pub fn active_ui_visibility(&self) -> &UiVisibilityConfig {
        if self.ui_mode == "simple" {
            &self.ui_profiles.simple
        } else {
            &self.ui_profiles.advanced
        }
    }
}

fn default_meters_enabled() -> bool {
    true
}

fn default_periods() -> u32 {
    2
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            input_channel: 0,
            sample_rate: 48000,
            buffer_size: 128,
            periods: 2,
            midi_input_port: None,
            lan_enabled: true,
            lan_port: 8787,
            theme: "dark".into(),
            global_eq: GlobalEqConfig::default(),
            global_eq_presets: Vec::new(),
            midi_bindings: Vec::new(),
            midi_pc_mode: default_midi_pc_mode(),
            midi_pc_channel: 0,
            last_rig_id: None,
            last_setlist_id: None,
            test_wav_path: None,
            recent_di_wavs: Vec::new(),
            favorite_plugins: Vec::new(),
            recent_plugins: Vec::new(),
            plugin_param_overrides: HashMap::new(),
            nam_library_dirs: Vec::new(),
            ir_library_dirs: Vec::new(),
            favorite_captures: Vec::new(),
            recent_captures: Vec::new(),
            meters_enabled: true,
            ui_mode: default_ui_mode(),
            ui_profiles: UiProfilesConfig::default(),
            sync_peer_url: None,
            sync_plugin_substitutions: Vec::new(),
        }
    }
}

/// Per-slot input/output metering snapshot in dBFS for gain-staging inside the block editor.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct SlotMeterLevel {
    pub in_rms_db: f32,
    pub in_peak_db: f32,
    pub out_rms_db: f32,
    pub out_peak_db: f32,
}

/// Live audio telemetry streamed to UI clients at ~30 fps.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetryFrame {
    pub input_rms_db: f32,
    pub input_peak_db: f32,
    pub output_rms_db: f32,
    pub output_peak_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub input_l_rms_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub input_r_rms_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub input_l_peak_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub input_r_peak_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub output_l_rms_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub output_r_rms_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub output_l_peak_db: f32,
    #[serde(default = "default_neg_inf_db")]
    pub output_r_peak_db: f32,
    pub gate_open: bool,
    pub cpu_percent: f32,
    pub xruns: u64,
    #[serde(default)]
    pub dsp_overruns: u64,
    #[serde(default)]
    pub lock_skips: u64,
    #[serde(default)]
    pub ring_underruns: u64,
    pub sample_rate: u32,
    pub buffer_size: u32,
    pub latency_ms: f32,
    pub audio_running: bool,
    pub tuner: TunerReading,
    /// Optional 64-bin log-spaced post-EQ spectrum (20 Hz..20 kHz, dBFS) streamed while Global EQ is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectrum_db: Option<Vec<f32>>,
    /// Optional per-slot DSP CPU utilization (% of audio buffer budget) streamed while CPU profiler is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_cpu_pct: Option<Vec<f32>>,
    /// Per-slot pre/post RMS and peak levels in dBFS for gain-staging.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slot_meters: Vec<SlotMeterLevel>,
}

fn default_neg_inf_db() -> f32 {
    -96.0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TunerReading {
    pub active: bool,
    pub frequency_hz: f32,
    pub note_name: String,
    pub octave: i32,
    pub cents: f32,
    pub confidence: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_category_inference() {
        assert_eq!(PluginCategory::infer("Classic Tube Amp", "Acme Audio"), PluginCategory::Amp);
        assert_eq!(PluginCategory::infer("Stereo Tape Delay", "Acme Audio"), PluginCategory::Delay);
        assert_eq!(PluginCategory::infer("Impulse Cab Loader", "Acme Audio"), PluginCategory::Cab);
        assert_eq!(PluginCategory::infer("Lush Hall Reverb", "Acme Audio"), PluginCategory::Reverb);
        assert_eq!(PluginCategory::infer("MCompressor", "MeldaProduction"), PluginCategory::Dynamics);
    }

    #[test]
    fn test_rig_roundtrip_json() {
        let mut rig = Rig::new_empty("Crunch Lead");
        rig.routing = RoutingTopology::MiddleSplit442;
        rig.slots[0] = Some(SlotBlock {
            plugin_uid: "builtin:boost".into(),
            name: "Clean Boost".into(),
            custom_name: Some("Morning Glory".into()),
            custom_category: Some(PluginCategory::Distortion),
            custom_color: Some("#f59e0b".into()),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Distortion,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([(0, 0.5)]),
            pinned_params: vec![0],
            param_labels: HashMap::from([(0, "Boost Level".into())]),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        let json = serde_json::to_string_pretty(&rig).unwrap();
        let parsed: Rig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, "Crunch Lead");
        assert_eq!(parsed.routing, RoutingTopology::MiddleSplit442);
        assert_eq!(parsed.slots.len(), DEFAULT_SLOTS);
        assert!(parsed.slots[0].is_some());
        assert_eq!(parsed.slots[0].as_ref().unwrap().display_name(), "Morning Glory");
    }
}
