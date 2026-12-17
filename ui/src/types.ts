export type PluginFormat = "builtin" | "au" | "vst3" | "lv2";
export type PluginCategory =
  | "dynamics"
  | "distortion"
  | "amp"
  | "cab"
  | "eq"
  | "modulation"
  | "delay"
  | "reverb"
  | "pitch"
  | "utility"
  | "other";

export type RoutingTopology =
  | "straight"
  | "middle_split442"
  | "middle_split333"
  | "middle_split522"
  | "immediate_split";

export interface PluginDescriptor {
  uid: string;
  name: string;
  manufacturer: string;
  format: PluginFormat;
  category: PluginCategory;
  path: string;
  version: string;
  is_instrument: boolean;
  has_gui: boolean;
  favorite: boolean;
}

export interface ParameterDescriptor {
  index: number;
  name: string;
  min: number;
  max: number;
  default_value: number;
  value: number;
  unit: string;
  is_toggle: boolean;
  kind?: "continuous" | "toggle" | "choice" | string;
  value_strings?: string[];
  value_norms?: number[];
  display_value?: string | null;
}

export interface PluginPresetInfo {
  index: number;
  name: string;
  preset_number: number;
}

export interface SlotStrip {
  mix: number;
  input_gain_db?: number;
  level_db: number;
  phase_l: boolean;
  phase_r: boolean;
  eq_enabled: boolean;
  low_cut_hz: number;
  high_cut_hz: number;
  mid_freq_hz: number;
  mid_gain_db: number;
  mid_q: number;
}

export interface ParamOverride {
  kind: "" | "continuous" | "toggle" | "choice";
  value_strings?: string[];
  value_norms?: number[];
}

export interface SlotBlock {
  plugin_uid: string;
  name: string;
  custom_name?: string | null;
  custom_category?: PluginCategory | null;
  custom_color?: string | null;
  manufacturer: string;
  format: PluginFormat;
  category: PluginCategory;
  enabled: boolean;
  lane: number;
  strip: SlotStrip;
  params: Record<string, number>;
  pinned_params: number[];
  param_labels?: Record<string, string>;
  param_overrides?: Record<string, ParamOverride>;
  state_b64?: string | null;
  file_path?: string | null;
  preset_name?: string | null;
}

export function slotDisplayName(block: Pick<SlotBlock, "name" | "custom_name">): string {
  const custom = block.custom_name?.trim();
  return custom ? custom : block.name;
}

export function slotDisplayCategory(block: Pick<SlotBlock, "category" | "custom_category">): PluginCategory {
  return block.custom_category || block.category;
}

export interface InputConfig {
  gain_db: number;
  mono_to_stereo: boolean;
  gate_enabled: boolean;
  gate_threshold_db: number;
  gate_release_ms: number;
}

export interface MixConfig {
  level_a_db: number;
  level_b_db: number;
  pan_a: number;
  pan_b: number;
  invert_b: boolean;
}

export interface OutputConfig {
  level_db: number;
  pan: number;
  limiter_enabled: boolean;
}

export interface EqBand {
  enabled: boolean;
  freq_hz: number;
  gain_db: number;
  q: number;
  mode: string;
}

export interface GlobalEqConfig {
  enabled: boolean;
  master_gain_db: number;
  bands: EqBand[];
}

export interface GlobalEqPreset {
  id: string;
  name: string;
  eq: GlobalEqConfig;
}

export type SceneSlotState = "no_change" | "on" | "off";

export interface FootswitchAssignment {
  index: number;
  label: string;
  color: string;
  mode: "stomp" | "scene" | "none" | string;
  target_slot: number | null;
  scene_slots: Record<string, SceneSlotState>;
}

export interface ExpressionPedalAssignment {
  index: number;
  label: string;
  color: string;
  mode: "output_level" | "slot_param" | "none" | string;
  target_slot: number | null;
  target_param: number | null;
  min_value: number;
  max_value: number;
  value: number;
  auto_engage?: boolean;
  auto_engage_mode?: "heel_down" | "toe_down" | string;
  auto_engage_position?: number;
  auto_engage_delay_ms?: number;
}

export interface Rig {
  id: string;
  name: string;
  color: string;
  tempo_bpm: number;
  routing: RoutingTopology;
  input: InputConfig;
  mix: MixConfig;
  output: OutputConfig;
  clear_spillover?: boolean;
  slots: (SlotBlock | null)[];
  footswitches: FootswitchAssignment[];
  expression_pedals?: ExpressionPedalAssignment[];
  default_di_wav?: string | null;
  updated_at: string;
}

export interface Setlist {
  id: string;
  name: string;
  rig_ids: string[];
}

export interface IrPreviewInfo {
  source_name: string;
  is_external: boolean;
  duration_secs: number;
  sample_rate: number;
  source_sample_rate: number;
  channels: number;
  peaks_l: number[];
  peaks_r: number[];
}

export interface SlotRuntimeDto {
  slot: number;
  params: ParameterDescriptor[];
  presets: PluginPresetInfo[];
  has_gui: boolean;
  ir_preview?: IrPreviewInfo | null;
}

export interface RigSummaryDto {
  id: string;
  name: string;
  color: string;
  tempo_bpm: number;
  routing: RoutingTopology;
  slot_count: number;
  has_draft?: boolean;
}

export interface HistoryEntry {
  index: number;
  label: string;
  timestamp: string;
  is_current: boolean;
}

export interface HistorySummaryDto {
  can_undo: boolean;
  can_redo: boolean;
  dirty: boolean;
  comparing_original: boolean;
  draft_saved_at?: string | null;
  restored_from_draft?: boolean;
  entries: HistoryEntry[];
}

export interface AudioDeviceInfo {
  name: string;
  channels: number;
  is_default: boolean;
  supported_sample_rates: number[];
}

export interface AudioDevices {
  inputs: AudioDeviceInfo[];
  outputs: AudioDeviceInfo[];
}

export interface MidiPortInfo {
  index: number;
  name: string;
}

export interface MidiEventMsg {
  trigger: { kind: string; channel: number; controller?: number; note?: number; program?: number };
  value: number;
  raw_value: number;
  description: string;
}

export interface MidiBinding {
  id: string;
  label: string;
  trigger: MidiEventMsg["trigger"];
  target: Record<string, unknown>;
}

export type UiMode = "advanced" | "simple";

export interface UiVisibilityConfig {
  compact_top_menu: boolean;
  show_slot_badges: boolean;
  show_di_loop: boolean;
  show_meters: boolean;
  show_cpu: boolean;
  show_editor_presets: boolean;
  show_editor_slot_nav: boolean;
  show_map_knobs: boolean;
  show_slot_strip: boolean;
}

export interface UiProfilesConfig {
  advanced: UiVisibilityConfig;
  simple: UiVisibilityConfig;
}

export interface PluginSubstitutionRule {
  source_name: string;
  source_format?: PluginFormat | null;
  target_uid: string;
  target_name?: string;
  target_format?: PluginFormat | null;
}

export interface AppConfig {
  input_device: string | null;
  output_device: string | null;
  input_channel: number;
  sample_rate: number;
  buffer_size: number;
  periods?: number;
  midi_input_port: string | null;
  lan_enabled: boolean;
  lan_port: number;
  theme: string;
  global_eq: GlobalEqConfig;
  global_eq_presets?: GlobalEqPreset[];
  midi_bindings: MidiBinding[];
  midi_pc_mode?: "setlist" | "all_rigs" | "bindings_only" | string;
  midi_pc_channel?: number;
  last_rig_id: string | null;
  last_setlist_id: string | null;
  test_wav_path?: string | null;
  recent_di_wavs?: string[];
  favorite_plugins?: string[];
  recent_plugins?: string[];
  plugin_param_overrides?: Record<string, Record<string, ParamOverride>>;
  nam_library_dirs?: string[];
  ir_library_dirs?: string[];
  favorite_captures?: string[];
  recent_captures?: string[];
  meters_enabled?: boolean;
  ui_mode?: UiMode | string;
  ui_profiles?: UiProfilesConfig;
  sync_peer_url?: string | null;
  sync_plugin_substitutions?: PluginSubstitutionRule[];
}

export interface LanInfoDto {
  enabled: boolean;
  port: number;
  host_ip: string;
  editor_url: string;
  perform_url: string;
  qr_perform_svg: string;
  qr_editor_svg: string;
}

export interface TunerReading {
  active: boolean;
  frequency_hz: number;
  note_name: string;
  octave: number;
  cents: number;
  confidence: number;
}

export interface SlotMeterLevel {
  in_rms_db: number;
  in_peak_db: number;
  out_rms_db: number;
  out_peak_db: number;
}

export interface TelemetryFrame {
  input_rms_db: number;
  input_peak_db: number;
  output_rms_db: number;
  output_peak_db: number;
  input_l_rms_db?: number;
  input_r_rms_db?: number;
  input_l_peak_db?: number;
  input_r_peak_db?: number;
  output_l_rms_db?: number;
  output_r_rms_db?: number;
  output_l_peak_db?: number;
  output_r_peak_db?: number;
  gate_open: boolean;
  cpu_percent: number;
  xruns: number;
  dsp_overruns?: number;
  lock_skips?: number;
  ring_underruns?: number;
  sample_rate: number;
  buffer_size: number;
  latency_ms: number;
  audio_running: boolean;
  tuner: TunerReading;
  spectrum_db?: number[];
  slot_cpu_pct?: number[];
  slot_meters?: SlotMeterLevel[];
}

export type TestGuitarStyle = "rock" | "country" | "fingerstyle" | "swells" | "slide" | "custom_wav";

export interface RecentDiWavDto {
  name: string;
  path: string;
}

export interface BlockPresetSummary {
  id: string;
  name: string;
  plugin_uid: string;
  plugin_name: string;
  category: PluginCategory;
  format: PluginFormat;
  created_at: string;
}

export interface FullStateDto {
  rig: Rig;
  slot_runtimes: (SlotRuntimeDto | null)[];
  rigs: RigSummaryDto[];
  setlists: Setlist[];
  active_setlist_id: string | null;
  history: HistorySummaryDto;
  config: AppConfig;
  audio_devices: AudioDevices;
  midi_ports: MidiPortInfo[];
  midi_connected: string | null;
  midi_learn_target: Record<string, unknown> | null;
  last_midi: MidiEventMsg | null;
  tuner_active: boolean;
  test_tone: boolean;
  test_style: TestGuitarStyle;
  test_wav_name: string | null;
  test_wav_path: string | null;
  recent_di_wavs?: RecentDiWavDto[];
  di_recording: boolean;
  di_recording_secs: number;
  active_scene: number | null;
  lan: LanInfoDto;
  eq_curve: [number, number][];
  clipboard_plugin_uid?: string | null;
  clipboard_plugin_name?: string | null;
  block_presets?: BlockPresetSummary[];
}
