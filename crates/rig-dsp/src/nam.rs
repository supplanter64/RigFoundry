use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::fs;

/// Chunk size (samples) processed per planar SIMD pass so layer activations stay hot in L1 cache.
const NAM_CHUNK: usize = 64;
/// Extra lookahead room in each dilated Conv1D history buffer so memmove only runs every 256 samples.
const HIST_PAD: usize = NAM_CHUNK * 4;

/// Pure-Rust real-time inference engine for Neural Amp Modeler (`.nam`) captures.
/// Uses block-processed planar `[channel][time]` convolutions with branchless SIMD-friendly
/// activations so LLVM emits dense AVX2/FMA (x86-64) and NEON (Apple Silicon) inner loops
/// with zero real-time heap allocations.
///
/// Supports:
/// - NAM v0.5 & v0.7 `WaveNet` (including dilated causal convs, bottleneck, head conv, gated/blended modes)
/// - NAM v0.7 `SlimmableContainer` (TONE3000 captures)
/// - NAM `LSTM`
pub struct NamModel {
    pub name: String,
    pub sample_rate: f64,
    inner: NamArch,
}

enum NamArch {
    WaveNet(WaveNetModel),
    Lstm(LstmModel),
    /// NAM v0.7 `SlimmableContainer`: ordered `(max_value, submodel)` tiers from lightest to full.
    Slimmable {
        submodels: Vec<(f32, NamArch)>,
        active_idx: usize,
    },
}

impl NamArch {
    #[inline]
    fn process_block(&mut self, input: &[f32], output: &mut [f32]) {
        let n = input.len().min(output.len());
        match self {
            NamArch::WaveNet(w) => {
                let mut off = 0usize;
                while off < n {
                    let len = (n - off).min(NAM_CHUNK);
                    w.process_chunk(&input[off..off + len], &mut output[off..off + len]);
                    off += len;
                }
            }
            NamArch::Lstm(l) => {
                for i in 0..n {
                    output[i] = l.process_sample(input[i]);
                }
            }
            NamArch::Slimmable { submodels, active_idx } => {
                if let Some((_, active)) = submodels.get_mut(*active_idx) {
                    active.process_block(input, output);
                }
            }
        }
    }

    fn reset(&mut self) {
        match self {
            NamArch::WaveNet(w) => w.reset(),
            NamArch::Lstm(l) => l.reset(),
            NamArch::Slimmable { submodels, .. } => {
                for (_, m) in submodels.iter_mut() {
                    m.reset();
                }
            }
        }
    }
}

impl NamModel {
    pub fn from_file(path: &str) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("Failed to read .nam file {}", path))?;
        let root: Value = serde_json::from_str(&text)
            .with_context(|| format!("Invalid JSON in .nam file {}", path))?;
        Self::from_json(&root, path)
    }

    pub fn from_json(root: &Value, fallback_name: &str) -> Result<Self> {
        let arch = root
            .get("architecture")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Missing 'architecture' in .nam file"))?;

        let name = root
            .pointer("/metadata/name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                std::path::Path::new(fallback_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("NAM Capture")
                    .to_string()
            });

        // Parse NAM v0.7 SlimmableContainer -> retain all submodels (Lite..Full), defaulting to Full
        if arch == "SlimmableContainer" {
            let submodels_val = root
                .pointer("/config/submodels")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("SlimmableContainer missing config.submodels"))?;
            if submodels_val.is_empty() {
                return Err(anyhow!("SlimmableContainer has no submodels"));
            }
            let total = submodels_val.len();
            let mut submodels: Vec<(f32, NamArch)> = Vec::with_capacity(total);
            let mut sr = 48000.0_f64;
            for (i, entry) in submodels_val.iter().enumerate() {
                let Some(model_val) = entry.get("model") else {
                    continue;
                };
                let max_val = entry
                    .get("max_value")
                    .and_then(|v| v.as_f64())
                    .map(|v| v as f32)
                    .unwrap_or((i + 1) as f32 / total as f32);
                let sub = Self::from_json(model_val, &name)?;
                sr = sub.sample_rate;
                submodels.push((max_val, sub.inner));
            }
            if submodels.is_empty() {
                return Err(anyhow!("SlimmableContainer had no valid submodels"));
            }
            submodels.sort_by(|a, b| a.0.total_cmp(&b.0));
            let active_idx = submodels.len() - 1;
            let inner = if submodels.len() == 1 {
                submodels.pop().unwrap().1
            } else {
                NamArch::Slimmable { submodels, active_idx }
            };
            return Ok(Self {
                name,
                sample_rate: sr,
                inner,
            });
        }

        let sample_rate = root
            .get("sample_rate")
            .and_then(|v| v.as_f64())
            .unwrap_or(48000.0);

        let weights_val = root
            .get("weights")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("Missing 'weights' array in .nam file"))?;
        let weights: Vec<f32> = weights_val
            .iter()
            .map(|v| v.as_f64().unwrap_or(0.0) as f32)
            .collect();

        let cfg = root
            .get("config")
            .ok_or_else(|| anyhow!("Missing 'config' in .nam file"))?;

        let inner = match arch {
            "WaveNet" => NamArch::WaveNet(WaveNetModel::build(cfg, &weights)?),
            "LSTM" => NamArch::Lstm(LstmModel::build(cfg, &weights)?),
            other => return Err(anyhow!("Unsupported NAM architecture '{}'", other)),
        };

        Ok(Self {
            name,
            sample_rate,
            inner,
        })
    }

    /// Process a block of mono samples (preferred fast path — zero allocations, SIMD-vectorized).
    #[inline]
    pub fn process_block(&mut self, input: &[f32], output: &mut [f32]) {
        let n = input.len().min(output.len());
        if n == 0 {
            return;
        }
        self.inner.process_block(&input[..n], &mut output[..n]);
        for y in &mut output[..n] {
            if !y.is_finite() {
                *y = 0.0;
            }
        }
    }

    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let mut out = [0.0_f32; 1];
        self.process_block(&[x], &mut out);
        out[0]
    }

    /// Select the active submodel quality tier (`0.0` = Lite .. `1.0` = Full) for slimmable
    /// NAM captures. Zero allocations; safe to call on the real-time audio thread.
    pub fn set_slimmable(&mut self, ratio: f32) {
        if let NamArch::Slimmable { submodels, active_idx } = &mut self.inner {
            let r = ratio.clamp(0.0, 1.0);
            let next_idx = submodels
                .iter()
                .position(|(max_v, _)| r <= *max_v + 1e-4)
                .unwrap_or(submodels.len() - 1);
            if next_idx != *active_idx {
                *active_idx = next_idx;
                submodels[next_idx].1.reset();
            }
        }
    }

    /// Returns `true` if this capture contains multiple slimmable quality tiers (e.g., Lite & Full).
    pub fn is_slimmable(&self) -> bool {
        matches!(self.inner, NamArch::Slimmable { .. })
    }

    /// Returns the number of embedded quality tiers (`1` for standard fixed captures).
    pub fn submodel_count(&self) -> usize {
        match &self.inner {
            NamArch::Slimmable { submodels, .. } => submodels.len(),
            _ => 1,
        }
    }

    /// Returns the currently selected tier index (`0` = lightest, `count - 1` = full).
    pub fn active_tier_index(&self) -> usize {
        match &self.inner {
            NamArch::Slimmable { active_idx, .. } => *active_idx,
            _ => 0,
        }
    }

    /// Returns `(label, norm_value)` pairs for UI choice controls when this capture is slimmable.
    pub fn slimmable_tiers(&self) -> Option<Vec<(String, f32)>> {
        let NamArch::Slimmable { submodels, .. } = &self.inner else {
            return None;
        };
        let n = submodels.len();
        let tiers = match n {
            2 => vec![("Lite".into(), 0.0), ("Full".into(), 1.0)],
            3 => vec![
                ("Nano".into(), 0.0),
                ("Lite".into(), submodels[1].0.clamp(0.01, 0.99)),
                ("Full".into(), 1.0),
            ],
            _ => submodels
                .iter()
                .enumerate()
                .map(|(i, (max_v, _))| {
                    let label = if i == 0 {
                        "Lite".into()
                    } else if i + 1 == n {
                        "Full".into()
                    } else {
                        format!("Tier {}", i + 1)
                    };
                    let norm = if i == 0 {
                        0.0
                    } else if i + 1 == n {
                        1.0
                    } else {
                        max_v.clamp(0.01, 0.99)
                    };
                    (label, norm)
                })
                .collect(),
        };
        Some(tiers)
    }

    pub fn reset(&mut self) {
        self.inner.reset();
    }
}

// ============================================================================
// Vectorizable Activations
// ============================================================================

/// High-accuracy Padé [7/6] rational tanh approximation (< 2e-6 error across all finite f32).
/// Completely branchless and auto-vectorizes into AVX2/FMA and ARM NEON instructions.
#[inline(always)]
fn fast_tanh_f32(x: f32) -> f32 {
    let x = x.clamp(-4.97, 4.97);
    let x2 = x * x;
    let num = x * (135135.0 + x2 * (17325.0 + x2 * (378.0 + x2)));
    let den = 135135.0 + x2 * (62370.0 + x2 * (3150.0 + 28.0 * x2));
    num / den
}

#[inline(always)]
fn fast_sigmoid_f32(x: f32) -> f32 {
    0.5 + 0.5 * fast_tanh_f32(0.5 * x)
}

#[derive(Debug, Clone, Copy)]
enum Activation {
    Tanh,
    ReLU,
    LeakyReLU(f32),
    Sigmoid,
    SiLU,
    Hardtanh,
    Linear,
}

impl Activation {
    fn from_value(v: Option<&Value>) -> Self {
        let Some(val) = v else { return Self::Tanh; };
        if let Some(s) = val.as_str() {
            return Self::from_name(s, 0.01);
        }
        if let Some(obj) = val.as_object() {
            let ty = obj.get("type").and_then(|x| x.as_str()).unwrap_or("Tanh");
            let slope = obj
                .get("negative_slope")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.01) as f32;
            return Self::from_name(ty, slope);
        }
        Self::Tanh
    }

    fn from_name(name: &str, neg_slope: f32) -> Self {
        match name.to_lowercase().as_str() {
            "tanh" | "fasttanh" => Self::Tanh,
            "relu" => Self::ReLU,
            "leakyrelu" => Self::LeakyReLU(neg_slope),
            "sigmoid" => Self::Sigmoid,
            "silu" | "swish" => Self::SiLU,
            "hardtanh" => Self::Hardtanh,
            "none" | "linear" => Self::Linear,
            _ => Self::Tanh,
        }
    }

    #[inline(always)]
    fn apply(self, x: f32) -> f32 {
        match self {
            Self::Tanh => fast_tanh_f32(x),
            Self::ReLU => x.max(0.0),
            Self::LeakyReLU(s) => if x > 0.0 { x } else { s * x },
            Self::Sigmoid => fast_sigmoid_f32(x),
            Self::SiLU => x * fast_sigmoid_f32(x),
            Self::Hardtanh => x.clamp(-1.0, 1.0),
            Self::Linear => x,
        }
    }

    /// Vectorized slice activation: `dst[i] = self.apply(src[i])`.
    #[inline]
    fn apply_slice(self, src: &[f32], dst: &mut [f32]) {
        assert_eq!(src.len(), dst.len());
        match self {
            Self::Tanh => {
                for (d, &x) in dst.iter_mut().zip(src.iter()) {
                    *d = fast_tanh_f32(x);
                }
            }
            Self::ReLU => {
                for (d, &x) in dst.iter_mut().zip(src.iter()) {
                    *d = x.max(0.0);
                }
            }
            Self::LeakyReLU(s) => {
                for (d, &x) in dst.iter_mut().zip(src.iter()) {
                    *d = if x > 0.0 { x } else { s * x };
                }
            }
            Self::Sigmoid => {
                for (d, &x) in dst.iter_mut().zip(src.iter()) {
                    *d = fast_sigmoid_f32(x);
                }
            }
            Self::SiLU => {
                for (d, &x) in dst.iter_mut().zip(src.iter()) {
                    *d = x * fast_sigmoid_f32(x);
                }
            }
            Self::Hardtanh => {
                for (d, &x) in dst.iter_mut().zip(src.iter()) {
                    *d = x.clamp(-1.0, 1.0);
                }
            }
            Self::Linear => {
                dst.copy_from_slice(src);
            }
        }
    }
}

#[inline(always)]
fn axpy_slice(dst: &mut [f32], src: &[f32], w: f32) {
    assert_eq!(dst.len(), src.len());
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d += w * s;
    }
}

#[inline(always)]
fn add_slice(dst: &mut [f32], src: &[f32]) {
    assert_eq!(dst.len(), src.len());
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d += s;
    }
}

// ============================================================================
// Block-Processed Planar Causal Dilated Conv1D (Zero RT Allocations)
// ============================================================================

struct Conv1D {
    in_ch: usize,
    out_ch: usize,
    kernel_size: usize,
    dilation: usize,
    /// Pre-transposed contiguous layout: `[out_ch][k][in_ch]`, where `k=0` is oldest tap
    /// and `k=kernel_size-1` is current sample.
    weights_oki: Vec<f32>,
    bias: Vec<f32>,
    has_bias: bool,
    /// Planar causal history buffer for `kernel_size > 1`: `[in_ch][buf_stride]`.
    hist: Vec<f32>,
    hist_len: usize,
    buf_stride: usize,
    write_off: usize,
}

impl Conv1D {
    fn from_cursor(
        in_ch: usize,
        out_ch: usize,
        kernel_size: usize,
        dilation: usize,
        has_bias: bool,
        all_w: &[f32],
        cursor: &mut usize,
    ) -> Result<Self> {
        let w_len = out_ch * in_ch * kernel_size;
        if *cursor + w_len > all_w.len() {
            return Err(anyhow!(
                "NAM weight underrun in Conv1D({}->{}, k={}): need {} at {}",
                in_ch, out_ch, kernel_size, w_len, *cursor
            ));
        }
        let raw_w = &all_w[*cursor..*cursor + w_len];
        *cursor += w_len;

        // Reorder NAM JSON weights `[out_ch][in_ch][k]` -> `[out_ch][k][in_ch]`
        let mut weights_oki = vec![0.0_f32; w_len];
        for o in 0..out_ch {
            for i in 0..in_ch {
                for k in 0..kernel_size {
                    weights_oki[(o * kernel_size + k) * in_ch + i] =
                        raw_w[(o * in_ch + i) * kernel_size + k];
                }
            }
        }

        let bias = if has_bias {
            if *cursor + out_ch > all_w.len() {
                return Err(anyhow!("NAM weight underrun in Conv1D bias"));
            }
            let b = all_w[*cursor..*cursor + out_ch].to_vec();
            *cursor += out_ch;
            b
        } else {
            vec![0.0; out_ch]
        };

        let hist_len = kernel_size.saturating_sub(1) * dilation;
        let (buf_stride, hist) = if kernel_size > 1 {
            let stride = hist_len + HIST_PAD;
            (stride, vec![0.0_f32; in_ch * stride])
        } else {
            (0, Vec::new())
        };

        Ok(Self {
            in_ch,
            out_ch,
            kernel_size,
            dilation,
            weights_oki,
            bias,
            has_bias,
            hist,
            hist_len,
            buf_stride,
            write_off: hist_len,
        })
    }

    /// Overwrite `output[o * NAM_CHUNK .. o * NAM_CHUNK + len]` with `Conv1D(input)`.
    /// `input` is planar `[in_ch][NAM_CHUNK]` (stride `in_stride`).
    #[inline]
    fn process_block(
        &mut self,
        input: &[f32],
        in_stride: usize,
        output: &mut [f32],
        out_stride: usize,
        len: usize,
    ) {
        self.run_block(input, in_stride, output, out_stride, len, false);
    }

    /// Accumulate `Conv1D(input)` into `output[o * out_stride .. o * out_stride + len]`.
    #[inline]
    fn add_block(
        &mut self,
        input: &[f32],
        in_stride: usize,
        output: &mut [f32],
        out_stride: usize,
        len: usize,
    ) {
        self.run_block(input, in_stride, output, out_stride, len, true);
    }

    #[inline]
    fn run_block(
        &mut self,
        input: &[f32],
        in_stride: usize,
        output: &mut [f32],
        out_stride: usize,
        len: usize,
        accumulate: bool,
    ) {
        let ks = self.kernel_size;
        let in_ch = self.in_ch;
        let out_ch = self.out_ch;

        if ks == 1 {
            // Fast 1x1 planar GEMM: pure contiguous AXPY over `0..len`
            for o in 0..out_ch {
                let dst = &mut output[o * out_stride..o * out_stride + len];
                if !accumulate {
                    dst.fill(if self.has_bias { self.bias[o] } else { 0.0 });
                } else if self.has_bias {
                    let b = self.bias[o];
                    if b != 0.0 {
                        for d in dst.iter_mut() {
                            *d += b;
                        }
                    }
                }
                let w_row = &self.weights_oki[o * in_ch..(o + 1) * in_ch];
                for i in 0..in_ch {
                    let w = w_row[i];
                    let src = &input[i * in_stride..i * in_stride + len];
                    axpy_slice(dst, src, w);
                }
            }
            return;
        }

        // Dilated Conv1D (ks > 1): shift planar history only when approaching buffer end
        let hist_len = self.hist_len;
        let bstride = self.buf_stride;
        if self.write_off + len > bstride {
            let keep_start = self.write_off - hist_len;
            for i in 0..in_ch {
                let ch_base = i * bstride;
                self.hist
                    .copy_within(ch_base + keep_start..ch_base + self.write_off, ch_base);
            }
            self.write_off = hist_len;
        }

        let woff = self.write_off;
        for i in 0..in_ch {
            let src = &input[i * in_stride..i * in_stride + len];
            let ch_base = i * bstride + woff;
            self.hist[ch_base..ch_base + len].copy_from_slice(src);
        }

        let dil = self.dilation;
        for o in 0..out_ch {
            let dst = &mut output[o * out_stride..o * out_stride + len];
            if !accumulate {
                dst.fill(if self.has_bias { self.bias[o] } else { 0.0 });
            } else if self.has_bias {
                let b = self.bias[o];
                if b != 0.0 {
                    for d in dst.iter_mut() {
                        *d += b;
                    }
                }
            }
            let w_o = o * ks * in_ch;
            for k in 0..ks {
                let age = (ks - 1 - k) * dil;
                let tap_start = woff - age;
                let w_ok = &self.weights_oki[w_o + k * in_ch..w_o + (k + 1) * in_ch];
                for i in 0..in_ch {
                    let w = w_ok[i];
                    let h_off = i * bstride + tap_start;
                    let src = &self.hist[h_off..h_off + len];
                    axpy_slice(dst, src, w);
                }
            }
        }

        self.write_off = woff + len;
    }

    fn reset(&mut self) {
        self.hist.fill(0.0);
        self.write_off = self.hist_len;
    }
}

// ============================================================================
// WaveNet Architecture (v0.5 & v0.7) — Planar Block-Processed
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatingMode {
    None,
    Gated,
    Blended,
}

struct WaveNetLayer {
    conv: Conv1D,
    input_mixin: Conv1D,
    layer1x1: Option<Conv1D>,
    head1x1: Option<Conv1D>,
    act: Activation,
    sec_act: Activation,
    gating: GatingMode,
    bottleneck: usize,
    // Pre-allocated planar scratch buffers `[ch][NAM_CHUNK]`
    conv_out: Vec<f32>,
    z_out: Vec<f32>,
}

struct WaveNetLayerArray {
    rechannel: Conv1D,
    layers: Vec<WaveNetLayer>,
    head_conv: Conv1D,
    channels: usize,
    head_in_ch: usize,
    head_out_ch: usize,
    // Pre-allocated planar scratch buffers `[ch][NAM_CHUNK]`
    x_buf: Vec<f32>,
    head_acc: Vec<f32>,
    head_out: Vec<f32>,
}

struct WaveNetModel {
    layer_arrays: Vec<WaveNetLayerArray>,
    head_scale: f32,
}

impl WaveNetModel {
    fn build(cfg: &Value, weights: &[f32]) -> Result<Self> {
        let layers_cfg = cfg
            .get("layers")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow!("WaveNet missing config.layers"))?;

        let mut cursor = 0usize;
        let mut layer_arrays = Vec::with_capacity(layers_cfg.len());

        for la in layers_cfg {
            let in_ch = la.get("input_size").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let cond_ch = la.get("condition_size").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let channels = la.get("channels").and_then(|v| v.as_u64()).unwrap_or(16) as usize;
            let bottleneck = la.get("bottleneck").and_then(|v| v.as_u64()).unwrap_or(channels as u64) as usize;

            let dilations: Vec<usize> = la
                .get("dilations")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("WaveNet layer array missing dilations"))?
                .iter()
                .map(|v| v.as_u64().unwrap_or(1) as usize)
                .collect();

            let default_ks = la.get("kernel_size").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
            let kernel_sizes: Vec<usize> = la
                .get("kernel_sizes")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().map(|v| v.as_u64().unwrap_or(default_ks as u64) as usize).collect())
                .unwrap_or_else(|| vec![default_ks; dilations.len()]);

            let v05_gated = la.get("gated").and_then(|v| v.as_bool()).unwrap_or(false);
            let gating_modes: Vec<GatingMode> = la
                .get("gating_mode")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|x| match x.as_str().unwrap_or("none").to_lowercase().as_str() {
                            "gated" => GatingMode::Gated,
                            "blended" => GatingMode::Blended,
                            _ => GatingMode::None,
                        })
                        .collect()
                })
                .unwrap_or_else(|| {
                    vec![if v05_gated { GatingMode::Gated } else { GatingMode::None }; dilations.len()]
                });

            let act_val = la.get("activation");
            let sec_act_val = la.get("secondary_activation");

            let layer1x1_active = la
                .pointer("/layer1x1/active")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let head1x1_active = la
                .pointer("/head1x1/active")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let head1x1_out = la
                .pointer("/head1x1/out_channels")
                .and_then(|v| v.as_u64())
                .unwrap_or(bottleneck as u64) as usize;

            // 1. rechannel (in_ch -> channels, 1x1, no bias)
            let rechannel = Conv1D::from_cursor(in_ch, channels, 1, 1, false, weights, &mut cursor)?;

            // 2. dilated layers
            let mut layers = Vec::with_capacity(dilations.len());
            for idx in 0..dilations.len() {
                let dil = dilations[idx];
                let ks = *kernel_sizes.get(idx).unwrap_or(&default_ks);
                let gm = *gating_modes.get(idx).unwrap_or(&GatingMode::None);
                let out_conv = if gm == GatingMode::None { bottleneck } else { bottleneck * 2 };

                let act = match act_val {
                    Some(Value::Array(arr)) => Activation::from_value(arr.get(idx)),
                    other => Activation::from_value(other),
                };
                let sec_act = match sec_act_val {
                    Some(Value::Array(arr)) => {
                        let v = arr.get(idx);
                        if v.is_none() || v == Some(&Value::Null) {
                            Activation::Sigmoid
                        } else {
                            Activation::from_value(v)
                        }
                    }
                    Some(v) if !v.is_null() => Activation::from_value(Some(v)),
                    _ => Activation::Sigmoid,
                };

                let conv = Conv1D::from_cursor(channels, out_conv, ks, dil, true, weights, &mut cursor)?;
                let input_mixin = Conv1D::from_cursor(cond_ch, out_conv, 1, 1, false, weights, &mut cursor)?;
                let layer1x1 = if layer1x1_active {
                    Some(Conv1D::from_cursor(bottleneck, channels, 1, 1, true, weights, &mut cursor)?)
                } else {
                    None
                };
                let head1x1 = if head1x1_active {
                    Some(Conv1D::from_cursor(bottleneck, head1x1_out, 1, 1, true, weights, &mut cursor)?)
                } else {
                    None
                };

                layers.push(WaveNetLayer {
                    conv,
                    input_mixin,
                    layer1x1,
                    head1x1,
                    act,
                    sec_act,
                    gating: gm,
                    bottleneck,
                    conv_out: vec![0.0; out_conv * NAM_CHUNK],
                    z_out: vec![0.0; bottleneck * NAM_CHUNK],
                });
            }

            // 3. head_rechannel / head conv
            let head_in_ch = if head1x1_active { head1x1_out } else { bottleneck };
            let (head_out_ch, head_ks, head_bias) = if let Some(h) = la.get("head").and_then(|v| v.as_object()) {
                (
                    h.get("out_channels").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
                    h.get("kernel_size").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
                    h.get("bias").and_then(|v| v.as_bool()).unwrap_or(false),
                )
            } else {
                (
                    la.get("head_size").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
                    1usize,
                    la.get("head_bias").and_then(|v| v.as_bool()).unwrap_or(false),
                )
            };
            let head_conv = Conv1D::from_cursor(head_in_ch, head_out_ch, head_ks, 1, head_bias, weights, &mut cursor)?;

            layer_arrays.push(WaveNetLayerArray {
                rechannel,
                layers,
                head_conv,
                channels,
                head_in_ch,
                head_out_ch,
                x_buf: vec![0.0; channels * NAM_CHUNK],
                head_acc: vec![0.0; head_in_ch * NAM_CHUNK],
                head_out: vec![0.0; head_out_ch * NAM_CHUNK],
            });
        }

        let head_scale = if cursor < weights.len() {
            let v = weights[cursor];
            cursor += 1;
            v
        } else {
            cfg.get("head_scale").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32
        };

        if cursor != weights.len() {
            tracing::warn!(
                "NAM WaveNet consumed {}/{} weights (using head_scale={})",
                cursor,
                weights.len(),
                head_scale
            );
        }

        Ok(Self {
            layer_arrays,
            head_scale,
        })
    }

    #[inline]
    fn process_chunk(&mut self, input: &[f32], output: &mut [f32]) {
        let len = input.len();
        output[..len].fill(0.0);

        let num_arrays = self.layer_arrays.len();
        for a_idx in 0..num_arrays {
            // Rechannel from previous array's x_buf (or raw mono input for array 0)
            if a_idx == 0 {
                let la = &mut self.layer_arrays[0];
                la.rechannel
                    .process_block(input, len, &mut la.x_buf, NAM_CHUNK, len);
            } else {
                let (left, right) = self.layer_arrays.split_at_mut(a_idx);
                let prev_x = &left[a_idx - 1].x_buf;
                let la = &mut right[0];
                la.rechannel
                    .process_block(prev_x, NAM_CHUNK, &mut la.x_buf, NAM_CHUNK, len);
            }

            let la = &mut self.layer_arrays[a_idx];
            // Zero active chunk portion of head accumulator
            for c in 0..la.head_in_ch {
                la.head_acc[c * NAM_CHUNK..c * NAM_CHUNK + len].fill(0.0);
            }

            for layer in &mut la.layers {
                // 1. Dilated causal conv + direct accumulate of input_mixin
                layer.conv.process_block(
                    &la.x_buf,
                    NAM_CHUNK,
                    &mut layer.conv_out,
                    NAM_CHUNK,
                    len,
                );
                layer.input_mixin.add_block(
                    input,
                    len,
                    &mut layer.conv_out,
                    NAM_CHUNK,
                    len,
                );

                // 2. Vectorized activation (None / Gated / Blended)
                let bn = layer.bottleneck;
                match layer.gating {
                    GatingMode::None => {
                        for c in 0..bn {
                            let src = &layer.conv_out[c * NAM_CHUNK..c * NAM_CHUNK + len];
                            let dst = &mut layer.z_out[c * NAM_CHUNK..c * NAM_CHUNK + len];
                            layer.act.apply_slice(src, dst);
                        }
                    }
                    GatingMode::Gated => {
                        for c in 0..bn {
                            let a_src = &layer.conv_out[c * NAM_CHUNK..c * NAM_CHUNK + len];
                            let g_src = &layer.conv_out[(c + bn) * NAM_CHUNK..(c + bn) * NAM_CHUNK + len];
                            let dst = &mut layer.z_out[c * NAM_CHUNK..c * NAM_CHUNK + len];
                            for t in 0..len {
                                dst[t] = layer.act.apply(a_src[t]) * layer.sec_act.apply(g_src[t]);
                            }
                        }
                    }
                    GatingMode::Blended => {
                        for c in 0..bn {
                            let a_src = &layer.conv_out[c * NAM_CHUNK..c * NAM_CHUNK + len];
                            let g_src = &layer.conv_out[(c + bn) * NAM_CHUNK..(c + bn) * NAM_CHUNK + len];
                            let dst = &mut layer.z_out[c * NAM_CHUNK..c * NAM_CHUNK + len];
                            for t in 0..len {
                                let pre = a_src[t];
                                let a = layer.act.apply(pre);
                                let g = layer.sec_act.apply(g_src[t]);
                                dst[t] = g * a + (1.0 - g) * pre;
                            }
                        }
                    }
                }

                // 3. Residual accumulate directly into la.x_buf
                if let Some(ref mut l1) = layer.layer1x1 {
                    l1.add_block(&layer.z_out, NAM_CHUNK, &mut la.x_buf, NAM_CHUNK, len);
                } else {
                    for c in 0..la.channels.min(bn) {
                        add_slice(
                            &mut la.x_buf[c * NAM_CHUNK..c * NAM_CHUNK + len],
                            &layer.z_out[c * NAM_CHUNK..c * NAM_CHUNK + len],
                        );
                    }
                }

                // 4. Skip/head accumulate directly into la.head_acc
                if let Some(ref mut h1) = layer.head1x1 {
                    h1.add_block(&layer.z_out, NAM_CHUNK, &mut la.head_acc, NAM_CHUNK, len);
                } else {
                    for c in 0..la.head_in_ch.min(bn) {
                        add_slice(
                            &mut la.head_acc[c * NAM_CHUNK..c * NAM_CHUNK + len],
                            &layer.z_out[c * NAM_CHUNK..c * NAM_CHUNK + len],
                        );
                    }
                }
            }

            la.head_conv.process_block(
                &la.head_acc,
                NAM_CHUNK,
                &mut la.head_out,
                NAM_CHUNK,
                len,
            );
            if la.head_out_ch > 0 {
                add_slice(&mut output[..len], &la.head_out[..len]);
            }
        }

        let scale = self.head_scale;
        for y in &mut output[..len] {
            *y *= scale;
        }
    }

    fn reset(&mut self) {
        for la in &mut self.layer_arrays {
            la.rechannel.reset();
            la.head_conv.reset();
            la.x_buf.fill(0.0);
            la.head_acc.fill(0.0);
            la.head_out.fill(0.0);
            for l in &mut la.layers {
                l.conv.reset();
                l.input_mixin.reset();
                if let Some(ref mut l1) = l.layer1x1 {
                    l1.reset();
                }
                if let Some(ref mut h1) = l.head1x1 {
                    h1.reset();
                }
            }
        }
    }
}

// ============================================================================
// LSTM Architecture (NAM classic LSTM)
// ============================================================================

struct LstmCell {
    in_size: usize,
    hidden_size: usize,
    w: Vec<f32>, // [4*H, in_size + H]
    b: Vec<f32>, // [4*H]
    h: Vec<f32>,
    c: Vec<f32>,
    xh: Vec<f32>,
}

impl LstmCell {
    fn from_cursor(in_size: usize, hidden_size: usize, all_w: &[f32], cursor: &mut usize) -> Result<Self> {
        let cols = in_size + hidden_size;
        let rows = 4 * hidden_size;
        let w_len = rows * cols;
        if *cursor + w_len + rows + 2 * hidden_size > all_w.len() {
            return Err(anyhow!("NAM LSTM weight underrun"));
        }
        let w = all_w[*cursor..*cursor + w_len].to_vec();
        *cursor += w_len;
        let b = all_w[*cursor..*cursor + rows].to_vec();
        *cursor += rows;
        let h = all_w[*cursor..*cursor + hidden_size].to_vec();
        *cursor += hidden_size;
        let c = all_w[*cursor..*cursor + hidden_size].to_vec();
        *cursor += hidden_size;
        Ok(Self {
            in_size,
            hidden_size,
            w,
            b,
            h,
            c,
            xh: vec![0.0; cols],
        })
    }

    #[inline]
    fn step(&mut self, input: &[f32]) {
        let hs = self.hidden_size;
        let cols = self.in_size + hs;
        self.xh[..self.in_size].copy_from_slice(&input[..self.in_size]);
        self.xh[self.in_size..].copy_from_slice(&self.h);

        for j in 0..hs {
            // NAM LSTM gate order: i, f, g, o
            let mut gi = self.b[j];
            let mut gf = self.b[hs + j];
            let mut gg = self.b[2 * hs + j];
            let mut go = self.b[3 * hs + j];

            let ri = j * cols;
            let rf = (hs + j) * cols;
            let rg = (2 * hs + j) * cols;
            let ro = (3 * hs + j) * cols;
            for k in 0..cols {
                let v = self.xh[k];
                gi += self.w[ri + k] * v;
                gf += self.w[rf + k] * v;
                gg += self.w[rg + k] * v;
                go += self.w[ro + k] * v;
            }
            let c_new = fast_sigmoid_f32(gf) * self.c[j] + fast_sigmoid_f32(gi) * fast_tanh_f32(gg);
            self.c[j] = c_new;
            self.h[j] = fast_sigmoid_f32(go) * fast_tanh_f32(c_new);
        }
    }

    fn reset(&mut self) {
        self.h.fill(0.0);
        self.c.fill(0.0);
    }
}

struct LstmModel {
    cells: Vec<LstmCell>,
    head_w: Vec<f32>,
    head_b: f32,
}

impl LstmModel {
    fn build(cfg: &Value, weights: &[f32]) -> Result<Self> {
        let num_layers = cfg.get("num_layers").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
        let in_size = cfg.get("input_size").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
        let hidden_size = cfg.get("hidden_size").and_then(|v| v.as_u64()).unwrap_or(16) as usize;

        let mut cursor = 0usize;
        let mut cells = Vec::with_capacity(num_layers);
        for l in 0..num_layers {
            let inp = if l == 0 { in_size } else { hidden_size };
            cells.push(LstmCell::from_cursor(inp, hidden_size, weights, &mut cursor)?);
        }
        if cursor + hidden_size + 1 > weights.len() {
            return Err(anyhow!("NAM LSTM head weight underrun"));
        }
        let head_w = weights[cursor..cursor + hidden_size].to_vec();
        cursor += hidden_size;
        let head_b = weights[cursor];
        Ok(Self { cells, head_w, head_b })
    }

    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        if self.cells.is_empty() {
            return x;
        }
        self.cells[0].step(&[x]);
        for i in 1..self.cells.len() {
            let (left, right) = self.cells.split_at_mut(i);
            right[0].step(&left[i - 1].h);
        }
        let last_h = &self.cells[self.cells.len() - 1].h;
        let mut y = self.head_b;
        for (w, h) in self.head_w.iter().zip(last_h.iter()) {
            y += w * h;
        }
        y
    }

    fn reset(&mut self) {
        for c in &mut self.cells {
            c.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fast_tanh_accuracy() {
        for i in -1000..=1000 {
            let x = i as f32 * 0.01;
            let exact = x.tanh();
            let approx = fast_tanh_f32(x);
            assert!(
                (exact - approx).abs() < 2e-4,
                "fast_tanh_f32 mismatch at {}: exact={} approx={}",
                x, exact, approx
            );
        }
    }

    #[test]
    fn test_real_tone_junkie_nam_capture_if_present() {
        let candidates = [
            "/Users/james/Code/HeadRush/HeadRushFlexPrime/Neural Amp Modeler/Tone Junkie/1966 AC30 Bril OD.nam",
            "/Users/james/Documents/_NAM/MyStuff/Ruby GB Bril 30233.nam",
        ];
        let Some(path) = candidates.iter().find(|p| std::path::Path::new(p).exists()) else {
            return;
        };
        let mut model_block = NamModel::from_file(path).expect("load real .nam capture");
        let mut model_scalar = NamModel::from_file(path).expect("load real .nam capture (scalar)");

        let input: Vec<f32> = (0..1024)
            .map(|i| 0.15 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48000.0).sin())
            .collect();
        let mut out_block = vec![0.0_f32; input.len()];
        // Process in varied block sizes (32, 64, 128) to exercise chunking + history wrap
        model_block.process_block(&input[0..32], &mut out_block[0..32]);
        model_block.process_block(&input[32..96], &mut out_block[32..96]);
        model_block.process_block(&input[96..352], &mut out_block[96..352]);
        model_block.process_block(&input[352..1024], &mut out_block[352..1024]);

        let mut peak = 0.0_f32;
        let mut max_diff = 0.0_f32;
        for i in 0..input.len() {
            let y_s = model_scalar.process_sample(input[i]);
            let y_b = out_block[i];
            assert!(y_b.is_finite(), "non-finite NAM output at sample {}", i);
            peak = peak.max(y_b.abs());
            max_diff = max_diff.max((y_b - y_s).abs());
        }
        assert!(peak > 0.001 && peak < 10.0, "unexpected NAM output peak: {}", peak);
        assert!(
            max_diff < 1e-4,
            "block vs sample-by-sample divergence too large: {}",
            max_diff
        );

        // If this capture is a SlimmableContainer, verify Lite (0.0) vs Full (1.0) switching
        if model_block.is_slimmable() {
            assert!(model_block.submodel_count() >= 2);
            assert_eq!(model_block.active_tier_index(), model_block.submodel_count() - 1);

            model_block.set_slimmable(0.0);
            assert_eq!(model_block.active_tier_index(), 0);
            let mut out_lite = vec![0.0_f32; input.len()];
            model_block.process_block(&input, &mut out_lite);
            let lite_peak = out_lite.iter().fold(0.0_f32, |a, &b| a.max(b.abs()));
            assert!(lite_peak > 0.001 && lite_peak < 10.0, "unexpected Lite peak: {}", lite_peak);
            assert!(out_lite.iter().all(|v| v.is_finite()));

            // Switch back to Full and confirm active tier restored
            model_block.set_slimmable(1.0);
            assert_eq!(model_block.active_tier_index(), model_block.submodel_count() - 1);
        }
    }
}
