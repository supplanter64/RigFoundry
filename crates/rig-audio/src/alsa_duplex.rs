use crate::audio::{
    demote_audio_thread_normal, lock_audio_memory, promote_audio_thread_rt, AudioDeviceInfo,
    AudioEngineHandle, AudioStreamConfig,
};
use crate::test_guitar::{CustomWavClip, TestGuitarStyle, TestGuitarSynth};
use alsa::pcm::{Access, Format, Frames, HwParams, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{anyhow, Result};
use rig_dsp::{DspCommand, DspGraph, SharedTelemetry};
use rtrb::RingBuffer;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use tracing::{error, info, warn};

#[derive(Debug, Clone)]
struct AlsaCardInfo {
    index: usize,
    id: String,
    name: String,
    has_playback: bool,
    has_capture: bool,
    play_channels: u16,
    cap_channels: u16,
    rates: Vec<u32>,
}

/// Parses `/proc/asound/cards` and `/proc/asound/cardN/` without opening any PCM handles.
fn scan_proc_alsa_cards() -> Vec<AlsaCardInfo> {
    let Ok(text) = std::fs::read_to_string("/proc/asound/cards") else {
        return Vec::new();
    };
    let mut cards = Vec::new();
    for line in text.lines() {
        // Format: " 0 [One            ]: USB-Audio - AXE IO One"
        let trimmed = line.trim_start();
        let Some(bracket_open) = trimmed.find('[') else { continue };
        let Some(bracket_close) = trimmed.find(']') else { continue };
        let Ok(index) = trimmed[..bracket_open].trim().parse::<usize>() else { continue };
        let id = trimmed[bracket_open + 1..bracket_close].trim().to_string();
        if id.is_empty() {
            continue;
        }
        let after = trimmed[bracket_close + 1..].trim();
        let name = after
            .split_once(" - ")
            .map(|(_, rhs)| rhs.trim().to_string())
            .unwrap_or_else(|| id.clone());

        let card_dir = format!("/proc/asound/card{}", index);
        let has_playback = Path::new(&format!("{}/pcm0p", card_dir)).exists();
        let has_capture = Path::new(&format!("{}/pcm0c", card_dir)).exists();
        if !has_playback && !has_capture {
            continue;
        }

        let (play_ch, cap_ch, rates) = parse_usb_stream0(&format!("{}/stream0", card_dir));
        cards.push(AlsaCardInfo {
            index,
            id,
            name,
            has_playback,
            has_capture,
            play_channels: play_ch.unwrap_or(2),
            cap_channels: cap_ch.unwrap_or(1),
            rates: if rates.is_empty() {
                vec![44100, 48000, 88200, 96000]
            } else {
                rates
            },
        });
    }
    cards
}

fn parse_usb_stream0(path: &str) -> (Option<u16>, Option<u16>, Vec<u32>) {
    let Ok(txt) = std::fs::read_to_string(path) else {
        return (None, None, Vec::new());
    };
    let mut section = 0; // 1 = playback, 2 = capture
    let mut play_ch: Option<u16> = None;
    let mut cap_ch: Option<u16> = None;
    let mut rates = Vec::new();
    for line in txt.lines() {
        let t = line.trim();
        if t.starts_with("Playback:") {
            section = 1;
        } else if t.starts_with("Capture:") {
            section = 2;
        } else if let Some(rest) = t.strip_prefix("Channels:") {
            if let Ok(ch) = rest.trim().parse::<u16>() {
                if section == 1 && play_ch.is_none() {
                    play_ch = Some(ch);
                } else if section == 2 && cap_ch.is_none() {
                    cap_ch = Some(ch);
                }
            }
        } else if let Some(rest) = t.strip_prefix("Rates:") {
            for part in rest.split(',') {
                if let Ok(r) = part.trim().parse::<u32>() {
                    if [44100, 48000, 88200, 96000].contains(&r) && !rates.contains(&r) {
                        rates.push(r);
                    }
                }
            }
        }
    }
    rates.sort_unstable();
    (play_ch, cap_ch, rates)
}

/// Enumerate Direct-ALSA hardware devices (`Direct ALSA: <Name> [hw:<ID>,0]`) cleanly from `/proc/asound`.
pub fn enumerate_direct_alsa_devices() -> (Vec<AudioDeviceInfo>, Vec<AudioDeviceInfo>) {
    let cards = scan_proc_alsa_cards();
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();

    for c in cards {
        let label = format!("Direct ALSA: {} [hw:{},0]", c.name, c.id);
        let is_usb_guitar = c.has_capture && c.has_playback;
        if c.has_capture {
            inputs.push(AudioDeviceInfo {
                name: label.clone(),
                channels: c.cap_channels,
                is_default: is_usb_guitar && inputs.is_empty(),
                supported_sample_rates: c.rates.clone(),
            });
        }
        if c.has_playback {
            outputs.push(AudioDeviceInfo {
                name: label,
                channels: c.play_channels,
                is_default: is_usb_guitar && outputs.is_empty(),
                supported_sample_rates: c.rates,
            });
        }
    }
    (inputs, outputs)
}

/// Extracts `(pcm_name, optional_card_index)` if `name` refers to a Direct-ALSA hardware device.
pub fn extract_direct_alsa_pcm(name: &str) -> Option<(String, Option<usize>)> {
    let pcm = if let (Some(open), Some(close)) = (name.rfind('['), name.rfind(']')) {
        if close > open && name[open + 1..close].starts_with("hw:") {
            name[open + 1..close].to_string()
        } else {
            return None;
        }
    } else if name.starts_with("hw:") {
        name.to_string()
    } else {
        return None;
    };

    // Resolve card index from `hw:<id_or_idx>,0` via `/proc/asound/cards`
    let card_token = pcm
        .strip_prefix("hw:")
        .unwrap_or(&pcm)
        .split(',')
        .next()
        .unwrap_or("")
        .strip_prefix("CARD=")
        .unwrap_or_else(|| pcm.strip_prefix("hw:").unwrap_or("").split(',').next().unwrap_or(""));

    let card_idx = card_token.parse::<usize>().ok().or_else(|| {
        scan_proc_alsa_cards()
            .into_iter()
            .find(|c| c.id.eq_ignore_ascii_case(card_token))
            .map(|c| c.index)
    });

    Some((pcm, card_idx))
}

/// Ask WirePlumber / PipeWire via FreeDesktop `ReserveDevice1` D-Bus protocol to immediately release
/// an ALSA hardware card before opening it exclusively.
fn request_wireplumber_release(card_idx: usize) {
    let bus_name = format!("org.freedesktop.ReserveDevice1.Audio{}", card_idx);
    let obj_path = format!("/org/freedesktop/ReserveDevice1/Audio{}", card_idx);
    match std::process::Command::new("busctl")
        .args([
            "--user",
            "call",
            &bus_name,
            &obj_path,
            "org.freedesktop.ReserveDevice1",
            "RequestRelease",
            "i",
            "10",
        ])
        .output()
    {
        Ok(out) if out.status.success() => {
            info!(
                "Requested WirePlumber release of ALSA card {} via ReserveDevice1",
                card_idx
            );
            std::thread::sleep(Duration::from_millis(60));
        }
        _ => {}
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeFormat {
    S32LE,
    FloatLE,
    S243LE,
    S16LE,
}

impl NativeFormat {
    fn as_alsa(self) -> Format {
        match self {
            NativeFormat::S32LE => Format::S32LE,
            NativeFormat::FloatLE => Format::FloatLE,
            NativeFormat::S243LE => Format::S243LE,
            NativeFormat::S16LE => Format::S16LE,
        }
    }
}

struct ConfiguredPcm {
    pcm: PCM,
    format: NativeFormat,
    channels: usize,
    sample_rate: u32,
    period_frames: usize,
    periods: u32,
}

fn open_pcm_with_retry(pcm_name: &str, dir: Direction) -> Result<PCM> {
    let mut last_err = None;
    for attempt in 0..16 {
        match PCM::new(pcm_name, dir, false) {
            Ok(p) => return Ok(p),
            Err(e) => {
                let busy = e.errno() == 16; // EBUSY
                last_err = Some(e);
                if busy && attempt < 15 {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                break;
            }
        }
    }
    Err(anyhow!(
        "Failed to open Direct ALSA {:?} '{}': {}",
        dir,
        pcm_name,
        last_err.map(|e| e.to_string()).unwrap_or_else(|| "unknown error".into())
    ))
}

fn configure_pcm(
    pcm: PCM,
    dir: Direction,
    desired_sr: u32,
    desired_period: u32,
    desired_periods: u32,
    min_desired_ch: u32,
) -> Result<ConfiguredPcm> {
    let hwp = HwParams::any(&pcm)?;
    hwp.set_access(Access::RWInterleaved)?;

    let mut chosen_fmt = None;
    for cand in [
        NativeFormat::S32LE,
        NativeFormat::FloatLE,
        NativeFormat::S243LE,
        NativeFormat::S16LE,
    ] {
        if hwp.set_format(cand.as_alsa()).is_ok() {
            chosen_fmt = Some(cand);
            break;
        }
    }
    let format = chosen_fmt.ok_or_else(|| anyhow!("No supported ALSA PCM sample format found"))?;

    let min_ch = hwp.get_channels_min().unwrap_or(1).max(1);
    let max_ch = hwp.get_channels_max().unwrap_or(2).max(min_ch);
    let channels = min_desired_ch.clamp(min_ch, max_ch);
    hwp.set_channels(channels)?;

    let sample_rate = hwp.set_rate_near(desired_sr, ValueOr::Nearest)?;
    let period_frames = hwp.set_period_size_near(desired_period as Frames, ValueOr::Nearest)?;
    let buffer_frames =
        hwp.set_buffer_size_near(period_frames * desired_periods as Frames)?;
    let periods = ((buffer_frames / period_frames.max(1)) as u32).max(2);
    pcm.hw_params(&hwp)?;
    drop(hwp);

    let swp = pcm.sw_params_current()?;
    swp.set_avail_min(period_frames)?;
    if dir == Direction::Playback {
        swp.set_start_threshold(period_frames * periods as Frames)?;
    }
    pcm.sw_params(&swp)?;
    drop(swp);
    pcm.prepare()?;

    Ok(ConfiguredPcm {
        pcm,
        format,
        channels: channels as usize,
        sample_rate,
        period_frames: period_frames as usize,
        periods,
    })
}

enum SampleBuf {
    I32(Vec<i32>),
    F32(Vec<f32>),
    I16(Vec<i16>),
    Bytes(Vec<u8>),
}

impl SampleBuf {
    fn new(format: NativeFormat, frames: usize, channels: usize) -> Self {
        let samples = frames * channels;
        match format {
            NativeFormat::S32LE => SampleBuf::I32(vec![0; samples]),
            NativeFormat::FloatLE => SampleBuf::F32(vec![0.0; samples]),
            NativeFormat::S16LE => SampleBuf::I16(vec![0; samples]),
            NativeFormat::S243LE => SampleBuf::Bytes(vec![0; samples * 3]),
        }
    }

    fn zero(&mut self) {
        match self {
            SampleBuf::I32(v) => v.fill(0),
            SampleBuf::F32(v) => v.fill(0.0),
            SampleBuf::I16(v) => v.fill(0),
            SampleBuf::Bytes(v) => v.fill(0),
        }
    }

    fn read_from(&mut self, pcm: &PCM) -> std::result::Result<usize, alsa::Error> {
        match self {
            SampleBuf::I32(v) => pcm.io_i32()?.readi(v),
            SampleBuf::F32(v) => pcm.io_f32()?.readi(v),
            SampleBuf::I16(v) => pcm.io_i16()?.readi(v),
            SampleBuf::Bytes(v) => pcm.io_bytes().readi(v),
        }
    }

    fn write_to(&self, pcm: &PCM, frames: usize, channels: usize) -> std::result::Result<usize, alsa::Error> {
        let samples = frames * channels;
        match self {
            SampleBuf::I32(v) => pcm.io_i32()?.writei(&v[..samples]),
            SampleBuf::F32(v) => pcm.io_f32()?.writei(&v[..samples]),
            SampleBuf::I16(v) => pcm.io_i16()?.writei(&v[..samples]),
            SampleBuf::Bytes(v) => pcm.io_bytes().writei(&v[..samples * 3]),
        }
    }

    fn deinterleave_into(
        &self,
        frames: usize,
        channels: usize,
        ch_l: usize,
        ch_r: usize,
        dst_l: &mut [f32],
        dst_r: &mut [f32],
    ) {
        match self {
            SampleBuf::I32(v) => {
                const SCALE: f32 = 1.0 / 2147483648.0;
                for i in 0..frames {
                    let base = i * channels;
                    dst_l[i] = v[base + ch_l] as f32 * SCALE;
                    dst_r[i] = v[base + ch_r] as f32 * SCALE;
                }
            }
            SampleBuf::F32(v) => {
                for i in 0..frames {
                    let base = i * channels;
                    dst_l[i] = v[base + ch_l];
                    dst_r[i] = v[base + ch_r];
                }
            }
            SampleBuf::I16(v) => {
                const SCALE: f32 = 1.0 / 32768.0;
                for i in 0..frames {
                    let base = i * channels;
                    dst_l[i] = v[base + ch_l] as f32 * SCALE;
                    dst_r[i] = v[base + ch_r] as f32 * SCALE;
                }
            }
            SampleBuf::Bytes(v) => {
                const SCALE: f32 = 1.0 / 8388608.0;
                let read_s24 = |byte_off: usize| -> f32 {
                    let b0 = v[byte_off] as i32;
                    let b1 = (v[byte_off + 1] as i32) << 8;
                    let b2 = (v[byte_off + 2] as i8 as i32) << 16;
                    (b0 | b1 | b2) as f32 * SCALE
                };
                for i in 0..frames {
                    let base = i * channels;
                    dst_l[i] = read_s24((base + ch_l) * 3);
                    dst_r[i] = read_s24((base + ch_r) * 3);
                }
            }
        }
    }

    fn interleave_from(&mut self, frames: usize, channels: usize, src_l: &[f32], src_r: &[f32]) {
        match self {
            SampleBuf::I32(v) => {
                const SCALE: f32 = 2147483647.0;
                for i in 0..frames {
                    let base = i * channels;
                    v[base] = (src_l[i].clamp(-1.0, 1.0) * SCALE) as i32;
                    if channels >= 2 {
                        v[base + 1] = (src_r[i].clamp(-1.0, 1.0) * SCALE) as i32;
                    }
                    for c in 2..channels {
                        v[base + c] = 0;
                    }
                }
            }
            SampleBuf::F32(v) => {
                for i in 0..frames {
                    let base = i * channels;
                    v[base] = src_l[i].clamp(-1.0, 1.0);
                    if channels >= 2 {
                        v[base + 1] = src_r[i].clamp(-1.0, 1.0);
                    }
                    for c in 2..channels {
                        v[base + c] = 0.0;
                    }
                }
            }
            SampleBuf::I16(v) => {
                const SCALE: f32 = 32767.0;
                for i in 0..frames {
                    let base = i * channels;
                    v[base] = (src_l[i].clamp(-1.0, 1.0) * SCALE) as i16;
                    if channels >= 2 {
                        v[base + 1] = (src_r[i].clamp(-1.0, 1.0) * SCALE) as i16;
                    }
                    for c in 2..channels {
                        v[base + c] = 0;
                    }
                }
            }
            SampleBuf::Bytes(v) => {
                const SCALE: f32 = 8388607.0;
                let write_s24 = |buf: &mut [u8], byte_off: usize, val: f32| {
                    let s = (val.clamp(-1.0, 1.0) * SCALE) as i32;
                    buf[byte_off] = (s & 0xff) as u8;
                    buf[byte_off + 1] = ((s >> 8) & 0xff) as u8;
                    buf[byte_off + 2] = ((s >> 16) & 0xff) as u8;
                };
                for i in 0..frames {
                    let base = i * channels;
                    write_s24(v, base * 3, src_l[i]);
                    if channels >= 2 {
                        write_s24(v, (base + 1) * 3, src_r[i]);
                    }
                    for c in 2..channels {
                        let off = (base + c) * 3;
                        v[off] = 0;
                        v[off + 1] = 0;
                        v[off + 2] = 0;
                    }
                }
            }
        }
    }
}

/// Starts a PiPedal-style single-thread synchronous Direct-ALSA full-duplex engine on `out_pcm`
/// (and optional `in_pcm`), bypassing PipeWire and eliminating inter-thread ring-buffer jitter.
pub fn start_alsa_duplex(
    cfg: AudioStreamConfig,
    out_pcm_name: String,
    out_card_idx: Option<usize>,
    in_pcm_opt: Option<(String, Option<usize>)>,
) -> Result<(Arc<AudioEngineHandle>, Arc<AtomicBool>, JoinHandle<()>)> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_rt = stop_flag.clone();
    let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<Arc<AudioEngineHandle>>>();

    let join = std::thread::Builder::new()
        .name("rigfoundry-alsa-rt".into())
        .spawn(move || {
            // 1. Ask WirePlumber cleanly to release hardware cards before exclusive open
            if let Some(idx) = out_card_idx {
                request_wireplumber_release(idx);
            }
            if let Some((_, Some(in_idx))) = &in_pcm_opt {
                if Some(*in_idx) != out_card_idx {
                    request_wireplumber_release(*in_idx);
                }
            }

            let desired_period = cfg.buffer_size.clamp(32, 1024);
            let desired_periods = cfg.periods.clamp(2, 4);
            let desired_sr = cfg.sample_rate;

            // 2. Open & configure playback PCM
            let play_raw = match open_pcm_with_retry(&out_pcm_name, Direction::Playback) {
                Ok(p) => p,
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };
            let play = match configure_pcm(
                play_raw,
                Direction::Playback,
                desired_sr,
                desired_period,
                desired_periods,
                2,
            ) {
                Ok(c) => c,
                Err(e) => {
                    let _ = init_tx.send(Err(anyhow!("Direct ALSA playback config failed: {}", e)));
                    return;
                }
            };

            // 3. Open & configure capture PCM (matched to playback rate & period)
            let cap_opt = if let Some((ref in_name, _)) = in_pcm_opt {
                match open_pcm_with_retry(in_name, Direction::Capture) {
                    Ok(cap_raw) => {
                        let min_in_ch = (cfg.input_channel as u32 + 1).max(1);
                        match configure_pcm(
                            cap_raw,
                            Direction::Capture,
                            play.sample_rate,
                            play.period_frames as u32,
                            play.periods,
                            min_in_ch,
                        ) {
                            Ok(c) => Some(c),
                            Err(e) => {
                                warn!("Direct ALSA capture '{}' config failed ({}); running output-only", in_name, e);
                                None
                            }
                        }
                    }
                    Err(e) => {
                        warn!("Direct ALSA capture '{}' open failed ({}); running output-only", in_name, e);
                        None
                    }
                }
            } else {
                None
            };

            let sample_rate = play.sample_rate;
            let period = play.period_frames;
            let (cmd_tx, cmd_rx) = RingBuffer::<DspCommand>::new(256);
            let (mut di_rec_prod_l, di_rec_cons_l) = RingBuffer::<f32>::new(32768);
            let (mut di_rec_prod_r, di_rec_cons_r) = RingBuffer::<f32>::new(32768);
            let telemetry = Arc::new(SharedTelemetry::default());
            let handle = Arc::new(AudioEngineHandle::new_with(
                cmd_tx,
                telemetry.clone(),
                sample_rate,
                period as u32,
                play.periods,
                true,
                (di_rec_cons_l, di_rec_cons_r),
            ));

            // 4. Lock process memory & promote this single duplex thread to SCHED_FIFO 85
            lock_audio_memory();
            promote_audio_thread_rt("alsa-duplex", 85);

            // 5. Pre-allocate all DSP & interleaved ALSA buffers (ZERO allocs inside RT loop)
            let max_block = period.max(2048);
            let mut graph = DspGraph::new(sample_rate as f32, max_block, cmd_rx, telemetry);
            let mut in_l = vec![0.0_f32; max_block];
            let mut in_r = vec![0.0_f32; max_block];
            let mut out_l = vec![0.0_f32; max_block];
            let mut out_r = vec![0.0_f32; max_block];
            let mut test_guitar = TestGuitarSynth::new(sample_rate as f32);
            let mut cached_wav: Option<Arc<CustomWavClip>> = None;
            let mut cached_wav_gen: u64 = 0;

            let mut out_buf = SampleBuf::new(play.format, period, play.channels);
            let mut silence_buf = SampleBuf::new(play.format, period, play.channels);
            silence_buf.zero();

            let mut in_buf_opt = cap_opt
                .as_ref()
                .map(|c| SampleBuf::new(c.format, period, c.channels));

            let (ch_l, ch_r) = if let Some(ref cap) = cap_opt {
                let cl = cfg.input_channel.min(cap.channels.saturating_sub(1));
                let cr = (cl + 1).min(cap.channels.saturating_sub(1));
                (cl, cr)
            } else {
                (0, 0)
            };

            // 6. Link capture & playback if supported by the ALSA driver, and prime playback
            // with `play.periods` silent periods so both streams always start together in lockstep.
            let linked = if let Some(ref cap) = cap_opt {
                cap.pcm.link(&play.pcm).is_ok()
            } else {
                false
            };

            let restart_duplex = |play: &ConfiguredPcm,
                                  cap_opt: &Option<ConfiguredPcm>,
                                  silence_buf: &SampleBuf,
                                  linked: bool| {
                // Stop & re-prepare both streams cleanly so a linked recovery never starts
                // playback with an empty buffer (which otherwise causes a perpetual EPIPE storm).
                let _ = play.pcm.drop();
                if let Some(ref cap) = cap_opt {
                    let _ = cap.pcm.drop();
                }
                let _ = play.pcm.prepare();
                if let Some(ref cap) = cap_opt {
                    if cap.pcm.state() != alsa::pcm::State::Prepared {
                        let _ = cap.pcm.prepare();
                    }
                }
                // Prime full playback buffer (`periods` periods of silence); hitting
                // `start_threshold` atomically starts playback (and capture when linked).
                for _ in 0..play.periods {
                    let _ = silence_buf.write_to(&play.pcm, play.period_frames, play.channels);
                }
                if let Some(ref cap) = cap_opt {
                    if !linked || cap.pcm.state() != alsa::pcm::State::Running {
                        if let Err(e) = cap.pcm.start() {
                            warn!("Direct ALSA capture start warning: {}", e);
                        }
                    }
                }
            };

            restart_duplex(&play, &cap_opt, &silence_buf, linked);

            info!(
                "Direct ALSA full-duplex started: '{}' ({} out / {} in ch, {:?} @ {} Hz, {}x{} frames, ~{:.1} ms RT, linked={})",
                out_pcm_name,
                play.channels,
                cap_opt.as_ref().map(|c| c.channels).unwrap_or(0),
                play.format,
                sample_rate,
                play.periods,
                period,
                (period as f32 * play.periods as f32 / sample_rate as f32) * 1000.0,
                linked
            );

            let _ = init_tx.send(Ok(handle.clone()));

            // 7. Tight single-thread synchronous full-duplex RT loop
            let mut consecutive_errors: u32 = 0;
            while !stop_rt.load(Ordering::Relaxed) {
                let mut frames = period;

                // A. Read 1 hardware period from capture PCM (blocks on USB/hardware IRQ)
                if let (Some(ref cap), Some(ref mut in_buf)) = (&cap_opt, &mut in_buf_opt) {
                    match in_buf.read_from(&cap.pcm) {
                        Ok(n) if n > 0 => {
                            consecutive_errors = 0;
                            frames = n.min(max_block);
                            in_buf.deinterleave_into(
                                frames,
                                cap.channels,
                                ch_l,
                                ch_r,
                                &mut in_l[..frames],
                                &mut in_r[..frames],
                            );
                        }
                        Ok(_) => {
                            in_l[..frames].fill(0.0);
                            in_r[..frames].fill(0.0);
                        }
                        Err(e) => {
                            let errno = e.errno();
                            if errno == 32 || errno == 86 {
                                // EPIPE (overrun) or ESTRPIPE (suspend): atomically restart both
                                // streams with a full primed playback buffer.
                                handle.telemetry.record_xrun();
                                restart_duplex(&play, &cap_opt, &silence_buf, linked);
                                continue;
                            } else {
                                consecutive_errors += 1;
                                if consecutive_errors == 1 || consecutive_errors % 20 == 0 {
                                    error!("Direct ALSA capture error (errno={}): {}", errno, e);
                                }
                                if errno == 19 || consecutive_errors >= 5 {
                                    // ENODEV or persistent hardware fault
                                    demote_audio_thread_normal();
                                    handle.mark_faulted();
                                    break;
                                }
                                in_l[..frames].fill(0.0);
                                in_r[..frames].fill(0.0);
                            }
                        }
                    }
                } else {
                    in_l[..frames].fill(0.0);
                    in_r[..frames].fill(0.0);
                }

                // B. Optional dry DI recording tap (always taps clean live guitar before test-tone override)
                if handle.is_di_recording() {
                    for i in 0..frames {
                        let _ = di_rec_prod_l.push(in_l[i]);
                        let _ = di_rec_prod_r.push(in_r[i]);
                    }
                }

                // C. Optional DI WAV loop audition override
                if handle.test_tone_enabled() {
                    let style = handle.test_style();
                    if style == TestGuitarStyle::CustomWav {
                        let gen_now = handle.custom_wav_gen();
                        if gen_now != cached_wav_gen {
                            if let Some(next_clip) = handle.try_get_custom_wav() {
                                cached_wav = next_clip;
                                cached_wav_gen = gen_now;
                                test_guitar.reset_wav_pos();
                            }
                        }
                        if let Some(ref clip) = cached_wav {
                            test_guitar.render_wav(clip, &mut in_l[..frames], &mut in_r[..frames]);
                        } else {
                            in_l[..frames].fill(0.0);
                            in_r[..frames].fill(0.0);
                        }
                    } else {
                        test_guitar.render(style, &mut in_l[..frames], &mut in_r[..frames]);
                    }
                } else {
                    test_guitar.mark_stopped();
                }

                // D. Process full DSP chain on this exact same RT thread (zero ring-buffer handoff!)
                graph.process(&in_l[..frames], &in_r[..frames], &mut out_l[..frames], &mut out_r[..frames]);

                // E. Interleave & write directly to playback hardware PCM
                out_buf.interleave_from(frames, play.channels, &out_l[..frames], &out_r[..frames]);
                if let Err(e) = out_buf.write_to(&play.pcm, frames, play.channels) {
                    let errno = e.errno();
                    if errno == 32 || errno == 86 {
                        // EPIPE (underrun) or ESTRPIPE: atomically restart both streams cleanly
                        handle.telemetry.record_xrun();
                        restart_duplex(&play, &cap_opt, &silence_buf, linked);
                    } else {
                        consecutive_errors += 1;
                        if consecutive_errors == 1 || consecutive_errors % 20 == 0 {
                            error!("Direct ALSA playback error (errno={}): {}", errno, e);
                        }
                        if errno == 19 || consecutive_errors >= 5 {
                            demote_audio_thread_normal();
                            handle.mark_faulted();
                            break;
                        }
                    }
                }
            }

            // Cleanly stop & release ALSA hardware handles
            let _ = play.pcm.drop();
            if let Some(cap) = cap_opt {
                let _ = cap.pcm.drop();
            }
            handle.set_stopped();
            info!("Direct ALSA full-duplex stopped cleanly");
        })?;

    let handle = match init_rx.recv_timeout(Duration::from_secs(6)) {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            stop_flag.store(true, Ordering::Release);
            let _ = join.join();
            return Err(e);
        }
        Err(_) => {
            stop_flag.store(true, Ordering::Release);
            return Err(anyhow!("Timed out opening Direct ALSA hardware device"));
        }
    };

    Ok((handle, stop_flag, join))
}
