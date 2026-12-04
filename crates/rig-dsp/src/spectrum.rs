use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::f32::consts::PI;
use std::sync::Arc;

pub const SPECTRUM_FFT_SIZE: usize = 2048;
pub const SPECTRUM_RING_SIZE: usize = 4096;
pub const SPECTRUM_BINS: usize = 64;

/// Off-audio-thread real-time FFT spectrum analyzer (64 log-spaced bins across 20 Hz..20 kHz).
pub struct SpectrumAnalyzer {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex<f32>>,
    smoothed_db: Vec<f32>,
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl SpectrumAnalyzer {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(SPECTRUM_FFT_SIZE);
        let n = SPECTRUM_FFT_SIZE;
        // Hann window normalized for coherent sine amplitude (sum of Hann ≈ N/2, so 2/N peak scaling)
        let window: Vec<f32> = (0..n)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (n - 1) as f32).cos()))
            .collect();
        Self {
            fft,
            window,
            buf: vec![Complex::new(0.0, 0.0); n],
            smoothed_db: vec![-96.0; SPECTRUM_BINS],
        }
    }

    pub fn reset(&mut self) {
        for v in &mut self.smoothed_db {
            *v = -96.0;
        }
    }

    /// Analyze the latest `SPECTRUM_FFT_SIZE` mono samples and return `SPECTRUM_BINS` smoothed dBFS values.
    pub fn analyze(&mut self, samples: &[f32], sample_rate: f32) -> Vec<f32> {
        let n = SPECTRUM_FFT_SIZE;
        let sr = sample_rate.max(8000.0);
        let len = samples.len().min(n);
        let pad = n - len;

        for i in 0..pad {
            self.buf[i] = Complex::new(0.0, 0.0);
        }
        for i in 0..len {
            let s = samples[i];
            let clean = if s.is_finite() { s } else { 0.0 };
            self.buf[pad + i] = Complex::new(clean * self.window[pad + i], 0.0);
        }

        self.fft.process(&mut self.buf);

        // Coherent gain of Hann window is 0.5, single-sided FFT factor is 2 / N -> total 4 / N
        let scale = 4.0 / n as f32;
        let half = n / 2;
        let bin_hz = sr / n as f32;
        let f_min = 20.0_f32.ln();
        let f_max = 20000.0_f32.ln();

        let mut out = Vec::with_capacity(SPECTRUM_BINS);
        for b in 0..SPECTRUM_BINS {
            let t0 = (b as f32 - 0.5).max(0.0) / (SPECTRUM_BINS - 1) as f32;
            let t1 = (b as f32 + 0.5).min((SPECTRUM_BINS - 1) as f32) / (SPECTRUM_BINS - 1) as f32;
            let f_lo = (f_min + t0 * (f_max - f_min)).exp();
            let f_hi = (f_min + t1 * (f_max - f_min)).exp();

            let k_lo = ((f_lo / bin_hz).floor() as usize).clamp(1, half - 1);
            let k_hi = ((f_hi / bin_hz).ceil() as usize).clamp(k_lo, half - 1);

            let mut max_mag_sq = 0.0_f32;
            for k in k_lo..=k_hi {
                let c = self.buf[k];
                let m2 = c.re * c.re + c.im * c.im;
                if m2 > max_mag_sq {
                    max_mag_sq = m2;
                }
            }
            let mag = max_mag_sq.sqrt() * scale;
            let db = if mag > 1e-5 {
                (20.0 * mag.log10()).clamp(-96.0, 0.0)
            } else {
                -96.0
            };

            // Fast attack, smooth visual release
            let prev = self.smoothed_db[b];
            let alpha = if db > prev { 0.62 } else { 0.18 };
            let next = prev + (db - prev) * alpha;
            self.smoothed_db[b] = next;
            out.push((next * 10.0).round() / 10.0);
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spectrum_analyzer_detects_1khz_peak() {
        let sr = 48000.0_f32;
        let samples: Vec<f32> = (0..SPECTRUM_FFT_SIZE)
            .map(|i| 0.5 * (2.0 * PI * 1000.0 * i as f32 / sr).sin())
            .collect();
        let mut analyzer = SpectrumAnalyzer::new();
        // Run a few frames so attack ballistics settle
        let mut bins = Vec::new();
        for _ in 0..8 {
            bins = analyzer.analyze(&samples, sr);
        }
        assert_eq!(bins.len(), SPECTRUM_BINS);

        // Find index of peak bin and verify it maps near 1000 Hz
        let (peak_idx, &peak_db) = bins
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap();
        let f_min = 20.0_f32.ln();
        let f_max = 20000.0_f32.ln();
        let peak_freq = (f_min + (peak_idx as f32 / (SPECTRUM_BINS - 1) as f32) * (f_max - f_min)).exp();

        assert!(
            (peak_freq - 1000.0).abs() < 160.0,
            "expected peak near 1000 Hz, got {:.1} Hz (bin {})",
            peak_freq,
            peak_idx
        );
        // 0.5 amplitude sine = -6.02 dBFS
        assert!(
            peak_db > -9.0 && peak_db < -3.0,
            "expected ~-6 dBFS peak, got {:.1} dB",
            peak_db
        );
        assert!(bins[0] < -45.0, "expected low energy at 20 Hz, got {:.1}", bins[0]);
        assert!(bins[SPECTRUM_BINS - 1] < -45.0, "expected low energy at 20 kHz, got {:.1}", bins[SPECTRUM_BINS - 1]);
    }
}
