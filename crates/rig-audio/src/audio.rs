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

fn default_periods() -> u32 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStreamConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub input_channel: usize,
    pub sample_rate: u32,
    pub buffer_size: u32,
    #[serde(default = "default_periods")]
    pub periods: u32,
}

impl Default for AudioStreamConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            input_channel: 0,
            sample_rate: 48000,
            buffer_size: 128,
            periods: 2,
        }
    }
}

/// Handle used by the control thread to send lock-free DSP commands and read telemetry.
pub struct AudioEngineHandle {
    cmd_tx: Mutex<Producer<DspCommand>>,
    pub telemetry: Arc<SharedTelemetry>,
    sample_rate: AtomicU32,
    buffer_size: AtomicU32,
    periods: AtomicU32,
    running: AtomicBool,
    faulted: AtomicBool,
    test_tone: AtomicBool,
    test_style: AtomicU8,
    custom_wav: Mutex<Option<Arc<CustomWavClip>>>,
    custom_wav_gen: AtomicU64,
    di_recording: AtomicBool,
    di_rec_cons: Mutex<(Consumer<f32>, Consumer<f32>)>,
}

impl AudioEngineHandle {
    #[cfg(target_os = "linux")]
    pub(crate) fn new_with(
        cmd_tx: Producer<DspCommand>,
        telemetry: Arc<SharedTelemetry>,
        sample_rate: u32,
        buffer_size: u32,
        periods: u32,
        running: bool,
        di_rec_cons: (Consumer<f32>, Consumer<f32>),
    ) -> Self {
        Self {
            cmd_tx: Mutex::new(cmd_tx),
            telemetry,
            sample_rate: AtomicU32::new(sample_rate),
            buffer_size: AtomicU32::new(buffer_size),
            periods: AtomicU32::new(periods.max(2)),
            running: AtomicBool::new(running),
            faulted: AtomicBool::new(false),
            test_tone: AtomicBool::new(false),
            test_style: AtomicU8::new(TestGuitarStyle::Rock.to_u8()),
            custom_wav: Mutex::new(None),
            custom_wav_gen: AtomicU64::new(0),
            di_recording: AtomicBool::new(false),
            di_rec_cons: Mutex::new(di_rec_cons),
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_stopped(&self) {
        self.running.store(false, Ordering::Relaxed);
    }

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

    pub fn periods(&self) -> u32 {
        self.periods.load(Ordering::Relaxed).max(2)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn is_faulted(&self) -> bool {
        self.faulted.load(Ordering::Acquire)
    }

    pub fn mark_faulted(&self) {
        self.faulted.store(true, Ordering::Release);
        self.running.store(false, Ordering::Relaxed);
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
        let p = self.periods() as f32;
        if sr > 0.0 {
            // Round-trip estimate: buffer_size * periods
            (bs * p / sr) * 1000.0
        } else {
            0.0
        }
    }
}

/// Owns active CoreAudio/cpal/Direct-ALSA streams on a dedicated OS thread (keeps AudioEngine Send + Sync).
pub struct AudioEngine {
    stop_tx: Option<std::sync::mpsc::Sender<()>>,
    stop_flag: Option<Arc<AtomicBool>>,
    join_handle: Option<std::thread::JoinHandle<()>>,
    pub handle: Arc<AudioEngineHandle>,
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

impl AudioEngine {
    pub fn list_devices() -> AudioDevices {
        let host = cpal::default_host();

        #[cfg(target_os = "linux")]
        {
            // 1. Enumerate Direct-ALSA hardware devices cleanly from `/proc/asound` (zero probing!).
            //    These use RigBuilder's single-thread synchronous full-duplex ALSA backend (2x128 = 5.3 ms)
            //    bypassing PipeWire's ALSA compatibility shim for PiPedal-grade zero-glitch stability.
            let (mut inputs, mut outputs) = crate::alsa_duplex::enumerate_direct_alsa_devices();
            let has_direct_in = !inputs.is_empty();
            let has_direct_out = !outputs.is_empty();

            // 2. Also offer PipeWire / default shared-audio options as fallback via cpal.
            let mut cpal_inputs: Vec<AudioDeviceInfo> = Vec::new();
            let mut cpal_outputs: Vec<AudioDeviceInfo> = Vec::new();
            if let Ok(devs) = host.devices() {
                for dev in devs {
                    let Ok(name) = dev.name() else { continue };
                    if linux_device_priority(&name).is_none() {
                        continue;
                    }
                    let is_def = name == "pipewire" || name == "default";
                    if let Ok(cfg) = dev.default_input_config() {
                        cpal_inputs.push(AudioDeviceInfo {
                            is_default: is_def && !has_direct_in,
                            name: name.clone(),
                            channels: cfg.channels(),
                            supported_sample_rates: vec![44100, 48000, 88200, 96000],
                        });
                    }
                    if let Ok(cfg) = dev.default_output_config() {
                        cpal_outputs.push(AudioDeviceInfo {
                            is_default: is_def && !has_direct_out,
                            name,
                            channels: cfg.channels(),
                            supported_sample_rates: vec![44100, 48000, 88200, 96000],
                        });
                    }
                }
            }
            filter_and_sort_linux_devices(&mut cpal_inputs);
            filter_and_sort_linux_devices(&mut cpal_outputs);
            inputs.extend(cpal_inputs);
            outputs.extend(cpal_outputs);
            return AudioDevices { inputs, outputs };
        }

        #[cfg(not(target_os = "linux"))]
        {
            let default_in = host.default_input_device().and_then(|d| d.name().ok());
            let default_out = host.default_output_device().and_then(|d| d.name().ok());

            let inputs: Vec<AudioDeviceInfo> = host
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

            let outputs: Vec<AudioDeviceInfo> = host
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
    }

    pub fn start(cfg: AudioStreamConfig) -> Result<Self> {
        // Never silently open macOS default audio devices (avoids hijacking Bluetooth headsets).
        if cfg.output_device.is_none() && cfg.input_device.is_none() {
            info!("Audio engine in standby (no audio interface selected yet)");
            return Ok(Self::dummy_with_config(cfg.sample_rate, cfg.buffer_size));
        }

        // On Linux, route `Direct ALSA: ... [hw:...]` (or raw `hw:...`) through the native
        // single-thread synchronous full-duplex ALSA backend (bypassing PipeWire & cpal).
        #[cfg(target_os = "linux")]
        if let Some(out_name) = cfg.output_device.as_deref() {
            if let Some((out_pcm, out_card_idx)) = crate::alsa_duplex::extract_direct_alsa_pcm(out_name) {
                let in_pcm_opt = cfg
                    .input_device
                    .as_deref()
                    .and_then(crate::alsa_duplex::extract_direct_alsa_pcm);
                let (handle, stop_flag, join_handle) =
                    crate::alsa_duplex::start_alsa_duplex(cfg, out_pcm, out_card_idx, in_pcm_opt)?;
                return Ok(Self {
                    stop_tx: None,
                    stop_flag: Some(stop_flag),
                    join_handle: Some(join_handle),
                    handle,
                });
            }
        }

        let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<Arc<AudioEngineHandle>>>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

        std::thread::Builder::new()
            .name("rigbuilder-audio-host".into())
            .spawn(move || {
                match start_streams_on_current_thread(cfg) {
                    Ok((handle, _in_s, _out_s)) => {
                        let handle_watch = handle.clone();
                        let _ = init_tx.send(Ok(handle));
                        // Hold !Send cpal::Stream instances alive until stopped or faulted
                        // (e.g. Linux ALSA/PipeWire POLLERR after device reset/suspend).
                        loop {
                            match stop_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                    if handle_watch.is_faulted() {
                                        warn!("Audio host thread detected stream fault; releasing audio streams for recovery");
                                        handle_watch.running.store(false, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                        }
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
            stop_flag: None,
            join_handle: None,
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
            periods: AtomicU32::new(2),
            running: AtomicBool::new(false),
            faulted: AtomicBool::new(false),
            test_tone: AtomicBool::new(false),
            test_style: AtomicU8::new(TestGuitarStyle::Rock.to_u8()),
            custom_wav: Mutex::new(None),
            custom_wav_gen: AtomicU64::new(0),
            di_recording: AtomicBool::new(false),
            di_rec_cons: Mutex::new((rc_l, rc_r)),
        });
        Self {
            stop_tx: None,
            stop_flag: None,
            join_handle: None,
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
        periods: AtomicU32::new(2),
        running: AtomicBool::new(false),
        faulted: AtomicBool::new(false),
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
            handle.clone(),
        )
    } else {
        None
    };

    let out_sample_format = out_default.sample_format();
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
    let mut shared_state = Some(OutputCallbackState {
        graph,
        test_guitar,
        cached_wav: None,
        cached_wav_gen: 0,
        last_in_l: 0.0,
        last_in_r: 0.0,
        seen_input: false,
        rt_promoted: false,
        max_block,
        il: buf_in_l,
        ir: buf_in_r,
        ol: buf_out_l,
        or_: buf_out_r,
        cl: in_cons_l,
        cr: in_cons_r,
        rec_pl: di_rec_prod_l,
        rec_pr: di_rec_prod_r,
        h_cb: handle_cb,
        in_chunk_cb: in_chunk_frames,
    });

    for out_stream_cfg in out_candidates {
        let Some(state) = shared_state.take() else {
            break;
        };
        let supports_fixed = out_stream_cfg.buffer_size == BufferSize::Default
            || device_supports_output_config(&out_dev, &out_stream_cfg, out_sample_format);
        if !supports_fixed {
            shared_state = Some(state);
            continue;
        }
        let build_res = match out_sample_format {
            SampleFormat::F32 => build_typed_output_stream::<f32>(&out_dev, &out_stream_cfg, out_ch, state),
            SampleFormat::I32 => build_typed_output_stream::<i32>(&out_dev, &out_stream_cfg, out_ch, state),
            SampleFormat::I16 => build_typed_output_stream::<i16>(&out_dev, &out_stream_cfg, out_ch, state),
            other => {
                warn!(
                    "Uncommon output sample format {:?} on '{}'; falling back to f32",
                    other, out_name
                );
                build_typed_output_stream::<f32>(&out_dev, &out_stream_cfg, out_ch, state)
            }
        };
        match build_res {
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
        "Audio output started: {} ({} ch @ {} Hz, {:?}, {} frames, ~{:.1} ms RT)",
        out_dev.name().unwrap_or_default(),
        out_channels,
        sample_rate,
        out_sample_format,
        buffer_size,
        handle.latency_ms()
    );

    Ok((handle, in_stream, out_stream))
}

struct OutputCallbackState {
    graph: DspGraph,
    test_guitar: TestGuitarSynth,
    cached_wav: Option<Arc<CustomWavClip>>,
    cached_wav_gen: u64,
    last_in_l: f32,
    last_in_r: f32,
    seen_input: bool,
    rt_promoted: bool,
    max_block: usize,
    il: Vec<f32>,
    ir: Vec<f32>,
    ol: Vec<f32>,
    or_: Vec<f32>,
    cl: Consumer<f32>,
    cr: Consumer<f32>,
    rec_pl: Producer<f32>,
    rec_pr: Producer<f32>,
    h_cb: Arc<AudioEngineHandle>,
    in_chunk_cb: Arc<AtomicUsize>,
}

impl OutputCallbackState {
    #[inline]
    fn ensure_rt_promoted(&mut self) {
        if !self.rt_promoted {
            self.rt_promoted = true;
            lock_audio_memory();
            promote_audio_thread_rt("output", 75);
        }
    }

    fn render_frames(&mut self, frames: usize) -> (&[f32], &[f32]) {
        let test_on = self.h_cb.test_tone_enabled();

        if test_on {
            let style = self.h_cb.test_style();
            if style == TestGuitarStyle::CustomWav {
                let gen_now = self.h_cb.custom_wav_gen();
                if gen_now != self.cached_wav_gen {
                    if let Some(next_clip) = self.h_cb.try_get_custom_wav() {
                        self.cached_wav = next_clip;
                        self.cached_wav_gen = gen_now;
                        self.test_guitar.reset_wav_pos();
                    }
                }
                if let Some(ref clip) = self.cached_wav {
                    self.test_guitar
                        .render_wav(clip, &mut self.il[..frames], &mut self.ir[..frames]);
                } else {
                    self.il[..frames].fill(0.0);
                    self.ir[..frames].fill(0.0);
                }
            } else {
                self.test_guitar
                    .render(style, &mut self.il[..frames], &mut self.ir[..frames]);
            }
            // Keep a full 2-block cushion queued in the live input ring so stopping
            // a DI loop transitions back to live guitar without an immediate underrun.
            let keep_queued = frames * 2;
            while self.cl.slots() > keep_queued {
                let _ = self.cl.pop();
            }
            while self.cr.slots() > keep_queued {
                let _ = self.cr.pop();
            }
        } else {
            self.test_guitar.mark_stopped();
            // Adapt ring-buffer high-water mark to actual input callback chunk size so
            // input/output buffer size mismatches never discard valid audio frames.
            let in_chunk = self.in_chunk_cb.load(Ordering::Relaxed).max(frames);
            let target_queued = (frames * 2).max(in_chunk);
            let high_water = target_queued + (frames * 4).max(in_chunk);
            if self.cl.slots() > high_water {
                while self.cl.slots() > target_queued {
                    let _ = self.cl.pop();
                }
            }
            if self.cr.slots() > high_water {
                while self.cr.slots() > target_queued {
                    let _ = self.cr.pop();
                }
            }

            // Jitter-buffer recovery: if live input is active and a whole block isn't ready yet,
            // hold smooth exponential decay for this one callback instead of popping partial data,
            // allowing the ring buffer to immediately rebuild a 1-block cushion on the next tick.
            if self.seen_input && (self.cl.slots() < frames || self.cr.slots() < frames) {
                self.h_cb.telemetry.record_ring_underrun();
                for i in 0..frames {
                    self.last_in_l *= 0.985;
                    self.last_in_r *= 0.985;
                    self.il[i] = self.last_in_l;
                    self.ir[i] = self.last_in_r;
                }
            } else {
                for i in 0..frames {
                    match self.cl.pop() {
                        Ok(s) => {
                            self.seen_input = true;
                            self.last_in_l = s;
                            self.il[i] = s;
                        }
                        Err(_) => {
                            self.last_in_l *= 0.985;
                            self.il[i] = self.last_in_l;
                        }
                    }
                    match self.cr.pop() {
                        Ok(s) => {
                            self.last_in_r = s;
                            self.ir[i] = s;
                        }
                        Err(_) => {
                            self.last_in_r *= 0.985;
                            self.ir[i] = self.last_in_r;
                        }
                    }
                }
            }

            // Lock-free dry DI tap before DSP graph (while you monitor live through your rig!)
            if self.h_cb.is_di_recording() {
                for i in 0..frames {
                    let _ = self.rec_pl.push(self.il[i]);
                    let _ = self.rec_pr.push(self.ir[i]);
                }
            }
        }

        self.graph.process(
            &self.il[..frames],
            &self.ir[..frames],
            &mut self.ol[..frames],
            &mut self.or_[..frames],
        );

        (&self.ol[..frames], &self.or_[..frames])
    }
}

fn build_typed_output_stream<T>(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    out_ch: usize,
    mut state: OutputCallbackState,
) -> std::result::Result<Stream, cpal::BuildStreamError>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let err_handle = state.h_cb.clone();
    dev.build_output_stream(
        cfg,
        move |data: &mut [T], _| {
            state.ensure_rt_promoted();
            let frames = (data.len() / out_ch).min(state.max_block);
            let (ol, or_) = state.render_frames(frames);
            let zero = T::EQUILIBRIUM;
            for (i, frame) in data.chunks_exact_mut(out_ch).take(frames).enumerate() {
                let l = if ol[i].is_finite() { ol[i].clamp(-1.0, 1.0) } else { 0.0 };
                frame[0] = T::from_sample(l);
                if out_ch > 1 {
                    let r = if or_[i].is_finite() { or_[i].clamp(-1.0, 1.0) } else { 0.0 };
                    frame[1] = T::from_sample(r);
                    for extra in &mut frame[2..] {
                        *extra = zero;
                    }
                }
            }
        },
        make_stream_error_handler("output", err_handle),
        None,
    )
}

fn open_best_input_stream(
    dev: &cpal::Device,
    desired_sr: u32,
    desired_bs: u32,
    input_channel: usize,
    prod_l: Producer<f32>,
    prod_r: Producer<f32>,
    in_chunk_frames: Arc<AtomicUsize>,
    handle: Arc<AudioEngineHandle>,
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
            let mut rt_promoted = false;
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[f32], _| {
                    if !rt_promoted {
                        rt_promoted = true;
                        promote_audio_thread_rt("input", 75);
                    }
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l]);
                        let _ = pr.push(frame[ch_r]);
                    }
                },
                make_stream_error_handler("input", handle.clone()),
                None,
            )
        }
        SampleFormat::I16 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            let mut rt_promoted = false;
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[i16], _| {
                    if !rt_promoted {
                        rt_promoted = true;
                        promote_audio_thread_rt("input", 75);
                    }
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l].to_sample::<f32>());
                        let _ = pr.push(frame[ch_r].to_sample::<f32>());
                    }
                },
                make_stream_error_handler("input", handle.clone()),
                None,
            )
        }
        SampleFormat::U16 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            let mut rt_promoted = false;
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[u16], _| {
                    if !rt_promoted {
                        rt_promoted = true;
                        promote_audio_thread_rt("input", 75);
                    }
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l].to_sample::<f32>());
                        let _ = pr.push(frame[ch_r].to_sample::<f32>());
                    }
                },
                make_stream_error_handler("input", handle.clone()),
                None,
            )
        }
        SampleFormat::I32 => {
            let mut pl = prod_l;
            let mut pr = prod_r;
            let chunk_ref = in_chunk_frames.clone();
            let mut rt_promoted = false;
            dev.build_input_stream(
                &chosen_cfg,
                move |data: &[i32], _| {
                    if !rt_promoted {
                        rt_promoted = true;
                        promote_audio_thread_rt("input", 75);
                    }
                    let n = data.len() / in_ch;
                    if n > 0 { chunk_ref.store(n, Ordering::Relaxed); }
                    for frame in data.chunks_exact(in_ch) {
                        let _ = pl.push(frame[ch_l].to_sample::<f32>());
                        let _ = pr.push(frame[ch_r].to_sample::<f32>());
                    }
                },
                make_stream_error_handler("input", handle.clone()),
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

/// Builds a rate-limited, spin-safe `cpal` stream error callback.
/// On Linux ALSA/PipeWire, `alsa::poll()` can loop forever returning `POLLERR` every few microseconds
/// after a graph reset or device suspend; this handler immediately drops RT priority, throttles
/// logging, sleeps to break the busy-spin, and flags the host thread to tear down and recover.
fn make_stream_error_handler(
    role: &'static str,
    handle: Arc<AudioEngineHandle>,
) -> impl FnMut(cpal::StreamError) + Send + 'static {
    let mut burst_count: u32 = 0;
    let mut window_start = std::time::Instant::now();
    let mut last_log: Option<std::time::Instant> = None;
    let mut demoted = false;

    move |err: cpal::StreamError| {
        let now = std::time::Instant::now();
        if now.duration_since(window_start) > std::time::Duration::from_secs(2) {
            burst_count = 0;
            window_start = now;
        }
        burst_count = burst_count.saturating_add(1);

        let should_log = last_log
            .map(|t| now.duration_since(t) >= std::time::Duration::from_secs(5))
            .unwrap_or(true);
        if should_log {
            last_log = Some(now);
            error!("Audio {} stream error (burst={}): {}", role, burst_count, err);
        }

        let msg = err.to_string();
        let fatal = matches!(err, cpal::StreamError::DeviceNotAvailable)
            || msg.contains("POLLERR")
            || msg.contains("POLLNVAL")
            || msg.contains("POLLHUP")
            || burst_count >= 5;

        if fatal {
            if !demoted {
                demoted = true;
                demote_audio_thread_normal();
            }
            if !handle.is_faulted() {
                warn!(
                    "Audio {} stream faulted ({}); flagging host thread for automatic recovery",
                    role, err
                );
                handle.mark_faulted();
            }
            // Break tight ALSA POLLERR spin loops while the host thread drops the stream.
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn lock_audio_memory() {
    // Use MCL_ONFAULT (Linux 4.4+) alongside MCL_CURRENT | MCL_FUTURE so touched RT audio pages
    // stay pinned in RAM (zero swap-in glitches), while sparse multi-GB virtual reservations
    // (WebKit2GTK Gigacage in rigbuilder-app, GPU/Wayland mappings, Wine/yabridge VST3s) are NOT
    // eagerly faulted into physical RAM and OOM-killed when ulimit -l is unlimited.
    const MCL_CURRENT: std::ffi::c_int = 1;
    const MCL_FUTURE: std::ffi::c_int = 2;
    const MCL_ONFAULT: std::ffi::c_int = 4;
    extern "C" {
        fn mlockall(flags: std::ffi::c_int) -> std::ffi::c_int;
    }
    let rc = unsafe { mlockall(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) };
    if rc == 0 {
        info!("Locked active process memory into RAM (mlockall MCL_CURRENT|MCL_FUTURE|MCL_ONFAULT)");
        return;
    }
    let rc2 = unsafe { mlockall(MCL_CURRENT) };
    if rc2 == 0 {
        info!("Locked current process memory into RAM (mlockall MCL_CURRENT)");
    } else {
        warn!(
            "mlockall failed (rc={}/{}); check LimitMEMLOCK / ulimit -l for glitch-free RT audio",
            rc, rc2
        );
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn lock_audio_memory() {}

#[cfg(target_os = "linux")]
pub(crate) fn demote_audio_thread_normal() {
    #[repr(C)]
    struct SchedParam {
        sched_priority: std::ffi::c_int,
    }
    const SCHED_OTHER: std::ffi::c_int = 0;
    extern "C" {
        fn pthread_self() -> std::ffi::c_ulong;
        fn pthread_setschedparam(
            thread: std::ffi::c_ulong,
            policy: std::ffi::c_int,
            param: *const SchedParam,
        ) -> std::ffi::c_int;
    }
    let param = SchedParam { sched_priority: 0 };
    unsafe {
        let _ = pthread_setschedparam(pthread_self(), SCHED_OTHER, &param);
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
pub(crate) fn demote_audio_thread_normal() {}

#[cfg(target_os = "linux")]
pub(crate) fn promote_audio_thread_rt(role: &str, priority: i32) {
    #[repr(C)]
    struct SchedParam {
        sched_priority: std::ffi::c_int,
    }
    const SCHED_FIFO: std::ffi::c_int = 1;
    extern "C" {
        fn pthread_self() -> std::ffi::c_ulong;
        fn pthread_setschedparam(
            thread: std::ffi::c_ulong,
            policy: std::ffi::c_int,
            param: *const SchedParam,
        ) -> std::ffi::c_int;
    }
    let param = SchedParam {
        sched_priority: priority as std::ffi::c_int,
    };
    let rc = unsafe { pthread_setschedparam(pthread_self(), SCHED_FIFO, &param) };
    if rc == 0 {
        info!(
            "Promoted Linux audio {} thread to SCHED_FIFO (rtprio={})",
            role, priority
        );
    } else {
        warn!(
            "Could not promote Linux audio {} thread to SCHED_FIFO (rtprio={}, err={}); running normal priority",
            role, priority, rc
        );
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn promote_audio_thread_rt(_role: &str, _priority: i32) {}

#[cfg(target_os = "linux")]
fn linux_device_priority(name: &str) -> Option<u8> {
    // Direct ALSA hardware devices are enumerated cleanly via `alsa_duplex::enumerate_direct_alsa_devices()`.
    // Here we only keep shared-audio fallback entries (`pipewire`, `default`, `pulse`) from cpal.
    if name == "pipewire" {
        Some(0)
    } else if name == "default" || name == "pulse" {
        Some(1)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn filter_and_sort_linux_devices(devs: &mut Vec<AudioDeviceInfo>) {
    let filtered: Vec<AudioDeviceInfo> = devs
        .iter()
        .filter(|d| linux_device_priority(&d.name).is_some())
        .cloned()
        .collect();
    if !filtered.is_empty() {
        *devs = filtered;
    }
    devs.sort_by(|a, b| {
        let pa = linux_device_priority(&a.name).unwrap_or(99);
        let pb = linux_device_priority(&b.name).unwrap_or(99);
        pa.cmp(&pb).then_with(|| a.name.cmp(&b.name))
    });
}

fn device_supports_output_config(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    sample_format: SampleFormat,
) -> bool {
    let Ok(ranges) = dev.supported_output_configs() else {
        return true;
    };
    for r in ranges {
        if r.channels() == cfg.channels
            && r.sample_format() == sample_format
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
