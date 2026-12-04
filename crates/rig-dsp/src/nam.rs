use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::fs;

/// Pure-Rust real-time inference engine for Neural Amp Modeler (`.nam`) captures.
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

        // Unwrap NAM v0.7 SlimmableContainer -> choose full-quality submodel (last entry)
        if arch == "SlimmableContainer" {
            let submodels = root
                .pointer("/config/submodels")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("SlimmableContainer missing config.submodels"))?;
            let chosen = submodels
                .last()
                .and_then(|s| s.get("model"))
                .ok_or_else(|| anyhow!("SlimmableContainer has no submodels"))?;
            let mut m = Self::from_json(chosen, &name)?;
            m.name = name;
            return Ok(m);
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

    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let y = match &mut self.inner {
            NamArch::WaveNet(w) => w.process_sample(x),
            NamArch::Lstm(l) => l.process_sample(x),
        };
        if y.is_finite() { y } else { 0.0 }
    }

    pub fn reset(&mut self) {
        match &mut self.inner {
            NamArch::WaveNet(w) => w.reset(),
            NamArch::Lstm(l) => l.reset(),
        }
    }
}

// ============================================================================
// Activations
// ============================================================================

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
            Self::Tanh => x.tanh(),
            Self::ReLU => x.max(0.0),
            Self::LeakyReLU(s) => if x > 0.0 { x } else { s * x },
            Self::Sigmoid => 1.0 / (1.0 + (-x).exp()),
            Self::SiLU => x / (1.0 + (-x).exp()),
            Self::Hardtanh => x.clamp(-1.0, 1.0),
            Self::Linear => x,
        }
    }
}

// ============================================================================
// Causal Dilated Conv1D (Pre-allocated Ring Buffer, Zero RT Allocations)
// ============================================================================

struct Conv1D {
    in_ch: usize,
    out_ch: usize,
    kernel_size: usize,
    dilation: usize,
    /// Layout: [out_ch][in_ch][k] where k=0 is oldest sample, k=kernel_size-1 is current sample.
    weights: Vec<f32>,
    bias: Vec<f32>,
    has_bias: bool,
    /// Ring buffer of past input vectors: length `buf_len * in_ch`.
    ring: Vec<f32>,
    buf_len: usize,
    write_pos: usize,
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
        let weights = all_w[*cursor..*cursor + w_len].to_vec();
        *cursor += w_len;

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

        let buf_len = ((kernel_size.saturating_sub(1)) * dilation) + 1;
        Ok(Self {
            in_ch,
            out_ch,
            kernel_size,
            dilation,
            weights,
            bias,
            has_bias,
            ring: vec![0.0; buf_len * in_ch],
            buf_len,
            write_pos: 0,
        })
    }

    #[inline]
    fn process_into(&mut self, input: &[f32], output: &mut [f32]) {
        // Store current input vector at write_pos
        let base = self.write_pos * self.in_ch;
        self.ring[base..base + self.in_ch].copy_from_slice(&input[..self.in_ch]);

        let ks = self.kernel_size;
        let in_ch = self.in_ch;
        let out_ch = self.out_ch;
        let dil = self.dilation;
        let blen = self.buf_len;

        if ks == 1 {
            // Fast 1x1 matmul path
            for o in 0..out_ch {
                let mut acc = if self.has_bias { self.bias[o] } else { 0.0 };
                let w_row = &self.weights[o * in_ch..(o + 1) * in_ch];
                for i in 0..in_ch {
                    acc += w_row[i] * input[i];
                }
                output[o] = acc;
            }
        } else {
            let stride_o = in_ch * ks;
            for o in 0..out_ch {
                let mut acc = if self.has_bias { self.bias[o] } else { 0.0 };
                let w_o = o * stride_o;
                for k in 0..ks {
                    let age = (ks - 1 - k) * dil;
                    let idx = (self.write_pos + blen - age) % blen;
                    let r_off = idx * in_ch;
                    for i in 0..in_ch {
                        acc += self.weights[w_o + i * ks + k] * self.ring[r_off + i];
                    }
                }
                output[o] = acc;
            }
        }

        self.write_pos = (self.write_pos + 1) % blen;
    }

    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.write_pos = 0;
    }
}

// ============================================================================
// WaveNet Architecture (v0.5 & v0.7)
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
    // Pre-allocated scratch buffers
    conv_out: Vec<f32>,
    mix_out: Vec<f32>,
    z_out: Vec<f32>,
    res_out: Vec<f32>,
    head_tmp: Vec<f32>,
}

struct WaveNetLayerArray {
    rechannel: Conv1D,
    layers: Vec<WaveNetLayer>,
    head_conv: Conv1D,
    channels: usize,
    head_in_ch: usize,
    head_out_ch: usize,
    // Scratch buffers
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
                    conv_out: vec![0.0; out_conv],
                    mix_out: vec![0.0; out_conv],
                    z_out: vec![0.0; bottleneck],
                    res_out: vec![0.0; channels],
                    head_tmp: vec![0.0; if head1x1_active { head1x1_out } else { bottleneck }],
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
                x_buf: vec![0.0; channels],
                head_acc: vec![0.0; head_in_ch],
                head_out: vec![0.0; head_out_ch],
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
            // Non-fatal note if trailing optional post-head exists, but standard NAM v0.5/v0.7 matches exactly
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
    fn process_sample(&mut self, x: f32) -> f32 {
        let cond = [x];
        let mut prev_out_scalar = x;
        let mut first_array = true;
        let mut head_sum = 0.0_f32;

        // Carry output vector from array i to array i+1 without allocation
        let num_arrays = self.layer_arrays.len();
        for a_idx in 0..num_arrays {
            // Rechannel from previous array's output (or raw input scalar for array 0)
            if first_array {
                let la = &mut self.layer_arrays[a_idx];
                la.rechannel.process_into(&[prev_out_scalar], &mut la.x_buf);
                first_array = false;
            } else {
                // Split borrow: read previous array's x_buf into current array's rechannel
                let (left, right) = self.layer_arrays.split_at_mut(a_idx);
                let prev_x = &left[a_idx - 1].x_buf;
                let la = &mut right[0];
                la.rechannel.process_into(prev_x, &mut la.x_buf);
            }

            let la = &mut self.layer_arrays[a_idx];
            la.head_acc.fill(0.0);

            for layer in &mut la.layers {
                layer.conv.process_into(&la.x_buf, &mut layer.conv_out);
                layer.input_mixin.process_into(&cond, &mut layer.mix_out);

                let bn = layer.bottleneck;
                match layer.gating {
                    GatingMode::None => {
                        for c in 0..bn {
                            layer.z_out[c] = layer.act.apply(layer.conv_out[c] + layer.mix_out[c]);
                        }
                    }
                    GatingMode::Gated => {
                        for c in 0..bn {
                            let a = layer.act.apply(layer.conv_out[c] + layer.mix_out[c]);
                            let g = layer.sec_act.apply(layer.conv_out[c + bn] + layer.mix_out[c + bn]);
                            layer.z_out[c] = a * g;
                        }
                    }
                    GatingMode::Blended => {
                        for c in 0..bn {
                            let pre = layer.conv_out[c] + layer.mix_out[c];
                            let a = layer.act.apply(pre);
                            let g = layer.sec_act.apply(layer.conv_out[c + bn] + layer.mix_out[c + bn]);
                            layer.z_out[c] = g * a + (1.0 - g) * pre;
                        }
                    }
                }

                // Residual path -> x_buf
                if let Some(ref mut l1) = layer.layer1x1 {
                    l1.process_into(&layer.z_out, &mut layer.res_out);
                    for c in 0..la.channels {
                        la.x_buf[c] += layer.res_out[c];
                    }
                } else {
                    for c in 0..la.channels.min(bn) {
                        la.x_buf[c] += layer.z_out[c];
                    }
                }

                // Skip/head accumulation
                if let Some(ref mut h1) = layer.head1x1 {
                    h1.process_into(&layer.z_out, &mut layer.head_tmp);
                    for c in 0..la.head_in_ch {
                        la.head_acc[c] += layer.head_tmp[c];
                    }
                } else {
                    for c in 0..la.head_in_ch.min(bn) {
                        la.head_acc[c] += layer.z_out[c];
                    }
                }
            }

            la.head_conv.process_into(&la.head_acc, &mut la.head_out);
            if la.head_out_ch > 0 {
                // Note: In NAM WaveNet, final head is sum across layer arrays (or carried into next array's head)
                head_sum += la.head_out[0];
            }
            prev_out_scalar = la.x_buf[0];
        }

        head_sum * self.head_scale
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
                if let Some(ref mut l1) = l.layer1x1 { l1.reset(); }
                if let Some(ref mut h1) = l.head1x1 { h1.reset(); }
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

        let sig = |x: f32| 1.0 / (1.0 + (-x).exp());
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
            let c_new = sig(gf) * self.c[j] + sig(gi) * gg.tanh();
            self.c[j] = c_new;
            self.h[j] = sig(go) * c_new.tanh();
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
    fn test_real_tone_junkie_nam_capture_if_present() {
        let path = "/Users/james/Code/HeadRush/HeadRushFlexPrime/Neural Amp Modeler/Tone Junkie/1966 AC30 Bril OD.nam";
        if !std::path::Path::new(path).exists() {
            return;
        }
        let mut model = NamModel::from_file(path).expect("load real Tone Junkie .nam capture");
        assert!(model.name.contains("AC30"));

        let mut peak = 0.0_f32;
        for i in 0..1024 {
            let x = 0.15 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48000.0).sin();
            let y = model.process_sample(x);
            assert!(y.is_finite(), "non-finite NAM output at sample {}", i);
            peak = peak.max(y.abs());
        }
        assert!(peak > 0.001 && peak < 10.0, "unexpected NAM output peak: {}", peak);
    }
}
