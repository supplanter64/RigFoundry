use crate::biquad::{Biquad, BiquadMode};
use rig_core::TunerReading;

/// Size of the lock-free atomic ring buffer feeding the off-thread chromatic tuner (must be power of 2).
pub const TUNER_RING_SIZE: usize = 8192;
/// Analysis window length in samples (4096 @ 48 kHz = ~85 ms -> ~7 cycles of Low E 82.4 Hz).
pub const TUNER_WINDOW_SIZE: usize = 4096;

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// High-precision off-thread YIN pitch detector tuned for electric guitar & bass (38 Hz .. 1400 Hz).
///
/// Runs completely OFF the real-time audio thread (fed via a lock-free atomic ring buffer tapped
/// strictly pre-gate and pre-all-slots) so enabling the tuner adds ~0 µs to the audio callback and
/// can never cause audio glitches or distortion even at 32-sample buffers.
pub struct ChromaticTuner {
    sample_rate: f32,
    buf: Vec<f32>,
    write_pos: usize,
    filled: usize,
    // Pre-allocated scratch buffers for decimated YIN analysis
    filtered: Vec<f32>,
    decimated: Vec<f32>,
    diff: Vec<f32>,
    cmnd: Vec<f32>,
    last_reading: TunerReading,
    smoothed_freq: f32,
    recent_freqs: [f32; 3],
    recent_count: usize,
    hold_frames: u8,
}

impl ChromaticTuner {
    pub fn new(sample_rate: f32) -> Self {
        let win = TUNER_WINDOW_SIZE;
        Self {
            sample_rate: sample_rate.max(22050.0),
            buf: vec![0.0; win],
            write_pos: 0,
            filled: 0,
            filtered: vec![0.0; win],
            decimated: vec![0.0; win],
            diff: vec![0.0; win / 2],
            cmnd: vec![0.0; win / 2],
            last_reading: TunerReading::default(),
            smoothed_freq: 0.0,
            recent_freqs: [0.0; 3],
            recent_count: 0,
            hold_frames: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate.max(22050.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.buf.fill(0.0);
        self.filled = 0;
        self.write_pos = 0;
        self.smoothed_freq = 0.0;
        self.recent_freqs = [0.0; 3];
        self.recent_count = 0;
        self.hold_frames = 0;
        self.last_reading = TunerReading::default();
    }

    /// Push mono input samples into the internal ring buffer (used by tests / standalone callers).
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

    /// Analyze the internal ring buffer.
    pub fn analyze(&mut self, active: bool) -> TunerReading {
        if !active || self.filled < self.buf.len() {
            self.last_reading.active = active;
            return self.last_reading.clone();
        }
        let n = self.buf.len();
        let mut linear = vec![0.0_f32; n];
        let start = self.write_pos;
        let tail = n - start;
        linear[..tail].copy_from_slice(&self.buf[start..]);
        linear[tail..].copy_from_slice(&self.buf[..start]);
        let sr = self.sample_rate;
        self.analyze_window(&linear, sr, active)
    }

    /// Analyze a contiguous window of clean pre-FX dry mono guitar/bass samples (oldest -> newest).
    pub fn analyze_window(&mut self, samples: &[f32], sample_rate: f32, active: bool) -> TunerReading {
        self.last_reading.active = active;
        let sr = sample_rate.max(22050.0);
        self.sample_rate = sr;
        let n = samples.len();
        if !active || n < 512 {
            self.reset();
            self.last_reading.active = active;
            return self.last_reading.clone();
        }

        // 1. Remove DC offset and check RMS level (sensitive enough for quiet single-coil sustain ~ -63 dBFS).
        let mut mean = 0.0_f32;
        for &s in samples {
            if s.is_finite() {
                mean += s;
            }
        }
        mean /= n as f32;

        if self.filtered.len() < n {
            self.filtered.resize(n, 0.0);
        }
        let mut energy = 0.0_f32;
        for i in 0..n {
            let v = if samples[i].is_finite() { samples[i] - mean } else { 0.0 };
            self.filtered[i] = v;
            energy += v * v;
        }
        let rms = (energy / n as f32).sqrt();
        if rms < 0.0007 {
            if self.hold_frames > 0 {
                self.hold_frames -= 1;
                self.last_reading.confidence *= 0.88;
                return self.last_reading.clone();
            }
            self.smoothed_freq = 0.0;
            self.recent_count = 0;
            self.last_reading.confidence = 0.0;
            return self.last_reading.clone();
        }

        // 2. Anti-alias 2nd-order Butterworth low-pass at 1450 Hz to strip pick scrape & upper harmonics
        //    that cause octave/fifth jumping on real electric guitars, then decimate to ~22-24 kHz.
        //    (DC was already removed via mean subtraction so no slow low-cut transient bends bass pitch.)
        let decim: usize = if sr >= 80000.0 {
            4
        } else if sr >= 40000.0 {
            2
        } else {
            1
        };
        let mut lp = Biquad::default();
        lp.set_params(BiquadMode::HighCut, sr, 1450.0, 0.707, 0.0);
        let dec_n = n / decim;
        if self.decimated.len() < dec_n {
            self.decimated.resize(dec_n, 0.0);
        }
        for i in 0..n {
            let y = lp.process(self.filtered[i]);
            if i % decim == 0 {
                let di = i / decim;
                if di < dec_n {
                    self.decimated[di] = y;
                }
            }
        }

        // Skip the initial 64 decimated samples (~2.7 ms) so biquad startup settles cleanly
        let skip = 64.min(dec_n / 8);
        let sig = &self.decimated[skip..dec_n];
        let m = sig.len();
        let half = m / 2;
        if half < 128 {
            return self.last_reading.clone();
        }

        let dec_sr = sr / decim as f32;
        let min_lag = ((dec_sr / 1400.0) as usize).clamp(8, half - 3);
        let max_lag = ((dec_sr / 38.0) as usize).clamp(min_lag + 2, half - 2);

        if self.diff.len() <= max_lag + 2 {
            self.diff.resize(max_lag + 3, 0.0);
            self.cmnd.resize(max_lag + 3, 1.0);
        }

        // 3. Contiguous-slice YIN difference function (auto-vectorizes cleanly, zero % modulo!).
        self.diff[0] = 0.0;
        let base = &sig[..half];
        for tau in 1..=max_lag + 1 {
            let shifted = &sig[tau..tau + half];
            let mut sum = 0.0_f32;
            for i in 0..half {
                let d = base[i] - shifted[i];
                sum += d * d;
            }
            self.diff[tau] = sum;
        }

        // 4. Cumulative mean normalized difference (CMND).
        self.cmnd[0] = 1.0;
        let mut running_sum = 0.0_f32;
        for tau in 1..=max_lag + 1 {
            running_sum += self.diff[tau];
            self.cmnd[tau] = if running_sum > 1e-12 {
                self.diff[tau] * (tau as f32) / running_sum
            } else {
                1.0
            };
        }

        // 5. Find first local minimum below strict threshold; fall back to global min if strong enough.
        let strict_thresh = 0.16_f32;
        let fallback_thresh = 0.28_f32;
        let mut best_tau = 0usize;
        let mut tau = min_lag;
        while tau <= max_lag {
            if self.cmnd[tau] < strict_thresh {
                while tau + 1 <= max_lag && self.cmnd[tau + 1] < self.cmnd[tau] {
                    tau += 1;
                }
                best_tau = tau;
                break;
            }
            tau += 1;
        }

        if best_tau == 0 {
            let mut min_val = fallback_thresh;
            for t in min_lag..=max_lag {
                if self.cmnd[t] < min_val && self.cmnd[t] <= self.cmnd[t - 1] && self.cmnd[t] <= self.cmnd[t + 1] {
                    min_val = self.cmnd[t];
                    best_tau = t;
                }
            }
        }

        if best_tau == 0 {
            if self.hold_frames > 0 {
                self.hold_frames -= 1;
                self.last_reading.confidence *= 0.85;
            } else {
                self.last_reading.confidence *= 0.5;
            }
            return self.last_reading.clone();
        }

        // 6. Octave-error guard for wound guitar strings whose 2nd harmonic exceeds the fundamental:
        //    only jump to 2 * best_tau when best_tau was an imperfect sub-period (> 0.035) AND
        //    2 * best_tau is a dramatically deeper valley (< 55% of best_tau's CMND).
        let mut dbl = best_tau * 2;
        if dbl >= min_lag && dbl < max_lag {
            let lo = dbl.saturating_sub(3).max(min_lag);
            let hi = (dbl + 3).min(max_lag);
            let mut local_min_t = dbl;
            for t in lo..=hi {
                if self.cmnd[t] < self.cmnd[local_min_t] {
                    local_min_t = t;
                }
            }
            dbl = local_min_t;
            let best_v = self.cmnd[best_tau];
            let dbl_v = self.cmnd[dbl];
            if best_v > 0.035 && dbl_v < best_v * 0.55 {
                best_tau = dbl;
            }
        }

        // 7. Parabolic interpolation around best_tau for sub-cent precision.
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
        let raw_freq = dec_sr / exact_tau;
        if !(35.0..=1450.0).contains(&raw_freq) {
            return self.last_reading.clone();
        }
        let confidence = (1.0 - s1).clamp(0.0, 1.0);

        // 8. 3-frame median filter to reject single-frame pick transients, then smooth tracking.
        if self.recent_count < 3 {
            self.recent_freqs[self.recent_count] = raw_freq;
            self.recent_count += 1;
        } else {
            self.recent_freqs[0] = self.recent_freqs[1];
            self.recent_freqs[1] = self.recent_freqs[2];
            self.recent_freqs[2] = raw_freq;
        }
        let freq = if self.recent_count == 3 {
            let mut v = self.recent_freqs;
            v.sort_by(|a, b| a.total_cmp(b));
            // Only use median if the jump isn't a genuine fast string change (> 1 semitone away from smoothed)
            if self.smoothed_freq > 20.0 && (raw_freq / self.smoothed_freq - 1.0).abs() < 0.05 {
                v[1]
            } else {
                raw_freq
            }
        } else {
            raw_freq
        };

        if self.smoothed_freq > 20.0 && (freq / self.smoothed_freq - 1.0).abs() < 0.035 {
            self.smoothed_freq = self.smoothed_freq * 0.62 + freq * 0.38;
        } else {
            self.smoothed_freq = freq;
        }

        self.hold_frames = 6; // Hold steady ~270 ms as a note decays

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
        let samples: Vec<f32> = (0..TUNER_WINDOW_SIZE)
            .map(|i| 0.5 * (2.0 * PI * 440.0 * i as f32 / sr).sin())
            .collect();
        let r = tuner.analyze_window(&samples, sr, true);
        assert_eq!(r.note_name, "A");
        assert_eq!(r.octave, 4);
        assert!(r.cents.abs() < 1.5, "cents={} freq={}", r.cents, r.frequency_hz);
        assert!(r.confidence > 0.85);
    }

    #[test]
    fn test_tuner_detects_low_e_guitar() {
        let sr = 48000.0;
        let mut tuner = ChromaticTuner::new(sr);
        let samples: Vec<f32> = (0..TUNER_WINDOW_SIZE)
            .map(|i| 0.5 * (2.0 * PI * 82.407 * i as f32 / sr).sin())
            .collect();
        let r = tuner.analyze_window(&samples, sr, true);
        assert_eq!(r.note_name, "E");
        assert_eq!(r.octave, 2);
        assert!(r.cents.abs() < 2.0, "cents={} freq={}", r.cents, r.frequency_hz);
    }

    #[test]
    fn test_tuner_tracks_harmonic_rich_wound_string_without_octave_jump() {
        let sr = 48000.0;
        let mut tuner = ChromaticTuner::new(sr);
        let f0 = 82.407_f32; // Low E2 with 2nd harmonic louder than fundamental (typical Strat/LP bridge pickup)
        let samples: Vec<f32> = (0..TUNER_WINDOW_SIZE)
            .map(|i| {
                let t = i as f32 / sr;
                0.10 * (2.0 * PI * f0 * t).sin()
                    + 0.18 * (2.0 * PI * f0 * 2.0 * t + 0.4).sin()
                    + 0.11 * (2.0 * PI * f0 * 3.0 * t + 0.9).sin()
                    + 0.06 * (2.0 * PI * f0 * 4.0 * t).sin()
                    + 0.04 * (2.0 * PI * f0 * 7.0 * t).sin()
            })
            .collect();
        let r = tuner.analyze_window(&samples, sr, true);
        assert_eq!(r.note_name, "E", "got {}{} ({:.1} Hz)", r.note_name, r.octave, r.frequency_hz);
        assert_eq!(r.octave, 2, "octave jumped! got {}{} ({:.1} Hz)", r.note_name, r.octave, r.frequency_hz);
        assert!(r.cents.abs() < 3.0, "cents={} freq={}", r.cents, r.frequency_hz);
        assert!(r.confidence > 0.75);
    }

    #[test]
    fn test_tuner_tracks_bass_low_e_and_quiet_sustain() {
        let sr = 48000.0;
        let mut tuner = ChromaticTuner::new(sr);
        // Bass Low E1 (41.203 Hz)
        let bass: Vec<f32> = (0..TUNER_WINDOW_SIZE)
            .map(|i| 0.25 * (2.0 * PI * 41.203 * i as f32 / sr).sin())
            .collect();
        let r_bass = tuner.analyze_window(&bass, sr, true);
        assert_eq!(r_bass.note_name, "E");
        assert_eq!(r_bass.octave, 1);
        assert!(r_bass.cents.abs() < 3.0, "bass cents={} freq={}", r_bass.cents, r_bass.frequency_hz);

        // Quiet ~-52 dBFS high E4 sustain (329.628 Hz)
        tuner.reset();
        let quiet: Vec<f32> = (0..TUNER_WINDOW_SIZE)
            .map(|i| 0.003 * (2.0 * PI * 329.628 * i as f32 / sr).sin())
            .collect();
        let r_quiet = tuner.analyze_window(&quiet, sr, true);
        assert_eq!(r_quiet.note_name, "E");
        assert_eq!(r_quiet.octave, 4);
        assert!(r_quiet.cents.abs() < 2.0, "quiet cents={} freq={}", r_quiet.cents, r_quiet.frequency_hz);
    }
}
