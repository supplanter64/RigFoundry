use rig_core::TunerReading;

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Real-time YIN pitch detector tuned for electric guitar & bass (50 Hz .. 1350 Hz).
pub struct ChromaticTuner {
    sample_rate: f32,
    buf: Vec<f32>,
    write_pos: usize,
    filled: usize,
    diff: Vec<f32>,
    cmnd: Vec<f32>,
    last_reading: TunerReading,
    smoothed_freq: f32,
}

impl ChromaticTuner {
    pub fn new(sample_rate: f32) -> Self {
        let win = 2048;
        Self {
            sample_rate: sample_rate.max(22050.0),
            buf: vec![0.0; win],
            write_pos: 0,
            filled: 0,
            diff: vec![0.0; win / 2],
            cmnd: vec![0.0; win / 2],
            last_reading: TunerReading::default(),
            smoothed_freq: 0.0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(22050.0);
        self.filled = 0;
        self.write_pos = 0;
        self.smoothed_freq = 0.0;
    }

    /// Push mono input samples into the ring buffer. Runs O(N) on audio thread without allocation.
    pub fn push_samples(&mut self, samples: &[f32]) {
        let len = self.buf.len();
        for &s in samples {
            self.buf[self.write_pos] = s;
            self.write_pos = (self.write_pos + 1) % len;
            if self.filled < len {
                self.filled += 1;
            }
        }
    }

    /// Analyze current window and return updated TunerReading.
    pub fn analyze(&mut self, active: bool) -> TunerReading {
        self.last_reading.active = active;
        if !active || self.filled < self.buf.len() {
            return self.last_reading.clone();
        }

        let n = self.buf.len();
        let half = n / 2;

        // Check signal level (skip quiet noise floor).
        let mut energy = 0.0_f32;
        for &s in &self.buf {
            energy += s * s;
        }
        let rms = (energy / n as f32).sqrt();
        if rms < 0.003 {
            self.last_reading.confidence = 0.0;
            return self.last_reading.clone();
        }

        let min_lag = ((self.sample_rate / 1350.0) as usize).clamp(16, half - 2);
        let max_lag = ((self.sample_rate / 50.0) as usize).clamp(min_lag + 1, half - 1);

        // Compute YIN difference function on ring buffer starting at write_pos.
        let start = self.write_pos;
        self.diff[0] = 0.0;
        for tau in 1..=max_lag {
            let mut sum = 0.0_f32;
            let mut i = 0;
            while i < half {
                let a = self.buf[(start + i) % n];
                let b = self.buf[(start + i + tau) % n];
                let d = a - b;
                sum += d * d;
                i += 1;
            }
            self.diff[tau] = sum;
        }

        // Cumulative mean normalized difference (CMND).
        self.cmnd[0] = 1.0;
        let mut running_sum = 0.0_f32;
        for tau in 1..=max_lag {
            running_sum += self.diff[tau];
            self.cmnd[tau] = if running_sum > 1e-12 {
                self.diff[tau] * (tau as f32) / running_sum
            } else {
                1.0
            };
        }

        // Find first local minimum below threshold.
        let threshold = 0.18;
        let mut best_tau = 0usize;
        let mut tau = min_lag;
        while tau < max_lag {
            if self.cmnd[tau] < threshold {
                while tau + 1 < max_lag && self.cmnd[tau + 1] < self.cmnd[tau] {
                    tau += 1;
                }
                best_tau = tau;
                break;
            }
            tau += 1;
        }

        if best_tau == 0 {
            self.last_reading.confidence *= 0.6;
            return self.last_reading.clone();
        }

        // Parabolic interpolation around best_tau for sub-cent precision.
        let s0 = self.cmnd[best_tau - 1];
        let s1 = self.cmnd[best_tau];
        let s2 = self.cmnd[best_tau + 1];
        let denom = 2.0 * (2.0 * s1 - s2 - s0);
        let delta = if denom.abs() > 1e-9 {
            ((s2 - s0) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let exact_tau = best_tau as f32 + delta;
        let freq = self.sample_rate / exact_tau;
        let confidence = (1.0 - s1).clamp(0.0, 1.0);

        // Smooth jitter when tracking same note.
        if self.smoothed_freq > 20.0 && (freq / self.smoothed_freq - 1.0).abs() < 0.04 {
            self.smoothed_freq = self.smoothed_freq * 0.65 + freq * 0.35;
        } else {
            self.smoothed_freq = freq;
        }

        let midi = 69.0 + 12.0 * (self.smoothed_freq / 440.0).log2();
        let nearest = midi.round() as i32;
        let cents = (midi - nearest as f32) * 100.0;
        let note_idx = nearest.rem_euclid(12) as usize;
        let octave = (nearest / 12) - 1;

        self.last_reading = TunerReading {
            active,
            frequency_hz: self.smoothed_freq,
            note_name: NOTE_NAMES[note_idx].to_string(),
            octave,
            cents,
            confidence,
        };
        self.last_reading.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn test_tuner_detects_a440() {
        let sr = 48000.0;
        let mut tuner = ChromaticTuner::new(sr);
        let samples: Vec<f32> = (0..4096)
            .map(|i| 0.5 * (2.0 * PI * 440.0 * i as f32 / sr).sin())
            .collect();
        tuner.push_samples(&samples);
        let r = tuner.analyze(true);
        assert_eq!(r.note_name, "A");
        assert_eq!(r.octave, 4);
        assert!(r.cents.abs() < 2.0, "cents={} freq={}", r.cents, r.frequency_hz);
        assert!(r.confidence > 0.85);
    }

    #[test]
    fn test_tuner_detects_low_e_guitar() {
        let sr = 48000.0;
        let mut tuner = ChromaticTuner::new(sr);
        let samples: Vec<f32> = (0..4096)
            .map(|i| 0.5 * (2.0 * PI * 82.407 * i as f32 / sr).sin())
            .collect();
        tuner.push_samples(&samples);
        let r = tuner.analyze(true);
        assert_eq!(r.note_name, "E");
        assert_eq!(r.octave, 2);
        assert!(r.cents.abs() < 3.0, "cents={} freq={}", r.cents, r.frequency_hz);
    }
}
