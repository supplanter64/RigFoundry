//! Space Designer–inspired Stereo Partitioned Convolution Reverb (`builtin:conv_reverb`).
//!
//! Features:
//! - 2-stage amortized non-uniform partitioned FFT convolution (128-sample head + 2048-sample
//!   amortized tail) for flat real-time CPU with zero xrun spikes even on 32-sample buffers.
//! - Native `.wav`, `.aif`/`.aiff`, and Apple Space Designer `.SDIR` (AIFF / AIFC `in24`/`NONE`)
//!   impulse response loading with automatic sample-rate resampling.
//! - 7 built-in deterministic studio & cosmic spaces (Large Hall, Studio Room, Vintage Plate,
//!   Combo Spring, Cathedral, Ambient Chamber, Another World) so it sounds lush with zero external files.
//! - Zero-allocation real-time Length/Decay envelope shaping, Pre-Delay, Low/High Cut & Shelves,
//!   Shimmer, Valhalla-style pre/post wet Modulation (Mod Depth & Mod Rate), Stereo Width, Reverse IR,
//!   and Dry/Wet Mix, plus a 128-point stereo IR waveform preview.

use crate::biquad::{BiquadMode, SmoothedBiquad};
use crate::graph::AudioProcessor;
use anyhow::{anyhow, Context, Result};
use rig_core::{IrPreviewInfo, ParameterDescriptor};
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::f32::consts::PI;
use std::fs;
use std::path::Path;
use std::sync::Arc;

const HEAD_BLOCK: usize = 128;
const HEAD_FFT: usize = HEAD_BLOCK * 2; // 256
const HEAD_BINS: usize = HEAD_FFT / 2 + 1; // 129
const HEAD_PARTS: usize = 31; // 31 * 128 = 3968 samples
const HEAD_SAMPLES: usize = HEAD_PARTS * HEAD_BLOCK; // 3968

const TAIL_BLOCK: usize = 2048;
const TAIL_FFT: usize = TAIL_BLOCK * 2; // 4096
const TAIL_BINS: usize = TAIL_FFT / 2 + 1; // 2049
const TAIL_SUBSTEPS: usize = TAIL_BLOCK / HEAD_BLOCK; // 16

const MAX_IR_SECS: f32 = 10.0;
const MAX_PREDELAY_MS: f32 = 250.0;
const PREVIEW_POINTS: usize = 128;

pub const BUILTIN_SPACES: &[&str] = &[
    "Large Hall",
    "Studio Room",
    "Vintage Plate",
    "Combo Spring",
    "Cathedral",
    "Ambient Chamber",
    "Another World",
];

#[inline]
fn db_to_lin(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Precomputed frequency-domain IR partitions for one mono channel.
struct ConvolverKernel {
    total_len: usize,
    head_parts: Vec<Vec<Complex<f32>>>, // up to HEAD_PARTS, each len HEAD_BINS
    tail_parts: Vec<Vec<Complex<f32>>>, // each len TAIL_BINS
}

impl ConvolverKernel {
    fn from_samples(
        ir: &[f32],
        head_fft: &Arc<dyn Fft<f32>>,
        tail_fft: &Arc<dyn Fft<f32>>,
    ) -> Self {
        let total_len = ir.len().max(1);
        let head_len = total_len.min(HEAD_SAMPLES);
        let num_head = (head_len + HEAD_BLOCK - 1) / HEAD_BLOCK;
        let head_norm = 1.0 / (HEAD_FFT as f32);
        let mut head_parts = Vec::with_capacity(num_head);
        let mut scratch = vec![Complex::new(0.0, 0.0); HEAD_FFT];
        for p in 0..num_head {
            scratch.fill(Complex::new(0.0, 0.0));
            let start = p * HEAD_BLOCK;
            let end = (start + HEAD_BLOCK).min(head_len);
            for (i, &s) in ir[start..end].iter().enumerate() {
                scratch[i] = Complex::new(s * head_norm, 0.0);
            }
            head_fft.process(&mut scratch);
            head_parts.push(scratch[..HEAD_BINS].to_vec());
        }

        let mut tail_parts = Vec::new();
        if total_len > HEAD_SAMPLES {
            let tail_slice = &ir[HEAD_SAMPLES..total_len];
            let num_tail = (tail_slice.len() + TAIL_BLOCK - 1) / TAIL_BLOCK;
            let tail_norm = 1.0 / (TAIL_FFT as f32);
            tail_parts.reserve(num_tail);
            let mut t_scratch = vec![Complex::new(0.0, 0.0); TAIL_FFT];
            for p in 0..num_tail {
                t_scratch.fill(Complex::new(0.0, 0.0));
                let start = p * TAIL_BLOCK;
                let end = (start + TAIL_BLOCK).min(tail_slice.len());
                for (i, &s) in tail_slice[start..end].iter().enumerate() {
                    t_scratch[i] = Complex::new(s * tail_norm, 0.0);
                }
                tail_fft.process(&mut t_scratch);
                tail_parts.push(t_scratch[..TAIL_BINS].to_vec());
            }
        }

        Self {
            total_len,
            head_parts,
            tail_parts,
        }
    }
}

/// Real-time 2-stage amortized non-uniform partitioned FFT convolver (mono channel).
///
/// Exact latency: `HEAD_BLOCK` (128 samples).
/// Head partitions (`128` samples) cover `ir[0..3968]`; amortized tail partitions (`2048` samples,
/// spread evenly across 16 substeps of 128 samples) cover `ir[3968..]`.
pub struct PartitionedConvolver {
    head_fft: Arc<dyn Fft<f32>>,
    head_ifft: Arc<dyn Fft<f32>>,
    head_scratch: Vec<Complex<f32>>,
    head_fft_scratch: Vec<Complex<f32>>,
    head_accum: Vec<Complex<f32>>,
    head_fdl: Vec<Vec<Complex<f32>>>, // always HEAD_PARTS slots of HEAD_BINS
    head_fdl_pos: usize,
    head_in: [f32; HEAD_BLOCK],
    head_overlap: [f32; HEAD_BLOCK],
    head_out: [f32; HEAD_BLOCK],
    head_pos: usize,

    tail_fft: Arc<dyn Fft<f32>>,
    tail_ifft: Arc<dyn Fft<f32>>,
    tail_scratch: Vec<Complex<f32>>,
    tail_fft_scratch: Vec<Complex<f32>>,
    tail_accum: Vec<Complex<f32>>,
    tail_fdl: Vec<Vec<Complex<f32>>>, // ring of length max(1, num_tail_parts)
    tail_fdl_pos: usize,
    tail_fdl_active_idx: usize,
    tail_in: Vec<f32>,
    tail_overlap: Vec<f32>,
    tail_out: Vec<f32>,
    tail_next_out: Vec<f32>,
    tail_pos: usize,
    tail_substep: usize,
    tail_has_work: bool,

    kernel: ConvolverKernel,
}

impl PartitionedConvolver {
    fn new_with_planners(
        ir: &[f32],
        head_fft: Arc<dyn Fft<f32>>,
        head_ifft: Arc<dyn Fft<f32>>,
        tail_fft: Arc<dyn Fft<f32>>,
        tail_ifft: Arc<dyn Fft<f32>>,
    ) -> Self {
        let kernel = ConvolverKernel::from_samples(ir, &head_fft, &tail_fft);
        let head_fft_scratch_len = head_fft
            .get_inplace_scratch_len()
            .max(head_ifft.get_inplace_scratch_len());
        let tail_fft_scratch_len = tail_fft
            .get_inplace_scratch_len()
            .max(tail_ifft.get_inplace_scratch_len());
        let tail_slots = kernel.tail_parts.len().max(1);

        Self {
            head_fft,
            head_ifft,
            head_scratch: vec![Complex::new(0.0, 0.0); HEAD_FFT],
            head_fft_scratch: vec![Complex::new(0.0, 0.0); head_fft_scratch_len],
            head_accum: vec![Complex::new(0.0, 0.0); HEAD_BINS],
            head_fdl: vec![vec![Complex::new(0.0, 0.0); HEAD_BINS]; HEAD_PARTS],
            head_fdl_pos: 0,
            head_in: [0.0; HEAD_BLOCK],
            head_overlap: [0.0; HEAD_BLOCK],
            head_out: [0.0; HEAD_BLOCK],
            head_pos: 0,

            tail_fft,
            tail_ifft,
            tail_scratch: vec![Complex::new(0.0, 0.0); TAIL_FFT],
            tail_fft_scratch: vec![Complex::new(0.0, 0.0); tail_fft_scratch_len],
            tail_accum: vec![Complex::new(0.0, 0.0); TAIL_BINS],
            tail_fdl: vec![vec![Complex::new(0.0, 0.0); TAIL_BINS]; tail_slots],
            tail_fdl_pos: 0,
            tail_fdl_active_idx: 0,
            tail_in: vec![0.0; TAIL_BLOCK],
            tail_overlap: vec![0.0; TAIL_BLOCK],
            tail_out: vec![0.0; TAIL_BLOCK],
            tail_next_out: vec![0.0; TAIL_BLOCK],
            tail_pos: 0,
            tail_substep: 0,
            tail_has_work: false,

            kernel,
        }
    }

    pub fn from_samples(ir: &[f32]) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let head_fft = planner.plan_fft_forward(HEAD_FFT);
        let head_ifft = planner.plan_fft_inverse(HEAD_FFT);
        let tail_fft = planner.plan_fft_forward(TAIL_FFT);
        let tail_ifft = planner.plan_fft_inverse(TAIL_FFT);
        Self::new_with_planners(ir, head_fft, head_ifft, tail_fft, tail_ifft)
    }

    fn set_kernel(&mut self, kernel: ConvolverKernel) {
        let needed_tail = kernel.tail_parts.len().max(1);
        if self.tail_fdl.len() != needed_tail {
            self.tail_fdl = vec![vec![Complex::new(0.0, 0.0); TAIL_BINS]; needed_tail];
        } else {
            for slot in &mut self.tail_fdl {
                slot.fill(Complex::new(0.0, 0.0));
            }
        }
        self.kernel = kernel;
        self.reset();
    }

    #[inline]
    fn partition_envelope_weight(part_start: usize, part_len: usize, total_len: usize, length_frac: f32) -> f32 {
        if length_frac >= 0.999 || total_len == 0 {
            return 1.0;
        }
        let cutoff = (total_len as f32 * length_frac).max(HEAD_BLOCK as f32);
        let mid = part_start as f32 + 0.5 * part_len as f32;
        if mid >= cutoff {
            return 0.0;
        }
        let fade_start = cutoff * 0.62;
        if mid <= fade_start {
            return 1.0;
        }
        let u = ((mid - fade_start) / (cutoff - fade_start).max(1.0)).clamp(0.0, 1.0);
        // Smooth raised-cosine decay curve
        0.5 * (1.0 + (PI * u).cos())
    }

    #[inline]
    pub fn process_sample(&mut self, x: f32, length_frac: f32) -> f32 {
        let y = self.head_out[self.head_pos] + self.tail_out[self.tail_pos];

        self.head_in[self.head_pos] = x;
        self.head_pos += 1;

        self.tail_in[self.tail_pos] = x;
        self.tail_pos += 1;

        if self.head_pos == HEAD_BLOCK {
            self.head_pos = 0;
            self.run_head_block(length_frac);

            if !self.kernel.tail_parts.is_empty() {
                // Step amortized tail MAC work across the 16 substeps of the current 2048-sample cycle.
                if self.tail_has_work {
                    self.run_tail_substep(self.tail_substep, length_frac);
                }
                self.tail_substep += 1;

                if self.tail_pos == TAIL_BLOCK {
                    self.tail_pos = 0;
                    self.tail_substep = 0;
                    // Publish the completed amortized tail output for the upcoming 2048 samples.
                    if self.tail_has_work {
                        std::mem::swap(&mut self.tail_out, &mut self.tail_next_out);
                    }
                    // Forward FFT the just-completed 2048-sample input block and queue its amortized MACs.
                    self.push_tail_input_block();
                    self.tail_has_work = true;
                }
            } else if self.tail_pos == TAIL_BLOCK {
                self.tail_pos = 0;
                self.tail_substep = 0;
            }
        }

        y
    }

    fn run_head_block(&mut self, length_frac: f32) {
        let num_parts = self.kernel.head_parts.len();
        if num_parts == 0 {
            self.head_out.fill(0.0);
            return;
        }

        for i in 0..HEAD_BLOCK {
            self.head_scratch[i] = Complex::new(self.head_in[i], 0.0);
            self.head_scratch[i + HEAD_BLOCK] = Complex::new(0.0, 0.0);
        }
        self.head_fft
            .process_with_scratch(&mut self.head_scratch, &mut self.head_fft_scratch);
        self.head_fdl[self.head_fdl_pos].copy_from_slice(&self.head_scratch[..HEAD_BINS]);

        self.head_accum.fill(Complex::new(0.0, 0.0));
        let fdl_len = self.head_fdl.len();
        let total_len = self.kernel.total_len;

        for p in 0..num_parts {
            let w = Self::partition_envelope_weight(p * HEAD_BLOCK, HEAD_BLOCK, total_len, length_frac);
            if w <= 1e-4 {
                break;
            }
            let fdl_idx = (self.head_fdl_pos + fdl_len - p) % fdl_len;
            let a = &self.head_fdl[fdl_idx];
            let b = &self.kernel.head_parts[p];
            if (w - 1.0).abs() < 1e-4 {
                for k in 0..HEAD_BINS {
                    self.head_accum[k] += a[k] * b[k];
                }
            } else {
                for k in 0..HEAD_BINS {
                    self.head_accum[k] += a[k] * b[k] * w;
                }
            }
        }

        // Mirror conjugate-symmetric bins for real inverse FFT
        self.head_scratch[..HEAD_BINS].copy_from_slice(&self.head_accum);
        for k in 1..(HEAD_FFT / 2) {
            self.head_scratch[HEAD_FFT - k] = self.head_accum[k].conj();
        }
        self.head_ifft
            .process_with_scratch(&mut self.head_scratch, &mut self.head_fft_scratch);

        for i in 0..HEAD_BLOCK {
            self.head_out[i] = self.head_scratch[i].re + self.head_overlap[i];
            self.head_overlap[i] = self.head_scratch[i + HEAD_BLOCK].re;
        }
        self.head_fdl_pos = (self.head_fdl_pos + 1) % fdl_len;
    }

    fn push_tail_input_block(&mut self) {
        let fdl_len = self.tail_fdl.len();
        for i in 0..TAIL_BLOCK {
            self.tail_scratch[i] = Complex::new(self.tail_in[i], 0.0);
            self.tail_scratch[i + TAIL_BLOCK] = Complex::new(0.0, 0.0);
        }
        self.tail_fft
            .process_with_scratch(&mut self.tail_scratch, &mut self.tail_fft_scratch);
        self.tail_fdl[self.tail_fdl_pos].copy_from_slice(&self.tail_scratch[..TAIL_BINS]);
        self.tail_fdl_active_idx = self.tail_fdl_pos;
        self.tail_fdl_pos = (self.tail_fdl_pos + 1) % fdl_len;
        self.tail_accum.fill(Complex::new(0.0, 0.0));
    }

    fn run_tail_substep(&mut self, substep: usize, length_frac: f32) {
        let num_parts = self.kernel.tail_parts.len();
        if num_parts == 0 {
            return;
        }
        let fdl_len = self.tail_fdl.len();
        let total_len = self.kernel.total_len;

        // Partition range for this substep out of TAIL_SUBSTEPS (16)
        let start = (substep * num_parts) / TAIL_SUBSTEPS;
        let end = ((substep + 1) * num_parts) / TAIL_SUBSTEPS;

        for p in start..end {
            let part_sample_start = HEAD_SAMPLES + p * TAIL_BLOCK;
            let w = Self::partition_envelope_weight(part_sample_start, TAIL_BLOCK, total_len, length_frac);
            if w <= 1e-4 {
                break;
            }
            let fdl_idx = (self.tail_fdl_active_idx + fdl_len - p) % fdl_len;
            let a = &self.tail_fdl[fdl_idx];
            let b = &self.kernel.tail_parts[p];
            if (w - 1.0).abs() < 1e-4 {
                for k in 0..TAIL_BINS {
                    self.tail_accum[k] += a[k] * b[k];
                }
            } else {
                for k in 0..TAIL_BINS {
                    self.tail_accum[k] += a[k] * b[k] * w;
                }
            }
        }

        // Final substep completes inverse FFT into `tail_next_out`
        if substep == TAIL_SUBSTEPS - 1 {
            self.tail_scratch[..TAIL_BINS].copy_from_slice(&self.tail_accum);
            for k in 1..(TAIL_FFT / 2) {
                self.tail_scratch[TAIL_FFT - k] = self.tail_accum[k].conj();
            }
            self.tail_ifft
                .process_with_scratch(&mut self.tail_scratch, &mut self.tail_fft_scratch);

            for i in 0..TAIL_BLOCK {
                self.tail_next_out[i] = self.tail_scratch[i].re + self.tail_overlap[i];
                self.tail_overlap[i] = self.tail_scratch[i + TAIL_BLOCK].re;
            }
        }
    }

    pub fn reset(&mut self) {
        self.head_in.fill(0.0);
        self.head_overlap.fill(0.0);
        self.head_out.fill(0.0);
        self.head_pos = 0;
        self.head_fdl_pos = 0;
        for slot in &mut self.head_fdl {
            slot.fill(Complex::new(0.0, 0.0));
        }
        self.tail_in.fill(0.0);
        self.tail_overlap.fill(0.0);
        self.tail_out.fill(0.0);
        self.tail_next_out.fill(0.0);
        self.tail_pos = 0;
        self.tail_substep = 0;
        self.tail_fdl_pos = 0;
        self.tail_fdl_active_idx = 0;
        self.tail_has_work = false;
        for slot in &mut self.tail_fdl {
            slot.fill(Complex::new(0.0, 0.0));
        }
    }
}

/// Loaded raw stereo IR audio before frequency-domain partitioning.
struct LoadedIr {
    source_name: String,
    is_external: bool,
    source_sample_rate: u32,
    channels: u16,
    samples_l: Vec<f32>,
    samples_r: Vec<f32>,
}

/// Linearly resample a mono channel from `src_sr` to `dst_sr`.
fn resample_mono(input: &[f32], src_sr: u32, dst_sr: u32) -> Vec<f32> {
    if src_sr == dst_sr || src_sr == 0 || dst_sr == 0 || input.is_empty() {
        return input.to_vec();
    }
    let ratio = src_sr as f64 / dst_sr as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    let last = input.len() - 1;
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let a = input[idx];
        let b = input[(idx + 1).min(last)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Normalize stereo reverb IR energy gently so switching between quiet/loud spaces keeps
/// consistent wet loudness without clipping.
fn normalize_reverb_ir(l: &mut [f32], r: &mut [f32]) {
    let mut energy = 0.0_f64;
    let mut peak = 0.0_f32;
    for (&sl, &sr) in l.iter().zip(r.iter()) {
        energy += (sl as f64) * (sl as f64) + (sr as f64) * (sr as f64);
        peak = peak.max(sl.abs()).max(sr.abs());
    }
    let rms_energy = (0.5 * energy).sqrt() as f32;
    if rms_energy < 1e-7 || peak < 1e-7 {
        return;
    }
    // Target broadband wet energy ~0.48 (natural reverb unity gain; prevents clipping on dense chords)
    let mut gain = 0.48 / rms_energy;
    // Also guard against extreme transient peaks
    if peak * gain > 1.25 {
        gain = 1.25 / peak;
    }
    gain = gain.clamp(0.005, 8.0);
    for s in l.iter_mut() {
        *s *= gain;
    }
    for s in r.iter_mut() {
        *s *= gain;
    }
}

/// Parse IEEE 754 80-bit extended-precision float (big-endian) used in AIFF `COMM` chunks.
fn decode_ieee_extended_80(bytes: &[u8]) -> f64 {
    if bytes.len() < 10 {
        return 44100.0;
    }
    let sign = if (bytes[0] & 0x80) != 0 { -1.0 } else { 1.0 };
    let exp = (((bytes[0] & 0x7f) as i32) << 8) | (bytes[1] as i32);
    let mant = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);
    if exp == 0 && mant == 0 {
        return 0.0;
    }
    let val = (mant as f64) * 2.0_f64.powi(exp - 16383 - 63);
    sign * val
}

/// Pure-Rust AIFF / AIFC / Apple Space Designer `.SDIR` PCM loader.
fn load_aiff_or_sdir(path: &Path) -> Result<(u32, u16, Vec<f32>, Vec<f32>)> {
    let data = fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    if data.len() < 12 || &data[0..4] != b"FORM" {
        anyhow::bail!("Not a valid AIFF/SDIR file (missing FORM header)");
    }
    let form_type = &data[8..12];
    let is_aifc = match form_type {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => anyhow::bail!("Unsupported IFF form type {:?}", form_type),
    };

    let mut channels: u16 = 0;
    let mut num_frames: usize = 0;
    let mut bit_depth: u16 = 0;
    let mut sample_rate: u32 = 44100;
    let mut comp_type = *b"NONE";
    let mut ssnd_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let cid = &data[pos..pos + 4];
        let csz = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let body_start = pos + 8;
        let body_end = (body_start + csz).min(data.len());
        let body = &data[body_start..body_end];

        if cid == b"COMM" && body.len() >= 18 {
            channels = u16::from_be_bytes([body[0], body[1]]);
            num_frames = u32::from_be_bytes([body[2], body[3], body[4], body[5]]) as usize;
            bit_depth = u16::from_be_bytes([body[6], body[7]]);
            let sr_f = decode_ieee_extended_80(&body[8..18]);
            if sr_f > 4000.0 && sr_f < 384000.0 {
                sample_rate = sr_f.round() as u32;
            }
            if is_aifc && body.len() >= 22 {
                comp_type.copy_from_slice(&body[18..22]);
            }
        } else if cid == b"SSND" && body.len() >= 8 {
            let offset = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
            let pcm_start = (8 + offset).min(body.len());
            ssnd_slice = Some(&body[pcm_start..]);
        }

        let padded = csz + (csz & 1);
        pos = body_start.saturating_add(padded);
    }

    if channels == 0 {
        anyhow::bail!("AIFF/SDIR missing COMM chunk");
    }
    let pcm = ssnd_slice.ok_or_else(|| anyhow!("AIFF/SDIR missing SSND audio data"))?;

    let is_le = &comp_type == b"sowt";
    let is_float = &comp_type == b"fl32" || &comp_type == b"FL32";
    let is_supported_pcm = matches!(
        &comp_type,
        b"NONE" | b"twos" | b"sowt" | b"in24" | b"in32" | b"fl32" | b"FL32"
    );
    if !is_supported_pcm {
        anyhow::bail!(
            "Unsupported AIFC compression {:?}",
            String::from_utf8_lossy(&comp_type)
        );
    }

    let bytes_per_sample: usize = match bit_depth {
        8 => 1,
        16 => 2,
        24 => 3,
        32 => 4,
        other => anyhow::bail!("Unsupported AIFF bit depth {}", other),
    };
    let ch = channels as usize;
    let frame_bytes = bytes_per_sample * ch;
    if frame_bytes == 0 {
        anyhow::bail!("Invalid AIFF frame size");
    }
    let available_frames = (pcm.len() / frame_bytes).min(num_frames.max(1));

    let decode_sample = |s: &[u8]| -> f32 {
        match (bytes_per_sample, is_float, is_le) {
            (1, false, _) => (s[0] as i8) as f32 / 128.0,
            (2, false, false) => i16::from_be_bytes([s[0], s[1]]) as f32 / 32768.0,
            (2, false, true) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
            (3, false, false) => {
                // Big-endian signed 24-bit PCM (standard AIFF & Apple SDIR in24)
                let v = ((s[0] as i8 as i32) << 16) | ((s[1] as i32) << 8) | (s[2] as i32);
                v as f32 / 8388608.0
            }
            (3, false, true) => {
                let v = ((s[2] as i8 as i32) << 16) | ((s[1] as i32) << 8) | (s[0] as i32);
                v as f32 / 8388608.0
            }
            (4, true, false) => f32::from_be_bytes([s[0], s[1], s[2], s[3]]),
            (4, true, true) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
            (4, false, false) => i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2147483648.0,
            (4, false, true) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2147483648.0,
            _ => 0.0,
        }
    };

    let mut l = Vec::with_capacity(available_frames);
    let mut r = Vec::with_capacity(available_frames);
    for f in 0..available_frames {
        let base = f * frame_bytes;
        let s0 = decode_sample(&pcm[base..base + bytes_per_sample]);
        if ch == 1 {
            l.push(s0);
            r.push(s0);
        } else if ch == 4 {
            // 4-channel true-stereo IR (L->L, L->R, R->L, R->R): fold to rich stereo L/R
            let s1 = decode_sample(&pcm[base + bytes_per_sample..base + 2 * bytes_per_sample]);
            let s2 = decode_sample(&pcm[base + 2 * bytes_per_sample..base + 3 * bytes_per_sample]);
            let s3 = decode_sample(&pcm[base + 3 * bytes_per_sample..base + 4 * bytes_per_sample]);
            l.push(0.5 * (s0 + s2));
            r.push(0.5 * (s1 + s3));
        } else {
            let s1 = decode_sample(&pcm[base + bytes_per_sample..base + 2 * bytes_per_sample]);
            l.push(s0);
            r.push(s1);
        }
    }

    Ok((sample_rate, channels, l, r))
}

fn load_wav_ir(path: &Path) -> Result<(u32, u16, Vec<f32>, Vec<f32>)> {
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("Failed to open WAV IR {}", path.display()))?;
    let spec = reader.spec();
    let ch = spec.channels.max(1) as usize;
    let sr = spec.sample_rate.max(8000);
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(|s| s.ok()).collect(),
        hound::SampleFormat::Int => {
            let scale = (1_i64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
            reader
                .samples::<i32>()
                .filter_map(|s| s.ok())
                .map(|s| s as f32 / scale)
                .collect()
        }
    };
    let frames = samples.len() / ch;
    let mut l = Vec::with_capacity(frames);
    let mut r = Vec::with_capacity(frames);
    for chunk in samples.chunks_exact(ch) {
        if ch == 4 {
            l.push(0.5 * (chunk[0] + chunk[2]));
            r.push(0.5 * (chunk[1] + chunk[3]));
        } else {
            l.push(chunk[0]);
            r.push(*chunk.get(1).unwrap_or(&chunk[0]));
        }
    }
    Ok((sr, spec.channels.max(1), l, r))
}

fn load_reverb_ir_file(path: &Path, target_sr: u32) -> Result<LoadedIr> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let (src_sr, channels, raw_l, raw_r) = match ext.as_str() {
        "sdir" | "aif" | "aiff" | "aifc" => load_aiff_or_sdir(path)?,
        "wav" => load_wav_ir(path)?,
        _ => {
            // Try AIFF/SDIR first if FORM header, otherwise WAV
            load_aiff_or_sdir(path).or_else(|_| load_wav_ir(path))?
        }
    };

    let max_samples = ((MAX_IR_SECS * target_sr as f32) as usize).max(HEAD_BLOCK);
    let mut l = resample_mono(&raw_l, src_sr, target_sr);
    let mut r = resample_mono(&raw_r, src_sr, target_sr);
    if l.len() > max_samples {
        l.truncate(max_samples);
        r.truncate(max_samples);
    }
    if l.is_empty() {
        anyhow::bail!("Impulse response file contains no audio frames");
    }
    normalize_reverb_ir(&mut l, &mut r);

    let source_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Custom IR")
        .to_string();

    Ok(LoadedIr {
        source_name,
        is_external: true,
        source_sample_rate: src_sr,
        channels,
        samples_l: l,
        samples_r: r,
    })
}

/// Generate a realistic, deterministic stereo synthetic IR for one of the built-in studio spaces.
fn synthesize_builtin_space(space_idx: usize, sr: u32) -> LoadedIr {
    let idx = space_idx.min(BUILTIN_SPACES.len() - 1);
    let cosmic_mode = idx == 6;
    let (dur_secs, er_ms, damp_hz, spring_mode, bloom_ms): (f32, f32, f32, bool, f32) = match idx {
        0 => (2.8, 42.0, 5200.0, false, 18.0),   // Large Hall
        1 => (0.95, 22.0, 6800.0, false, 6.0),   // Studio Room
        2 => (2.2, 12.0, 7800.0, false, 4.0),    // Vintage Plate
        3 => (2.4, 30.0, 4400.0, true, 5.0),     // Combo Spring
        4 => (4.6, 65.0, 4100.0, false, 45.0),   // Cathedral
        5 => (3.4, 36.0, 5800.0, false, 28.0),   // Ambient Chamber
        _ => (8.5, 110.0, 3400.0, false, 260.0), // Another World (deep-space cascading bloom)
    };

    let len = ((dur_secs * sr as f32) as usize).max(HEAD_BLOCK * 4);
    let mut l = vec![0.0_f32; len];
    let mut r = vec![0.0_f32; len];

    // Deterministic Xorshift64 PRNG so every load sounds 100% consistent
    let mut seed: u64 =
        0x9E37_79B9_7F4A_7C15 ^ ((idx as u64 + 1).wrapping_mul(0xBF58_476D_1CE4_E5B9));
    let mut next_noise = || -> f32 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        ((seed >> 40) as f32 / ((1u64 << 24) as f32)) * 2.0 - 1.0
    };

    // 1. Distinct stereo early reflections (or warped cascading echo clusters for Another World)
    if cosmic_mode {
        // Warped cascading stereo echo swells (slow-attack multi-tap cloud inspired by deep-space feedback networks)
        let clusters: &[(f32, f32, f32, f32)] = &[
            (0.115, 0.055, 0.52, 0.24),
            (0.245, 0.075, 0.28, 0.62),
            (0.410, 0.095, 0.68, 0.36),
            (0.620, 0.120, 0.40, 0.72),
            (0.890, 0.155, 0.66, 0.52),
            (1.240, 0.195, 0.50, 0.64),
            (1.680, 0.240, 0.54, 0.48),
            (2.220, 0.300, 0.42, 0.46),
        ];
        let mut c_lp_l = 0.0_f32;
        let mut c_lp_r = 0.0_f32;
        let c_alpha = (2.0 * PI * 3200.0 / sr as f32).clamp(0.02, 0.85);
        for &(center_s, width_s, gl, gr) in clusters {
            let center = (center_s * sr as f32) as usize;
            let half_w = ((width_s * sr as f32) as usize).max(64);
            let start = center.saturating_sub(half_w);
            let end = (center + half_w).min(len);
            let span = (end.saturating_sub(start)).max(1) as f32;
            for pos in start..end {
                let u = (pos - start) as f32 / span;
                let win = 0.5 * (1.0 - (2.0 * PI * u).cos()); // smooth Hann cloud
                let nl = next_noise();
                let nr = next_noise();
                c_lp_l += c_alpha * (nl - c_lp_l);
                c_lp_r += c_alpha * (nr - c_lp_r);
                l[pos] += c_lp_l * win * gl * 0.42;
                r[pos] += c_lp_r * win * gr * 0.42;
            }
        }
    } else {
        let er_taps: &[(f32, f32, f32)] = &[
            (0.08, 0.55, 0.25),
            (0.16, -0.22, 0.52),
            (0.27, 0.44, -0.35),
            (0.39, -0.38, 0.41),
            (0.54, 0.34, 0.31),
            (0.68, -0.29, -0.33),
            (0.83, 0.26, -0.24),
            (0.97, -0.21, 0.27),
        ];
        for &(frac, gl, gr) in er_taps {
            let pos = ((frac * er_ms * 0.001) * sr as f32) as usize;
            if pos < len {
                l[pos] += gl * 0.65;
                r[pos] += gr * 0.65;
            }
        }
    }

    // 2. Frequency-dependent exponentially decaying diffused stereo tail
    let decay_k = 6.907755 / dur_secs; // -60 dB at dur_secs
    let bloom_samples = (bloom_ms * 0.001 * sr as f32).max(1.0);
    let base_alpha = (2.0 * PI * damp_hz / sr as f32).clamp(0.02, 0.95);
    let mut lp_l = 0.0_f32;
    let mut lp_r = 0.0_f32;
    let mut lp2_l = 0.0_f32;
    let mut lp2_r = 0.0_f32;

    for i in 0..len {
        let t = i as f32 / sr as f32;
        let atk_lin = (i as f32 / bloom_samples).min(1.0);
        // Smooth S-curve bloom for Another World so chords swell effortlessly into deep space
        let atk = if cosmic_mode {
            atk_lin * atk_lin * (3.0 - 2.0 * atk_lin)
        } else {
            atk_lin
        };
        let env = atk * (-decay_k * t).exp();

        // Progressive high-frequency air absorption along the tail
        let tail_frac = (t / dur_secs).clamp(0.0, 1.0);
        let alpha = (base_alpha * (1.0 - 0.72 * tail_frac)).clamp(0.015, 0.95);

        let nl = next_noise();
        let nr = next_noise();
        // Slight decorrelated stereo cross-feed (extra wide decorrelated cloud for Another World)
        let raw_l = if cosmic_mode { nl * 0.94 + nr * 0.06 } else { nl * 0.88 + nr * 0.12 };
        let raw_r = if cosmic_mode { nr * 0.94 - nl * 0.06 } else { nr * 0.88 - nl * 0.12 };

        lp_l += alpha * (raw_l - lp_l);
        lp_r += alpha * (raw_r - lp_r);
        lp2_l += (alpha * 0.85) * (lp_l - lp2_l);
        lp2_r += (alpha * 0.85) * (lp_r - lp2_r);

        let mut sl = lp2_l * env;
        let mut sr_v = lp2_r * env;

        if spring_mode {
            // Classic guitar amp spring tank metallic drip & resonant flutter
            let chirp = (2.0 * PI * (185.0 + 420.0 * (-4.5 * t).exp()) * t).sin()
                * (-3.2 * t).exp()
                * 0.18;
            let flutter = 1.0 + 0.14 * (2.0 * PI * 27.5 * t).sin() * (-1.4 * t).exp();
            sl = sl * flutter + chirp * 0.85;
            sr_v = sr_v * flutter - chirp * 0.75;
        } else if cosmic_mode {
            // Gentle slow stereo chorus-like swelling motion (0.42 Hz & 0.27 Hz quadrature drift)
            let swirl_l = 1.0 + 0.16 * (2.0 * PI * 0.42 * t).sin() + 0.10 * (2.0 * PI * 0.27 * t + 0.8).cos();
            let swirl_r = 1.0 + 0.16 * (2.0 * PI * 0.42 * t + 1.57).sin() + 0.10 * (2.0 * PI * 0.27 * t + 2.3).cos();
            sl *= swirl_l;
            sr_v *= swirl_r;
        }

        l[i] += sl;
        r[i] += sr_v;
    }

    // Gentle fade-out on final 20ms to guarantee zero end click
    let fade = ((0.02 * sr as f32) as usize).min(len / 4).max(1);
    for k in 0..fade {
        let g = k as f32 / fade as f32;
        let pos = len - 1 - k;
        l[pos] *= g;
        r[pos] *= g;
    }

    normalize_reverb_ir(&mut l, &mut r);

    LoadedIr {
        source_name: format!("Built-In · {}", BUILTIN_SPACES[idx]),
        is_external: false,
        source_sample_rate: sr,
        channels: 2,
        samples_l: l,
        samples_r: r,
    }
}

pub fn preview_for_builtin_space(space_idx: usize, sr: u32) -> IrPreviewInfo {
    let ir = synthesize_builtin_space(space_idx, sr.max(8000));
    build_ir_preview(&ir, sr.max(8000))
}

fn build_ir_preview(ir: &LoadedIr, engine_sr: u32) -> IrPreviewInfo {
    let n = ir.samples_l.len().max(1);
    let mut peaks_l = vec![0.0_f32; PREVIEW_POINTS];
    let mut peaks_r = vec![0.0_f32; PREVIEW_POINTS];
    let mut max_p = 1e-6_f32;

    for b in 0..PREVIEW_POINTS {
        let start = (b * n) / PREVIEW_POINTS;
        let end = (((b + 1) * n) / PREVIEW_POINTS).max(start + 1).min(n);
        let mut pl = 0.0_f32;
        let mut pr = 0.0_f32;
        for i in start..end {
            pl = pl.max(ir.samples_l[i].abs());
            pr = pr.max(ir.samples_r[i].abs());
        }
        peaks_l[b] = pl;
        peaks_r[b] = pr;
        max_p = max_p.max(pl).max(pr);
    }

    // Light perceptual compression (sqrt) so quiet late reverb tails remain clearly visible like Space Designer
    for b in 0..PREVIEW_POINTS {
        peaks_l[b] = (peaks_l[b] / max_p).sqrt().clamp(0.0, 1.0);
        peaks_r[b] = (peaks_r[b] / max_p).sqrt().clamp(0.0, 1.0);
    }

    IrPreviewInfo {
        source_name: ir.source_name.clone(),
        is_external: ir.is_external,
        duration_secs: ir.samples_l.len() as f32 / engine_sr.max(1) as f32,
        sample_rate: engine_sr,
        source_sample_rate: ir.source_sample_rate,
        channels: ir.channels,
        peaks_l,
        peaks_r,
    }
}

/// Dual-head Hann-windowed granular +1 octave pitch shifter for lush stereo Shimmer reverb.
/// Uses slight L/R detuning (1.997x / 2.003x) and internal band-limiting (240 Hz – 5.5 kHz)
/// so the octave halo sits silkily behind guitar chords without harshness or ringing.
struct OctaveShimmer {
    buf: Vec<f32>,
    write_pos: usize,
    phase: f32,
    window_samples: f32,
    rate_delta: f32, // read_speed - 1.0 (≈ +1.0 for +12 st octave up)
    hp: SmoothedBiquad,
    lp: SmoothedBiquad,
}

impl OctaveShimmer {
    fn new(sr: f32, pitch_ratio: f32) -> Self {
        let win = ((0.048 * sr) as usize).max(512);
        let buf_len = (win * 2).next_power_of_two();
        let mut hp = SmoothedBiquad::default();
        let mut lp = SmoothedBiquad::default();
        hp.snap_params(BiquadMode::LowCut, sr, 240.0, 0.707, 0.0);
        lp.snap_params(BiquadMode::HighCut, sr, 5500.0, 0.707, 0.0);
        Self {
            buf: vec![0.0; buf_len],
            write_pos: 0,
            phase: 0.0,
            window_samples: win as f32,
            rate_delta: (pitch_ratio - 1.0).max(0.5),
            hp,
            lp,
        }
    }

    #[inline]
    fn read_linear(&self, delay_samples: f32) -> f32 {
        let mask = self.buf.len() - 1;
        let d_int = delay_samples as usize;
        let frac = delay_samples - d_int as f32;
        let i0 = self.write_pos.wrapping_sub(d_int) & mask;
        let i1 = self.write_pos.wrapping_sub(d_int + 1) & mask;
        self.buf[i0] + (self.buf[i1] - self.buf[i0]) * frac
    }

    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        let mask = self.buf.len() - 1;
        self.buf[self.write_pos] = x;

        // Two overlapping heads separated by 0.5 phase, sweeping delay from window -> 0
        // (for +1 octave up, delay decreases by ~1 sample per sample).
        let p1 = self.phase;
        let p2 = (p1 + 0.5) - (p1 + 0.5).floor();

        let d1 = 2.0 + (1.0 - p1) * self.window_samples;
        let d2 = 2.0 + (1.0 - p2) * self.window_samples;

        // Complementary Hann/sin^2 crossfade window (w1 + w2 = 1.0 identically)
        let w1 = 0.5 * (1.0 - (2.0 * PI * p1).cos());
        let w2 = 0.5 * (1.0 - (2.0 * PI * p2).cos());

        let y = self.read_linear(d1) * w1 + self.read_linear(d2) * w2;

        self.write_pos = (self.write_pos + 1) & mask;
        self.phase += self.rate_delta / self.window_samples;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }

        // Gentle band-limiting & soft-limiting for silky shimmer bloom
        let filtered = self.lp.process(self.hp.process(y, 0.01), 0.01);
        (filtered * 1.15).tanh() * 0.87
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.write_pos = 0;
        self.phase = 0.0;
        self.hp.reset();
        self.lp.reset();
    }
}

/// Cubic-Hermite interpolated stereo quadrature wet modulator.
///
/// Uses a dual-sine organic LFO (primary rate + inharmonic 0.371x wander) in 90° L/R quadrature
/// so the wet reverb signal smears and breathes smoothly without sounding like a periodic vibrato
/// or introducing comb-filtering. At depth 0%, delay settles at exactly 2.0 samples (bit-exact
/// uncolored passthrough with zero click when sweeping depth from 0% to 100%).
struct StereoWetModulator {
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_pos: usize,
    phase1: f32,
    phase2: f32,
    init_phase1: f32,
    init_phase2: f32,
    excursion_smooth: f32,
    sr: f32,
    scale_ms: f32,
    cap_ms: f32,
    rate_mult: f32,
}

impl StereoWetModulator {
    fn new(sr: f32, scale_ms: f32, cap_ms: f32, rate_mult: f32, init_phase1: f32, init_phase2: f32) -> Self {
        // Enough room for 2 * cap_ms excursion + cubic interpolation safety margin
        let max_samples = (((cap_ms * 2.0 + 4.0) * 0.001 * sr).ceil() as usize + 16)
            .next_power_of_two()
            .max(256);
        Self {
            buf_l: vec![0.0; max_samples],
            buf_r: vec![0.0; max_samples],
            write_pos: 0,
            phase1: init_phase1,
            phase2: init_phase2,
            init_phase1,
            init_phase2,
            excursion_smooth: 0.0,
            sr: sr.max(8000.0),
            scale_ms,
            cap_ms,
            rate_mult,
        }
    }

    #[inline]
    fn read_cubic(buf: &[f32], write_pos: usize, delay_samples: f32) -> f32 {
        let mask = buf.len() - 1;
        let d_clamped = delay_samples.clamp(2.0, (buf.len() - 3) as f32);
        let d_int = d_clamped as usize;
        let t = d_clamped - d_int as f32;
        let ym1 = buf[write_pos.wrapping_sub(d_int - 1) & mask];
        let y0 = buf[write_pos.wrapping_sub(d_int) & mask];
        let y1 = buf[write_pos.wrapping_sub(d_int + 1) & mask];
        let y2 = buf[write_pos.wrapping_sub(d_int + 2) & mask];

        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
        ((c3 * t + c2) * t + c1) * t + c0
    }

    #[inline]
    fn process_sample(&mut self, in_l: f32, in_r: f32, depth: f32, rate_hz: f32) -> (f32, f32) {
        let mask = self.buf_l.len() - 1;
        self.buf_l[self.write_pos] = in_l;
        self.buf_r[self.write_pos] = in_r;

        let eff_rate = (rate_hz * self.rate_mult).clamp(0.05, 8.0);
        // Scale excursion gently inversely with rate so slow rates stay wide and lush while
        // fast rates stay musical instead of turning sea-sick.
        let target_excursion_ms = if depth <= 0.0005 {
            0.0
        } else {
            ((depth * self.scale_ms) / eff_rate.powf(0.75)).min(self.cap_ms)
        };
        let target_excursion = target_excursion_ms * 0.001 * self.sr;
        self.excursion_smooth += (target_excursion - self.excursion_smooth) * 0.0006;

        let out = if self.excursion_smooth < 1e-4 {
            let idx = self.write_pos.wrapping_sub(2) & mask;
            (self.buf_l[idx], self.buf_r[idx])
        } else {
            let lfo_l = 0.78 * self.phase1.sin() + 0.22 * self.phase2.sin();
            let lfo_r = 0.78 * self.phase1.cos() + 0.22 * (self.phase2 + 2.094_395_2).sin();
            let dl = 2.0 + self.excursion_smooth * (1.0 + lfo_l);
            let dr = 2.0 + self.excursion_smooth * (1.0 + lfo_r);
            (
                Self::read_cubic(&self.buf_l, self.write_pos, dl),
                Self::read_cubic(&self.buf_r, self.write_pos, dr),
            )
        };

        self.write_pos = (self.write_pos + 1) & mask;
        let two_pi = 2.0 * PI;
        self.phase1 += two_pi * eff_rate / self.sr;
        if self.phase1 >= two_pi {
            self.phase1 -= two_pi;
        }
        self.phase2 += two_pi * (eff_rate * 0.371) / self.sr;
        if self.phase2 >= two_pi {
            self.phase2 -= two_pi;
        }

        out
    }

    fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_pos = 0;
        self.phase1 = self.init_phase1;
        self.phase2 = self.init_phase2;
        self.excursion_smooth = 0.0;
    }
}

/// Space Designer–inspired Stereo Convolution Reverb (`builtin:conv_reverb`).
pub struct SpaceConvolution {
    sr: f32,
    /// Parameters:
    /// 0: Space (choice 0..6, built-in space when no external IR file is loaded)
    /// 1: Mix (0..100%)
    /// 2: Pre-Delay (0..250 ms)
    /// 3: Length (10..100%)
    /// 4: Low Cut (20..1000 Hz)
    /// 5: High Cut (1000..20000 Hz)
    /// 6: Width (0..150%)
    /// 7: Reverse (Off / On)
    /// 8: Output (-12..+12 dB)
    /// 9: Low Shelf (-12..+6 dB @ 220 Hz)
    /// 10: High Shelf / Damping (-12..+6 dB @ 3.2 kHz)
    /// 11: Shimmer (0..100% octave-up stereo halo blooming through the space)
    /// 12: Mod (0..100% Valhalla-style stereo wet pitch/chorus modulation before & across the space)
    /// 13: Mod Rate (0.10..4.00 Hz exponential LFO rate for wet modulation)
    /// 14: Trails (Off / On — lets reverb tails ring out naturally when bypassed)
    params: [f32; 15],
    active_space_idx: usize,
    active_reverse: bool,
    bypassed: bool,
    send_gain: f32,
    trails_silent_samples: usize,

    head_fft: Arc<dyn Fft<f32>>,
    tail_fft: Arc<dyn Fft<f32>>,

    conv_l: PartitionedConvolver,
    conv_r: PartitionedConvolver,

    ir: LoadedIr,
    preview: IrPreviewInfo,
    file_path: Option<String>,

    // Stereo pre-delay ring buffer
    predelay_l: Vec<f32>,
    predelay_r: Vec<f32>,
    predelay_pos: usize,
    predelay_smooth: f32,

    // Valhalla-style pre-convolution wet modulator + subtle decorrelated wet-tail drift
    pre_mod: StereoWetModulator,
    tail_mod: StereoWetModulator,

    // Wet-path tone shaping filters (Low Cut, Low Shelf, High Shelf / Damping, High Cut)
    hp_l: SmoothedBiquad,
    hp_r: SmoothedBiquad,
    ls_l: SmoothedBiquad,
    ls_r: SmoothedBiquad,
    hs_l: SmoothedBiquad,
    hs_r: SmoothedBiquad,
    lp_l: SmoothedBiquad,
    lp_r: SmoothedBiquad,

    // Stereo +1 octave shimmer pitch shifters + bounded feedback state
    shimmer_l: OctaveShimmer,
    shimmer_r: OctaveShimmer,
    shimmer_fb_l: f32,
    shimmer_fb_r: f32,
}

impl SpaceConvolution {
    pub fn new(sr: f32) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let head_fft = planner.plan_fft_forward(HEAD_FFT);
        let head_ifft = planner.plan_fft_inverse(HEAD_FFT);
        let tail_fft = planner.plan_fft_forward(TAIL_FFT);
        let tail_ifft = planner.plan_fft_inverse(TAIL_FFT);

        let sr_u32 = sr.round().max(8000.0) as u32;
        let ir = synthesize_builtin_space(0, sr_u32);
        let preview = build_ir_preview(&ir, sr_u32);

        let conv_l = PartitionedConvolver::new_with_planners(
            &ir.samples_l,
            head_fft.clone(),
            head_ifft.clone(),
            tail_fft.clone(),
            tail_ifft.clone(),
        );
        let conv_r = PartitionedConvolver::new_with_planners(
            &ir.samples_r,
            head_fft.clone(),
            head_ifft.clone(),
            tail_fft.clone(),
            tail_ifft.clone(),
        );

        let max_pd = ((MAX_PREDELAY_MS * 0.001 * sr) as usize).max(16) + 16;
        let mut s = Self {
            sr,
            params: [
                0.0,
                0.32,
                0.06,
                1.0,
                0.10,
                0.42,
                0.667,
                0.0,
                0.5,
                12.0 / 18.0,
                12.0 / 18.0,
                0.0,
                0.0,   // Mod (0%)
                0.408, // Mod Rate (~0.45 Hz)
                1.0,   // Trails (On)
            ],
            active_space_idx: 0,
            active_reverse: false,
            bypassed: false,
            send_gain: 1.0,
            trails_silent_samples: 0,
            head_fft,
            tail_fft,
            conv_l,
            conv_r,
            ir,
            preview,
            file_path: None,
            predelay_l: vec![0.0; max_pd],
            predelay_r: vec![0.0; max_pd],
            predelay_pos: 0,
            predelay_smooth: 0.06 * MAX_PREDELAY_MS * 0.001 * sr,
            pre_mod: StereoWetModulator::new(sr, 2.6, 5.5, 1.0, 0.0, 0.7),
            tail_mod: StereoWetModulator::new(sr, 1.15, 2.6, 0.73, 1.1, 2.4),
            hp_l: SmoothedBiquad::default(),
            hp_r: SmoothedBiquad::default(),
            ls_l: SmoothedBiquad::default(),
            ls_r: SmoothedBiquad::default(),
            hs_l: SmoothedBiquad::default(),
            hs_r: SmoothedBiquad::default(),
            lp_l: SmoothedBiquad::default(),
            lp_r: SmoothedBiquad::default(),
            shimmer_l: OctaveShimmer::new(sr, 1.997),
            shimmer_r: OctaveShimmer::new(sr, 2.003),
            shimmer_fb_l: 0.0,
            shimmer_fb_r: 0.0,
        };
        s.update_filters(true);
        s
    }

    fn space_idx_from_norm(v: f32) -> usize {
        let max_idx = BUILTIN_SPACES.len() - 1;
        (v.clamp(0.0, 1.0) * max_idx as f32).round() as usize
    }

    fn low_cut_hz(&self) -> f32 {
        // Exponential sweep 20 Hz .. 1000 Hz
        20.0 * (50.0_f32).powf(self.params[4])
    }

    fn high_cut_hz(&self) -> f32 {
        // Exponential sweep 1000 Hz .. 20000 Hz
        1000.0 * (20.0_f32).powf(self.params[5])
    }

    fn low_shelf_db(&self) -> f32 {
        -12.0 + self.params[9] * 18.0
    }

    fn high_shelf_db(&self) -> f32 {
        -12.0 + self.params[10] * 18.0
    }

    fn mod_rate_hz(&self) -> f32 {
        // Exponential sweep 0.10 Hz .. 4.00 Hz
        0.10 * (40.0_f32).powf(self.params[13].clamp(0.0, 1.0))
    }

    fn update_filters(&mut self, snap: bool) {
        let hp = self.low_cut_hz().clamp(20.0, self.sr * 0.42);
        let lp = self.high_cut_hz().clamp(400.0, self.sr * 0.46);
        let ls_db = self.low_shelf_db();
        let hs_db = self.high_shelf_db();
        if snap {
            self.hp_l.snap_params(BiquadMode::LowCut, self.sr, hp, 0.707, 0.0);
            self.hp_r.snap_params(BiquadMode::LowCut, self.sr, hp, 0.707, 0.0);
            self.ls_l.snap_params(BiquadMode::LowShelf, self.sr, 220.0, 0.707, ls_db);
            self.ls_r.snap_params(BiquadMode::LowShelf, self.sr, 220.0, 0.707, ls_db);
            self.hs_l.snap_params(BiquadMode::HighShelf, self.sr, 3200.0, 0.707, hs_db);
            self.hs_r.snap_params(BiquadMode::HighShelf, self.sr, 3200.0, 0.707, hs_db);
            self.lp_l.snap_params(BiquadMode::HighCut, self.sr, lp, 0.707, 0.0);
            self.lp_r.snap_params(BiquadMode::HighCut, self.sr, lp, 0.707, 0.0);
        } else {
            self.hp_l.set_target_params(BiquadMode::LowCut, self.sr, hp, 0.707, 0.0);
            self.hp_r.set_target_params(BiquadMode::LowCut, self.sr, hp, 0.707, 0.0);
            self.ls_l.set_target_params(BiquadMode::LowShelf, self.sr, 220.0, 0.707, ls_db);
            self.ls_r.set_target_params(BiquadMode::LowShelf, self.sr, 220.0, 0.707, ls_db);
            self.hs_l.set_target_params(BiquadMode::HighShelf, self.sr, 3200.0, 0.707, hs_db);
            self.hs_r.set_target_params(BiquadMode::HighShelf, self.sr, 3200.0, 0.707, hs_db);
            self.lp_l.set_target_params(BiquadMode::HighCut, self.sr, lp, 0.707, 0.0);
            self.lp_r.set_target_params(BiquadMode::HighCut, self.sr, lp, 0.707, 0.0);
        }
    }

    fn rebuild_convolvers(&mut self) {
        let rev = self.params[7] >= 0.5;
        self.active_reverse = rev;
        let (kl, kr) = if rev {
            let mut rl = self.ir.samples_l.clone();
            let mut rr = self.ir.samples_r.clone();
            rl.reverse();
            rr.reverse();
            // Gentle 8ms fade-in on reversed tail to avoid sudden step click
            let fade = ((0.008 * self.sr) as usize).min(rl.len() / 4).max(1);
            for i in 0..fade {
                let g = i as f32 / fade as f32;
                rl[i] *= g;
                rr[i] *= g;
            }
            (
                ConvolverKernel::from_samples(&rl, &self.head_fft, &self.tail_fft),
                ConvolverKernel::from_samples(&rr, &self.head_fft, &self.tail_fft),
            )
        } else {
            (
                ConvolverKernel::from_samples(&self.ir.samples_l, &self.head_fft, &self.tail_fft),
                ConvolverKernel::from_samples(&self.ir.samples_r, &self.head_fft, &self.tail_fft),
            )
        };
        self.conv_l.set_kernel(kl);
        self.conv_r.set_kernel(kr);
    }

    fn load_builtin_space(&mut self, space_idx: usize) {
        let idx = space_idx.min(BUILTIN_SPACES.len() - 1);
        self.active_space_idx = idx;
        let sr_u32 = self.sr.round().max(8000.0) as u32;
        self.ir = synthesize_builtin_space(idx, sr_u32);
        self.preview = build_ir_preview(&self.ir, sr_u32);
        self.file_path = None;
        self.rebuild_convolvers();
    }
}

impl AudioProcessor for SpaceConvolution {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let mix = self.params[1].clamp(0.0, 1.0);
        // Smooth equal-power-ish dry/wet blend: 0% = pure dry, 100% = pure wet
        let dry_gain = (mix * PI * 0.5).cos();
        let wet_gain = (mix * PI * 0.5).sin();
        let length_frac = 0.10 + self.params[3].clamp(0.0, 1.0) * 0.90;
        let width = self.params[6].clamp(0.0, 1.0) * 1.5;
        let out_trim = db_to_lin(-12.0 + self.params[8].clamp(0.0, 1.0) * 24.0);
        let shimmer = self.params[11].clamp(0.0, 1.0);
        let shimmer_active = shimmer > 0.002;
        let shimmer_fb_gain = shimmer * 0.26;
        let shimmer_mix_gain = shimmer * 0.55;
        let mod_depth = self.params[12].clamp(0.0, 1.0);
        let mod_rate = self.mod_rate_hz();
        let trails_bypass = self.bypassed && self.params[14] >= 0.5;
        let send_target = if trails_bypass { 0.0_f32 } else { 1.0_f32 };
        let send_step = 1.0 / (0.005 * self.sr).max(1.0);

        if !trails_bypass {
            self.trails_silent_samples = 0;
        } else if self.send_gain <= 1e-4 {
            // Once the entire IR tail (+ pre-delay & shimmer margin) has decayed to silence
            // while bypassed, pass pure dry at 0% FFT CPU until re-engaged.
            let sleep_horizon = self.ir.samples_l.len() + self.predelay_l.len() + TAIL_BLOCK * 2;
            if self.trails_silent_samples >= sleep_horizon {
                let n = in_l.len();
                out_l[..n].copy_from_slice(&in_l[..n]);
                out_r[..n].copy_from_slice(&in_r[..n]);
                return;
            }
        }

        let pd_len = self.predelay_l.len();
        let target_pd = (self.params[2].clamp(0.0, 1.0) * MAX_PREDELAY_MS * 0.001 * self.sr)
            .min((pd_len - 2) as f32);

        let mut wet_peak = 0.0_f32;
        for i in 0..in_l.len() {
            if self.send_gain < send_target {
                self.send_gain = (self.send_gain + send_step).min(send_target);
            } else if self.send_gain > send_target {
                self.send_gain = (self.send_gain - send_step).max(send_target);
            }

            let dry_l = in_l[i];
            let dry_r = in_r[i];
            let send_l = dry_l * self.send_gain;
            let send_r = dry_r * self.send_gain;

            // Pre-delay stereo input feeding the convolver (slew-limited so knob drags never skip samples)
            let pd_delta = (target_pd - self.predelay_smooth).clamp(-0.25, 0.25);
            self.predelay_smooth += pd_delta;
            self.predelay_l[self.predelay_pos] = send_l;
            self.predelay_r[self.predelay_pos] = send_r;

            let (conv_in_l, conv_in_r) = if self.predelay_smooth < 0.5 {
                (send_l, send_r)
            } else {
                let d_int = self.predelay_smooth as usize;
                let frac = self.predelay_smooth - d_int as f32;
                let idx0 = (self.predelay_pos + pd_len - d_int) % pd_len;
                let idx1 = (idx0 + pd_len - 1) % pd_len;
                let pl = self.predelay_l[idx0] + (self.predelay_l[idx1] - self.predelay_l[idx0]) * frac;
                let pr = self.predelay_r[idx0] + (self.predelay_r[idx1] - self.predelay_r[idx0]) * frac;
                (pl, pr)
            };
            self.predelay_pos = (self.predelay_pos + 1) % pd_len;

            // Feed gentle octave-up shimmer feedback into the pre-convolver wet input
            let raw_feed_l = if shimmer_active {
                conv_in_l + self.shimmer_fb_l * shimmer_fb_gain
            } else {
                self.shimmer_fb_l = 0.0;
                conv_in_l
            };
            let raw_feed_r = if shimmer_active {
                conv_in_r + self.shimmer_fb_r * shimmer_fb_gain
            } else {
                self.shimmer_fb_r = 0.0;
                conv_in_r
            };

            // Pre-convolution stereo wet modulation (smears gentle quadrature pitch drift through the IR)
            let (feed_l, feed_r) = self.pre_mod.process_sample(raw_feed_l, raw_feed_r, mod_depth, mod_rate);

            // Stereo partitioned convolution
            let mut wl = self.conv_l.process_sample(feed_l, length_frac);
            let mut wr = self.conv_r.process_sample(feed_r, length_frac);

            // Octave-up stereo shimmer halo (cross-fed L<->R slightly for wide ambient bloom)
            if shimmer_active {
                let sh_l = self.shimmer_l.process_sample(wl);
                let sh_r = self.shimmer_r.process_sample(wr);
                self.shimmer_fb_l = sh_r;
                self.shimmer_fb_r = sh_l;
                wl += sh_l * shimmer_mix_gain;
                wr += sh_r * shimmer_mix_gain;
            }

            // Subtle decorrelated wet-tail modulation so long tails stay alive even after staccato notes
            (wl, wr) = self.tail_mod.process_sample(wl, wr, mod_depth, mod_rate);

            // Wet tone shaping (Low Cut -> Low Shelf -> High Shelf / Damping -> High Cut)
            let slew = 0.008;
            wl = self.hp_l.process(wl, slew);
            wl = self.ls_l.process(wl, slew);
            wl = self.hs_l.process(wl, slew);
            wl = self.lp_l.process(wl, slew);

            wr = self.hp_r.process(wr, slew);
            wr = self.ls_r.process(wr, slew);
            wr = self.hs_r.process(wr, slew);
            wr = self.lp_r.process(wr, slew);

            // M/S stereo width on wet signal
            let mid = 0.5 * (wl + wr);
            let side = 0.5 * (wl - wr) * width;
            wl = mid + side;
            wr = mid - side;
            wet_peak = wet_peak.max(wl.abs()).max(wr.abs());

            // During Trails bypass, smoothly restore dry guitar to unity (1.0) while the wet tail decays naturally
            let eff_dry_g = dry_gain * out_trim * self.send_gain + (1.0 - self.send_gain);
            let eff_wet_g = wet_gain * out_trim;
            out_l[i] = dry_l * eff_dry_g + wl * eff_wet_g;
            out_r[i] = dry_r * eff_dry_g + wr * eff_wet_g;
        }

        if trails_bypass && self.send_gain <= 1e-4 {
            if wet_peak < 1e-5 {
                self.trails_silent_samples = self.trails_silent_samples.saturating_add(in_l.len());
            } else {
                self.trails_silent_samples = 0;
            }
        }
    }

    fn supports_trails(&self) -> bool {
        self.params[14] >= 0.5
    }

    fn set_bypassed(&mut self, bypassed: bool) {
        self.bypassed = bypassed;
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index >= self.params.len() {
            return;
        }
        let v = value.clamp(0.0, 1.0);
        self.params[index] = v;
        match index {
            0 => {
                // Built-in Space selection (only switches when no external IR file is active)
                if self.file_path.is_none() {
                    let next_idx = Self::space_idx_from_norm(v);
                    if next_idx != self.active_space_idx {
                        self.load_builtin_space(next_idx);
                    }
                }
            }
            4 | 5 | 9 | 10 => self.update_filters(false),
            7 => {
                let rev = v >= 0.5;
                if rev != self.active_reverse {
                    self.rebuild_convolvers();
                }
            }
            _ => {}
        }
    }

    fn get_param(&self, index: usize) -> f32 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        let space_choices: Vec<String> = BUILTIN_SPACES.iter().map(|s| (*s).to_string()).collect();
        vec![
            ParameterDescriptor {
                index: 0,
                name: "Space".into(),
                min: 0.0,
                max: (BUILTIN_SPACES.len() - 1) as f32,
                default_value: 0.0,
                value: self.params[0],
                unit: String::new(),
                is_toggle: false,
                kind: "choice".into(),
                value_strings: space_choices,
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 1,
                name: "Mix".into(),
                min: 0.0,
                max: 100.0,
                default_value: 0.32,
                value: self.params[1],
                unit: "%".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 2,
                name: "Pre-Delay".into(),
                min: 0.0,
                max: MAX_PREDELAY_MS,
                default_value: 0.06,
                value: self.params[2],
                unit: "ms".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 3,
                name: "Length".into(),
                min: 10.0,
                max: 100.0,
                default_value: 1.0,
                value: self.params[3],
                unit: "%".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 4,
                name: "Low Cut".into(),
                min: 20.0,
                max: 1000.0,
                default_value: 0.10,
                value: self.params[4],
                unit: "Hz".into(),
                display_value: Some(format!("{:.0} Hz", self.low_cut_hz())),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 5,
                name: "High Cut".into(),
                min: 1000.0,
                max: 20000.0,
                default_value: 0.42,
                value: self.params[5],
                unit: "Hz".into(),
                display_value: Some(format!("{:.1} kHz", self.high_cut_hz() / 1000.0)),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 6,
                name: "Width".into(),
                min: 0.0,
                max: 150.0,
                default_value: 0.667,
                value: self.params[6],
                unit: "%".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 7,
                name: "Reverse".into(),
                min: 0.0,
                max: 1.0,
                default_value: 0.0,
                value: self.params[7],
                unit: String::new(),
                is_toggle: true,
                kind: "toggle".into(),
                value_strings: vec!["Off".into(), "On".into()],
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 8,
                name: "Output".into(),
                min: -12.0,
                max: 12.0,
                default_value: 0.5,
                value: self.params[8],
                unit: "dB".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 9,
                name: "Low Shelf".into(),
                min: -12.0,
                max: 6.0,
                default_value: 12.0 / 18.0,
                value: self.params[9],
                unit: "dB".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 10,
                name: "High Damp".into(),
                min: -12.0,
                max: 6.0,
                default_value: 12.0 / 18.0,
                value: self.params[10],
                unit: "dB".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 11,
                name: "Shimmer".into(),
                min: 0.0,
                max: 100.0,
                default_value: 0.0,
                value: self.params[11],
                unit: "%".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 12,
                name: "Mod".into(),
                min: 0.0,
                max: 100.0,
                default_value: 0.0,
                value: self.params[12],
                unit: "%".into(),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 13,
                name: "Mod Rate".into(),
                min: 0.10,
                max: 4.00,
                default_value: 0.408,
                value: self.params[13],
                unit: "Hz".into(),
                display_value: Some(format!("{:.2} Hz", self.mod_rate_hz())),
                ..ParameterDescriptor::default()
            },
            ParameterDescriptor {
                index: 14,
                name: "Trails".into(),
                min: 0.0,
                max: 1.0,
                default_value: 1.0,
                value: self.params[14],
                unit: String::new(),
                is_toggle: true,
                kind: "toggle".into(),
                value_strings: vec!["Off".into(), "On".into()],
                ..ParameterDescriptor::default()
            },
        ]
    }

    fn format_param_value(&self, index: usize, value: f32) -> Option<String> {
        let v = value.clamp(0.0, 1.0);
        match index {
            0 => Some(BUILTIN_SPACES[Self::space_idx_from_norm(v)].to_string()),
            4 => Some(format!("{:.0} Hz", 20.0 * (50.0_f32).powf(v))),
            5 => {
                let hz = 1000.0 * (20.0_f32).powf(v);
                if hz >= 1000.0 {
                    Some(format!("{:.1} kHz", hz / 1000.0))
                } else {
                    Some(format!("{:.0} Hz", hz))
                }
            }
            13 => Some(format!("{:.2} Hz", 0.10 * (40.0_f32).powf(v))),
            14 => Some(if v >= 0.5 { "On".into() } else { "Off".into() }),
            _ => None,
        }
    }

    fn set_file(&mut self, path: &str) -> Result<()> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            let idx = Self::space_idx_from_norm(self.params[0]);
            self.load_builtin_space(idx);
            return Ok(());
        }
        if self.file_path.as_deref() == Some(trimmed) {
            self.conv_l.reset();
            self.conv_r.reset();
            return Ok(());
        }
        let sr_u32 = self.sr.round().max(8000.0) as u32;
        let loaded = load_reverb_ir_file(Path::new(trimmed), sr_u32)?;
        self.preview = build_ir_preview(&loaded, sr_u32);
        self.ir = loaded;
        self.file_path = Some(trimmed.to_string());
        self.rebuild_convolvers();
        Ok(())
    }

    fn ir_preview(&self) -> Option<IrPreviewInfo> {
        Some(self.preview.clone())
    }

    fn reset(&mut self) {
        self.conv_l.reset();
        self.conv_r.reset();
        self.predelay_l.fill(0.0);
        self.predelay_r.fill(0.0);
        self.predelay_pos = 0;
        let max_pd = (self.predelay_l.len().saturating_sub(2)) as f32;
        self.predelay_smooth =
            (self.params[2].clamp(0.0, 1.0) * MAX_PREDELAY_MS * 0.001 * self.sr).min(max_pd);
        self.pre_mod.reset();
        self.tail_mod.reset();
        self.hp_l.reset();
        self.hp_r.reset();
        self.ls_l.reset();
        self.ls_r.reset();
        self.hs_l.reset();
        self.hs_r.reset();
        self.lp_l.reset();
        self.lp_r.reset();
        self.shimmer_l.reset();
        self.shimmer_r.reset();
        self.shimmer_fb_l = 0.0;
        self.shimmer_fb_r = 0.0;
        self.send_gain = if self.bypassed && self.params[14] >= 0.5 { 0.0 } else { 1.0 };
        self.trails_silent_samples = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_partitioned_convolver_exact_impulse_response() {
        // 10,000-sample synthetic IR spanning both the 128-sample head (0..3968) and
        // 2048-sample amortized tail (3968..10000).
        let ir_len = 10_000usize;
        let mut ir = vec![0.0_f32; ir_len];
        for i in 0..ir_len {
            let t = i as f32 / 48000.0;
            ir[i] = ((i as f32 * 0.137).sin() * 0.6 + (i as f32 * 0.031).cos() * 0.4)
                * (-4.0 * t).exp();
        }
        // Plant prominent markers right at the head/tail seam (3967, 3968) and far tail
        ir[0] = 0.9;
        ir[3967] = -0.75;
        ir[3968] = 0.82;
        ir[6500] = -0.61;
        ir[9999] = 0.44;

        let mut conv = PartitionedConvolver::from_samples(&ir);
        let total_out = ir_len + HEAD_BLOCK + 256;
        let mut out = Vec::with_capacity(total_out);
        for t in 0..total_out {
            let x = if t == 0 { 1.0 } else { 0.0 };
            out.push(conv.process_sample(x, 1.0));
        }

        // First HEAD_BLOCK samples are latency zeros
        for t in 0..HEAD_BLOCK {
            assert!(out[t].abs() < 1e-5, "Expected zero latency prefix at t={}", t);
        }

        // Every single sample across the entire head AND tail must match ir[k] accurately
        let mut max_err = 0.0_f32;
        for k in 0..ir_len {
            let err = (out[HEAD_BLOCK + k] - ir[k]).abs();
            if err > max_err {
                max_err = err;
            }
            assert!(
                err < 2e-4,
                "Mismatch at k={} (got {}, expected {}, err={})",
                k,
                out[HEAD_BLOCK + k],
                ir[k],
                err
            );
        }
        assert!(max_err < 2e-4);
    }

    #[test]
    fn test_space_convolution_builtin_spaces_reverse_and_length() {
        let mut rev = SpaceConvolution::new(48000.0);
        let p0 = rev.ir_preview().expect("preview present");
        assert!(!p0.is_external);
        assert_eq!(p0.peaks_l.len(), PREVIEW_POINTS);
        assert!(p0.duration_secs > 2.0);

        // Full wet impulse test
        rev.set_param(1, 1.0); // 100% wet
        rev.set_param(2, 0.0); // 0 ms pre-delay
        rev.reset();
        let mut in_l = vec![0.0_f32; 4096];
        let mut in_r = vec![0.0_f32; 4096];
        in_l[0] = 1.0;
        in_r[0] = 1.0;
        let mut out_l = vec![0.0_f32; 4096];
        let mut out_r = vec![0.0_f32; 4096];
        rev.process(&in_l, &in_r, &mut out_l, &mut out_r);
        let energy: f32 = out_l.iter().map(|v| v * v).sum();
        assert!(energy > 1e-3 && energy.is_finite(), "Expected lush wet tail energy, got {}", energy);

        // Switch to Combo Spring + Reverse + 30% Length + Shimmer + Wet EQ shelves
        rev.set_param(0, 3.0 / 6.0);
        assert!(rev.ir_preview().unwrap().source_name.contains("Combo Spring"));

        // Switch to Another World (index 6 -> norm 1.0) and verify 8.5s deep-space bloom
        rev.set_param(0, 1.0);
        let aw_pv = rev.ir_preview().unwrap();
        assert!(aw_pv.source_name.contains("Another World"));
        assert!(aw_pv.duration_secs > 8.0 && aw_pv.duration_secs <= 9.0);

        rev.set_param(7, 1.0); // Reverse ON
        rev.set_param(3, 0.25); // Short length
        rev.set_param(9, 0.35); // Low shelf cut
        rev.set_param(10, 0.30); // High damping cut
        rev.set_param(11, 0.75); // Lush 75% Shimmer
        rev.set_param(12, 0.65); // Lush 65% wet modulation
        rev.set_param(13, 0.45); // ~0.53 Hz mod rate
        // Feed 1 second of 220 Hz sine tone and verify shimmer + modulation stay bounded & finite
        let mut tone = vec![0.0_f32; 4096];
        for i in 0..tone.len() {
            tone[i] = 0.3 * (2.0 * PI * 220.0 * i as f32 / 48000.0).sin();
        }
        for _ in 0..12 {
            rev.process(&tone, &tone, &mut out_l, &mut out_r);
            assert!(out_l.iter().all(|v| v.is_finite() && v.abs() < 4.0));
            assert!(out_r.iter().all(|v| v.is_finite() && v.abs() < 4.0));
        }

        // Verify Mod creates audible stereo/phase movement compared to Mod=0%
        let mut rev_dry_mod = SpaceConvolution::new(48000.0);
        let mut rev_wet_mod = SpaceConvolution::new(48000.0);
        for r in [&mut rev_dry_mod, &mut rev_wet_mod] {
            r.set_param(1, 1.0); // 100% wet
            r.set_param(2, 0.0); // 0 ms pre-delay
            r.set_param(13, 0.5); // ~0.63 Hz
        }
        rev_dry_mod.set_param(12, 0.0);
        rev_wet_mod.set_param(12, 0.8);
        rev_dry_mod.reset();
        rev_wet_mod.reset();
        let mut a_l = vec![0.0_f32; 4096];
        let mut a_r = vec![0.0_f32; 4096];
        let mut b_l = vec![0.0_f32; 4096];
        let mut b_r = vec![0.0_f32; 4096];
        let mut diff_energy = 0.0_f32;
        for _ in 0..6 {
            rev_dry_mod.process(&tone, &tone, &mut a_l, &mut a_r);
            rev_wet_mod.process(&tone, &tone, &mut b_l, &mut b_r);
            for i in 0..tone.len() {
                let dl = b_l[i] - a_l[i];
                let dr = b_r[i] - a_r[i];
                diff_energy += dl * dl + dr * dr;
            }
        }
        assert!(
            diff_energy > 1.0,
            "Expected wet modulation to produce distinct chorus/pitch motion, diff_energy={}",
            diff_energy
        );
    }

    #[test]
    fn test_load_real_apple_sdir_if_present() {
        let apple_root = Path::new("/Library/Audio/Impulse Responses/Apple");
        if !apple_root.is_dir() {
            return;
        }
        // Pick one real Space Designer .SDIR file and verify full load + 44.1->48k resample + convolution
        let candidate = apple_root.join("02 Medium Spaces/06 Spring Reverbs/02.3s Guitar Spring.SDIR");
        if !candidate.is_file() {
            return;
        }
        let mut rev = SpaceConvolution::new(48000.0);
        rev.set_file(candidate.to_str().unwrap()).unwrap();
        let pv = rev.ir_preview().unwrap();
        assert!(pv.is_external);
        assert_eq!(pv.source_sample_rate, 44100);
        assert_eq!(pv.sample_rate, 48000);
        assert!(pv.duration_secs > 1.5 && pv.duration_secs < 3.5);

        rev.set_param(1, 1.0);
        rev.set_param(2, 0.0);
        rev.reset();
        let mut in_l = vec![0.0_f32; 8192];
        let mut in_r = vec![0.0_f32; 8192];
        in_l[0] = 1.0;
        in_r[0] = 1.0;
        let mut out_l = vec![0.0_f32; 8192];
        let mut out_r = vec![0.0_f32; 8192];
        rev.process(&in_l, &in_r, &mut out_l, &mut out_r);
        let e_l: f32 = out_l.iter().map(|v| v * v).sum();
        let e_r: f32 = out_r.iter().map(|v| v * v).sum();
        assert!(e_l > 1e-3 && e_r > 1e-3 && e_l.is_finite() && e_r.is_finite());
    }
}
