use rig_core::Storage;
use rig_dsp::AudioProcessor;
use rig_plugins::PluginHost;
use serde::Serialize;
use std::f32::consts::PI;
use std::time::Instant;

const SR: f64 = 48_000.0;
const TOTAL_SAMPLES: usize = 48_000; // 1.00 second

#[derive(Serialize)]
struct GuiReport {
    opened_ok: bool,
    open_error: Option<String>,
    has_window: bool,
    has_view: bool,
    is_visible: bool,
    is_generic_fallback: bool,
    width: f32,
    height: f32,
    subview_count: i32,
    has_layer: bool,
    distinct_colors: i32,
    reopen_visible: bool,
}

#[derive(Serialize)]
struct VerifyReport {
    uid: String,
    name: String,
    format: String,
    category: String,
    load_ok: bool,
    load_error: Option<String>,
    load_ms: f64,
    in_channels: usize,
    out_channels: usize,
    param_count: usize,
    state_roundtrip_ok: bool,
    param_roundtrip_ok: bool,
    all_finite_32: bool,
    all_finite_128: bool,
    peak_32: f32,
    rms_32: f32,
    tail_rms_32: f32,
    peak_128: f32,
    rms_128: f32,
    tail_rms_128: f32,
    dry_diff_rms_128: f32,
    diff_32_vs_128_rms: f32,
    corr_32_vs_128: f32,
    max_boundary_jump_32: f32,
    max_inner_jump_32: f32,
    avg_us_32: f64,
    p99_us_32: u128,
    max_us_32: u128,
    avg_us_128: f64,
    max_us_128: u128,
    gui: Option<GuiReport>,
}

fn build_test_input() -> Vec<f32> {
    let mut input = vec![0.0_f32; TOTAL_SAMPLES];
    // 100 ms rich guitar-like chord burst (A2 + E3 + A3 + C#4), followed by 900 ms silence
    for (i, sample) in input.iter_mut().enumerate().take(4800) {
        let t = i as f32 / SR as f32;
        let fade_in = (t / 0.005).min(1.0);
        let decay = (-t * 14.0).exp();
        let fade_out = ((4800 - i) as f32 / 240.0).min(1.0);
        let env = fade_in * decay * fade_out;
        let s = (2.0 * PI * 110.0 * t).sin() * 0.45
            + (2.0 * PI * 164.81 * t).sin() * 0.28
            + (2.0 * PI * 220.0 * t).sin() * 0.18
            + (2.0 * PI * 277.18 * t).sin() * 0.12;
        *sample = s * env * 0.38;
    }
    input
}

fn render_blocks(
    proc: &mut dyn AudioProcessor,
    input: &[f32],
    bs: usize,
) -> (Vec<f32>, bool, f64, u128, u128, f32, f32) {
    let mut out_full = vec![0.0_f32; input.len()];
    let mut out_l = vec![0.0_f32; bs];
    let mut out_r = vec![0.0_f32; bs];
    let mut all_finite = true;
    let mut times_us: Vec<u128> = Vec::with_capacity(input.len() / bs + 1);

    let mut pos = 0;
    while pos < input.len() {
        let n = (input.len() - pos).min(bs);
        let in_slice = &input[pos..pos + n];
        let t0 = Instant::now();
        proc.process(in_slice, in_slice, &mut out_l[..n], &mut out_r[..n]);
        let us = t0.elapsed().as_micros();
        if pos >= bs * 4 {
            times_us.push(us);
        }
        for i in 0..n {
            let m = 0.5 * (out_l[i] + out_r[i]);
            if !m.is_finite() || !out_l[i].is_finite() || !out_r[i].is_finite() {
                all_finite = false;
                out_full[pos + i] = 0.0;
            } else {
                out_full[pos + i] = m;
            }
        }
        pos += n;
    }

    let mut max_boundary_jump = 0.0_f32;
    let mut max_inner_jump = 0.0_f32;
    for i in 1..out_full.len() {
        let jump = (out_full[i] - out_full[i - 1]).abs();
        if i % bs == 0 {
            if jump > max_boundary_jump {
                max_boundary_jump = jump;
            }
        } else if jump > max_inner_jump {
            max_inner_jump = jump;
        }
    }

    times_us.sort_unstable();
    let avg_us = if times_us.is_empty() {
        0.0
    } else {
        times_us.iter().sum::<u128>() as f64 / times_us.len() as f64
    };
    let p99_us = if times_us.is_empty() {
        0
    } else {
        times_us[(times_us.len() * 99) / 100]
    };
    let max_us = times_us.last().copied().unwrap_or(0);

    (out_full, all_finite, avg_us, p99_us, max_us, max_boundary_jump, max_inner_jump)
}

fn peak_and_rms(buf: &[f32]) -> (f32, f32) {
    let mut peak = 0.0_f32;
    let mut sq = 0.0_f64;
    for &s in buf {
        peak = peak.max(s.abs());
        sq += (s as f64) * (s as f64);
    }
    let rms = if buf.is_empty() { 0.0 } else { (sq / buf.len() as f64).sqrt() as f32 };
    (peak, rms)
}

fn diff_rms_and_corr(a: &[f32], b: &[f32]) -> (f32, f32) {
    let n = a.len().min(b.len());
    if n == 0 {
        return (0.0, 0.0);
    }
    let mut diff_sq = 0.0_f64;
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for i in 0..n {
        let x = a[i] as f64;
        let y = b[i] as f64;
        let d = x - y;
        diff_sq += d * d;
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let diff_rms = (diff_sq / n as f64).sqrt() as f32;
    let denom = (na * nb).sqrt();
    let corr = if denom > 1e-12 { (dot / denom) as f32 } else { 1.0 };
    (diff_rms, corr)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut uid = String::new();
    let mut test_gui = false;
    let mut dump_f32: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--uid" if i + 1 < args.len() => {
                uid = args[i + 1].clone();
                i += 2;
            }
            "--gui" => {
                test_gui = true;
                i += 1;
            }
            "--dump-f32" if i + 1 < args.len() => {
                dump_f32 = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    if uid.is_empty() {
        eprintln!("Usage: rig-plugin-verify --uid <plugin_uid> [--gui] [--dump-f32 <path>]");
        std::process::exit(2);
    }

    let storage = Storage::new(Storage::default_root()).expect("storage");
    let catalog = storage.load_plugin_catalog();
    let desc = match catalog.iter().find(|p| p.uid == uid).cloned() {
        Some(d) => d,
        None => {
            eprintln!("Plugin UID not found in catalog: {}", uid);
            std::process::exit(3);
        }
    };

    let host = PluginHost::new(vec![desc.clone()]);
    let input = build_test_input();

    let t_load = Instant::now();
    let (_, mut proc32) = match host.load_hosted_plugin(&uid, SR, 32) {
        Ok(p) => p,
        Err(e) => {
            let rep = VerifyReport {
                uid: desc.uid,
                name: desc.name,
                format: desc.format.label().to_string(),
                category: format!("{:?}", desc.category),
                load_ok: false,
                load_error: Some(e.to_string()),
                load_ms: t_load.elapsed().as_secs_f64() * 1000.0,
                in_channels: 0,
                out_channels: 0,
                param_count: 0,
                state_roundtrip_ok: false,
                param_roundtrip_ok: false,
                all_finite_32: false,
                all_finite_128: false,
                peak_32: 0.0,
                rms_32: 0.0,
                tail_rms_32: 0.0,
                peak_128: 0.0,
                rms_128: 0.0,
                tail_rms_128: 0.0,
                dry_diff_rms_128: 0.0,
                diff_32_vs_128_rms: 0.0,
                corr_32_vs_128: 0.0,
                max_boundary_jump_32: 0.0,
                max_inner_jump_32: 0.0,
                avg_us_32: 0.0,
                p99_us_32: 0,
                max_us_32: 0,
                avg_us_128: 0.0,
                max_us_128: 0,
                gui: None,
            };
            println!("VERIFY_JSON:{}", serde_json::to_string(&rep).unwrap());
            return;
        }
    };
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    let (in_channels, out_channels) = proc32.channel_counts();
    let params = proc32.parameters();
    let param_count = params.len();

    // Render 1.0s at 32-sample blocks
    let (out32, all_finite_32, avg_us_32, p99_us_32, max_us_32, max_boundary_jump_32, max_inner_jump_32) =
        render_blocks(&mut proc32, &input, 32);
    let (peak_32, rms_32) = peak_and_rms(&out32);
    let (_, tail_rms_32) = peak_and_rms(&out32[7200..]); // 150ms..1000ms

    // Test state + param roundtrip on proc32
    let state_roundtrip_ok = match proc32.get_state_b64() {
        Ok(Some(b64)) => proc32.set_state_b64(&b64).is_ok(),
        Ok(None) => true,
        Err(_) => false,
    };
    let param_roundtrip_ok = if !params.is_empty() {
        let orig = proc32.get_param(0);
        let target = if orig > 0.5 { 0.25 } else { 0.75 };
        proc32.set_param(0, target);
        let after = proc32.get_param(0);
        proc32.set_param(0, orig);
        (after - target).abs() < 0.15
    } else {
        true
    };

    drop(proc32);

    // Render 1.0s at 128-sample blocks on a fresh instance (exact same input)
    let (_, mut proc128) = host.load_hosted_plugin(&uid, SR, 128).expect("load 128");
    let (out128, all_finite_128, avg_us_128, _, max_us_128, _, _) =
        render_blocks(&mut proc128, &input, 128);
    let (peak_128, rms_128) = peak_and_rms(&out128);
    let (_, tail_rms_128) = peak_and_rms(&out128[7200..]);
    let (dry_diff_rms_128, _) = diff_rms_and_corr(&out128, &input);
    let (diff_32_vs_128_rms, corr_32_vs_128) = diff_rms_and_corr(&out32, &out128);

    if let Some(ref dump_path) = dump_f32 {
        let mut bytes = Vec::with_capacity(out128.len() * 4);
        for &s in &out128 {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let _ = std::fs::write(dump_path, bytes);
    }

    // Native GUI verification (real macOS AppKit window + pixel inspection + hide/reopen + teardown)
    let gui = if test_gui {
        #[cfg(target_os = "macos")]
        {
            rack::au::macos_app_init();
            let open_res = proc128.open_native_gui(&format!("QA: {}", desc.name));
            rack::au::macos_pump_runloop(0.95);
            let inspect1 = proc128.inspect_native_gui().unwrap_or_default();

            // Test hide -> reopen cycle (catches releasedWhenClosed zombie bugs!)
            proc128.hide_native_gui();
            rack::au::macos_pump_runloop(0.15);
            let _ = proc128.open_native_gui(&format!("QA: {}", desc.name));
            rack::au::macos_pump_runloop(0.35);
            let inspect2 = proc128.inspect_native_gui().unwrap_or_default();

            proc128.close_native_gui();
            rack::au::macos_pump_runloop(0.10);

            Some(GuiReport {
                opened_ok: open_res.is_ok(),
                open_error: open_res.err().map(|e| e.to_string()),
                has_window: inspect1.has_window != 0,
                has_view: inspect1.has_view != 0,
                is_visible: inspect1.is_visible != 0,
                is_generic_fallback: inspect1.is_generic_fallback != 0,
                width: inspect1.width,
                height: inspect1.height,
                subview_count: inspect1.subview_count,
                has_layer: inspect1.has_layer != 0,
                distinct_colors: inspect1.distinct_colors,
                reopen_visible: inspect2.is_visible != 0,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    } else {
        None
    };

    drop(proc128);

    let rep = VerifyReport {
        uid: desc.uid,
        name: desc.name,
        format: desc.format.label().to_string(),
        category: format!("{:?}", desc.category),
        load_ok: true,
        load_error: None,
        load_ms,
        in_channels,
        out_channels,
        param_count,
        state_roundtrip_ok,
        param_roundtrip_ok,
        all_finite_32,
        all_finite_128,
        peak_32,
        rms_32,
        tail_rms_32,
        peak_128,
        rms_128,
        tail_rms_128,
        dry_diff_rms_128,
        diff_32_vs_128_rms,
        corr_32_vs_128,
        max_boundary_jump_32,
        max_inner_jump_32,
        avg_us_32,
        p99_us_32,
        max_us_32,
        avg_us_128,
        max_us_128,
        gui,
    };

    println!("VERIFY_JSON:{}", serde_json::to_string(&rep).unwrap());
}
