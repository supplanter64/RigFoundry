use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use parking_lot::Mutex;
use rack::prelude::{PluginInfo, PluginInstance, PluginScanner, PluginType};
use rig_core::{
    ParameterDescriptor, PluginCategory, PluginDescriptor, PluginFormat, PluginPresetInfo,
};
use rig_dsp::{builtin_catalog, create_builtin, AudioProcessor, PluginUiController};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::{info, warn};

/// Converts a `rack::PluginInfo` into our persisted `PluginDescriptor`.
fn to_descriptor(info: &PluginInfo, format: PluginFormat) -> PluginDescriptor {
    let uid = format!("{}:{}", format.label().to_lowercase(), info.unique_id);
    PluginDescriptor {
        uid,
        name: info.name.clone(),
        manufacturer: info.manufacturer.clone(),
        format,
        category: PluginCategory::infer(&info.name, &info.manufacturer),
        path: info.path.to_string_lossy().to_string(),
        version: format!("{}", info.version),
        is_instrument: info.plugin_type == PluginType::Instrument,
        has_gui: (cfg!(target_os = "macos") && matches!(format, PluginFormat::Au | PluginFormat::Vst3))
            || (cfg!(target_os = "linux") && matches!(format, PluginFormat::Vst3)),
        favorite: false,
    }
}

/// Reconstructs a `rack::PluginInfo` from our cached `PluginDescriptor`.
fn to_rack_info(desc: &PluginDescriptor) -> PluginInfo {
    let raw_uid = desc
        .uid
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or(&desc.uid)
        .to_string();
    let version = desc.version.parse::<u32>().unwrap_or(0);
    let plugin_type = if desc.is_instrument {
        PluginType::Instrument
    } else {
        PluginType::Effect
    };
    PluginInfo::new(
        desc.name.clone(),
        desc.manufacturer.clone(),
        version,
        plugin_type,
        PathBuf::from(&desc.path),
        raw_uid,
    )
}

/// Scans all installed AU and VST3 plugins in the current process (also invoked by `rig-scan`).
pub fn scan_in_process() -> Vec<PluginDescriptor> {
    let mut out = Vec::new();

    #[cfg(target_vendor = "apple")]
    {
        match rack::au::AudioUnitScanner::new() {
            Ok(scanner) => match scanner.scan() {
                Ok(list) => {
                    info!("Scanned {} AudioUnit plugins", list.len());
                    for p in &list {
                        // Filter to audio effects, mixers, analyzers, and instruments (skip system format converters)
                        if matches!(
                            p.plugin_type,
                            PluginType::Effect | PluginType::Instrument | PluginType::Mixer | PluginType::Analyzer
                        ) {
                            out.push(to_descriptor(p, PluginFormat::Au));
                        }
                    }
                }
                Err(e) => warn!("AudioUnit scan failed: {}", e),
            },
            Err(e) => warn!("AudioUnitScanner::new failed: {}", e),
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        // rack::vst3 is compiled when rack's build.rs clones/finds the VST3 SDK.
        scan_vst3_into(&mut out);
    }

    // Scan LV2 plugins (via dynamic liblilv-0 on Linux and macOS when installed)
    out.extend(crate::lv2::scan_lv2_plugins());

    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.format.label().cmp(b.format.label()))
    });
    out
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn scan_vst3_into(out: &mut Vec<PluginDescriptor>) {
    match rack::vst3::Vst3Scanner::new() {
        Ok(scanner) => {
            match scanner.scan() {
                Ok(list) => {
                    info!("Scanned {} system VST3 plugins", list.len());
                    for p in &list {
                        out.push(to_descriptor(p, PluginFormat::Vst3));
                    }
                }
                Err(e) => warn!("VST3 scan failed: {}", e),
            }
            // Also scan RigBuilder's local plugins/vst3 folder if present
            let local_vst3 = rig_core::Storage::default_root().join("plugins").join("vst3");
            if local_vst3.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&local_vst3) {
                    let mut seen: std::collections::HashSet<String> =
                        out.iter().map(|d| d.uid.clone()).collect();
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("vst3")).unwrap_or(false) {
                            if let Ok(list) = scanner.scan_path(&p) {
                                for info in &list {
                                    let desc = to_descriptor(info, PluginFormat::Vst3);
                                    if seen.insert(desc.uid.clone()) {
                                        out.push(desc);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Err(e) => warn!("Vst3Scanner::new failed: {}", e),
    }
}

/// Scans a single VST3 bundle path (used by `rig-scan --vst3-path` for per-plugin timeout isolation).
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub fn scan_vst3_path(path: &std::path::Path) -> Vec<PluginDescriptor> {
    let mut out = Vec::new();
    match rack::vst3::Vst3Scanner::new() {
        Ok(scanner) => match scanner.scan_path(path) {
            Ok(list) => {
                for p in &list {
                    out.push(to_descriptor(p, PluginFormat::Vst3));
                }
            }
            Err(e) => warn!("VST3 scan_path '{}' failed: {}", path.display(), e),
        },
        Err(e) => warn!("Vst3Scanner::new failed: {}", e),
    }
    out
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn scan_vst3_path(_path: &std::path::Path) -> Vec<PluginDescriptor> {
    Vec::new()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct Vst3UiController {
    handle: rack::vst3::Vst3ControllerHandle,
    gui: Arc<Mutex<Option<rack::vst3::Vst3Gui>>>,
    alive: Arc<AtomicBool>,
    gui_open: Arc<AtomicBool>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl PluginUiController for Vst3UiController {
    fn open_gui(&self, title: &str) -> Result<()> {
        let mut slot = self.gui.lock();
        if !self.alive.load(Ordering::Acquire) {
            return Err(anyhow!("Plugin instance was unloaded"));
        }
        if let Some(ref gui) = *slot {
            gui.show_window(Some(title))
                .map_err(|e| anyhow!("VST3 show_window failed: {}", e))?;
            self.gui_open.store(true, Ordering::Release);
            return Ok(());
        }
        let gui = self
            .handle
            .create_gui()
            .map_err(|e| anyhow!("VST3 create_gui failed: {}", e))?;
        gui.show_window(Some(title))
            .map_err(|e| anyhow!("VST3 show_window failed: {}", e))?;
        *slot = Some(gui);
        self.gui_open.store(true, Ordering::Release);
        Ok(())
    }

    fn close_gui(&self) {
        self.gui_open.store(false, Ordering::Release);
        *self.gui.lock() = None;
    }

    fn is_gui_open(&self) -> bool {
        if !self.gui_open.load(Ordering::Acquire) {
            return false;
        }
        if let Some(guard) = self.gui.try_lock() {
            if let Some(ref g) = *guard {
                if !g.is_visible() {
                    self.gui_open.store(false, Ordering::Release);
                    return false;
                }
            } else {
                self.gui_open.store(false, Ordering::Release);
                return false;
            }
        }
        true
    }

    fn drain_ui_edits(&self) -> Option<Vec<(usize, f32)>> {
        if !self.alive.load(Ordering::Acquire) {
            return Some(Vec::new());
        }
        Some(self.handle.drain_ui_edits())
    }

    fn get_param_unlocked(&self, index: usize) -> Option<f32> {
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        self.handle.get_parameter(index).ok()
    }
}

/// Wrapper around an active AU or VST3 plugin instance implementing `rig_dsp::AudioProcessor`.
/// IMPORTANT: GUI fields MUST be declared BEFORE `inner` (and cleared in `Drop`) so plugin
/// views/windows are always destroyed strictly BEFORE the underlying AU/VST3 instance is freed!
pub struct HostedPlugin {
    #[cfg(target_vendor = "apple")]
    au_gui: Arc<Mutex<Option<rack::au::AudioUnitGui>>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    vst3_gui: Arc<Mutex<Option<rack::vst3::Vst3Gui>>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    vst3_controller: Option<Arc<Vst3UiController>>,
    alive: Arc<AtomicBool>,
    gui_open: Arc<AtomicBool>,
    in_channels: usize,
    out_channels: usize,
    extra_in_zeros: Vec<f32>,
    extra_out_sinks: Vec<Vec<f32>>,
    plugin_name: String,
    cached_params: Vec<ParameterDescriptor>,
    inner: HostedInner,
}

impl Drop for HostedPlugin {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.gui_open.store(false, Ordering::Release);
        #[cfg(target_vendor = "apple")]
        {
            *self.au_gui.lock() = None;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            *self.vst3_gui.lock() = None;
        }
    }
}

enum HostedInner {
    #[cfg(target_vendor = "apple")]
    Au(rack::au::AudioUnitPlugin),
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    Vst3(rack::vst3::Vst3Plugin),
}

impl HostedInner {
    fn as_dyn(&self) -> &dyn PluginInstance {
        match self {
            #[cfg(target_vendor = "apple")]
            HostedInner::Au(p) => p,
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            HostedInner::Vst3(p) => p,
        }
    }

    fn as_dyn_mut(&mut self) -> &mut dyn PluginInstance {
        match self {
            #[cfg(target_vendor = "apple")]
            HostedInner::Au(p) => p,
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            HostedInner::Vst3(p) => p,
        }
    }
}

fn looks_numeric_display(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    // Plain numeric strings like "0.0", "-12.5 dB", "250 ms", "50%", "+3.2"
    // Note: fractions like "1/8" or "1/4 dotted" are discrete note divisions, NOT plain continuous numbers!
    if t.contains('/') {
        return false;
    }
    let first = t.chars().next().unwrap();
    first.is_ascii_digit() || ((first == '-' || first == '+' || first == '.') && t.chars().nth(1).map(|c| c.is_ascii_digit()).unwrap_or(false))
}

fn is_boolean_pair(a: &str, b: &str) -> bool {
    let lo = a.trim().to_ascii_lowercase();
    let hi = b.trim().to_ascii_lowercase();
    matches!(
        (lo.as_str(), hi.as_str()),
        ("off", "on")
            | ("on", "off")
            | ("false", "true")
            | ("true", "false")
            | ("no", "yes")
            | ("yes", "no")
            | ("disabled", "enabled")
            | ("enabled", "disabled")
            | ("normal", "bypass")
            | ("active", "bypass")
            | ("bypass", "active")
            | ("bypassed", "active")
            | ("unmuted", "muted")
            | ("free", "sync")
            | ("ms", "sync")
    )
}

fn apply_known_plugin_fallbacks(plugin_name: &str, params: &mut [ParameterDescriptor]) {
    let lower = plugin_name.to_ascii_lowercase();
    if lower.contains("valhallasupermassive") {
        // ValhallaSupermassive AU exposes all 18 params as bare Generic 0..1 floats without
        // ParameterValueStrings or custom display strings. Apply curated discrete metadata
        // only when the plugin itself did not already report choices.
        const MODES: [&str; 21] = [
            "Gemini",
            "Hydra",
            "Centaurus",
            "Sagittarius",
            "Great Annihilator",
            "Andromeda",
            "Lyra",
            "Capricorn",
            "Triangulum",
            "Large Magellanic Cloud",
            "Cirrus Major",
            "Cirrus Minor",
            "Cassiopeia",
            "Orion",
            "Aquarius",
            "Pisces",
            "Scorpio",
            "Libra",
            "Leo",
            "Virgo",
            "Pleiades",
        ];
        for p in params.iter_mut() {
            if p.kind != "continuous" || !p.value_strings.is_empty() {
                continue;
            }
            if p.name.eq_ignore_ascii_case("Mode") {
                p.kind = "choice".into();
                p.is_toggle = false;
                p.value_strings = MODES.iter().map(|s| (*s).to_string()).collect();
                p.value_norms = (1..=MODES.len()).map(|k| k as f32 / 24.0).collect();
                if let Some((idx, _)) = p
                    .value_norms
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| ((*a - p.value).abs()).total_cmp(&((*b - p.value).abs())))
                {
                    p.display_value = Some(p.value_strings[idx].clone());
                }
            } else if p.name.eq_ignore_ascii_case("DelaySync") {
                p.kind = "choice".into();
                p.is_toggle = false;
                p.value_strings = vec![
                    "Msec".into(),
                    "Note".into(),
                    "Dotted".into(),
                    "Triplet".into(),
                ];
                p.value_norms = vec![0.25, 0.50, 0.75, 1.00];
                if let Some((idx, _)) = p
                    .value_norms
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| ((*a - p.value).abs()).total_cmp(&((*b - p.value).abs())))
                {
                    p.display_value = Some(p.value_strings[idx].clone());
                }
            }
        }
    }
}

impl HostedPlugin {
    fn build_params(inner: &HostedInner, plugin_name: &str) -> Vec<ParameterDescriptor> {
        let p = inner.as_dyn();
        let count = p.parameter_count().min(512);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            if let Ok(info) = p.parameter_info(i) {
                let val = p.get_parameter(i).unwrap_or(info.default);
                let (meta_kind, _steps, mut value_strings) = p.parameter_metadata(i);
                let mut kind = match meta_kind {
                    1 => "toggle".to_string(),
                    2 if value_strings.len() >= 2 => "choice".to_string(),
                    _ => "continuous".to_string(),
                };
                let mut value_norms: Vec<f32> = if kind == "choice" && value_strings.len() >= 2 {
                    let denom = (value_strings.len() - 1) as f32;
                    (0..value_strings.len()).map(|k| k as f32 / denom).collect()
                } else {
                    Vec::new()
                };

                // Some AU/JUCE plugins (e.g. ValhallaSupermassive MODE, DelaySync) expose discrete
                // lists or toggles as Generic 0..1 without ParameterValueStrings, while providing
                // exact named strings via kAudioUnitProperty_ParameterStringFromValue.
                if kind == "continuous"
                    && (info.unit.is_empty() || info.unit == "indexed")
                    && (info.max - info.min - 1.0).abs() < 1e-3
                {
                    if let (Some(s0), Some(s1)) = (
                        p.format_parameter_value(i, 0.0),
                        p.format_parameter_value(i, 1.0),
                    ) {
                        if s0 != s1 && !looks_numeric_display(&s0) && !looks_numeric_display(&s1) {
                            let s25 = p.format_parameter_value(i, 0.25);
                            let s75 = p.format_parameter_value(i, 0.75);
                            if is_boolean_pair(&s0, &s1)
                                && s25.as_deref() == Some(s0.as_str())
                                && s75.as_deref() == Some(s1.as_str())
                            {
                                kind = "toggle".to_string();
                                value_strings = vec![s0, s1];
                                value_norms = vec![0.0, 1.0];
                            } else {
                                // Sample 96 points across 0..=1 to discover distinct named choices & their centers
                                const PROBES: usize = 96;
                                let mut runs: Vec<(String, f32, f32)> = Vec::new();
                                let mut valid = true;
                                for k in 0..=PROBES {
                                    let norm = k as f32 / PROBES as f32;
                                    let Some(lbl) = p.format_parameter_value(i, norm) else {
                                        valid = false;
                                        break;
                                    };
                                    if let Some(last) = runs.last_mut() {
                                        if last.0 == lbl {
                                            last.2 = norm;
                                            continue;
                                        }
                                    }
                                    runs.push((lbl, norm, norm));
                                    if runs.len() > 36 {
                                        valid = false;
                                        break;
                                    }
                                }
                                if valid && runs.len() == 2 {
                                    kind = "toggle".to_string();
                                    value_strings = vec![runs[0].0.clone(), runs[1].0.clone()];
                                    value_norms = vec![0.0, 1.0];
                                } else if valid && runs.len() >= 3 && runs.len() <= 32 {
                                    kind = "choice".to_string();
                                    value_strings = runs.iter().map(|(l, _, _)| l.clone()).collect();
                                    value_norms = runs
                                        .iter()
                                        .enumerate()
                                        .map(|(idx, (_, lo, hi))| {
                                            if idx == 0 {
                                                0.0
                                            } else if idx + 1 == runs.len() {
                                                1.0
                                            } else {
                                                (lo + hi) * 0.5
                                            }
                                        })
                                        .collect();
                                }
                            }
                        }
                    }
                }

                let is_toggle = kind == "toggle";
                let display_value = p.format_parameter_value(i, val);
                // Strip internal rack marker units like "on/off" or "indexed" so continuous display stays clean
                let clean_unit = if info.unit == "on/off" || info.unit == "indexed" {
                    String::new()
                } else {
                    info.unit
                };

                out.push(ParameterDescriptor {
                    index: i,
                    name: info.name,
                    min: info.min,
                    max: info.max,
                    default_value: info.default,
                    value: val,
                    unit: clean_unit,
                    is_toggle,
                    kind,
                    value_strings,
                    value_norms,
                    display_value,
                });
            }
        }
        apply_known_plugin_fallbacks(plugin_name, &mut out);
        out
    }
    pub fn hide_native_gui(&self) {
        #[cfg(target_vendor = "apple")]
        if let Some(ref g) = *self.au_gui.lock() {
            let _ = g.hide_window();
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(ref g) = *self.vst3_gui.lock() {
            let _ = g.hide_window();
        }
    }

    #[cfg(target_os = "macos")]
    pub fn inspect_native_gui(&self) -> Option<rack::au::RackGuiInspect> {
        #[cfg(target_vendor = "apple")]
        if let Some(ref g) = *self.au_gui.lock() {
            return Some(g.inspect());
        }
        if let Some(ref g) = *self.vst3_gui.lock() {
            return Some(g.inspect());
        }
        None
    }

    pub fn channel_counts(&self) -> (usize, usize) {
        (self.in_channels, self.out_channels)
    }
}

impl AudioProcessor for HostedPlugin {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let n = in_l.len().min(in_r.len()).min(out_l.len()).min(out_r.len());
        if n == 0 {
            return;
        }
        let in_ch = self.in_channels;
        let out_ch = self.out_channels;

        let res = if in_ch <= 2 && out_ch <= 2 {
            match (in_ch, out_ch) {
                (1, 1) => {
                    let r = self.inner.as_dyn_mut().process(&[&in_l[..n]], &mut [&mut out_l[..n]], n);
                    if r.is_ok() {
                        out_r[..n].copy_from_slice(&out_l[..n]);
                    }
                    r
                }
                (1, _) => self.inner.as_dyn_mut().process(
                    &[&in_l[..n]],
                    &mut [&mut out_l[..n], &mut out_r[..n]],
                    n,
                ),
                (_, 1) => {
                    let r = self.inner.as_dyn_mut().process(
                        &[&in_l[..n], &in_r[..n]],
                        &mut [&mut out_l[..n]],
                        n,
                    );
                    if r.is_ok() {
                        out_r[..n].copy_from_slice(&out_l[..n]);
                    }
                    r
                }
                _ => self.inner.as_dyn_mut().process(
                    &[&in_l[..n], &in_r[..n]],
                    &mut [&mut out_l[..n], &mut out_r[..n]],
                    n,
                ),
            }
        } else {
            // Multi-channel AU/VST3 support (e.g. 4-in/4-out amp modelers or sidechain buses)
            let cap = self.extra_in_zeros.len().min(n);
            let mut ins: [&[f32]; 16] = [&[]; 16];
            let used_in = in_ch.min(16);
            for c in 0..used_in {
                ins[c] = match c {
                    0 => &in_l[..cap],
                    1 => &in_r[..cap],
                    _ => &self.extra_in_zeros[..cap],
                };
            }
            let used_out = out_ch.min(16);
            // Stack-allocated slice array — zero heap allocations on the real-time audio thread.
            let mut outs: [&mut [f32]; 16] = Default::default();
            outs[0] = &mut out_l[..cap];
            if used_out >= 2 {
                outs[1] = &mut out_r[..cap];
            }
            for (idx, sink) in self
                .extra_out_sinks
                .iter_mut()
                .take(used_out.saturating_sub(2))
                .enumerate()
            {
                outs[2 + idx] = &mut sink[..cap];
            }
            let r = self.inner.as_dyn_mut().process(&ins[..used_in], &mut outs[..used_out], cap);
            if r.is_ok() && used_out == 1 {
                out_r[..cap].copy_from_slice(&out_l[..cap]);
            }
            r
        };
        if res.is_err() {
            // Pass dry audio on transient plugin render error
            out_l[..n].copy_from_slice(&in_l[..n]);
            out_r[..n].copy_from_slice(&in_r[..n]);
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        let v = value.clamp(0.0, 1.0);
        if self.inner.as_dyn_mut().set_parameter(index, v).is_ok() {
            if let Some(p) = self.cached_params.get_mut(index) {
                p.value = v;
            }
        }
    }

    fn get_param(&self, index: usize) -> f32 {
        self.inner
            .as_dyn()
            .get_parameter(index)
            .unwrap_or_else(|_| self.cached_params.get(index).map(|p| p.value).unwrap_or(0.0))
    }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        let p = self.inner.as_dyn();
        self.cached_params
            .iter()
            .map(|d| {
                let mut cloned = d.clone();
                if let Ok(live) = p.get_parameter(d.index) {
                    cloned.value = live;
                }
                if let Some(disp) = p.format_parameter_value(d.index, cloned.value) {
                    cloned.display_value = Some(disp);
                }
                cloned
            })
            .collect()
    }

    fn format_param_value(&self, index: usize, value: f32) -> Option<String> {
        self.inner.as_dyn().format_parameter_value(index, value)
    }

    fn presets(&self) -> Vec<PluginPresetInfo> {
        let p = self.inner.as_dyn();
        let Ok(count) = p.preset_count() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count.min(256));
        for i in 0..count.min(256) {
            if let Ok(pr) = p.preset_info(i) {
                out.push(PluginPresetInfo {
                    index: pr.index,
                    name: pr.name,
                    preset_number: pr.preset_number,
                });
            }
        }
        out
    }

    fn load_preset(&mut self, preset_number: i32) -> Result<()> {
        self.inner
            .as_dyn_mut()
            .load_preset(preset_number)
            .map_err(|e| anyhow!("Preset load failed: {}", e))?;
        self.cached_params = Self::build_params(&self.inner, &self.plugin_name);
        Ok(())
    }

    fn get_state_b64(&self) -> Result<Option<String>> {
        let bytes = self
            .inner
            .as_dyn()
            .get_state()
            .map_err(|e| anyhow!("get_state failed: {}", e))?;
        if bytes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(base64::engine::general_purpose::STANDARD.encode(bytes)))
        }
    }

    fn set_state_b64(&mut self, b64: &str) -> Result<()> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
        self.inner
            .as_dyn_mut()
            .set_state(&bytes)
            .map_err(|e| anyhow!("set_state failed: {}", e))?;
        self.cached_params = Self::build_params(&self.inner, &self.plugin_name);
        Ok(())
    }

    fn supports_native_gui(&self) -> bool {
        match self.inner {
            #[cfg(target_vendor = "apple")]
            HostedInner::Au(_) => true,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            HostedInner::Vst3(_) => true,
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    fn has_open_native_gui(&self) -> bool {
        self.gui_open.load(Ordering::Relaxed)
    }

    fn gui_open_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.gui_open.clone())
    }

    fn ui_controller(&self) -> Option<Arc<dyn PluginUiController>> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(ref ctrl) = self.vst3_controller {
            return Some(ctrl.clone());
        }
        None
    }

    #[allow(unused_variables)]
    fn open_native_gui(&mut self, title: &str) -> Result<()> {
        match &mut self.inner {
            #[cfg(target_vendor = "apple")]
            HostedInner::Au(au_plugin) => {
                if let Some(ref gui) = *self.au_gui.lock() {
                    gui.show_window(Some(title))
                        .map_err(|e| anyhow!("show_window failed: {}", e))?;
                    self.gui_open.store(true, Ordering::Release);
                    return Ok(());
                }
                let gui_slot = self.au_gui.clone();
                let alive = self.alive.clone();
                let gui_open = self.gui_open.clone();
                let title_owned = title.to_string();
                au_plugin.create_gui(move |res| {
                    match res {
                        Ok(gui) => {
                            if !alive.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            let _ = gui.show_window(Some(&title_owned));
                            *gui_slot.lock() = Some(gui);
                            gui_open.store(true, Ordering::Release);
                            Ok(())
                        }
                        Err(e) => {
                            warn!("AU GUI creation failed: {}", e);
                            Err(e)
                        }
                    }
                });
                Ok(())
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            HostedInner::Vst3(vst3_plugin) => {
                let mut slot = self.vst3_gui.lock();
                if let Some(ref gui) = *slot {
                    gui.show_window(Some(title))
                        .map_err(|e| anyhow!("VST3 show_window failed: {}", e))?;
                    self.gui_open.store(true, Ordering::Release);
                    return Ok(());
                }
                let gui = vst3_plugin
                    .create_gui()
                    .map_err(|e| anyhow!("VST3 create_gui failed: {}", e))?;
                gui.show_window(Some(title))
                    .map_err(|e| anyhow!("VST3 show_window failed: {}", e))?;
                *slot = Some(gui);
                self.gui_open.store(true, Ordering::Release);
                Ok(())
            }
            #[allow(unreachable_patterns)]
            _ => Err(anyhow!("Native plugin GUI windows are only supported on macOS and Linux")),
        }
    }

    fn close_native_gui(&mut self) {
        self.gui_open.store(false, Ordering::Release);
        #[cfg(target_vendor = "apple")]
        {
            *self.au_gui.lock() = None;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            *self.vst3_gui.lock() = None;
        }
    }

    fn reset(&mut self) {
        let _ = self.inner.as_dyn_mut().reset();
    }
}

/// Manages plugin discovery (with out-of-process `rig-scan`) and instantiation.
pub struct PluginHost {
    catalog: Mutex<Vec<PluginDescriptor>>,
}

impl PluginHost {
    pub fn new(#[allow(unused_mut)] mut cached_external: Vec<PluginDescriptor>) -> Self {
        #[cfg(target_os = "linux")]
        for desc in &mut cached_external {
            if desc.format == PluginFormat::Vst3 {
                desc.has_gui = true;
            }
        }
        let mut all = builtin_catalog();
        all.extend(cached_external);
        Self {
            catalog: Mutex::new(all),
        }
    }

    pub fn catalog(&self) -> Vec<PluginDescriptor> {
        self.catalog.lock().clone()
    }

    /// Scans system AU and VST3 plugins in an isolated child process (`rig-scan`) when available.
    pub fn rescan(&self) -> Result<Vec<PluginDescriptor>> {
        let external = match Self::run_out_of_process_scan() {
            Ok(list) => list,
            Err(e) => {
                warn!("Out-of-process rig-scan unavailable ({}), falling back to in-process scan", e);
                scan_in_process()
            }
        };

        let mut all = builtin_catalog();
        all.extend(external.clone());
        *self.catalog.lock() = all;
        Ok(external)
    }

    fn run_out_of_process_scan() -> Result<Vec<PluginDescriptor>> {
        // Look for `rig-scan` sibling binary next to current executable.
        let exe = std::env::current_exe()?;
        let sibling = exe
            .parent()
            .ok_or_else(|| anyhow!("No executable parent dir"))?
            .join("rig-scan");
        if !sibling.exists() {
            return Err(anyhow!("rig-scan binary not found at {}", sibling.display()));
        }
        let output = Command::new(&sibling)
            .output()
            .with_context(|| format!("Failed to spawn {}", sibling.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!("rig-scan exited with {}: {}", output.status, stderr));
        }
        let list: Vec<PluginDescriptor> = serde_json::from_slice(&output.stdout)?;
        Ok(list)
    }

    /// Instantiate a built-in DSP block, AU plugin, or VST3 plugin ready for real-time audio.
    pub fn load_hosted_plugin(
        &self,
        uid: &str,
        sample_rate: f64,
        max_block_size: usize,
    ) -> Result<(PluginDescriptor, HostedPlugin)> {
        let desc = self
            .catalog
            .lock()
            .iter()
            .find(|d| d.uid == uid)
            .cloned()
            .ok_or_else(|| anyhow!("Plugin '{}' not found in catalog. Try rescanning plugins.", uid))?;

        let rack_info = to_rack_info(&desc);
        let inner = match desc.format {
            PluginFormat::Au => {
                #[cfg(target_vendor = "apple")]
                {
                    let scanner = rack::au::AudioUnitScanner::new()
                        .map_err(|e| anyhow!("AU scanner init failed: {}", e))?;
                    let mut plugin = scanner
                        .load(&rack_info)
                        .map_err(|e| anyhow!("Failed to load AU '{}': {}", desc.name, e))?;
                    plugin
                        .initialize(sample_rate, max_block_size.max(4096))
                        .map_err(|e| anyhow!("Failed to initialize AU '{}': {}", desc.name, e))?;
                    HostedInner::Au(plugin)
                }
                #[cfg(not(target_vendor = "apple"))]
                {
                    return Err(anyhow!("AudioUnit plugins are only supported on macOS"));
                }
            }
            PluginFormat::Vst3 => {
                let scanner = rack::vst3::Vst3Scanner::new()
                    .map_err(|e| anyhow!("VST3 scanner init failed: {}", e))?;
                let mut plugin = scanner
                    .load(&rack_info)
                    .map_err(|e| anyhow!("Failed to load VST3 '{}': {}", desc.name, e))?;
                plugin
                    .initialize(sample_rate, max_block_size.max(4096))
                    .map_err(|e| anyhow!("Failed to initialize VST3 '{}': {}", desc.name, e))?;
                HostedInner::Vst3(plugin)
            }
            PluginFormat::Builtin | PluginFormat::Lv2 => {
                return Err(anyhow!("Use load_processor for built-in DSP and LV2 blocks"));
            }
        };

        let (in_channels, out_channels) = match &inner {
            #[cfg(target_vendor = "apple")]
            HostedInner::Au(p) => (p.input_channels().max(1), p.output_channels().max(1)),
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            HostedInner::Vst3(p) => (p.input_channels().max(1), p.output_channels().max(1)),
        };
        let buf_cap = max_block_size.max(4096);
        let extra_in_zeros = if in_channels > 2 { vec![0.0_f32; buf_cap] } else { Vec::new() };
        let extra_out_sinks = (0..out_channels.saturating_sub(2).min(14))
            .map(|_| vec![0.0_f32; buf_cap])
            .collect();
        let cached_params = HostedPlugin::build_params(&inner, &desc.name);
        let alive = Arc::new(AtomicBool::new(true));
        let gui_open = Arc::new(AtomicBool::new(false));
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let vst3_gui = Arc::new(Mutex::new(None));
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let vst3_controller = match &inner {
            HostedInner::Vst3(p) => Some(Arc::new(Vst3UiController {
                handle: p.controller_handle(),
                gui: vst3_gui.clone(),
                alive: alive.clone(),
                gui_open: gui_open.clone(),
            })),
            #[allow(unreachable_patterns)]
            _ => None,
        };
        let hosted = HostedPlugin {
            #[cfg(target_vendor = "apple")]
            au_gui: Arc::new(Mutex::new(None)),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            vst3_gui,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            vst3_controller,
            alive,
            gui_open,
            in_channels,
            out_channels,
            extra_in_zeros,
            extra_out_sinks,
            plugin_name: desc.name.clone(),
            cached_params,
            inner,
        };

        Ok((desc, hosted))
    }

    pub fn load_processor(
        &self,
        uid: &str,
        sample_rate: f64,
        max_block_size: usize,
    ) -> Result<(PluginDescriptor, Box<dyn AudioProcessor>)> {
        // 1. Built-in DSP?
        if let Some(proc) = create_builtin(uid, sample_rate as f32) {
            let desc = builtin_catalog()
                .into_iter()
                .find(|d| d.uid == uid)
                .ok_or_else(|| anyhow!("Unknown built-in block {}", uid))?;
            return Ok((desc, proc));
        }

        // 2. LV2 plugin?
        if let Some(lv2_uri) = uid.strip_prefix("lv2:") {
            let desc = self
                .catalog
                .lock()
                .iter()
                .find(|d| d.uid == uid)
                .cloned()
                .unwrap_or_else(|| PluginDescriptor {
                    uid: uid.to_string(),
                    name: lv2_uri.to_string(),
                    manufacturer: "LV2".into(),
                    format: PluginFormat::Lv2,
                    category: PluginCategory::Other,
                    path: String::new(),
                    version: "LV2".into(),
                    is_instrument: false,
                    has_gui: false,
                    favorite: false,
                });
            let proc = crate::lv2::Lv2Processor::load(lv2_uri, sample_rate, max_block_size)?;
            return Ok((desc, Box::new(proc)));
        }

        // 3. External AU / VST3 from catalog
        let (desc, hosted) = self.load_hosted_plugin(uid, sample_rate, max_block_size)?;
        Ok((desc, Box::new(hosted)))
    }
}
