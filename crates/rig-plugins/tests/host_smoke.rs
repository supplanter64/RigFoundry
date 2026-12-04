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
