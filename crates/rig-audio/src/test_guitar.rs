use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;
use std::path::Path;

const BUF_LEN: usize = 4096;
const BUF_MASK: usize = BUF_LEN - 1;
const NUM_STRINGS: usize = 6;

#[derive(Debug, Clone)]
pub struct CustomWavClip {
    pub name: String,
    pub path: String,
    pub sample_rate: u32,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

impl CustomWavClip {
    pub fn load_from_wav(path: &Path) -> Result<Self> {
        let mut reader = hound::WavReader::open(path)
            .map_err(|e| anyhow!("Failed to open WAV '{}': {}", path.display(), e))?;
        let spec = reader.spec();
        if spec.channels == 0 {
            return Err(anyhow!("WAV file has 0 channels"));
        }
        let channels = spec.channels as usize;
        // Cap at 5 minutes @ 96 kHz to guard against malformed headers
        let max_frames: usize = 96_000 * 300;

        let raw: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => reader
                .samples::<f32>()
                .take(max_frames.saturating_mul(channels))
                .map(|s| s.unwrap_or(0.0))
                .collect(),
            hound::SampleFormat::Int => {
                let bits = spec.bits_per_sample.clamp(8, 32);
                let scale = (1i64 << (bits - 1)) as f32;
                reader
                    .samples::<i32>()
                    .take(max_frames.saturating_mul(channels))
                    .map(|s| (s.unwrap_or(0) as f32) / scale)
                    .collect()
            }
        };

        let frames = raw.len() / channels;
        if frames == 0 {
            return Err(anyhow!("WAV file '{}' contains no audio samples", path.display()));
        }

        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        if channels == 1 {
            for &s in &raw {
                let v = if s.is_finite() { s.clamp(-1.5, 1.5) } else { 0.0 };
                left.push(v);
                right.push(v);
            }
        } else {
            for ch in raw.chunks_exact(channels) {
                let l = if ch[0].is_finite() { ch[0].clamp(-1.5, 1.5) } else { 0.0 };
                let r = if ch[1].is_finite() { ch[1].clamp(-1.5, 1.5) } else { 0.0 };
                left.push(l);
                right.push(r);
            }
        }

        // Gentle 64-sample micro-fade at loop edges so arbitrary DI trims loop click-free
        let fade = 64usize.min(frames / 4);
        for i in 0..fade {
            let g = i as f32 / fade as f32;
            left[i] *= g;
            right[i] *= g;
            let tail = frames - 1 - i;
            left[tail] *= g;
            right[tail] *= g;
        }

        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Custom DI")
            .to_string();

        Ok(Self {
            name,
            path: path.to_string_lossy().to_string(),
            sample_rate: spec.sample_rate.max(8000),
            left,
            right,
        })
    }

    pub fn duration_secs(&self) -> f32 {
        self.left.len() as f32 / self.sample_rate.max(1) as f32
    }
}

/// Write a recorded stereo dry DI buffer to a 32-bit float WAV file, automatically trimming
/// leading silence (below -52 dB) with a 15 ms pre-roll so the recorded riff loops tightly.
pub fn save_di_wav(path: &Path, sample_rate: u32, left: &[f32], right: &[f32]) -> Result<f32> {
    let n = left.len().min(right.len());
    if n == 0 {
        return Err(anyhow!("No audio captured"));
    }
    let sr = sample_rate.max(8000);
    // Find first sample above ~ -52 dBFS (0.0025) and keep 15 ms pre-roll
    let thresh = 0.0025_f32;
    let pre_roll = ((sr as f32) * 0.015) as usize;
    let first_loud = (0..n).find(|&i| left[i].abs().max(right[i].abs()) >= thresh);
    let start = match first_loud {
        Some(idx) if idx > pre_roll && (n - idx) >= (sr as usize / 4) => idx - pre_roll,
        _ => 0,
    };

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sr,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .map_err(|e| anyhow!("Failed to create WAV '{}': {}", path.display(), e))?;
    for i in start..n {
        let l = if left[i].is_finite() { left[i].clamp(-1.0, 1.0) } else { 0.0 };
        let r = if right[i].is_finite() { right[i].clamp(-1.0, 1.0) } else { 0.0 };
        writer.write_sample(l)?;
        writer.write_sample(r)?;
    }
    writer.finalize()?;
    Ok((n - start) as f32 / sr as f32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestGuitarStyle {
    Rock,
    Country,
    Fingerstyle,
    Swells,
    Slide,
    CustomWav,
}

impl Default for TestGuitarStyle {
    fn default() -> Self {
        Self::Rock
    }
}

impl TestGuitarStyle {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Rock,
            1 => Self::Country,
            2 => Self::Fingerstyle,
            3 => Self::Swells,
            4 => Self::Slide,
            5 => Self::CustomWav,
            _ => Self::Rock,
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::Rock => 0,
            Self::Country => 1,
            Self::Fingerstyle => 2,
            Self::Swells => 3,
            Self::Slide => 4,
            Self::CustomWav => 5,
        }
    }

    pub fn from_str_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rock" => Some(Self::Rock),
            "country" => Some(Self::Country),
            "fingerstyle" | "finger_style" | "finger-style" => Some(Self::Fingerstyle),
            "swells" | "gentle_swells" | "gentle-swells" => Some(Self::Swells),
            "slide" => Some(Self::Slide),
            "custom_wav" | "custom-wav" | "wav" | "custom" => Some(Self::CustomWav),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rock => "rock",
            Self::Country => "country",
            Self::Fingerstyle => "fingerstyle",
            Self::Swells => "swells",
            Self::Slide => "slide",
            Self::CustomWav => "custom_wav",
        }
    }

    pub fn bpm(self) -> f32 {
        match self {
            Self::Rock => 118.0,
            Self::Country => 124.0,
            Self::Fingerstyle => 90.0,
            Self::Swells => 68.0,
            Self::Slide => 84.0,
            Self::CustomWav => 120.0,
        }
    }

    pub fn loop_beats(self) -> f32 {
        16.0
    }
}

#[derive(Clone, Copy)]
struct NoteEvent {
    beat: f32,
    string: u8,
    midi: f32,
    vel: f32,
    palm_mute: bool,
    slide_from: Option<f32>,
    slide_ms: f32,
    vibrato_cents: f32,
    /// If > 0, applies a volume-pedal swell over this many beats
    swell_beats: f32,
    /// Optional explicit note gate duration in beats (0 = natural string ring)
    ring_beats: f32,
}

impl NoteEvent {
    const fn pluck(beat: f32, string: u8, midi: f32, vel: f32) -> Self {
        Self {
            beat,
            string,
            midi,
            vel,
            palm_mute: false,
            slide_from: None,
            slide_ms: 0.0,
            vibrato_cents: 0.0,
            swell_beats: 0.0,
            ring_beats: 0.0,
        }
    }

    const fn mute(beat: f32, string: u8, midi: f32, vel: f32) -> Self {
        Self {
            beat,
            string,
            midi,
            vel,
            palm_mute: true,
            slide_from: None,
            slide_ms: 0.0,
            vibrato_cents: 0.0,
            swell_beats: 0.0,
            ring_beats: 0.0,
        }
    }

    const fn swell(beat: f32, string: u8, midi: f32, vel: f32, swell_beats: f32) -> Self {
        Self {
            beat,
            string,
            midi,
            vel,
            palm_mute: false,
            slide_from: None,
            slide_ms: 0.0,
            vibrato_cents: 6.0,
            swell_beats,
            ring_beats: swell_beats,
        }
    }

    const fn slide(
        beat: f32,
        string: u8,
        from_midi: f32,
        to_midi: f32,
        vel: f32,
        slide_ms: f32,
        vibrato_cents: f32,
        ring_beats: f32,
    ) -> Self {
        Self {
            beat,
            string,
            midi: to_midi,
            vel,
            palm_mute: false,
            slide_from: Some(from_midi),
            slide_ms,
            vibrato_cents,
            swell_beats: 0.0,
            ring_beats,
        }
    }
}

// 1. ROCK: Classic gritty E5 - G5 - A5 - D5 riff with palm-muted 8th-note chugs (118 BPM)
const ROCK_PATTERN: &[NoteEvent] = &[
    // Bar 1: Open E5 power chord -> palm-muted E2 chugs -> G5 -> A5
    NoteEvent::pluck(0.00, 0, 40.0, 0.95),
    NoteEvent::pluck(0.02, 1, 47.0, 0.88),
    NoteEvent::pluck(0.04, 2, 52.0, 0.80),
    NoteEvent::mute(1.00, 0, 40.0, 0.82),
    NoteEvent::mute(1.01, 1, 47.0, 0.55),
    NoteEvent::mute(1.50, 0, 40.0, 0.78),
    NoteEvent::pluck(2.00, 0, 43.0, 0.92),
    NoteEvent::pluck(2.02, 1, 50.0, 0.85),
    NoteEvent::pluck(2.04, 2, 55.0, 0.76),
    NoteEvent::mute(3.00, 0, 40.0, 0.76),
    NoteEvent::pluck(3.50, 1, 45.0, 0.94),
    NoteEvent::pluck(3.52, 2, 52.0, 0.86),
    NoteEvent::pluck(3.54, 3, 57.0, 0.78),
    // Bar 2: Chugs -> E5 -> D5 -> E5 syncopation
    NoteEvent::mute(5.00, 0, 40.0, 0.80),
    NoteEvent::mute(5.50, 0, 40.0, 0.78),
    NoteEvent::pluck(6.00, 0, 40.0, 0.94),
    NoteEvent::pluck(6.02, 1, 47.0, 0.84),
    NoteEvent::pluck(6.04, 2, 52.0, 0.76),
    NoteEvent::pluck(7.00, 1, 50.0, 0.90),
    NoteEvent::pluck(7.02, 2, 57.0, 0.82),
    NoteEvent::pluck(7.04, 3, 62.0, 0.72),
    NoteEvent::mute(7.50, 0, 40.0, 0.80),
    // Bar 3: Driving palm-muted chugs into climbing G5 -> A5 -> B5
    NoteEvent::mute(8.00, 0, 40.0, 0.88),
    NoteEvent::mute(8.01, 1, 47.0, 0.58),
    NoteEvent::mute(8.50, 0, 40.0, 0.76),
    NoteEvent::mute(9.00, 0, 40.0, 0.84),
    NoteEvent::mute(9.50, 0, 40.0, 0.78),
    NoteEvent::pluck(10.00, 0, 43.0, 0.92),
    NoteEvent::pluck(10.02, 1, 50.0, 0.84),
    NoteEvent::pluck(10.04, 2, 55.0, 0.74),
    NoteEvent::pluck(11.00, 1, 45.0, 0.92),
    NoteEvent::pluck(11.02, 2, 52.0, 0.84),
    NoteEvent::pluck(11.50, 1, 47.0, 0.94),
    NoteEvent::pluck(11.52, 2, 54.0, 0.85),
    // Bar 4: Big D5 -> C5 -> A5 -> G5 turnaround
    NoteEvent::pluck(12.00, 1, 50.0, 0.94),
    NoteEvent::pluck(12.02, 2, 57.0, 0.86),
    NoteEvent::pluck(12.04, 3, 62.0, 0.76),
    NoteEvent::pluck(13.00, 1, 48.0, 0.90),
    NoteEvent::pluck(13.02, 2, 55.0, 0.82),
    NoteEvent::pluck(13.04, 3, 60.0, 0.72),
    NoteEvent::pluck(14.00, 1, 45.0, 0.92),
    NoteEvent::pluck(14.02, 2, 52.0, 0.84),
    NoteEvent::pluck(15.00, 0, 43.0, 0.90),
    NoteEvent::pluck(15.02, 1, 50.0, 0.80),
    NoteEvent::mute(15.50, 0, 40.0, 0.78),
];

// 2. COUNTRY: Bright Telecaster A - D - E chicken-pickin' twang & snappy double-stops (124 BPM)
const COUNTRY_PATTERN: &[NoteEvent] = &[
    // Bar 1 (A): Boom-chick bass + crisp C#4/E4 hybrid double-stops
    NoteEvent::pluck(0.00, 1, 45.0, 0.88), // A2
    NoteEvent::pluck(0.50, 3, 61.0, 0.86), // C#4
    NoteEvent::pluck(0.51, 4, 64.0, 0.82), // E4
    NoteEvent::mute(1.00, 0, 40.0, 0.75),  // E2 muted
    NoteEvent::pluck(1.50, 4, 67.0, 0.84), // G4 snap
    NoteEvent::pluck(2.00, 1, 45.0, 0.86), // A2
    NoteEvent::slide(2.50, 3, 60.0, 61.0, 0.90, 55.0, 0.0, 0.9), // C4->C#4 twang
    NoteEvent::pluck(2.52, 4, 64.0, 0.84), // E4
    NoteEvent::mute(3.00, 0, 40.0, 0.74),  // E2
    NoteEvent::pluck(3.50, 3, 57.0, 0.82), // A3
    // Bar 2 (A walkup to D): Classic country bass walkup with treble snaps
    NoteEvent::pluck(4.00, 1, 45.0, 0.86), // A2
    NoteEvent::pluck(4.50, 4, 64.0, 0.86), // E4
    NoteEvent::pluck(4.51, 5, 69.0, 0.80), // A4
    NoteEvent::pluck(5.00, 1, 47.0, 0.84), // B2
    NoteEvent::mute(5.50, 3, 61.0, 0.74),  // chicken-pick snap
    NoteEvent::pluck(6.00, 1, 49.0, 0.86), // C#3
    NoteEvent::slide(6.50, 4, 63.0, 64.0, 0.88, 50.0, 0.0, 0.8),
    NoteEvent::pluck(7.00, 2, 50.0, 0.86), // D3 lead-in
    NoteEvent::pluck(7.50, 4, 66.0, 0.82), // F#4
    // Bar 3 (D): Bright D-major bounce with F#4/A4 double-stops
    NoteEvent::pluck(8.00, 2, 50.0, 0.88),  // D3
    NoteEvent::pluck(8.50, 4, 66.0, 0.86),  // F#4
    NoteEvent::pluck(8.51, 5, 69.0, 0.82),  // A4
    NoteEvent::mute(9.00, 1, 45.0, 0.76),   // A2
    NoteEvent::pluck(9.50, 3, 62.0, 0.84),  // D4
    NoteEvent::pluck(10.00, 2, 50.0, 0.86), // D3
    NoteEvent::slide(10.50, 4, 65.0, 66.0, 0.90, 55.0, 0.0, 0.9), // F4->F#4
    NoteEvent::pluck(10.52, 5, 69.0, 0.82), // A4
    NoteEvent::mute(11.00, 1, 45.0, 0.74),  // A2
    NoteEvent::pluck(11.50, 3, 61.0, 0.84), // C#4
    // Bar 4 (E7 -> A turnaround)
    NoteEvent::pluck(12.00, 0, 40.0, 0.90), // E2
    NoteEvent::pluck(12.50, 3, 62.0, 0.84), // D4
    NoteEvent::pluck(12.51, 4, 68.0, 0.84), // G#4
    NoteEvent::mute(13.00, 1, 47.0, 0.76),  // B2
    NoteEvent::pluck(13.50, 4, 64.0, 0.84), // E4
    NoteEvent::pluck(14.00, 0, 40.0, 0.88), // E2
    NoteEvent::slide(14.50, 3, 60.0, 61.0, 0.88, 55.0, 0.0, 0.8),
    NoteEvent::pluck(15.00, 1, 45.0, 0.88), // A2
    NoteEvent::pluck(15.50, 3, 61.0, 0.82), // C#4
    NoteEvent::pluck(15.51, 4, 64.0, 0.78), // E4
];

// 3. FINGERSTYLE: Warm Travis-picked Cadd9 -> G/B -> Am7 -> Fmaj7 arpeggios (90 BPM)
const FINGERSTYLE_PATTERN: &[NoteEvent] = &[
    // Bar 1: Cadd9
    NoteEvent::pluck(0.00, 1, 48.0, 0.78), // C3
    NoteEvent::pluck(0.02, 4, 62.0, 0.68), // D4 pinch
    NoteEvent::pluck(0.50, 3, 55.0, 0.62), // G3
    NoteEvent::pluck(1.00, 2, 52.0, 0.70), // E3
    NoteEvent::pluck(1.50, 5, 67.0, 0.72), // G4
    NoteEvent::pluck(2.00, 1, 48.0, 0.76), // C3
    NoteEvent::pluck(2.50, 3, 55.0, 0.60), // G3
    NoteEvent::pluck(3.00, 4, 62.0, 0.68), // D4
    NoteEvent::pluck(3.50, 2, 52.0, 0.64), // E3
    // Bar 2: G/B
    NoteEvent::pluck(4.00, 1, 47.0, 0.78), // B2
    NoteEvent::pluck(4.02, 4, 62.0, 0.68), // D4 pinch
    NoteEvent::pluck(4.50, 3, 55.0, 0.62), // G3
    NoteEvent::pluck(5.00, 2, 50.0, 0.70), // D3
    NoteEvent::pluck(5.50, 5, 67.0, 0.72), // G4
    NoteEvent::pluck(6.00, 1, 47.0, 0.74), // B2
    NoteEvent::pluck(6.50, 3, 55.0, 0.60), // G3
    NoteEvent::pluck(7.00, 4, 59.0, 0.66), // B3
    NoteEvent::pluck(7.50, 2, 50.0, 0.62), // D3
    // Bar 3: Am7
    NoteEvent::pluck(8.00, 1, 45.0, 0.78),  // A2
    NoteEvent::pluck(8.02, 4, 60.0, 0.68),  // C4 pinch
    NoteEvent::pluck(8.50, 3, 55.0, 0.62),  // G3
    NoteEvent::pluck(9.00, 2, 52.0, 0.70),  // E3
    NoteEvent::pluck(9.50, 5, 64.0, 0.72),  // E4
    NoteEvent::pluck(10.00, 1, 45.0, 0.76), // A2
    NoteEvent::pluck(10.50, 3, 55.0, 0.60), // G3
    NoteEvent::pluck(11.00, 4, 60.0, 0.68), // C4
    NoteEvent::pluck(11.50, 2, 52.0, 0.64), // E3
    // Bar 4: Fmaj7
    NoteEvent::pluck(12.00, 0, 41.0, 0.78), // F2
    NoteEvent::pluck(12.02, 4, 64.0, 0.68), // E4 pinch
    NoteEvent::pluck(12.50, 2, 48.0, 0.64), // C3
    NoteEvent::pluck(13.00, 3, 57.0, 0.68), // A3
    NoteEvent::pluck(13.50, 4, 60.0, 0.70), // C4
    NoteEvent::pluck(14.00, 0, 41.0, 0.74), // F2
    NoteEvent::pluck(14.50, 3, 57.0, 0.62), // A3
    NoteEvent::pluck(15.00, 2, 55.0, 0.64), // G3
    NoteEvent::pluck(15.50, 1, 48.0, 0.60), // C3
];

// 4. GENTLE SWELLS: Ambient volume-pedal swells (Em9 -> Cmaj7 -> G6/9 -> Dsus2, 68 BPM)
const SWELLS_PATTERN: &[NoteEvent] = &[
    // Bar 1: Em9 (4-beat bloom)
    NoteEvent::swell(0.00, 0, 40.0, 0.72, 3.95), // E2
    NoteEvent::swell(0.03, 1, 47.0, 0.66, 3.92), // B2
    NoteEvent::swell(0.06, 2, 54.0, 0.64, 3.89), // F#3
    NoteEvent::swell(0.09, 3, 55.0, 0.62, 3.86), // G3
    NoteEvent::swell(0.12, 4, 62.0, 0.66, 3.83), // D4
    NoteEvent::swell(0.15, 5, 71.0, 0.60, 3.80), // B4
    // Bar 2: Cmaj7
    NoteEvent::swell(4.00, 1, 48.0, 0.72, 3.95), // C3
    NoteEvent::swell(4.03, 2, 55.0, 0.66, 3.92), // G3
    NoteEvent::swell(4.06, 3, 59.0, 0.64, 3.89), // B3
    NoteEvent::swell(4.09, 4, 64.0, 0.66, 3.86), // E4
    NoteEvent::swell(4.12, 5, 67.0, 0.60, 3.83), // G4
    // Bar 3: G6/9
    NoteEvent::swell(8.00, 0, 43.0, 0.72, 3.95), // G2
    NoteEvent::swell(8.03, 1, 50.0, 0.66, 3.92), // D3
    NoteEvent::swell(8.06, 2, 57.0, 0.64, 3.89), // A3
    NoteEvent::swell(8.09, 3, 59.0, 0.64, 3.86), // B3
    NoteEvent::swell(8.12, 4, 64.0, 0.64, 3.83), // E4
    // Bar 4: Dsus2
    NoteEvent::swell(12.00, 2, 50.0, 0.72, 3.95), // D3
    NoteEvent::swell(12.03, 3, 57.0, 0.66, 3.92), // A3
    NoteEvent::swell(12.06, 4, 64.0, 0.66, 3.89), // E4
    NoteEvent::swell(12.09, 5, 69.0, 0.62, 3.86), // A4
];

// 5. SLIDE: Expressive open-E bottleneck blues/Southern slide guitar with glissando & vibrato (84 BPM)
const SLIDE_PATTERN: &[NoteEvent] = &[
    // Bar 1 (E): Soft open E2/B2 bed + singing D4->E4 & G4->G#4 glass slide
    NoteEvent::pluck(0.00, 0, 40.0, 0.62),
    NoteEvent::pluck(0.03, 1, 47.0, 0.45),
    NoteEvent::slide(0.25, 4, 62.0, 64.0, 0.88, 170.0, 26.0, 1.7), // D4 -> E4
    NoteEvent::slide(2.00, 5, 66.0, 68.0, 0.90, 190.0, 28.0, 1.25), // F#4 -> G#4
    NoteEvent::slide(3.25, 4, 66.0, 64.0, 0.82, 160.0, 22.0, 0.9), // F#4 -> E4
    // Bar 2 (E): Soaring A4->B4 slide with soulful falloff
    NoteEvent::pluck(4.00, 0, 40.0, 0.58),
    NoteEvent::slide(4.35, 5, 69.0, 71.0, 0.92, 210.0, 30.0, 1.65), // A4 -> B4
    NoteEvent::slide(6.00, 5, 71.0, 68.0, 0.86, 220.0, 26.0, 1.35), // B4 -> G#4
    NoteEvent::slide(7.35, 4, 66.0, 64.0, 0.80, 150.0, 20.0, 0.8),  // F#4 -> E4
    // Bar 3 (A): Open A2 bed + slide up to C#5
    NoteEvent::pluck(8.00, 1, 45.0, 0.64),
    NoteEvent::pluck(8.03, 2, 52.0, 0.46),
    NoteEvent::slide(8.25, 5, 67.0, 69.0, 0.88, 180.0, 26.0, 1.7),  // G4 -> A4
    NoteEvent::slide(10.00, 5, 71.0, 73.0, 0.90, 200.0, 30.0, 1.25), // B4 -> C#5
    NoteEvent::slide(11.25, 5, 71.0, 69.0, 0.82, 160.0, 24.0, 0.9),  // B4 -> A4
    // Bar 4 (B -> E turnaround)
    NoteEvent::pluck(12.00, 1, 47.0, 0.62),
    NoteEvent::slide(12.25, 5, 69.0, 71.0, 0.90, 190.0, 28.0, 1.25), // A4 -> B4
    NoteEvent::slide(13.50, 4, 67.0, 68.0, 0.86, 170.0, 24.0, 1.0),  // G4 -> G#4
    NoteEvent::slide(14.50, 4, 66.0, 64.0, 0.88, 230.0, 32.0, 1.6),  // F#4 -> E4
];

fn midi_to_hz(midi: f32) -> f32 {
    440.0 * 2.0f32.powf((midi - 69.0) / 12.0)
}

struct XorShift32(u32);

impl XorShift32 {
    fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        // Uniform in [-1.0, 1.0]
        ((x >> 8) as f32 / ((1u32 << 24) as f32)) * 2.0 - 1.0
    }
}

struct GuitarString {
    buf: Vec<f32>,
    write_pos: usize,
    prev_out: f32,
    active: bool,
    current_midi: f32,
    target_midi: f32,
    slide_rate: f32,
    vibrato_cents: f32,
    vibrato_phase: f32,
    feedback: f32,
    brightness: f32,
    age_samples: usize,
    swell_samples: usize,
    ring_samples: usize,
    gain: f32,
}

impl GuitarString {
    fn new() -> Self {
        Self {
            buf: vec![0.0; BUF_LEN],
            write_pos: 0,
            prev_out: 0.0,
            active: false,
            current_midi: 40.0,
            target_midi: 40.0,
            slide_rate: 1.0,
            vibrato_cents: 0.0,
            vibrato_phase: 0.0,
            feedback: 0.996,
            brightness: 0.5,
            age_samples: 0,
            swell_samples: 0,
            ring_samples: 0,
            gain: 1.0,
        }
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
        self.write_pos = 0;
        self.prev_out = 0.0;
        self.active = false;
    }

    #[allow(clippy::too_many_arguments)]
    fn pluck(
        &mut self,
        sr: f32,
        ev: &NoteEvent,
        style: TestGuitarStyle,
        bpm: f32,
        rng: &mut XorShift32,
    ) {
        let start_midi = ev.slide_from.unwrap_or(ev.midi);
        self.current_midi = start_midi;
        self.target_midi = ev.midi;
        if ev.slide_from.is_some() && ev.slide_ms > 1.0 {
            let tau_samples = (ev.slide_ms * 0.001 * sr).max(32.0);
            self.slide_rate = 1.0 - (-3.2 / tau_samples).exp();
        } else {
            self.slide_rate = 1.0;
        }

        self.vibrato_cents = ev.vibrato_cents;
        self.vibrato_phase = 0.0;
        self.age_samples = 0;

        let spb = (60.0 / bpm) * sr;
        self.swell_samples = if ev.swell_beats > 0.0 {
            (ev.swell_beats * spb) as usize
        } else {
            0
        };
        self.ring_samples = if ev.ring_beats > 0.0 {
            (ev.ring_beats * spb) as usize
        } else {
            0
        };

        // Pick position comb fraction & tonal properties per style
        let (pick_pos, excite_lp, base_fb, base_bright) = match style {
            TestGuitarStyle::Rock | TestGuitarStyle::CustomWav => (0.16, 0.55, 0.9962, 0.62),
            TestGuitarStyle::Country => (0.10, 0.72, 0.9935, 0.78),
            TestGuitarStyle::Fingerstyle => (0.28, 0.34, 0.9972, 0.38),
            TestGuitarStyle::Swells => (0.32, 0.30, 0.9984, 0.35),
            TestGuitarStyle::Slide => (0.22, 0.44, 0.9982, 0.50),
        };

        if ev.palm_mute {
            self.feedback = 0.925;
            self.brightness = 0.25;
        } else {
            // Higher strings decay slightly faster naturally
            let pitch_atten = ((ev.midi - 40.0).max(0.0) * 0.00008).min(0.003);
            self.feedback = (base_fb - pitch_atten).clamp(0.92, 0.9986);
            self.brightness = base_bright;
        }

        let freq = midi_to_hz(start_midi);
        let period = ((sr / freq).round() as usize).clamp(20, BUF_LEN - 2);
        let comb_delay = ((period as f32 * pick_pos).round() as usize).clamp(2, period - 1);

        // Generate pick/finger excitation with one-pole warmth + pick-position comb filter
        let mut lp = 0.0f32;
        let mut raw_ring = [0.0f32; 128];
        let comb_mod = comb_delay.min(127);

        // Zero previous period cleanly with short overlap blend so re-plucking is click-free
        for k in 0..period {
            let white = rng.next_f32();
            // Blend a bit of body fundamental triangle so low notes have meaty DI weight
            let phase = k as f32 / period as f32;
            let tri = if phase < 0.5 {
                4.0 * phase - 1.0
            } else {
                3.0 - 4.0 * phase
            };
            let excited = white * 0.78 + tri * 0.34;
            lp += excite_lp * (excited - lp);

            let prev_comb = raw_ring[k % comb_mod];
            raw_ring[k % comb_mod] = lp;
            let combed = lp - 0.65 * prev_comb;

            let idx = (self.write_pos + BUF_LEN - period + k) & BUF_MASK;
            self.buf[idx] = combed * ev.vel * 0.65;
        }

        self.prev_out = 0.0;
        self.gain = if ev.palm_mute { 1.15 } else { 1.0 };
        self.active = true;
    }

    #[inline]
    fn tick(&mut self, sr: f32) -> f32 {
        if !self.active {
            return 0.0;
        }

        self.age_samples += 1;

        // Smooth pitch slide
        if (self.target_midi - self.current_midi).abs() > 1e-4 {
            self.current_midi += (self.target_midi - self.current_midi) * self.slide_rate;
        }

        // Delayed bottleneck vibrato (ramps in naturally after 160 ms)
        let mut midi_now = self.current_midi;
        if self.vibrato_cents > 0.1 {
            let vib_ramp = ((self.age_samples as f32 / (sr * 0.22)) - 0.5).clamp(0.0, 1.0);
            self.vibrato_phase += 5.15 / sr;
            if self.vibrato_phase >= 1.0 {
                self.vibrato_phase -= 1.0;
            }
            let vib_semi = (self.vibrato_phase * 2.0 * PI).sin() * (self.vibrato_cents * 0.01) * vib_ramp;
            midi_now += vib_semi;
        }

        let freq = midi_to_hz(midi_now);
        let delay = (sr / freq).clamp(16.0, (BUF_LEN - 4) as f32);
        let d_int = delay as usize;
        let frac = delay - d_int as f32;

        let i0 = (self.write_pos + BUF_LEN - d_int) & BUF_MASK;
        let i1 = (i0 + BUF_LEN - 1) & BUF_MASK;
        let y = self.buf[i0] + frac * (self.buf[i1] - self.buf[i0]);

        // Unconditionally stable Karplus-Strong damping loop
        let avg = 0.5 * (y + self.prev_out);
        let loop_sample = (self.brightness * y + (1.0 - self.brightness) * avg) * self.feedback;
        self.prev_out = y;

        self.buf[self.write_pos] = loop_sample;
        self.write_pos = (self.write_pos + 1) & BUF_MASK;

        // Amplitude shaping for volume-pedal swells & slide/note gate tails
        let mut env = self.gain;
        if self.swell_samples > 0 {
            let p = (self.age_samples as f32 / self.swell_samples as f32).clamp(0.0, 1.0);
            if p >= 1.0 {
                self.active = false;
                return 0.0;
            }
            // Asymmetric volume-pedal bloom: smooth 42% fade-in, lush sustain, gentle fade-out
            let shaped = if p < 0.42 {
                let u = p / 0.42;
                0.5 - 0.5 * (PI * u).cos()
            } else if p < 0.78 {
                1.0
            } else {
                let u = (p - 0.78) / 0.22;
                0.5 + 0.5 * (PI * u).cos()
            };
            env *= shaped;
        } else if self.ring_samples > 0 {
            // Soft 25 ms fade-in for slides (hides pick transient like finger/slide touch)
            let fade_in = (self.age_samples as f32 / (sr * 0.018)).clamp(0.0, 1.0);
            env *= fade_in;
            if self.age_samples > self.ring_samples {
                let rel = (self.age_samples - self.ring_samples) as f32 / (sr * 0.09);
                if rel >= 1.0 {
                    self.active = false;
                    return 0.0;
                }
                env *= 1.0 - rel;
            }
        }

        // Auto-silence dead tails
        if self.age_samples > (sr * 6.0) as usize && y.abs() < 1e-5 {
            self.active = false;
        }

        y * env
    }
}

/// Simple 2nd-order biquad for authentic magnetic guitar pickup resonance & DI shaping.
#[derive(Clone, Copy)]
struct PickupBiquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl PickupBiquad {
    fn peaking(sr: f32, freq: f32, q: f32, gain_db: f32) -> Self {
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * (freq.clamp(40.0, sr * 0.42)) / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lowpass(sr: f32, freq: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * (freq.clamp(100.0, sr * 0.42)) / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let b0 = (1.0 - cos_w0) * 0.5;
        let b1 = 1.0 - cos_w0;
        let b2 = (1.0 - cos_w0) * 0.5;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Real-time safe, lock-free 6-string physical-modeling DI guitar riff generator.
pub struct TestGuitarSynth {
    sr: f32,
    style: TestGuitarStyle,
    strings: [GuitarString; NUM_STRINGS],
    beat_pos: f32,
    next_event_idx: usize,
    wav_pos: f64,
    was_running: bool,
    rng: XorShift32,
    dc_x1: f32,
    dc_y1: f32,
    pickup_peak: PickupBiquad,
    pickup_lpf: PickupBiquad,
}

impl TestGuitarSynth {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8000.0);
        let style = TestGuitarStyle::Rock;
        let (pickup_peak, pickup_lpf) = Self::build_pickup_filters(sr, style);
        Self {
            sr,
            style,
            strings: std::array::from_fn(|_| GuitarString::new()),
            beat_pos: 0.0,
            next_event_idx: 0,
            wav_pos: 0.0,
            was_running: false,
            rng: XorShift32(0x1357_9BDF),
            dc_x1: 0.0,
            dc_y1: 0.0,
            pickup_peak,
            pickup_lpf,
        }
    }

    fn build_pickup_filters(sr: f32, style: TestGuitarStyle) -> (PickupBiquad, PickupBiquad) {
        match style {
            // Fat humbucker bridge DI
            TestGuitarStyle::Rock | TestGuitarStyle::CustomWav => (
                PickupBiquad::peaking(sr, 2400.0, 1.4, 3.8),
                PickupBiquad::lowpass(sr, 5200.0, 0.85),
            ),
            // Twangy Telecaster bridge single-coil DI
            TestGuitarStyle::Country => (
                PickupBiquad::peaking(sr, 3600.0, 1.8, 5.2),
                PickupBiquad::lowpass(sr, 6800.0, 0.90),
            ),
            // Warm neck-pickup / acoustic body DI
            TestGuitarStyle::Fingerstyle => (
                PickupBiquad::peaking(sr, 1600.0, 1.0, 1.5),
                PickupBiquad::lowpass(sr, 4800.0, 0.72),
            ),
            // Silky neck-pickup ambient DI
            TestGuitarStyle::Swells => (
                PickupBiquad::peaking(sr, 1900.0, 1.1, 2.2),
                PickupBiquad::lowpass(sr, 4400.0, 0.70),
            ),
            // Singing mid-forward bottleneck slide DI
            TestGuitarStyle::Slide => (
                PickupBiquad::peaking(sr, 2200.0, 1.5, 4.2),
                PickupBiquad::lowpass(sr, 5600.0, 0.82),
            ),
        }
    }

    fn pattern(&self) -> &'static [NoteEvent] {
        match self.style {
            TestGuitarStyle::Rock | TestGuitarStyle::CustomWav => ROCK_PATTERN,
            TestGuitarStyle::Country => COUNTRY_PATTERN,
            TestGuitarStyle::Fingerstyle => FINGERSTYLE_PATTERN,
            TestGuitarStyle::Swells => SWELLS_PATTERN,
            TestGuitarStyle::Slide => SLIDE_PATTERN,
        }
    }

    pub fn reset(&mut self, style: TestGuitarStyle) {
        self.style = style;
        for s in &mut self.strings {
            s.clear();
        }
        self.beat_pos = 0.0;
        self.next_event_idx = 0;
        self.wav_pos = 0.0;
        self.dc_x1 = 0.0;
        self.dc_y1 = 0.0;
        let (peak, lpf) = Self::build_pickup_filters(self.sr, style);
        self.pickup_peak = peak;
        self.pickup_lpf = lpf;
    }

    pub fn reset_wav_pos(&mut self) {
        self.wav_pos = 0.0;
    }

    pub fn mark_stopped(&mut self) {
        if self.was_running {
            self.was_running = false;
            self.reset(self.style);
        }
    }

    /// Loop a user-loaded dry DI WAV clip with exact sample-rate ratio linear interpolation.
    pub fn render_wav(&mut self, clip: &CustomWavClip, out_l: &mut [f32], out_r: &mut [f32]) {
        if !self.was_running || self.style != TestGuitarStyle::CustomWav {
            self.reset(TestGuitarStyle::CustomWav);
            self.was_running = true;
        }
        let frames = out_l.len().min(out_r.len());
        let len = clip.left.len();
        if len == 0 {
            out_l[..frames].fill(0.0);
            out_r[..frames].fill(0.0);
            return;
        }
        let len_f = len as f64;
        let step = (clip.sample_rate as f64) / (self.sr as f64);

        for i in 0..frames {
            let idx0 = (self.wav_pos as usize) % len;
            let idx1 = (idx0 + 1) % len;
            let frac = (self.wav_pos - self.wav_pos.floor()) as f32;
            out_l[i] = clip.left[idx0] + frac * (clip.left[idx1] - clip.left[idx0]);
            out_r[i] = clip.right[idx0] + frac * (clip.right[idx1] - clip.right[idx0]);

            self.wav_pos += step;
            if self.wav_pos >= len_f {
                self.wav_pos %= len_f;
            }
        }
    }

    /// Fill mono-duplicated stereo DI buffers for `frames` samples. Zero allocations.
    pub fn render(&mut self, style: TestGuitarStyle, out_l: &mut [f32], out_r: &mut [f32]) {
        if !self.was_running || self.style != style {
            self.reset(style);
            self.was_running = true;
        }

        let frames = out_l.len().min(out_r.len());
        let bpm = self.style.bpm();
        let beats_per_sample = (bpm / 60.0) / self.sr;
        let loop_beats = self.style.loop_beats();
        let pat = self.pattern();
        let output_trim = match self.style {
            TestGuitarStyle::Rock | TestGuitarStyle::CustomWav => 0.42,
            TestGuitarStyle::Country => 0.40,
            TestGuitarStyle::Fingerstyle => 0.44,
            TestGuitarStyle::Swells => 0.36,
            TestGuitarStyle::Slide => 0.42,
        };

        for i in 0..frames {
            while self.next_event_idx < pat.len() && self.beat_pos >= pat[self.next_event_idx].beat {
                let ev = &pat[self.next_event_idx];
                let str_idx = (ev.string as usize).min(NUM_STRINGS - 1);
                self.strings[str_idx].pluck(self.sr, ev, self.style, bpm, &mut self.rng);
                self.next_event_idx += 1;
            }

            let mut sum = 0.0f32;
            for s in &mut self.strings {
                sum += s.tick(self.sr);
            }

            // DC blocker (~20 Hz)
            let dc = sum - self.dc_x1 + 0.996 * self.dc_y1;
            self.dc_x1 = sum;
            self.dc_y1 = dc;

            // Magnetic pickup tone shaping + gentle DI headroom soft-clip
            let shaped = self.pickup_lpf.process(self.pickup_peak.process(dc)) * output_trim;
            let clean = (shaped * 1.15).tanh() * 0.88;

            out_l[i] = clean;
            out_r[i] = clean;

            self.beat_pos += beats_per_sample;
            if self.beat_pos >= loop_beats {
                self.beat_pos -= loop_beats;
                self.next_event_idx = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_guitar_styles_render_cleanly_and_musically() {
        let sr = 48_000.0;
        let mut synth = TestGuitarSynth::new(sr);
        let mut l = vec![0.0f32; 256];
        let mut r = vec![0.0f32; 256];

        for style in [
            TestGuitarStyle::Rock,
            TestGuitarStyle::Country,
            TestGuitarStyle::Fingerstyle,
            TestGuitarStyle::Swells,
            TestGuitarStyle::Slide,
        ] {
            let mut peak = 0.0f32;
            let mut energy = 0.0f64;
            // Render ~3 seconds of each style
            let blocks = (sr as usize * 3) / 256;
            for _ in 0..blocks {
                synth.render(style, &mut l, &mut r);
                for &s in &l {
                    assert!(s.is_finite(), "Non-finite sample in {:?}", style);
                    peak = peak.max(s.abs());
                    energy += (s as f64) * (s as f64);
                }
            }
            let rms = (energy / (blocks * 256) as f64).sqrt() as f32;
            assert!(peak > 0.05 && peak < 0.98, "{:?} peak out of range: {}", style, peak);
            assert!(rms > 0.008, "{:?} RMS too quiet: {}", style, rms);
        }
    }

    #[test]
    fn test_custom_wav_clip_loads_and_loops_with_resampling() {
        let tmp = std::env::temp_dir().join("rigbuilder-test-di-loop.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut writer = hound::WavWriter::create(&tmp, spec).unwrap();
            for n in 0..4410 {
                let s = (2.0 * PI * 220.0 * (n as f32) / 44_100.0).sin() * 0.5;
                writer.write_sample((s * 32767.0) as i16).unwrap();
            }
            writer.finalize().unwrap();
        }

        let clip = CustomWavClip::load_from_wav(&tmp).unwrap();
        assert_eq!(clip.sample_rate, 44_100);
        assert_eq!(clip.left.len(), 4410);

        let mut synth = TestGuitarSynth::new(48_000.0);
        let mut l = vec![0.0f32; 512];
        let mut r = vec![0.0f32; 512];
        let mut peak = 0.0f32;
        // Render 20 blocks (~0.21s > 0.1s clip length) to verify wraparound loop
        for _ in 0..20 {
            synth.render_wav(&clip, &mut l, &mut r);
            for i in 0..512 {
                assert!(l[i].is_finite() && r[i].is_finite());
                assert!((l[i] - r[i]).abs() < 1e-6);
                peak = peak.max(l[i].abs());
            }
        }
        assert!(peak > 0.4 && peak < 0.6, "unexpected custom WAV peak: {}", peak);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_save_di_wav_trims_leading_silence_and_roundtrips() {
        let tmp = std::env::temp_dir().join("rigbuilder-test-save-di.wav");
        let sr = 48_000u32;
        // 0.5s silence + 0.5s 220 Hz tone
        let mut l = vec![0.0_f32; sr as usize];
        let mut r = vec![0.0_f32; sr as usize];
        for i in (sr as usize / 2)..(sr as usize) {
            let s = (2.0 * PI * 220.0 * (i as f32) / sr as f32).sin() * 0.4;
            l[i] = s;
            r[i] = s;
        }
        let dur = save_di_wav(&tmp, sr, &l, &r).unwrap();
        // Leading ~0.485s silence trimmed -> remaining duration ~0.515s
        assert!(dur > 0.48 && dur < 0.56, "expected trimmed duration ~0.515s, got {}", dur);
        let clip = CustomWavClip::load_from_wav(&tmp).unwrap();
        assert_eq!(clip.sample_rate, sr);
        assert!(clip.left.iter().any(|&s| s.abs() > 0.3));
        let _ = std::fs::remove_file(&tmp);
    }
}
