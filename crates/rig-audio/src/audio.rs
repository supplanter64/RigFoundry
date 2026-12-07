use crate::test_guitar::{CustomWavClip, TestGuitarStyle, TestGuitarSynth};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Sample, SampleFormat, SampleRate, Stream, StreamConfig};
use parking_lot::Mutex;
use rig_dsp::{DspCommand, DspGraph, SharedTelemetry};
use rtrb::{Consumer, Producer, RingBuffer};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use tracing::{error, info, warn};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub channels: u16,
    pub is_default: bool,
    pub supported_sample_rates: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDevices {
    pub inputs: Vec<AudioDeviceInfo>,
    pub outputs: Vec<AudioDeviceInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStreamConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub input_channel: usize,
    pub sample_rate: u32,
    pub buffer_size: u32,
}

impl Default for AudioStreamConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            input_channel: 0,
            sample_rate: 48000,
            buffer_size: 128,
        }
    }
}

/// Handle used by the control thread to send lock-free DSP commands and read telemetry.
pub struct AudioEngineHandle {
    cmd_tx: Mutex<Producer<DspCommand>>,
    pub telemetry: Arc<SharedTelemetry>,
    sample_rate: AtomicU32,
    buffer_size: AtomicU32,
    running: AtomicBool,
    test_tone: AtomicBool,
    test_style: AtomicU8,
    custom_wav: Mutex<Option<Arc<CustomWavClip>>>,
    custom_wav_gen: AtomicU64,
    di_recording: AtomicBool,
    di_rec_cons: Mutex<(Consumer<f32>, Consumer<f32>)>,
}

impl AudioEngineHandle {
    pub fn send(&self, cmd: DspCommand) {
        let mut tx = self.cmd_tx.lock();
        if tx.push(cmd).is_err() {
            warn!("DSP command ring buffer full; dropping command");
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }

    pub fn buffer_size(&self) -> u32 {
        self.buffer_size.load(Ordering::Relaxed)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn set_test_tone(&self, enabled: bool) {
        self.test_tone.store(enabled, Ordering::Relaxed);
    }

    pub fn test_tone_enabled(&self) -> bool {
        self.test_tone.load(Ordering::Relaxed)
    }

    pub fn set_test_style(&self, style: TestGuitarStyle) {
        self.test_style.store(style.to_u8(), Ordering::Relaxed);
    }

    pub fn test_style(&self) -> TestGuitarStyle {
        TestGuitarStyle::from_u8(self.test_style.load(Ordering::Relaxed))
    }

    pub fn set_custom_wav(&self, clip: Option<Arc<CustomWavClip>>) {
        *self.custom_wav.lock() = clip;
        self.custom_wav_gen.fetch_add(1, Ordering::Release);
    }

    pub fn custom_wav(&self) -> Option<Arc<CustomWavClip>> {
        self.custom_wav.lock().clone()
    }

    pub fn custom_wav_gen(&self) -> u64 {
        self.custom_wav_gen.load(Ordering::Acquire)
    }

    pub fn try_get_custom_wav(&self) -> Option<Option<Arc<CustomWavClip>>> {
        self.custom_wav.try_lock().map(|g| g.clone())
    }

    pub fn set_di_recording(&self, recording: bool) {
        self.di_recording.store(recording, Ordering::Release);
    }

    pub fn is_di_recording(&self) -> bool {
        self.di_recording.load(Ordering::Acquire)
    }

    pub fn clear_di_recording_queue(&self) {
        let mut g = self.di_rec_cons.lock();
        while g.0.pop().is_ok() {}
        while g.1.pop().is_ok() {}
    }

    pub fn drain_di_recording_into(&self, dst_l: &mut Vec<f32>, dst_r: &mut Vec<f32>, max_samples: usize) {
        let mut g = self.di_rec_cons.lock();
        while dst_l.len() < max_samples {
            match (g.0.pop(), g.1.pop()) {
                (Ok(l), Ok(r)) => {
                    dst_l.push(l);
                    dst_r.push(r);
                }
                _ => break,
            }
        }
    }

    pub fn latency_ms(&self) -> f32 {
        let sr = self.sample_rate() as f32;
        let bs = self.buffer_size() as f32;
        if sr > 0.0 {
            // Round-trip estimate: input buffer + output buffer
            (bs * 2.0 / sr) * 1000.0
        } else {
            0.0
        }
    }
}

/// Owns active CoreAudio/cpal input & output streams on a dedicated OS thread (keeps AudioEngine Send + Sync).
pub struct AudioEngine {
    stop_tx: Option<std::sync::mpsc::Sender<()>>,
    pub handle: Arc<AudioEngineHandle>,
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl AudioEngine {
    pub fn list_devices() -> AudioDevices {
        let host = cpal::default_host();
        let default_in = host.default_input_device().and_then(|d| d.name().ok());
        let default_out = host.default_output_device().and_then(|d| d.name().ok());

        let inputs = host
            .input_devices()
            .map(|iter| {
                iter.filter_map(|dev| {
                    let name = dev.name().ok()?;
                    let channels = dev.default_input_config().map(|c| c.channels()).unwrap_or(1);
                    Some(AudioDeviceInfo {
                        is_default: default_in.as_deref() == Some(name.as_str()),
                        name,
                        channels,
                        supported_sample_rates: vec![44100, 48000, 88200, 96000],
                    })
                })
                .collect()
            })
            .unwrap_or_default();

        let outputs = host
            .output_devices()
            .map(|iter| {
                iter.filter_map(|dev| {
                    let name = dev.name().ok()?;
                    let channels = dev.default_output_config().map(|c| c.channels()).unwrap_or(2);
                    Some(AudioDeviceInfo {
                        is_default: default_out.as_deref() == Some(name.as_str()),
                        name,
                        channels,
                        supported_sample_rates: vec![44100, 48000, 88200, 96000],
                    })
                })
                .collect()
            })
            .unwrap_or_default();

        AudioDevices { inputs, outputs }
    }

    pub fn start(cfg: AudioStreamConfig) -> Result<Self> {
        // Never silently open macOS default audio devices (avoids hijacking Bluetooth headsets).
        if cfg.output_device.is_none() && cfg.input_device.is_none() {
            info!("Audio engine in standby (no audio interface selected yet)");
            return Ok(Self::dummy_with_config(cfg.sample_rate, cfg.buffer_size));
        }

        let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<Arc<AudioEngineHandle>>>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

        std::thread::Builder::new()
            .name("rigbuilder-audio-host".into())
            .spawn(move || {
                match start_streams_on_current_thread(cfg) {
                    Ok((handle, _in_s, _out_s)) => {
                        let _ = init_tx.send(Ok(handle));
                        // Hold !Send cpal::Stream instances alive on this thread until dropped.
                        let _ = stop_rx.recv();
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                    }
                }
            })?;

        let handle = match init_rx.recv_timeout(std::time::Duration::from_secs(6)) {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => return Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = stop_tx.send(());
                return Err(anyhow!(
                    "Timed out opening CoreAudio device (audio daemon did not respond within 6s)"
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(anyhow!("Audio host thread terminated unexpectedly"));
            }
        };

        Ok(Self {
            stop_tx: Some(stop_tx),
            handle,
        })
    }

    /// Standby engine with no open CoreAudio streams.
    pub fn dummy() -> Self {
        Self::dummy_with_config(48000, 128)
    }

    pub fn dummy_with_config(sample_rate: u32, buffer_size: u32) -> Self {
        let (cmd_tx, _cmd_rx) = RingBuffer::<DspCommand>::new(256);
        let (_rp_l, rc_l) = RingBuffer::<f32>::new(64);
        let (_rp_r, rc_r) = RingBuffer::<f32>::new(64);
        let handle = Arc::new(AudioEngineHandle {
            cmd_tx: Mutex::new(cmd_tx),
            telemetry: Arc::new(SharedTelemetry::default()),
            sample_rate: AtomicU32::new(sample_rate),
            buffer_size: AtomicU32::new(buffer_size),
            running: AtomicBool::new(false),
            test_tone: AtomicBool::new(false),
            test_style: AtomicU8::new(TestGuitarStyle::Rock.to_u8()),
            custom_wav: Mutex::new(None),
            custom_wav_gen: AtomicU64::new(0),
            di_recording: AtomicBool::new(false),
            di_rec_cons: Mutex::new((rc_l, rc_r)),
        });
        Self {
            stop_tx: None,
            handle,
        }
    }
}

fn start_streams_on_current_thread(
    cfg: AudioStreamConfig,
) -> Result<(Arc<AudioEngineHandle>, Option<Stream>, Stream)> {
    let host = cpal::default_host();

    let out_name = cfg
        .output_device
        .as_deref()
        .ok_or_else(|| anyhow!("No audio output device selected"))?;

    // Match by device name via `host.devices()` FIRST without calling `output_devices()` /
    // `input_devices()`, because cpal's filtered iterators probe *every* CoreAudio device
    // (including idle Bluetooth headsets) with `AudioDeviceCreateIOProcID`, which can hang
    // startup for 30+ seconds on macOS.
    let (out_dev, out_default) = host
        .devices()?
        .filter(|d| d.name().ok().as_deref() == Some(out_name))
        .find_map(|d| d.default_output_config().ok().map(|cfg| (d, cfg)))
        .ok_or_else(|| anyhow!("Audio output device '{}' not found", out_name))?;

    let in_dev = match cfg.input_device.as_deref() {
        Some(name) if !name.is_empty() => {
            // If input & output share the same device name, try reusing `out_dev` first
            // to avoid creating an extra AUHAL probe when it already supports input.
            let found = if name == out_name && out_dev.default_input_config().is_ok() {
                Some(out_dev.clone())
            } else {
                host.devices().ok().and_then(|it| {
                    it.filter(|d| d.name().ok().as_deref() == Some(name))
                        .find(|d| d.default_input_config().is_ok())
                })
            };
            if found.is_none() {
                warn!("Requested input device '{}' not found; running output-only", name);
            }
            found
        }
        _ => None,
    };

    let out_channels = out_default.channels().max(1);
    let buffer_size = cfg.buffer_size.clamp(32, 1024);

    // Pick a sample rate supported by the output device (and preferably also by the input device).
    let sample_rate = choose_common_sample_rate(in_dev.as_ref(), &out_dev, cfg.sample_rate)
        .unwrap_or_else(|| choose_sample_rate(&out_dev, cfg.sample_rate).unwrap_or(out_default.sample_rate().0));

    let (cmd_tx, cmd_rx) = RingBuffer::<DspCommand>::new(256);
    let (di_rec_prod_l, di_rec_cons_l) = RingBuffer::<f32>::new(32768);
    let (di_rec_prod_r, di_rec_cons_r) = RingBuffer::<f32>::new(32768);
    let telemetry = Arc::new(SharedTelemetry::default());
    let handle = Arc::new(AudioEngineHandle {
        cmd_tx: Mutex::new(cmd_tx),
        telemetry: telemetry.clone(),
        sample_rate: AtomicU32::new(sample_rate),
        buffer_size: AtomicU32::new(buffer_size),
        running: AtomicBool::new(false),
        test_tone: AtomicBool::new(false),
        test_style: AtomicU8::new(TestGuitarStyle::Rock.to_u8()),
        custom_wav: Mutex::new(None),
        custom_wav_gen: AtomicU64::new(0),
        di_recording: AtomicBool::new(false),
        di_rec_cons: Mutex::new((di_rec_cons_l, di_rec_cons_r)),
    });

    let ring_cap = (buffer_size as usize * 16).max(8192);
    let (in_prod_l, in_cons_l) = RingBuffer::<f32>::new(ring_cap);
    let (in_prod_r, in_cons_r) = RingBuffer::<f32>::new(ring_cap);
    let in_chunk_frames = Arc::new(AtomicUsize::new(buffer_size as usize));

    let in_stream = if let Some(dev) = in_dev {
        open_best_input_stream(
            &dev,
            sample_rate,
            buffer_size,
            cfg.input_channel,
            in_prod_l,
            in_prod_r,
            in_chunk_frames.clone(),
        )
    } else {
        None
    };

    let max_block = (buffer_size as usize).max(2048);
    let graph = DspGraph::new(sample_rate as f32, max_block, cmd_rx, telemetry.clone());
    let buf_in_l = vec![0.0_f32; max_block];
    let buf_in_r = vec![0.0_f32; max_block];
    let buf_out_l = vec![0.0_f32; max_block];
    let buf_out_r = vec![0.0_f32; max_block];
    let out_ch = out_channels as usize;
    let handle_cb = handle.clone();
    let sr_f = sample_rate as f32;
    let test_guitar = TestGuitarSynth::new(sr_f);

    let out_candidates = [
        StreamConfig {
            channels: out_channels,
            sample_rate: SampleRate(sample_rate),
            buffer_size: BufferSize::Fixed(buffer_size),
        },
        StreamConfig {
            channels: out_channels,
            sample_rate: SampleRate(sample_rate),
            buffer_size: BufferSize::Default,
        },
    ];

    let mut out_stream_opt = None;
    let mut last_out_err = None;
    let mut shared_state = Some((
        graph,
        test_guitar,
        None::<Arc<CustomWavClip>>,
        0u64,
        0.0_f32,
        0.0_f32,
        false, // seen_input: true once input stream has produced at least one sample
        buf_in_l,
        buf_in_r,
        buf_out_l,
        buf_out_r,
        in_cons_l,
        in_cons_r,
        di_rec_prod_l,
        di_rec_prod_r,
    ));

    for out_stream_cfg in out_candidates {
        let Some((mut g, mut tg, mut cached_wav, mut cached_wav_gen, mut last_in_l, mut last_in_r, mut seen_input, mut il, mut ir, mut ol, mut or_, mut cl, mut cr, mut rec_pl, mut rec_pr)) = shared_state.take() else {
            break;
        };
        let h_cb = handle_cb.clone();
        let in_chunk_cb = in_chunk_frames.clone();
        // Wrap state in Option inside a Mutex? No, build_output_stream only consumes closure if Ok —
        // on Err we only retry if Fixed failed, so check supported buffer size first or recreate fallback cleanly.
        let supports_fixed = out_stream_cfg.buffer_size == BufferSize::Default
            || device_supports_output_config(&out_dev, &out_stream_cfg);
        if !supports_fixed {
            shared_state = Some((g, tg, cached_wav, cached_wav_gen, last_in_l, last_in_r, seen_input, il, ir, ol, or_, cl, cr, rec_pl, rec_pr));
            continue;
        }
        match out_dev.build_output_stream(
            &out_stream_cfg,
            move |data: &mut [f32], _| {
                let frames = (data.len() / out_ch).min(max_block);
                let test_on = h_cb.test_tone_enabled();

                if test_on {
                    let style = h_cb.test_style();
                    if style == TestGuitarStyle::CustomWav {
                        let gen_now = h_cb.custom_wav_gen();
                        if gen_now != cached_wav_gen {
                            if let Some(next_clip) = h_cb.try_get_custom_wav() {
                                cached_wav = next_clip;
                                cached_wav_gen = gen_now;
                                tg.reset_wav_pos();
                            }
                        }
                        if let Some(ref clip) = cached_wav {
                            tg.render_wav(clip, &mut il[..frames], &mut ir[..frames]);
                        } else {
                            il[..frames].fill(0.0);
                            ir[..frames].fill(0.0);
                        }
                    } else {
                        tg.render(style, &mut il[..frames], &mut ir[..frames]);
                    }
                    // Keep a full 2-block cushion queued in the live input ring so stopping
                    // a DI loop transitions back to live guitar without an immediate underrun.
                    let keep_queued = frames * 2;
                    while cl.slots() > keep_queued { let _ = cl.pop(); }
                    while cr.slots() > keep_queued { let _ = cr.pop(); }
                } else {
                    tg.mark_stopped();
                    // Adapt ring-buffer high-water mark to actual input callback chunk size so
                    // input/output buffer size mismatches never discard valid audio frames.
                    let in_chunk = in_chunk_cb.load(Ordering::Relaxed).max(frames);
                    let target_queued = (frames * 2).max(in_chunk);
                    let high_water = target_queued + (frames * 4).max(in_chunk);
                    if cl.slots() > high_water {
                        while cl.slots() > target_queued { let _ = cl.pop(); }
                    }
                    if cr.slots() > high_water {
                        while cr.slots() > target_queued { let _ = cr.pop(); }
                    }

                    // Jitter-buffer recovery: if live input is active and a whole block isn't ready yet,
                    // hold smooth exponential decay for this one callback instead of popping partial data,
                    // allowing the ring buffer to immediately rebuild a 1-block cushion on the next tick.
                    if seen_input && (cl.slots() < frames || cr.slots() < frames) {
                        h_cb.telemetry.record_ring_underrun();
                        for i in 0..frames {
                            last_in_l *= 0.985;
                            last_in_r *= 0.985;
                            il[i] = last_in_l;
                            ir[i] = last_in_r;
                        }
                    } else {
                        for i in 0..frames {
                            match cl.pop() {
                                Ok(s) => { seen_input = true; last_in_l = s; il[i] = s; }
                                Err(_) => { last_in_l *= 0.985; il[i] = last_in_l; }
                            }
                            match cr.pop() {
                                Ok(s) => { last_in_r = s; ir[i] = s; }
                                Err(_) => { last_in_r *= 0.985; ir[i] = last_in_r; }
                            }
                        }
                    }

                    // Lock-free dry DI tap before DSP graph (while you monitor live through your rig!)
                    if h_cb.is_di_recording() {
                        for i in 0..frames {
                            let _ = rec_pl.push(il[i]);
                            let _ = rec_pr.push(ir[i]);
                        }
                    }
                }

                g.process(&il[..frames], &ir[..frames], &mut ol[..frames], &mut or_[..frames]);

                for (i, frame) in data.chunks_exact_mut(out_ch).take(frames).enumerate() {
                    frame[0] = ol[i];
                    if out_ch > 1 {
                        frame[1] = or_[i];
                        for extra in &mut frame[2..] {
                            *extra = 0.0;
                        }
                    }
                }
            },
            move |err| {
                error!("Audio output stream error: {}", err);
            },
            None,
        ) {
            Ok(s) => {
                out_stream_opt = Some(s);
                break;
            }
            Err(e) => {
                last_out_err = Some(e);
                break;
            }
        }
    }

    let out_stream = out_stream_opt
        .ok_or_else(|| last_out_err.map(anyhow::Error::from).unwrap_or_else(|| anyhow!("Failed to open audio output stream")))?;

    out_stream.play()?;
    handle.running.store(true, Ordering::Relaxed);
    info!(
        "Audio output started: {} ({} ch @ {} Hz, {} frames, ~{:.1} ms RT)",
        out_dev.name().unwrap_or_default(),
        out_channels,
        sample_rate,
        buffer_size,
        handle.latency_ms()
    );

    Ok((handle, in_stream, out_stream))
}

fn open_best_input_stream(
    dev: &cpal::Device,
    desired_sr: u32,
    desired_bs: u32,
    input_channel: usize,
    prod_l: Producer<f32>,
    prod_r: Producer<f32>,
    in_chunk_frames: Arc<AtomicUsize>,
) -> Option<Stream> {
    let dev_name = dev.name().unwrap_or_else(|_| "Unknown Input".into());
    let default_cfg = match dev.default_input_config() {
        Ok(c) => c,
        Err(e) => {
            warn!("Input device '{}' default_input_config failed: {}", dev_name, e);
            return None;
        }
    };

    let sample_format = default_cfg.sample_format();
    let in_channels = default_cfg.channels().max(1);
    let ch_l = input_channel.min(in_channels as usize - 1);
    let ch_r = (ch_l + 1).min(in_channels as usize - 1);

    // Inspect supported input configs so we pick a configuration the CoreAudio device actually accepts.
    let supported: Vec<cpal::SupportedStreamConfigRange> = dev
        .supported_input_configs()
        .map(|it| it.collect())
        .unwrap_or_default();

    let pick_for = |target_sr: u32, fixed_bs: bool| -> Option<StreamConfig> {
        let matched = supported.iter().find(|r| {
            r.channels() == in_channels
                && r.sample_format() == sample_format
                && r.min_sample_rate().0 <= target_sr
                && target_sr <= r.max_sample_rate().0
        });
        let range = matched?;
        let bs = if fixed_bs {
            match range.buffer_size() {
                cpal::SupportedBufferSize::Range { min, max } if desired_bs >= *min && desired_bs <= *max => {
                    BufferSize::Fixed(desired_bs)
                }
                _ => return None,
            }
        } else {
            BufferSize::Default
        };
        Some(StreamConfig {
            channels: in_channels,
            sample_rate: SampleRate(target_sr),
            buffer_size: bs,
        })
    };

    let chosen_cfg = pick_for(desired_sr, true)
        .or_else(|| pick_for(desired_sr, false))
        .or_else(|| pick_for(default_cfg.sample_rate().0, true))
        .or_else(|| pick_for(default_cfg.sample_rate().0, false))
        .unwrap_or_else(|| {
            let mut c: StreamConfig = default_cfg.clone().into();
            c.buffer_size = BufferSize::Default;
            c
        });

    info!(
        "Opening input stream '{}': {} ch @ {} Hz ({:?}, {:?})",
        dev_name, chosen_cfg.channels, chosen_cfg.sample_rate.0, sample_format, chosen_cfg.buffer_size
    );

    let in_ch = chosen_cfg.channels as usize;
    let build_res = match sample_format {
        SampleFormat::F32 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[f32], _| {
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l]);
                        let _ = pr.push(frame[ch_r]);
                    }
                },
                |err| error!("Audio input stream error: {}", err),
                None,
            )
        }
        SampleFormat::I16 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[i16], _| {
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l].to_sample::<f32>());
                        let _ = pr.push(frame[ch_r].to_sample::<f32>());
                    }
                },
                |err| error!("Audio input stream error: {}", err),
                None,
            )
        }
        SampleFormat::U16 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[u16], _| {
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l].to_sample::<f32>());
                        let _ = pr.push(frame[ch_r].to_sample::<f32>());
                    }
                },
                |err| error!("Audio input stream error: {}", err),
                None,
            )
        }
        SampleFormat::I32 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[i32], _| {
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l].to_sample::<f32>());
                        let _ = pr.push(frame[ch_r].to_sample::<f32>());
                    }
                },
                |err| error!("Audio input stream error: {}", err),
                None,
            )
        }
        other => {
            warn!("Unsupported input sample format {:?} on '{}'", other, dev_name);
            return None;
        }
    };

    match build_res {
        Ok(stream) => match stream.play() {
            Ok(()) => {
                info!(
                    "Audio input started: {} ({} ch @ {} Hz, {:?})",
                    dev_name, chosen_cfg.channels, chosen_cfg.sample_rate.0, chosen_cfg.buffer_size
                );
                Some(stream)
            }
            Err(e) => {
                warn!("Failed to start input stream '{}': {}", dev_name, e);
                None
            }
        },
        Err(e) => {
            warn!("Could not open input stream '{}' ({:?}): {}", dev_name, chosen_cfg, e);
            None
        }
    }
}

fn device_supports_output_config(dev: &cpal::Device, cfg: &StreamConfig) -> bool {
    let Ok(ranges) = dev.supported_output_configs() else {
        return true;
    };
    for r in ranges {
        if r.channels() == cfg.channels
            && r.min_sample_rate().0 <= cfg.sample_rate.0
            && cfg.sample_rate.0 <= r.max_sample_rate().0
        {
            return match (cfg.buffer_size, r.buffer_size()) {
                (BufferSize::Default, _) => true,
                (BufferSize::Fixed(bs), cpal::SupportedBufferSize::Range { min, max }) => {
                    bs >= *min && bs <= *max
                }
                _ => false,
            };
        }
    }
    false
}

fn choose_common_sample_rate(
    in_dev: Option<&cpal::Device>,
    out_dev: &cpal::Device,
    desired: u32,
) -> Option<u32> {
    let in_d = in_dev?;
    let in_rates = collect_sample_rates(in_d.supported_input_configs().ok());
    let out_rates = collect_sample_rates(out_dev.supported_output_configs().ok());
    if in_rates.contains(&desired) && out_rates.contains(&desired) {
        return Some(desired);
    }
    for cand in [48000, 44100, 96000, 88200] {
        if in_rates.contains(&cand) && out_rates.contains(&cand) {
            return Some(cand);
        }
    }
    None
}

fn collect_sample_rates(
    configs: Option<impl Iterator<Item = cpal::SupportedStreamConfigRange>>,
) -> Vec<u32> {
    let candidates = [44100, 48000, 88200, 96000];
    let Some(iter) = configs else { return vec![48000]; };
    let ranges: Vec<_> = iter.collect();
    let mut out = Vec::new();
    for r in candidates {
        if ranges.iter().any(|c| c.min_sample_rate().0 <= r && r <= c.max_sample_rate().0) {
            out.push(r);
        }
    }
    if out.is_empty() {
        out.push(48000);
    }
    out
}

fn choose_sample_rate(dev: &cpal::Device, desired: u32) -> Option<u32> {
    let ranges = dev.supported_output_configs().ok()?;
    for c in ranges {
        if c.min_sample_rate().0 <= desired && desired <= c.max_sample_rate().0 {
            return Some(desired);
        }
    }
    None
}
