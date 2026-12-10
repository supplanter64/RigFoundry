use crate::biquad::{Biquad, BiquadMode};
use crate::conv_reverb::SpaceConvolution;
use crate::graph::AudioProcessor;
use crate::nam::NamModel;
use anyhow::Result;
use rig_core::{ParameterDescriptor, PluginCategory, PluginDescriptor, PluginFormat};
use rustfft::{num_complex::Complex, FftPlanner};
use std::f32::consts::PI;
use std::sync::Arc;

#[inline]
fn db_to_lin(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Returns descriptors for all built-in RigBuilder Rust DSP blocks.
pub fn builtin_catalog() -> Vec<PluginDescriptor> {
    vec![
        mk_desc("builtin:split", "Signal Splitter", PluginCategory::Utility),
        mk_desc("builtin:mix", "Signal Mixer", PluginCategory::Utility),
        mk_desc("builtin:compressor", "Optical Comp", PluginCategory::Dynamics),
        mk_desc("builtin:overdrive", "Tube Screamer", PluginCategory::Distortion),
        mk_desc("builtin:boost", "Clean Boost", PluginCategory::Distortion),
        mk_desc("builtin:nam", "Tube Amp / NAM", PluginCategory::Amp),
        mk_desc("builtin:ir_cab", "IR Cab Loader", PluginCategory::Cab),
        mk_desc("builtin:eq3", "Tone Shaper EQ", PluginCategory::Eq),
        mk_desc("builtin:chorus", "Dimension Chorus", PluginCategory::Modulation),
        mk_desc("builtin:delay", "Tape Echo", PluginCategory::Delay),
        mk_desc("builtin:reverb", "Studio Plate", PluginCategory::Reverb),
        mk_desc("builtin:conv_reverb", "Space Convolution", PluginCategory::Reverb),
        mk_desc("builtin:volume", "Volume Pedal", PluginCategory::Utility),
    ]
}

fn mk_desc(uid: &str, name: &str, category: PluginCategory) -> PluginDescriptor {
    PluginDescriptor {
        uid: uid.into(),
        name: name.into(),
        manufacturer: "RigBuilder".into(),
        format: PluginFormat::Builtin,
        category,
        path: "builtin".into(),
        version: "1.0.0".into(),
        is_instrument: false,
        has_gui: false,
        favorite: false,
    }
}

/// Instantiate a built-in DSP block by its UID.
pub fn create_builtin(uid: &str, sample_rate: f32) -> Option<Box<dyn AudioProcessor>> {
    match uid {
        "builtin:split" => Some(Box::new(SignalSplitterBlock::new())),
        "builtin:mix" => Some(Box::new(SignalMixerBlock::new())),
        "builtin:compressor" => Some(Box::new(OpticalComp::new(sample_rate))),
        "builtin:overdrive" => Some(Box::new(TubeOverdrive::new(sample_rate))),
        "builtin:boost" => Some(Box::new(CleanBoost::new(sample_rate))),
        "builtin:nam" => Some(Box::new(TubeAmpBlock::new(sample_rate))),
        "builtin:ir_cab" => Some(Box::new(IrCabLoader::new(sample_rate))),
        "builtin:eq3" => Some(Box::new(ToneEq3::new(sample_rate))),
        "builtin:chorus" => Some(Box::new(DimensionChorus::new(sample_rate))),
        "builtin:delay" => Some(Box::new(TapeEcho::new(sample_rate))),
        "builtin:reverb" => Some(Box::new(StudioPlate::new(sample_rate))),
        "builtin:conv_reverb" => Some(Box::new(SpaceConvolution::new(sample_rate))),
        "builtin:volume" => Some(Box::new(VolumePedal::new())),
        _ => None,
    }
}

// ---------- 1. Optical Compressor ----------
struct OpticalComp {
    sr: f32,
    params: [f32; 3], // 0: thresh, 1: ratio, 2: makeup
    env: f32,
}

impl OpticalComp {
    fn new(sr: f32) -> Self {
        Self { sr, params: [0.35, 0.4, 0.5], env: 0.0 }
    }
}

impl AudioProcessor for OpticalComp {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let thresh_db = -42.0 + self.params[0] * 36.0;
        let ratio = 1.5 + self.params[1] * 8.5;
        let makeup = db_to_lin(-6.0 + self.params[2] * 24.0);
        let atk = (-1.0 / (0.012 * self.sr)).exp();
        let rel = (-1.0 / (0.140 * self.sr)).exp();

        for i in 0..in_l.len() {
            let det = in_l[i].abs().max(in_r[i].abs());
            if det > self.env {
                self.env = atk * self.env + (1.0 - atk) * det;
            } else {
                self.env = rel * self.env + (1.0 - rel) * det;
            }
            let level_db = 20.0 * self.env.max(1e-6).log10();
            let gr_db = if level_db > thresh_db {
                (thresh_db - level_db) * (1.0 - 1.0 / ratio)
            } else {
                0.0
            };
            let g = db_to_lin(gr_db) * makeup;
            out_l[i] = in_l[i] * g;
            out_r[i] = in_r[i] * g;
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() {
            self.params[index] = value.clamp(0.0, 1.0);
        }
    }

    fn get_param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Threshold".into(), min: -42.0, max: -6.0, default_value: 0.35, value: self.params[0], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Ratio".into(), min: 1.5, max: 10.0, default_value: 0.4, value: self.params[1], unit: ":1".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Level".into(), min: -6.0, max: 18.0, default_value: 0.5, value: self.params[2], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }

    fn reset(&mut self) {
        self.env = 0.0;
    }
}

// ---------- 2. Tube Screamer Overdrive ----------
struct TubeOverdrive {
    sr: f32,
    params: [f32; 3], // 0: drive, 1: tone, 2: level
    hp_l: Biquad,
    hp_r: Biquad,
    tone_l: Biquad,
    tone_r: Biquad,
}

impl TubeOverdrive {
    fn new(sr: f32) -> Self {
        let mut s = Self {
            sr,
            params: [0.45, 0.55, 0.6],
            hp_l: Biquad::default(),
            hp_r: Biquad::default(),
            tone_l: Biquad::default(),
            tone_r: Biquad::default(),
        };
        s.update_filters();
        s
    }

    fn update_filters(&mut self) {
        self.hp_l.set_params(BiquadMode::LowCut, self.sr, 320.0, 0.7, 0.0);
        self.hp_r.set_params(BiquadMode::LowCut, self.sr, 320.0, 0.7, 0.0);
        let cutoff = 800.0 + self.params[1] * 4800.0;
        self.tone_l.set_params(BiquadMode::HighCut, self.sr, cutoff, 0.7, 0.0);
        self.tone_r.set_params(BiquadMode::HighCut, self.sr, cutoff, 0.7, 0.0);
    }
}

impl AudioProcessor for TubeOverdrive {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let gain = 1.5 + self.params[0] * 28.0;
        let level = db_to_lin(-12.0 + self.params[2] * 18.0);
        for i in 0..in_l.len() {
            let l_hp = self.hp_l.process(in_l[i]);
            let r_hp = self.hp_r.process(in_r[i]);
            // Asymmetric warm diode soft-clipping blended with clean body
            let l_clip = (l_hp * gain + 0.05).tanh() - 0.05_f32.tanh();
            let r_clip = (r_hp * gain + 0.05).tanh() - 0.05_f32.tanh();
            out_l[i] = self.tone_l.process(l_clip * 0.85 + in_l[i] * 0.15) * level;
            out_r[i] = self.tone_r.process(r_clip * 0.85 + in_r[i] * 0.15) * level;
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() {
            self.params[index] = value.clamp(0.0, 1.0);
            if index == 1 {
                self.update_filters();
            }
        }
    }

    fn get_param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Drive".into(), min: 0.0, max: 100.0, default_value: 0.45, value: self.params[0], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Tone".into(), min: 0.0, max: 100.0, default_value: 0.55, value: self.params[1], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Level".into(), min: -12.0, max: 6.0, default_value: 0.6, value: self.params[2], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }

    fn reset(&mut self) {
        self.hp_l.reset();
        self.hp_r.reset();
        self.tone_l.reset();
        self.tone_r.reset();
    }
}

// ---------- 3. Clean Boost ----------
struct CleanBoost {
    sr: f32,
    params: [f32; 2], // 0: gain, 1: treble
    hs_l: Biquad,
    hs_r: Biquad,
}

impl CleanBoost {
    fn new(sr: f32) -> Self {
        let mut s = Self { sr, params: [0.35, 0.5], hs_l: Biquad::default(), hs_r: Biquad::default() };
        s.update();
        s
    }
    fn update(&mut self) {
        let treble_db = -6.0 + self.params[1] * 12.0;
        self.hs_l.set_params(BiquadMode::HighShelf, self.sr, 3000.0, 0.7, treble_db);
        self.hs_r.set_params(BiquadMode::HighShelf, self.sr, 3000.0, 0.7, treble_db);
    }
}

impl AudioProcessor for CleanBoost {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let g = db_to_lin(self.params[0] * 20.0);
        for i in 0..in_l.len() {
            out_l[i] = self.hs_l.process(in_l[i] * g);
            out_r[i] = self.hs_r.process(in_r[i] * g);
        }
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() {
            self.params[index] = value.clamp(0.0, 1.0);
            if index == 1 { self.update(); }
        }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Boost".into(), min: 0.0, max: 20.0, default_value: 0.35, value: self.params[0], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Treble".into(), min: -6.0, max: 6.0, default_value: 0.5, value: self.params[1], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) { self.hs_l.reset(); self.hs_r.reset(); }
}

// ---------- 4. Built-in Tube Amp / NAM Capture Host ----------
struct TubeAmpBlock {
    sr: f32,
    params: [f32; 6], // 0: gain/input drive, 1: bass, 2: mid, 3: treble, 4: master, 5: quality (Lite..Full)
    bass_l: Biquad,
    bass_r: Biquad,
    mid_l: Biquad,
    mid_r: Biquad,
    treb_l: Biquad,
    treb_r: Biquad,
    file_path: Option<String>,
    nam_model: Option<NamModel>,
    nam_in_buf: Vec<f32>,
    nam_out_buf: Vec<f32>,
}

impl TubeAmpBlock {
    fn new(sr: f32) -> Self {
        let mut s = Self {
            sr,
            params: [0.45, 0.5, 0.52, 0.55, 0.55, 1.0],
            bass_l: Biquad::default(),
            bass_r: Biquad::default(),
            mid_l: Biquad::default(),
            mid_r: Biquad::default(),
            treb_l: Biquad::default(),
            treb_r: Biquad::default(),
            file_path: None,
            nam_model: None,
            nam_in_buf: vec![0.0_f32; 2048],
            nam_out_buf: vec![0.0_f32; 2048],
        };
        s.update_tonestack();
        s
    }

    fn update_tonestack(&mut self) {
        let b = -10.0 + self.params[1] * 20.0;
        let m = -10.0 + self.params[2] * 20.0;
        let t = -10.0 + self.params[3] * 20.0;
        self.bass_l.set_params(BiquadMode::LowShelf, self.sr, 160.0, 0.7, b);
        self.bass_r.set_params(BiquadMode::LowShelf, self.sr, 160.0, 0.7, b);
        self.mid_l.set_params(BiquadMode::Peak, self.sr, 750.0, 0.9, m);
        self.mid_r.set_params(BiquadMode::Peak, self.sr, 750.0, 0.9, m);
        self.treb_l.set_params(BiquadMode::HighShelf, self.sr, 2800.0, 0.7, t);
        self.treb_r.set_params(BiquadMode::HighShelf, self.sr, 2800.0, 0.7, t);
    }
}

impl AudioProcessor for TubeAmpBlock {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let master = db_to_lin(-18.0 + self.params[4] * 24.0);
        if let Some(ref mut nam) = self.nam_model {
            // Gain knob acts as -12..+18 dB input drive into the neural amp capture (0.4 = ~0 dB unity)
            let in_drive = db_to_lin(-12.0 + self.params[0] * 30.0);
            let n = in_l.len().min(in_r.len()).min(out_l.len()).min(out_r.len());
            let mut off = 0usize;
            while off < n {
                let chunk = (n - off).min(self.nam_in_buf.len());
                for i in 0..chunk {
                    self.nam_in_buf[i] = 0.5 * (in_l[off + i] + in_r[off + i]) * in_drive;
                }
                nam.process_block(&self.nam_in_buf[..chunk], &mut self.nam_out_buf[..chunk]);
                for i in 0..chunk {
                    let shaped = self.treb_l.process(self.mid_l.process(self.bass_l.process(self.nam_out_buf[i]))) * master;
                    out_l[off + i] = shaped;
                    out_r[off + i] = shaped;
                }
                off += chunk;
            }
        } else {
            let pre = 1.0 + self.params[0] * self.params[0] * 45.0;
            for i in 0..in_l.len() {
                // Dual cascaded tube gain stages + 3-band tone stack fallback when no .nam file is loaded
                let l1 = (in_l[i] * pre).tanh();
                let l2 = ((l1 * 1.6 + 0.08).tanh() - 0.08_f32.tanh()) * 0.8;
                let r1 = (in_r[i] * pre).tanh();
                let r2 = ((r1 * 1.6 + 0.08).tanh() - 0.08_f32.tanh()) * 0.8;
                out_l[i] = self.treb_l.process(self.mid_l.process(self.bass_l.process(l2))) * master;
                out_r[i] = self.treb_r.process(self.mid_r.process(self.bass_r.process(r2))) * master;
            }
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() {
            let v = value.clamp(0.0, 1.0);
            self.params[index] = v;
            if matches!(index, 1..=3) {
                self.update_tonestack();
            } else if index == 5 {
                if let Some(ref mut nam) = self.nam_model {
                    nam.set_slimmable(v);
                }
            }
        }
    }

    fn get_param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        let tiers = self
            .nam_model
            .as_ref()
            .and_then(|m| m.slimmable_tiers())
            .unwrap_or_else(|| vec![("Lite".into(), 0.0), ("Full".into(), 1.0)]);
        let value_strings: Vec<String> = tiers.iter().map(|(l, _)| l.clone()).collect();
        let value_norms: Vec<f32> = tiers.iter().map(|(_, n)| *n).collect();
        let display_value = match &self.nam_model {
            Some(m) if !m.is_slimmable() => Some("Full (fixed)".into()),
            Some(m) => value_strings.get(m.active_tier_index()).cloned(),
            None => Some(if self.params[5] <= 0.5 { "Lite".into() } else { "Full".into() }),
        };
        vec![
            ParameterDescriptor { index: 0, name: "Input / Gain".into(), min: 0.0, max: 100.0, default_value: 0.4, value: self.params[0], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Bass".into(), min: -10.0, max: 10.0, default_value: 0.5, value: self.params[1], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Mid".into(), min: -10.0, max: 10.0, default_value: 0.52, value: self.params[2], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 3, name: "Treble".into(), min: -10.0, max: 10.0, default_value: 0.55, value: self.params[3], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 4, name: "Master".into(), min: -18.0, max: 6.0, default_value: 0.55, value: self.params[4], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor {
                index: 5,
                name: "Quality".into(),
                min: 0.0,
                max: 1.0,
                default_value: 1.0,
                value: self.params[5],
                unit: "".into(),
                is_toggle: false,
                kind: "choice".into(),
                value_strings,
                value_norms,
                display_value,
            },
        ]
    }

    fn set_file(&mut self, path: &str) -> Result<()> {
        if path.trim().is_empty() {
            self.nam_model = None;
            self.file_path = None;
            return Ok(());
        }
        if self.file_path.as_deref() == Some(path) && self.nam_model.is_some() {
            if let Some(ref mut nam) = self.nam_model {
                nam.set_slimmable(self.params[5]);
                nam.reset();
            }
            return Ok(());
        }
        let mut model = NamModel::from_file(path)?;
        model.set_slimmable(self.params[5]);
        self.nam_model = Some(model);
        self.file_path = Some(path.to_string());
        Ok(())
    }

    fn reset(&mut self) {
        self.bass_l.reset(); self.bass_r.reset();
        self.mid_l.reset(); self.mid_r.reset();
        self.treb_l.reset(); self.treb_r.reset();
        if let Some(ref mut nam) = self.nam_model {
            nam.reset();
        }
    }
}

// ---------- 5. Partitioned FFT Impulse Response Cab Loader ----------
const IR_BLOCK: usize = 256;
const IR_FFT: usize = IR_BLOCK * 2;

struct IrConvolver {
    fft: Arc<dyn rustfft::Fft<f32>>,
    ifft: Arc<dyn rustfft::Fft<f32>>,
    ir_parts: Vec<Vec<Complex<f32>>>,
    fdl: Vec<Vec<Complex<f32>>>,
    fdl_pos: usize,
    in_buf: Vec<f32>,
    in_pos: usize,
    overlap: Vec<f32>,
    out_buf: Vec<f32>,
    scratch: Vec<Complex<f32>>,
    accum: Vec<Complex<f32>>,
    fft_scratch: Vec<Complex<f32>>,
}

impl IrConvolver {
    fn from_samples(ir: &[f32]) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(IR_FFT);
        let ifft = planner.plan_fft_inverse(IR_FFT);

        // Cap IR length at ~2048 samples (~42ms, covers standard 1024/2048 cab IRs with low CPU)
        let max_len = ir.len().min(4096).max(1);
        let num_parts = (max_len + IR_BLOCK - 1) / IR_BLOCK;
        let mut ir_parts = Vec::with_capacity(num_parts);
        let norm = 1.0 / (IR_FFT as f32);

        for p in 0..num_parts {
            let mut block = vec![Complex::new(0.0, 0.0); IR_FFT];
            let start = p * IR_BLOCK;
            let end = (start + IR_BLOCK).min(max_len);
            for (i, &s) in ir[start..end].iter().enumerate() {
                block[i] = Complex::new(s * norm, 0.0);
            }
            fft.process(&mut block);
            ir_parts.push(block);
        }

        let fdl = vec![vec![Complex::new(0.0, 0.0); IR_FFT]; num_parts];
        let fft_scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        Self {
            fft,
            ifft,
            ir_parts,
            fdl,
            fdl_pos: 0,
            in_buf: vec![0.0; IR_BLOCK],
            in_pos: 0,
            overlap: vec![0.0; IR_BLOCK],
            out_buf: vec![0.0; IR_BLOCK],
            scratch: vec![Complex::new(0.0, 0.0); IR_FFT],
            accum: vec![Complex::new(0.0, 0.0); IR_FFT],
            fft_scratch: vec![Complex::new(0.0, 0.0); fft_scratch_len],
        }
    }

    fn process_sample(&mut self, x: f32) -> f32 {
        let y = self.out_buf[self.in_pos];
        self.in_buf[self.in_pos] = x;
        self.in_pos += 1;

        if self.in_pos == IR_BLOCK {
            self.in_pos = 0;
            // FFT current input block (zero-padded to IR_FFT)
            let slot = &mut self.fdl[self.fdl_pos];
            for i in 0..IR_BLOCK {
                slot[i] = Complex::new(self.in_buf[i], 0.0);
                slot[i + IR_BLOCK] = Complex::new(0.0, 0.0);
            }
            self.fft.process_with_scratch(slot, &mut self.fft_scratch);

            // Multiply-accumulate across partitions
            for c in &mut self.accum {
                *c = Complex::new(0.0, 0.0);
            }
            let num_parts = self.ir_parts.len();
            for p in 0..num_parts {
                let fdl_idx = (self.fdl_pos + num_parts - p) % num_parts;
                let a = &self.fdl[fdl_idx];
                let b = &self.ir_parts[p];
                for k in 0..IR_FFT {
                    self.accum[k] += a[k] * b[k];
                }
            }
            self.scratch.copy_from_slice(&self.accum);
            self.ifft.process_with_scratch(&mut self.scratch, &mut self.fft_scratch);

            for i in 0..IR_BLOCK {
                self.out_buf[i] = self.scratch[i].re + self.overlap[i];
                self.overlap[i] = self.scratch[i + IR_BLOCK].re;
            }
            self.fdl_pos = (self.fdl_pos + 1) % num_parts;
        }
        y
    }

    fn reset(&mut self) {
        self.in_buf.fill(0.0);
        self.overlap.fill(0.0);
        self.out_buf.fill(0.0);
        for slot in &mut self.fdl {
            slot.fill(Complex::new(0.0, 0.0));
        }
        self.in_pos = 0;
        self.fdl_pos = 0;
    }
}

struct IrCabLoader {
    sr: f32,
    params: [f32; 3], // 0: low_cut, 1: high_cut, 2: level
    lp_l: Biquad,
    lp_r: Biquad,
    hp_l: Biquad,
    hp_r: Biquad,
    cab_res_l: Biquad,
    cab_res_r: Biquad,
    conv_l: Option<IrConvolver>,
    conv_r: Option<IrConvolver>,
    file_path: Option<String>,
}

impl IrCabLoader {
    fn new(sr: f32) -> Self {
        let mut s = Self {
            sr,
            params: [0.15, 0.45, 0.5],
            lp_l: Biquad::default(),
            lp_r: Biquad::default(),
            hp_l: Biquad::default(),
            hp_r: Biquad::default(),
            cab_res_l: Biquad::default(),
            cab_res_r: Biquad::default(),
            conv_l: None,
            conv_r: None,
            file_path: None,
        };
        s.update_filters();
        s
    }

    fn update_filters(&mut self) {
        let hp_hz = 40.0 + self.params[0] * 360.0;
        let lp_hz = 2500.0 + self.params[1] * 11500.0;
        self.hp_l.set_params(BiquadMode::LowCut, self.sr, hp_hz, 0.7, 0.0);
        self.hp_r.set_params(BiquadMode::LowCut, self.sr, hp_hz, 0.7, 0.0);
        self.lp_l.set_params(BiquadMode::HighCut, self.sr, lp_hz, 0.85, 0.0);
        self.lp_r.set_params(BiquadMode::HighCut, self.sr, lp_hz, 0.85, 0.0);
        self.cab_res_l.set_params(BiquadMode::Peak, self.sr, 115.0, 1.4, 3.5);
        self.cab_res_r.set_params(BiquadMode::Peak, self.sr, 115.0, 1.4, 3.5);
    }
}

impl AudioProcessor for IrCabLoader {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let level = db_to_lin(-12.0 + self.params[2] * 24.0);
        for i in 0..in_l.len() {
            let (mut l, mut r) = if let (Some(cl), Some(cr)) = (&mut self.conv_l, &mut self.conv_r) {
                (cl.process_sample(in_l[i]), cr.process_sample(in_r[i]))
            } else {
                // Synthetic 4x12 speaker voicing fallback when no .wav IR is loaded yet
                (self.cab_res_l.process(in_l[i]), self.cab_res_r.process(in_r[i]))
            };
            l = self.lp_l.process(self.hp_l.process(l)) * level;
            r = self.lp_r.process(self.hp_r.process(r)) * level;
            out_l[i] = l;
            out_r[i] = r;
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() {
            self.params[index] = value.clamp(0.0, 1.0);
            if index <= 1 { self.update_filters(); }
        }
    }

    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Low Cut".into(), min: 40.0, max: 400.0, default_value: 0.15, value: self.params[0], unit: "Hz".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "High Cut".into(), min: 2500.0, max: 14000.0, default_value: 0.45, value: self.params[1], unit: "Hz".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Level".into(), min: -12.0, max: 12.0, default_value: 0.5, value: self.params[2], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }

    fn set_file(&mut self, path: &str) -> Result<()> {
        if path.trim().is_empty() {
            self.conv_l = None;
            self.conv_r = None;
            self.file_path = None;
            return Ok(());
        }
        if self.file_path.as_deref() == Some(path) && self.conv_l.is_some() {
            if let Some(c) = &mut self.conv_l { c.reset(); }
            if let Some(c) = &mut self.conv_r { c.reset(); }
            return Ok(());
        }
        let mut reader = hound::WavReader::open(path)?;
        let spec = reader.spec();
        let channels = spec.channels.max(1) as usize;
        let samples: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => reader.samples::<f32>().filter_map(|s| s.ok()).collect(),
            hound::SampleFormat::Int => {
                let scale = (1_i64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
                reader.samples::<i32>().filter_map(|s| s.ok()).map(|s| s as f32 / scale).collect()
            }
        };
        let mut ir_l = Vec::with_capacity(samples.len() / channels);
        let mut ir_r = Vec::with_capacity(samples.len() / channels);
        for chunk in samples.chunks(channels) {
            ir_l.push(chunk[0]);
            ir_r.push(*chunk.get(1).unwrap_or(&chunk[0]));
        }
        self.conv_l = Some(IrConvolver::from_samples(&ir_l));
        self.conv_r = Some(IrConvolver::from_samples(&ir_r));
        self.file_path = Some(path.to_string());
        Ok(())
    }

    fn reset(&mut self) {
        self.lp_l.reset(); self.lp_r.reset();
        self.hp_l.reset(); self.hp_r.reset();
        if let Some(c) = &mut self.conv_l { c.reset(); }
        if let Some(c) = &mut self.conv_r { c.reset(); }
    }
}

// ---------- 6. 3-Band Tone Shaper EQ ----------
struct ToneEq3 {
    sr: f32,
    params: [f32; 3], // 0: bass, 1: mid, 2: treble
    b_l: Biquad, b_r: Biquad,
    m_l: Biquad, m_r: Biquad,
    t_l: Biquad, t_r: Biquad,
}

impl ToneEq3 {
    fn new(sr: f32) -> Self {
        let mut s = Self {
            sr,
            params: [0.5, 0.5, 0.5],
            b_l: Biquad::default(), b_r: Biquad::default(),
            m_l: Biquad::default(), m_r: Biquad::default(),
            t_l: Biquad::default(), t_r: Biquad::default(),
        };
        s.update();
        s
    }
    fn update(&mut self) {
        let b = -12.0 + self.params[0] * 24.0;
        let m = -12.0 + self.params[1] * 24.0;
        let t = -12.0 + self.params[2] * 24.0;
        self.b_l.set_params(BiquadMode::LowShelf, self.sr, 180.0, 0.7, b);
        self.b_r.set_params(BiquadMode::LowShelf, self.sr, 180.0, 0.7, b);
        self.m_l.set_params(BiquadMode::Peak, self.sr, 850.0, 1.0, m);
        self.m_r.set_params(BiquadMode::Peak, self.sr, 850.0, 1.0, m);
        self.t_l.set_params(BiquadMode::HighShelf, self.sr, 3400.0, 0.7, t);
        self.t_r.set_params(BiquadMode::HighShelf, self.sr, 3400.0, 0.7, t);
    }
}

impl AudioProcessor for ToneEq3 {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        for i in 0..in_l.len() {
            out_l[i] = self.t_l.process(self.m_l.process(self.b_l.process(in_l[i])));
            out_r[i] = self.t_r.process(self.m_r.process(self.b_r.process(in_r[i])));
        }
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() {
            self.params[index] = value.clamp(0.0, 1.0);
            self.update();
        }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.5) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Bass".into(), min: -12.0, max: 12.0, default_value: 0.5, value: self.params[0], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Mid".into(), min: -12.0, max: 12.0, default_value: 0.5, value: self.params[1], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Treble".into(), min: -12.0, max: 12.0, default_value: 0.5, value: self.params[2], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) {
        self.b_l.reset(); self.b_r.reset();
        self.m_l.reset(); self.m_r.reset();
        self.t_l.reset(); self.t_r.reset();
    }
}

// ---------- 7. Dimension Chorus ----------
struct DimensionChorus {
    sr: f32,
    params: [f32; 2], // 0: rate, 1: depth
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    pos: usize,
    phase: f32,
}

impl DimensionChorus {
    fn new(sr: f32) -> Self {
        let len = (sr * 0.05) as usize + 16;
        Self { sr, params: [0.3, 0.5], buf_l: vec![0.0; len], buf_r: vec![0.0; len], pos: 0, phase: 0.0 }
    }
}

impl AudioProcessor for DimensionChorus {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let rate_hz = 0.15 + self.params[0] * 3.5;
        let depth_ms = 1.0 + self.params[1] * 8.0;
        let base_ms = 7.0;
        let len = self.buf_l.len();
        let d_phase = 2.0 * PI * rate_hz / self.sr;

        for i in 0..in_l.len() {
            self.buf_l[self.pos] = in_l[i];
            self.buf_r[self.pos] = in_r[i];

            let lfo_l = self.phase.sin();
            let lfo_r = (self.phase + PI * 0.5).sin();
            self.phase = (self.phase + d_phase) % (2.0 * PI);

            let del_l = ((base_ms + depth_ms * lfo_l) * 0.001 * self.sr).clamp(1.0, (len - 2) as f32);
            let del_r = ((base_ms + depth_ms * lfo_r) * 0.001 * self.sr).clamp(1.0, (len - 2) as f32);

            let r_l = read_linear(&self.buf_l, self.pos, del_l);
            let r_r = read_linear(&self.buf_r, self.pos, del_r);
            out_l[i] = 0.65 * in_l[i] + 0.55 * r_l;
            out_r[i] = 0.65 * in_r[i] + 0.55 * r_r;
            self.pos = (self.pos + 1) % len;
        }
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() { self.params[index] = value.clamp(0.0, 1.0); }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Rate".into(), min: 0.15, max: 3.65, default_value: 0.3, value: self.params[0], unit: "Hz".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Depth".into(), min: 0.0, max: 100.0, default_value: 0.5, value: self.params[1], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) { self.buf_l.fill(0.0); self.buf_r.fill(0.0); }
}

// ---------- 8. Stereo Tape Echo ----------
struct TapeEcho {
    sr: f32,
    params: [f32; 3], // 0: time, 1: feedback, 2: tone
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    pos: usize,
    lp_l: f32,
    lp_r: f32,
}

impl TapeEcho {
    fn new(sr: f32) -> Self {
        let len = (sr * 1.5) as usize + 16;
        Self { sr, params: [0.42, 0.38, 0.55], buf_l: vec![0.0; len], buf_r: vec![0.0; len], pos: 0, lp_l: 0.0, lp_r: 0.0 }
    }
}

impl AudioProcessor for TapeEcho {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let time_ms = 60.0 + self.params[0] * 1140.0;
        let fb = self.params[1] * 0.88;
        let coeff = 0.08 + self.params[2] * 0.72;
        let len = self.buf_l.len();
        let del_l = (time_ms * 0.001 * self.sr).clamp(1.0, (len - 2) as f32);
        let del_r = (time_ms * 0.001 * 0.75 * self.sr).clamp(1.0, (len - 2) as f32); // Dotted-eighth stereo offset

        for i in 0..in_l.len() {
            let tap_l = read_linear(&self.buf_l, self.pos, del_l);
            let tap_r = read_linear(&self.buf_r, self.pos, del_r);
            self.lp_l += coeff * (tap_l - self.lp_l);
            self.lp_r += coeff * (tap_r - self.lp_r);
            self.buf_l[self.pos] = (in_l[i] + self.lp_l * fb).tanh();
            self.buf_r[self.pos] = (in_r[i] + self.lp_r * fb).tanh();
            out_l[i] = self.lp_l;
            out_r[i] = self.lp_r;
            self.pos = (self.pos + 1) % len;
        }
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() { self.params[index] = value.clamp(0.0, 1.0); }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Time".into(), min: 60.0, max: 1200.0, default_value: 0.42, value: self.params[0], unit: "ms".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Feedback".into(), min: 0.0, max: 88.0, default_value: 0.38, value: self.params[1], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Tone".into(), min: 0.0, max: 100.0, default_value: 0.55, value: self.params[2], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) { self.buf_l.fill(0.0); self.buf_r.fill(0.0); self.lp_l = 0.0; self.lp_r = 0.0; }
}

// ---------- 9. Studio Plate Reverb (Freeverb-inspired stereo FDN) ----------
struct Comb { buf: Vec<f32>, idx: usize, filter: f32 }
impl Comb {
    fn new(len: usize) -> Self { Self { buf: vec![0.0; len.max(8)], idx: 0, filter: 0.0 } }
    #[inline]
    fn process(&mut self, x: f32, fb: f32, damp: f32) -> f32 {
        let out = self.buf[self.idx];
        self.filter = out * (1.0 - damp) + self.filter * damp;
        self.buf[self.idx] = x + self.filter * fb;
        self.idx = (self.idx + 1) % self.buf.len();
        out
    }
    fn reset(&mut self) { self.buf.fill(0.0); self.filter = 0.0; }
}

struct Allpass { buf: Vec<f32>, idx: usize }
impl Allpass {
    fn new(len: usize) -> Self { Self { buf: vec![0.0; len.max(8)], idx: 0 } }
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let buf_out = self.buf[self.idx];
        let out = -x + buf_out;
        self.buf[self.idx] = x + buf_out * 0.5;
        self.idx = (self.idx + 1) % self.buf.len();
        out
    }
    fn reset(&mut self) { self.buf.fill(0.0); }
}

struct StudioPlate {
    params: [f32; 2], // 0: decay, 1: damping
    combs_l: [Comb; 4],
    combs_r: [Comb; 4],
    ap_l: [Allpass; 2],
    ap_r: [Allpass; 2],
}

impl StudioPlate {
    fn new(sr: f32) -> Self {
        let scale = sr / 44100.0;
        let sc = |n: usize| ((n as f32) * scale) as usize;
        Self {
            params: [0.55, 0.45],
            combs_l: [Comb::new(sc(1116)), Comb::new(sc(1188)), Comb::new(sc(1277)), Comb::new(sc(1356))],
            combs_r: [Comb::new(sc(1139)), Comb::new(sc(1211)), Comb::new(sc(1300)), Comb::new(sc(1379))],
            ap_l: [Allpass::new(sc(556)), Allpass::new(sc(441))],
            ap_r: [Allpass::new(sc(579)), Allpass::new(sc(464))],
        }
    }
}

impl AudioProcessor for StudioPlate {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let fb = 0.70 + self.params[0] * 0.25;
        let damp = 0.10 + self.params[1] * 0.65;
        for i in 0..in_l.len() {
            let mono = (in_l[i] + in_r[i]) * 0.15;
            let mut l = 0.0;
            let mut r = 0.0;
            for c in &mut self.combs_l { l += c.process(mono, fb, damp); }
            for c in &mut self.combs_r { r += c.process(mono, fb, damp); }
            for a in &mut self.ap_l { l = a.process(l); }
            for a in &mut self.ap_r { r = a.process(r); }
            out_l[i] = l;
            out_r[i] = r;
        }
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() { self.params[index] = value.clamp(0.0, 1.0); }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Decay".into(), min: 0.0, max: 100.0, default_value: 0.55, value: self.params[0], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Damping".into(), min: 0.0, max: 100.0, default_value: 0.45, value: self.params[1], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) {
        for c in &mut self.combs_l { c.reset(); }
        for c in &mut self.combs_r { c.reset(); }
        for a in &mut self.ap_l { a.reset(); }
        for a in &mut self.ap_r { a.reset(); }
    }
}

// ---------- 10. Volume / Expression Pedal ----------
struct VolumePedal {
    params: [f32; 2], // 0: volume, 1: min_level
    smoothed: f32,
}

impl VolumePedal {
    fn new() -> Self { Self { params: [1.0, 0.0], smoothed: 1.0 } }
}

impl AudioProcessor for VolumePedal {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let min_l = self.params[1];
        let target = min_l + (1.0 - min_l) * (self.params[0] * self.params[0]);
        for i in 0..in_l.len() {
            self.smoothed = self.smoothed * 0.995 + target * 0.005;
            out_l[i] = in_l[i] * self.smoothed;
            out_r[i] = in_r[i] * self.smoothed;
        }
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() { self.params[index] = value.clamp(0.0, 1.0); }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Pedal".into(), min: 0.0, max: 100.0, default_value: 1.0, value: self.params[0], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Min Level".into(), min: 0.0, max: 100.0, default_value: 0.0, value: self.params[1], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) { self.smoothed = self.params[0]; }
}

// ---------- 11. Signal Splitter Routing Block ----------
// Params: 0 = Mode (0: Y-Split, 0.33: A/B Balance, 0.67: Crossover, 1.0: L/R Split),
//         1 = A/B Balance (0..1), 2 = Crossover Freq (80..4000 Hz)
struct SignalSplitterBlock {
    params: [f32; 3],
}

impl SignalSplitterBlock {
    fn new() -> Self {
        Self { params: [0.0, 0.5, 0.082] } // Y-Split, 50/50, ~400 Hz
    }
}

impl AudioProcessor for SignalSplitterBlock {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        // Actual dual-lane splitting is executed directly by DspGraph using these parameter values.
        let n = in_l.len().min(out_l.len());
        out_l[..n].copy_from_slice(&in_l[..n]);
        out_r[..n].copy_from_slice(&in_r[..n]);
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() { self.params[index] = value.clamp(0.0, 1.0); }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Mode".into(), min: 0.0, max: 3.0, default_value: 0.0, value: self.params[0], unit: "mode".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "A/B Balance".into(), min: 0.0, max: 100.0, default_value: 0.5, value: self.params[1], unit: "%".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Crossover".into(), min: 80.0, max: 4000.0, default_value: 0.082, value: self.params[2], unit: "Hz".into(), is_toggle: false, ..ParameterDescriptor::default() },
        ]
    }
    fn reset(&mut self) {}
}

// ---------- 12. Signal Mixer Block ----------
// Params: 0 = Path A Level (-48..+6 dB), 1 = Path A Pan (-1..+1),
//         2 = Path B Level (-48..+6 dB), 3 = Path B Pan (-1..+1),
//         4 = Invert Path B Phase (0/1 toggle)
struct SignalMixerBlock {
    params: [f32; 5],
}

impl SignalMixerBlock {
    fn new() -> Self {
        // Default: 0 dB (48/54 = 0.8889), Center pan (0.5), Phase normal (0.0)
        Self { params: [48.0 / 54.0, 0.5, 48.0 / 54.0, 0.5, 0.0] }
    }
}

impl AudioProcessor for SignalMixerBlock {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        // Actual dual-lane mixing is executed directly by DspGraph using these parameter values.
        let n = in_l.len().min(out_l.len());
        out_l[..n].copy_from_slice(&in_l[..n]);
        out_r[..n].copy_from_slice(&in_r[..n]);
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if index < self.params.len() { self.params[index] = value.clamp(0.0, 1.0); }
    }
    fn get_param(&self, index: usize) -> f32 { self.params.get(index).copied().unwrap_or(0.0) }
    fn parameters(&self) -> Vec<ParameterDescriptor> {
        vec![
            ParameterDescriptor { index: 0, name: "Path A Level".into(), min: -48.0, max: 6.0, default_value: 48.0 / 54.0, value: self.params[0], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 1, name: "Path A Pan".into(), min: -100.0, max: 100.0, default_value: 0.5, value: self.params[1], unit: "".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 2, name: "Path B Level".into(), min: -48.0, max: 6.0, default_value: 48.0 / 54.0, value: self.params[2], unit: "dB".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor { index: 3, name: "Path B Pan".into(), min: -100.0, max: 100.0, default_value: 0.5, value: self.params[3], unit: "".into(), is_toggle: false, ..ParameterDescriptor::default() },
            ParameterDescriptor {
                index: 4,
                name: "Phase B Inv".into(),
                min: 0.0,
                max: 1.0,
                default_value: 0.0,
                value: self.params[4],
                unit: "".into(),
                is_toggle: true,
                kind: "toggle".into(),
                ..ParameterDescriptor::default()
            },
        ]
    }
    fn reset(&mut self) {}
}

#[inline]
fn read_linear(buf: &[f32], write_pos: usize, delay_samples: f32) -> f32 {
    let len = buf.len();
    let d_int = delay_samples.floor() as usize;
    let frac = delay_samples - d_int as f32;
    let i0 = (write_pos + len - d_int) % len;
    let i1 = (write_pos + len - d_int - 1) % len;
    buf[i0] * (1.0 - frac) + buf[i1] * frac
}
