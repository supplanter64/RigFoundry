use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use qrcode::{render::svg, QrCode};
use rig_audio::{
    save_di_wav, AudioDevices, AudioEngine, AudioStreamConfig, CustomWavClip, MidiEventMsg,
    MidiManager, MidiPortInfo, TestGuitarStyle,
};
use rig_core::{
    AppConfig, BlockPreset, BlockPresetSummary, ExpressionPedalAssignment, FootswitchAssignment,
    GlobalEqConfig, GlobalEqPreset, HistoryEntry, InputConfig, IrPreviewInfo, MidiBinding,
    MidiTarget, MidiTrigger, MixConfig, OutputConfig, ParamOverride, ParameterDescriptor,
    PluginCategory, PluginDescriptor, PluginFormat, PluginPresetInfo, Rig, RigHistory,
    RoutingTopology, SceneSlotState, Setlist, SlotBlock, SlotStrip, Storage, TelemetryFrame,
    UiProfilesConfig, MAX_EXPRESSION_PEDALS, MAX_FOOTSWITCHES, MAX_SLOTS, MIN_SLOTS,
};
use rig_dsp::{
    compute_eq_curve, ChromaticTuner, DspCommand, SharedProcessor, SlotRole, SpectrumAnalyzer,
    SPECTRUM_FFT_SIZE, TUNER_WINDOW_SIZE,
};
use rig_plugins::PluginHost;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{info, warn};
use uuid::Uuid;

const WARM_POOL_CAPACITY: usize = 24;

#[derive(Clone)]
struct CachedSlotRuntime {
    params: Vec<ParameterDescriptor>,
    presets: Vec<PluginPresetInfo>,
    has_gui: bool,
    gui_open_flag: Option<Arc<AtomicBool>>,
    ui_controller: Option<Arc<dyn rig_dsp::PluginUiController>>,
    ir_preview: Option<IrPreviewInfo>,
}

impl CachedSlotRuntime {
    fn from_processor(proc: &dyn rig_dsp::AudioProcessor) -> Self {
        Self {
            params: proc.parameters(),
            presets: proc.presets(),
            has_gui: proc.supports_native_gui(),
            gui_open_flag: proc.gui_open_flag(),
            ui_controller: proc.ui_controller(),
            ir_preview: proc.ir_preview(),
        }
    }
}

#[derive(Clone)]
struct SlotMeta {
    uid: String,
    sample_rate: u32,
    max_block_size: usize,
    file_path: Option<String>,
    /// Deterministic hash of the block's loaded state (state_b64 + params + file_path),
    /// allowing instant zero-warp reuse when an already-settled instance matches.
    state_hash: Option<u64>,
    /// Cached runtime metadata (params, presets, gui_open flag) so `full_state()` and
    /// background GUI polling never lock live audio-thread processors unnecessarily.
    runtime: Option<Arc<CachedSlotRuntime>>,
}

struct WarmPluginEntry {
    meta: SlotMeta,
    processor: SharedProcessor,
}

fn should_pool_uid(uid: &str) -> bool {
    !uid.starts_with("builtin:")
        || uid == "builtin:nam"
        || uid == "builtin:ir_cab"
        || uid == "builtin:conv_reverb"
}

fn compute_slot_state_hash(block: &SlotBlock) -> u64 {
    // Stable FNV-1a 64-bit hash over uid + state_b64 + file_path + sorted params
    let mut h: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    };
    feed(block.plugin_uid.as_bytes());
    if let Some(ref st) = block.state_b64 {
        feed(b"S");
        feed(st.as_bytes());
    }
    if let Some(ref fp) = block.file_path {
        feed(b"F");
        feed(fp.as_bytes());
    }
    let mut pairs: Vec<(usize, u32)> = block
        .params
        .iter()
        .map(|(&k, &v)| (k, (v * 10000.0).round() as i32 as u32))
        .collect();
    pairs.sort_unstable_by_key(|&(k, _)| k);
    for (k, vq) in pairs {
        feed(&(k as u32).to_le_bytes());
        feed(&vq.to_le_bytes());
    }
    h
}

/// Process silent blocks off the audio thread so delay-time / reverb-size parameter smoothers
/// converge completely BEFORE the plugin enters live audio (eliminating 1–2s pitch warping).
fn settle_plugin_smoothers(
    proc: &mut dyn rig_dsp::AudioProcessor,
    sample_rate: u32,
    max_audio_ms: u32,
    max_wall_ms: u64,
) {
    let chunk: usize = 256;
    let target_samples = ((max_audio_ms as f64 * 0.001) * (sample_rate.max(8000) as f64)) as usize;
    if target_samples == 0 {
        return;
    }
    let zeros = [0.0_f32; 256];
    let mut out_l = [0.0_f32; 256];
    let mut out_r = [0.0_f32; 256];
    let t0 = std::time::Instant::now();
    let deadline = std::time::Duration::from_millis(max_wall_ms);
    let mut done = 0usize;
    while done < target_samples {
        proc.process(&zeros[..chunk], &zeros[..chunk], &mut out_l[..chunk], &mut out_r[..chunk]);
        done += chunk;
        if t0.elapsed() >= deadline {
            break;
        }
    }
}

pub type MainThreadRunner = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotRuntimeDto {
    pub slot: usize,
    pub params: Vec<ParameterDescriptor>,
    pub presets: Vec<PluginPresetInfo>,
    pub has_gui: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_preview: Option<IrPreviewInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistorySummaryDto {
    pub can_undo: bool,
    pub can_redo: bool,
    pub dirty: bool,
    pub comparing_original: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_saved_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub restored_from_draft: bool,
    pub entries: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanInfoDto {
    pub enabled: bool,
    pub port: u16,
    pub host_ip: String,
    pub editor_url: String,
    pub perform_url: String,
    pub qr_perform_svg: String,
    pub qr_editor_svg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentDiWavDto {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullStateDto {
    pub rig: Rig,
    pub slot_runtimes: Vec<Option<SlotRuntimeDto>>,
    pub rigs: Vec<RigSummaryDto>,
    pub setlists: Vec<Setlist>,
    pub active_setlist_id: Option<String>,
    pub history: HistorySummaryDto,
    pub config: AppConfig,
    pub audio_devices: AudioDevices,
    pub midi_ports: Vec<MidiPortInfo>,
    pub midi_connected: Option<String>,
    pub midi_learn_target: Option<MidiTarget>,
    pub last_midi: Option<MidiEventMsg>,
    pub tuner_active: bool,
    pub test_tone: bool,
    pub test_style: String,
    pub test_wav_name: Option<String>,
    pub test_wav_path: Option<String>,
    pub recent_di_wavs: Vec<RecentDiWavDto>,
    pub di_recording: bool,
    pub di_recording_secs: f32,
    pub active_scene: Option<usize>,
    pub lan: LanInfoDto,
    pub eq_curve: Vec<(f32, f32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_plugin_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_plugin_name: Option<String>,
    #[serde(default)]
    pub block_presets: Vec<BlockPresetSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RigSummaryDto {
    pub id: String,
    pub name: String,
    pub color: String,
    pub tempo_bpm: f32,
    pub routing: RoutingTopology,
    pub slot_count: usize,
    #[serde(default)]
    pub has_draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    StateChanged,
    ParamSync { slot: usize, updates: Vec<(usize, f32)> },
    Telemetry(TelemetryFrame),
    MidiEvent(MidiEventMsg),
    Toast { message: String, ok: bool },
}

pub struct RigEngine {
    pub storage: Storage,
    pub config: Mutex<AppConfig>,
    pub plugin_host: Arc<PluginHost>,
    audio: Mutex<AudioEngine>,
    midi: Mutex<MidiManager>,
    pub(crate) rigs: Mutex<Vec<Rig>>,
    pub(crate) setlists: Mutex<Vec<Setlist>>,
    pub(crate) active_rig: Mutex<Rig>,
    active_setlist_id: Mutex<Option<String>>,
    history: Mutex<RigHistory>,
    draft_pending_since: Mutex<Option<std::time::Instant>>,
    active_draft_saved_at: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
    active_restored_from_draft: AtomicBool,
    slot_processors: Mutex<Vec<Option<SharedProcessor>>>,
    slot_meta: Mutex<Vec<Option<SlotMeta>>>,
    warm_plugin_pool: Mutex<VecDeque<WarmPluginEntry>>,
    rig_switch_lock: Mutex<()>,
    prewarm_gen: AtomicU64,
    prewarm_running: AtomicBool,
    tuner_active: AtomicBool,
    tuner_mute: AtomicBool,
    tuner_analyzer: Mutex<ChromaticTuner>,
    spectrum_active: AtomicBool,
    cpu_profiler_active: AtomicBool,
    meters_enabled: AtomicBool,
    spectrum_analyzer: Mutex<SpectrumAnalyzer>,
    active_scene: Mutex<Option<usize>>,
    midi_learn_target: Arc<Mutex<Option<MidiTarget>>>,
    last_midi: Arc<Mutex<Option<MidiEventMsg>>>,
    events_tx: broadcast::Sender<ServerEvent>,
    main_thread_runner: Mutex<Option<MainThreadRunner>>,
    close_window_handler: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    recent_host_param_writes: Mutex<HashMap<(usize, usize), std::time::Instant>>,
    midi_tap_times: Mutex<Vec<std::time::Instant>>,
    midi_tap_last_nonzero: Mutex<Option<std::time::Instant>>,
    di_recording_buf: Mutex<Option<(u32, Vec<f32>, Vec<f32>)>>,
    exp_parked_since: Mutex<[Option<std::time::Instant>; MAX_EXPRESSION_PEDALS]>,
    slot_clipboard: Mutex<Option<SlotBlock>>,
    block_presets: Mutex<Vec<BlockPresetSummary>>,
    pub(crate) instance_id: String,
    pub(crate) discovered_peers: Mutex<HashMap<String, crate::sync::DiscoveredPeer>>,
}

impl RigEngine {
    pub fn new(storage: Storage) -> Result<Arc<Self>> {
        let mut cfg = storage.load_config();
        let starter_rig = storage.ensure_starter_data()?;
        let rigs = storage.list_rigs()?;
        let setlists = storage.list_setlists()?;
        let block_presets: Vec<BlockPresetSummary> = storage
            .list_block_presets()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.summary())
            .collect();
        let cached_plugins = storage.load_plugin_catalog();
        let plugin_host = Arc::new(PluginHost::new(cached_plugins));

        let initial_rig = cfg
            .last_rig_id
            .as_deref()
            .and_then(|id| rigs.iter().find(|r| r.id == id).cloned())
            .unwrap_or(starter_rig);

        let (live_initial_rig, initial_history, initial_draft_saved_at, initial_restored_from_draft) =
            match storage.load_rig_draft(&initial_rig.id) {
                Ok(Some(draft_rig)) => {
                    info!(
                        "Restored autosaved draft for rig '{}' ({})",
                        draft_rig.name, draft_rig.id
                    );
                    let ts = draft_rig.updated_at;
                    let hist = RigHistory::from_draft(initial_rig.clone(), draft_rig.clone());
                    (draft_rig, hist, Some(ts), true)
                }
                _ => {
                    let hist = RigHistory::new(initial_rig.clone());
                    (initial_rig.clone(), hist, None, false)
                }
            };

        let initial_setlist = cfg
            .last_setlist_id
            .clone()
            .filter(|id| setlists.iter().any(|s| &s.id == id))
            .or_else(|| setlists.first().map(|s| s.id.clone()));

        cfg.last_rig_id = Some(live_initial_rig.id.clone());
        cfg.last_setlist_id = initial_setlist.clone();

        let audio_cfg = AudioStreamConfig {
            input_device: cfg.input_device.clone(),
            output_device: cfg.output_device.clone(),
            input_channel: cfg.input_channel,
            sample_rate: cfg.sample_rate,
            buffer_size: cfg.buffer_size,
            periods: cfg.periods.clamp(2, 4),
        };
        let audio = match AudioEngine::start(audio_cfg) {
            Ok(a) => a,
            Err(e) => {
                warn!("AudioEngine failed to start ({}); running in dummy mode", e);
                AudioEngine::dummy()
            }
        };

        let (events_tx, _) = broadcast::channel(128);
        let engine = Arc::new(Self {
            storage,
            config: Mutex::new(cfg.clone()),
            plugin_host,
            audio: Mutex::new(audio),
            midi: Mutex::new(MidiManager::default()),
            rigs: Mutex::new(rigs),
            setlists: Mutex::new(setlists),
            active_rig: Mutex::new(live_initial_rig.clone()),
            active_setlist_id: Mutex::new(initial_setlist),
            history: Mutex::new(initial_history),
            draft_pending_since: Mutex::new(None),
            active_draft_saved_at: Mutex::new(initial_draft_saved_at),
            active_restored_from_draft: AtomicBool::new(initial_restored_from_draft),
            slot_processors: Mutex::new(vec![None; MAX_SLOTS]),
            slot_meta: Mutex::new(vec![None; MAX_SLOTS]),
            warm_plugin_pool: Mutex::new(VecDeque::new()),
            rig_switch_lock: Mutex::new(()),
            prewarm_gen: AtomicU64::new(0),
            prewarm_running: AtomicBool::new(false),
            tuner_active: AtomicBool::new(false),
            tuner_mute: AtomicBool::new(false),
            tuner_analyzer: Mutex::new(ChromaticTuner::new(cfg.sample_rate as f32)),
            spectrum_active: AtomicBool::new(false),
            cpu_profiler_active: AtomicBool::new(false),
            meters_enabled: AtomicBool::new(cfg.meters_enabled && cfg.active_ui_visibility().show_meters),
            spectrum_analyzer: Mutex::new(SpectrumAnalyzer::new()),
            active_scene: Mutex::new(None),
            midi_learn_target: Arc::new(Mutex::new(None)),
            last_midi: Arc::new(Mutex::new(None)),
            events_tx,
            main_thread_runner: Mutex::new(None),
            close_window_handler: Mutex::new(None),
            recent_host_param_writes: Mutex::new(HashMap::new()),
            midi_tap_times: Mutex::new(Vec::with_capacity(4)),
            midi_tap_last_nonzero: Mutex::new(None),
            di_recording_buf: Mutex::new(None),
            exp_parked_since: Mutex::new([None; MAX_EXPRESSION_PEDALS]),
            slot_clipboard: Mutex::new(None),
            block_presets: Mutex::new(block_presets),
            instance_id: Uuid::new_v4().to_string(),
            discovered_peers: Mutex::new(HashMap::new()),
        });

        // Apply initial rig (or restored draft), meters flag, & global EQ to DSP graph
        engine.apply_rig_to_dsp(&live_initial_rig);
        {
            let eff_meters = cfg.meters_enabled && cfg.active_ui_visibility().show_meters;
            let h = engine.audio.lock().handle.clone();
            h.telemetry.set_meters_enabled(eff_meters);
            h.send(DspCommand::SetGlobalEq(cfg.global_eq.clone()));
        }

        // Auto-connect MIDI if configured
        if cfg.midi_input_port.is_some() {
            let _ = engine.connect_midi(cfg.midi_input_port.clone());
        }

        // Always use recorded/custom DI WAV loops (no synthesized test guitar)
        engine.audio.lock().handle.set_test_style(TestGuitarStyle::CustomWav);

        // Seed recent DI loops list (up to 7) from RigFoundry's DI folder if not yet populated
        {
            let mut cfg_guard = engine.config.lock();
            if cfg_guard.recent_di_wavs.is_empty() {
                let mut seeded: Vec<String> = Vec::new();
                if let Some(ref p) = cfg_guard.test_wav_path {
                    if std::path::Path::new(p).is_file() {
                        seeded.push(p.clone());
                    }
                }
                let mut di_files: Vec<(std::time::SystemTime, String)> = Vec::new();
                if let Ok(entries) = std::fs::read_dir(engine.storage.di_dir()) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .map(|e| e.eq_ignore_ascii_case("wav"))
                                .unwrap_or(false)
                        {
                            let mtime = entry
                                .metadata()
                                .and_then(|m| m.modified())
                                .unwrap_or(std::time::UNIX_EPOCH);
                            di_files.push((mtime, p.to_string_lossy().to_string()));
                        }
                    }
                }
                di_files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                for (_, p) in di_files {
                    if !seeded.contains(&p) {
                        seeded.push(p);
                    }
                    if seeded.len() >= 7 {
                        break;
                    }
                }
                if !seeded.is_empty() {
                    if cfg_guard.test_wav_path.is_none() {
                        cfg_guard.test_wav_path = seeded.first().cloned();
                    }
                    cfg_guard.recent_di_wavs = seeded;
                    let _ = engine.storage.save_config(&cfg_guard);
                }
            }
            let initial_wav = cfg_guard
                .test_wav_path
                .clone()
                .filter(|p| std::path::Path::new(p).is_file())
                .or_else(|| {
                    cfg_guard
                        .recent_di_wavs
                        .iter()
                        .find(|p| std::path::Path::new(p).is_file())
                        .cloned()
                });
            drop(cfg_guard);

            // If the active rig defines a default DI loop, prefer it on startup; otherwise pre-load
            // last used (or newest) recorded DI WAV loop if present.
            let startup_rig = engine.active_rig.lock().clone();
            if startup_rig.default_di_wav.is_some() {
                engine.apply_rig_default_di(&startup_rig);
            }
            if engine.audio.lock().handle.custom_wav().is_none() {
                if let Some(p) = initial_wav {
                    if let Ok(clip) = CustomWavClip::load_from_wav(std::path::Path::new(&p)) {
                        engine.audio.lock().handle.set_custom_wav(Some(Arc::new(clip)));
                    }
                }
            }
        }

        Ok(engine)
    }

    pub fn set_main_thread_runner(&self, runner: MainThreadRunner) {
        *self.main_thread_runner.lock() = Some(runner);
    }

    pub fn set_close_window_handler(&self, handler: Arc<dyn Fn() + Send + Sync>) {
        *self.close_window_handler.lock() = Some(handler);
    }

    pub fn trigger_close_window(&self) -> bool {
        self.flush_pending_draft(true);
        let handler = self.close_window_handler.lock().clone();
        if let Some(h) = handler {
            h();
            true
        } else {
            false
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
    }

    #[doc(hidden)]
    pub fn slot_processor(&self, slot: usize) -> Option<SharedProcessor> {
        self.slot_processors.lock().get(slot).cloned().flatten()
    }

    pub fn emit_state_changed(&self) {
        let _ = self.events_tx.send(ServerEvent::StateChanged);
    }

    pub fn emit_toast(&self, message: impl Into<String>, ok: bool) {
        let _ = self.events_tx.send(ServerEvent::Toast {
            message: message.into(),
            ok,
        });
    }

    /// Non-blocking poll of loaded AU/VST3 plugins whose native floating GUI window is currently open,
    /// avoiding audio-thread lock contention during normal playing when no plugin GUI is open.
    pub fn poll_external_plugin_params_for_open_guis(&self) {
        self.poll_external_plugin_params_inner(true);
    }

    /// Non-blocking poll of all loaded AU/VST3 plugins (also used by automated sync tests).
    pub fn poll_external_plugin_params(&self) {
        self.poll_external_plugin_params_inner(false);
    }

    fn poll_external_plugin_params_inner(&self, only_open_gui: bool) {
        let external_slots: Vec<(usize, Vec<usize>, HashMap<usize, f32>)> = {
            let rig = self.active_rig.lock();
            rig.slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    let b = s.as_ref()?;
                    if b.format == PluginFormat::Builtin {
                        return None;
                    }
                    let mut indices: Vec<usize> = b.params.keys().copied().collect();
                    indices.sort_unstable();
                    Some((i, indices, b.params.clone()))
                })
                .collect()
        };

        if external_slots.is_empty() {
            return;
        }

        // Fast lock-free pre-filter: when polling only open native plugin windows, check each
        // slot's controller / atomic `gui_open_flag` from cached metadata BEFORE ever touching `proc_arc`!
        // This guarantees ZERO audio-thread mutex contention when no native plugin GUI is open,
        // and for VST3 plugins with `ui_controller`, ZERO audio-thread mutex contention EVEN WHILE OPEN!
        let active_slots: Vec<(
            usize,
            Vec<usize>,
            HashMap<usize, f32>,
            Option<Arc<dyn rig_dsp::PluginUiController>>,
        )> = {
            let metas = self.slot_meta.lock();
            external_slots
                .into_iter()
                .filter_map(|(slot, indices, cached)| {
                    let rt = metas.get(slot).and_then(|m| m.as_ref()).and_then(|m| m.runtime.as_ref());
                    let ctrl = rt.and_then(|r| r.ui_controller.clone());
                    if only_open_gui {
                        let open = if let Some(ref c) = ctrl {
                            c.is_gui_open()
                        } else {
                            rt.and_then(|r| r.gui_open_flag.as_ref())
                                .map(|f| f.load(Ordering::Relaxed))
                                .unwrap_or(false)
                        };
                        if !open {
                            return None;
                        }
                    }
                    Some((slot, indices, cached, ctrl))
                })
                .collect()
        };

        if active_slots.is_empty() {
            return;
        }

        let now = std::time::Instant::now();
        let grace = std::time::Duration::from_millis(350);
        let recent_snapshot: HashMap<(usize, usize), std::time::Instant> = {
            let mut recent = self.recent_host_param_writes.lock();
            recent.retain(|_, ts| now.saturating_duration_since(*ts) < std::time::Duration::from_secs(1));
            recent.clone()
        };

        let mut all_deltas: Vec<(usize, Vec<(usize, f32)>)> = Vec::new();
        {
            let mut poll_via_proc: Vec<(usize, Vec<usize>, HashMap<usize, f32>)> = Vec::new();
            for (slot, indices, cached, ctrl_opt) in active_slots {
                if let Some(ctrl) = ctrl_opt {
                    // Lock-free-to-audio path (VST3): drain push edits from IComponentHandler::performEdit
                    // without EVER touching `proc_arc` or making synchronous Wine IPC calls!
                    let mut changed = Vec::new();
                    if let Some(edits) = ctrl.drain_ui_edits() {
                        for (idx, raw_val) in edits {
                            if let Some(ts) = recent_snapshot.get(&(slot, idx)) {
                                if now.saturating_duration_since(*ts) < grace {
                                    continue;
                                }
                            }
                            let live = raw_val.clamp(0.0, 1.0);
                            let prev = cached.get(&idx).copied().unwrap_or(live);
                            if (live - prev).abs() > 0.0025 {
                                changed.push((idx, live));
                            }
                        }
                    }
                    // For explicit full refresh (`only_open_gui == false`), also query controller
                    // directly without locking `proc_arc`.
                    if !only_open_gui {
                        for &idx in &indices {
                            if changed.iter().any(|(i, _)| *i == idx) {
                                continue;
                            }
                            if let Some(ts) = recent_snapshot.get(&(slot, idx)) {
                                if now.saturating_duration_since(*ts) < grace {
                                    continue;
                                }
                            }
                            if let Some(raw_val) = ctrl.get_param_unlocked(idx) {
                                let live = raw_val.clamp(0.0, 1.0);
                                let prev = cached.get(&idx).copied().unwrap_or(live);
                                if (live - prev).abs() > 0.0025 {
                                    changed.push((idx, live));
                                }
                            }
                        }
                    }
                    if !changed.is_empty() {
                        all_deltas.push((slot, changed));
                    }
                } else {
                    poll_via_proc.push((slot, indices, cached));
                }
            }

            if !poll_via_proc.is_empty() {
                let procs = self.slot_processors.lock();
                for (slot, indices, cached) in poll_via_proc {
                    let Some(Some(proc_arc)) = procs.get(slot) else {
                        continue;
                    };
                    let mut changed = Vec::new();
                    // Poll in tiny 4-param chunks and yield between chunks so the RT audio thread
                    // never misses a deadline even at 32-sample (0.67 ms) buffer sizes!
                    let mut skip_slot = false;
                    for chunk in indices.chunks(4) {
                        let Some(guard) = proc_arc.try_lock() else {
                            break;
                        };
                        if only_open_gui && !guard.has_open_native_gui() {
                            skip_slot = true;
                            break;
                        }
                        for &idx in chunk {
                            if let Some(ts) = recent_snapshot.get(&(slot, idx)) {
                                if now.saturating_duration_since(*ts) < grace {
                                    continue;
                                }
                            }
                            let live = guard.get_param(idx).clamp(0.0, 1.0);
                            let prev = cached.get(&idx).copied().unwrap_or(live);
                            if (live - prev).abs() > 0.0025 {
                                changed.push((idx, live));
                            }
                        }
                        drop(guard);
                        std::thread::yield_now();
                    }
                    if !skip_slot && !changed.is_empty() {
                        all_deltas.push((slot, changed));
                    }
                }
            }
        }

        if all_deltas.is_empty() {
            return;
        }

        let (snap, first_slot_name) = {
            let mut rig = self.active_rig.lock();
            let mut name = String::new();
            for (slot, updates) in &all_deltas {
                if let Some(Some(b)) = rig.slots.get_mut(*slot) {
                    if name.is_empty() {
                        name = b.name.clone();
                    }
                    for &(idx, val) in updates {
                        b.params.insert(idx, val);
                    }
                }
            }
            (rig.clone(), name)
        };

        let was_dirty = self.history.lock().is_dirty();
        let first_slot = all_deltas[0].0;
        let label = if first_slot_name.is_empty() {
            format!("Plugin UI edit (Slot {})", first_slot + 1)
        } else {
            format!("{} UI edit", first_slot_name)
        };
        self.record_rig_edit(label, Some(format!("ext_gui:{}", first_slot)), snap);

        for (slot, updates) in all_deltas {
            let _ = self.events_tx.send(ServerEvent::ParamSync { slot, updates });
        }
        if !was_dirty {
            self.emit_state_changed();
        }
    }

    pub fn telemetry(&self) -> TelemetryFrame {
        let handle = self.audio.lock().handle.clone();
        let snap = handle.telemetry.snapshot();
        let sr = handle.sample_rate();
        let spectrum_db = if self.spectrum_active.load(Ordering::Relaxed) {
            let mut raw = [0.0_f32; SPECTRUM_FFT_SIZE];
            handle.telemetry.copy_latest_spectrum_samples(&mut raw);
            Some(self.spectrum_analyzer.lock().analyze(&raw, sr as f32))
        } else {
            None
        };
        let meters_on = self.meters_enabled.load(Ordering::Relaxed);
        let slot_count = self.active_rig.lock().slots.len();
        let slot_cpu_pct = if self.cpu_profiler_active.load(Ordering::Relaxed) {
            Some(handle.telemetry.slot_cpu_snapshot(slot_count))
        } else {
            None
        };
        let slot_meters = if meters_on {
            handle.telemetry.slot_meters_snapshot(slot_count)
        } else {
            Vec::new()
        };
        let tuner = if self.tuner_active.load(Ordering::Relaxed) {
            let mut raw = [0.0_f32; TUNER_WINDOW_SIZE];
            handle.telemetry.copy_latest_tuner_samples(&mut raw);
            self.tuner_analyzer.lock().analyze_window(&raw, sr as f32, true)
        } else {
            rig_core::TunerReading::default()
        };
        TelemetryFrame {
            input_rms_db: snap.in_rms_db,
            input_peak_db: snap.in_peak_db,
            output_rms_db: snap.out_rms_db,
            output_peak_db: snap.out_peak_db,
            input_l_rms_db: snap.in_l_rms_db,
            input_r_rms_db: snap.in_r_rms_db,
            input_l_peak_db: snap.in_l_peak_db,
            input_r_peak_db: snap.in_r_peak_db,
            output_l_rms_db: snap.out_l_rms_db,
            output_r_rms_db: snap.out_r_rms_db,
            output_l_peak_db: snap.out_l_peak_db,
            output_r_peak_db: snap.out_r_peak_db,
            gate_open: snap.gate_open,
            cpu_percent: snap.cpu_percent,
            xruns: snap.xruns,
            dsp_overruns: snap.dsp_overruns,
            lock_skips: snap.lock_skips,
            ring_underruns: snap.ring_underruns,
            sample_rate: sr,
            buffer_size: handle.buffer_size(),
            latency_ms: handle.latency_ms(),
            audio_running: handle.is_running(),
            tuner,
            spectrum_db,
            slot_cpu_pct,
            slot_meters,
        }
    }

    pub fn full_state(&self) -> FullStateDto {
        let rig = self.active_rig.lock().clone();
        let plugin_overrides = self.config.lock().plugin_param_overrides.clone();
        // Serve slot runtimes entirely from cached metadata — ZERO audio-thread processor locks!
        let metas_snapshot: Vec<Option<Arc<CachedSlotRuntime>>> = self
            .slot_meta
            .lock()
            .iter()
            .map(|m| m.as_ref().and_then(|meta| meta.runtime.clone()))
            .collect();
        let slot_runtimes: Vec<Option<SlotRuntimeDto>> = metas_snapshot
            .into_iter()
            .enumerate()
            .map(|(i, opt)| {
                opt.map(|rt| {
                    let mut params = rt.params.clone();
                    if let Some(Some(block)) = rig.slots.get(i) {
                        let global_map = plugin_overrides.get(&block.plugin_uid);
                        let slot_map = &block.param_overrides;
                        for p in &mut params {
                            if let Some(&live_val) = block.params.get(&p.index) {
                                if (live_val - p.value).abs() > 1e-6 {
                                    p.value = live_val;
                                    // Clear stale cached continuous display string if value moved;
                                    // choice strings are re-derived immediately below.
                                    if p.value_strings.is_empty() {
                                        p.display_value = None;
                                    }
                                }
                            }
                            if let Some(ov) = global_map.and_then(|m| m.get(&p.index)) {
                                ov.apply_to(p);
                            }
                            if let Some(ov) = slot_map.get(&p.index) {
                                ov.apply_to(p);
                            }
                            if !p.value_strings.is_empty() {
                                let idx = if p.value_norms.len() == p.value_strings.len() {
                                    p.value_norms
                                        .iter()
                                        .enumerate()
                                        .min_by(|(_, a), (_, b)| {
                                            ((*a - p.value).abs()).total_cmp(&((*b - p.value).abs()))
                                        })
                                        .map(|(k, _)| k)
                                        .unwrap_or(0)
                                } else {
                                    let max_i = p.value_strings.len().saturating_sub(1);
                                    (p.value.clamp(0.0, 1.0) * max_i as f32).round() as usize
                                };
                                if let Some(lbl) = p.value_strings.get(idx) {
                                    p.display_value = Some(lbl.clone());
                                }
                            }
                        }
                    }
                    SlotRuntimeDto {
                        slot: i,
                        params,
                        presets: rt.presets.clone(),
                        has_gui: rt.has_gui,
                        ir_preview: rt.ir_preview.clone(),
                    }
                })
            })
            .collect();

        let draft_ids = self.storage.list_draft_rig_ids();
        let rigs: Vec<RigSummaryDto> = self
            .rigs
            .lock()
            .iter()
            .map(|r| RigSummaryDto {
                id: r.id.clone(),
                name: r.name.clone(),
                color: r.color.clone(),
                tempo_bpm: r.tempo_bpm,
                routing: r.routing,
                slot_count: r.slots.iter().filter(|s| s.is_some()).count(),
                has_draft: draft_ids.contains(&r.id),
            })
            .collect();

        let hist = self.history.lock();
        let history = HistorySummaryDto {
            can_undo: hist.can_undo(),
            can_redo: hist.can_redo(),
            dirty: hist.is_dirty(),
            comparing_original: hist.is_comparing_original(),
            draft_saved_at: *self.active_draft_saved_at.lock(),
            restored_from_draft: self.active_restored_from_draft.load(Ordering::Relaxed),
            entries: hist.entries(),
        };
        drop(hist);

        let cfg = self.config.lock().clone();
        let handle = self.audio.lock().handle.clone();
        let sr = handle.sample_rate() as f32;
        let eq_curve = compute_eq_curve(&cfg.global_eq, sr, 96);
        let lan = build_lan_info(&cfg);

        let active_wav_path = handle.custom_wav().map(|c| c.path.clone());
        let recent_di_wavs = self.build_recent_di_dtos(&cfg, active_wav_path.as_deref());
        let (clipboard_plugin_uid, clipboard_plugin_name) = {
            let cb = self.slot_clipboard.lock();
            (
                cb.as_ref().map(|b| b.plugin_uid.clone()),
                cb.as_ref().map(|b| b.name.clone()),
            )
        };
        let block_presets = self.block_presets.lock().clone();

        FullStateDto {
            rig,
            slot_runtimes,
            rigs,
            setlists: self.setlists.lock().clone(),
            active_setlist_id: self.active_setlist_id.lock().clone(),
            history,
            config: cfg,
            audio_devices: AudioDevices { inputs: Vec::new(), outputs: Vec::new() },
            midi_ports: MidiManager::list_ports(),
            midi_connected: self.midi.lock().connected_port.clone(),
            midi_learn_target: self.midi_learn_target.lock().clone(),
            last_midi: self.last_midi.lock().clone(),
            tuner_active: self.tuner_active.load(Ordering::Relaxed),
            test_tone: handle.test_tone_enabled(),
            test_style: TestGuitarStyle::CustomWav.as_str().to_string(),
            test_wav_name: handle.custom_wav().map(|c| c.name.clone()),
            test_wav_path: active_wav_path,
            recent_di_wavs,
            di_recording: handle.is_di_recording(),
            di_recording_secs: self
                .di_recording_buf
                .lock()
                .as_ref()
                .map(|(sr, l, _)| l.len() as f32 / (*sr).max(1) as f32)
                .unwrap_or(0.0),
            active_scene: *self.active_scene.lock(),
            lan,
            eq_curve,
            clipboard_plugin_uid,
            clipboard_plugin_name,
            block_presets,
        }
    }

    fn close_gui_if_open(&self, proc_arc: &SharedProcessor) {
        if let Some(runner) = self.main_thread_runner.lock().clone() {
            let p = proc_arc.clone();
            runner(Box::new(move || {
                p.lock().close_native_gui();
            }));
        }
    }

    /// Load a plugin processor, marshaling macOS AU/VST3 instantiation onto the AppKit main thread
    /// when a `main_thread_runner` is registered and we are currently on a background thread.
    ///
    /// JUCE-based macOS VST3/AU plugins bind
    /// `juce::MessageManager::messageThreadId` to whichever thread first initializes the plugin module.
    /// Loading on a Tokio worker thread causes subsequent modal dialogs or
    /// `MessageManager::callFunctionOnMessageThread()` calls on the real main thread to self-deadlock.
    fn load_processor_safe(
        &self,
        uid: &str,
        sample_rate: f64,
        max_block_size: usize,
    ) -> Result<(PluginDescriptor, Box<dyn rig_dsp::AudioProcessor>)> {
        #[cfg(target_os = "macos")]
        {
            let needs_main = uid.starts_with("vst3:") || uid.starts_with("au:");
            if needs_main {
                extern "C" {
                    fn pthread_main_np() -> libc::c_int;
                }
                let on_main = unsafe { pthread_main_np() != 0 };
                if !on_main {
                    if let Some(runner) = self.main_thread_runner.lock().clone() {
                        let host = self.plugin_host.clone();
                        let uid_owned = uid.to_string();
                        let (tx, rx) = std::sync::mpsc::sync_channel(1);
                        runner(Box::new(move || {
                            let res = host.load_processor(&uid_owned, sample_rate, max_block_size);
                            let _ = tx.send(res);
                        }));
                        return rx
                            .recv()
                            .map_err(|_| anyhow!("Main thread closed while loading plugin {}", uid))?;
                    }
                }
            }
        }
        self.plugin_host.load_processor(uid, sample_rate, max_block_size)
    }

    fn park_warm_plugin(&self, meta: SlotMeta, processor: SharedProcessor) {
        if !should_pool_uid(&meta.uid) {
            return;
        }
        // Flush any ringing audio tails when parking into the warm pool so returning to this
        // rig later never replays stale frozen reverb/delay buffers (parameters stay intact).
        processor.lock().reset();
        let mut pool = self.warm_plugin_pool.lock();
        pool.push_front(WarmPluginEntry { meta, processor });
        while pool.len() > WARM_POOL_CAPACITY {
            pool.pop_back();
        }
    }

    fn take_warm_plugin(
        &self,
        uid: &str,
        sr: u32,
        max_bs: usize,
        preferred_file: Option<&str>,
        preferred_state_hash: Option<u64>,
    ) -> Option<(SlotMeta, SharedProcessor)> {
        if !should_pool_uid(uid) {
            return None;
        }
        let mut pool = self.warm_plugin_pool.lock();
        // Priority 1: Exact state_hash match (already configured & settled for this exact rig!)
        let idx = preferred_state_hash
            .and_then(|sh| {
                pool.iter().position(|e| {
                    e.meta.uid == uid
                        && e.meta.sample_rate == sr
                        && e.meta.max_block_size == max_bs
                        && e.meta.file_path.as_deref() == preferred_file
                        && e.meta.state_hash == Some(sh)
                })
            })
            // Priority 2: Same file loaded (e.g. NAM / IR)
            .or_else(|| {
                preferred_file.and_then(|fp| {
                    pool.iter().position(|e| {
                        e.meta.uid == uid
                            && e.meta.sample_rate == sr
                            && e.meta.max_block_size == max_bs
                            && e.meta.file_path.as_deref() == Some(fp)
                    })
                })
            })
            // Priority 3: Any warm instance of the same plugin
            .or_else(|| {
                pool.iter().position(|e| {
                    e.meta.uid == uid && e.meta.sample_rate == sr && e.meta.max_block_size == max_bs
                })
            });
        idx.and_then(|i| pool.remove(i))
            .map(|e| (e.meta, e.processor))
    }

    pub fn warm_pool_count(&self) -> usize {
        self.warm_plugin_pool.lock().len()
    }

    fn clear_warm_pool(&self) {
        self.prewarm_gen.fetch_add(1, Ordering::SeqCst);
        self.warm_plugin_pool.lock().clear();
    }

    /// Loads every slot's processor for a rig and pushes it to the real-time DSP graph.
    /// Reuses already-loaded instances from the current rig or warm LRU pool when possible.
    fn apply_rig_to_dsp(&self, rig: &Rig) {
        self.apply_rig_to_dsp_inner(rig, false);
    }

    fn apply_rig_to_dsp_inner(&self, rig: &Rig, apply_params_after_state: bool) {
        let _switch_guard = self.rig_switch_lock.lock();
        let t_total = std::time::Instant::now();
        let handle = self.audio.lock().handle.clone();
        let sr_u32 = handle.sample_rate();
        let sr = sr_u32 as f64;
        let max_bs = handle.buffer_size() as usize;

        // Smooth 10 ms raised-cosine fade-out when switching live rigs so ringing notes never click
        // or leak dry audio while slots detach and reused plugins restore their state.
        let fade_live_switch =
            handle.is_running() && self.slot_processors.lock().iter().any(|p| p.is_some());
        if fade_live_switch {
            handle.send(DspCommand::BeginRigFadeOut { duration_ms: 10 });
            std::thread::sleep(std::time::Duration::from_millis(12));
        }

        // 1. Detach current slots cleanly & close any open native GUIs so we can safely reuse or park them
        //    without holding `slot_processors.lock()` during slow plugin loads / state restores.
        let mut current_available: Vec<(usize, SlotMeta, SharedProcessor)> = Vec::new();
        {
            let mut procs = self.slot_processors.lock();
            let mut metas = self.slot_meta.lock();
            for slot_idx in 0..MAX_SLOTS {
                if let Some(prev_proc) = procs[slot_idx].take() {
                    self.close_gui_if_open(&prev_proc);
                    // Briefly silence/detach slot in DSP graph so reused plugins aren't double-processed
                    handle.send(DspCommand::SetSlotProcessor {
                        slot: slot_idx,
                        processor: None,
                        role: SlotRole::Normal,
                        lane: 0,
                        enabled: false,
                        strip: SlotStrip::default(),
                        routing_params: [0.0; 5],
                    });
                    if let Some(meta) = metas[slot_idx].take() {
                        current_available.push((slot_idx, meta, prev_proc));
                    }
                } else {
                    metas[slot_idx] = None;
                }
            }
        }

        // 2. Prepare all slots for the new rig (off the slot_processors lock!)
        struct PreparedSlot {
            slot: usize,
            proc: Option<SharedProcessor>,
            meta: Option<SlotMeta>,
            role: SlotRole,
            lane: u8,
            enabled: bool,
            strip: SlotStrip,
            routing_params: [f32; 5],
        }

        let mut prepared: Vec<PreparedSlot> = Vec::with_capacity(MAX_SLOTS);
        let mut reused_count = 0usize;
        let mut pooled_count = 0usize;
        let mut cold_count = 0usize;

        for slot_idx in 0..MAX_SLOTS {
            let slot_opt = rig.slots.get(slot_idx).and_then(|s| s.as_ref());
            let Some(block) = slot_opt else {
                prepared.push(PreparedSlot {
                    slot: slot_idx,
                    proc: None,
                    meta: None,
                    role: SlotRole::Normal,
                    lane: 0,
                    enabled: false,
                    strip: SlotStrip::default(),
                    routing_params: [0.0; 5],
                });
                continue;
            };

            let role = SlotRole::from_uid(&block.plugin_uid);
            let want_file = block.file_path.as_deref();
            let want_hash = compute_slot_state_hash(block);

            // Resolution priority:
            // 1. Exact state_hash match in current rig (keeps natural spillover unless clear_spillover)
            // 2. Exact state_hash match in warm pool (already pre-configured & pre-settled -> ZERO warp!)
            // 3. Same uid/file in current rig or warm pool (re-applies state + settles smoothers)
            // 4. Cold instantiate + settle smoothers
            // Tuple: (meta, processor, from_current_rig, exact_state_match)
            let exact_current = current_available
                .iter()
                .position(|(prev_idx, m, _)| {
                    *prev_idx == slot_idx
                        && m.uid == block.plugin_uid
                        && m.sample_rate == sr_u32
                        && m.max_block_size == max_bs
                        && m.file_path.as_deref() == want_file
                        && m.state_hash == Some(want_hash)
                })
                .or_else(|| {
                    current_available.iter().position(|(_, m, _)| {
                        m.uid == block.plugin_uid
                            && m.sample_rate == sr_u32
                            && m.max_block_size == max_bs
                            && m.file_path.as_deref() == want_file
                            && m.state_hash == Some(want_hash)
                    })
                })
                .map(|pos| {
                    let (_, m, p) = current_available.remove(pos);
                    reused_count += 1;
                    (m, p, true, true)
                });

            let exact_pool = if exact_current.is_some() {
                exact_current
            } else {
                // Only take from warm pool right now if it's an EXACT state match!
                let mut pool = self.warm_plugin_pool.lock();
                let pos = pool.iter().position(|e| {
                    e.meta.uid == block.plugin_uid
                        && e.meta.sample_rate == sr_u32
                        && e.meta.max_block_size == max_bs
                        && e.meta.file_path.as_deref() == want_file
                        && e.meta.state_hash == Some(want_hash)
                });
                pos.and_then(|i| pool.remove(i)).map(|e| {
                    pooled_count += 1;
                    (e.meta, e.processor, false, true)
                })
            };

            let fallback_reuse = if exact_pool.is_some() {
                exact_pool
            } else {
                // Prefer same file/uid from current rig, then any from warm pool
                let from_cur = want_file
                    .and_then(|fp| {
                        current_available.iter().position(|(_, m, _)| {
                            m.uid == block.plugin_uid
                                && m.sample_rate == sr_u32
                                && m.max_block_size == max_bs
                                && m.file_path.as_deref() == Some(fp)
                        })
                    })
                    .or_else(|| {
                        current_available.iter().position(|(_, m, _)| {
                            m.uid == block.plugin_uid
                                && m.sample_rate == sr_u32
                                && m.max_block_size == max_bs
                        })
                    })
                    .map(|pos| {
                        let (_, m, p) = current_available.remove(pos);
                        reused_count += 1;
                        (m, p, true, false)
                    });

                if from_cur.is_some() {
                    from_cur
                } else {
                    self.take_warm_plugin(
                        &block.plugin_uid,
                        sr_u32,
                        max_bs,
                        want_file,
                        Some(want_hash),
                    )
                    .map(|(m, p)| {
                        pooled_count += 1;
                        let exact = m.state_hash == Some(want_hash) && m.file_path.as_deref() == want_file;
                        (m, p, false, exact)
                    })
                }
            };

            let resolved: Result<(SlotMeta, SharedProcessor, bool, bool)> = match fallback_reuse {
                Some(hit) => Ok(hit),
                None => self
                    .load_processor_safe(&block.plugin_uid, sr, max_bs)
                    .map(|(_, proc)| {
                        cold_count += 1;
                        (
                            SlotMeta {
                                uid: block.plugin_uid.clone(),
                                sample_rate: sr_u32,
                                max_block_size: max_bs,
                                file_path: None,
                                state_hash: None,
                                runtime: None,
                            },
                            Arc::new(Mutex::new(proc)),
                            false,
                            false,
                        )
                    }),
            };

            match resolved {
                Ok((mut meta, shared, from_current, exact_state)) => {
                    let routing_params = {
                        let mut proc = shared.lock();
                        let need_state_apply = !exact_state || apply_params_after_state;
                        proc.set_tempo(rig.tempo_bpm);
                        if need_state_apply {
                            let mut state_restored = false;
                            if let Some(ref state_b64) = block.state_b64 {
                                if proc.set_state_b64(state_b64).is_ok() {
                                    state_restored = true;
                                }
                            }
                            if let Some(ref fp) = block.file_path {
                                if meta.file_path.as_deref() != Some(fp.as_str()) {
                                    let resolved = self.resolve_slot_file_path(fp);
                                    if proc.set_file(&resolved).is_ok() {
                                        meta.file_path = Some(fp.clone());
                                    }
                                }
                            } else if meta.file_path.is_some() {
                                let _ = proc.set_file("");
                                meta.file_path = None;
                            }
                            // Skip redundant param storm on AU/VST3 when state_b64 already restored everything!
                            if !state_restored
                                || apply_params_after_state
                                || block.format == PluginFormat::Builtin
                            {
                                for (&pidx, &val) in &block.params {
                                    proc.set_param(pidx, val);
                                }
                            }
                            // Reset AFTER loading state/params, then run a fast silent settle pre-roll
                            // so delay-time / reverb-size smoothers converge before live audio starts!
                            proc.reset();
                            if block.format != PluginFormat::Builtin {
                                settle_plugin_smoothers(&mut **proc, sr_u32, 1200, 35);
                            }
                            meta.state_hash = Some(want_hash);
                        } else if rig.clear_spillover && from_current {
                            // Exact-state instance carried over from previous rig, but this rig asked
                            // to silence previous reverb/delay spillover cleanly.
                            proc.reset();
                            if block.format != PluginFormat::Builtin {
                                settle_plugin_smoothers(&mut **proc, sr_u32, 80, 12);
                            }
                        } else if rig.clear_spillover {
                            proc.reset();
                        }
                        if meta.runtime.is_none() || need_state_apply {
                            meta.runtime = Some(Arc::new(CachedSlotRuntime::from_processor(&**proc)));
                        }
                        let mut rp = [0.0_f32; 5];
                        if matches!(role, SlotRole::Split | SlotRole::Mix) {
                            if let Some(ref rt) = meta.runtime {
                                for p in &rt.params {
                                    if p.index < 5 {
                                        rp[p.index] = p.value;
                                    }
                                }
                            }
                        }
                        rp
                    };
                    prepared.push(PreparedSlot {
                        slot: slot_idx,
                        proc: Some(shared),
                        meta: Some(meta),
                        role,
                        lane: block.lane,
                        enabled: block.enabled,
                        strip: block.strip.clone(),
                        routing_params,
                    });
                }
                Err(e) => {
                    warn!("Failed to load slot {} ({}): {}", slot_idx, block.name, e);
                    prepared.push(PreparedSlot {
                        slot: slot_idx,
                        proc: None,
                        meta: None,
                        role: SlotRole::Normal,
                        lane: 0,
                        enabled: false,
                        strip: block.strip.clone(),
                        routing_params: [0.0; 5],
                    });
                }
            }
        }

        // 3. Park any unused instances from the previous rig into the warm LRU pool
        for (_, meta, proc_arc) in current_available {
            self.park_warm_plugin(meta, proc_arc);
        }

        // 4. Commit all prepared slots atomically to `slot_processors` and the real-time DSP graph
        handle.send(DspCommand::SetTempo(rig.tempo_bpm));
        handle.send(DspCommand::SetRouting(rig.routing));
        handle.send(DspCommand::SetSlotCount(rig.slots.len()));
        handle.send(DspCommand::SetInput(rig.input.clone()));
        handle.send(DspCommand::SetMix(rig.mix.clone()));
        handle.send(DspCommand::SetOutput(rig.output.clone()));
        {
            let mut procs = self.slot_processors.lock();
            let mut metas = self.slot_meta.lock();
            for item in prepared {
                procs[item.slot] = item.proc.clone();
                metas[item.slot] = item.meta;
                handle.send(DspCommand::SetSlotProcessor {
                    slot: item.slot,
                    processor: item.proc,
                    role: item.role,
                    lane: item.lane,
                    enabled: item.enabled,
                    strip: item.strip,
                    routing_params: item.routing_params,
                });
            }
        }
        if fade_live_switch {
            handle.send(DspCommand::BeginRigFadeIn { duration_ms: 15 });
        }

        info!(
            "Loaded rig '{}' in {:.1} ms (reused={}, pooled={}, cold={}, pool_size={})",
            rig.name,
            t_total.elapsed().as_secs_f64() * 1000.0,
            reused_count,
            pooled_count,
            cold_count,
            self.warm_pool_count()
        );
    }

    /// Pre-warm plugins required by upcoming rigs in the active setlist (or rig list) into the warm LRU pool.
    /// Runs strictly off the audio thread and aborts promptly if `gen` is superseded by a rig switch or SR change.
    pub fn prewarm_setlist_blocking(&self) {
        let gen = self.prewarm_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.prewarm_setlist_for_gen(gen);
    }

    fn prewarm_setlist_for_gen(&self, gen: u64) {
        if self.prewarm_running.swap(true, Ordering::SeqCst) {
            return;
        }
        struct ResetFlag<'a>(&'a AtomicBool);
        impl<'a> Drop for ResetFlag<'a> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetFlag(&self.prewarm_running);

        let ordered_ids = self.current_ordered_rig_ids();
        if ordered_ids.len() <= 1 {
            return;
        }
        let curr_id = self.active_rig.lock().id.clone();
        let cur_pos = ordered_ids.iter().position(|id| id == &curr_id).unwrap_or(0);

        // Prioritize: Next rig -> Prev rig -> remaining rigs in setlist order
        let mut target_ids: Vec<String> = Vec::new();
        let n = ordered_ids.len();
        let next_idx = (cur_pos + 1) % n;
        let prev_idx = (cur_pos + n - 1) % n;
        for idx in [next_idx, prev_idx] {
            if idx != cur_pos && !target_ids.contains(&ordered_ids[idx]) {
                target_ids.push(ordered_ids[idx].clone());
            }
        }
        for (idx, id) in ordered_ids.iter().enumerate() {
            if idx != cur_pos && !target_ids.contains(id) {
                target_ids.push(id.clone());
            }
        }

        let handle = self.audio.lock().handle.clone();
        let sr_u32 = handle.sample_rate();
        let sr = sr_u32 as f64;
        let max_bs = handle.buffer_size() as usize;

        // Pre-warm exact (uid, file_path, state_hash) instances for upcoming rigs in priority order,
        // with their state already loaded, reset, and smoothers settled in the background!
        let mut active_exact: HashMap<(String, Option<String>, u64), usize> = HashMap::new();
        {
            let metas = self.slot_meta.lock();
            for m in metas.iter().flatten() {
                if m.sample_rate == sr_u32 && m.max_block_size == max_bs && should_pool_uid(&m.uid) {
                    if let Some(sh) = m.state_hash {
                        *active_exact
                            .entry((m.uid.clone(), m.file_path.clone(), sh))
                            .or_insert(0) += 1;
                    }
                }
            }
        }

        // Preserve rig priority order (Next -> Prev -> rest of setlist)
        let mut ordered_specs: Vec<(SlotBlock, u64, usize)> = Vec::new();
        let mut spec_index: HashMap<(String, Option<String>, u64), usize> = HashMap::new();
        for rig_id in &target_ids {
            if self.prewarm_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            let Ok(rig) = self.storage.load_rig(rig_id) else { continue };
            let mut per_rig: HashMap<(String, Option<String>, u64), (SlotBlock, usize)> = HashMap::new();
            for b in rig.slots.iter().flatten() {
                if should_pool_uid(&b.plugin_uid) {
                    let sh = compute_slot_state_hash(b);
                    let key = (b.plugin_uid.clone(), b.file_path.clone(), sh);
                    let entry = per_rig.entry(key).or_insert_with(|| (b.clone(), 0));
                    entry.1 += 1;
                }
            }
            for (key, (blk, cnt)) in per_rig {
                if let Some(&pos) = spec_index.get(&key) {
                    if cnt > ordered_specs[pos].2 {
                        ordered_specs[pos].2 = cnt;
                    }
                } else {
                    let pos = ordered_specs.len();
                    spec_index.insert(key.clone(), pos);
                    ordered_specs.push((blk, key.2, cnt));
                }
            }
        }

        for (blk, want_hash, want_cnt) in ordered_specs {
            let key = (blk.plugin_uid.clone(), blk.file_path.clone(), want_hash);
            let have_active = active_exact.get(&key).copied().unwrap_or(0);
            let have_pooled = {
                let pool = self.warm_plugin_pool.lock();
                pool.iter()
                    .filter(|e| {
                        e.meta.uid == blk.plugin_uid
                            && e.meta.sample_rate == sr_u32
                            && e.meta.max_block_size == max_bs
                            && e.meta.file_path == blk.file_path
                            && e.meta.state_hash == Some(want_hash)
                    })
                    .count()
            };
            let missing = want_cnt.saturating_sub(have_active + have_pooled);
            for _ in 0..missing {
                if self.prewarm_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                if self.warm_pool_count() >= WARM_POOL_CAPACITY {
                    return;
                }
                let t0 = std::time::Instant::now();
                if let Ok((_, mut proc)) = self.load_processor_safe(&blk.plugin_uid, sr, max_bs) {
                    let mut state_restored = false;
                    if let Some(ref st) = blk.state_b64 {
                        if proc.set_state_b64(st).is_ok() {
                            state_restored = true;
                        }
                    }
                    let mut loaded_fp = None;
                    if let Some(ref fp) = blk.file_path {
                        let resolved = self.resolve_slot_file_path(fp);
                        if proc.set_file(&resolved).is_ok() {
                            loaded_fp = Some(fp.clone());
                        }
                    }
                    if !state_restored || blk.format == PluginFormat::Builtin {
                        for (&pidx, &val) in &blk.params {
                            proc.set_param(pidx, val);
                        }
                    }
                    proc.reset();
                    if blk.format != PluginFormat::Builtin {
                        // Pre-settle smoothers off-thread (up to 1.5s audio / 120ms wall)
                        // so switching to this rig has ZERO delay/reverb warping!
                        settle_plugin_smoothers(proc.as_mut(), sr_u32, 1500, 120);
                    }
                    if self.prewarm_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let cached_rt = Arc::new(CachedSlotRuntime::from_processor(proc.as_ref()));
                    self.park_warm_plugin(
                        SlotMeta {
                            uid: blk.plugin_uid.clone(),
                            sample_rate: sr_u32,
                            max_block_size: max_bs,
                            file_path: loaded_fp,
                            state_hash: Some(want_hash),
                            runtime: Some(cached_rt),
                        },
                        Arc::new(Mutex::new(proc)),
                    );
                    // Brief breather between background plugin pre-warms so real-time audio stays undisturbed
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    info!(
                        "Pre-warmed & settled {} (hash={:016x}) in {:.1} ms (pool={}/{})",
                        blk.plugin_uid,
                        want_hash,
                        t0.elapsed().as_secs_f64() * 1000.0,
                        self.warm_pool_count(),
                        WARM_POOL_CAPACITY
                    );
                }
            }
        }
    }

    /// Spawn a low-priority background thread to pre-warm plugins for the active setlist.
    pub fn spawn_setlist_prewarm(self: &Arc<Self>) {
        let gen = self.prewarm_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let eng = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("rigfoundry-prewarm".into())
            .spawn(move || {
                // Lower thread scheduling priority so background AU instantiation & settling
                // never competes with the real-time CoreAudio thread.
                #[cfg(target_os = "macos")]
                unsafe {
                    extern "C" {
                        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
                    }
                    const QOS_CLASS_UTILITY: u32 = 0x11;
                    let _ = pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
                }
                #[cfg(target_os = "linux")]
                unsafe {
                    extern "C" {
                        fn nice(inc: i32) -> i32;
                    }
                    let _ = nice(10);
                }
                // Brief pause so the current rig settles before pre-warming background plugins
                std::thread::sleep(std::time::Duration::from_millis(350));
                if eng.prewarm_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                eng.prewarm_setlist_for_gen(gen);
            });
    }

    /// Capture live opaque binary states & params from loaded AU/VST3 plugins into `active_rig`.
    fn capture_live_states_into_rig(&self, rig: &mut Rig) {
        let procs = self.slot_processors.lock();
        let mut metas = self.slot_meta.lock();
        for (i, slot_opt) in rig.slots.iter_mut().enumerate().take(MAX_SLOTS) {
            if let (Some(block), Some(proc_arc)) = (slot_opt.as_mut(), procs[i].as_ref()) {
                let g = proc_arc.lock();
                if let Ok(Some(b64)) = g.get_state_b64() {
                    block.state_b64 = Some(b64);
                }
                for p in g.parameters() {
                    block.params.insert(p.index, p.value);
                }
                if let Some(m) = metas[i].as_mut() {
                    m.state_hash = Some(compute_slot_state_hash(block));
                }
            }
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.history.lock().is_dirty()
    }

    /// Record a rig edit in undo/redo history and autosave a recovery draft without
    /// overwriting the committed `.rig.json`. Discrete edits flush immediately; continuous
    /// knob/slider drags debounce after the first draft write so disk I/O stays quiet.
    fn record_rig_edit(&self, label: impl Into<String>, coalesce_key: Option<String>, snap: Rig) {
        let immediate = coalesce_key.is_none() || self.active_draft_saved_at.lock().is_none();
        self.history.lock().push(label, coalesce_key, snap);
        if immediate {
            self.persist_active_draft_now();
        } else {
            *self.draft_pending_since.lock() = Some(std::time::Instant::now());
        }
    }

    /// Immediately write the current edited rig to `drafts/<rig_id>.draft.json` if dirty,
    /// or remove any stale draft if the rig is clean. Never locks RT plugin processors.
    pub fn persist_active_draft_now(&self) {
        let (is_dirty, draft_rig) = {
            let hist = self.history.lock();
            (hist.is_dirty(), hist.current_edited_rig())
        };
        *self.draft_pending_since.lock() = None;
        if !is_dirty {
            let _ = self.storage.delete_rig_draft(&draft_rig.id);
            *self.active_draft_saved_at.lock() = None;
            self.active_restored_from_draft.store(false, Ordering::Relaxed);
            return;
        }
        match self.storage.save_rig_draft(&draft_rig) {
            Ok(ts) => {
                *self.active_draft_saved_at.lock() = Some(ts);
            }
            Err(e) => {
                warn!("Failed to autosave draft for rig '{}': {}", draft_rig.name, e);
            }
        }
    }

    /// Flush any debounced draft edit to disk (called periodically by the server and
    /// forcibly before rig switching or application exit).
    pub fn flush_pending_draft(&self, force: bool) {
        let should_flush = {
            let pending = self.draft_pending_since.lock();
            match *pending {
                Some(since) => force || since.elapsed() >= std::time::Duration::from_millis(600),
                None => force && self.history.lock().is_dirty() && self.active_draft_saved_at.lock().is_none(),
            }
        };
        if should_flush {
            self.persist_active_draft_now();
        }
    }

    fn sync_draft_after_history_nav(&self) {
        let is_dirty = self.history.lock().is_dirty();
        if is_dirty {
            self.persist_active_draft_now();
        } else {
            let id = self.active_rig.lock().id.clone();
            let _ = self.storage.delete_rig_draft(&id);
            *self.draft_pending_since.lock() = None;
            *self.active_draft_saved_at.lock() = None;
            self.active_restored_from_draft.store(false, Ordering::Relaxed);
        }
    }

    /// Discard unsaved edits and any autosaved draft for the active rig, reverting DSP & UI
    /// cleanly back to the last committed `.rig.json`.
    pub fn discard_active_draft(&self) -> Result<()> {
        let curr_id = self.active_rig.lock().id.clone();
        let _ = self.storage.delete_rig_draft(&curr_id);
        *self.draft_pending_since.lock() = None;
        *self.active_draft_saved_at.lock() = None;
        self.active_restored_from_draft.store(false, Ordering::Relaxed);

        let saved = self
            .storage
            .load_rig(&curr_id)
            .unwrap_or_else(|_| self.history.lock().original_rig());
        *self.exp_parked_since.lock() = [None; MAX_EXPRESSION_PEDALS];
        self.apply_rig_to_dsp(&saved);
        *self.active_rig.lock() = saved.clone();
        *self.history.lock() = RigHistory::new(saved.clone());
        *self.active_scene.lock() = None;
        self.emit_state_changed();
        self.emit_toast(format!("Reverted \"{}\" to last saved version", saved.name), true);
        Ok(())
    }

    /// Delete the autosaved draft file for `id` without reloading DSP (used when discarding
    /// edits immediately before exiting or switching).
    pub fn clear_draft_for_rig(&self, id: &str) -> Result<()> {
        self.storage.delete_rig_draft(id)?;
        if self.active_rig.lock().id == id {
            *self.draft_pending_since.lock() = None;
            *self.active_draft_saved_at.lock() = None;
            self.active_restored_from_draft.store(false, Ordering::Relaxed);
        }
        self.emit_state_changed();
        Ok(())
    }

    pub fn load_rig_by_id(&self, id: &str) -> Result<()> {
        self.load_rig_with_options(id, false)
    }

    pub fn load_rig_with_options(&self, id: &str, discard_current_draft: bool) -> Result<()> {
        let outgoing_id = self.active_rig.lock().id.clone();
        if outgoing_id != id {
            if discard_current_draft {
                let _ = self.storage.delete_rig_draft(&outgoing_id);
                *self.draft_pending_since.lock() = None;
                *self.active_draft_saved_at.lock() = None;
                self.active_restored_from_draft.store(false, Ordering::Relaxed);
            } else {
                self.flush_pending_draft(true);
            }
        } else if discard_current_draft {
            return self.discard_active_draft();
        }

        let saved_rig = self.storage.load_rig(id)?;
        let restored_draft = self.storage.load_rig_draft(id).ok().flatten();
        let (live_rig, next_history, draft_ts, restored) = match restored_draft {
            Some(draft) => {
                let ts = draft.updated_at;
                let hist = RigHistory::from_draft(saved_rig, draft.clone());
                (draft, hist, Some(ts), true)
            }
            None => {
                let hist = RigHistory::new(saved_rig.clone());
                (saved_rig, hist, None, false)
            }
        };

        *self.exp_parked_since.lock() = [None; MAX_EXPRESSION_PEDALS];
        self.apply_rig_to_dsp(&live_rig);
        *self.active_rig.lock() = live_rig.clone();
        *self.history.lock() = next_history;
        *self.draft_pending_since.lock() = None;
        *self.active_draft_saved_at.lock() = draft_ts;
        self.active_restored_from_draft.store(restored, Ordering::Relaxed);
        *self.active_scene.lock() = None;
        {
            let mut cfg = self.config.lock();
            cfg.last_rig_id = Some(live_rig.id.clone());
            let _ = self.storage.save_config(&cfg);
        }
        self.apply_rig_default_di(&live_rig);
        self.emit_state_changed();
        Ok(())
    }

    pub fn step_rig(&self, delta: isize) -> Result<()> {
        self.step_rig_with_options(delta, false)
    }

    pub fn step_rig_with_options(&self, delta: isize, discard_current_draft: bool) -> Result<()> {
        let ordered_ids = self.current_ordered_rig_ids();
        if ordered_ids.is_empty() {
            return Ok(());
        }
        let curr_id = self.active_rig.lock().id.clone();
        let pos = ordered_ids.iter().position(|id| id == &curr_id).unwrap_or(0) as isize;
        let len = ordered_ids.len() as isize;
        let next = (pos + delta).rem_euclid(len) as usize;
        self.load_rig_with_options(&ordered_ids[next], discard_current_draft)
    }

    fn current_ordered_rig_ids(&self) -> Vec<String> {
        let sl_id = self.active_setlist_id.lock().clone();
        if let Some(id) = sl_id {
            if let Some(sl) = self.setlists.lock().iter().find(|s| s.id == id) {
                if !sl.rig_ids.is_empty() {
                    return sl.rig_ids.clone();
                }
            }
        }
        self.rigs.lock().iter().map(|r| r.id.clone()).collect()
    }

    /// If a setlist is currently active, append `rig_id` to it (if not already present) and persist.
    /// Returns the active setlist name if the rig was added.
    fn append_rig_to_active_setlist(&self, rig_id: &str) -> Option<String> {
        let sl_id = self.active_setlist_id.lock().clone()?;
        let mut updated: Option<Setlist> = None;
        {
            let mut setlists = self.setlists.lock();
            if let Some(sl) = setlists.iter_mut().find(|s| s.id == sl_id) {
                if !sl.rig_ids.iter().any(|id| id == rig_id) {
                    sl.rig_ids.push(rig_id.to_string());
                    updated = Some(sl.clone());
                }
            }
        }
        if let Some(sl) = updated {
            if let Err(e) = self.storage.save_setlist(&sl) {
                warn!("Failed to persist updated setlist '{}': {}", sl.name, e);
                return None;
            }
            return Some(sl.name);
        }
        None
    }

    pub fn save_current_rig(&self) -> Result<()> {
        let mut rig = {
            let hist = self.history.lock();
            if hist.is_comparing_original() {
                hist.current_edited_rig()
            } else {
                self.active_rig.lock().clone()
            }
        };
        self.capture_live_states_into_rig(&mut rig);
        self.storage.save_rig(&mut rig)?;
        let _ = self.storage.delete_rig_draft(&rig.id);
        *self.draft_pending_since.lock() = None;
        *self.active_draft_saved_at.lock() = None;
        self.active_restored_from_draft.store(false, Ordering::Relaxed);
        *self.active_rig.lock() = rig.clone();
        self.history.lock().mark_saved(rig.clone());
        *self.rigs.lock() = self.storage.list_rigs()?;
        self.emit_state_changed();
        self.emit_toast(format!("Saved \"{}\"", rig.name), true);
        Ok(())
    }

    pub fn save_rig_as(&self, new_name: String) -> Result<Rig> {
        let name = new_name.trim();
        if name.is_empty() {
            return Err(anyhow!("Rig name cannot be empty"));
        }
        let mut rig = {
            let hist = self.history.lock();
            if hist.is_comparing_original() {
                hist.current_edited_rig()
            } else {
                self.active_rig.lock().clone()
            }
        };
        let prev_id = rig.id.clone();
        self.capture_live_states_into_rig(&mut rig);
        rig.id = Uuid::new_v4().to_string();
        rig.name = name.to_string();
        self.storage.save_rig(&mut rig)?;
        let _ = self.storage.delete_rig_draft(&prev_id);
        *self.draft_pending_since.lock() = None;
        *self.active_draft_saved_at.lock() = None;
        self.active_restored_from_draft.store(false, Ordering::Relaxed);
        *self.active_rig.lock() = rig.clone();
        *self.history.lock() = RigHistory::new(rig.clone());
        *self.rigs.lock() = self.storage.list_rigs()?;
        {
            let mut cfg = self.config.lock();
            cfg.last_rig_id = Some(rig.id.clone());
            let _ = self.storage.save_config(&cfg);
        }
        let added_to = self.append_rig_to_active_setlist(&rig.id);
        self.emit_state_changed();
        let msg = match added_to {
            Some(sl_name) => format!("Saved \"{}\" (added to {})", rig.name, sl_name),
            None => format!("Saved as \"{}\"", rig.name),
        };
        self.emit_toast(msg, true);
        Ok(rig)
    }

    pub fn create_new_rig(&self, name: String) -> Result<Rig> {
        self.create_new_rig_with_options(name, false)
    }

    pub fn create_new_rig_with_options(&self, name: String, discard_current_draft: bool) -> Result<Rig> {
        let clean = if name.trim().is_empty() {
            "New Rig".to_string()
        } else {
            name.trim().to_string()
        };
        let mut rig = Rig::new_empty(clean);
        self.storage.save_rig(&mut rig)?;
        *self.rigs.lock() = self.storage.list_rigs()?;
        let added_to = self.append_rig_to_active_setlist(&rig.id);
        self.load_rig_with_options(&rig.id, discard_current_draft)?;
        let msg = match added_to {
            Some(sl_name) => format!("Created \"{}\" (added to {})", rig.name, sl_name),
            None => format!("Created \"{}\"", rig.name),
        };
        self.emit_toast(msg, true);
        Ok(rig)
    }

    pub fn rename_rig(
        &self,
        id: &str,
        name: String,
        color: Option<String>,
        clear_spillover: Option<bool>,
    ) -> Result<()> {
        let clean = name.trim();
        if clean.is_empty() {
            return Err(anyhow!("Name cannot be empty"));
        }
        let clean_color = color.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        let mut rig = self.storage.load_rig(id)?;
        rig.name = clean.to_string();
        if let Some(ref c) = clean_color {
            rig.color = c.clone();
        }
        if let Some(cs) = clear_spillover {
            rig.clear_spillover = cs;
        }
        self.storage.save_rig(&mut rig)?;
        let is_active = {
            let mut active = self.active_rig.lock();
            if active.id == id {
                active.name = clean.to_string();
                if let Some(ref c) = clean_color {
                    active.color = c.clone();
                }
                if let Some(cs) = clear_spillover {
                    active.clear_spillover = cs;
                }
                true
            } else {
                false
            }
        };
        if is_active {
            self.history.lock().update_metadata(clean, clean_color.as_deref(), clear_spillover);
            if self.history.lock().is_dirty() {
                self.persist_active_draft_now();
            }
        } else if let Ok(Some(mut draft)) = self.storage.load_rig_draft(id) {
            draft.name = clean.to_string();
            if let Some(ref c) = clean_color {
                draft.color = c.clone();
            }
            if let Some(cs) = clear_spillover {
                draft.clear_spillover = cs;
            }
            let _ = self.storage.save_rig_draft(&draft);
        }
        *self.rigs.lock() = self.storage.list_rigs()?;
        self.emit_state_changed();
        Ok(())
    }

    pub fn set_rig_clear_spillover(&self, clear_spillover: bool) {
        let snap = {
            let mut rig = self.active_rig.lock();
            rig.clear_spillover = clear_spillover;
            rig.clone()
        };
        self.record_rig_edit(
            if clear_spillover {
                "Spillover: Cut Previous Tails"
            } else {
                "Spillover: Allow Tails"
            },
            None,
            snap,
        );
        self.emit_state_changed();
    }

    pub fn set_rig_default_di(&self, path: Option<String>) -> Result<Option<String>> {
        let normalized = match path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let resolved = self.storage.resolve_resource_path(raw);
                if !resolved.is_file() {
                    return Err(anyhow!("DI loop file not found: {}", raw));
                }
                let stored = if let (Ok(di_canon), Ok(file_canon)) = (
                    std::fs::canonicalize(self.storage.di_dir()),
                    std::fs::canonicalize(&resolved),
                ) {
                    if let Ok(rel) = file_canon.strip_prefix(&di_canon) {
                        format!("di/{}", rel.to_string_lossy().replace('\\', "/"))
                    } else {
                        resolved.to_string_lossy().to_string()
                    }
                } else if let Ok(rel) = resolved.strip_prefix(self.storage.di_dir()) {
                    format!("di/{}", rel.to_string_lossy().replace('\\', "/"))
                } else {
                    resolved.to_string_lossy().to_string()
                };
                Some(stored)
            }
            None => None,
        };

        let (snap, rig_name) = {
            let mut rig = self.active_rig.lock();
            rig.default_di_wav = normalized.clone();
            (rig.clone(), rig.name.clone())
        };
        let label = match &normalized {
            Some(p) => {
                let stem = std::path::Path::new(p)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("DI Loop");
                format!("Default DI: {}", stem)
            }
            None => "Clear Default DI".into(),
        };
        self.record_rig_edit(&label, None, snap.clone());
        if normalized.is_some() {
            self.apply_rig_default_di(&snap);
        }
        self.emit_state_changed();
        match &normalized {
            Some(p) => {
                let stem = std::path::Path::new(p)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("DI Loop");
                self.emit_toast(format!("Default DI for '{}' set to {} (Save rig to persist)", rig_name, stem), true);
            }
            None => {
                self.emit_toast(format!("Cleared default DI for '{}' (Save rig to persist)", rig_name), true);
            }
        }
        Ok(normalized)
    }

    pub fn delete_rig(&self, id: &str) -> Result<()> {
        self.storage.delete_rig(id)?;
        // Remove deleted rig from any setlists that referenced it
        {
            let mut setlists = self.setlists.lock();
            for sl in setlists.iter_mut() {
                let before = sl.rig_ids.len();
                sl.rig_ids.retain(|rid| rid != id);
                if sl.rig_ids.len() != before {
                    let _ = self.storage.save_setlist(sl);
                }
            }
        }
        let remaining = self.storage.list_rigs()?;
        let was_active = self.active_rig.lock().id == id;
        *self.rigs.lock() = remaining.clone();
        if was_active {
            if let Some(first) = remaining.first() {
                self.load_rig_by_id(&first.id)?;
            } else {
                self.create_new_rig("Default Rig".into())?;
            }
        } else {
            self.emit_state_changed();
        }
        Ok(())
    }

    pub fn import_rig(&self, rig: Rig) -> Result<Rig> {
        self.import_rig_with_options(rig, false)
    }

    pub fn import_rig_with_options(&self, mut rig: Rig, discard_current_draft: bool) -> Result<Rig> {
        rig.id = Uuid::new_v4().to_string();
        rig.normalize();
        self.storage.save_rig(&mut rig)?;
        *self.rigs.lock() = self.storage.list_rigs()?;
        let added_to = self.append_rig_to_active_setlist(&rig.id);
        self.load_rig_with_options(&rig.id, discard_current_draft)?;
        let msg = match added_to {
            Some(sl_name) => format!("Imported \"{}\" (added to {})", rig.name, sl_name),
            None => format!("Imported \"{}\"", rig.name),
        };
        self.emit_toast(msg, true);
        Ok(rig)
    }

    pub fn save_setlist(&self, mut sl: Setlist) -> Result<Setlist> {
        if sl.id.is_empty() {
            sl.id = Uuid::new_v4().to_string();
        }
        self.storage.save_setlist(&sl)?;
        *self.setlists.lock() = self.storage.list_setlists()?;
        self.emit_state_changed();
        Ok(sl)
    }

    pub fn delete_setlist(&self, id: &str) -> Result<()> {
        self.storage.delete_setlist(id)?;
        *self.setlists.lock() = self.storage.list_setlists()?;
        let mut active = self.active_setlist_id.lock();
        if active.as_deref() == Some(id) {
            *active = None;
        }
        drop(active);
        self.emit_state_changed();
        Ok(())
    }

    pub fn select_setlist(&self, id: Option<String>) {
        *self.active_setlist_id.lock() = id.clone();
        let mut cfg = self.config.lock();
        cfg.last_setlist_id = id;
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
    }

    // ---- Signal Chain & Block Operations ----

    pub fn load_plugin_into_slot(&self, slot: usize, uid: &str, lane_override: Option<u8>) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot index out of range"));
        }
        let handle = self.audio.lock().handle.clone();
        let sr_u32 = handle.sample_rate();
        let sr = sr_u32 as f64;
        let max_bs = handle.buffer_size() as usize;

        let pooled = if uid.starts_with("builtin:") {
            None
        } else {
            self.take_warm_plugin(uid, sr_u32, max_bs, None, None)
        };
        let (desc, shared, mut meta) = if let Some((mut pooled_meta, pooled_proc)) = pooled {
            if let Some(d) = self.plugin_host.catalog().into_iter().find(|p| p.uid == uid) {
                {
                    let mut p = pooled_proc.lock();
                    if pooled_meta.file_path.is_some() {
                        let _ = p.set_file("");
                    }
                    p.reset();
                }
                pooled_meta.file_path = None;
                pooled_meta.state_hash = None;
                (d, pooled_proc, pooled_meta)
            } else {
                let (d, proc) = self.load_processor_safe(uid, sr, max_bs)?;
                (
                    d,
                    Arc::new(Mutex::new(proc)),
                    SlotMeta {
                        uid: uid.to_string(),
                        sample_rate: sr_u32,
                        max_block_size: max_bs,
                        file_path: None,
                        state_hash: None,
                        runtime: None,
                    },
                )
            }
        } else {
            let (d, proc) = self.load_processor_safe(uid, sr, max_bs)?;
            (
                d,
                Arc::new(Mutex::new(proc)),
                SlotMeta {
                    uid: uid.to_string(),
                    sample_rate: sr_u32,
                    max_block_size: max_bs,
                    file_path: None,
                    state_hash: None,
                    runtime: None,
                },
            )
        };
        // Record in recently-used plugin list (most recent first, max 24)
        {
            let mut cfg = self.config.lock();
            cfg.recent_plugins.retain(|u| u != &desc.uid);
            cfg.recent_plugins.insert(0, desc.uid.clone());
            cfg.recent_plugins.truncate(24);
            let _ = self.storage.save_config(&cfg);
        }
        let cur_tempo = self.active_rig.lock().tempo_bpm;
        let (params_vec, state_b64) = {
            let mut g = shared.lock();
            g.set_tempo(cur_tempo);
            g.reset();
            let rt = Arc::new(CachedSlotRuntime::from_processor(&**g));
            let pv = rt.params.clone();
            meta.runtime = Some(rt);
            (pv, g.get_state_b64().ok().flatten())
        };
        let initial_params: HashMap<usize, f32> = params_vec
            .iter()
            .map(|p| (p.index, p.value))
            .collect();
        let mut routing_params = [0.0_f32; 5];
        for p in &params_vec {
            if p.index < 5 {
                routing_params[p.index] = p.value;
            }
        }
        let pinned_params: Vec<usize> = (0..initial_params.len().min(8)).collect();

        let role = SlotRole::from_uid(&desc.uid);
        let lane = if role == SlotRole::Normal {
            lane_override.unwrap_or(0).min(1)
        } else {
            0
        };

        let strip = SlotStrip::default();

        // Close previous GUI if open & park replaced plugin in warm pool
        let prev_entry = {
            let mut procs = self.slot_processors.lock();
            let mut metas = self.slot_meta.lock();
            let old_p = procs[slot].replace(shared.clone());
            let old_m = metas[slot].replace(meta);
            (old_p, old_m)
        };
        if let Some(prev) = prev_entry.0 {
            self.close_gui_if_open(&prev);
            if let Some(old_m) = prev_entry.1 {
                self.park_warm_plugin(old_m, prev);
            }
        }

        handle.send(DspCommand::SetSlotProcessor {
            slot,
            processor: Some(shared),
            role,
            lane,
            enabled: true,
            strip: strip.clone(),
            routing_params,
        });

        let block = SlotBlock {
            plugin_uid: desc.uid.clone(),
            name: desc.name.clone(),
            custom_name: None,
            custom_category: None,
            custom_color: None,
            manufacturer: desc.manufacturer.clone(),
            format: desc.format,
            category: desc.category,
            enabled: true,
            lane,
            strip,
            params: initial_params,
            pinned_params,
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64,
            file_path: None,
            preset_name: None,
        };

        let mut auto_mix_slot: Option<usize> = None;
        {
            let mut rig = self.active_rig.lock();
            if slot >= rig.slots.len() {
                rig.slots.resize(slot + 1, None);
                handle.send(DspCommand::SetSlotCount(rig.slots.len()));
            }
            rig.slots[slot] = Some(block);

            // Convenience: when placing a Signal Splitter with no Signal Mixer after it yet,
            // auto-pair a Signal Mixer ahead with 2 empty slots (Path A + Path B) so both parallel
            // lanes are immediately ready for clicking or drag-and-drop.
            if role == SlotRole::Split {
                let has_mix_after = rig.slots[slot + 1..]
                    .iter()
                    .any(|s| s.as_ref().map(|b| b.is_mix()).unwrap_or(false));
                if !has_mix_after {
                    let preferred = (slot + 3).min(rig.slots.len().saturating_sub(1));
                    let existing_candidate = if slot + 2 < rig.slots.len() {
                        (preferred..rig.slots.len())
                            .find(|&i| rig.slots[i].is_none())
                            .or_else(|| (slot + 2..rig.slots.len()).rev().find(|&i| rig.slots[i].is_none()))
                    } else {
                        None
                    };

                    if let Some(c) = existing_candidate {
                        auto_mix_slot = Some(c);
                    } else if rig.slots.len() + 3 <= MAX_SLOTS {
                        // Insert 2 empty slots (Path A & Path B) + 1 slot for the companion Signal Mixer
                        // right after the new splitter without disturbing any blocks after it.
                        let insert_pos = slot + 1;
                        let mut procs = self.slot_processors.lock();
                        let mut metas = self.slot_meta.lock();
                        for _ in 0..3 {
                            rig.slots.insert(insert_pos, None);
                            Self::remap_rig_slot_indices_on_insert(&mut rig, insert_pos);
                            procs.insert(insert_pos, None);
                            procs.truncate(MAX_SLOTS);
                            metas.insert(insert_pos, None);
                            metas.truncate(MAX_SLOTS);
                        }
                        drop(metas);
                        drop(procs);
                        let layout_snap = rig.clone();
                        drop(rig);
                        self.sync_slot_layout_to_dsp(&layout_snap);
                        auto_mix_slot = Some(slot + 3);
                    } else if rig.slots.len() + 1 <= MAX_SLOTS {
                        let insert_pos = slot + 1;
                        let mut procs = self.slot_processors.lock();
                        let mut metas = self.slot_meta.lock();
                        rig.slots.insert(insert_pos, None);
                        Self::remap_rig_slot_indices_on_insert(&mut rig, insert_pos);
                        procs.insert(insert_pos, None);
                        procs.truncate(MAX_SLOTS);
                        metas.insert(insert_pos, None);
                        metas.truncate(MAX_SLOTS);
                        drop(metas);
                        drop(procs);
                        let layout_snap = rig.clone();
                        drop(rig);
                        self.sync_slot_layout_to_dsp(&layout_snap);
                        auto_mix_slot = Some(insert_pos);
                    }
                }
            }
        }

        if let Some(mix_idx) = auto_mix_slot {
            // Recursively install companion Signal Mixer
            let _ = self.load_plugin_into_slot(mix_idx, "builtin:mix", Some(0));
            return Ok(());
        }

        let snap = self.active_rig.lock().clone();
        self.record_rig_edit(format!("Add {} (Slot {})", desc.name, slot + 1), None, snap);
        self.emit_state_changed();
        Ok(())
    }

    pub fn remove_slot(&self, slot: usize) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let prev_entry = {
            let mut procs = self.slot_processors.lock();
            let mut metas = self.slot_meta.lock();
            (procs[slot].take(), metas[slot].take())
        };
        let handle = self.audio.lock().handle.clone();
        handle.send(DspCommand::SetSlotProcessor {
            slot,
            processor: None,
            role: SlotRole::Normal,
            lane: 0,
            enabled: false,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        });
        if let Some(prev) = prev_entry.0 {
            self.close_gui_if_open(&prev);
            if let Some(old_m) = prev_entry.1 {
                self.park_warm_plugin(old_m, prev);
            }
        }

        let mut rig = self.active_rig.lock();
        let old_name = rig.slots.get(slot).and_then(|s| s.as_ref()).map(|b| b.name.clone()).unwrap_or_default();
        if let Some(entry) = rig.slots.get_mut(slot) {
            *entry = None;
        }
        let snap = rig.clone();
        drop(rig);

        self.record_rig_edit(format!("Remove {} (Slot {})", old_name, slot + 1), None, snap);
        self.emit_state_changed();
        Ok(())
    }

    pub fn move_slot(&self, from: usize, to: usize, target_lane: Option<u8>) -> Result<()> {
        self.move_slot_ex(from, to, target_lane, false)?;
        Ok(())
    }

    /// Moves a slot block either by swapping (`insert = false`) or by relocating/inserting
    /// it into `to` (`insert = true`, used when dropping onto a virtual `+` inside a Split lane).
    /// Returns the block's final slot index.
    pub fn move_slot_ex(
        &self,
        from: usize,
        to: usize,
        target_lane: Option<u8>,
        insert: bool,
    ) -> Result<usize> {
        let slot_len = self.active_rig.lock().slots.len();
        if from >= slot_len {
            return Ok(from);
        }

        if insert {
            let insert_at = to.min(slot_len);
            let dst = if from < insert_at {
                insert_at.saturating_sub(1)
            } else {
                insert_at
            };
            let dst = dst.min(slot_len.saturating_sub(1));

            let snap = {
                let mut rig = self.active_rig.lock();
                if from != dst {
                    let blk = rig.slots.remove(from);
                    rig.slots.insert(dst, blk);
                    Self::remap_rig_slot_indices_on_relocate(&mut rig, from, dst);

                    let mut procs = self.slot_processors.lock();
                    let mut metas = self.slot_meta.lock();
                    let p = if from < procs.len() { procs.remove(from) } else { None };
                    procs.insert(dst, p);
                    procs.truncate(MAX_SLOTS);
                    while procs.len() < MAX_SLOTS {
                        procs.push(None);
                    }
                    let m = if from < metas.len() { metas.remove(from) } else { None };
                    metas.insert(dst, m);
                    metas.truncate(MAX_SLOTS);
                    while metas.len() < MAX_SLOTS {
                        metas.push(None);
                    }
                }
                if let Some(lane) = target_lane {
                    let l = lane.min(1);
                    if let Some(Some(b)) = rig.slots.get_mut(dst) {
                        if !b.is_split() && !b.is_mix() {
                            b.lane = l;
                        }
                    }
                }
                rig.clone()
            };

            self.sync_slot_layout_to_dsp(&snap);
            let moved_name = snap
                .slots
                .get(dst)
                .and_then(|s| s.as_ref())
                .map(|b| b.name.clone())
                .unwrap_or_else(|| format!("Slot {}", dst + 1));
            self.record_rig_edit(
                format!(
                    "Move {} → Slot {} (Path {})",
                    moved_name,
                    dst + 1,
                    if target_lane.unwrap_or(0) == 1 { "B" } else { "A" }
                ),
                None,
                snap,
            );
            self.emit_state_changed();
            return Ok(dst);
        }

        if to >= slot_len {
            return Ok(from);
        }

        let prev_from_lane = self
            .active_rig
            .lock()
            .slots
            .get(from)
            .and_then(|s| s.as_ref())
            .map(|b| b.lane)
            .unwrap_or(0);

        if from != to {
            self.slot_processors.lock().swap(from, to);
            self.slot_meta.lock().swap(from, to);
            self.audio.lock().handle.send(DspCommand::SwapSlots(from, to));
            self.active_rig.lock().slots.swap(from, to);
        }

        {
            let mut rig = self.active_rig.lock();
            if let Some(lane) = target_lane {
                let l = lane.min(1);
                if let Some(Some(b)) = rig.slots.get_mut(to) {
                    if !b.is_split() && !b.is_mix() {
                        b.lane = l;
                        self.audio.lock().handle.send(DspCommand::SetSlotLane { slot: to, lane: l });
                    }
                }
            }
            // If another block was swapped back into `from`, give it `from`'s previous lane so
            // swapping Path A ↔ Path B or outside ↔ Path B never leaves stale lane assignments.
            if from != to {
                if let Some(Some(b)) = rig.slots.get_mut(from) {
                    if !b.is_split() && !b.is_mix() && b.lane != prev_from_lane {
                        b.lane = prev_from_lane;
                        self.audio.lock().handle.send(DspCommand::SetSlotLane {
                            slot: from,
                            lane: prev_from_lane,
                        });
                    }
                }
            }
        }

        let snap = self.active_rig.lock().clone();
        self.record_rig_edit(
            if from == to {
                format!("Move Slot {} to Path {}", to + 1, if target_lane.unwrap_or(0) == 1 { "B" } else { "A" })
            } else {
                format!("Move Slot {} ↔ {}", from + 1, to + 1)
            },
            None,
            snap,
        );
        self.emit_state_changed();
        Ok(to)
    }

    pub fn set_slot_lane(&self, slot: usize, lane: u8) -> Result<()> {
        let l = lane.min(1);
        let mut rig = self.active_rig.lock();
        let Some(Some(b)) = rig.slots.get_mut(slot) else {
            return Ok(());
        };
        if b.is_split() || b.is_mix() {
            return Ok(());
        }
        b.lane = l;
        let name = b.name.clone();
        let snap = rig.clone();
        drop(rig);

        self.audio.lock().handle.send(DspCommand::SetSlotLane { slot, lane: l });
        self.record_rig_edit(format!("{} → Path {}", name, if l == 1 { "B" } else { "A" }), None, snap);
        self.emit_state_changed();
        Ok(())
    }

    pub fn add_slot(&self, lane_hint: Option<u8>, insert_at: Option<usize>) -> Result<usize> {
        let mut rig = self.active_rig.lock();
        if rig.slots.len() >= MAX_SLOTS {
            return Err(anyhow!("Maximum of {} slots reached", MAX_SLOTS));
        }
        let idx = if let Some(pos) = insert_at {
            let p = pos.min(rig.slots.len());
            rig.slots.insert(p, None);
            Self::remap_rig_slot_indices_on_insert(&mut rig, p);
            // Shift processors & metadata to stay aligned with inserted empty slot
            let mut procs = self.slot_processors.lock();
            let mut metas = self.slot_meta.lock();
            procs.insert(p, None);
            procs.truncate(MAX_SLOTS);
            metas.insert(p, None);
            metas.truncate(MAX_SLOTS);
            p
        } else {
            rig.slots.push(None);
            rig.slots.len() - 1
        };
        let _ = lane_hint;
        let snap = rig.clone();
        drop(rig);

        // Re-sync slot positions cleanly to DSP graph
        self.sync_slot_layout_to_dsp(&snap);
        self.record_rig_edit(format!("Add Slot {} ({} total)", idx + 1, snap.slots.len()), None, snap);
        self.emit_state_changed();
        Ok(idx)
    }

    /// Clones an occupied plugin block (parameters, strip, file path, custom labels, and live
    /// AU/VST3 native state) into a new independent instance inserted right after `slot`.
    pub fn duplicate_slot(&self, slot: usize) -> Result<usize> {
        let mut orig = {
            let rig = self.active_rig.lock();
            if rig.slots.len() >= MAX_SLOTS {
                return Err(anyhow!("Maximum of {} slots reached", MAX_SLOTS));
            }
            if slot >= rig.slots.len() {
                return Err(anyhow!("Slot out of range"));
            }
            rig.slots[slot]
                .clone()
                .ok_or_else(|| anyhow!("Slot {} is empty", slot + 1))?
        };
        if orig.is_split() || orig.is_mix() {
            return Err(anyhow!("Signal Splitter and Signal Mixer blocks cannot be duplicated"));
        }

        // Capture freshest live native AU/VST3 state from the source processor if running
        let src_proc = self.slot_processors.lock().get(slot).cloned().flatten();
        if let Some(sp) = src_proc {
            if let Ok(Some(live_b64)) = sp.lock().get_state_b64() {
                orig.state_b64 = Some(live_b64);
            }
        }

        let handle = self.audio.lock().handle.clone();
        let sr_u32 = handle.sample_rate();
        let sr = sr_u32 as f64;
        let max_bs = handle.buffer_size() as usize;

        // Always load a fresh independent instance (or take from warm pool)
        let (shared, mut meta) = if let Some((mut pooled_meta, pooled_proc)) =
            self.take_warm_plugin(&orig.plugin_uid, sr_u32, max_bs, orig.file_path.as_deref(), None)
        {
            pooled_proc.lock().reset();
            pooled_meta.file_path = None;
            pooled_meta.state_hash = None;
            (pooled_proc, pooled_meta)
        } else {
            let (_, proc) = self.load_processor_safe(&orig.plugin_uid, sr, max_bs)?;
            (
                Arc::new(Mutex::new(proc)),
                SlotMeta {
                    uid: orig.plugin_uid.clone(),
                    sample_rate: sr_u32,
                    max_block_size: max_bs,
                    file_path: None,
                    state_hash: None,
                    runtime: None,
                },
            )
        };

        let cur_tempo = self.active_rig.lock().tempo_bpm;
        // Hydrate the new instance with exact file, native state, and parameter values
        {
            let mut g = shared.lock();
            g.set_tempo(cur_tempo);
            if let Some(ref fp) = orig.file_path {
                let resolved = self.resolve_slot_file_path(fp);
                if let Err(e) = g.set_file(&resolved) {
                    warn!("Duplicate slot failed to load file '{}': {}", fp, e);
                } else {
                    meta.file_path = Some(fp.clone());
                }
            }
            if let Some(ref b64) = orig.state_b64 {
                if let Err(e) = g.set_state_b64(b64) {
                    warn!("Duplicate slot failed to restore native state: {}", e);
                }
            }
            for (&idx, &val) in &orig.params {
                g.set_param(idx, val);
            }
            meta.runtime = Some(Arc::new(CachedSlotRuntime::from_processor(&**g)));
            meta.state_hash = Some(compute_slot_state_hash(&orig));
        }

        let dst = slot + 1;
        let dup_name = orig.name.clone();
        let snap = {
            let mut rig = self.active_rig.lock();
            if rig.slots.len() >= MAX_SLOTS {
                return Err(anyhow!("Maximum of {} slots reached", MAX_SLOTS));
            }
            let p = dst.min(rig.slots.len());
            rig.slots.insert(p, Some(orig));
            Self::remap_rig_slot_indices_on_insert(&mut rig, p);

            let mut procs = self.slot_processors.lock();
            let mut metas = self.slot_meta.lock();
            procs.insert(p, Some(shared));
            procs.truncate(MAX_SLOTS);
            metas.insert(p, Some(meta));
            metas.truncate(MAX_SLOTS);

            rig.clone()
        };

        self.sync_slot_layout_to_dsp(&snap);
        self.record_rig_edit(format!("Duplicate {} to Slot {}", dup_name, dst + 1), None, snap);
        self.emit_state_changed();
        Ok(dst)
    }

    fn snapshot_slot_block(&self, slot: usize) -> Result<SlotBlock> {
        let mut orig = {
            let rig = self.active_rig.lock();
            if slot >= rig.slots.len() {
                return Err(anyhow!("Slot out of range"));
            }
            rig.slots[slot]
                .clone()
                .ok_or_else(|| anyhow!("Slot {} is empty", slot + 1))?
        };
        if orig.is_split() || orig.is_mix() {
            return Err(anyhow!("Signal Splitter and Signal Mixer blocks are not supported for this action"));
        }
        let src_proc = self.slot_processors.lock().get(slot).cloned().flatten();
        if let Some(sp) = src_proc {
            if let Ok(Some(live_b64)) = sp.lock().get_state_b64() {
                orig.state_b64 = Some(live_b64);
            }
        }
        Ok(orig)
    }

    /// Snapshots an occupied plugin block (including freshest live AU/VST3 native state) into
    /// the server-side clipboard so it can be pasted across slots, across rigs, or from any device.
    pub fn copy_slot(&self, slot: usize) -> Result<String> {
        let orig = self.snapshot_slot_block(slot)?;
        let name = orig.name.clone();
        *self.slot_clipboard.lock() = Some(orig);
        self.emit_state_changed();
        Ok(name)
    }

    /// Pastes the clipboard plugin/settings onto `slot` (or inserts after `slot` when `insert_after` is true).
    /// When pasting onto a slot that already holds the exact same plugin UID, updates parameters, strip,
    /// file path, and native state in-place with zero plugin reload!
    pub fn paste_slot(&self, slot: usize, insert_after: bool) -> Result<(usize, String, &'static str)> {
        let copied = self
            .slot_clipboard
            .lock()
            .clone()
            .ok_or_else(|| anyhow!("Clipboard is empty — copy a plugin first"))?;
        self.apply_block_to_slot(copied, slot, insert_after, "Paste")
    }

    pub fn list_block_presets(&self) -> Vec<BlockPresetSummary> {
        self.block_presets.lock().clone()
    }

    pub(crate) fn refresh_block_presets_cache(&self) {
        if let Ok(list) = self.storage.list_block_presets() {
            let summaries: Vec<BlockPresetSummary> = list.into_iter().map(|p| p.summary()).collect();
            *self.block_presets.lock() = summaries;
        }
    }

    /// Saves the currently loaded block in `slot` (including live native state, params, EQ/mix strip,
    /// and NAM/IR file path) as a global reusable Block Preset.
    pub fn save_block_preset(&self, slot: usize, name: String) -> Result<BlockPresetSummary> {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err(anyhow!("Preset name cannot be empty"));
        }
        let mut blk = self.snapshot_slot_block(slot)?;
        blk.preset_name = Some(trimmed.clone());
        let preset = BlockPreset::new(trimmed, blk);
        let summary = preset.summary();
        self.storage.save_block_preset(&preset)?;
        self.refresh_block_presets_cache();
        self.emit_state_changed();
        Ok(summary)
    }

    /// Loads a global Block Preset into `slot` (in-place zero-reload if same plugin UID,
    /// replace if empty/different, or insert into next slot when `insert_after` is true).
    pub fn apply_block_preset(
        &self,
        id: &str,
        slot: usize,
        insert_after: bool,
    ) -> Result<(usize, String, &'static str)> {
        let mut preset = self.storage.load_block_preset(id)?;
        preset.block.preset_name = Some(preset.name.clone());
        let label = format!("Preset '{}'", preset.name);
        let (dst, _, mode) = self.apply_block_to_slot(preset.block, slot, insert_after, &label)?;
        Ok((dst, preset.name, mode))
    }

    pub fn rename_block_preset(&self, id: &str, name: String) -> Result<BlockPresetSummary> {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err(anyhow!("Preset name cannot be empty"));
        }
        let mut preset = self.storage.load_block_preset(id)?;
        preset.name = trimmed.clone();
        preset.block.preset_name = Some(trimmed);
        let summary = preset.summary();
        self.storage.save_block_preset(&preset)?;
        self.refresh_block_presets_cache();
        self.emit_state_changed();
        Ok(summary)
    }

    pub fn delete_block_preset(&self, id: &str) -> Result<()> {
        self.storage.delete_block_preset(id)?;
        self.refresh_block_presets_cache();
        self.emit_state_changed();
        Ok(())
    }

    fn apply_block_to_slot(
        &self,
        mut copied: SlotBlock,
        slot: usize,
        insert_after: bool,
        history_verb: &str,
    ) -> Result<(usize, String, &'static str)> {
        if copied.is_split() || copied.is_mix() {
            return Err(anyhow!("Signal Splitter and Signal Mixer blocks cannot be pasted or loaded as presets"));
        }

        let (rig_len, target_existing, target_lane) = {
            let rig = self.active_rig.lock();
            if slot >= rig.slots.len() {
                return Err(anyhow!("Slot out of range"));
            }
            let existing = rig.slots[slot].clone();
            let lane = existing
                .as_ref()
                .filter(|b| !b.is_split() && !b.is_mix())
                .map(|b| b.lane)
                .unwrap_or(0);
            (rig.slots.len(), existing, lane)
        };

        if insert_after && rig_len >= MAX_SLOTS {
            return Err(anyhow!("Maximum of {} slots reached", MAX_SLOTS));
        }

        let name = copied.name.clone();

        // Fast path: in-place settings apply onto the exact same plugin (zero reload!)
        if !insert_after {
            if let Some(ref existing) = target_existing {
                if existing.plugin_uid == copied.plugin_uid {
                    let proc_opt = self.slot_processors.lock().get(slot).cloned().flatten();
                    if let Some(proc_arc) = proc_opt {
                        let mut g = proc_arc.lock();
                        let mut loaded_file: Option<String> = None;
                        if let Some(ref fp) = copied.file_path {
                            let resolved = self.resolve_slot_file_path(fp);
                            if let Err(e) = g.set_file(&resolved) {
                                warn!("{} failed to load file '{}': {}", history_verb, fp, e);
                            } else {
                                loaded_file = Some(fp.clone());
                            }
                        }
                        if let Some(ref b64) = copied.state_b64 {
                            if let Err(e) = g.set_state_b64(b64) {
                                warn!("{} failed to restore native state: {}", history_verb, e);
                            }
                        }
                        for (&idx, &val) in &copied.params {
                            g.set_param(idx, val);
                        }
                        let rt = Arc::new(CachedSlotRuntime::from_processor(&**g));
                        drop(g);

                        let snap = {
                            let mut rig = self.active_rig.lock();
                            if let Some(Some(dst_blk)) = rig.slots.get_mut(slot) {
                                dst_blk.params = copied.params.clone();
                                dst_blk.strip = copied.strip.clone();
                                dst_blk.pinned_params = copied.pinned_params.clone();
                                dst_blk.param_labels = copied.param_labels.clone();
                                dst_blk.param_overrides = copied.param_overrides.clone();
                                dst_blk.state_b64 = copied.state_b64.clone();
                                dst_blk.file_path = copied.file_path.clone();
                                dst_blk.preset_name = copied.preset_name.clone();
                                let hash = compute_slot_state_hash(dst_blk);
                                if let Some(Some(m)) = self.slot_meta.lock().get_mut(slot) {
                                    m.runtime = Some(rt);
                                    m.file_path = loaded_file.or_else(|| dst_blk.file_path.clone());
                                    m.state_hash = Some(hash);
                                }
                            }
                            rig.clone()
                        };
                        self.audio.lock().handle.send(DspCommand::SetSlotStrip {
                            slot,
                            strip: copied.strip,
                        });
                        self.record_rig_edit(format!("{} Settings to {}", history_verb, name), None, snap);
                        self.emit_state_changed();
                        return Ok((slot, name, "settings"));
                    }
                }
            }
        }

        // Otherwise instantiate a fresh independent plugin instance and hydrate its state
        copied.lane = target_lane;
        let handle = self.audio.lock().handle.clone();
        let sr_u32 = handle.sample_rate();
        let sr = sr_u32 as f64;
        let max_bs = handle.buffer_size() as usize;

        let (shared, mut meta) = if let Some((mut pooled_meta, pooled_proc)) =
            self.take_warm_plugin(&copied.plugin_uid, sr_u32, max_bs, copied.file_path.as_deref(), None)
        {
            pooled_proc.lock().reset();
            pooled_meta.file_path = None;
            pooled_meta.state_hash = None;
            (pooled_proc, pooled_meta)
        } else {
            let (_, proc) = self.load_processor_safe(&copied.plugin_uid, sr, max_bs)?;
            (
                Arc::new(Mutex::new(proc)),
                SlotMeta {
                    uid: copied.plugin_uid.clone(),
                    sample_rate: sr_u32,
                    max_block_size: max_bs,
                    file_path: None,
                    state_hash: None,
                    runtime: None,
                },
            )
        };

        let cur_tempo = self.active_rig.lock().tempo_bpm;
        {
            let mut g = shared.lock();
            g.set_tempo(cur_tempo);
            if let Some(ref fp) = copied.file_path {
                let resolved = self.resolve_slot_file_path(fp);
                if let Err(e) = g.set_file(&resolved) {
                    warn!("{} failed to load file '{}': {}", history_verb, fp, e);
                } else {
                    meta.file_path = Some(fp.clone());
                }
            }
            if let Some(ref b64) = copied.state_b64 {
                if let Err(e) = g.set_state_b64(b64) {
                    warn!("{} failed to restore native state: {}", history_verb, e);
                }
            }
            for (&idx, &val) in &copied.params {
                g.set_param(idx, val);
            }
            meta.runtime = Some(Arc::new(CachedSlotRuntime::from_processor(&**g)));
            meta.state_hash = Some(compute_slot_state_hash(&copied));
        }

        if insert_after {
            let dst = slot + 1;
            let snap = {
                let mut rig = self.active_rig.lock();
                if rig.slots.len() >= MAX_SLOTS {
                    return Err(anyhow!("Maximum of {} slots reached", MAX_SLOTS));
                }
                let p = dst.min(rig.slots.len());
                rig.slots.insert(p, Some(copied));
                Self::remap_rig_slot_indices_on_insert(&mut rig, p);

                let mut procs = self.slot_processors.lock();
                let mut metas = self.slot_meta.lock();
                procs.insert(p, Some(shared));
                procs.truncate(MAX_SLOTS);
                metas.insert(p, Some(meta));
                metas.truncate(MAX_SLOTS);

                rig.clone()
            };
            self.sync_slot_layout_to_dsp(&snap);
            self.record_rig_edit(format!("{} {} after Slot {}", history_verb, name, slot + 1), None, snap);
            self.emit_state_changed();
            Ok((dst, name, "insert"))
        } else {
            let (snap, prev_entry) = {
                let mut rig = self.active_rig.lock();
                rig.slots[slot] = Some(copied);
                let mut procs = self.slot_processors.lock();
                let mut metas = self.slot_meta.lock();
                let old_p = procs[slot].replace(shared);
                let old_m = metas[slot].replace(meta);
                (rig.clone(), (old_p, old_m))
            };
            self.sync_slot_layout_to_dsp(&snap);
            if let Some(prev) = prev_entry.0 {
                self.close_gui_if_open(&prev);
                if let Some(old_m) = prev_entry.1 {
                    self.park_warm_plugin(old_m, prev);
                }
            }
            self.record_rig_edit(format!("{} {} into Slot {}", history_verb, name, slot + 1), None, snap);
            self.emit_state_changed();
            Ok((slot, name, "replace"))
        }
    }

    pub fn delete_slot(&self, slot: usize) -> Result<usize> {
        let (snap, removed_block, removed_entry) = {
            let mut rig = self.active_rig.lock();
            if rig.slots.len() <= MIN_SLOTS {
                return Err(anyhow!("Cannot remove the last slot"));
            }
            if slot >= rig.slots.len() {
                return Err(anyhow!("Slot out of range"));
            }
            let removed_block = rig.slots.remove(slot);
            Self::remap_rig_slot_indices_on_delete(&mut rig, slot);

            let removed_entry = {
                let mut procs = self.slot_processors.lock();
                let mut metas = self.slot_meta.lock();
                let p = if slot < procs.len() { procs.remove(slot) } else { None };
                while procs.len() < MAX_SLOTS {
                    procs.push(None);
                }
                let m = if slot < metas.len() { metas.remove(slot) } else { None };
                while metas.len() < MAX_SLOTS {
                    metas.push(None);
                }
                (p, m)
            };

            let snap = rig.clone();
            (snap, removed_block, removed_entry)
        };

        self.sync_slot_layout_to_dsp(&snap);

        if let Some(prev) = removed_entry.0 {
            self.close_gui_if_open(&prev);
            if let Some(old_m) = removed_entry.1 {
                self.park_warm_plugin(old_m, prev);
            }
        }

        let count = snap.slots.len();
        info!(
            "Deleted slot {} ({}) -> {} slot(s) active",
            slot + 1,
            removed_block.as_ref().map(|b| b.name.as_str()).unwrap_or("empty"),
            count
        );
        let label = match removed_block {
            Some(b) => format!("Delete Slot {} ({}) ({} total)", slot + 1, b.name, count),
            None => format!("Delete Slot {} ({} total)", slot + 1, count),
        };
        self.record_rig_edit(label, None, snap);
        self.emit_state_changed();
        Ok(count)
    }

    /// Remove all empty slots from the active rig (keeping at least 1 slot if all slots are empty),
    /// remapping processors, metadata, footswitches, scenes, and expression pedals cleanly.
    /// Returns `(removed_count, new_slot_count)`.
    pub fn compact_slots(&self) -> Result<(usize, usize)> {
        let (snap, removed) = {
            let mut rig = self.active_rig.lock();
            let orig_len = rig.slots.len();
            let mut old_to_new: Vec<Option<usize>> = vec![None; orig_len];
            let mut new_slots: Vec<Option<SlotBlock>> = Vec::with_capacity(orig_len);
            for (old_i, slot_opt) in rig.slots.drain(..).enumerate() {
                if slot_opt.is_some() {
                    old_to_new[old_i] = Some(new_slots.len());
                    new_slots.push(slot_opt);
                }
            }
            if new_slots.is_empty() {
                new_slots.push(None);
            }
            let removed = orig_len.saturating_sub(new_slots.len());
            if removed == 0 {
                rig.slots = new_slots;
                return Ok((0, orig_len));
            }
            rig.slots = new_slots;

            // Remap footswitches, scene slot snapshots, and expression pedals
            for fs in &mut rig.footswitches {
                fs.target_slot = fs
                    .target_slot
                    .and_then(|s| old_to_new.get(s).copied().flatten());
                if !fs.scene_slots.is_empty() {
                    fs.scene_slots = fs
                        .scene_slots
                        .drain()
                        .filter_map(|(k, v)| old_to_new.get(k).copied().flatten().map(|nk| (nk, v)))
                        .collect();
                }
            }
            for ep in &mut rig.expression_pedals {
                ep.target_slot = ep
                    .target_slot
                    .and_then(|s| old_to_new.get(s).copied().flatten());
            }

            // Compact slot_processors and slot_meta in lockstep
            {
                let mut procs = self.slot_processors.lock();
                let mut metas = self.slot_meta.lock();
                let mut next_procs: Vec<Option<SharedProcessor>> = vec![None; MAX_SLOTS];
                let mut next_metas: Vec<Option<SlotMeta>> = vec![None; MAX_SLOTS];
                for (old_i, mapped) in old_to_new.iter().enumerate() {
                    if let Some(new_i) = *mapped {
                        if old_i < procs.len() && new_i < MAX_SLOTS {
                            next_procs[new_i] = procs[old_i].take();
                        }
                        if old_i < metas.len() && new_i < MAX_SLOTS {
                            next_metas[new_i] = metas[old_i].take();
                        }
                    }
                }
                *procs = next_procs;
                *metas = next_metas;
            }

            (rig.clone(), removed)
        };

        let new_len = snap.slots.len();
        self.sync_slot_layout_to_dsp(&snap);
        self.record_rig_edit(
            format!("Trim {} Empty Slot{} ({} total)", removed, if removed == 1 { "" } else { "s" }, new_len),
            None,
            snap,
        );
        self.emit_state_changed();
        Ok((removed, new_len))
    }

    fn remap_rig_slot_indices_on_relocate(rig: &mut Rig, from: usize, to: usize) {
        if from == to {
            return;
        }
        let remap = |s: usize| -> usize {
            if s == from {
                to
            } else if from < to && s > from && s <= to {
                s - 1
            } else if to < from && s >= to && s < from {
                s + 1
            } else {
                s
            }
        };
        for fs in &mut rig.footswitches {
            if let Some(s) = fs.target_slot.as_mut() {
                *s = remap(*s);
            }
            if !fs.scene_slots.is_empty() {
                fs.scene_slots = fs
                    .scene_slots
                    .drain()
                    .map(|(k, v)| (remap(k), v))
                    .collect();
            }
        }
        for ep in &mut rig.expression_pedals {
            if let Some(s) = ep.target_slot.as_mut() {
                *s = remap(*s);
            }
        }
    }

    fn remap_rig_slot_indices_on_insert(rig: &mut Rig, insert_at: usize) {
        for fs in &mut rig.footswitches {
            if let Some(s) = fs.target_slot.as_mut() {
                if *s >= insert_at {
                    *s += 1;
                }
            }
            if !fs.scene_slots.is_empty() {
                fs.scene_slots = fs
                    .scene_slots
                    .drain()
                    .map(|(k, v)| (if k >= insert_at { k + 1 } else { k }, v))
                    .collect();
            }
        }
        for ep in &mut rig.expression_pedals {
            if let Some(s) = ep.target_slot.as_mut() {
                if *s >= insert_at {
                    *s += 1;
                }
            }
        }
    }

    fn remap_rig_slot_indices_on_delete(rig: &mut Rig, deleted: usize) {
        for fs in &mut rig.footswitches {
            fs.target_slot = match fs.target_slot {
                Some(s) if s == deleted => None,
                Some(s) if s > deleted => Some(s - 1),
                other => other,
            };
            if !fs.scene_slots.is_empty() {
                fs.scene_slots = fs
                    .scene_slots
                    .drain()
                    .filter_map(|(k, v)| {
                        if k == deleted {
                            None
                        } else if k > deleted {
                            Some((k - 1, v))
                        } else {
                            Some((k, v))
                        }
                    })
                    .collect();
            }
        }
        for ep in &mut rig.expression_pedals {
            ep.target_slot = match ep.target_slot {
                Some(s) if s == deleted => None,
                Some(s) if s > deleted => Some(s - 1),
                other => other,
            };
        }
    }

    fn sync_slot_layout_to_dsp(&self, rig: &Rig) {
        let handle = self.audio.lock().handle.clone();
        // SetSlotCount also atomically clears and detaches every slot >= rig.slots.len() in DspGraph.
        handle.send(DspCommand::SetSlotCount(rig.slots.len()));
        let procs = self.slot_processors.lock();
        let active_len = rig.slots.len().min(MAX_SLOTS);
        for slot_idx in 0..active_len {
            if let (Some(Some(block)), Some(shared)) = (rig.slots.get(slot_idx), procs[slot_idx].as_ref()) {
                let mut routing_params = [0.0_f32; 5];
                for (&k, &v) in &block.params {
                    if k < 5 { routing_params[k] = v; }
                }
                handle.send(DspCommand::SetSlotProcessor {
                    slot: slot_idx,
                    processor: Some(shared.clone()),
                    role: SlotRole::from_uid(&block.plugin_uid),
                    lane: block.lane,
                    enabled: block.enabled,
                    strip: block.strip.clone(),
                    routing_params,
                });
            } else {
                handle.send(DspCommand::SetSlotProcessor {
                    slot: slot_idx,
                    processor: None,
                    role: SlotRole::Normal,
                    lane: 0,
                    enabled: false,
                    strip: SlotStrip::default(),
                    routing_params: [0.0; 5],
                });
            }
        }
    }

    pub fn set_slot_enabled(&self, slot: usize, enabled: bool) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let mut rig = self.active_rig.lock();
        let name = if let Some(b) = rig.slots[slot].as_mut() {
            if b.enabled == enabled {
                return Ok(());
            }
            b.enabled = enabled;
            b.name.clone()
        } else {
            return Ok(());
        };
        let snap = rig.clone();
        drop(rig);
        self.audio.lock().handle.send(DspCommand::SetSlotEnabled { slot, enabled });

        self.record_rig_edit(
            format!("{} {}", if enabled { "Enable" } else { "Bypass" }, name),
            None,
            snap,
        );
        self.emit_state_changed();
        Ok(())
    }

    pub fn set_slot_param(&self, slot: usize, param_index: usize, value: f32) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let v = value.clamp(0.0, 1.0);
        self.recent_host_param_writes
            .lock()
            .insert((slot, param_index), std::time::Instant::now());

        let audio_running = {
            let a = self.audio.lock();
            a.handle.send(DspCommand::SetSlotParam {
                slot,
                param_index,
                value: v,
            });
            a.handle.is_running()
        };

        // When audio is in standby, DspGraph::process isn't draining the command queue,
        // so apply directly to the plugin processor so floating AU/VST3 windows update
        // immediately and poll_external_plugin_params stays in sync.
        if !audio_running {
            if let Some(Some(proc_arc)) = self.slot_processors.lock().get(slot) {
                if let Some(mut g) = proc_arc.try_lock() {
                    g.set_param(param_index, v);
                }
            }
        }

        if let Some(Some(m)) = self.slot_meta.lock().get_mut(slot) {
            m.state_hash = None;
        }
        let (label, conv_space_update) = {
            let mut rig = self.active_rig.lock();
            if let Some(b) = rig.slots[slot].as_mut() {
                b.params.insert(param_index, v);
                let conv_upd = if b.plugin_uid == "builtin:conv_reverb"
                    && param_index == 0
                    && b.file_path.as_deref().map(str::trim).unwrap_or("").is_empty()
                {
                    let max_idx = rig_dsp::conv_reverb::BUILTIN_SPACES.len().saturating_sub(1);
                    Some((v * max_idx as f32).round() as usize)
                } else {
                    None
                };
                (format!("{} param {}", b.display_name(), param_index), conv_upd)
            } else {
                return Ok(());
            }
        };
        if let Some(space_idx) = conv_space_update {
            let sr = self.audio.lock().handle.sample_rate();
            let pv = rig_dsp::conv_reverb::preview_for_builtin_space(space_idx, sr);
            if let Some(Some(m)) = self.slot_meta.lock().get_mut(slot) {
                if let Some(ref mut rt_arc) = m.runtime {
                    Arc::make_mut(rt_arc).ir_preview = Some(pv);
                }
            }
        }
        let snap = self.active_rig.lock().clone();

        self.record_rig_edit(
            label,
            Some(format!("param:{}:{}", slot, param_index)),
            snap,
        );
        self.emit_state_changed();
        Ok(())
    }

    /// Best-effort non-blocking plugin-formatted display string for a parameter value.
    pub fn format_slot_param_value(&self, slot: usize, param_index: usize, value: f32) -> Option<String> {
        let clamped = value.clamp(0.0, 1.0);
        let proc_arc = self.slot_processors.lock().get(slot).cloned().flatten()?;
        let disp = {
            let guard = proc_arc.try_lock()?;
            guard.format_param_value(param_index, clamped)
        };
        if let Some(ref d) = disp {
            if let Some(Some(meta)) = self.slot_meta.lock().get_mut(slot) {
                if let Some(ref mut rt_arc) = meta.runtime {
                    let rt = Arc::make_mut(rt_arc);
                    if let Some(p) = rt.params.iter_mut().find(|p| p.index == param_index) {
                        p.value = clamped;
                        p.display_value = Some(d.clone());
                    }
                }
            }
        }
        disp
    }

    pub fn set_slot_strip(&self, slot: usize, strip: SlotStrip) -> Result<()> {
        self.set_slot_strip_live(slot, strip, true)
    }

    pub fn set_slot_strip_live(&self, slot: usize, strip: SlotStrip, commit: bool) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        self.audio.lock().handle.send(DspCommand::SetSlotStrip {
            slot,
            strip: strip.clone(),
        });
        let mut rig = self.active_rig.lock();
        if let Some(b) = rig.slots[slot].as_mut() {
            b.strip = strip;
        }
        let snap = if commit { Some(rig.clone()) } else { None };
        drop(rig);

        if let Some(snap) = snap {
            self.record_rig_edit(
                format!("Slot {} Mix/EQ", slot + 1),
                Some(format!("strip:{}", slot)),
                snap,
            );
            self.emit_state_changed();
        }
        Ok(())
    }

    pub fn set_slot_pinned(&self, slot: usize, pinned: Vec<usize>) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let snap = {
            let mut rig = self.active_rig.lock();
            if let Some(b) = rig.slots[slot].as_mut() {
                b.pinned_params = pinned;
                Some(rig.clone())
            } else {
                None
            }
        };
        if let Some(snap) = snap {
            self.record_rig_edit(format!("Pin params (Slot {})", slot + 1), None, snap);
        }
        self.emit_state_changed();
        Ok(())
    }

    pub fn set_slot_custom_name(
        &self,
        slot: usize,
        custom_name: Option<String>,
    ) -> Result<String> {
        let (cur_cat, cur_col) = {
            let rig = self.active_rig.lock();
            rig.slots
                .get(slot)
                .and_then(|s| s.as_ref())
                .map(|b| (b.custom_category, b.custom_color.clone()))
                .unwrap_or((None, None))
        };
        self.set_slot_appearance(slot, custom_name, cur_cat, cur_col)
    }

    pub fn set_slot_appearance(
        &self,
        slot: usize,
        custom_name: Option<String>,
        custom_category: Option<PluginCategory>,
        custom_color: Option<String>,
    ) -> Result<String> {
        let mut rig = self.active_rig.lock();
        if slot >= rig.slots.len() {
            return Err(anyhow!("Slot out of range"));
        }
        let cleaned_name = custom_name
            .map(|s| s.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty());
        let cleaned_color = custom_color
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with('#') && (s.len() == 4 || s.len() == 7));

        let (prev_display, canonical_name, new_display, action_label) =
            if let Some(b) = rig.slots[slot].as_mut() {
                let prev = b.display_name().to_string();
                let canon = b.name.clone();
                let next_custom_name = cleaned_name.filter(|c| c != &canon);
                let next_custom_cat = custom_category.filter(|&c| c != b.category);
                b.custom_name = next_custom_name.clone();
                b.custom_category = next_custom_cat;
                b.custom_color = cleaned_color;
                let next_disp = b.display_name().to_string();
                let act = if next_custom_name.is_none()
                    && b.custom_category.is_none()
                    && b.custom_color.is_none()
                {
                    format!("Reset Slot {} Appearance ({})", slot + 1, canon)
                } else {
                    format!("Customize Slot {} → {}", slot + 1, next_disp)
                };
                (prev, canon, next_disp, act)
            } else {
                return Err(anyhow!("Slot {} is empty", slot + 1));
            };

        // Keep stomp footswitch labels targeting this slot in sync when they still hold the default/previous label.
        for fs in &mut rig.footswitches {
            if fs.mode == "stomp" && fs.target_slot == Some(slot) {
                let cur = fs.label.trim();
                if cur.is_empty() || cur == prev_display || cur == canonical_name {
                    fs.label = new_display.clone();
                }
            }
        }

        let snap = rig.clone();
        drop(rig);

        self.record_rig_edit(action_label, None, snap);
        self.emit_state_changed();
        Ok(new_display)
    }

    pub fn set_slot_param_label(
        &self,
        slot: usize,
        param_index: usize,
        label: Option<String>,
    ) -> Result<()> {
        let mut rig = self.active_rig.lock();
        if slot >= rig.slots.len() {
            return Err(anyhow!("Slot out of range"));
        }
        let cleaned = label
            .map(|s| s.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty());
        let action_label = if let Some(b) = rig.slots[slot].as_mut() {
            match cleaned {
                Some(ref name) => {
                    b.param_labels.insert(param_index, name.clone());
                    format!("Rename Param -> {}", name)
                }
                None => {
                    b.param_labels.remove(&param_index);
                    "Reset Param Name".to_string()
                }
            }
        } else {
            return Err(anyhow!("Slot {} is empty", slot + 1));
        };
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit(
            action_label,
            Some(format!("param_label:{}:{}", slot, param_index)),
            snap,
        );
        self.emit_state_changed();
        Ok(())
    }

    pub fn set_slot_param_labels_bulk(
        &self,
        slot: usize,
        labels: HashMap<usize, String>,
        pinned_params: Option<Vec<usize>>,
    ) -> Result<()> {
        self.set_slot_param_mapping(slot, labels, pinned_params, None, false)
    }

    pub fn set_slot_param_mapping(
        &self,
        slot: usize,
        labels: HashMap<usize, String>,
        pinned_params: Option<Vec<usize>>,
        param_overrides: Option<HashMap<usize, ParamOverride>>,
        save_for_plugin: bool,
    ) -> Result<()> {
        let cleaned_labels: HashMap<usize, String> = labels
            .into_iter()
            .filter_map(|(idx, s)| {
                let t: String = s.trim().chars().take(48).collect();
                if t.is_empty() { None } else { Some((idx, t)) }
            })
            .collect();

        let cleaned_overrides: Option<HashMap<usize, ParamOverride>> = param_overrides.map(|map| {
            map.into_iter()
                .filter_map(|(idx, mut ov)| {
                    ov.kind = ov.kind.trim().to_ascii_lowercase();
                    if ov.kind != "continuous" && ov.kind != "toggle" && ov.kind != "choice" {
                        return None;
                    }
                    ov.value_strings = ov
                        .value_strings
                        .into_iter()
                        .map(|s| s.trim().chars().take(48).collect::<String>())
                        .filter(|s| !s.is_empty())
                        .take(64)
                        .collect();
                    if ov.kind == "choice" && ov.value_strings.len() < 2 {
                        return None;
                    }
                    if ov.kind == "toggle" && ov.value_strings.len() != 2 {
                        ov.value_strings = vec!["Off".into(), "On".into()];
                    }
                    if ov.value_norms.len() != ov.value_strings.len() {
                        ov.value_norms.clear();
                    } else {
                        for n in &mut ov.value_norms {
                            *n = n.clamp(0.0, 1.0);
                        }
                    }
                    Some((idx, ov))
                })
                .collect()
        });

        let (snap, action_label, plugin_uid_for_global) = {
            let mut rig = self.active_rig.lock();
            if slot >= rig.slots.len() {
                return Err(anyhow!("Slot out of range"));
            }
            let Some(b) = rig.slots[slot].as_mut() else {
                return Err(anyhow!("Slot {} is empty", slot + 1));
            };
            let cleared = cleaned_labels.is_empty()
                && cleaned_overrides.as_ref().map(|m| m.is_empty()).unwrap_or(true);
            b.param_labels = cleaned_labels;
            if let Some(pinned) = pinned_params {
                b.pinned_params = pinned;
            }
            let global_uid = if let Some(ref ovs) = cleaned_overrides {
                if save_for_plugin {
                    b.param_overrides.clear();
                    Some(b.plugin_uid.clone())
                } else {
                    b.param_overrides = ovs.clone();
                    None
                }
            } else {
                None
            };
            let action = if cleared {
                "Clear Custom Knob Mapping".to_string()
            } else {
                "Update Parameter Mapping".to_string()
            };
            (rig.clone(), action, global_uid)
        };

        if let (Some(uid), Some(ovs)) = (plugin_uid_for_global, cleaned_overrides) {
            let mut cfg = self.config.lock();
            if ovs.is_empty() {
                cfg.plugin_param_overrides.remove(&uid);
            } else {
                cfg.plugin_param_overrides.insert(uid, ovs);
            }
            let _ = self.storage.save_config(&cfg);
        }

        self.record_rig_edit(action_label, None, snap);
        self.emit_state_changed();
        Ok(())
    }

    pub fn load_slot_preset(&self, slot: usize, preset_number: i32, preset_name: Option<String>) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let proc_arc = self.slot_processors.lock()[slot]
            .clone()
            .ok_or_else(|| anyhow!("Slot {} is empty", slot + 1))?;
        let (params_map, state_b64, next_rt) = {
            let mut g = proc_arc.lock();
            g.load_preset(preset_number)?;
            let rt = Arc::new(CachedSlotRuntime::from_processor(&**g));
            let map = rt.params.iter().map(|p| (p.index, p.value)).collect::<HashMap<_, _>>();
            let st = g.get_state_b64().ok().flatten();
            (map, st, rt)
        };
        if let Some(Some(m)) = self.slot_meta.lock().get_mut(slot) {
            m.state_hash = None;
            m.runtime = Some(next_rt);
        }
        let mut rig = self.active_rig.lock();
        if let Some(b) = rig.slots[slot].as_mut() {
            b.params = params_map;
            b.state_b64 = state_b64;
            b.preset_name = preset_name.clone();
        }
        let snap = rig.clone();
        drop(rig);

        self.record_rig_edit(
            format!("Preset {}", preset_name.unwrap_or_else(|| format!("#{}", preset_number))),
            None,
            snap,
        );
        self.emit_state_changed();
        Ok(())
    }

    fn resolve_slot_file_path(&self, stored: &str) -> String {
        let trimmed = stored.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        self.storage
            .resolve_resource_path(trimmed)
            .to_string_lossy()
            .to_string()
    }

    pub fn set_slot_file(&self, slot: usize, path: String) -> Result<String> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let proc_arc = self.slot_processors.lock()[slot]
            .clone()
            .ok_or_else(|| anyhow!("Slot {} is empty", slot + 1))?;

        let slot_uid = self
            .active_rig
            .lock()
            .slots
            .get(slot)
            .and_then(|s| s.as_ref())
            .map(|b| b.plugin_uid.clone())
            .unwrap_or_default();

        let trimmed = path.trim();
        let (stored_path, resolved_path) = if trimmed.is_empty() {
            (String::new(), String::new())
        } else {
            let resolved = self.storage.resolve_resource_path(trimmed);
            if let Some(portable) = self.storage.to_portable_resource_path(&resolved) {
                (portable, resolved.to_string_lossy().to_string())
            } else if resolved.is_file() {
                // Automatically import external .nam / .wav captures into RigFoundry's local library
                // so rigs never depend on transient iCloud or external folders.
                let ext_kind = resolved
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .unwrap_or_default();
                let kind = if slot_uid == "builtin:nam" || ext_kind == "nam" {
                    Some("nam")
                } else if slot_uid == "builtin:conv_reverb"
                    || matches!(ext_kind.as_str(), "sdir" | "aif" | "aiff" | "aifc")
                {
                    Some("reverb")
                } else if slot_uid == "builtin:ir_cab" || ext_kind == "wav" {
                    Some("wav")
                } else {
                    None
                };
                if let Some(k) = kind {
                    let parent_sub = resolved
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .filter(|n| {
                            !n.is_empty()
                                && !n.eq_ignore_ascii_case("nam")
                                && !n.eq_ignore_ascii_case("irs")
                                && !n.eq_ignore_ascii_case("reverbs")
                        })
                        .unwrap_or("Imported");
                    match self.storage.import_resource_file(k, &resolved, Some(parent_sub)) {
                        Ok((rel, _)) => {
                            let local_abs = self.storage.resolve_resource_path(&rel);
                            (rel, local_abs.to_string_lossy().to_string())
                        }
                        Err(e) => {
                            warn!("Auto-import into local library failed for '{}': {}", resolved.display(), e);
                            (trimmed.to_string(), resolved.to_string_lossy().to_string())
                        }
                    }
                } else {
                    (trimmed.to_string(), resolved.to_string_lossy().to_string())
                }
            } else {
                (trimmed.to_string(), resolved.to_string_lossy().to_string())
            }
        };

        let refreshed_rt = {
            let mut g = proc_arc.lock();
            g.set_file(&resolved_path)?;
            Arc::new(CachedSlotRuntime::from_processor(&**g))
        };
        if let Some(Some(m)) = self.slot_meta.lock().get_mut(slot) {
            m.file_path = if stored_path.is_empty() {
                None
            } else {
                Some(stored_path.clone())
            };
            m.state_hash = None;
            m.runtime = Some(refreshed_rt);
        }

        let mut rig = self.active_rig.lock();
        if let Some(b) = rig.slots[slot].as_mut() {
            b.file_path = if stored_path.is_empty() {
                None
            } else {
                Some(stored_path.clone())
            };
        }
        let snap = rig.clone();
        drop(rig);

        if !stored_path.is_empty() {
            let mut cfg = self.config.lock();
            cfg.recent_captures.retain(|p| p != &stored_path);
            cfg.recent_captures.insert(0, stored_path.clone());
            cfg.recent_captures.truncate(30);
            let _ = self.storage.save_config(&cfg);
        }

        self.record_rig_edit(format!("Load file (Slot {})", slot + 1), None, snap);
        self.emit_state_changed();
        Ok(stored_path)
    }

    pub fn open_slot_gui(&self, slot: usize) -> Result<()> {
        if slot >= MAX_SLOTS {
            return Err(anyhow!("Slot out of range"));
        }
        let title = self
            .active_rig
            .lock()
            .slots[slot]
            .as_ref()
            .map(|b| format!("{} — Slot {}", b.display_name(), slot + 1))
            .unwrap_or_else(|| format!("Plugin — Slot {}", slot + 1));

        // Prefer the separate UI controller handle (VST3) so opening/showing a native plugin
        // window (especially over Wine/yabridge IPC!) NEVER acquires the RT audio mutex!
        let (has_gui_cached, ui_ctrl) = {
            let metas = self.slot_meta.lock();
            let rt = metas.get(slot).and_then(|m| m.as_ref()).and_then(|m| m.runtime.as_ref());
            (
                rt.map(|r| r.has_gui),
                rt.and_then(|r| r.ui_controller.clone()),
            )
        };

        if let Some(ctrl) = ui_ctrl {
            #[cfg(target_os = "linux")]
            {
                ctrl.open_gui(&title)?;
                return Ok(());
            }
            #[cfg(not(target_os = "linux"))]
            {
                if let Some(runner) = self.main_thread_runner.lock().clone() {
                    runner(Box::new(move || {
                        if let Err(e) = ctrl.open_gui(&title) {
                            warn!("open_gui failed: {}", e);
                        }
                    }));
                    return Ok(());
                } else {
                    return Err(anyhow!(
                        "Native plugin windows require running inside the RigFoundry desktop app (Tauri)"
                    ));
                }
            }
        }

        let proc_arc = self.slot_processors.lock()[slot]
            .clone()
            .ok_or_else(|| anyhow!("Slot {} is empty", slot + 1))?;

        if has_gui_cached == Some(false) || (has_gui_cached.is_none() && !proc_arc.lock().supports_native_gui()) {
            return Err(anyhow!(
                "This built-in DSP block uses RigFoundry's inline controls below."
            ));
        }

        #[cfg(target_os = "linux")]
        {
            // On Linux, each VST3 editor runs on its own dedicated X11/IRunLoop thread,
            // so native plugin GUIs work cleanly from both rigfoundry-app (KDE) and rig-server (when DISPLAY is available).
            proc_arc.lock().open_native_gui(&title)?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            if let Some(runner) = self.main_thread_runner.lock().clone() {
                runner(Box::new(move || {
                    if let Err(e) = proc_arc.lock().open_native_gui(&title) {
                        warn!("open_native_gui failed: {}", e);
                    }
                }));
                Ok(())
            } else {
                Err(anyhow!(
                    "Native plugin windows require running inside the RigFoundry desktop app (Tauri)"
                ))
            }
        }
    }

    pub fn set_routing(&self, topology: RoutingTopology) {
        self.audio.lock().handle.send(DspCommand::SetRouting(topology));
        let mut rig = self.active_rig.lock();
        rig.routing = topology;
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit(format!("Routing {:?}", topology), None, snap);
        self.emit_state_changed();
    }

    pub fn set_input(&self, input: InputConfig) {
        self.audio.lock().handle.send(DspCommand::SetInput(input.clone()));
        let mut rig = self.active_rig.lock();
        rig.input = input;
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit("Input / Gate", Some("input".into()), snap);
        self.emit_state_changed();
    }

    pub fn set_mix(&self, mix: MixConfig) {
        self.audio.lock().handle.send(DspCommand::SetMix(mix.clone()));
        let mut rig = self.active_rig.lock();
        rig.mix = mix;
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit("Split Mix", Some("mix".into()), snap);
        self.emit_state_changed();
    }

    pub fn set_output(&self, output: OutputConfig) {
        self.audio.lock().handle.send(DspCommand::SetOutput(output.clone()));
        let mut rig = self.active_rig.lock();
        rig.output = output;
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit("Output", Some("output".into()), snap);
        self.emit_state_changed();
    }

    pub fn set_global_eq(&self, eq: GlobalEqConfig) {
        self.set_global_eq_live(eq, true);
    }

    pub fn set_global_eq_live(&self, eq: GlobalEqConfig, persist: bool) {
        self.audio.lock().handle.send(DspCommand::SetGlobalEq(eq.clone()));
        let mut cfg = self.config.lock();
        cfg.global_eq = eq;
        if persist {
            let _ = self.storage.save_config(&cfg);
        }
        drop(cfg);
        if persist {
            self.emit_state_changed();
        }
    }

    pub fn save_global_eq_preset(&self, name: String, eq: GlobalEqConfig) -> Result<GlobalEqPreset> {
        let trimmed: String = name.trim().chars().take(48).collect();
        if trimmed.is_empty() {
            return Err(anyhow!("Preset name cannot be empty"));
        }
        let mut cfg = self.config.lock();
        let preset = if let Some(existing) = cfg
            .global_eq_presets
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&trimmed))
        {
            existing.name = trimmed;
            existing.eq = eq;
            existing.clone()
        } else {
            let p = GlobalEqPreset {
                id: Uuid::new_v4().to_string(),
                name: trimmed,
                eq,
            };
            cfg.global_eq_presets.push(p.clone());
            p
        };
        self.storage.save_config(&cfg)?;
        drop(cfg);
        self.emit_state_changed();
        Ok(preset)
    }

    pub fn delete_global_eq_preset(&self, id: &str) -> Result<()> {
        let mut cfg = self.config.lock();
        cfg.global_eq_presets.retain(|p| p.id != id);
        self.storage.save_config(&cfg)?;
        drop(cfg);
        self.emit_state_changed();
        Ok(())
    }

    pub fn set_spectrum_active(&self, active: bool) {
        self.spectrum_active.store(active, Ordering::Relaxed);
        self.audio.lock().handle.telemetry.set_spectrum_enabled(active);
        if !active {
            self.spectrum_analyzer.lock().reset();
        }
    }

    pub fn set_cpu_profiler_active(&self, active: bool) {
        self.cpu_profiler_active.store(active, Ordering::Relaxed);
        self.audio.lock().handle.telemetry.set_slot_cpu_enabled(active);
    }

    pub fn set_meters_enabled(&self, enabled: bool) {
        let eff = {
            let mut cfg = self.config.lock();
            cfg.meters_enabled = enabled;
            let _ = self.storage.save_config(&cfg);
            cfg.meters_enabled && cfg.active_ui_visibility().show_meters
        };
        self.meters_enabled.store(eff, Ordering::Relaxed);
        self.audio.lock().handle.telemetry.set_meters_enabled(eff);
        self.emit_state_changed();
    }

    pub fn set_ui_config(&self, ui_mode: Option<String>, ui_profiles: Option<UiProfilesConfig>) -> Result<()> {
        let eff_meters = {
            let mut cfg = self.config.lock();
            if let Some(mode) = ui_mode {
                let norm = mode.trim().to_ascii_lowercase();
                if norm != "advanced" && norm != "simple" {
                    return Err(anyhow!("Invalid ui_mode '{}': expected 'advanced' or 'simple'", mode));
                }
                cfg.ui_mode = norm;
            }
            if let Some(profiles) = ui_profiles {
                cfg.ui_profiles = profiles;
            }
            self.storage.save_config(&cfg)?;
            cfg.meters_enabled && cfg.active_ui_visibility().show_meters
        };
        self.meters_enabled.store(eff_meters, Ordering::Relaxed);
        self.audio.lock().handle.telemetry.set_meters_enabled(eff_meters);
        self.emit_state_changed();
        Ok(())
    }

    pub fn is_fast_telemetry_needed(&self) -> bool {
        self.meters_enabled.load(Ordering::Relaxed)
            || self.tuner_active.load(Ordering::Relaxed)
            || self.spectrum_active.load(Ordering::Relaxed)
    }

    pub fn reset_xruns(&self) {
        self.audio.lock().handle.telemetry.reset_xruns();
    }

    pub fn set_tempo(&self, bpm: f32) {
        let clamped = bpm.clamp(30.0, 260.0);
        let rounded = (clamped * 10.0).round() / 10.0;
        let mut rig = self.active_rig.lock();
        rig.tempo_bpm = rounded;
        let snap = rig.clone();
        drop(rig);
        self.audio.lock().handle.send(DspCommand::SetTempo(rounded));
        // Also update loaded processors immediately so headless tests & non-running audio graphs stay synced
        let procs: Vec<SharedProcessor> = self
            .slot_processors
            .lock()
            .iter()
            .filter_map(|p| p.clone())
            .collect();
        for p in procs {
            if let Some(mut g) = p.try_lock() {
                g.set_tempo(rounded);
            }
        }
        self.record_rig_edit(format!("Tempo {:.1} BPM", rounded), Some("tempo".into()), snap);
        self.emit_state_changed();
    }

    pub fn set_rig_color(&self, color: String) {
        let mut rig = self.active_rig.lock();
        rig.color = color;
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit("Rig color", None, snap);
        self.emit_state_changed();
    }

    pub fn set_footswitches(&self, fs: Vec<FootswitchAssignment>) {
        self.set_footswitches_and_pedals(fs, None);
    }

    pub fn set_footswitches_and_pedals(
        &self,
        mut fs: Vec<FootswitchAssignment>,
        pedals: Option<Vec<ExpressionPedalAssignment>>,
    ) {
        if fs.is_empty() {
            fs = FootswitchAssignment::default_bank(1);
        } else if fs.len() > MAX_FOOTSWITCHES {
            fs.truncate(MAX_FOOTSWITCHES);
        }
        for (i, sw) in fs.iter_mut().enumerate() {
            sw.index = i;
        }
        let mut rig = self.active_rig.lock();
        rig.footswitches = fs;
        if let Some(mut eps) = pedals {
            if eps.len() > MAX_EXPRESSION_PEDALS {
                eps.truncate(MAX_EXPRESSION_PEDALS);
            }
            for (i, ep) in eps.iter_mut().enumerate() {
                ep.index = i;
                ep.value = ep.value.clamp(0.0, 1.0);
                ep.auto_engage_position = ep.auto_engage_position.clamp(0.0, 1.0);
                ep.auto_engage_delay_ms = ep.auto_engage_delay_ms.min(2000);
                if ep.auto_engage_mode != "heel_down" && ep.auto_engage_mode != "toe_down" {
                    ep.auto_engage_mode = "heel_down".into();
                }
            }
            rig.expression_pedals = eps;
            *self.exp_parked_since.lock() = [None; MAX_EXPRESSION_PEDALS];
        }
        let snap = rig.clone();
        drop(rig);
        self.record_rig_edit("Perform / MIDI assignments", None, snap);
        self.emit_state_changed();
    }

    pub fn apply_expression_pedal(&self, index: usize, value: f32, emit_state: bool) {
        let v = value.clamp(0.0, 1.0);
        let ep_opt = {
            let mut rig = self.active_rig.lock();
            if let Some(ep) = rig.expression_pedals.get_mut(index) {
                ep.value = v;
                Some(ep.clone())
            } else {
                None
            }
        };
        let Some(ep) = ep_opt else { return; };

        match ep.mode.as_str() {
            "output_level" => {
                let db = (ep.min_value + (ep.max_value - ep.min_value) * v).clamp(-48.0, 12.0);
                let out = {
                    let mut rig = self.active_rig.lock();
                    rig.output.level_db = db;
                    rig.output.clone()
                };
                self.audio.lock().handle.send(DspCommand::SetOutput(out));
                if emit_state {
                    self.emit_state_changed();
                }
            }
            "slot_param" => {
                if let (Some(slot), Some(param_index)) = (ep.target_slot, ep.target_param) {
                    let scaled = (ep.min_value + (ep.max_value - ep.min_value) * v).clamp(0.0, 1.0);
                    let handle = self.audio.lock().handle.clone();
                    handle.send(DspCommand::SetSlotParam {
                        slot,
                        param_index,
                        value: scaled,
                    });
                    if !handle.is_running() {
                        if let Some(Some(proc_arc)) = self.slot_processors.lock().get(slot) {
                            proc_arc.lock().set_param(param_index, scaled);
                        }
                    }
                    self.recent_host_param_writes
                        .lock()
                        .insert((slot, param_index), std::time::Instant::now());
                    {
                        let mut rig = self.active_rig.lock();
                        if let Some(Some(b)) = rig.slots.get_mut(slot) {
                            b.params.insert(param_index, scaled);
                        }
                    }
                    let mut auto_bypass_changed = false;
                    if ep.auto_engage && index < MAX_EXPRESSION_PEDALS {
                        let pos = ep.auto_engage_position.clamp(0.0, 1.0);
                        let (in_park, clearly_active) = if ep.auto_engage_mode == "toe_down" {
                            (v >= pos, v < (pos - 0.015).max(0.01))
                        } else {
                            (v <= pos, v > (pos + 0.015).min(0.99))
                        };
                        if clearly_active {
                            self.exp_parked_since.lock()[index] = None;
                            if self.set_slot_enabled_fast(slot, true) {
                                auto_bypass_changed = true;
                            }
                        } else if in_park {
                            if ep.auto_engage_delay_ms == 0 {
                                self.exp_parked_since.lock()[index] = None;
                                if self.set_slot_enabled_fast(slot, false) {
                                    auto_bypass_changed = true;
                                }
                            } else {
                                let mut parked = self.exp_parked_since.lock();
                                parked[index].get_or_insert_with(std::time::Instant::now);
                            }
                        }
                    }

                    let _ = self.events_tx.send(ServerEvent::ParamSync {
                        slot,
                        updates: vec![(param_index, scaled)],
                    });
                    if emit_state || auto_bypass_changed {
                        self.emit_state_changed();
                    }
                }
            }
            _ => {
                if emit_state {
                    self.emit_state_changed();
                }
            }
        }
    }

    /// Fast, non-history bypass flip used by Expression Pedal Auto-Engage.
    /// Returns `true` if the slot's enabled state actually changed.
    fn set_slot_enabled_fast(&self, slot: usize, enabled: bool) -> bool {
        let changed = {
            let mut rig = self.active_rig.lock();
            match rig.slots.get_mut(slot).and_then(|s| s.as_mut()) {
                Some(b) if b.enabled != enabled => {
                    b.enabled = enabled;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.audio
                .lock()
                .handle
                .send(DspCommand::SetSlotEnabled { slot, enabled });
        }
        changed
    }

    /// Called every 50 ms on a background task to fire delayed Expression Pedal Auto-Engage bypasses.
    /// No-op when no pedal is waiting in its park zone.
    pub fn poll_expression_auto_engage(&self) {
        let now = std::time::Instant::now();
        let pending = {
            let parked = self.exp_parked_since.lock();
            if parked.iter().all(|p| p.is_none()) {
                return;
            }
            *parked
        };

        let mut any_changed = false;
        for (index, since_opt) in pending.into_iter().enumerate() {
            let Some(since) = since_opt else { continue; };
            let ep_opt = self.active_rig.lock().expression_pedals.get(index).cloned();
            let Some(ep) = ep_opt else {
                self.exp_parked_since.lock()[index] = None;
                continue;
            };
            if !ep.auto_engage || ep.mode != "slot_param" {
                self.exp_parked_since.lock()[index] = None;
                continue;
            }
            let Some(slot) = ep.target_slot else {
                self.exp_parked_since.lock()[index] = None;
                continue;
            };
            let pos = ep.auto_engage_position.clamp(0.0, 1.0);
            let still_parked = if ep.auto_engage_mode == "toe_down" {
                ep.value >= pos
            } else {
                ep.value <= pos
            };
            if !still_parked {
                self.exp_parked_since.lock()[index] = None;
                continue;
            }
            if now.duration_since(since) >= std::time::Duration::from_millis(ep.auto_engage_delay_ms as u64) {
                self.exp_parked_since.lock()[index] = None;
                if self.set_slot_enabled_fast(slot, false) {
                    any_changed = true;
                }
            }
        }
        if any_changed {
            self.emit_state_changed();
        }
    }

    pub fn trigger_footswitch(&self, index: usize) {
        let fs_opt = self.active_rig.lock().footswitches.get(index).cloned();
        let Some(fs) = fs_opt else { return; };

        match fs.mode.as_str() {
            "stomp" => {
                if let Some(slot) = fs.target_slot {
                    let cur = self
                        .active_rig
                        .lock()
                        .slots
                        .get(slot)
                        .and_then(|s| s.as_ref())
                        .map(|b| b.enabled)
                        .unwrap_or(false);
                    let _ = self.set_slot_enabled(slot, !cur);
                }
            }
            "scene" => {
                let handle = self.audio.lock().handle.clone();
                let mut rig = self.active_rig.lock();
                for (&slot, &state) in &fs.scene_slots {
                    if let Some(Some(block)) = rig.slots.get_mut(slot) {
                        match state {
                            SceneSlotState::On => {
                                block.enabled = true;
                                handle.send(DspCommand::SetSlotEnabled { slot, enabled: true });
                            }
                            SceneSlotState::Off => {
                                block.enabled = false;
                                handle.send(DspCommand::SetSlotEnabled { slot, enabled: false });
                            }
                            SceneSlotState::NoChange => {}
                        }
                    }
                }
                drop(rig);
                *self.active_scene.lock() = Some(index);
                self.emit_state_changed();
            }
            _ => {}
        }
    }

    // ---- History (Undo / Redo / A-B Compare) ----

    pub fn undo(&self) {
        let rig = self.history.lock().undo();
        if let Some(rig) = rig {
            self.apply_rig_to_dsp_inner(&rig, true);
            *self.active_rig.lock() = rig;
            self.sync_draft_after_history_nav();
            self.emit_state_changed();
        }
    }

    pub fn redo(&self) {
        let rig = self.history.lock().redo();
        if let Some(rig) = rig {
            self.apply_rig_to_dsp_inner(&rig, true);
            *self.active_rig.lock() = rig;
            self.sync_draft_after_history_nav();
            self.emit_state_changed();
        }
    }

    pub fn jump_history(&self, index: usize) {
        let rig = self.history.lock().jump(index);
        if let Some(rig) = rig {
            self.apply_rig_to_dsp_inner(&rig, true);
            *self.active_rig.lock() = rig;
            self.sync_draft_after_history_nav();
            self.emit_state_changed();
        }
    }

    pub fn toggle_compare(&self) {
        let rig = self.history.lock().toggle_compare();
        self.apply_rig_to_dsp_inner(&rig, true);
        *self.active_rig.lock() = rig;
        self.emit_state_changed();
    }

    // ---- Plugin Catalog ----

    pub fn catalog(&self) -> Vec<PluginDescriptor> {
        let favs = self.config.lock().favorite_plugins.clone();
        self.plugin_host
            .catalog()
            .into_iter()
            .map(|mut p| {
                p.favorite = favs.iter().any(|u| u == &p.uid);
                p
            })
            .collect()
    }

    pub fn toggle_plugin_favorite(&self, uid: String) -> Result<bool> {
        let mut cfg = self.config.lock();
        let now_fav = if let Some(pos) = cfg.favorite_plugins.iter().position(|u| u == &uid) {
            cfg.favorite_plugins.remove(pos);
            false
        } else {
            cfg.favorite_plugins.push(uid);
            true
        };
        self.storage.save_config(&cfg)?;
        drop(cfg);
        self.emit_state_changed();
        Ok(now_fav)
    }

    pub fn rescan_plugins(&self) -> Result<Vec<PluginDescriptor>> {
        let external = self.plugin_host.rescan()?;
        self.storage.save_plugin_catalog(&external)?;
        let au_count = external.iter().filter(|p| p.format == PluginFormat::Au).count();
        let vst3_count = external.iter().filter(|p| p.format == PluginFormat::Vst3).count();
        self.emit_toast(format!("Found {} AU & {} VST3 plugins", au_count, vst3_count), true);
        self.emit_state_changed();
        Ok(self.catalog())
    }

    // ---- Audio / Tuner / Theme ----

    pub fn reconfigure_audio(&self, mut stream_cfg: AudioStreamConfig) -> Result<()> {
        stream_cfg.periods = stream_cfg.periods.clamp(2, 4);
        let (prev_style, prev_wav, prev_sr, prev_bs) = {
            let a = self.audio.lock();
            (
                a.handle.test_style(),
                a.handle.custom_wav(),
                a.handle.sample_rate(),
                a.handle.buffer_size(),
            )
        };
        // Release existing exclusive audio handles (e.g. Direct ALSA hw:CARD,0) BEFORE reopening
        // with new buffer size or period count so the hardware card never returns EBUSY.
        {
            let dummy = AudioEngine::dummy_with_config(prev_sr, prev_bs);
            dummy.handle.set_test_style(prev_style);
            dummy.handle.set_custom_wav(prev_wav.clone());
            *self.audio.lock() = dummy;
        }
        let new_audio = AudioEngine::start(stream_cfg.clone())?;
        new_audio.handle.set_test_style(prev_style);
        new_audio.handle.set_custom_wav(prev_wav);
        let tuner_on = self.tuner_active.load(Ordering::Relaxed);
        let tuner_mute = self.tuner_mute.load(Ordering::Relaxed);
        new_audio.handle.telemetry.set_tuner_enabled(tuner_on);
        new_audio
            .handle
            .telemetry
            .set_spectrum_enabled(self.spectrum_active.load(Ordering::Relaxed));
        new_audio
            .handle
            .telemetry
            .set_meters_enabled(self.meters_enabled.load(Ordering::Relaxed));
        if tuner_on {
            new_audio.handle.send(DspCommand::SetTunerActive(true));
        }
        new_audio.handle.send(DspCommand::SetTunerMute(tuner_mute));
        let is_running = new_audio.handle.is_running();
        *self.audio.lock() = new_audio;
        self.clear_warm_pool();
        let rig = self.active_rig.lock().clone();
        self.apply_rig_to_dsp(&rig);
        let eq = self.config.lock().global_eq.clone();
        self.audio.lock().handle.send(DspCommand::SetGlobalEq(eq));

        let mut cfg = self.config.lock();
        cfg.input_device = stream_cfg.input_device;
        cfg.output_device = stream_cfg.output_device;
        cfg.input_channel = stream_cfg.input_channel;
        cfg.sample_rate = stream_cfg.sample_rate;
        cfg.buffer_size = stream_cfg.buffer_size;
        cfg.periods = stream_cfg.periods;
        self.storage.save_config(&cfg)?;
        drop(cfg);

        self.emit_state_changed();
        self.emit_toast(
            if is_running { "Audio engine started" } else { "Audio engine stopped (standby)" },
            true,
        );
        Ok(())
    }

    pub fn stop_audio(&self) -> Result<()> {
        let cfg = self.config.lock().clone();
        *self.audio.lock() = AudioEngine::dummy_with_config(cfg.sample_rate, cfg.buffer_size);
        self.emit_state_changed();
        self.emit_toast("Audio engine stopped", true);
        Ok(())
    }

    /// Cleanly tears down existing audio streams, waits briefly for the OS backend
    /// (PipeWire/ALSA/CoreAudio) to release handles, and restarts using saved audio settings.
    pub fn restart_audio(&self) -> Result<()> {
        let (prev_style, prev_wav) = {
            let a = self.audio.lock();
            (a.handle.test_style(), a.handle.custom_wav())
        };
        let cfg = self.config.lock().clone();
        let stream_cfg = AudioStreamConfig {
            input_device: cfg.input_device.clone(),
            output_device: cfg.output_device.clone(),
            input_channel: cfg.input_channel,
            sample_rate: cfg.sample_rate,
            buffer_size: cfg.buffer_size,
            periods: cfg.periods.clamp(2, 4),
        };
        // Drop old streams first so exclusive ALSA / PipeWire nodes release cleanly.
        let dummy = AudioEngine::dummy_with_config(cfg.sample_rate, cfg.buffer_size);
        dummy.handle.set_test_style(prev_style);
        dummy.handle.set_custom_wav(prev_wav);
        *self.audio.lock() = dummy;
        std::thread::sleep(std::time::Duration::from_millis(250));
        self.reconfigure_audio(stream_cfg)
    }

    /// Called periodically by the server watchdog to recover automatically if the OS audio
    /// backend faults (e.g., Linux PipeWire/ALSA `POLLERR` after a graph reset or suspend).
    pub fn check_and_recover_faulted_audio(&self) {
        let is_faulted = self.audio.lock().handle.is_faulted();
        if !is_faulted {
            return;
        }
        warn!("Detected faulted audio stream; automatically restarting audio engine");
        self.emit_toast("Audio stream interrupted — reconnecting…", false);
        if let Err(e) = self.restart_audio() {
            warn!("Automatic audio engine recovery failed: {}", e);
            let cfg = self.config.lock().clone();
            *self.audio.lock() = AudioEngine::dummy_with_config(cfg.sample_rate, cfg.buffer_size);
            self.emit_state_changed();
            self.emit_toast(format!("Audio reconnect failed: {}", e), false);
        }
    }

    pub fn set_tuner_active(&self, active: bool) {
        self.set_tuner_state(active, None);
    }

    pub fn set_tuner_state(&self, active: bool, mute: Option<bool>) {
        self.tuner_active.store(active, Ordering::Relaxed);
        let mute_val = match mute {
            Some(m) => {
                self.tuner_mute.store(m, Ordering::Relaxed);
                m
            }
            None => self.tuner_mute.load(Ordering::Relaxed),
        };
        if !active {
            self.tuner_analyzer.lock().reset();
        }
        let h = self.audio.lock().handle.clone();
        h.telemetry.set_tuner_enabled(active);
        h.send(DspCommand::SetTunerActive(active));
        h.send(DspCommand::SetTunerMute(mute_val));
        self.emit_state_changed();
    }

    fn build_recent_di_dtos(
        &self,
        cfg: &AppConfig,
        active_path: Option<&str>,
    ) -> Vec<RecentDiWavDto> {
        const MAX_RECENT_DI: usize = 7;
        let mut seen: Vec<String> = Vec::new();
        let mut out: Vec<RecentDiWavDto> = Vec::new();
        let mut push_if_valid = |p: &str| {
            if out.len() >= MAX_RECENT_DI || seen.iter().any(|s| s == p) {
                return;
            }
            let path_obj = std::path::Path::new(p);
            if !path_obj.is_file() {
                return;
            }
            let name = path_obj
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("DI Loop")
                .to_string();
            seen.push(p.to_string());
            out.push(RecentDiWavDto {
                name,
                path: p.to_string(),
            });
        };

        for p in &cfg.recent_di_wavs {
            push_if_valid(p);
        }
        if let Some(p) = active_path {
            push_if_valid(p);
        }
        if let Some(ref p) = cfg.test_wav_path {
            push_if_valid(p);
        }
        out
    }

    fn record_recent_di_wav(&self, path: &str) {
        const MAX_RECENT_DI: usize = 7;
        let mut cfg = self.config.lock();
        cfg.test_wav_path = Some(path.to_string());
        cfg.recent_di_wavs.retain(|p| p != path);
        cfg.recent_di_wavs.insert(0, path.to_string());
        cfg.recent_di_wavs.truncate(MAX_RECENT_DI);
        let _ = self.storage.save_config(&cfg);
    }

    pub fn set_test_tone(&self, active: Option<bool>, _style: Option<TestGuitarStyle>) {
        // Always use recorded/custom DI loops; synthesized test riffs are removed.
        let handle = self.audio.lock().handle.clone();
        handle.set_test_style(TestGuitarStyle::CustomWav);

        if let Some(on) = active {
            if on {
                if let Some(clip) = handle.custom_wav() {
                    self.record_recent_di_wav(&clip.path);
                    handle.set_test_tone(true);
                } else {
                    // Try loading the most recent existing DI WAV before giving up
                    let fallback = {
                        let cfg = self.config.lock();
                        cfg.test_wav_path
                            .clone()
                            .filter(|p| std::path::Path::new(p).is_file())
                            .or_else(|| {
                                cfg.recent_di_wavs
                                    .iter()
                                    .find(|p| std::path::Path::new(p).is_file())
                                    .cloned()
                            })
                    };
                    if let Some(p) = fallback {
                        if self.load_test_wav_file(&p, true).is_ok() {
                            return;
                        }
                    }
                    handle.set_test_tone(false);
                    self.emit_toast(
                        "No DI loop loaded — click ● Rec DI or Browse to pick a .wav",
                        false,
                    );
                }
            } else {
                handle.set_test_tone(false);
            }
        }
        self.emit_state_changed();
    }

    /// If `rig.default_di_wav` points to an existing WAV file, select & pre-load it for DI Loop
    /// (keeps current play/stop state: if stopped it is ready to play; if playing it swaps cleanly).
    fn apply_rig_default_di(&self, rig: &Rig) {
        let Some(ref raw) = rig.default_di_wav else { return; };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let resolved = self.storage.resolve_resource_path(trimmed);
        if !resolved.is_file() {
            return;
        }
        let resolved_str = resolved.to_string_lossy().to_string();
        let already_selected = self.config.lock().test_wav_path.as_deref() == Some(resolved_str.as_str());
        if already_selected && self.audio.lock().handle.custom_wav().is_some() {
            return;
        }
        if let Ok(clip) = CustomWavClip::load_from_wav(&resolved) {
            {
                let a = self.audio.lock();
                a.handle.set_custom_wav(Some(Arc::new(clip)));
                a.handle.set_test_style(TestGuitarStyle::CustomWav);
            }
            self.record_recent_di_wav(&resolved_str);
        }
    }

    pub fn load_test_wav_file(&self, path: &str, auto_play: bool) -> Result<()> {
        let clip = CustomWavClip::load_from_wav(std::path::Path::new(path))?;
        let name = clip.name.clone();
        let dur = clip.duration_secs();
        {
            let a = self.audio.lock();
            a.handle.set_custom_wav(Some(Arc::new(clip)));
            a.handle.set_test_style(TestGuitarStyle::CustomWav);
            if auto_play {
                a.handle.set_test_tone(true);
            }
        }
        self.record_recent_di_wav(path);
        self.emit_state_changed();
        self.emit_toast(format!("Loaded DI loop: {} ({:.1}s)", name, dur), true);
        Ok(())
    }

    pub fn rename_di_wav(&self, path: &str, new_name: String) -> Result<(String, String)> {
        let src = std::path::Path::new(path);
        if !src.is_file() {
            return Err(anyhow!("DI loop file not found: {}", path));
        }
        let trimmed = new_name.trim();
        let without_ext = if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".wav") {
            &trimmed[..trimmed.len() - 4]
        } else {
            trimmed
        };
        let safe: String = without_ext
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric()
                    || matches!(c, '-' | '_' | ' ' | '(' | ')' | '&' | '+' | '\'' | ',')
                {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let clean = safe.trim().trim_matches('.').to_string();
        if clean.is_empty() {
            return Err(anyhow!("Please enter a non-empty name for the DI loop"));
        }

        let parent = src
            .parent()
            .ok_or_else(|| anyhow!("Cannot determine folder for DI loop"))?;
        let dest = parent.join(format!("{}.wav", clean));
        let dest_str = dest.to_string_lossy().to_string();

        if dest == src {
            return Ok((clean, dest_str));
        }

        let same_case_insensitive = path.eq_ignore_ascii_case(&dest_str);
        if dest.exists() && !same_case_insensitive {
            return Err(anyhow!(
                "A DI loop named '{}' already exists in that folder",
                clean
            ));
        }

        std::fs::rename(src, &dest)
            .map_err(|e| anyhow!("Failed to rename DI loop to '{}': {}", clean, e))?;

        // Update persisted config references (active test_wav_path + recent_di_wavs)
        {
            let mut cfg = self.config.lock();
            if cfg.test_wav_path.as_deref() == Some(path) {
                cfg.test_wav_path = Some(dest_str.clone());
            }
            for entry in &mut cfg.recent_di_wavs {
                if entry == path {
                    *entry = dest_str.clone();
                }
            }
            // Deduplicate in place preserving order
            let mut deduped: Vec<String> = Vec::with_capacity(cfg.recent_di_wavs.len());
            for entry in cfg.recent_di_wavs.drain(..) {
                if !deduped.contains(&entry) {
                    deduped.push(entry);
                }
            }
            cfg.recent_di_wavs = deduped;
            let _ = self.storage.save_config(&cfg);
        }

        // If this loop is currently loaded in the audio engine, update its clip metadata seamlessly
        {
            let handle = self.audio.lock().handle.clone();
            let is_active = handle
                .custom_wav()
                .map(|c| c.path == path)
                .unwrap_or(false);
            if is_active {
                if let Ok(clip) = CustomWavClip::load_from_wav(&dest) {
                    handle.set_custom_wav(Some(Arc::new(clip)));
                }
            }
        }

        self.emit_state_changed();
        self.emit_toast(format!("Renamed DI loop to '{}'", clean), true);
        Ok((clean, dest_str))
    }

    /// Permanently delete a recorded/imported `.wav` DI loop inside RigFoundry's own DI library folder.
    pub fn delete_di_wav(&self, path: &str) -> Result<String> {
        let src = std::path::Path::new(path);
        if !src.is_file() {
            return Err(anyhow!("DI loop file not found: {}", path));
        }
        let is_wav = src
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("wav"))
            .unwrap_or(false);
        if !is_wav {
            return Err(anyhow!("Only .wav DI loop files can be deleted"));
        }
        let di_dir_canon = std::fs::canonicalize(self.storage.di_dir())
            .map_err(|e| anyhow!("Failed to resolve RigFoundry DI folder: {}", e))?;
        let src_canon = std::fs::canonicalize(src)
            .map_err(|e| anyhow!("Failed to resolve DI loop path: {}", e))?;
        if !src_canon.starts_with(&di_dir_canon) {
            return Err(anyhow!(
                "Only DI loops stored in RigFoundry's DI folder can be deleted here"
            ));
        }

        let deleted_name = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("DI Loop")
            .to_string();
        let src_canon_str = src_canon.to_string_lossy().to_string();

        std::fs::remove_file(&src_canon)
            .map_err(|e| anyhow!("Failed to delete DI loop '{}': {}", deleted_name, e))?;

        let fallback_path = {
            let mut cfg = self.config.lock();
            cfg.recent_di_wavs
                .retain(|p| p != path && p != &src_canon_str);
            let was_active_cfg = cfg.test_wav_path.as_deref() == Some(path)
                || cfg.test_wav_path.as_deref() == Some(src_canon_str.as_str());
            let next_fallback = cfg
                .recent_di_wavs
                .iter()
                .find(|p| std::path::Path::new(p).is_file())
                .cloned();
            if was_active_cfg {
                cfg.test_wav_path = next_fallback.clone();
            }
            let _ = self.storage.save_config(&cfg);
            next_fallback
        };

        // If the deleted clip was currently loaded in the audio engine, stop playback & switch to fallback (or None)
        {
            let handle = self.audio.lock().handle.clone();
            let was_loaded = handle
                .custom_wav()
                .map(|c| c.path == path || c.path == src_canon_str)
                .unwrap_or(false);
            if was_loaded {
                handle.set_test_tone(false);
                if let Some(ref fb) = fallback_path {
                    if let Ok(clip) = CustomWavClip::load_from_wav(std::path::Path::new(fb)) {
                        handle.set_custom_wav(Some(Arc::new(clip)));
                    } else {
                        handle.set_custom_wav(None);
                    }
                } else {
                    handle.set_custom_wav(None);
                }
            }
        }

        self.emit_state_changed();
        self.emit_toast(format!("Deleted DI loop '{}'", deleted_name), true);
        Ok(deleted_name)
    }

    pub fn upload_test_wav(&self, filename: &str, bytes: &[u8], auto_play: bool) -> Result<String> {
        if bytes.is_empty() {
            return Err(anyhow!("Uploaded WAV file is empty"));
        }
        let stem = std::path::Path::new(filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom-di");
        let safe: String = stem
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
            .collect();
        let clean = safe.trim();
        let final_name = if clean.is_empty() { "custom-di" } else { clean };
        let dest = self.storage.di_dir().join(format!("{}.wav", final_name));
        std::fs::write(&dest, bytes)?;
        let path_str = dest.to_string_lossy().to_string();
        if let Err(e) = self.load_test_wav_file(&path_str, auto_play) {
            let _ = std::fs::remove_file(&dest);
            return Err(e);
        }
        Ok(path_str)
    }

    pub fn start_di_recording(&self) -> Result<()> {
        let handle = self.audio.lock().handle.clone();
        if !handle.is_running() {
            return Err(anyhow!(
                "Start your audio interface in Audio Settings before recording a dry DI loop"
            ));
        }
        // Stop test playback so you monitor live guitar through your rig while recording dry DI
        handle.set_test_tone(false);
        handle.clear_di_recording_queue();
        let sr = handle.sample_rate().max(8000);
        *self.di_recording_buf.lock() = Some((sr, Vec::with_capacity(sr as usize * 10), Vec::with_capacity(sr as usize * 10)));
        handle.set_di_recording(true);
        self.emit_state_changed();
        self.emit_toast("Recording dry DI guitar loop… Play your riff, then click Stop Rec", true);
        Ok(())
    }

    pub fn drain_di_recording(&self) {
        let handle = self.audio.lock().handle.clone();
        if !handle.is_di_recording() {
            return;
        }
        let mut buf_guard = self.di_recording_buf.lock();
        if let Some((sr, ref mut l, ref mut r)) = *buf_guard {
            let max_samples = (sr as usize) * 60; // 60s safety cap
            handle.drain_di_recording_into(l, r, max_samples);
            if l.len() >= max_samples {
                drop(buf_guard);
                let _ = self.stop_di_recording(None);
            }
        }
    }

    pub fn stop_di_recording(&self, name: Option<String>) -> Result<String> {
        let handle = self.audio.lock().handle.clone();
        handle.set_di_recording(false);

        let taken = {
            let mut buf_guard = self.di_recording_buf.lock();
            if let Some((sr, ref mut l, ref mut r)) = *buf_guard {
                let max_samples = (sr as usize) * 60;
                handle.drain_di_recording_into(l, r, max_samples);
            }
            buf_guard.take()
        };

        let Some((sr, left, right)) = taken else {
            self.emit_state_changed();
            return Err(anyhow!("Not currently recording a DI loop"));
        };

        let min_samples = (sr as usize) / 4; // >= 0.25s
        if left.len() < min_samples {
            self.emit_state_changed();
            return Err(anyhow!("Recorded clip was too short (< 0.25s)"));
        }

        let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M-%S").to_string();
        let raw_name = name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("DI Loop {}", stamp));
        let safe: String = raw_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
            .collect();
        let dest = self.storage.di_dir().join(format!("{}.wav", safe.trim()));
        let dur = save_di_wav(&dest, sr, &left, &right)?;
        let path_str = dest.to_string_lossy().to_string();
        self.load_test_wav_file(&path_str, true)?;
        self.emit_toast(format!("Looping recorded DI ({:.1}s) — tweak your rig hands-free!", dur), true);
        Ok(path_str)
    }

    pub fn list_di_files(&self) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        let mut dirs_to_scan = vec![self.storage.di_dir()];
        if let Some(home) = dirs::home_dir() {
            for rel in ["Music/DI", "Documents/DI", "Desktop", "Downloads"] {
                let p = home.join(rel);
                if p.exists() {
                    dirs_to_scan.push(p);
                }
            }
        }
        for (i, dir) in dirs_to_scan.iter().enumerate() {
            let Ok(entries) = std::fs::read_dir(dir) else { continue; };
            let folder = if i == 0 {
                "RigFoundry DI".to_string()
            } else {
                dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string()
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                        if ext.eq_ignore_ascii_case("wav") {
                            let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
                            out.push(serde_json::json!({
                                "name": name,
                                "folder": folder,
                                "path": p.to_string_lossy().to_string(),
                                "deletable": i == 0,
                            }));
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            let an = a["name"].as_str().unwrap_or("").to_lowercase();
            let bn = b["name"].as_str().unwrap_or("").to_lowercase();
            an.cmp(&bn)
        });
        out
    }

    pub fn set_theme(&self, theme: String) {
        let mut cfg = self.config.lock();
        cfg.theme = theme;
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
    }

    // ---- MIDI & MIDI Learn ----

    pub fn connect_midi(self: &Arc<Self>, port_name: Option<String>) -> Result<()> {
        let engine_weak = Arc::downgrade(self);
        {
            let mut midi = self.midi.lock();
            if port_name.as_deref() == Some("") {
                midi.disconnect();
            } else {
                midi.connect(port_name.as_deref(), move |ev| {
                    if let Some(eng) = engine_weak.upgrade() {
                        eng.handle_midi_event(ev);
                    }
                })?;
            }
        }
        let mut cfg = self.config.lock();
        cfg.midi_input_port = self.midi.lock().connected_port.clone();
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
        Ok(())
    }

    pub fn start_midi_learn(&self, target: MidiTarget) {
        *self.midi_learn_target.lock() = Some(target);
        self.emit_state_changed();
    }

    pub fn cancel_midi_learn(&self) {
        *self.midi_learn_target.lock() = None;
        self.emit_state_changed();
    }

    pub fn delete_midi_binding(&self, id: &str) {
        let mut cfg = self.config.lock();
        cfg.midi_bindings.retain(|b| b.id != id);
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
    }

    pub fn set_midi_pc_config(&self, mode: String, channel: u8) {
        let clean_mode = match mode.as_str() {
            "setlist" | "all_rigs" | "bindings_only" => mode,
            _ => "setlist".into(),
        };
        let mut cfg = self.config.lock();
        cfg.midi_pc_mode = clean_mode;
        cfg.midi_pc_channel = channel.min(16);
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
    }

    fn describe_midi_target(&self, target: &MidiTarget) -> String {
        match target {
            MidiTarget::RigPrev => "Prev Rig".to_string(),
            MidiTarget::RigNext => "Next Rig".to_string(),
            MidiTarget::LoadRig { rig_id } => {
                let name = self
                    .rigs
                    .lock()
                    .iter()
                    .find(|r| &r.id == rig_id)
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| "Rig".to_string());
                format!("Rig: {}", name)
            }
            MidiTarget::SelectSetlist { setlist_id } => {
                let name = match setlist_id {
                    Some(id) => self
                        .setlists
                        .lock()
                        .iter()
                        .find(|s| &s.id == id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| "Setlist".to_string()),
                    None => "All Rigs".to_string(),
                };
                format!("Setlist: {}", name)
            }
            MidiTarget::Footswitch { index } => format!("FS {}", index + 1),
            MidiTarget::ExpressionPedal { index } => format!("EXP {}", index + 1),
            MidiTarget::SlotBypass { slot } => format!("Slot {} Bypass", slot + 1),
            MidiTarget::QuickSlotFootswitch { slot } => format!("Slot {} Footswitch", slot + 1),
            MidiTarget::SlotParam { slot, param_index, .. } => {
                format!("Slot {} Param {}", slot + 1, param_index + 1)
            }
            MidiTarget::TapTempo => "Tap Tempo".to_string(),
            MidiTarget::TunerToggle => "Tuner".to_string(),
            MidiTarget::OutputLevel { .. } => "Master Volume".to_string(),
        }
    }

    fn describe_midi_trigger(trigger: &MidiTrigger) -> String {
        match trigger {
            MidiTrigger::Cc { channel, controller } => format!("Ch {} CC {}", channel, controller),
            MidiTrigger::Note { channel, note } => format!("Ch {} Note {}", channel, note),
            MidiTrigger::ProgramChange { channel, program } => {
                format!("Ch {} PC {}", channel, program)
            }
        }
    }

    pub fn add_midi_binding(&self, trigger: MidiTrigger, target: MidiTarget) -> MidiBinding {
        let target_desc = self.describe_midi_target(&target);
        let trig_desc = Self::describe_midi_trigger(&trigger);
        let binding = MidiBinding {
            id: Uuid::new_v4().to_string(),
            label: format!("{} → {}", trig_desc, target_desc),
            trigger,
            target,
        };
        let mut cfg = self.config.lock();
        cfg.midi_bindings.retain(|b| b.trigger != binding.trigger);
        cfg.midi_bindings.push(binding.clone());
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_toast(format!("MIDI Bound: {}", binding.label), true);
        self.emit_state_changed();
        binding
    }

    fn complete_quick_slot_footswitch_learn(&self, slot: usize, ev: &MidiEventMsg) {
        let block_name = {
            let rig = self.active_rig.lock();
            match rig.slots.get(slot).and_then(|s| s.as_ref()) {
                Some(b) => b.display_name().to_string(),
                None => {
                    self.emit_toast(format!("Slot {} is empty — MIDI Learn cancelled", slot + 1), false);
                    self.emit_state_changed();
                    return;
                }
            }
        };

        // 1. Check whether this exact MIDI trigger is already globally bound to a footswitch (FS N).
        // If so, reuse FS N on this rig so multi-rig Graviton/controller layouts stay consistent!
        let (existing_fs_for_trigger, globally_bound_fs): (Option<usize>, std::collections::HashSet<usize>) = {
            let cfg = self.config.lock();
            let mut existing = None;
            let mut bound = std::collections::HashSet::new();
            for b in &cfg.midi_bindings {
                if let MidiTarget::Footswitch { index } = b.target {
                    bound.insert(index);
                    if b.trigger == ev.trigger && index < MAX_FOOTSWITCHES {
                        existing = Some(index);
                    }
                }
            }
            (existing, bound)
        };

        let mut rig = self.active_rig.lock();
        let prev_slot_fs = rig
            .footswitches
            .iter()
            .position(|fs| fs.mode == "stomp" && fs.target_slot == Some(slot));

        let chosen_idx = if let Some(idx) = existing_fs_for_trigger {
            if let Some(prev) = prev_slot_fs {
                if prev != idx {
                    rig.footswitches[prev].mode = "none".into();
                    rig.footswitches[prev].target_slot = None;
                    rig.footswitches[prev].label = format!("FS {}", prev + 1);
                }
            }
            if rig.footswitches.len() <= idx {
                let expanded = FootswitchAssignment::default_bank(idx + 1);
                for i in rig.footswitches.len()..=idx {
                    rig.footswitches.push(expanded[i].clone());
                }
            }
            idx
        } else if let Some(prev) = prev_slot_fs {
            // Re-learning MIDI for a slot that already has a footswitch (from context menu)
            prev
        } else {
            // Pick first unassigned footswitch on this rig (preferring one without an existing
            // global MIDI binding so other rigs' switches aren't repurposed unnecessarily).
            let is_unassigned = |fs: &FootswitchAssignment| {
                fs.mode == "none" || (fs.mode == "stomp" && fs.target_slot.is_none())
            };
            let free_unbound = rig
                .footswitches
                .iter()
                .enumerate()
                .find(|(i, fs)| is_unassigned(fs) && !globally_bound_fs.contains(i))
                .map(|(i, _)| i);
            let free_any = rig
                .footswitches
                .iter()
                .enumerate()
                .find(|(_, fs)| is_unassigned(fs))
                .map(|(i, _)| i);

            if let Some(i) = free_unbound.or(free_any) {
                i
            } else if rig.footswitches.len() < MAX_FOOTSWITCHES {
                let next_idx = rig.footswitches.len();
                let expanded = FootswitchAssignment::default_bank(next_idx + 1);
                rig.footswitches.push(expanded[next_idx].clone());
                next_idx
            } else {
                drop(rig);
                self.emit_toast(
                    format!("All {} footswitches are assigned — edit in Assign / MIDI", MAX_FOOTSWITCHES),
                    false,
                );
                self.emit_state_changed();
                return;
            }
        };

        let fs = &mut rig.footswitches[chosen_idx];
        fs.index = chosen_idx;
        fs.mode = "stomp".into();
        fs.target_slot = Some(slot);
        fs.label = block_name.clone();
        let snap = rig.clone();
        drop(rig);

        self.record_rig_edit(
            format!("MIDI FS {} → {}", chosen_idx + 1, block_name),
            None,
            snap,
        );

        let toast_msg = if existing_fs_for_trigger == Some(chosen_idx) {
            format!("Assigned FS {} ({}) → {}", chosen_idx + 1, ev.description, block_name)
        } else {
            let binding = MidiBinding {
                id: Uuid::new_v4().to_string(),
                label: format!("{} → FS {}", ev.description, chosen_idx + 1),
                trigger: ev.trigger.clone(),
                target: MidiTarget::Footswitch { index: chosen_idx },
            };
            let mut cfg = self.config.lock();
            cfg.midi_bindings.retain(|b| b.trigger != binding.trigger);
            cfg.midi_bindings.push(binding);
            let _ = self.storage.save_config(&cfg);
            format!(
                "MIDI Learned: {} → FS {} ({})",
                ev.description,
                chosen_idx + 1,
                block_name
            )
        };

        info!("{}", toast_msg);
        self.emit_toast(toast_msg, true);
        self.emit_state_changed();
    }

    pub fn handle_midi_event(&self, ev: MidiEventMsg) {
        *self.last_midi.lock() = Some(ev.clone());
        let _ = self.events_tx.send(ServerEvent::MidiEvent(ev.clone()));

        // If MIDI Learn is armed, capture this trigger!
        if let Some(target) = self.midi_learn_target.lock().take() {
            if let MidiTarget::QuickSlotFootswitch { slot } = target {
                self.complete_quick_slot_footswitch_learn(slot, &ev);
                return;
            }
            let target_desc = self.describe_midi_target(&target);
            let binding = MidiBinding {
                id: Uuid::new_v4().to_string(),
                label: format!("{} → {}", ev.description, target_desc),
                trigger: ev.trigger.clone(),
                target,
            };
            let mut cfg = self.config.lock();
            cfg.midi_bindings.retain(|b| b.trigger != binding.trigger);
            cfg.midi_bindings.push(binding.clone());
            let _ = self.storage.save_config(&cfg);
            drop(cfg);
            info!("MIDI Learned: {}", binding.label);
            self.emit_toast(format!("MIDI Learned: {}", binding.label), true);
            self.emit_state_changed();
            return;
        }

        // Dispatch matching explicit bindings first
        let (bindings, pc_mode, pc_channel) = {
            let cfg = self.config.lock();
            (
                cfg.midi_bindings.clone(),
                cfg.midi_pc_mode.clone(),
                cfg.midi_pc_channel,
            )
        };
        // Program Change messages can legitimately carry program 0 (raw_value == 0).
        let is_pressed = matches!(ev.trigger, MidiTrigger::ProgramChange { .. }) || ev.raw_value > 0;
        let mut matched_any = false;
        for b in bindings {
            if b.trigger != ev.trigger {
                continue;
            }
            matched_any = true;
            match b.target {
                MidiTarget::RigPrev if is_pressed => {
                    let _ = self.step_rig(-1);
                }
                MidiTarget::RigNext if is_pressed => {
                    let _ = self.step_rig(1);
                }
                MidiTarget::LoadRig { rig_id } if is_pressed => {
                    if self.active_rig.lock().id != rig_id {
                        let _ = self.load_rig_by_id(&rig_id);
                    }
                }
                MidiTarget::SelectSetlist { setlist_id } if is_pressed => {
                    self.select_setlist(setlist_id.clone());
                    let sl_name = match setlist_id {
                        Some(id) => self
                            .setlists
                            .lock()
                            .iter()
                            .find(|s| s.id == id)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| "Setlist".to_string()),
                        None => "All Rigs".to_string(),
                    };
                    self.emit_toast(format!("MIDI Setlist → {}", sl_name), true);
                }
                MidiTarget::Footswitch { index } => {
                    if matches!(ev.trigger, MidiTrigger::Cc { .. }) {
                        // For MIDI CC stomp switches, CC > 0 sets plugin ON and CC == 0 sets plugin OFF
                        // so hardware toggle controllers stay 100% LED-synced with the plugin state.
                        let fs_opt = self.active_rig.lock().footswitches.get(index).cloned();
                        if let Some(fs) = fs_opt {
                            if fs.mode == "stomp" {
                                if let Some(slot) = fs.target_slot {
                                    let _ = self.set_slot_enabled(slot, ev.raw_value > 0);
                                }
                            } else if is_pressed {
                                self.trigger_footswitch(index);
                            }
                        }
                    } else if is_pressed {
                        self.trigger_footswitch(index);
                    }
                }
                MidiTarget::ExpressionPedal { index } => {
                    self.apply_expression_pedal(index, ev.value, false);
                }
                MidiTarget::SlotBypass { slot } => {
                    if matches!(ev.trigger, MidiTrigger::Cc { .. }) {
                        let _ = self.set_slot_enabled(slot, ev.raw_value > 0);
                    } else if is_pressed {
                        let cur = self
                            .active_rig
                            .lock()
                            .slots
                            .get(slot)
                            .and_then(|s| s.as_ref())
                            .map(|bl| bl.enabled)
                            .unwrap_or(false);
                        let _ = self.set_slot_enabled(slot, !cur);
                    }
                }
                MidiTarget::SlotParam { slot, param_index, min, max } => {
                    let scaled = min + (max - min) * ev.value;
                    let _ = self.set_slot_param(slot, param_index, scaled);
                }
                MidiTarget::TapTempo => {
                    let now = std::time::Instant::now();
                    // Handle standard CC press (raw_value > 0, ignoring momentary raw_value == 0 release)
                    // AND controllers configured to send single-shot CC value 0 on press (no prior >0 within 2.2s).
                    let accept_tap = if is_pressed {
                        *self.midi_tap_last_nonzero.lock() = Some(now);
                        true
                    } else {
                        let last_nz = *self.midi_tap_last_nonzero.lock();
                        match last_nz {
                            Some(t) if now.duration_since(t).as_secs_f32() <= 2.2 => false,
                            _ => true,
                        }
                    };
                    if accept_tap {
                        let new_bpm = {
                            let mut taps = self.midi_tap_times.lock();
                            if let Some(last) = taps.last() {
                                if now.duration_since(*last).as_secs_f32() > 2.2 {
                                    taps.clear();
                                }
                            }
                            taps.push(now);
                            // Rolling 4-tap window (4-beat quarter-note tap tempo)
                            if taps.len() > 4 {
                                taps.remove(0);
                            }
                            if taps.len() >= 2 {
                                let span = now.duration_since(taps[0]).as_secs_f32();
                                let avg = span / (taps.len() - 1) as f32;
                                if avg > 0.15 {
                                    Some((60.0 / avg).clamp(30.0, 260.0))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(bpm) = new_bpm {
                            self.set_tempo(bpm);
                        }
                    }
                }
                MidiTarget::TunerToggle if is_pressed => {
                    let cur = self.tuner_active.load(Ordering::Relaxed);
                    self.set_tuner_active(!cur);
                }
                MidiTarget::OutputLevel { min_db, max_db } => {
                    let mut out = self.active_rig.lock().output.clone();
                    out.level_db = min_db + (max_db - min_db) * ev.value;
                    self.set_output(out);
                }
                _ => {}
            }
        }

        // Automatic Program Change → Setlist / All Rigs recall when no explicit binding matched
        if !matched_any {
            if let MidiTrigger::ProgramChange { channel, program } = ev.trigger {
                let chan_ok = pc_channel == 0 || pc_channel == channel;
                if chan_ok && pc_mode != "bindings_only" {
                    let target_id = if pc_mode == "all_rigs" {
                        self.rigs.lock().get(program as usize).map(|r| r.id.clone())
                    } else {
                        self.current_ordered_rig_ids().get(program as usize).cloned()
                    };
                    if let Some(rig_id) = target_id {
                        if self.active_rig.lock().id != rig_id {
                            if self.load_rig_by_id(&rig_id).is_ok() {
                                let rig_name = self.active_rig.lock().name.clone();
                                self.emit_toast(format!("MIDI PC {} → {}", program, rig_name), true);
                            }
                        }
                    }
                }
            }
        }
    }

    fn expand_user_path(raw: &str) -> PathBuf {
        let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
        if trimmed == "~" {
            if let Some(home) = dirs::home_dir() {
                return home;
            }
        } else if let Some(rest) = trimmed.strip_prefix("~/") {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest);
            }
        }
        PathBuf::from(trimmed)
    }

    pub fn add_capture_library_dir(&self, kind: &str, raw_path: String) -> Result<String> {
        let p = Self::expand_user_path(&raw_path);
        if !p.exists() || !p.is_dir() {
            return Err(anyhow!("Folder not found: {}", p.display()));
        }
        let canon = std::fs::canonicalize(&p).unwrap_or(p);
        let stored = canon.to_string_lossy().to_string();

        let mut cfg = self.config.lock();
        let list = match kind {
            "nam" => &mut cfg.nam_library_dirs,
            "wav" | "ir" => &mut cfg.ir_library_dirs,
            other => return Err(anyhow!("Unknown library kind '{}'", other)),
        };
        if !list.iter().any(|existing| {
            let ex = Self::expand_user_path(existing);
            let ex_c = std::fs::canonicalize(&ex).unwrap_or(ex);
            ex_c == canon
        }) {
            list.push(stored.clone());
        }
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
        Ok(stored)
    }

    pub fn remove_capture_library_dir(&self, kind: &str, path: &str) -> Result<()> {
        let target = Self::expand_user_path(path);
        let target_c = std::fs::canonicalize(&target).unwrap_or(target);

        let mut cfg = self.config.lock();
        let list = match kind {
            "nam" => &mut cfg.nam_library_dirs,
            "wav" | "ir" => &mut cfg.ir_library_dirs,
            other => return Err(anyhow!("Unknown library kind '{}'", other)),
        };
        list.retain(|existing| {
            if existing == path {
                return false;
            }
            let ex = Self::expand_user_path(existing);
            let ex_c = std::fs::canonicalize(&ex).unwrap_or(ex);
            ex_c != target_c
        });
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
        Ok(())
    }

    pub fn toggle_capture_favorite(&self, path: String) -> Result<bool> {
        let trimmed = path.trim().to_string();
        if trimmed.is_empty() {
            return Err(anyhow!("Capture path cannot be empty"));
        }
        let mut cfg = self.config.lock();
        let is_fav = if let Some(pos) = cfg.favorite_captures.iter().position(|p| p == &trimmed) {
            cfg.favorite_captures.remove(pos);
            false
        } else {
            cfg.favorite_captures.push(trimmed);
            true
        };
        let _ = self.storage.save_config(&cfg);
        drop(cfg);
        self.emit_state_changed();
        Ok(is_fav)
    }

    /// Recursively copies all `.nam` or `.wav` files from `source_path` into RigFoundry's local
    /// `nam/` or `irs/` library, preserving subfolder hierarchy and skipping byte-identical duplicates.
    pub fn import_capture_folder(
        &self,
        kind: &str,
        source_path: String,
        subfolder: Option<String>,
    ) -> Result<serde_json::Value> {
        let src_dir = Self::expand_user_path(&source_path);
        if !src_dir.exists() || !src_dir.is_dir() {
            return Err(anyhow!("Folder not found: {}", src_dir.display()));
        }
        let want_exts: &[&str] = match kind.to_ascii_lowercase().as_str() {
            "nam" => &["nam"],
            "wav" | "ir" => &["wav"],
            "reverb" | "sdir" | "aif" | "aiff" => &["wav", "aif", "aiff", "aifc", "sdir"],
            other => return Err(anyhow!("Unsupported capture kind '{}'", other)),
        };

        let base_sub = subfolder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                src_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| {
                        !s.is_empty()
                            && !s.eq_ignore_ascii_case("nam")
                            && !s.eq_ignore_ascii_case("irs")
                            && !s.eq_ignore_ascii_case("reverbs")
                    })
                    .unwrap_or("Imported")
                    .to_string()
            });

        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut total_seen = 0usize;

        #[allow(clippy::too_many_arguments)]
        fn walk_import(
            storage: &Storage,
            kind: &str,
            want_exts: &[&str],
            src_root: &std::path::Path,
            dir: &std::path::Path,
            base_sub: &str,
            depth: usize,
            imported: &mut usize,
            skipped: &mut usize,
            total_seen: &mut usize,
        ) {
            if depth > 8 || *total_seen >= 5_000 {
                return;
            }
            let Ok(entries) = std::fs::read_dir(dir) else { return; };
            for entry in entries.flatten() {
                let p = entry.path();
                let fname = entry.file_name();
                if fname.to_string_lossy().starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    walk_import(
                        storage, kind, want_exts, src_root, &p, base_sub, depth + 1, imported,
                        skipped, total_seen,
                    );
                } else if p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| want_exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
                    .unwrap_or(false)
                {
                    *total_seen += 1;
                    let rel_parent = p
                        .parent()
                        .and_then(|par| par.strip_prefix(src_root).ok())
                        .map(|r| {
                            r.components()
                                .map(|c| c.as_os_str().to_string_lossy().to_string())
                                .collect::<Vec<_>>()
                                .join("/")
                        })
                        .unwrap_or_default();
                    let target_sub = if rel_parent.is_empty() {
                        base_sub.to_string()
                    } else {
                        format!("{}/{}", base_sub, rel_parent)
                    };
                    match storage.import_resource_file(kind, &p, Some(&target_sub)) {
                        Ok((_, true)) => *imported += 1,
                        Ok((_, false)) => *skipped += 1,
                        Err(e) => warn!("Skipping import of '{}': {}", p.display(), e),
                    }
                }
            }
        }

        walk_import(
            &self.storage,
            kind,
            want_exts,
            &src_dir,
            &src_dir,
            &base_sub,
            0,
            &mut imported,
            &mut skipped,
            &mut total_seen,
        );

        self.emit_state_changed();
        Ok(serde_json::json!({
            "ok": true,
            "imported": imported,
            "skipped": skipped,
            "target_folder": base_sub,
        }))
    }

    /// Saves an uploaded `.nam` or `.wav` file directly into RigFoundry's local library.
    pub fn upload_capture_file(
        &self,
        kind: &str,
        filename: String,
        subfolder: Option<String>,
        bytes: &[u8],
    ) -> Result<serde_json::Value> {
        let (rel_path, copied) =
            self.storage
                .save_uploaded_resource(kind, &filename, subfolder.as_deref(), bytes)?;
        let name = std::path::Path::new(&rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&filename)
            .to_string();
        self.emit_state_changed();
        Ok(serde_json::json!({
            "ok": true,
            "path": rel_path,
            "name": name,
            "created": copied,
        }))
    }

    /// Deletes a `.nam` or `.wav` file strictly inside RigFoundry's local library.
    pub fn delete_capture_file(&self, path: String) -> Result<String> {
        let resolved = self.storage.resolve_resource_path(&path);
        let portable = self
            .storage
            .to_portable_resource_path(&resolved)
            .unwrap_or_else(|| path.clone());
        let deleted_name = self.storage.delete_local_resource(&path)?;
        {
            let mut cfg = self.config.lock();
            cfg.favorite_captures.retain(|p| p != &path && p != &portable);
            cfg.recent_captures.retain(|p| p != &path && p != &portable);
            let _ = self.storage.save_config(&cfg);
        }
        self.emit_state_changed();
        Ok(deleted_name)
    }

    /// Consolidates all external `.nam` / `.wav` references across saved rigs, the active rig,
    /// saved block presets, favorites, recents, and (optionally) legacy external library folders
    /// into RigFoundry's single local `nam/` and `irs/` library, rewriting paths to portable relative form.
    pub fn consolidate_capture_library(&self, import_legacy_dirs: bool) -> Result<serde_json::Value> {
        let mut files_copied = 0usize;
        let mut files_relinked = 0usize;
        let mut rigs_updated = 0usize;
        let mut presets_updated = 0usize;
        let mut missing_files: Vec<String> = Vec::new();

        let mut consolidate_one = |raw: &str, uid_hint: Option<&str>| -> Option<String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            // Already clean portable relative path?
            let norm = trimmed.replace('\\', "/");
            if (norm.starts_with("nam/") || norm.starts_with("irs/")) && !norm.contains("..") {
                return if norm != raw { Some(norm) } else { None };
            }
            let resolved = self.storage.resolve_resource_path(trimmed);
            if let Some(portable) = self.storage.to_portable_resource_path(&resolved) {
                files_relinked += 1;
                return Some(portable);
            }
            if !resolved.is_file() {
                if !missing_files.contains(&trimmed.to_string()) {
                    missing_files.push(trimmed.to_string());
                }
                return None;
            }
            let ext = resolved
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            let kind = if uid_hint == Some("builtin:nam") || ext == "nam" {
                "nam"
            } else if uid_hint == Some("builtin:conv_reverb")
                || matches!(ext.as_str(), "sdir" | "aif" | "aiff" | "aifc")
            {
                "reverb"
            } else if uid_hint == Some("builtin:ir_cab") || ext == "wav" {
                "wav"
            } else {
                return None;
            };
            let parent_sub = resolved
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .filter(|n| {
                    !n.is_empty()
                        && !n.eq_ignore_ascii_case("nam")
                        && !n.eq_ignore_ascii_case("irs")
                        && !n.eq_ignore_ascii_case("reverbs")
                })
                .unwrap_or("Imported");
            match self.storage.import_resource_file(kind, &resolved, Some(parent_sub)) {
                Ok((rel, copied)) => {
                    if copied {
                        files_copied += 1;
                    } else {
                        files_relinked += 1;
                    }
                    Some(rel)
                }
                Err(e) => {
                    warn!("Consolidate failed for '{}': {}", trimmed, e);
                    None
                }
            }
        };

        // 1. Saved rigs on disk + in-memory rigs list
        let mut disk_rigs = self.storage.list_rigs().unwrap_or_default();
        for rig in &mut disk_rigs {
            let mut dirty = false;
            for slot in &mut rig.slots {
                if let Some(b) = slot.as_mut() {
                    if let Some(ref fp) = b.file_path.clone() {
                        if let Some(new_rel) = consolidate_one(fp, Some(b.plugin_uid.as_str())) {
                            b.file_path = Some(new_rel);
                            dirty = true;
                        }
                    }
                }
            }
            if dirty {
                let _ = self.storage.save_rig(rig);
                rigs_updated += 1;
            }
        }
        *self.rigs.lock() = disk_rigs;

        // 2. Active rig (in memory)
        {
            let mut active = self.active_rig.lock();
            for slot in &mut active.slots {
                if let Some(b) = slot.as_mut() {
                    if let Some(ref fp) = b.file_path.clone() {
                        if let Some(new_rel) = consolidate_one(fp, Some(b.plugin_uid.as_str())) {
                            b.file_path = Some(new_rel);
                        }
                    }
                }
            }
        }

        // 3. Saved global Block Presets
        if let Ok(mut presets) = self.storage.list_block_presets() {
            for p in &mut presets {
                if let Some(ref fp) = p.block.file_path.clone() {
                    if let Some(new_rel) = consolidate_one(fp, Some(p.block.plugin_uid.as_str())) {
                        p.block.file_path = Some(new_rel);
                        let _ = self.storage.save_block_preset(p);
                        presets_updated += 1;
                    }
                }
            }
        }

        // 4. Optional legacy external library folders
        let (legacy_nam_dirs, legacy_ir_dirs) = {
            let cfg = self.config.lock();
            (cfg.nam_library_dirs.clone(), cfg.ir_library_dirs.clone())
        };
        let legacy_dirs_cleared = legacy_nam_dirs.len() + legacy_ir_dirs.len();
        let mut legacy_copied = 0usize;
        if import_legacy_dirs {
            for dir in &legacy_nam_dirs {
                if let Ok(v) = self.import_capture_folder("nam", dir.clone(), None) {
                    legacy_copied += v["imported"].as_u64().unwrap_or(0) as usize;
                }
            }
            for dir in &legacy_ir_dirs {
                if let Ok(v) = self.import_capture_folder("wav", dir.clone(), None) {
                    legacy_copied += v["imported"].as_u64().unwrap_or(0) as usize;
                }
            }
        }

        // 5. Rewrite favorites & recents to portable relative paths, and clear legacy external dirs
        {
            let mut cfg = self.config.lock();
            let mut next_favs: Vec<String> = Vec::new();
            for f in &cfg.favorite_captures {
                let mapped = consolidate_one(f, None).unwrap_or_else(|| f.clone());
                if !next_favs.contains(&mapped) {
                    next_favs.push(mapped);
                }
            }
            cfg.favorite_captures = next_favs;

            let mut next_recents: Vec<String> = Vec::new();
            for r in &cfg.recent_captures {
                let mapped = consolidate_one(r, None).unwrap_or_else(|| r.clone());
                if !next_recents.contains(&mapped) {
                    next_recents.push(mapped);
                }
            }
            cfg.recent_captures = next_recents;
            cfg.nam_library_dirs.clear();
            cfg.ir_library_dirs.clear();
            let _ = self.storage.save_config(&cfg);
        }

        drop(consolidate_one);
        files_copied += legacy_copied;

        self.emit_state_changed();
        Ok(serde_json::json!({
            "ok": true,
            "files_copied": files_copied,
            "files_relinked": files_relinked,
            "rigs_updated": rigs_updated,
            "presets_updated": presets_updated,
            "legacy_dirs_cleared": legacy_dirs_cleared,
            "missing_files": missing_files,
        }))
    }

    pub fn list_capture_library(&self, kind_filter: Option<&str>) -> serde_json::Value {
        let want_nam = kind_filter.map(|k| k == "nam").unwrap_or(true);
        let want_wav = kind_filter.map(|k| k == "wav" || k == "ir").unwrap_or(true);
        let want_reverb = kind_filter
            .map(|k| k == "reverb" || k == "sdir" || k == "aif" || k == "aiff")
            .unwrap_or(true);

        let (legacy_dir_count, fav_set, recent_map) = {
            let cfg = self.config.lock();
            let favs: std::collections::HashSet<String> = cfg.favorite_captures.iter().cloned().collect();
            let recents: HashMap<String, usize> = cfg
                .recent_captures
                .iter()
                .enumerate()
                .map(|(i, p)| (p.clone(), i))
                .collect();
            (
                cfg.nam_library_dirs.len() + cfg.ir_library_dirs.len(),
                favs,
                recents,
            )
        };

        // Count any legacy non-portable external file references across rigs & presets
        let mut external_ref_count = 0usize;
        {
            let rigs = self.rigs.lock();
            for r in rigs.iter() {
                for slot in &r.slots {
                    if let Some(b) = slot {
                        if let Some(ref fp) = b.file_path {
                            let norm = fp.trim().replace('\\', "/");
                            if !norm.is_empty()
                                && !(norm.starts_with("nam/")
                                    || norm.starts_with("irs/")
                                    || norm.starts_with("reverbs/"))
                            {
                                external_ref_count += 1;
                            }
                        }
                    }
                }
            }
        }
        {
            let active = self.active_rig.lock();
            for slot in &active.slots {
                if let Some(b) = slot {
                    if let Some(ref fp) = b.file_path {
                        let norm = fp.trim().replace('\\', "/");
                        if !norm.is_empty() && !(norm.starts_with("nam/") || norm.starts_with("irs/")) {
                            external_ref_count += 1;
                        }
                    }
                }
            }
        }

        // Single consolidated local library roots under RigFoundry's data directory
        let mut root_specs: Vec<(PathBuf, String, &'static [&'static str])> = Vec::new();
        if want_nam {
            root_specs.push((self.storage.nam_dir(), "Local NAM Library".into(), &["nam"]));
        }
        if want_wav {
            root_specs.push((self.storage.irs_dir(), "Local IR Library".into(), &["wav"]));
        }
        if want_reverb {
            root_specs.push((
                self.storage.reverbs_dir(),
                "Local Reverb IRs".into(),
                &["wav", "aif", "aiff", "aifc", "sdir"],
            ));
            #[cfg(target_os = "macos")]
            {
                let sys_ir = PathBuf::from("/Library/Audio/Impulse Responses");
                if sys_ir.is_dir() {
                    root_specs.push((
                        sys_ir,
                        "System Impulse Responses".into(),
                        &["sdir", "aif", "aiff", "wav"],
                    ));
                }
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn walk(
            storage: &Storage,
            root: &PathBuf,
            dir: &PathBuf,
            root_id: &str,
            root_label: &str,
            allowed_exts: &[&str],
            depth: usize,
            seen_files: &mut std::collections::HashSet<PathBuf>,
            out: &mut Vec<serde_json::Value>,
            root_count: &mut usize,
        ) {
            if depth > 8 || out.len() >= 10_000 {
                return;
            }
            let Ok(entries) = std::fs::read_dir(dir) else { return; };
            for entry in entries.flatten() {
                let p = entry.path();
                let fname = entry.file_name();
                let fname_str = fname.to_string_lossy();
                if fname_str.starts_with('.') || fname_str == "node_modules" {
                    continue;
                }
                if p.is_dir() {
                    walk(
                        storage,
                        root,
                        &p,
                        root_id,
                        root_label,
                        allowed_exts,
                        depth + 1,
                        seen_files,
                        out,
                        root_count,
                    );
                } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                    let low = ext.to_lowercase();
                    if !allowed_exts.iter().any(|x| *x == low) {
                        continue;
                    }
                    let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                    if !seen_files.insert(canon) {
                        continue;
                    }
                    let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
                    let parent = p.parent().unwrap_or(root.as_path());
                    let folder = parent
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();
                    let rel_dir = parent
                        .strip_prefix(root)
                        .ok()
                        .map(|r| {
                            r.components()
                                .map(|c| c.as_os_str().to_string_lossy().to_string())
                                .collect::<Vec<_>>()
                                .join("/")
                        })
                        .unwrap_or_default();
                    let portable = storage
                        .to_portable_resource_path(&p)
                        .unwrap_or_else(|| p.to_string_lossy().to_string());
                    let abs_str = p.to_string_lossy().to_string();
                    let size_bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    *root_count += 1;
                    out.push(serde_json::json!({
                        "name": name,
                        "folder": folder,
                        "rel_dir": rel_dir,
                        "root_id": root_id,
                        "root_label": root_label,
                        "kind": low,
                        "path": portable,
                        "abs_path": abs_str,
                        "size_bytes": size_bytes,
                    }));
                }
            }
        }

        let mut files: Vec<serde_json::Value> = Vec::new();
        let mut seen_files: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut roots_json: Vec<serde_json::Value> = Vec::new();

        for (dir, label, allowed_exts) in root_specs {
            let root_id = dir.to_string_lossy().to_string();
            let exists = dir.exists() && dir.is_dir();
            let mut root_count = 0usize;
            if exists {
                walk(
                    &self.storage,
                    &dir,
                    &dir,
                    &root_id,
                    &label,
                    allowed_exts,
                    0,
                    &mut seen_files,
                    &mut files,
                    &mut root_count,
                );
            }
            roots_json.push(serde_json::json!({
                "id": root_id,
                "label": label,
                "path": dir.to_string_lossy().to_string(),
                "exists": exists,
                "removable": false,
                "file_count": root_count,
            }));
        }

        for item in &mut files {
            let p_str = item["path"].as_str().map(|s| s.to_string()).unwrap_or_default();
            let abs_str = item["abs_path"].as_str().map(|s| s.to_string()).unwrap_or_default();
            let is_fav = fav_set.contains(&p_str) || fav_set.contains(&abs_str);
            let rank = recent_map.get(&p_str).or_else(|| recent_map.get(&abs_str)).copied();
            if let Some(obj) = item.as_object_mut() {
                obj.remove("abs_path");
                obj.insert("favorite".into(), serde_json::json!(is_fav));
                obj.insert("recent_rank".into(), serde_json::json!(rank));
            }
        }

        files.sort_by(|a, b| {
            let an = a["name"].as_str().unwrap_or("").to_lowercase();
            let bn = b["name"].as_str().unwrap_or("").to_lowercase();
            an.cmp(&bn)
        });

        let default_dir = if kind_filter == Some("nam") {
            self.storage.nam_dir()
        } else if kind_filter == Some("reverb") {
            self.storage.reverbs_dir()
        } else {
            self.storage.irs_dir()
        };

        serde_json::json!({
            "files": files,
            "roots": roots_json,
            "dir": default_dir,
            "external_ref_count": external_ref_count,
            "legacy_dir_count": legacy_dir_count,
            "local_plugins_dir": self.storage.vst3_plugins_dir(),
        })
    }

    pub fn list_ir_files(&self) -> Vec<serde_json::Value> {
        self.list_capture_library(None)["files"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}

fn build_lan_info(cfg: &AppConfig) -> LanInfoDto {
    let ip = local_ip_address::local_ip()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "127.0.0.1".into());
    let editor_url = format!("http://{}:{}/", ip, cfg.lan_port);
    let perform_url = format!("http://{}:{}/perform", ip, cfg.lan_port);
    LanInfoDto {
        enabled: cfg.lan_enabled,
        port: cfg.lan_port,
        host_ip: ip,
        qr_perform_svg: render_qr_svg(&perform_url),
        qr_editor_svg: render_qr_svg(&editor_url),
        editor_url,
        perform_url,
    }
}

fn render_qr_svg(data: &str) -> String {
    match QrCode::new(data.as_bytes()) {
        Ok(code) => code
            .render::<svg::Color>()
            .min_dimensions(120, 120)
            .dark_color(svg::Color("#0e0f11"))
            .light_color(svg::Color("#ffffff"))
            .build(),
        Err(_) => String::new(),
    }
}
