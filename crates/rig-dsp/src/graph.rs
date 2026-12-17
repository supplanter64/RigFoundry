use crate::biquad::{Biquad, BiquadMode, SmoothedBiquad};
use crate::spectrum::SPECTRUM_RING_SIZE;
use crate::tuner::TUNER_RING_SIZE;
use anyhow::Result;
use parking_lot::Mutex;
use rig_core::{
    GlobalEqConfig, InputConfig, IrPreviewInfo, MixConfig, OutputConfig, ParameterDescriptor,
    PluginPresetInfo, RoutingTopology, SlotStrip, TunerReading, DEFAULT_SLOTS, MAX_SLOTS, MIN_SLOTS,
};
use rtrb::Consumer;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Non-RT controller handle allowing native plugin GUI management and parameter sync without
/// acquiring the real-time audio `AudioProcessor` mutex (prevents audio `lock_skips` / dropouts).
pub trait PluginUiController: Send + Sync {
    fn open_gui(&self, title: &str) -> Result<()>;
    fn close_gui(&self);
    fn is_gui_open(&self) -> bool;
    /// Drain parameter edits pushed directly from a native plugin UI (`IComponentHandler::performEdit`).
    /// Returns `Some(edits)` when the plugin format supports push edits (zero IPC / zero audio lock).
    fn drain_ui_edits(&self) -> Option<Vec<(usize, f32)>>;
    /// Optional non-RT parameter query that does not lock the audio `process()` mutex.
    fn get_param_unlocked(&self, _index: usize) -> Option<f32> {
        None
    }
}

/// Format-agnostic stereo audio processor implemented by both built-in DSP and AU/VST3 plugins.
pub trait AudioProcessor: Send {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]);
    fn set_param(&mut self, index: usize, value: f32);
    fn get_param(&self, index: usize) -> f32;
    fn parameters(&self) -> Vec<ParameterDescriptor>;
    fn format_param_value(&self, _index: usize, _value: f32) -> Option<String> {
        None
    }
    fn set_file(&mut self, _path: &str) -> Result<()> {
        Ok(())
    }
    /// Optional compact stereo IR waveform & metadata preview for convolution reverb/cab UIs.
    fn ir_preview(&self) -> Option<IrPreviewInfo> {
        None
    }
    fn presets(&self) -> Vec<PluginPresetInfo> {
        Vec::new()
    }
    fn load_preset(&mut self, _preset_number: i32) -> Result<()> {
        Ok(())
    }
    fn get_state_b64(&self) -> Result<Option<String>> {
        Ok(None)
    }
    fn set_state_b64(&mut self, _b64: &str) -> Result<()> {
        Ok(())
    }
    fn supports_native_gui(&self) -> bool {
        false
    }
    fn has_open_native_gui(&self) -> bool {
        false
    }
    /// Lock-free flag indicating whether a native floating GUI window is currently open.
    fn gui_open_flag(&self) -> Option<Arc<AtomicBool>> {
        None
    }
    /// Optional separate UI/controller handle so GUI open/close and parameter sync never lock
    /// the real-time audio processor mutex.
    fn ui_controller(&self) -> Option<Arc<dyn PluginUiController>> {
        None
    }
    /// Optional non-RT tempo notification in BPM (30.0..=260.0) for tempo-synced effects.
    fn set_tempo(&mut self, _bpm: f32) {}
    /// Returns true when the processor supports Trails (spillover on bypass) and Trails is currently On.
    fn supports_trails(&self) -> bool {
        false
    }
    /// Notifies a trails-capable processor whether its host slot is currently bypassed (`true`) or active (`false`).
    fn set_bypassed(&mut self, _bypassed: bool) {}
    /// Must be called on the OS main thread (macOS AppKit).
    fn open_native_gui(&mut self, _title: &str) -> Result<()> {
        anyhow::bail!("This block does not have a native plugin GUI")
    }
    /// Must be called on the OS main thread (macOS AppKit).
    fn close_native_gui(&mut self) {}
    fn reset(&mut self);
}

pub type SharedProcessor = Arc<Mutex<Box<dyn AudioProcessor>>>;

/// Role of a slot inside the signal chain graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRole {
    Normal,
    Split,
    Mix,
}

impl SlotRole {
    pub fn from_uid(uid: &str) -> Self {
        match uid {
            "builtin:split" => Self::Split,
            "builtin:mix" => Self::Mix,
            _ => Self::Normal,
        }
    }
}

/// Commands pushed from the control thread to the real-time audio thread over a lock-free ring buffer.
pub enum DspCommand {
    SetSlotProcessor {
        slot: usize,
        processor: Option<SharedProcessor>,
        role: SlotRole,
        lane: u8,
        enabled: bool,
        strip: SlotStrip,
        /// Initial routing/mixer parameters cached lock-free for Split/Mix roles.
        routing_params: [f32; 5],
    },
    SetSlotEnabled {
        slot: usize,
        enabled: bool,
    },
    SetSlotLane {
        slot: usize,
        lane: u8,
    },
    SetSlotCount(usize),
    SetSlotParam {
        slot: usize,
        param_index: usize,
        value: f32,
    },
    SetSlotStrip {
        slot: usize,
        strip: SlotStrip,
    },
    SetRouting(RoutingTopology),
    SetInput(InputConfig),
    SetMix(MixConfig),
    SetOutput(OutputConfig),
    SetGlobalEq(GlobalEqConfig),
    SetTempo(f32),
    SetTunerActive(bool),
    SetTunerMute(bool),
    SwapSlots(usize, usize),
    /// Smoothly ramp live output down to silence before swapping rig slots (raised-cosine S-curve).
    BeginRigFadeOut { duration_ms: u32 },
    /// Smoothly ramp newly loaded rig output up to unity after swapping rig slots (raised-cosine S-curve).
    BeginRigFadeIn { duration_ms: u32 },
    ResetAll,
}

/// Lock-free atomic telemetry updated on the audio thread and polled by the UI server at ~30 fps.
pub struct SharedTelemetry {
    in_rms: AtomicU32,
    in_peak: AtomicU32,
    out_rms: AtomicU32,
    out_peak: AtomicU32,
    in_l_rms: AtomicU32,
    in_r_rms: AtomicU32,
    in_l_peak: AtomicU32,
    in_r_peak: AtomicU32,
    out_l_rms: AtomicU32,
    out_r_rms: AtomicU32,
    out_l_peak: AtomicU32,
    out_r_peak: AtomicU32,
    gate_open: AtomicBool,
    cpu_pct: AtomicU32,
    xruns: AtomicU64,
    dsp_overruns: AtomicU64,
    lock_skips: AtomicU64,
    ring_underruns: AtomicU64,
    tuner: Mutex<TunerReading>,
    tuner_enabled: AtomicBool,
    tuner_write_pos: AtomicUsize,
    tuner_ring: Box<[AtomicU32]>,
    spectrum_enabled: AtomicBool,
    spectrum_write_pos: AtomicUsize,
    spectrum_ring: Box<[AtomicU32]>,
    slot_cpu_enabled: AtomicBool,
    meters_enabled: AtomicBool,
    slot_cpu_pct: Box<[AtomicU32]>,
    slot_in_rms: Box<[AtomicU32]>,
    slot_in_peak: Box<[AtomicU32]>,
    slot_out_rms: Box<[AtomicU32]>,
    slot_out_peak: Box<[AtomicU32]>,
}

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub in_rms_db: f32,
    pub in_peak_db: f32,
    pub out_rms_db: f32,
    pub out_peak_db: f32,
    pub in_l_rms_db: f32,
    pub in_r_rms_db: f32,
    pub in_l_peak_db: f32,
    pub in_r_peak_db: f32,
    pub out_l_rms_db: f32,
    pub out_r_rms_db: f32,
    pub out_l_peak_db: f32,
    pub out_r_peak_db: f32,
    pub gate_open: bool,
    pub cpu_percent: f32,
    pub xruns: u64,
    pub dsp_overruns: u64,
    pub lock_skips: u64,
    pub ring_underruns: u64,
    pub tuner: TunerReading,
}

impl Default for SharedTelemetry {
    fn default() -> Self {
        let mut ring = Vec::with_capacity(SPECTRUM_RING_SIZE);
        for _ in 0..SPECTRUM_RING_SIZE {
            ring.push(AtomicU32::new(0));
        }
        let mut tuner_ring = Vec::with_capacity(TUNER_RING_SIZE);
        for _ in 0..TUNER_RING_SIZE {
            tuner_ring.push(AtomicU32::new(0));
        }
        let mut slot_cpu = Vec::with_capacity(MAX_SLOTS);
        let mut slot_in_rms = Vec::with_capacity(MAX_SLOTS);
        let mut slot_in_peak = Vec::with_capacity(MAX_SLOTS);
        let mut slot_out_rms = Vec::with_capacity(MAX_SLOTS);
        let mut slot_out_peak = Vec::with_capacity(MAX_SLOTS);
        for _ in 0..MAX_SLOTS {
            slot_cpu.push(AtomicU32::new(0.0_f32.to_bits()));
            slot_in_rms.push(AtomicU32::new((-96.0_f32).to_bits()));
            slot_in_peak.push(AtomicU32::new((-96.0_f32).to_bits()));
            slot_out_rms.push(AtomicU32::new((-96.0_f32).to_bits()));
            slot_out_peak.push(AtomicU32::new((-96.0_f32).to_bits()));
        }
        Self {
            in_rms: AtomicU32::new((-96.0_f32).to_bits()),
            in_peak: AtomicU32::new((-96.0_f32).to_bits()),
            out_rms: AtomicU32::new((-96.0_f32).to_bits()),
            out_peak: AtomicU32::new((-96.0_f32).to_bits()),
            in_l_rms: AtomicU32::new((-96.0_f32).to_bits()),
            in_r_rms: AtomicU32::new((-96.0_f32).to_bits()),
            in_l_peak: AtomicU32::new((-96.0_f32).to_bits()),
            in_r_peak: AtomicU32::new((-96.0_f32).to_bits()),
            out_l_rms: AtomicU32::new((-96.0_f32).to_bits()),
            out_r_rms: AtomicU32::new((-96.0_f32).to_bits()),
            out_l_peak: AtomicU32::new((-96.0_f32).to_bits()),
            out_r_peak: AtomicU32::new((-96.0_f32).to_bits()),
            gate_open: AtomicBool::new(false),
            cpu_pct: AtomicU32::new(0.0_f32.to_bits()),
            xruns: AtomicU64::new(0),
            dsp_overruns: AtomicU64::new(0),
            lock_skips: AtomicU64::new(0),
            ring_underruns: AtomicU64::new(0),
            tuner: Mutex::new(TunerReading::default()),
            tuner_enabled: AtomicBool::new(false),
            tuner_write_pos: AtomicUsize::new(0),
            tuner_ring: tuner_ring.into_boxed_slice(),
            spectrum_enabled: AtomicBool::new(false),
            spectrum_write_pos: AtomicUsize::new(0),
            spectrum_ring: ring.into_boxed_slice(),
            slot_cpu_enabled: AtomicBool::new(false),
            meters_enabled: AtomicBool::new(true),
            slot_cpu_pct: slot_cpu.into_boxed_slice(),
            slot_in_rms: slot_in_rms.into_boxed_slice(),
            slot_in_peak: slot_in_peak.into_boxed_slice(),
            slot_out_rms: slot_out_rms.into_boxed_slice(),
            slot_out_peak: slot_out_peak.into_boxed_slice(),
        }
    }
}

impl SharedTelemetry {
    pub fn set_tuner_enabled(&self, enabled: bool) {
        self.tuner_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_tuner_enabled(&self) -> bool {
        self.tuner_enabled.load(Ordering::Relaxed)
    }

    /// Lock-free atomic push of clean pre-gate, pre-FX dry mono samples for off-thread tuner pitch analysis.
    #[inline]
    fn push_tuner_sample(&self, sample: f32) {
        let mask = TUNER_RING_SIZE - 1;
        let pos = self.tuner_write_pos.load(Ordering::Relaxed);
        self.tuner_ring[pos & mask].store(sample.to_bits(), Ordering::Relaxed);
        self.tuner_write_pos.store(pos.wrapping_add(1), Ordering::Release);
    }

    /// Copy the latest `dst.len()` clean dry mono input samples into `dst` (oldest -> newest).
    pub fn copy_latest_tuner_samples(&self, dst: &mut [f32]) {
        let mask = TUNER_RING_SIZE - 1;
        let end = self.tuner_write_pos.load(Ordering::Acquire);
        let len = dst.len().min(TUNER_RING_SIZE);
        let start = end.wrapping_sub(len);
        for (i, slot) in dst.iter_mut().take(len).enumerate() {
            let bits = self.tuner_ring[start.wrapping_add(i) & mask].load(Ordering::Relaxed);
            *slot = f32::from_bits(bits);
        }
    }

    pub fn set_spectrum_enabled(&self, enabled: bool) {
        self.spectrum_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_spectrum_enabled(&self) -> bool {
        self.spectrum_enabled.load(Ordering::Relaxed)
    }

    pub fn set_slot_cpu_enabled(&self, enabled: bool) {
        self.slot_cpu_enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            for cell in self.slot_cpu_pct.iter() {
                cell.store(0.0_f32.to_bits(), Ordering::Relaxed);
            }
        }
    }

    pub fn is_slot_cpu_enabled(&self) -> bool {
        self.slot_cpu_enabled.load(Ordering::Relaxed)
    }

    pub fn set_meters_enabled(&self, enabled: bool) {
        self.meters_enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            let silence = (-96.0_f32).to_bits();
            for cell in [
                &self.in_rms,
                &self.in_peak,
                &self.out_rms,
                &self.out_peak,
                &self.in_l_rms,
                &self.in_r_rms,
                &self.in_l_peak,
                &self.in_r_peak,
                &self.out_l_rms,
                &self.out_r_rms,
                &self.out_l_peak,
                &self.out_r_peak,
            ] {
                cell.store(silence, Ordering::Relaxed);
            }
            for i in 0..self.slot_in_rms.len() {
                self.slot_in_rms[i].store(silence, Ordering::Relaxed);
                self.slot_in_peak[i].store(silence, Ordering::Relaxed);
                self.slot_out_rms[i].store(silence, Ordering::Relaxed);
                self.slot_out_peak[i].store(silence, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub fn is_meters_enabled(&self) -> bool {
        self.meters_enabled.load(Ordering::Relaxed)
    }

    #[inline]
    fn store_cpu_only(&self, gate_open: bool, cpu: f32) {
        self.gate_open.store(gate_open, Ordering::Relaxed);
        let prev = f32::from_bits(self.cpu_pct.load(Ordering::Relaxed));
        let smooth = prev * 0.85 + cpu * 0.15;
        self.cpu_pct.store(smooth.to_bits(), Ordering::Relaxed);
    }

    #[inline]
    fn store_slot_cpu(&self, slot: usize, cpu_pct: f32) {
        if let Some(cell) = self.slot_cpu_pct.get(slot) {
            let prev = f32::from_bits(cell.load(Ordering::Relaxed));
            let smooth = prev * 0.85 + cpu_pct * 0.15;
            cell.store(smooth.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn slot_cpu_snapshot(&self, count: usize) -> Vec<f32> {
        let len = count.min(self.slot_cpu_pct.len());
        (0..len)
            .map(|i| f32::from_bits(self.slot_cpu_pct[i].load(Ordering::Relaxed)))
            .collect()
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn store_slot_meters(
        &self,
        slot: usize,
        in_rms: f32,
        in_peak: f32,
        out_rms: f32,
        out_peak: f32,
        attack_alpha: f32,
        release_alpha: f32,
        decay_db: f32,
    ) {
        if slot < self.slot_in_rms.len() {
            Self::store_rms_smooth(&self.slot_in_rms[slot], in_rms, attack_alpha, release_alpha);
            Self::store_peak_decay(&self.slot_in_peak[slot], in_peak, decay_db);
            Self::store_rms_smooth(&self.slot_out_rms[slot], out_rms, attack_alpha, release_alpha);
            Self::store_peak_decay(&self.slot_out_peak[slot], out_peak, decay_db);
        }
    }

    pub fn slot_meters_snapshot(&self, count: usize) -> Vec<rig_core::SlotMeterLevel> {
        let len = count.min(self.slot_in_rms.len());
        let round1 = |v: f32| (v * 10.0).round() * 0.1;
        (0..len)
            .map(|i| rig_core::SlotMeterLevel {
                in_rms_db: round1(f32::from_bits(self.slot_in_rms[i].load(Ordering::Relaxed))),
                in_peak_db: round1(f32::from_bits(self.slot_in_peak[i].load(Ordering::Relaxed))),
                out_rms_db: round1(f32::from_bits(self.slot_out_rms[i].load(Ordering::Relaxed))),
                out_peak_db: round1(f32::from_bits(self.slot_out_peak[i].load(Ordering::Relaxed))),
            })
            .collect()
    }

    #[inline]
    fn push_spectrum_block(&self, out_l: &[f32], out_r: &[f32], n: usize) {
        let mask = SPECTRUM_RING_SIZE - 1;
        let mut pos = self.spectrum_write_pos.load(Ordering::Relaxed);
        for i in 0..n {
            let mono = (out_l[i] + out_r[i]) * 0.5;
            self.spectrum_ring[pos & mask].store(mono.to_bits(), Ordering::Relaxed);
            pos = pos.wrapping_add(1);
        }
        self.spectrum_write_pos.store(pos, Ordering::Release);
    }

    /// Copy the latest `dst.len()` mono output samples into `dst` (oldest -> newest).
    pub fn copy_latest_spectrum_samples(&self, dst: &mut [f32]) {
        let mask = SPECTRUM_RING_SIZE - 1;
        let end = self.spectrum_write_pos.load(Ordering::Acquire);
        let len = dst.len().min(SPECTRUM_RING_SIZE);
        let start = end.wrapping_sub(len);
        for (i, slot) in dst.iter_mut().take(len).enumerate() {
            let bits = self.spectrum_ring[start.wrapping_add(i) & mask].load(Ordering::Relaxed);
            *slot = f32::from_bits(bits);
        }
    }
    pub fn snapshot(&self) -> TelemetrySnapshot {
        TelemetrySnapshot {
            in_rms_db: f32::from_bits(self.in_rms.load(Ordering::Relaxed)),
            in_peak_db: f32::from_bits(self.in_peak.load(Ordering::Relaxed)),
            out_rms_db: f32::from_bits(self.out_rms.load(Ordering::Relaxed)),
            out_peak_db: f32::from_bits(self.out_peak.load(Ordering::Relaxed)),
            in_l_rms_db: f32::from_bits(self.in_l_rms.load(Ordering::Relaxed)),
            in_r_rms_db: f32::from_bits(self.in_r_rms.load(Ordering::Relaxed)),
            in_l_peak_db: f32::from_bits(self.in_l_peak.load(Ordering::Relaxed)),
            in_r_peak_db: f32::from_bits(self.in_r_peak.load(Ordering::Relaxed)),
            out_l_rms_db: f32::from_bits(self.out_l_rms.load(Ordering::Relaxed)),
            out_r_rms_db: f32::from_bits(self.out_r_rms.load(Ordering::Relaxed)),
            out_l_peak_db: f32::from_bits(self.out_l_peak.load(Ordering::Relaxed)),
            out_r_peak_db: f32::from_bits(self.out_r_peak.load(Ordering::Relaxed)),
            gate_open: self.gate_open.load(Ordering::Relaxed),
            cpu_percent: f32::from_bits(self.cpu_pct.load(Ordering::Relaxed)),
            xruns: self.xruns.load(Ordering::Relaxed),
            dsp_overruns: self.dsp_overruns.load(Ordering::Relaxed),
            lock_skips: self.lock_skips.load(Ordering::Relaxed),
            ring_underruns: self.ring_underruns.load(Ordering::Relaxed),
            tuner: self.tuner.lock().clone(),
        }
    }

    #[inline]
    fn store_peak_decay(cell: &AtomicU32, db: f32, decay_db: f32) {
        let prev = f32::from_bits(cell.load(Ordering::Relaxed));
        let next = db.max((prev - decay_db).max(-96.0));
        cell.store(next.to_bits(), Ordering::Relaxed);
    }

    #[inline]
    fn store_rms_smooth(cell: &AtomicU32, db: f32, attack_alpha: f32, release_alpha: f32) {
        let prev = f32::from_bits(cell.load(Ordering::Relaxed));
        let alpha = if db > prev { attack_alpha } else { release_alpha };
        let next = prev + (db - prev) * alpha;
        cell.store(next.to_bits(), Ordering::Relaxed);
    }

    #[allow(clippy::too_many_arguments)]
    fn store_meters(
        &self,
        in_l_rms: f32,
        in_r_rms: f32,
        in_l_peak: f32,
        in_r_peak: f32,
        out_l_rms: f32,
        out_r_rms: f32,
        out_l_peak: f32,
        out_r_peak: f32,
        gate_open: bool,
        cpu: f32,
        attack_alpha: f32,
        release_alpha: f32,
        decay_db: f32,
    ) {
        let in_rms = in_l_rms.max(in_r_rms);
        let in_peak = in_l_peak.max(in_r_peak);
        let out_rms = out_l_rms.max(out_r_rms);
        let out_peak = out_l_peak.max(out_r_peak);

        Self::store_rms_smooth(&self.in_rms, in_rms, attack_alpha, release_alpha);
        Self::store_rms_smooth(&self.in_l_rms, in_l_rms, attack_alpha, release_alpha);
        Self::store_rms_smooth(&self.in_r_rms, in_r_rms, attack_alpha, release_alpha);
        Self::store_peak_decay(&self.in_peak, in_peak, decay_db);
        Self::store_peak_decay(&self.in_l_peak, in_l_peak, decay_db);
        Self::store_peak_decay(&self.in_r_peak, in_r_peak, decay_db);

        Self::store_rms_smooth(&self.out_rms, out_rms, attack_alpha, release_alpha);
        Self::store_rms_smooth(&self.out_l_rms, out_l_rms, attack_alpha, release_alpha);
        Self::store_rms_smooth(&self.out_r_rms, out_r_rms, attack_alpha, release_alpha);
        Self::store_peak_decay(&self.out_peak, out_peak, decay_db);
        Self::store_peak_decay(&self.out_l_peak, out_l_peak, decay_db);
        Self::store_peak_decay(&self.out_r_peak, out_r_peak, decay_db);

        self.gate_open.store(gate_open, Ordering::Relaxed);
        let prev = f32::from_bits(self.cpu_pct.load(Ordering::Relaxed));
        let smooth = prev * 0.85 + cpu * 0.15;
        self.cpu_pct.store(smooth.to_bits(), Ordering::Relaxed);
    }

    pub fn record_xrun(&self) {
        self.xruns.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_dsp_overrun(&self) {
        self.dsp_overruns.fetch_add(1, Ordering::Relaxed);
        self.xruns.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_lock_skip(&self) {
        self.lock_skips.fetch_add(1, Ordering::Relaxed);
        self.xruns.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_ring_underrun(&self) {
        self.ring_underruns.fetch_add(1, Ordering::Relaxed);
        self.xruns.fetch_add(1, Ordering::Relaxed);
    }

    pub fn reset_xruns(&self) {
        self.xruns.store(0, Ordering::Relaxed);
        self.dsp_overruns.store(0, Ordering::Relaxed);
        self.lock_skips.store(0, Ordering::Relaxed);
        self.ring_underruns.store(0, Ordering::Relaxed);
    }
}

struct SlotRuntime {
    processor: Option<SharedProcessor>,
    role: SlotRole,
    lane: u8,
    enabled: bool,
    /// Smoothed bypass crossfade factor (0.0 = bypassed, 1.0 = active).
    bypass_mix: f32,
    strip: SlotStrip,
    /// Cached params for lock-free Split / Mix execution on the RT thread.
    routing_params: [f32; 5],
    /// Crossover LP/HP filters used when role == SlotRole::Split in Crossover mode.
    xover_lp_l: Biquad,
    xover_lp_r: Biquad,
    xover_hp_l: Biquad,
    xover_hp_r: Biquad,
    hp_l: Biquad,
    hp_r: Biquad,
    lp_l: Biquad,
    lp_r: Biquad,
    mid_l: Biquad,
    mid_r: Biquad,
}

impl SlotRuntime {
    fn new(sr: f32) -> Self {
        let mut s = Self {
            processor: None,
            role: SlotRole::Normal,
            lane: 0,
            enabled: false,
            bypass_mix: 0.0,
            strip: SlotStrip::default(),
            routing_params: [0.0, 0.5, 0.082, 0.5, 0.0],
            xover_lp_l: Biquad::default(),
            xover_lp_r: Biquad::default(),
            xover_hp_l: Biquad::default(),
            xover_hp_r: Biquad::default(),
            hp_l: Biquad::default(),
            hp_r: Biquad::default(),
            lp_l: Biquad::default(),
            lp_r: Biquad::default(),
            mid_l: Biquad::default(),
            mid_r: Biquad::default(),
        };
        s.update_strip_eq(sr);
        s.update_xover(sr);
        s
    }

    fn update_xover(&mut self, sr: f32) {
        let freq = 80.0 + self.routing_params[2].clamp(0.0, 1.0) * 3920.0;
        self.xover_lp_l.set_params(BiquadMode::HighCut, sr, freq, 0.707, 0.0);
        self.xover_lp_r.set_params(BiquadMode::HighCut, sr, freq, 0.707, 0.0);
        self.xover_hp_l.set_params(BiquadMode::LowCut, sr, freq, 0.707, 0.0);
        self.xover_hp_r.set_params(BiquadMode::LowCut, sr, freq, 0.707, 0.0);
    }

    fn update_strip_eq(&mut self, sr: f32) {
        self.hp_l.set_params(BiquadMode::LowCut, sr, self.strip.low_cut_hz, 0.707, 0.0);
        self.hp_r.set_params(BiquadMode::LowCut, sr, self.strip.low_cut_hz, 0.707, 0.0);
        self.lp_l.set_params(BiquadMode::HighCut, sr, self.strip.high_cut_hz, 0.707, 0.0);
        self.lp_r.set_params(BiquadMode::HighCut, sr, self.strip.high_cut_hz, 0.707, 0.0);
        self.mid_l.set_params(BiquadMode::Peak, sr, self.strip.mid_freq_hz, self.strip.mid_q, self.strip.mid_gain_db);
        self.mid_r.set_params(BiquadMode::Peak, sr, self.strip.mid_freq_hz, self.strip.mid_q, self.strip.mid_gain_db);
    }
}

/// Real-time audio processing graph (owns pre-allocated scratch buffers; zero heap allocs in `process`).
pub struct DspGraph {
    sample_rate: f32,
    max_block: usize,
    routing: RoutingTopology,
    input_cfg: InputConfig,
    mix_cfg: MixConfig,
    output_cfg: OutputConfig,
    tempo_bpm: f32,
    global_eq_cfg: GlobalEqConfig,
    global_eq_l: [SmoothedBiquad; 4],
    global_eq_r: [SmoothedBiquad; 4],
    global_eq_wet_mix: f32,
    global_eq_master_smooth: f32,
    slots: Vec<SlotRuntime>,
    active_slots: usize,
    // Pre-allocated scratch buffers
    a_l: Vec<f32>,
    a_r: Vec<f32>,
    b_l: Vec<f32>,
    b_r: Vec<f32>,
    wet_l: Vec<f32>,
    wet_r: Vec<f32>,
    slot_in_l: Vec<f32>,
    slot_in_r: Vec<f32>,
    // Gate envelope
    gate_env: f32,
    gate_gain: f32,
    // Tuner (lock-free pre-FX ring tap + optional click-free mute ramp)
    tuner_active: bool,
    tuner_mute: bool,
    tuner_mute_gain: f32,
    // Smooth click-free rig-switch crossfade envelope (1.0 steady state, 0.0 during swap)
    rig_xfade_gain: f32,
    rig_xfade_start: f32,
    rig_xfade_target: f32,
    rig_xfade_pos: usize,
    rig_xfade_len: usize,
    // Cached meter ballistics (recomputed only if block size `n` changes — zero exp() per block)
    meter_cached_n: usize,
    meter_decay_db: f32,
    meter_atk_alpha: f32,
    meter_rel_alpha: f32,
    // Lock-free command channel & telemetry
    cmd_rx: Consumer<DspCommand>,
    telemetry: Arc<SharedTelemetry>,
}

impl DspGraph {
    pub fn new(
        sample_rate: f32,
        max_block: usize,
        cmd_rx: Consumer<DspCommand>,
        telemetry: Arc<SharedTelemetry>,
    ) -> Self {
        let cap = max_block.max(2048);
        let slots = (0..MAX_SLOTS).map(|_| SlotRuntime::new(sample_rate)).collect();
        let mut g = Self {
            sample_rate,
            max_block: cap,
            routing: RoutingTopology::Straight,
            input_cfg: InputConfig::default(),
            mix_cfg: MixConfig::default(),
            output_cfg: OutputConfig::default(),
            tempo_bpm: 120.0,
            global_eq_cfg: GlobalEqConfig::default(),
            global_eq_l: [SmoothedBiquad::default(); 4],
            global_eq_r: [SmoothedBiquad::default(); 4],
            global_eq_wet_mix: 0.0,
            global_eq_master_smooth: 1.0,
            slots,
            active_slots: DEFAULT_SLOTS,
            a_l: vec![0.0; cap],
            a_r: vec![0.0; cap],
            b_l: vec![0.0; cap],
            b_r: vec![0.0; cap],
            wet_l: vec![0.0; cap],
            wet_r: vec![0.0; cap],
            slot_in_l: vec![0.0; cap],
            slot_in_r: vec![0.0; cap],
            gate_env: 0.0,
            gate_gain: 1.0,
            tuner_active: false,
            tuner_mute: false,
            tuner_mute_gain: 1.0,
            rig_xfade_gain: 1.0,
            rig_xfade_start: 1.0,
            rig_xfade_target: 1.0,
            rig_xfade_pos: 0,
            rig_xfade_len: 0,
            meter_cached_n: 0,
            meter_decay_db: 0.25,
            meter_atk_alpha: 0.5,
            meter_rel_alpha: 0.05,
            cmd_rx,
            telemetry,
        };
        g.update_global_eq(true);
        g
    }

    fn update_global_eq(&mut self, snap: bool) {
        for (i, band) in self.global_eq_cfg.bands.iter().enumerate() {
            let mode = BiquadMode::from_str(&band.mode);
            if band.enabled {
                if snap {
                    self.global_eq_l[i].snap_params(mode, self.sample_rate, band.freq_hz, band.q, band.gain_db);
                    self.global_eq_r[i].snap_params(mode, self.sample_rate, band.freq_hz, band.q, band.gain_db);
                } else {
                    self.global_eq_l[i].set_target_params(mode, self.sample_rate, band.freq_hz, band.q, band.gain_db);
                    self.global_eq_r[i].set_target_params(mode, self.sample_rate, band.freq_hz, band.q, band.gain_db);
                }
            } else if snap {
                self.global_eq_l[i].snap_bypass();
                self.global_eq_r[i].snap_bypass();
            } else {
                self.global_eq_l[i].set_target_bypass();
                self.global_eq_r[i].set_target_bypass();
            }
        }
        if snap {
            self.global_eq_wet_mix = if self.global_eq_cfg.enabled { 1.0 } else { 0.0 };
            self.global_eq_master_smooth = 10.0_f32.powf(self.global_eq_cfg.master_gain_db / 20.0);
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.pop() {
            match cmd {
                DspCommand::SetSlotProcessor { slot, processor, role, lane, enabled, strip, routing_params } => {
                    if let Some(s) = self.slots.get_mut(slot) {
                        if let Some(ref p) = processor {
                            if let Some(mut guard) = p.try_lock() {
                                guard.set_tempo(self.tempo_bpm);
                            }
                        }
                        s.processor = processor;
                        s.role = role;
                        s.lane = lane;
                        s.enabled = enabled;
                        s.bypass_mix = if enabled { 1.0 } else { 0.0 };
                        s.strip = strip;
                        s.routing_params = routing_params;
                        s.update_strip_eq(self.sample_rate);
                        s.update_xover(self.sample_rate);
                    }
                }
                DspCommand::SetSlotEnabled { slot, enabled } => {
                    if let Some(s) = self.slots.get_mut(slot) {
                        s.enabled = enabled;
                    }
                }
                DspCommand::SetSlotLane { slot, lane } => {
                    if let Some(s) = self.slots.get_mut(slot) {
                        s.lane = lane;
                    }
                }
                DspCommand::SetSlotCount(count) => {
                    self.active_slots = count.clamp(MIN_SLOTS, MAX_SLOTS);
                    // Atomically detach any slots beyond the new active slot count so deleted plugins
                    // can never linger in the DSP graph or hold audio references.
                    for s in self.slots.iter_mut().skip(self.active_slots) {
                        s.processor = None;
                        s.role = SlotRole::Normal;
                        s.lane = 0;
                        s.enabled = false;
                        s.bypass_mix = 0.0;
                    }
                }
                DspCommand::SetSlotParam { slot, param_index, value } => {
                    if let Some(s) = self.slots.get_mut(slot) {
                        if param_index < s.routing_params.len() {
                            s.routing_params[param_index] = value.clamp(0.0, 1.0);
                            if s.role == SlotRole::Split && param_index == 2 {
                                s.update_xover(self.sample_rate);
                            }
                        }
                        if let Some(ref p) = s.processor {
                            if let Some(mut guard) = p.try_lock() {
                                guard.set_param(param_index, value);
                            }
                        }
                    }
                }
                DspCommand::SetSlotStrip { slot, strip } => {
                    if let Some(s) = self.slots.get_mut(slot) {
                        s.strip = strip;
                        s.update_strip_eq(self.sample_rate);
                    }
                }
                DspCommand::SetRouting(r) => self.routing = r,
                DspCommand::SetInput(c) => self.input_cfg = c,
                DspCommand::SetMix(c) => self.mix_cfg = c,
                DspCommand::SetOutput(c) => self.output_cfg = c,
                DspCommand::SetGlobalEq(eq) => {
                    self.global_eq_cfg = eq;
                    self.update_global_eq(false);
                }
                DspCommand::SetTempo(bpm) => {
                    self.tempo_bpm = bpm.clamp(30.0, 260.0);
                    for s in &mut self.slots {
                        if let Some(ref p) = s.processor {
                            if let Some(mut guard) = p.try_lock() {
                                guard.set_tempo(self.tempo_bpm);
                            }
                        }
                    }
                }
                DspCommand::SetTunerActive(active) => self.tuner_active = active,
                DspCommand::SetTunerMute(mute) => self.tuner_mute = mute,
                DspCommand::SwapSlots(a, b) => {
                    if a < self.slots.len() && b < self.slots.len() {
                        self.slots.swap(a, b);
                    }
                }
                DspCommand::BeginRigFadeOut { duration_ms } => {
                    let len = ((duration_ms.clamp(2, 100) as f32 * 0.001) * self.sample_rate)
                        .round()
                        .max(1.0) as usize;
                    self.rig_xfade_start = self.rig_xfade_gain;
                    self.rig_xfade_target = 0.0;
                    self.rig_xfade_pos = 0;
                    self.rig_xfade_len = len;
                }
                DspCommand::BeginRigFadeIn { duration_ms } => {
                    let len = ((duration_ms.clamp(2, 100) as f32 * 0.001) * self.sample_rate)
                        .round()
                        .max(1.0) as usize;
                    self.rig_xfade_gain = 0.0;
                    self.rig_xfade_start = 0.0;
                    self.rig_xfade_target = 1.0;
                    self.rig_xfade_pos = 0;
                    self.rig_xfade_len = len;
                }
                DspCommand::ResetAll => {
                    for s in &mut self.slots {
                        if let Some(ref p) = s.processor {
                            if let Some(mut guard) = p.try_lock() {
                                guard.reset();
                            }
                        }
                    }
                }
            }
        }
    }

    fn process_slot(&mut self, slot_idx: usize, buf_l: &mut [f32], buf_r: &mut [f32], n: usize) {
        let s = &mut self.slots[slot_idx];
        let Some(ref proc_arc) = s.processor else {
            return;
        };

        // Wait-free try_lock: check whether this processor handles its own Trails spillover on bypass.
        let mut trails_active = false;
        let mut processed = false;
        let target_raw = if s.enabled { 1.0_f32 } else { 0.0_f32 };

        let in_gain = if s.strip.input_gain_db.abs() > 1e-3 {
            10.0_f32.powf(s.strip.input_gain_db.clamp(-18.0, 18.0) / 20.0)
        } else {
            1.0
        };
        let use_in_buf = (in_gain - 1.0).abs() > 1e-5;
        if use_in_buf {
            for i in 0..n {
                self.slot_in_l[i] = buf_l[i] * in_gain;
                self.slot_in_r[i] = buf_r[i] * in_gain;
            }
        }
        let proc_in_l: &[f32] = if use_in_buf { &self.slot_in_l[..n] } else { &buf_l[..n] };
        let proc_in_r: &[f32] = if use_in_buf { &self.slot_in_r[..n] } else { &buf_r[..n] };

        if let Some(mut guard) = proc_arc.try_lock() {
            trails_active = guard.supports_trails();
            if trails_active {
                guard.set_bypassed(!s.enabled);
                guard.process(proc_in_l, proc_in_r, &mut self.wet_l[..n], &mut self.wet_r[..n]);
                processed = true;
            } else {
                guard.set_bypassed(false);
                if target_raw == 0.0 && s.bypass_mix < 1e-4 {
                    s.bypass_mix = 0.0;
                    return;
                }
                guard.process(proc_in_l, proc_in_r, &mut self.wet_l[..n], &mut self.wet_r[..n]);
                processed = true;
            }
        } else if target_raw == 0.0 && s.bypass_mix < 1e-4 {
            s.bypass_mix = 0.0;
            return;
        }

        // When Trails is active, keep bypass_mix at 1.0 so the processor's dry passthrough + decaying
        // wet tail ring out naturally; otherwise crossfade smoothly over 5 ms to true bypass.
        let target = if trails_active { 1.0_f32 } else { target_raw };
        let ramp_step = 1.0 / (0.005 * self.sample_rate).max(1.0);

        if !processed {
            self.telemetry.record_lock_skip();
            // Even if plugin lock was momentarily contended, keep advancing bypass ramp toward target.
            if target == 0.0 {
                s.bypass_mix = (s.bypass_mix - ramp_step * n as f32).max(0.0);
            }
            return;
        }

        let strip_mix = s.strip.mix.clamp(0.0, 1.0);
        let trim = 10.0_f32.powf(s.strip.level_db / 20.0);
        let pol_l = if s.strip.phase_l { -1.0_f32 } else { 1.0_f32 };
        let pol_r = if s.strip.phase_r { -1.0_f32 } else { 1.0_f32 };
        let eq_on = s.strip.eq_enabled;
        let hp_on = eq_on && s.strip.low_cut_hz > 20.5;
        let lp_on = eq_on && s.strip.high_cut_hz < 19950.0;
        let mid_on = eq_on && s.strip.mid_gain_db.abs() > 0.02;

        for i in 0..n {
            if s.bypass_mix < target {
                s.bypass_mix = (s.bypass_mix + ramp_step).min(target);
            } else if s.bypass_mix > target {
                s.bypass_mix = (s.bypass_mix - ramp_step).max(target);
            }

            let mut wl = self.wet_l[i];
            let mut wr = self.wet_r[i];
            if hp_on {
                wl = s.hp_l.process(wl);
                wr = s.hp_r.process(wr);
            }
            if lp_on {
                wl = s.lp_l.process(wl);
                wr = s.lp_r.process(wr);
            }
            if mid_on {
                wl = s.mid_l.process(wl);
                wr = s.mid_r.process(wr);
            }
            wl = (wl * pol_l) * trim;
            wr = (wr * pol_r) * trim;

            let dry_l = buf_l[i];
            let dry_r = buf_r[i];
            let mixed_l = dry_l * (1.0 - strip_mix) + wl * strip_mix;
            let mixed_r = dry_r * (1.0 - strip_mix) + wr * strip_mix;

            let b = s.bypass_mix;
            buf_l[i] = dry_l * (1.0 - b) + mixed_l * b;
            buf_r[i] = dry_r * (1.0 - b) + mixed_r * b;
        }
    }

    /// Process a stereo block in-place (planar slices of length `n <= max_block`).
    pub fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        // Prevent Intel/AMD x86_64 subnormal/denormal float microcode traps (which can spike
        // silent IIR reverb/delay/EQ filters from ~1% CPU to >100% CPU after ~10s of silence).
        #[cfg(target_arch = "x86_64")]
        #[allow(deprecated)]
        unsafe {
            const FTZ_DAZ: u32 = 0x8040; // MXCSR FTZ (bit 15) | DAZ (bit 6)
            let csr = std::arch::x86_64::_mm_getcsr();
            if (csr & FTZ_DAZ) != FTZ_DAZ {
                std::arch::x86_64::_mm_setcsr(csr | FTZ_DAZ);
            }
        }

        let t0 = Instant::now();
        self.drain_commands();

        let n = in_l.len().min(in_r.len()).min(out_l.len()).min(out_r.len()).min(self.max_block);
        if n == 0 {
            return;
        }

        let meters_on = self.telemetry.is_meters_enabled();
        let budget_sec = n as f32 / self.sample_rate;
        if meters_on && n != self.meter_cached_n {
            self.meter_cached_n = n;
            self.meter_decay_db = (45.0 * budget_sec).clamp(0.02, 4.0);
            self.meter_atk_alpha = (1.0 - (-budget_sec / 0.004).exp()).clamp(0.15, 1.0);
            self.meter_rel_alpha = (1.0 - (-budget_sec / 0.065).exp()).clamp(0.01, 0.85);
        }

        // 1. Input stage: gain, mono-to-stereo, input meters, tuner tap, noise gate
        let in_gain = 10.0_f32.powf(self.input_cfg.gain_db / 20.0);
        let mono = self.input_cfg.mono_to_stereo;
        let gate_on = self.input_cfg.gate_enabled;
        let gate_thresh = 10.0_f32.powf(self.input_cfg.gate_threshold_db / 20.0);
        let gate_rel = (-1.0 / ((self.input_cfg.gate_release_ms * 0.001) * self.sample_rate).max(1.0)).exp();
        let gate_atk = (-1.0 / (0.002 * self.sample_rate)).exp();

        let tuner_tap = self.tuner_active || self.telemetry.is_tuner_enabled();
        let mut in_l_sq = 0.0_f32;
        let mut in_r_sq = 0.0_f32;
        let mut in_l_pk = 0.0_f32;
        let mut in_r_pk = 0.0_f32;
        for i in 0..n {
            let l = in_l[i] * in_gain;
            let r = if mono { l } else { in_r[i] * in_gain };
            // Tap clean dry guitar strictly BEFORE the noise gate and BEFORE all slot plugins
            if tuner_tap {
                let dry_mono = if mono { l } else { 0.5 * (l + r) };
                self.telemetry.push_tuner_sample(dry_mono);
            }
            let al = l.abs();
            let ar = r.abs();
            let abs_m = al.max(ar);
            if meters_on {
                in_l_sq += l * l;
                in_r_sq += r * r;
                if al > in_l_pk { in_l_pk = al; }
                if ar > in_r_pk { in_r_pk = ar; }
            }

            // Noise gate envelope follower
            if abs_m > self.gate_env {
                self.gate_env = gate_atk * self.gate_env + (1.0 - gate_atk) * abs_m;
            } else {
                self.gate_env = gate_rel * self.gate_env + (1.0 - gate_rel) * abs_m;
            }
            let target_g = if !gate_on || self.gate_env >= gate_thresh { 1.0 } else { 0.0 };
            let coeff = if target_g > self.gate_gain { 0.05 } else { 0.004 };
            self.gate_gain += (target_g - self.gate_gain) * coeff;

            self.a_l[i] = l * self.gate_gain;
            self.a_r[i] = r * self.gate_gain;
        }

        // 2. Dynamic signal chain execution (Straight + Placeable Signal Splitter / Signal Mixer blocks)
        let num_slots = self.active_slots.min(self.slots.len());
        let profile_slots = self.telemetry.is_slot_cpu_enabled();
        let slot_decay_db = self.meter_decay_db;
        let slot_atk_alpha = self.meter_atk_alpha;
        let slot_rel_alpha = self.meter_rel_alpha;
        let mut in_split = false;

        for slot in 0..num_slots {
            let slot_t0 = if profile_slots { Some(Instant::now()) } else { None };
            let role = self.slots[slot].role;
            let enabled = self.slots[slot].enabled;
            let lane = self.slots[slot].lane;
            let measure_this_slot = meters_on && (role != SlotRole::Normal || self.slots[slot].processor.is_some());

            let (slot_in_rms, slot_in_pk) = if measure_this_slot {
                match role {
                    SlotRole::Split => measure_stereo_rms_peak(&self.a_l[..n], &self.a_r[..n]),
                    SlotRole::Mix if in_split => {
                        let (ar, ap) = measure_stereo_rms_peak(&self.a_l[..n], &self.a_r[..n]);
                        let (br, bp) = measure_stereo_rms_peak(&self.b_l[..n], &self.b_r[..n]);
                        (ar.max(br), ap.max(bp))
                    }
                    SlotRole::Normal if in_split && lane == 1 => {
                        measure_stereo_rms_peak(&self.b_l[..n], &self.b_r[..n])
                    }
                    _ => measure_stereo_rms_peak(&self.a_l[..n], &self.a_r[..n]),
                }
            } else {
                (-96.0, -96.0)
            };

            match role {
                SlotRole::Split => {
                    if enabled {
                        let mode_idx = (self.slots[slot].routing_params[0] * 3.0).round() as i32;
                        let bal = self.slots[slot].routing_params[1].clamp(0.0, 1.0);
                        match mode_idx {
                            1 => {
                                // A/B Balance (equal-power crossfade between Path A and Path B)
                                let angle = bal * std::f32::consts::FRAC_PI_2;
                                let ga = angle.cos();
                                let gb = angle.sin();
                                for i in 0..n {
                                    let l = self.a_l[i];
                                    let r = self.a_r[i];
                                    self.a_l[i] = l * ga;
                                    self.a_r[i] = r * ga;
                                    self.b_l[i] = l * gb;
                                    self.b_r[i] = r * gb;
                                }
                            }
                            2 => {
                                // Frequency Crossover (Low -> Path A, High -> Path B)
                                let s = &mut self.slots[slot];
                                for i in 0..n {
                                    let l = self.a_l[i];
                                    let r = self.a_r[i];
                                    self.a_l[i] = s.xover_lp_l.process(l);
                                    self.a_r[i] = s.xover_lp_r.process(r);
                                    self.b_l[i] = s.xover_hp_l.process(l);
                                    self.b_r[i] = s.xover_hp_r.process(r);
                                }
                            }
                            3 => {
                                // L/R Split (Left -> Path A stereo, Right -> Path B stereo)
                                for i in 0..n {
                                    let l = self.a_l[i];
                                    let r = self.a_r[i];
                                    self.a_l[i] = l;
                                    self.a_r[i] = l;
                                    self.b_l[i] = r;
                                    self.b_r[i] = r;
                                }
                            }
                            _ => {
                                // Y-Split (identical stereo copy to both Path A and Path B)
                                self.b_l[..n].copy_from_slice(&self.a_l[..n]);
                                self.b_r[..n].copy_from_slice(&self.a_r[..n]);
                            }
                        }
                        in_split = true;
                    } else {
                        // Bypassed splitter: pass Path A straight through, silence Path B
                        in_split = false;
                    }
                }
                SlotRole::Mix => {
                    if in_split {
                        if enabled {
                            let rp = self.slots[slot].routing_params;
                            let lvl_a_db = -48.0 + rp[0] * 54.0;
                            let pan_a = rp[1] * 2.0 - 1.0;
                            let lvl_b_db = -48.0 + rp[2] * 54.0;
                            let pan_b = rp[3] * 2.0 - 1.0;
                            let inv_b = if rp[4] >= 0.5 { -1.0_f32 } else { 1.0_f32 };

                            let ga = if lvl_a_db <= -47.9 { 0.0 } else { 10.0_f32.powf(lvl_a_db / 20.0) };
                            let gb = if lvl_b_db <= -47.9 { 0.0 } else { 10.0_f32.powf(lvl_b_db / 20.0) } * inv_b;
                            let (pal, par) = pan_gains(pan_a);
                            let (pbl, pbr) = pan_gains(pan_b);
                            for i in 0..n {
                                self.a_l[i] = self.a_l[i] * ga * pal + self.b_l[i] * gb * pbl;
                                self.a_r[i] = self.a_r[i] * ga * par + self.b_r[i] * gb * pbr;
                            }
                        }
                        // If Mixer is bypassed, Path A continues soloed cleanly.
                        in_split = false;
                    }
                }
                SlotRole::Normal => {
                    if in_split && lane == 1 {
                        self.process_slot_on_b(slot, n);
                    } else {
                        self.process_slot_on_a(slot, n);
                    }
                }
            }

            if measure_this_slot {
                let (slot_out_rms, slot_out_pk) = match role {
                    SlotRole::Split if in_split => {
                        let (ar, ap) = measure_stereo_rms_peak(&self.a_l[..n], &self.a_r[..n]);
                        let (br, bp) = measure_stereo_rms_peak(&self.b_l[..n], &self.b_r[..n]);
                        (ar.max(br), ap.max(bp))
                    }
                    SlotRole::Normal if in_split && lane == 1 => {
                        measure_stereo_rms_peak(&self.b_l[..n], &self.b_r[..n])
                    }
                    _ => measure_stereo_rms_peak(&self.a_l[..n], &self.a_r[..n]),
                };
                self.telemetry.store_slot_meters(
                    slot,
                    slot_in_rms,
                    slot_in_pk,
                    slot_out_rms,
                    slot_out_pk,
                    slot_atk_alpha,
                    slot_rel_alpha,
                    slot_decay_db,
                );
            }

            if let Some(st0) = slot_t0 {
                let pct = (st0.elapsed().as_secs_f32() / budget_sec * 100.0).clamp(0.0, 200.0);
                self.telemetry.store_slot_cpu(slot, pct);
            }
        }
        if profile_slots {
            for slot in num_slots..MAX_SLOTS {
                self.telemetry.store_slot_cpu(slot, 0.0);
            }
        }

        // If a Signal Splitter was placed without a Signal Mixer after it, auto-merge A + B at OUT
        if in_split {
            for i in 0..n {
                self.a_l[i] = (self.a_l[i] + self.b_l[i]) * 0.7071;
                self.a_r[i] = (self.a_r[i] + self.b_r[i]) * 0.7071;
            }
        }

        // 3. Global 4-band EQ + Output stage + Limiter + Output meters
        let eq_target_wet = if self.global_eq_cfg.enabled { 1.0_f32 } else { 0.0_f32 };
        let eq_target_master = 10.0_f32.powf(self.global_eq_cfg.master_gain_db / 20.0);
        let eq_slew = 1.0 - (-1.0 / (0.006 * self.sample_rate.max(8000.0))).exp();
        let eq_active = eq_target_wet > 0.0 || self.global_eq_wet_mix > 1e-4;
        let out_gain = 10.0_f32.powf(self.output_cfg.level_db / 20.0);
        let (out_pl, out_pr) = pan_gains(self.output_cfg.pan);
        let limiter = self.output_cfg.limiter_enabled;

        let mut out_l_sq = 0.0_f32;
        let mut out_r_sq = 0.0_f32;
        let mut out_l_pk = 0.0_f32;
        let mut out_r_pk = 0.0_f32;
        for i in 0..n {
            let mut l = self.a_l[i];
            let mut r = self.a_r[i];

            if eq_active {
                self.global_eq_wet_mix += (eq_target_wet - self.global_eq_wet_mix) * eq_slew;
                self.global_eq_master_smooth += (eq_target_master - self.global_eq_master_smooth) * eq_slew;
                let dry_l = l;
                let dry_r = r;
                let mut eq_l = l;
                let mut eq_r = r;
                for b in 0..4 {
                    eq_l = self.global_eq_l[b].process(eq_l, eq_slew);
                    eq_r = self.global_eq_r[b].process(eq_r, eq_slew);
                }
                eq_l *= self.global_eq_master_smooth;
                eq_r *= self.global_eq_master_smooth;
                let w = self.global_eq_wet_mix;
                l = dry_l + (eq_l - dry_l) * w;
                r = dry_r + (eq_r - dry_r) * w;
            } else {
                self.global_eq_wet_mix = 0.0;
                self.global_eq_master_smooth = eq_target_master;
            }

            l *= out_gain * out_pl;
            r *= out_gain * out_pr;

            // Smooth click-free mute when tuning in Mute mode
            let mute_target = if self.tuner_active && self.tuner_mute { 0.0_f32 } else { 1.0_f32 };
            if (self.tuner_mute_gain - mute_target).abs() > 1e-4 {
                self.tuner_mute_gain += (mute_target - self.tuner_mute_gain) * eq_slew;
            } else {
                self.tuner_mute_gain = mute_target;
            }
            if self.tuner_mute_gain < 0.9999 {
                l *= self.tuner_mute_gain;
                r *= self.tuner_mute_gain;
            }

            if limiter {
                if l.abs() > 0.92 { l = l.signum() * (0.92 + 0.08 * ((l.abs() - 0.92) / 0.08).tanh()); }
                if r.abs() > 0.92 { r = r.signum() * (0.92 + 0.08 * ((r.abs() - 0.92) / 0.08).tanh()); }
            }

            // Guard against NaN/Inf from misbehaving third-party plugins!
            if !l.is_finite() { l = 0.0; }
            if !r.is_finite() { r = 0.0; }

            // Click-free raised-cosine rig-switch fade envelope
            if self.rig_xfade_len > 0 {
                self.rig_xfade_pos += 1;
                let t = (self.rig_xfade_pos as f32 / self.rig_xfade_len as f32).min(1.0);
                let s = 0.5 - 0.5 * (std::f32::consts::PI * t).cos();
                self.rig_xfade_gain =
                    self.rig_xfade_start + (self.rig_xfade_target - self.rig_xfade_start) * s;
                if self.rig_xfade_pos >= self.rig_xfade_len {
                    self.rig_xfade_gain = self.rig_xfade_target;
                    self.rig_xfade_len = 0;
                }
            }
            if self.rig_xfade_gain < 0.9999 {
                l *= self.rig_xfade_gain;
                r *= self.rig_xfade_gain;
            }

            out_l[i] = l;
            out_r[i] = r;

            if meters_on {
                out_l_sq += l * l;
                out_r_sq += r * r;
                let al = l.abs();
                let ar = r.abs();
                if al > out_l_pk { out_l_pk = al; }
                if ar > out_r_pk { out_r_pk = ar; }
            }
        }

        // 4. Update lock-free telemetry (plus optional post-EQ spectrum tap when EQ dialog is open)
        if self.telemetry.is_spectrum_enabled() {
            self.telemetry.push_spectrum_block(out_l, out_r, n);
        }
        let raw_cpu_pct = t0.elapsed().as_secs_f32() / budget_sec * 100.0;
        if raw_cpu_pct > 100.0 {
            self.telemetry.record_dsp_overrun();
        }
        let cpu_pct = raw_cpu_pct.clamp(0.0, 200.0);
        if meters_on {
            let inv_n = 1.0 / n as f32;
            let in_l_rms_db = lin_to_db((in_l_sq * inv_n).sqrt());
            let in_r_rms_db = lin_to_db((in_r_sq * inv_n).sqrt());
            let in_l_pk_db = lin_to_db(in_l_pk);
            let in_r_pk_db = lin_to_db(in_r_pk);
            let out_l_rms_db = lin_to_db((out_l_sq * inv_n).sqrt());
            let out_r_rms_db = lin_to_db((out_r_sq * inv_n).sqrt());
            let out_l_pk_db = lin_to_db(out_l_pk);
            let out_r_pk_db = lin_to_db(out_r_pk);
            self.telemetry.store_meters(
                in_l_rms_db,
                in_r_rms_db,
                in_l_pk_db,
                in_r_pk_db,
                out_l_rms_db,
                out_r_rms_db,
                out_l_pk_db,
                out_r_pk_db,
                self.gate_gain > 0.5,
                cpu_pct,
                self.meter_atk_alpha,
                self.meter_rel_alpha,
                self.meter_decay_db,
            );
        } else {
            self.telemetry.store_cpu_only(self.gate_gain > 0.5, cpu_pct);
        }
    }

    fn process_slot_on_a(&mut self, slot: usize, n: usize) {
        let mut a_l = std::mem::take(&mut self.a_l);
        let mut a_r = std::mem::take(&mut self.a_r);
        self.process_slot(slot, &mut a_l, &mut a_r, n);
        self.a_l = a_l;
        self.a_r = a_r;
    }

    fn process_slot_on_b(&mut self, slot: usize, n: usize) {
        let mut b_l = std::mem::take(&mut self.b_l);
        let mut b_r = std::mem::take(&mut self.b_r);
        self.process_slot(slot, &mut b_l, &mut b_r, n);
        self.b_l = b_l;
        self.b_r = b_r;
    }
}

#[inline]
fn measure_stereo_rms_peak(l: &[f32], r: &[f32]) -> (f32, f32) {
    let n = l.len().min(r.len());
    if n == 0 {
        return (-96.0, -96.0);
    }
    let mut sq_l = 0.0_f32;
    let mut sq_r = 0.0_f32;
    let mut pk = 0.0_f32;
    for i in 0..n {
        let sl = l[i];
        let sr = r[i];
        sq_l += sl * sl;
        sq_r += sr * sr;
        let m = sl.abs().max(sr.abs());
        if m > pk {
            pk = m;
        }
    }
    let inv_n = 1.0 / n as f32;
    let rms = ((sq_l.max(sq_r)) * inv_n).sqrt();
    (lin_to_db(rms), lin_to_db(pk))
}

#[inline]
fn lin_to_db(x: f32) -> f32 {
    if x <= 1e-5 { -96.0 } else { (20.0 * x.log10()).clamp(-96.0, 12.0) }
}

#[inline]
fn pan_gains(pan: f32) -> (f32, f32) {
    let p = pan.clamp(-1.0, 1.0);
    let angle = (p + 1.0) * 0.25 * std::f32::consts::PI;
    (angle.cos() * std::f32::consts::SQRT_2, angle.sin() * std::f32::consts::SQRT_2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::create_builtin;

    #[test]
    fn test_graph_serial_and_split() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let telem = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 512, rx, telem.clone());

        let od = Arc::new(Mutex::new(create_builtin("builtin:overdrive", 48000.0).unwrap()));
        tx.push(DspCommand::SetSlotProcessor {
            slot: 0,
            processor: Some(od),
            role: SlotRole::Normal,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        }).unwrap();
        tx.push(DspCommand::SetInput(InputConfig { gate_enabled: false, ..InputConfig::default() })).unwrap();

        let in_l = vec![0.25_f32; 256];
        let in_r = vec![0.25_f32; 256];
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);

        assert!(out_l.iter().all(|s| s.is_finite()));
        assert!(out_l.iter().any(|s| s.abs() > 0.01));
        let snap = telem.snapshot();
        assert!(snap.out_rms_db > -60.0);
    }

    #[test]
    fn test_placeable_split_and_mix_parallel_lanes() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let telem = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, telem);

        tx.push(DspCommand::SetInput(InputConfig { gate_enabled: false, ..InputConfig::default() })).unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig { limiter_enabled: false, ..OutputConfig::default() })).unwrap();

        // Slot 0: Signal Splitter (Y-Split)
        tx.push(DspCommand::SetSlotProcessor {
            slot: 0,
            processor: Some(Arc::new(Mutex::new(create_builtin("builtin:split", 48000.0).unwrap()))),
            role: SlotRole::Split,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0, 0.5, 0.082, 0.0, 0.0],
        }).unwrap();

        // Slot 1 (Path A): Volume Pedal muted (0.0)
        let mut vol_a = create_builtin("builtin:volume", 48000.0).unwrap();
        vol_a.set_param(0, 0.0);
        vol_a.reset();
        tx.push(DspCommand::SetSlotProcessor {
            slot: 1,
            processor: Some(Arc::new(Mutex::new(vol_a))),
            role: SlotRole::Normal,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        }).unwrap();

        // Slot 2 (Path B): Boost (+7 dB)
        tx.push(DspCommand::SetSlotProcessor {
            slot: 2,
            processor: Some(Arc::new(Mutex::new(create_builtin("builtin:boost", 48000.0).unwrap()))),
            role: SlotRole::Normal,
            lane: 1,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        }).unwrap();

        // Slot 3: Signal Mixer (A = 0 dB, B = 0 dB, center pan)
        tx.push(DspCommand::SetSlotProcessor {
            slot: 3,
            processor: Some(Arc::new(Mutex::new(create_builtin("builtin:mix", 48000.0).unwrap()))),
            role: SlotRole::Mix,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [48.0 / 54.0, 0.5, 48.0 / 54.0, 0.5, 0.0],
        }).unwrap();

        let in_l = vec![0.1_f32; 256];
        let in_r = vec![0.1_f32; 256];
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        // Even though Path A is muted, Path B carries boosted signal through the Mixer!
        assert!(out_l[200] > 0.15, "expected Path B boosted signal through mixer, got {}", out_l[200]);
    }

    #[test]
    fn test_slot_bypass_is_exact_dry_passthrough() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let telem = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, telem);

        let boost = Arc::new(Mutex::new(create_builtin("builtin:boost", 48000.0).unwrap()));
        tx.push(DspCommand::SetInput(InputConfig { gate_enabled: false, ..InputConfig::default() })).unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig { limiter_enabled: false, ..OutputConfig::default() })).unwrap();
        tx.push(DspCommand::SetSlotProcessor {
            slot: 0,
            processor: Some(boost),
            role: SlotRole::Normal,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        }).unwrap();

        let in_l = vec![0.1_f32; 256];
        let in_r = vec![0.1_f32; 256];
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];

        // Active: boost raises signal noticeably above 0.1
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(out_l[200] > 0.15, "expected boosted signal, got {}", out_l[200]);

        // Bypass: after 5ms ramp (~240 samples), output equals dry 0.1 exactly
        tx.push(DspCommand::SetSlotEnabled { slot: 0, enabled: false }).unwrap();
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!((out_l[200] - 0.1).abs() < 1e-5, "expected exact dry 0.1 when bypassed, got {}", out_l[200]);
    }

    #[test]
    fn test_rig_crossfade_is_smooth_and_click_free() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let telem = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, telem);

        tx.push(DspCommand::SetInput(InputConfig { gate_enabled: false, ..InputConfig::default() })).unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig { limiter_enabled: false, ..OutputConfig::default() })).unwrap();

        let in_l = vec![0.5_f32; 256];
        let in_r = vec![0.5_f32; 256];
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];

        // Steady state at 0.5
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!((out_l[255] - 0.5).abs() < 1e-5);

        // Trigger 10 ms fade-out (480 samples at 48 kHz)
        tx.push(DspCommand::BeginRigFadeOut { duration_ms: 10 }).unwrap();
        let mut prev = out_l[255];
        let mut max_step = 0.0_f32;
        for _ in 0..3 {
            graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
            for &s in &out_l {
                max_step = max_step.max((s - prev).abs());
                prev = s;
            }
        }
        assert!(prev.abs() < 1e-5, "fade-out should reach exact silence, got {}", prev);
        assert!(max_step < 0.01, "fade-out had discontinuity jump {}", max_step);

        // Trigger 15 ms fade-in (720 samples at 48 kHz)
        tx.push(DspCommand::BeginRigFadeIn { duration_ms: 15 }).unwrap();
        let mut max_in_step = 0.0_f32;
        for _ in 0..4 {
            graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
            for &s in &out_l {
                max_in_step = max_in_step.max((s - prev).abs());
                prev = s;
            }
        }
        assert!((prev - 0.5).abs() < 1e-5, "fade-in should return to unity 0.5, got {}", prev);
        assert!(max_in_step < 0.01, "fade-in had discontinuity jump {}", max_in_step);
    }

    #[test]
    fn test_lock_skip_and_xrun_reset_telemetry() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let telem = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, telem.clone());

        let boost = Arc::new(Mutex::new(create_builtin("builtin:boost", 48000.0).unwrap()));
        tx.push(DspCommand::SetSlotProcessor {
            slot: 0,
            processor: Some(boost.clone()),
            role: SlotRole::Normal,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        })
        .unwrap();

        let in_l = vec![0.1_f32; 64];
        let in_r = vec![0.1_f32; 64];
        let mut out_l = vec![0.0_f32; 64];
        let mut out_r = vec![0.0_f32; 64];

        // Hold processor lock while DSP runs -> try_lock misses and increments lock_skips + xruns
        let _held = boost.lock();
        graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        drop(_held);

        let snap = telem.snapshot();
        assert_eq!(snap.lock_skips, 1);
        assert!(snap.xruns >= 1);

        telem.record_ring_underrun();
        let snap2 = telem.snapshot();
        assert_eq!(snap2.ring_underruns, 1);
        assert!(snap2.xruns >= 2);

        telem.reset_xruns();
        let snap3 = telem.snapshot();
        assert_eq!(snap3.xruns, 0);
        assert_eq!(snap3.lock_skips, 0);
        assert_eq!(snap3.dsp_overruns, 0);
        assert_eq!(snap3.ring_underruns, 0);
    }

    #[test]
    fn test_shrinking_slot_count_silences_deleted_reverb_and_delay_completely() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let telem = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, telem);

        tx.push(DspCommand::SetInput(InputConfig { gate_enabled: false, ..InputConfig::default() })).unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig { limiter_enabled: false, ..OutputConfig::default() })).unwrap();
        tx.push(DspCommand::SetSlotCount(4)).unwrap();

        let delay0 = Arc::new(Mutex::new(create_builtin("builtin:delay", 48000.0).unwrap()));
        let boost1 = Arc::new(Mutex::new(create_builtin("builtin:boost", 48000.0).unwrap()));
        let reverb2 = Arc::new(Mutex::new(create_builtin("builtin:reverb", 48000.0).unwrap()));
        let delay3 = Arc::new(Mutex::new(create_builtin("builtin:delay", 48000.0).unwrap()));

        for (slot, proc) in [(0, delay0), (1, boost1.clone()), (2, reverb2), (3, delay3)] {
            tx.push(DspCommand::SetSlotProcessor {
                slot,
                processor: Some(proc),
                role: SlotRole::Normal,
                lane: 0,
                enabled: true,
                strip: SlotStrip { mix: 0.5, ..SlotStrip::default() },
                routing_params: [0.0; 5],
            })
            .unwrap();
        }

        // Feed a loud impulse burst and advance ~45 ms so reverb/delay tails are ringing loudly
        let mut burst = vec![0.0_f32; 256];
        for i in 0..64 {
            burst[i] = ((i as f32 * 0.25).sin()) * 0.5;
        }
        let silence = vec![0.0_f32; 256];
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];
        graph.process(&burst, &burst, &mut out_l, &mut out_r);
        let mut wet_tail_peak = 0.0_f32;
        for _ in 0..10 {
            graph.process(&silence, &silence, &mut out_l, &mut out_r);
            wet_tail_peak = wet_tail_peak.max(out_l.iter().map(|x| x.abs()).fold(0.0_f32, f32::max));
        }
        assert!(wet_tail_peak > 0.01, "expected audible reverb/delay tail before delete, got {}", wet_tail_peak);

        // Delete slots 0, 2, 3 leaving ONLY boost at slot 0 (1 active slot)
        tx.push(DspCommand::SetSlotCount(1)).unwrap();
        tx.push(DspCommand::SetSlotProcessor {
            slot: 0,
            processor: Some(boost1),
            role: SlotRole::Normal,
            lane: 0,
            enabled: true,
            strip: SlotStrip::default(),
            routing_params: [0.0; 5],
        })
        .unwrap();

        // Feed silence across multiple blocks -> output must be EXACT silence (zero ghost delay/reverb!)
        let mut after_peak = 0.0_f32;
        for _ in 0..10 {
            graph.process(&silence, &silence, &mut out_l, &mut out_r);
            after_peak = after_peak.max(
                out_l
                    .iter()
                    .chain(out_r.iter())
                    .map(|x| x.abs())
                    .fold(0.0_f32, f32::max),
            );
        }
        assert!(after_peak < 1e-6, "deleted delay/reverb still audible after shrink: peak={}", after_peak);
    }

    #[test]
    fn test_stereo_lr_telemetry_and_ballistic_peak_hold() {
        let (mut tx, rx) = rtrb::RingBuffer::new(32);
        let tel = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, tel.clone());
        tx.push(DspCommand::SetInput(InputConfig {
            gate_enabled: false,
            mono_to_stereo: false,
            gain_db: 0.0,
            ..InputConfig::default()
        }))
        .unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig {
            limiter_enabled: false,
            level_db: 0.0,
            pan: 0.0,
        }))
        .unwrap();
        tx.push(DspCommand::SetSlotCount(0)).unwrap();

        // Feed distinct stereo levels: L = 0.5 (-6 dB peak), R = 0.125 (-18 dB peak)
        let mut in_l = vec![0.0_f32; 256];
        let mut in_r = vec![0.0_f32; 256];
        for i in 0..256 {
            let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48000.0).sin();
            in_l[i] = s * 0.5;
            in_r[i] = s * 0.125;
        }
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];
        for _ in 0..20 {
            graph.process(&in_l, &in_r, &mut out_l, &mut out_r);
        }
        let snap = tel.snapshot();
        assert!(
            (snap.in_l_peak_db - (-6.02)).abs() < 0.3,
            "expected in L peak ~ -6.0 dB, got {}",
            snap.in_l_peak_db
        );
        assert!(
            (snap.in_r_peak_db - (-18.06)).abs() < 0.3,
            "expected in R peak ~ -18.1 dB, got {}",
            snap.in_r_peak_db
        );
        assert!(
            snap.in_l_rms_db > snap.in_r_rms_db + 10.0,
            "expected L RMS >> R RMS, got L={} R={}",
            snap.in_l_rms_db,
            snap.in_r_rms_db
        );
        assert!(
            (snap.out_l_peak_db - snap.in_l_peak_db).abs() < 0.3,
            "expected unity out L peak, got {}",
            snap.out_l_peak_db
        );

        // Now feed 1 block of silence (5.3 ms): ballistic 45 dB/sec release keeps peak near -6.26 dB
        // so short transients are never missed between 45 ms WS telemetry frames.
        let silence = vec![0.0_f32; 256];
        graph.process(&silence, &silence, &mut out_l, &mut out_r);
        let after = tel.snapshot();
        assert!(
            after.in_l_peak_db > -7.0 && after.in_l_peak_db < snap.in_l_peak_db,
            "expected ballistic decay from {} to ~ -6.26 dB, got {}",
            snap.in_l_peak_db,
            after.in_l_peak_db
        );
    }

    #[test]
    fn test_per_slot_in_out_meters() {
        let (mut tx, rx) = rtrb::RingBuffer::new(32);
        let tel = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, tel.clone());
        tx.push(DspCommand::SetInput(InputConfig {
            gate_enabled: false,
            mono_to_stereo: false,
            gain_db: 0.0,
            ..InputConfig::default()
        }))
        .unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig {
            limiter_enabled: false,
            level_db: 0.0,
            pan: 0.0,
        }))
        .unwrap();
        tx.push(DspCommand::SetSlotCount(1)).unwrap();
        // Clean boost with +6 dB slot strip level trim so out > in predictably
        let boost = Arc::new(Mutex::new(create_builtin("builtin:boost", 48000.0).unwrap()));
        tx.push(DspCommand::SetSlotProcessor {
            slot: 0,
            processor: Some(boost),
            role: SlotRole::Normal,
            lane: 0,
            enabled: true,
            strip: SlotStrip { level_db: 6.0, ..SlotStrip::default() },
            routing_params: [0.0; 5],
        })
        .unwrap();

        let mut sig = vec![0.0_f32; 256];
        for i in 0..256 {
            sig[i] = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48000.0).sin() * 0.1;
        }
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];
        for _ in 0..20 {
            graph.process(&sig, &sig, &mut out_l, &mut out_r);
        }
        let meters = tel.slot_meters_snapshot(1);
        assert_eq!(meters.len(), 1);
        let m = meters[0];
        assert!((m.in_peak_db - (-20.0)).abs() < 0.5, "expected slot in peak ~ -20 dB, got {}", m.in_peak_db);
        assert!(m.out_peak_db > m.in_peak_db + 4.0, "expected boosted slot out > in, got in={} out={}", m.in_peak_db, m.out_peak_db);
    }

    #[test]
    fn test_trails_bypass_spillover_for_delay_and_conv_reverb() {
        let (mut tx, rx) = rtrb::RingBuffer::new(64);
        let tel = Arc::new(SharedTelemetry::default());
        let mut graph = DspGraph::new(48000.0, 256, rx, tel);
        tx.push(DspCommand::SetInput(InputConfig { gate_enabled: false, ..InputConfig::default() })).unwrap();
        tx.push(DspCommand::SetOutput(OutputConfig { limiter_enabled: false, ..OutputConfig::default() })).unwrap();
        tx.push(DspCommand::SetSlotCount(2)).unwrap();

        // Slot 0: Tape Echo (short 25 ms delay, Trails ON)
        let mut delay = create_builtin("builtin:delay", 48000.0).unwrap();
        delay.set_param(0, 0.0025); // ~25 ms
        delay.set_param(1, 0.70);   // Strong feedback
        delay.set_param(3, 0.50);   // 50% mix
        delay.set_param(8, 1.0);    // Trails ON
        delay.reset();
        let delay_arc = Arc::new(Mutex::new(delay));

        // Slot 1: Space Convolution (Trails ON)
        let mut rev = create_builtin("builtin:conv_reverb", 48000.0).unwrap();
        rev.set_param(1, 0.60); // 60% wet
        rev.set_param(2, 0.0);  // 0 ms pre-delay
        rev.set_param(14, 1.0); // Trails ON
        rev.reset();
        let rev_arc = Arc::new(Mutex::new(rev));

        for (slot, p) in [(0, delay_arc.clone()), (1, rev_arc.clone())] {
            tx.push(DspCommand::SetSlotProcessor {
                slot,
                processor: Some(p),
                role: SlotRole::Normal,
                lane: 0,
                enabled: true,
                strip: SlotStrip::default(),
                routing_params: [0.0; 5],
            }).unwrap();
        }

        // Feed a short burst while engaged, then bypass BOTH slots and feed silence!
        let mut burst = vec![0.0_f32; 256];
        for i in 0..256 {
            burst[i] = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48000.0).sin();
        }
        let silence = vec![0.0_f32; 256];
        let mut out_l = vec![0.0_f32; 256];
        let mut out_r = vec![0.0_f32; 256];
        for _ in 0..4 {
            graph.process(&burst, &burst, &mut out_l, &mut out_r);
        }

        // Bypass both with Trails ON -> existing echoes & reverb tail MUST still ring out!
        tx.push(DspCommand::SetSlotEnabled { slot: 0, enabled: false }).unwrap();
        tx.push(DspCommand::SetSlotEnabled { slot: 1, enabled: false }).unwrap();
        let mut trails_peak = 0.0_f32;
        for _ in 0..20 {
            graph.process(&silence, &silence, &mut out_l, &mut out_r);
            trails_peak = trails_peak.max(out_l.iter().map(|v| v.abs()).fold(0.0_f32, f32::max));
        }
        assert!(trails_peak > 0.02, "Expected audible Trails spillover after bypass, got {}", trails_peak);

        // Now turn Trails OFF on both while bypassed -> output must drop to hard silence!
        tx.push(DspCommand::SetSlotParam { slot: 0, param_index: 8, value: 0.0 }).unwrap();
        tx.push(DspCommand::SetSlotParam { slot: 1, param_index: 14, value: 0.0 }).unwrap();
        for _ in 0..4 {
            graph.process(&silence, &silence, &mut out_l, &mut out_r);
        }
        let mut hard_cut_peak = 0.0_f32;
        for _ in 0..4 {
            graph.process(&silence, &silence, &mut out_l, &mut out_r);
            hard_cut_peak = hard_cut_peak.max(out_l.iter().map(|v| v.abs()).fold(0.0_f32, f32::max));
        }
        assert!(hard_cut_peak < 1e-4, "Expected hard silence when Trails=Off, got {}", hard_cut_peak);
    }
}
