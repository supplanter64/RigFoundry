use rig_core::GlobalEqConfig;
use std::f32::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiquadMode {
    Peak,
    LowShelf,
    HighShelf,
    LowCut,
    HighCut,
}

impl BiquadMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "low_shelf" => Self::LowShelf,
            "high_shelf" => Self::HighShelf,
            "low_cut" => Self::LowCut,
            "high_cut" => Self::HighCut,
            _ => Self::Peak,
        }
    }
}

/// Transposed Direct Form II biquad filter (clean & stable under parameter modulation).
#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

impl Biquad {
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    pub fn set_params(&mut self, mode: BiquadMode, sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) {
        let sr = sample_rate.max(8000.0);
        let freq = freq_hz.clamp(15.0, sr * 0.45);
        let q = q.clamp(0.2, 12.0);
        let w0 = 2.0 * PI * freq / sr;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);
        let a_lin = 10.0_f32.powf(gain_db / 40.0);

        let (b0, b1, b2, a0, a1, a2) = match mode {
            BiquadMode::Peak => (
                1.0 + alpha * a_lin,
                -2.0 * cos_w0,
                1.0 - alpha * a_lin,
                1.0 + alpha / a_lin,
                -2.0 * cos_w0,
                1.0 - alpha / a_lin,
            ),
            BiquadMode::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * a_lin.sqrt() * alpha;
                (
                    a_lin * ((a_lin + 1.0) - (a_lin - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a_lin * ((a_lin - 1.0) - (a_lin + 1.0) * cos_w0),
                    a_lin * ((a_lin + 1.0) - (a_lin - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a_lin + 1.0) + (a_lin - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a_lin - 1.0) + (a_lin + 1.0) * cos_w0),
                    (a_lin + 1.0) + (a_lin - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            BiquadMode::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * a_lin.sqrt() * alpha;
                (
                    a_lin * ((a_lin + 1.0) + (a_lin - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a_lin * ((a_lin - 1.0) + (a_lin + 1.0) * cos_w0),
                    a_lin * ((a_lin + 1.0) + (a_lin - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a_lin + 1.0) - (a_lin - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a_lin - 1.0) - (a_lin + 1.0) * cos_w0),
                    (a_lin + 1.0) - (a_lin - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            BiquadMode::LowCut => (
                (1.0 + cos_w0) * 0.5,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) * 0.5,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            BiquadMode::HighCut => (
                (1.0 - cos_w0) * 0.5,
                1.0 - cos_w0,
                (1.0 - cos_w0) * 0.5,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
        };

        let inv_a0 = 1.0 / a0;
        self.b0 = b0 * inv_a0;
        self.b1 = b1 * inv_a0;
        self.b2 = b2 * inv_a0;
        self.a1 = a1 * inv_a0;
        self.a2 = a2 * inv_a0;
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    /// Magnitude response in dB at frequency `freq_hz`.
    pub fn magnitude_db(&self, sample_rate: f32, freq_hz: f32) -> f32 {
        let w = 2.0 * PI * freq_hz / sample_rate;
        let cos_w = w.cos();
        let sin_w = w.sin();
        let cos_2w = (2.0 * w).cos();
        let sin_2w = (2.0 * w).sin();

        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -self.b1 * sin_w - self.b2 * sin_2w;
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -self.a1 * sin_w - self.a2 * sin_2w;

        let mag_sq = (num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im).max(1e-12);
        10.0 * mag_sq.max(1e-12).log10()
    }
}

/// Per-sample coefficient-smoothed biquad for zipper-free realtime EQ sweeping and bypass.
///
/// Because the 2nd-order Schur-Cohn stability triangle (`|a2| < 1`, `|a1| < 1 + a2`) is convex,
/// linear interpolation between any two stable coefficient sets (including unity bypass `a1=a2=0`)
/// is unconditionally stable.
#[derive(Debug, Clone, Copy, Default)]
pub struct SmoothedBiquad {
    cur: Biquad,
    target: Biquad,
    settled: bool,
}

impl SmoothedBiquad {
    pub fn snap_params(&mut self, mode: BiquadMode, sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) {
        self.target.set_params(mode, sample_rate, freq_hz, q, gain_db);
        self.cur.b0 = self.target.b0;
        self.cur.b1 = self.target.b1;
        self.cur.b2 = self.target.b2;
        self.cur.a1 = self.target.a1;
        self.cur.a2 = self.target.a2;
        self.settled = true;
    }

    pub fn snap_bypass(&mut self) {
        self.target = Biquad::default();
        self.cur.b0 = 1.0;
        self.cur.b1 = 0.0;
        self.cur.b2 = 0.0;
        self.cur.a1 = 0.0;
        self.cur.a2 = 0.0;
        self.settled = true;
    }

    pub fn set_target_params(&mut self, mode: BiquadMode, sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) {
        self.target.set_params(mode, sample_rate, freq_hz, q, gain_db);
        self.settled = false;
    }

    pub fn set_target_bypass(&mut self) {
        self.target.b0 = 1.0;
        self.target.b1 = 0.0;
        self.target.b2 = 0.0;
        self.target.a1 = 0.0;
        self.target.a2 = 0.0;
        self.settled = false;
    }

    pub fn reset(&mut self) {
        self.cur.reset();
        self.target.reset();
    }

    #[inline(always)]
    pub fn process(&mut self, x: f32, slew: f32) -> f32 {
        if !self.settled {
            let db0 = self.target.b0 - self.cur.b0;
            let db1 = self.target.b1 - self.cur.b1;
            let db2 = self.target.b2 - self.cur.b2;
            let da1 = self.target.a1 - self.cur.a1;
            let da2 = self.target.a2 - self.cur.a2;
            let err = db0.abs().max(db1.abs()).max(db2.abs()).max(da1.abs()).max(da2.abs());
            if err < 1e-6 {
                self.cur.b0 = self.target.b0;
                self.cur.b1 = self.target.b1;
                self.cur.b2 = self.target.b2;
                self.cur.a1 = self.target.a1;
                self.cur.a2 = self.target.a2;
                self.settled = true;
            } else {
                self.cur.b0 += db0 * slew;
                self.cur.b1 += db1 * slew;
                self.cur.b2 += db2 * slew;
                self.cur.a1 += da1 * slew;
                self.cur.a2 += da2 * slew;
            }
        }
        self.cur.process(x)
    }
}

/// Compute log-spaced frequency response points (20 Hz .. 20 kHz) for Global EQ SVG plot.
pub fn compute_eq_curve(eq: &GlobalEqConfig, sample_rate: f32, num_points: usize) -> Vec<(f32, f32)> {
    let n = num_points.max(16);
    let mut filters = [Biquad::default(); 4];
    for (i, band) in eq.bands.iter().enumerate() {
        if band.enabled {
            filters[i].set_params(
                BiquadMode::from_str(&band.mode),
                sample_rate,
                band.freq_hz,
                band.q,
                band.gain_db,
            );
        }
    }

    let f_min = 20.0_f32.ln();
    let f_max = 20000.0_f32.ln();
    (0..n)
        .map(|i| {
            let t = i as f32 / (n - 1) as f32;
            let freq = (f_min + t * (f_max - f_min)).exp();
            let mut db = if eq.enabled { eq.master_gain_db } else { 0.0 };
            if eq.enabled {
                for (b, f) in eq.bands.iter().zip(filters.iter()) {
                    if b.enabled {
                        db += f.magnitude_db(sample_rate, freq);
                    }
                }
            }
            (freq, db.clamp(-24.0, 24.0))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smoothed_biquad_sweeps_cleanly_and_converges() {
        let sr = 48000.0_f32;
        let slew = 1.0 - (-1.0 / (0.006 * sr)).exp();
        let mut f = SmoothedBiquad::default();
        f.snap_params(BiquadMode::Peak, sr, 400.0, 1.5, 0.0);

        // Rapid sweep across wide frequency & gain range while feeding a 1 kHz sine wave
        let mut phase = 0.0_f32;
        let dp = 2.0 * PI * 1000.0 / sr;
        for step in 0..40 {
            let freq = 80.0 + step as f32 * 250.0;
            let gain = -12.0 + step as f32 * 0.6;
            f.set_target_params(BiquadMode::Peak, sr, freq, 2.5, gain);
            for _ in 0..64 {
                let x = phase.sin() * 0.25;
                phase += dp;
                let y = f.process(x, slew);
                assert!(y.is_finite() && y.abs() < 4.0, "unstable sample: {}", y);
            }
        }

        // Now settle on +6 dB boost at 1 kHz and verify RMS gain matches ~2x (~+6 dB)
        f.set_target_params(BiquadMode::Peak, sr, 1000.0, 1.0, 6.0);
        for _ in 0..4800 {
            let x = phase.sin() * 0.25;
            phase += dp;
            let _ = f.process(x, slew);
        }
        let mut in_sq = 0.0_f32;
        let mut out_sq = 0.0_f32;
        for _ in 0..2400 {
            let x = phase.sin() * 0.25;
            phase += dp;
            let y = f.process(x, slew);
            in_sq += x * x;
            out_sq += y * y;
        }
        let gain_db = 10.0 * (out_sq / in_sq).log10();
        assert!((gain_db - 6.0).abs() < 0.25, "expected ~6 dB, got {:.2} dB", gain_db);

        // Smooth transition to bypass should return to unity (~0 dB)
        f.set_target_bypass();
        for _ in 0..4800 {
            let x = phase.sin() * 0.25;
            phase += dp;
            let _ = f.process(x, slew);
        }
        let mut in_sq2 = 0.0_f32;
        let mut out_sq2 = 0.0_f32;
        for _ in 0..2400 {
            let x = phase.sin() * 0.25;
            phase += dp;
            let y = f.process(x, slew);
            in_sq2 += x * x;
            out_sq2 += y * y;
        }
        let bypass_db = 10.0 * (out_sq2 / in_sq2).log10();
        assert!(bypass_db.abs() < 0.05, "expected ~0 dB bypass, got {:.2} dB", bypass_db);
    }
}
