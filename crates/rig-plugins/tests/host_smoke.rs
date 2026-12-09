use rig_core::PluginFormat;
use rig_plugins::{scan_in_process, PluginHost};

#[test]
fn test_load_and_process_builtin_blocks() {
    let host = PluginHost::new(Vec::new());
    let (desc, mut proc) = host
        .load_processor("builtin:overdrive", 48000.0, 256)
        .expect("load builtin:overdrive");
    assert_eq!(desc.format, PluginFormat::Builtin);

    let in_l = vec![0.25_f32; 256];
    let in_r = vec![0.25_f32; 256];
    let mut out_l = vec![0.0_f32; 256];
    let mut out_r = vec![0.0_f32; 256];
    proc.process(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(out_l.iter().all(|s| s.is_finite()));
    assert!(out_l.iter().any(|s| s.abs() > 0.01));
}

#[test]
fn test_lv2_scan_and_process_if_available() {
    let found = rig_plugins::scan_lv2_plugins();
    if !rig_plugins::lv2::is_available() || found.is_empty() {
        // Graceful fallback when liblilv-0 or LV2 bundles are not installed on this machine
        let host = PluginHost::new(Vec::new());
        assert!(host.load_processor("lv2:http://example.invalid/nonexistent", 48000.0, 128).is_err());
        return;
    }
    let host = PluginHost::new(found.clone());
    let first = &found[0];
    let (desc, mut proc) = host
        .load_processor(&first.uid, 48000.0, 128)
        .expect("load first discovered LV2 plugin");
    assert_eq!(desc.format, PluginFormat::Lv2);
    let in_l = vec![0.2_f32; 128];
    let in_r = vec![0.2_f32; 128];
    let mut out_l = vec![0.0_f32; 128];
    let mut out_r = vec![0.0_f32; 128];
    proc.process(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(out_l.iter().all(|s| s.is_finite()));
    assert!(out_r.iter().all(|s| s.is_finite()));
    if let Some(b64) = proc.get_state_b64().unwrap() {
        proc.set_state_b64(&b64).unwrap();
    }
    proc.reset();
}

#[test]
#[ignore = "Scans host OS AudioUnit plugins; run with -- --ignored --nocapture"]
fn test_host_real_au_plugin() {
    let scanner = rack::au::AudioUnitScanner::new().expect("AU scanner");
    let list = rack::PluginScanner::scan(&scanner).expect("AU scan");
    assert!(!list.is_empty());

    let au = list
        .iter()
        .find(|p| p.name.contains("AUDelay"))
        .expect("Apple AUDelay");
    println!("Testing AU: {}", au);

    let desc = rig_core::PluginDescriptor {
        uid: format!("au:{}", au.unique_id),
        name: au.name.clone(),
        manufacturer: au.manufacturer.clone(),
        format: PluginFormat::Au,
        category: rig_core::PluginCategory::Delay,
        path: au.path.to_string_lossy().to_string(),
        version: au.version.to_string(),
        is_instrument: false,
        has_gui: true,
        favorite: false,
    };
    let host = PluginHost::new(vec![desc.clone()]);
    let (_d, mut proc) = host.load_processor(&desc.uid, 48000.0, 256).expect("load AU");
    let in_l = vec![0.2_f32; 256];
    let in_r = vec![0.2_f32; 256];
    let mut out_l = vec![0.0_f32; 256];
    let mut out_r = vec![0.0_f32; 256];
    proc.process(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(out_l.iter().all(|s| s.is_finite()));
    let params = proc.parameters();
    println!("AUDelay params: {}", params.len());
    assert!(!params.is_empty());
    let state = proc.get_state_b64().expect("AU get_state_b64");
    println!("AUDelay state len: {:?}", state.as_ref().map(|s| s.len()));
    if let Some(b64) = state {
        proc.set_state_b64(&b64).expect("AU set_state_b64");
    }
    println!("AUDelay passed cleanly!");
}

#[test]
#[ignore = "Scans host OS VST3 plugins; run with -- --ignored --nocapture"]
fn test_host_real_vst3_plugin() {
    let external = scan_in_process();
    let vst3 = external
        .iter()
        .find(|p| p.format == PluginFormat::Vst3 && (p.name.contains("Deelay") || p.name.contains("BYOD") || p.name.contains("MDelay") || p.name.contains("MCompressor")))
        .or_else(|| external.iter().find(|p| p.format == PluginFormat::Vst3 && !p.is_instrument))
        .expect("Expected at least one VST3 effect");
    println!("Testing VST3: {} ({})", vst3.name, vst3.path);

    let host = PluginHost::new(vec![vst3.clone()]);
    let (_d, mut proc) = host.load_processor(&vst3.uid, 48000.0, 256).expect("load VST3");
    let in_l = vec![0.2_f32; 256];
    let in_r = vec![0.2_f32; 256];
    let mut out_l = vec![0.0_f32; 256];
    let mut out_r = vec![0.0_f32; 256];
    proc.process(&in_l, &in_r, &mut out_l, &mut out_r);
    assert!(out_l.iter().all(|s| s.is_finite()));
    println!("VST3 {} params: {}", vst3.name, proc.parameters().len());
    println!("VST3 passed cleanly!");
}

#[test]
#[ignore = "Benchmarks and checks real reverb plugins for dropouts/glitches at 32 & 128 frames"]
fn test_reverb_plugins_smooth_streaming() {
    use rig_core::Storage;
    use std::time::Instant;

    let catalog = Storage::new(Storage::default_root())
        .unwrap()
        .load_plugin_catalog();
    let host = PluginHost::new(catalog.clone());

    let targets = [
        "ValhallaSupermassive",
        "AUReverb2",
        "AUMatrixReverb",
        "MCharmVerb",
        "UADx Pure Plate Reverb",
    ];

    for name_sub in targets {
        for desc in catalog.iter().filter(|p| p.name.contains(name_sub)) {
            for &bs in &[32usize, 128usize] {
                match host.load_processor(&desc.uid, 48000.0, bs) {
                    Ok((_, mut proc)) => {
                        let mut in_l = vec![0.0_f32; bs];
                        let mut in_r = vec![0.0_f32; bs];
                        let mut out_l = vec![0.0_f32; bs];
                        let mut out_r = vec![0.0_f32; bs];

                        let mut max_us = 0u128;
                        let mut sum_us = 0u128;
                        let mut max_jump = 0.0_f32;
                        let mut prev_l = 0.0_f32;
                        let mut wet_diff = 0.0_f32;
                        let blocks = (48000 / bs).min(400); // ~0.27s..1s

                        for b in 0..blocks {
                            for i in 0..bs {
                                let t = (b * bs + i) as f32 / 48000.0;
                                // Short 50ms sine burst, then silence to listen to reverb tail
                                let v = if t < 0.05 {
                                    (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.25
                                } else {
                                    0.0
                                };
                                in_l[i] = v;
                                in_r[i] = v;
                            }
                            let t0 = Instant::now();
                            proc.process(&in_l, &in_r, &mut out_l, &mut out_r);
                            let us = t0.elapsed().as_micros();
                            if b > 4 {
                                max_us = max_us.max(us);
                                sum_us += us;
                            }
                            for i in 0..bs {
                                if b > 20 {
                                    let jump = (out_l[i] - prev_l).abs();
                                    if jump > max_jump {
                                        max_jump = jump;
                                    }
                                }
                                if (b * bs + i) > 4800 {
                                    wet_diff = wet_diff.max(out_l[i].abs());
                                }
                                prev_l = out_l[i];
                            }
                        }
                        let avg_us = sum_us as f64 / (blocks.saturating_sub(5).max(1) as f64);
                        println!(
                            "[{:4?}] {:42} bs={:3} avg={:6.1}us max={:6}us tail_pk={:.4} max_jump={:.4}",
                            desc.format, desc.name, bs, avg_us, max_us, wet_diff, max_jump
                        );
                    }
                    Err(e) => println!("FAIL load {}: {}", desc.name, e),
                }
            }
        }
    }
}
