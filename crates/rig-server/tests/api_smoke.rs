use rig_core::{PluginFormat, Storage};
use rig_server::{serve_with_listener, RigEngine, ServerEvent};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[test]
fn test_engine_rig_lifecycle_and_scenes() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-test-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // Starter rigs created automatically
    let st = engine.full_state();
    assert!(!st.rigs.is_empty());
    assert_eq!(st.rig.slots.len(), 12);

    // Load a built-in block into slot 3
    engine.load_plugin_into_slot(3, "builtin:ir_cab", Some(0)).unwrap();
    let st2 = engine.full_state();
    assert_eq!(st2.rig.slots[3].as_ref().unwrap().plugin_uid, "builtin:ir_cab");
    assert!(st2.history.can_undo);

    // Load Signal Splitter -> auto-pairs Signal Mixer, and add an extra slot (13 total)
    engine.load_plugin_into_slot(1, "builtin:split", Some(0)).unwrap();
    let st_split = engine.full_state();
    assert_eq!(st_split.rig.slots[1].as_ref().unwrap().plugin_uid, "builtin:split");
    assert!(st_split.rig.slots.iter().any(|s| s.as_ref().map(|b| b.is_mix()).unwrap_or(false)));

    let added_idx = engine.add_slot(None, None).unwrap();
    assert_eq!(added_idx, 12);
    assert_eq!(engine.full_state().rig.slots.len(), 13);

    // Undo restores previous slot count
    engine.undo();
    assert_eq!(engine.full_state().rig.slots.len(), 12);

    // Save As creates a new persisted rig
    // Custom knob parameter labels persist with the rig and reset when cleared
    engine.set_slot_param_label(0, 0, Some("Delay Mix".into())).unwrap();
    assert_eq!(
        engine.full_state().rig.slots[0].as_ref().unwrap().param_labels.get(&0).map(|s| s.as_str()),
        Some("Delay Mix")
    );
    let saved = engine.save_rig_as("Stage Lead Test".into()).unwrap();
    assert_eq!(saved.name, "Stage Lead Test");
    assert_eq!(
        saved.slots[0].as_ref().unwrap().param_labels.get(&0).map(|s| s.as_str()),
        Some("Delay Mix")
    );
    engine.set_slot_param_label(0, 0, Some("   ".into())).unwrap();
    assert!(!engine.full_state().rig.slots[0].as_ref().unwrap().param_labels.contains_key(&0));
    assert!(engine.full_state().rigs.iter().any(|r| r.id == saved.id));

    // Plugin favorites and recent plugins persist in config
    assert!(engine.full_state().config.recent_plugins.contains(&"builtin:ir_cab".to_string()));
    assert!(engine.toggle_plugin_favorite("builtin:ir_cab".into()).unwrap());
    assert!(engine.catalog().iter().any(|p| p.uid == "builtin:ir_cab" && p.favorite));
    assert!(!engine.toggle_plugin_favorite("builtin:ir_cab".into()).unwrap());
    assert!(engine.catalog().iter().all(|p| p.uid != "builtin:ir_cab" || !p.favorite));

    // Global EQ live updates apply immediately without spamming StateChanged; commit emits StateChanged
    let mut rx = engine.subscribe();
    while rx.try_recv().is_ok() {}
    let mut eq = engine.full_state().config.global_eq;
    eq.enabled = true;
    eq.bands[1].gain_db = 4.5;
    engine.set_global_eq_live(eq.clone(), false);
    assert!(rx.try_recv().is_err(), "live EQ update should not broadcast StateChanged");
    assert!((engine.full_state().config.global_eq.bands[1].gain_db - 4.5).abs() < 1e-4);
    engine.set_global_eq_live(eq.clone(), true);
    assert!(rx.try_recv().is_ok(), "commit EQ update should broadcast StateChanged");

    // Slot EQ & Mix Strip live updates apply immediately without spamming StateChanged; commit emits StateChanged
    while rx.try_recv().is_ok() {}
    let mut slot_strip = engine.full_state().rig.slots[0].as_ref().unwrap().strip.clone();
    slot_strip.eq_enabled = true;
    slot_strip.input_gain_db = 3.5;
    slot_strip.mid_gain_db = 4.2;
    engine.set_slot_strip_live(0, slot_strip.clone(), false).unwrap();
    assert!(rx.try_recv().is_err(), "live slot strip update should not broadcast StateChanged");
    let st_live_strip = engine.full_state();
    let s0 = &st_live_strip.rig.slots[0].as_ref().unwrap().strip;
    assert!(s0.eq_enabled);
    assert!((s0.input_gain_db - 3.5).abs() < 1e-4);
    assert!((s0.mid_gain_db - 4.2).abs() < 1e-4);
    engine.set_slot_strip_live(0, slot_strip, true).unwrap();
    assert!(rx.try_recv().is_ok(), "commit slot strip update should broadcast StateChanged");

    // Global EQ presets save & delete persist cleanly
    let preset = engine.save_global_eq_preset("FRFR Live".into(), eq).unwrap();
    assert!(engine.full_state().config.global_eq_presets.iter().any(|p| p.id == preset.id));
    engine.delete_global_eq_preset(&preset.id).unwrap();
    assert!(!engine.full_state().config.global_eq_presets.iter().any(|p| p.id == preset.id));

    // Bulk knob mapping, custom choice/toggle overrides (per-slot & global per-plugin), and clear
    let bulk = std::collections::HashMap::from([
        (0, "Delay Mix".to_string()),
        (1, "Reverb Time".to_string()),
    ]);
    let ovs = std::collections::HashMap::from([(
        0,
        rig_core::ParamOverride {
            kind: "choice".into(),
            value_strings: vec!["Clean".into(), "Crunch".into(), "Lead".into()],
            value_norms: vec![],
        },
    )]);
    engine
        .set_slot_param_mapping(0, bulk, Some(vec![0, 1]), Some(ovs.clone()), false)
        .unwrap();
    assert_eq!(engine.full_state().rig.slots[0].as_ref().unwrap().param_labels.len(), 2);
    let rt0 = engine.full_state().slot_runtimes[0].clone().unwrap();
    let p0 = rt0.params.iter().find(|p| p.index == 0).unwrap();
    assert_eq!(p0.kind, "choice");
    assert_eq!(p0.value_strings, vec!["Clean", "Crunch", "Lead"]);
    assert_eq!(p0.value_norms, vec![0.0, 0.5, 1.0]);

    // Global per-plugin override persists in config and overrides default param kind
    let global_ovs = std::collections::HashMap::from([(
        0,
        rig_core::ParamOverride {
            kind: "toggle".into(),
            value_strings: vec!["Bypass".into(), "Active".into()],
            value_norms: vec![],
        },
    )]);
    engine
        .set_slot_param_mapping(0, std::collections::HashMap::new(), None, Some(global_ovs), true)
        .unwrap();
    let st_glob = engine.full_state();
    assert!(st_glob.rig.slots[0].as_ref().unwrap().param_labels.is_empty());
    let p0_glob = st_glob.slot_runtimes[0].as_ref().unwrap().params.iter().find(|p| p.index == 0).unwrap();
    assert_eq!(p0_glob.kind, "toggle");
    assert_eq!(p0_glob.value_strings, vec!["Bypass", "Active"]);
    // Clear global override back to auto
    engine
        .set_slot_param_mapping(0, std::collections::HashMap::new(), None, Some(std::collections::HashMap::new()), true)
        .unwrap();
    let st_auto = engine.full_state();
    let p0_auto = st_auto.slot_runtimes[0].as_ref().unwrap().params.iter().find(|p| p.index == 0).unwrap();
    assert_eq!(p0_auto.kind, "continuous");

    // 1..=10 footswitches and 0..=2 expression pedals clamp, persist, and sweep targets live
    let bank10 = rig_core::FootswitchAssignment::default_bank(10);
    let mut exp0 = rig_core::ExpressionPedalAssignment::default_pedal(0);
    exp0.mode = "slot_param".into();
    exp0.target_slot = Some(0);
    exp0.target_param = Some(0);
    exp0.min_value = 0.2;
    exp0.max_value = 0.8;
    let exp1 = rig_core::ExpressionPedalAssignment::default_pedal(1);
    engine.set_footswitches_and_pedals(bank10, Some(vec![exp0, exp1]));
    assert_eq!(engine.full_state().rig.footswitches.len(), 10);
    assert_eq!(engine.full_state().rig.expression_pedals.len(), 2);
    engine.apply_expression_pedal(0, 0.5, true);
    let swept = engine.full_state().rig.slots[0].as_ref().unwrap().params[&0];
    assert!((swept - 0.5).abs() < 1e-4, "expected exp midpoint 0.5, got {}", swept);

    // Real-time spectrum telemetry toggles cleanly
    assert!(engine.telemetry().spectrum_db.is_none());
    engine.set_spectrum_active(true);
    assert_eq!(engine.telemetry().spectrum_db.as_ref().map(|v| v.len()), Some(64));
    engine.set_spectrum_active(false);
    assert!(engine.telemetry().spectrum_db.is_none());

    // Deleting a slot shifts blocks, runtimes, footswitches, scenes, and expression pedals,
    // supports shrinking down to 1 slot, refuses deleting the last slot, and restores via Undo.
    engine.load_plugin_into_slot(2, "builtin:nam", None).unwrap();
    let mut fs_bank = engine.full_state().rig.footswitches;
    fs_bank[0].mode = "stomp".into();
    fs_bank[0].target_slot = Some(2);
    let mut exp_list = engine.full_state().rig.expression_pedals;
    exp_list[0].target_slot = Some(2);
    engine.set_footswitches_and_pedals(fs_bank, Some(exp_list));

    let before_count = engine.full_state().rig.slots.len();
    let after_del = engine.delete_slot(1).unwrap();
    assert_eq!(after_del, before_count - 1);
    let st = engine.full_state();
    assert_eq!(st.rig.slots.len(), before_count - 1);
    assert_eq!(st.rig.slots[1].as_ref().unwrap().plugin_uid, "builtin:nam");
    assert!(st.slot_runtimes[1].is_some());
    assert_eq!(st.rig.footswitches[0].target_slot, Some(1));
    assert_eq!(st.rig.expression_pedals[0].target_slot, Some(1));

    // Delete the occupied slot at index 1 and restore it with Undo
    engine.delete_slot(1).unwrap();
    assert_eq!(engine.full_state().rig.slots.len(), before_count - 2);
    assert_eq!(engine.full_state().rig.footswitches[0].target_slot, None);
    engine.undo();
    assert_eq!(engine.full_state().rig.slots.len(), before_count - 1);
    assert_eq!(engine.full_state().rig.slots[1].as_ref().unwrap().plugin_uid, "builtin:nam");

    // Shrink all the way down to 1 slot, then verify removing the last slot returns an error
    while engine.full_state().rig.slots.len() > 1 {
        let last = engine.full_state().rig.slots.len() - 1;
        engine.delete_slot(last).unwrap();
    }
    assert_eq!(engine.full_state().rig.slots.len(), 1);
    assert!(engine.delete_slot(0).is_err());

    // Expression Pedal Auto-Engage: instant engage, delayed bypass, and cancel-on-return
    engine.set_slot_enabled(0, false).unwrap();
    assert!(!engine.full_state().rig.slots[0].as_ref().unwrap().enabled);
    let mut ae_pedal = rig_core::ExpressionPedalAssignment::default_pedal(0);
    ae_pedal.mode = "slot_param".into();
    ae_pedal.target_slot = Some(0);
    ae_pedal.target_param = Some(0);
    ae_pedal.min_value = 0.0;
    ae_pedal.max_value = 1.0;
    ae_pedal.auto_engage = true;
    ae_pedal.auto_engage_mode = "heel_down".into();
    ae_pedal.auto_engage_position = 0.05;
    ae_pedal.auto_engage_delay_ms = 60;
    let cur_fs = engine.full_state().rig.footswitches;
    engine.set_footswitches_and_pedals(cur_fs, Some(vec![ae_pedal]));
    // Move above park zone -> instant engage
    engine.apply_expression_pedal(0, 0.5, false);
    assert!(engine.full_state().rig.slots[0].as_ref().unwrap().enabled);
    // Park at heel -> stays engaged until delay elapses
    engine.apply_expression_pedal(0, 0.02, false);
    engine.poll_expression_auto_engage();
    assert!(engine.full_state().rig.slots[0].as_ref().unwrap().enabled);
    std::thread::sleep(std::time::Duration::from_millis(80));
    engine.poll_expression_auto_engage();
    assert!(!engine.full_state().rig.slots[0].as_ref().unwrap().enabled);

    // MIDI Program Change (PC) auto-recall & explicit Rig / Setlist bindings (including PC 0)
    let rig_a = engine.save_rig_as("PC Rig A".into()).unwrap();
    let rig_b = engine.save_rig_as("PC Rig B".into()).unwrap();
    let sl = rig_core::Setlist {
        id: "sl-pc-test".into(),
        name: "MIDI Gig Set".into(),
        rig_ids: vec![rig_a.id.clone(), rig_b.id.clone()],
    };
    engine.save_setlist(sl.clone()).unwrap();
    engine.select_setlist(Some(sl.id.clone()));
    engine.set_midi_pc_config("setlist".into(), 2);

    // Ch 1 PC 0 ignored when channel filter is Ch 2
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::ProgramChange { channel: 1, program: 0 },
        value: 1.0,
        raw_value: 0,
        description: "Ch 1 PC 0".into(),
    });
    assert_eq!(engine.full_state().rig.id, rig_b.id);

    // Ch 2 PC 0 recalls first rig in setlist (rig_a)
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::ProgramChange { channel: 2, program: 0 },
        value: 1.0,
        raw_value: 0,
        description: "Ch 2 PC 0".into(),
    });
    assert_eq!(engine.full_state().rig.id, rig_a.id);

    // Explicit PC binding overrides auto-PC & Setlist recall works via PC
    engine.add_midi_binding(
        rig_core::MidiTrigger::ProgramChange { channel: 1, program: 5 },
        rig_core::MidiTarget::LoadRig { rig_id: rig_b.id.clone() },
    );
    engine.add_midi_binding(
        rig_core::MidiTrigger::ProgramChange { channel: 1, program: 6 },
        rig_core::MidiTarget::SelectSetlist { setlist_id: None },
    );
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::ProgramChange { channel: 1, program: 5 },
        value: 1.0,
        raw_value: 5,
        description: "Ch 1 PC 5".into(),
    });
    assert_eq!(engine.full_state().rig.id, rig_b.id);
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::ProgramChange { channel: 1, program: 6 },
        value: 1.0,
        raw_value: 6,
        description: "Ch 1 PC 6".into(),
    });
    assert_eq!(engine.full_state().active_setlist_id, None);

    // Consolidated local NAM & IR library folders with nested rel_dir folder-tree metadata
    let custom_nam_root = tmp.join("my_nam_lib");
    let custom_nam_nested = custom_nam_root.join("Tone Junkie").join("Deluxe");
    std::fs::create_dir_all(&custom_nam_nested).unwrap();
    std::fs::write(custom_nam_nested.join("TwinClean.nam"), b"{}").unwrap();

    let custom_ir_root = tmp.join("my_ir_lib");
    let custom_ir_nested = custom_ir_root.join("York Audio").join("MES 412");
    std::fs::create_dir_all(&custom_ir_nested).unwrap();
    std::fs::write(custom_ir_nested.join("Mix01.wav"), b"RIFF").unwrap();

    let imp_nam = engine
        .import_capture_folder("nam", custom_nam_root.to_string_lossy().to_string(), None)
        .unwrap();
    let imp_ir = engine
        .import_capture_folder("wav", custom_ir_root.to_string_lossy().to_string(), None)
        .unwrap();
    assert_eq!(imp_nam["imported"].as_u64(), Some(1));
    assert_eq!(imp_ir["imported"].as_u64(), Some(1));

    let nam_lib = engine.list_capture_library(Some("nam"));
    let nam_files = nam_lib["files"].as_array().unwrap();
    let found_nam = nam_files
        .iter()
        .find(|f| f["name"].as_str() == Some("TwinClean"))
        .expect("TwinClean.nam should be discovered in local library");
    assert_eq!(found_nam["rel_dir"].as_str(), Some("my_nam_lib/Tone Junkie/Deluxe"));
    assert_eq!(found_nam["path"].as_str(), Some("nam/my_nam_lib/Tone Junkie/Deluxe/TwinClean.nam"));
    assert_eq!(found_nam["favorite"].as_bool(), Some(false));

    // Toggle favorite on TwinClean.nam and verify it appears in library metadata
    let twin_path = found_nam["path"].as_str().unwrap().to_string();
    assert!(engine.toggle_capture_favorite(twin_path.clone()).unwrap());
    let nam_lib_fav = engine.list_capture_library(Some("nam"));
    let found_nam_fav = nam_lib_fav["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"].as_str() == Some(twin_path.as_str()))
        .unwrap();
    assert_eq!(found_nam_fav["favorite"].as_bool(), Some(true));
    assert!(!engine.toggle_capture_favorite(twin_path).unwrap());

    let ir_lib = engine.list_capture_library(Some("wav"));
    let ir_files = ir_lib["files"].as_array().unwrap();
    let found_ir = ir_files
        .iter()
        .find(|f| f["name"].as_str() == Some("Mix01"))
        .expect("Mix01.wav should be discovered in local library");
    assert_eq!(found_ir["rel_dir"].as_str(), Some("my_ir_lib/York Audio/MES 412"));
    assert_eq!(found_ir["path"].as_str(), Some("irs/my_ir_lib/York Audio/MES 412/Mix01.wav"));

    // Per-rig clear_spillover toggles & persists via set_rig_clear_spillover and rename_rig
    assert!(!engine.full_state().rig.clear_spillover);
    engine.set_rig_clear_spillover(true);
    assert!(engine.full_state().rig.clear_spillover);
    let cur_id = engine.full_state().rig.id.clone();
    let cur_name = engine.full_state().rig.name.clone();
    engine.rename_rig(&cur_id, cur_name, None, Some(false)).unwrap();
    assert!(!engine.full_state().rig.clear_spillover);

    // Per-slot CPU profiler telemetry toggles cleanly
    assert!(engine.telemetry().slot_cpu_pct.is_none());
    engine.set_cpu_profiler_active(true);
    assert!(engine.telemetry().slot_cpu_pct.is_some());
    engine.set_cpu_profiler_active(false);
    assert!(engine.telemetry().slot_cpu_pct.is_none());

    // Trim Empty Slots (compact_slots) compacts sparse chains, remaps footswitches, and restores via Undo
    engine.create_new_rig("Sparse Compact Test".into()).unwrap();
    engine.load_plugin_into_slot(2, "builtin:nam", None).unwrap();
    engine.load_plugin_into_slot(6, "builtin:ir_cab", None).unwrap();
    let mut fs_c = engine.full_state().rig.footswitches;
    fs_c[0].mode = "stomp".into();
    fs_c[0].target_slot = Some(6);
    engine.set_footswitches_and_pedals(fs_c, None);
    let (removed, new_count) = engine.compact_slots().unwrap();
    assert_eq!(new_count, 2);
    assert_eq!(removed, 10);
    let st_c = engine.full_state();
    assert_eq!(st_c.rig.slots[0].as_ref().unwrap().plugin_uid, "builtin:nam");
    assert_eq!(st_c.rig.slots[1].as_ref().unwrap().plugin_uid, "builtin:ir_cab");
    assert_eq!(st_c.rig.footswitches[0].target_slot, Some(1));
    engine.undo();
    assert_eq!(engine.full_state().rig.slots.len(), 12);

    let _ = std::fs::remove_dir_all(tmp);
}

#[tokio::test]
async fn test_http_editor_perform_and_api_state() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-http-test-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();
    let ui_dist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ui/dist");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_with_listener(
        engine.clone(),
        listener,
        if ui_dist.exists() { Some(ui_dist) } else { None },
    ));

    async fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            path, addr
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).await.unwrap();
        buf
    }

    let state_resp = http_get(addr, "/api/state").await;
    assert!(state_resp.starts_with("HTTP/1.1 200"), "state failed: {}", &state_resp[..state_resp.len().min(120)]);
    assert!(state_resp.contains("\"rig\""));

    let root_resp = http_get(addr, "/").await;
    assert!(root_resp.starts_with("HTTP/1.1 200"), "root failed: {}", &root_resp[..root_resp.len().min(120)]);
    assert!(root_resp.contains("RigFoundry"));

    let perf_resp = http_get(addr, "/perform").await;
    assert!(perf_resp.starts_with("HTTP/1.1 200"), "perform failed: {}", &perf_resp[..perf_resp.len().min(120)]);
    assert!(perf_resp.contains("performApp"));

    server.abort();
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
#[ignore = "Requires macOS AudioUnits/VST3 plugins installed locally"]
fn test_bidirectional_au_and_vst3_param_sync() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-sync-test-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();

    // Load cached real macOS plugins from user's RigFoundry storage, or scan on the fly
    let mut cached = Storage::new(Storage::default_root())
        .map(|s| s.load_plugin_catalog())
        .unwrap_or_default();
    if cached.is_empty() {
        cached = rig_plugins::scan_in_process();
    }
    storage.save_plugin_catalog(&cached).unwrap();
    let engine = RigEngine::new(storage).unwrap();
    let catalog = engine.catalog();

    let mut rx = engine.subscribe();

    // Test 1: AudioUnit (Apple AUDelay)
    let au = catalog
        .iter()
        .find(|p| p.format == PluginFormat::Au && p.name.contains("AUDelay"))
        .expect("Apple AUDelay not found in plugins.json");
    engine.load_plugin_into_slot(2, &au.uid, Some(0)).unwrap();

    // Host -> AU in standby mode: must apply immediately & NOT snap back on poll
    engine.set_slot_param(2, 0, 0.77).unwrap();
    let proc_au = engine.slot_processor(2).unwrap();
    assert!((proc_au.lock().get_param(0) - 0.77).abs() < 0.02);
    engine.poll_external_plugin_params();
    assert!((engine.full_state().rig.slots[2].as_ref().unwrap().params[&0] - 0.77).abs() < 0.02);

    // AU floating UI -> Host: mutate plugin directly, wait past 350ms grace window, poll
    std::thread::sleep(Duration::from_millis(400));
    proc_au.lock().set_param(0, 0.25);
    while rx.try_recv().is_ok() {}
    engine.poll_external_plugin_params();
    let mut got_au_sync = false;
    while let Ok(ev) = rx.try_recv() {
        if let ServerEvent::ParamSync { slot: 2, updates } = ev {
            assert!(updates.iter().any(|&(idx, v)| idx == 0 && (v - 0.25).abs() < 0.02));
            got_au_sync = true;
        }
    }
    assert!(got_au_sync, "Expected ParamSync broadcast for AUDelay");
    assert!((engine.full_state().rig.slots[2].as_ref().unwrap().params[&0] - 0.25).abs() < 0.02);
    println!("AUDelay bidirectional sync verified!");

    // Test 2: VST3 (MCompressor or first available VST3 with params)
    if let Some(vst) = catalog
        .iter()
        .find(|p| p.format == PluginFormat::Vst3 && p.name.contains("MCompressor"))
    {
        engine.load_plugin_into_slot(3, &vst.uid, Some(0)).unwrap();
        engine.set_slot_param(3, 0, 0.65).unwrap();
        let proc_vst = engine.slot_processor(3).unwrap();
        assert!((proc_vst.lock().get_param(0) - 0.65).abs() < 0.02);
        std::thread::sleep(Duration::from_millis(400));
        proc_vst.lock().set_param(0, 0.30);
        while rx.try_recv().is_ok() {}
        engine.poll_external_plugin_params();
        let mut got_vst_sync = false;
        while let Ok(ev) = rx.try_recv() {
            if let ServerEvent::ParamSync { slot: 3, updates } = ev {
                assert!(updates.iter().any(|&(idx, v)| idx == 0 && (v - 0.30).abs() < 0.02));
                got_vst_sync = true;
            }
        }
        assert!(got_vst_sync, "Expected ParamSync broadcast for MCompressor VST3");
        assert!((engine.full_state().rig.slots[3].as_ref().unwrap().params[&0] - 0.30).abs() < 0.02);
        println!("MCompressor VST3 bidirectional sync verified!");
    }

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
#[ignore = "Profiles real user saved rigs & macOS plugins; run with -- --ignored --nocapture"]
fn profile_real_rig_switching() {
    use std::time::Instant;

    let real_root = Storage::default_root();
    let real_storage = Storage::new(real_root).unwrap();
    let real_rigs = real_storage.list_rigs().unwrap();
    let cached = real_storage.load_plugin_catalog();

    let tmp = std::env::temp_dir().join(format!("rigfoundry-prof-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    storage.save_plugin_catalog(&cached).unwrap();

    // Copy real rigs into isolated temp storage (read-only on real user data)
    let mut loaded_rigs = Vec::new();
    for summary in &real_rigs {
        if let Ok(mut r) = real_storage.load_rig(&summary.id) {
            storage.save_rig(&mut r).unwrap();
            loaded_rigs.push(r);
        }
    }

    let engine = RigEngine::new(storage).unwrap();
    println!("\n=== Per-Rig Switch Timing ({} rigs) ===", loaded_rigs.len());
    for pass in 1..=2 {
        println!("--- Pass {} ({}) ---", pass, if pass == 1 { "cold" } else { "warm pool + reuse" });
        for r in &loaded_rigs {
            let t0 = Instant::now();
            engine.load_rig_by_id(&r.id).unwrap();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let nslots = r.slots.iter().filter(|s| s.is_some()).count();
            println!("  {:36} ({} slots): {:7.1} ms (pool={})", r.name, nslots, ms, engine.warm_pool_count());
        }
    }

    // Pass 3: Simulate fresh startup on a lightweight rig -> background pre-warm -> first jump to multi-plugin rig!
    let tmp2 = std::env::temp_dir().join(format!("rigfoundry-prof-prewarm-{}", Uuid::new_v4()));
    let storage2 = Storage::new(tmp2.clone()).unwrap();
    storage2.save_plugin_catalog(&cached).unwrap();
    for r in &loaded_rigs {
        let mut rc = r.clone();
        storage2.save_rig(&mut rc).unwrap();
    }
    let eng2 = RigEngine::new(storage2).unwrap();
    if let Some(light) = loaded_rigs.iter().find(|r| r.name.contains("Ambient") || r.name.contains("Classic")) {
        eng2.load_rig_by_id(&light.id).unwrap();
    }
    let t_pw = Instant::now();
    eng2.prewarm_setlist_blocking();
    println!(
        "\n--- Pass 3 (after background setlist pre-warm: {:.1} ms, pool={}) ---",
        t_pw.elapsed().as_secs_f64() * 1000.0,
        eng2.warm_pool_count()
    );
    for r in &loaded_rigs {
        let t0 = Instant::now();
        eng2.load_rig_by_id(&r.id).unwrap();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let nslots = r.slots.iter().filter(|s| s.is_some()).count();
        println!("  {:36} ({} slots): {:7.1} ms (pool={})", r.name, nslots, ms, eng2.warm_pool_count());
    }

    let _ = std::fs::remove_dir_all(tmp);
    let _ = std::fs::remove_dir_all(tmp2);
}

fn write_tiny_wav(path: &std::path::Path) {
    let sr: u32 = 48_000;
    let num_samples: u32 = 1200; // 25ms
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let data_bytes = num_samples * channels as u32 * (bits_per_sample as u32 / 8);
    let riff_size = 36 + data_bytes;
    let mut buf = Vec::with_capacity((riff_size + 8) as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sr.to_le_bytes());
    let byte_rate = sr * channels as u32 * (bits_per_sample as u32 / 8);
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    let block_align = channels * (bits_per_sample / 8);
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&bits_per_sample.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_samples {
        let s = ((i as f32 * 0.05).sin() * 8000.0) as i16;
        buf.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, buf).unwrap();
}

#[tokio::test]
async fn di_loops_recent_seven_and_rename() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-di-test-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let di_dir = storage.di_dir();

    // Create 9 valid DI WAV files in isolated temp storage
    let mut paths = Vec::new();
    for i in 1..=9 {
        let p = di_dir.join(format!("Loop {:02}.wav", i));
        write_tiny_wav(&p);
        paths.push(p.to_string_lossy().to_string());
    }

    let engine = RigEngine::new(storage).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_with_listener(engine.clone(), listener, None));

    async fn http_post(addr: std::net::SocketAddr, path: &str, body: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            path,
            addr,
            body.len(),
            body
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).await.unwrap();
        buf
    }

    // Play all 9 loops in sequence via /api/audio/test-tone
    for p in &paths {
        let payload = serde_json::json!({ "wav_path": p, "active": true }).to_string();
        let resp = http_post(addr, "/api/audio/test-tone", &payload).await;
        assert!(resp.starts_with("HTTP/1.1 200"), "test-tone failed: {}", resp);
    }

    // Recent list must be capped at 7, newest first (Loop 09 down to Loop 03)
    let state = engine.full_state();
    assert_eq!(state.test_style, "custom_wav");
    assert_eq!(state.recent_di_wavs.len(), 7);
    assert_eq!(state.recent_di_wavs[0].name, "Loop 09");
    assert_eq!(state.recent_di_wavs[6].name, "Loop 03");
    assert_eq!(state.test_wav_name.as_deref(), Some("Loop 09"));

    // Playing an older loop promotes it to index 0 without growing past 7
    engine.load_test_wav_file(&paths[4], true).unwrap(); // Loop 05
    let state = engine.full_state();
    assert_eq!(state.recent_di_wavs.len(), 7);
    assert_eq!(state.recent_di_wavs[0].name, "Loop 05");
    assert_eq!(state.recent_di_wavs[1].name, "Loop 09");

    // Rename the active loop ("Loop 05" -> "Funk Strat Riff 112bpm") via HTTP
    let rename_payload = serde_json::json!({
        "path": paths[4],
        "name": "Funk Strat Riff 112bpm"
    })
    .to_string();
    let resp = http_post(addr, "/api/audio/di-files/rename", &rename_payload).await;
    assert!(resp.starts_with("HTTP/1.1 200"), "rename failed: {}", resp);
    let body_str = resp.split("\r\n\r\n").nth(1).unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(body_str).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["name"], "Funk Strat Riff 112bpm");
    let renamed_path = v["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&renamed_path).is_file());
    assert!(!std::path::Path::new(&paths[4]).exists());

    // State reflects renamed active loop and updated recent_di_wavs
    let state = engine.full_state();
    assert_eq!(state.test_wav_name.as_deref(), Some("Funk Strat Riff 112bpm"));
    assert_eq!(state.test_wav_path.as_deref(), Some(renamed_path.as_str()));
    assert_eq!(state.recent_di_wavs[0].name, "Funk Strat Riff 112bpm");
    assert_eq!(state.recent_di_wavs[0].path, renamed_path);

    // Duplicate collision & empty name are rejected cleanly
    assert!(engine.rename_di_wav(&renamed_path, "Loop 09".into()).is_err());
    assert!(engine.rename_di_wav(&renamed_path, "   ".into()).is_err());

    // Delete the active loop via HTTP -> file removed, playback stopped, falls back to Loop 09
    let del_payload = serde_json::json!({ "path": renamed_path }).to_string();
    let del_resp = http_post(addr, "/api/audio/di-files/delete", &del_payload).await;
    assert!(del_resp.starts_with("HTTP/1.1 200"), "delete failed: {}", del_resp);
    assert!(!std::path::Path::new(&renamed_path).exists());
    let state_after_del = engine.full_state();
    assert!(!state_after_del.test_tone);
    assert_eq!(state_after_del.test_wav_name.as_deref(), Some("Loop 09"));
    assert!(state_after_del.recent_di_wavs.iter().all(|d| d.path != renamed_path));

    // Safety guard: deleting a .wav outside RigFoundry's DI folder is refused
    let outside_wav = tmp.join("outside.wav");
    write_tiny_wav(&outside_wav);
    assert!(engine.delete_di_wav(&outside_wav.to_string_lossy()).is_err());
    assert!(outside_wav.is_file());

    server.abort();
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_full_state_never_locks_live_slot_processors() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-lockfree-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    engine.load_plugin_into_slot(0, "builtin:ir_cab", Some(0)).unwrap();
    engine.set_slot_param(0, 0, 0.75).unwrap();

    let proc_arc = engine.slot_processor(0).expect("slot 0 processor should exist");
    // Hold the processor's mutex on THIS thread! If `full_state()` or
    // `poll_external_plugin_params_for_open_guis()` ever touched `proc_arc.lock()`,
    // this would deadlock immediately.
    let _guard = proc_arc.lock();
    let st = engine.full_state();
    engine.poll_external_plugin_params_for_open_guis();
    drop(_guard);

    let rt = st.slot_runtimes[0].as_ref().expect("slot 0 cached runtime should be present");
    assert!(!rt.params.is_empty());
    let p0 = rt.params.iter().find(|p| p.index == 0).unwrap();
    assert!((p0.value - 0.75).abs() < 1e-4, "expected updated param value 0.75, got {}", p0.value);

    // Verify reset_xruns clears telemetry cleanly
    engine.reset_xruns();
    let t = engine.telemetry();
    assert_eq!(t.xruns, 0);
    assert_eq!(t.dsp_overruns, 0);
    assert_eq!(t.lock_skips, 0);
    assert_eq!(t.ring_underruns, 0);

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_new_and_saved_rigs_join_active_setlist_and_prune_on_delete() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-setlist-add-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    let sl = rig_core::Setlist {
        id: "sl-active".into(),
        name: "Active Gig Set".into(),
        rig_ids: vec![engine.full_state().rig.id.clone()],
    };
    engine.save_setlist(sl.clone()).unwrap();
    engine.select_setlist(Some(sl.id.clone()));

    let saved_as = engine.save_rig_as("Saved Into Setlist".into()).unwrap();
    let created = engine.create_new_rig("Created Into Setlist".into()).unwrap();
    let imported = engine.import_rig(rig_core::Rig::new_empty("Imported Into Setlist")).unwrap();

    let st = engine.full_state();
    let active_sl = st.setlists.iter().find(|s| s.id == "sl-active").unwrap();
    assert!(active_sl.rig_ids.contains(&saved_as.id), "save_rig_as should add rig to active setlist");
    assert!(active_sl.rig_ids.contains(&created.id), "create_new_rig should add rig to active setlist");
    assert!(active_sl.rig_ids.contains(&imported.id), "import_rig should add rig to active setlist");

    // Deleting a rig also prunes it from setlists cleanly
    engine.delete_rig(&created.id).unwrap();
    let st2 = engine.full_state();
    let active_sl2 = st2.setlists.iter().find(|s| s.id == "sl-active").unwrap();
    assert!(!active_sl2.rig_ids.contains(&created.id));
    assert!(active_sl2.rig_ids.contains(&saved_as.id));

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_signal_splitter_end_of_chain_auto_room_and_drag_insert() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry-split-dnd-{}", Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // Replicate "TJ Dual Rig Copy": 6 full slots [Comp, Split, NAM_A, NAM_B, Mix, Chorus]
    engine.create_new_rig("Split DnD Test".into()).unwrap();
    // Ensure exactly 6 slots
    while engine.full_state().rig.slots.len() > 6 {
        let last = engine.full_state().rig.slots.len() - 1;
        engine.delete_slot(last).unwrap();
    }
    while engine.full_state().rig.slots.len() < 6 {
        engine.add_slot(None, None).unwrap();
    }
    engine.load_plugin_into_slot(0, "builtin:compressor", Some(0)).unwrap();
    engine.load_plugin_into_slot(1, "builtin:split", Some(0)).unwrap();
    engine.load_plugin_into_slot(2, "builtin:nam", Some(0)).unwrap();
    engine.load_plugin_into_slot(3, "builtin:nam", Some(1)).unwrap();
    engine.load_plugin_into_slot(4, "builtin:mix", Some(0)).unwrap();
    engine.load_plugin_into_slot(5, "builtin:chorus", Some(0)).unwrap();
    // Trim any extra empty slots created if split auto-paired earlier
    engine.compact_slots().unwrap();
    let st0 = engine.full_state();
    assert_eq!(st0.rig.slots.len(), 6);
    assert_eq!(st0.rig.slots[5].as_ref().unwrap().plugin_uid, "builtin:chorus");

    // 1. Add a new slot at the end and place a Signal Splitter there ->
    //    must automatically insert 2 empty slots (Path A & Path B) + companion Signal Mixer!
    let split2_slot = engine.add_slot(None, None).unwrap();
    assert_eq!(split2_slot, 6);
    engine.load_plugin_into_slot(split2_slot, "builtin:split", Some(0)).unwrap();

    let st1 = engine.full_state();
    assert_eq!(st1.rig.slots.len(), 10, "expected Split + 2 empty lanes + Mix");
    assert_eq!(st1.rig.slots[6].as_ref().unwrap().plugin_uid, "builtin:split");
    assert!(st1.rig.slots[7].is_none(), "Path A empty slot should exist");
    assert!(st1.rig.slots[8].is_none(), "Path B empty slot should exist");
    assert_eq!(st1.rig.slots[9].as_ref().unwrap().plugin_uid, "builtin:mix");

    // 2. Drag Dimension Chorus (slot 5) into Path B empty slot (slot 8, lane 1)
    engine.move_slot_ex(5, 8, Some(1), false).unwrap();
    let st2 = engine.full_state();
    assert_eq!(st2.rig.slots[8].as_ref().unwrap().plugin_uid, "builtin:chorus");
    assert_eq!(st2.rig.slots[8].as_ref().unwrap().lane, 1);

    // 3. Compact away empty slots so Split 1 [Split(1), NAM_A(2), NAM_B(3), Mix(4)] has ZERO empties,
    //    then drop Chorus (now inside Split 2) directly onto Split 1's virtual "+" (insert=true, to=4, lane=1)!
    engine.compact_slots().unwrap();
    let st3 = engine.full_state();
    let chorus_idx = st3.rig.slots.iter().position(|s| s.as_ref().map(|b| b.plugin_uid == "builtin:chorus").unwrap_or(false)).unwrap();
    let mix1_idx = st3.rig.slots.iter().position(|s| s.as_ref().map(|b| b.plugin_uid == "builtin:mix").unwrap_or(false)).unwrap();
    let dst = engine.move_slot_ex(chorus_idx, mix1_idx, Some(1), true).unwrap();
    let st4 = engine.full_state();
    assert_eq!(st4.rig.slots[dst].as_ref().unwrap().plugin_uid, "builtin:chorus");
    assert_eq!(st4.rig.slots[dst].as_ref().unwrap().lane, 1);
    assert_eq!(st4.rig.slots[dst + 1].as_ref().unwrap().plugin_uid, "builtin:mix");

    // 4. Swapping NAM_A (lane 0) onto NAM_B (lane 1) swaps BOTH their lanes cleanly
    engine.move_slot_ex(2, 3, Some(1), false).unwrap();
    let st5 = engine.full_state();
    assert_eq!(st5.rig.slots[2].as_ref().unwrap().lane, 0, "swapped-back block should inherit slot 2's lane (0)");
    assert_eq!(st5.rig.slots[3].as_ref().unwrap().lane, 1, "dropped block should take target lane (1)");

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_duplicate_slot_clones_params_and_shifts_right() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry_dup_test_{}", uuid::Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    engine.load_plugin_into_slot(0, "builtin:overdrive", None).unwrap();
    engine.load_plugin_into_slot(1, "builtin:delay", None).unwrap();
    engine.set_slot_param(0, 0, 0.87).unwrap();

    let count_before = engine.full_state().rig.slots.len();
    let dst = engine.duplicate_slot(0).unwrap();
    assert_eq!(dst, 1);

    let st = engine.full_state();
    assert_eq!(st.rig.slots.len(), count_before + 1);
    let orig = st.rig.slots[0].as_ref().unwrap();
    let dup = st.rig.slots[1].as_ref().unwrap();
    let shifted = st.rig.slots[2].as_ref().unwrap();
    assert_eq!(orig.plugin_uid, "builtin:overdrive");
    assert_eq!(dup.plugin_uid, "builtin:overdrive");
    assert!((dup.params.get(&0).copied().unwrap_or(0.0) - 0.87).abs() < 1e-4);
    assert_eq!(shifted.plugin_uid, "builtin:delay");

    // Mutating the duplicate does not mutate the original
    engine.set_slot_param(1, 0, 0.25).unwrap();
    let st2 = engine.full_state();
    assert!((st2.rig.slots[0].as_ref().unwrap().params.get(&0).copied().unwrap_or(0.0) - 0.87).abs() < 1e-4);
    assert!((st2.rig.slots[1].as_ref().unwrap().params.get(&0).copied().unwrap_or(0.0) - 0.25).abs() < 1e-4);

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_copy_and_paste_plugin_across_slots_and_rigs() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry_copypaste_test_{}", uuid::Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // Load overdrive in slot 0 with custom param + strip level, and another overdrive in slot 1
    engine.load_plugin_into_slot(0, "builtin:overdrive", None).unwrap();
    engine.load_plugin_into_slot(1, "builtin:overdrive", None).unwrap();
    engine.set_slot_param(0, 0, 0.91).unwrap();
    let mut strip = rig_core::SlotStrip::default();
    strip.level_db = -4.5;
    engine.set_slot_strip(0, strip).unwrap();

    // Copy slot 0 -> clipboard metadata exposed in full_state
    let copied_name = engine.copy_slot(0).unwrap();
    assert!(!copied_name.is_empty());
    let st_cp = engine.full_state();
    assert_eq!(st_cp.clipboard_plugin_uid.as_deref(), Some("builtin:overdrive"));
    assert_eq!(st_cp.clipboard_plugin_name.as_deref(), Some(copied_name.as_str()));

    // 1. Paste onto same-plugin slot 1 -> fast in-place "settings" mode
    let (dst1, _, mode1) = engine.paste_slot(1, false).unwrap();
    assert_eq!(dst1, 1);
    assert_eq!(mode1, "settings");
    let st1 = engine.full_state();
    let b1 = st1.rig.slots[1].as_ref().unwrap();
    assert!((b1.params.get(&0).copied().unwrap_or(0.0) - 0.91).abs() < 1e-4);
    assert!((b1.strip.level_db - (-4.5)).abs() < 1e-4);

    // 2. Switch to a brand-new rig -> clipboard persists across rigs -> paste into empty slot 0
    let rig2 = engine.create_new_rig("Paste Target Rig".into()).unwrap();
    assert_eq!(engine.full_state().rig.id, rig2.id);
    let (dst2, _, mode2) = engine.paste_slot(0, false).unwrap();
    assert_eq!(dst2, 0);
    assert_eq!(mode2, "replace");
    let st2 = engine.full_state();
    let pasted = st2.rig.slots[0].as_ref().unwrap();
    assert_eq!(pasted.plugin_uid, "builtin:overdrive");
    assert!((pasted.params.get(&0).copied().unwrap_or(0.0) - 0.91).abs() < 1e-4);
    assert!((pasted.strip.level_db - (-4.5)).abs() < 1e-4);

    // 3. Paste After inserts a new slot cleanly
    let len_before = st2.rig.slots.len();
    let (dst3, _, mode3) = engine.paste_slot(0, true).unwrap();
    assert_eq!(dst3, 1);
    assert_eq!(mode3, "insert");
    assert_eq!(engine.full_state().rig.slots.len(), len_before + 1);

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_block_presets_save_apply_rename_delete_and_persist() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry_bpreset_{}", uuid::Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // Load overdrive in slot 0 and dial in custom settings
    engine.load_plugin_into_slot(0, "builtin:overdrive", None).unwrap();
    engine.set_slot_param(0, 0, 0.84).unwrap();
    let mut strip = rig_core::SlotStrip::default();
    strip.level_db = 3.25;
    strip.mix = 0.72;
    engine.set_slot_strip(0, strip).unwrap();

    // Save global Block Preset
    let saved = engine.save_block_preset(0, "Warm Crunch Drive".into()).unwrap();
    assert_eq!(saved.name, "Warm Crunch Drive");
    assert_eq!(saved.plugin_uid, "builtin:overdrive");
    assert!(engine.full_state().block_presets.iter().any(|p| p.id == saved.id));

    // Also load same plugin in slot 1 with different settings -> Apply preset updates in-place ("settings")
    engine.load_plugin_into_slot(1, "builtin:overdrive", None).unwrap();
    engine.set_slot_param(1, 0, 0.15).unwrap();
    let (dst_same, preset_name, mode_same) = engine.apply_block_preset(&saved.id, 1, false).unwrap();
    assert_eq!(dst_same, 1);
    assert_eq!(preset_name, "Warm Crunch Drive");
    assert_eq!(mode_same, "settings");
    let st1 = engine.full_state();
    let b1 = st1.rig.slots[1].as_ref().unwrap();
    assert!((b1.params.get(&0).copied().unwrap_or(0.0) - 0.84).abs() < 1e-4);
    assert!((b1.strip.level_db - 3.25).abs() < 1e-4);
    assert!((b1.strip.mix - 0.72).abs() < 1e-4);
    assert_eq!(b1.preset_name.as_deref(), Some("Warm Crunch Drive"));

    // Reload a fresh engine on the same data dir to verify persistence across restarts & rigs
    drop(engine);
    let storage2 = Storage::new(tmp.clone()).unwrap();
    let engine2 = RigEngine::new(storage2).unwrap();
    assert_eq!(engine2.list_block_presets().len(), 1);
    assert_eq!(engine2.list_block_presets()[0].name, "Warm Crunch Drive");

    // Create a fresh rig -> load preset into empty slot 0 ("replace") and insert after ("insert")
    engine2.create_new_rig("Preset Consumer Rig".into()).unwrap();
    let (dst_rep, _, mode_rep) = engine2.apply_block_preset(&saved.id, 0, false).unwrap();
    assert_eq!(dst_rep, 0);
    assert_eq!(mode_rep, "replace");
    let loaded = engine2.full_state().rig.slots[0].clone().unwrap();
    assert_eq!(loaded.plugin_uid, "builtin:overdrive");
    assert!((loaded.params.get(&0).copied().unwrap_or(0.0) - 0.84).abs() < 1e-4);

    let len_before = engine2.full_state().rig.slots.len();
    let (dst_ins, _, mode_ins) = engine2.apply_block_preset(&saved.id, 0, true).unwrap();
    assert_eq!(dst_ins, 1);
    assert_eq!(mode_ins, "insert");
    assert_eq!(engine2.full_state().rig.slots.len(), len_before + 1);

    // Rename & Delete
    let renamed = engine2.rename_block_preset(&saved.id, "Sweet Lead OD".into()).unwrap();
    assert_eq!(renamed.name, "Sweet Lead OD");
    assert_eq!(engine2.full_state().block_presets[0].name, "Sweet Lead OD");

    engine2.delete_block_preset(&saved.id).unwrap();
    assert!(engine2.full_state().block_presets.is_empty());

    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn test_ui_mode_and_profiles_persist_and_sync_meters() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry_uimode_{}", uuid::Uuid::new_v4()));
    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // Defaults: advanced mode with full controls & meters active
    let st0 = engine.full_state();
    assert_eq!(st0.config.ui_mode, "advanced");
    assert!(!st0.config.ui_profiles.advanced.compact_top_menu);
    assert!(st0.config.ui_profiles.advanced.show_slot_strip);
    assert!(st0.config.ui_profiles.simple.compact_top_menu);
    assert!(!st0.config.ui_profiles.simple.show_slot_strip);
    assert!(!st0.config.ui_profiles.simple.show_meters);
    assert!(engine.is_fast_telemetry_needed());

    // Invalid mode rejected
    assert!(engine.set_ui_config(Some("invalid".into()), None).is_err());

    // Switch to simple mode -> meters DSP telemetry automatically paused
    engine.set_ui_config(Some("simple".into()), None).unwrap();
    assert_eq!(engine.full_state().config.ui_mode, "simple");
    assert!(!engine.is_fast_telemetry_needed());

    // Customize simple profile to re-enable meters & keep strip hidden -> persists across reload
    let mut profiles = engine.full_state().config.ui_profiles;
    profiles.simple.show_meters = true;
    engine.set_ui_config(None, Some(profiles)).unwrap();
    assert!(engine.is_fast_telemetry_needed());

    drop(engine);
    let storage2 = Storage::new(tmp.clone()).unwrap();
    let engine2 = RigEngine::new(storage2).unwrap();
    let st2 = engine2.full_state();
    assert_eq!(st2.config.ui_mode, "simple");
    assert!(st2.config.ui_profiles.simple.show_meters);
    assert!(!st2.config.ui_profiles.simple.show_slot_strip);
    assert!(engine2.is_fast_telemetry_needed());

    let _ = std::fs::remove_dir_all(tmp);
}

fn make_tiny_mono_wav_bytes() -> Vec<u8> {
    // Valid 16-bit PCM mono 48kHz WAV with 16 samples (impulse at sample 0)
    let samples: [i16; 16] = [16000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let data_len = (samples.len() * 2) as u32;
    let riff_len = 36 + data_len;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&48000u32.to_le_bytes());
    out.extend_from_slice(&(48000u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[test]
fn test_consolidated_local_capture_library_portable_paths_and_consolidate() {
    let tmp = std::env::temp_dir().join(format!("rigfoundry_localcap_{}", uuid::Uuid::new_v4()));
    let ext_dir = std::env::temp_dir().join(format!("rigfoundry_extcap_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(ext_dir.join("TonePack")).unwrap();

    let wav_bytes = make_tiny_mono_wav_bytes();
    let ext_wav1 = ext_dir.join("TonePack").join("Greenback412.wav");
    let ext_wav2 = ext_dir.join("TonePack").join("Vintage30.wav");
    std::fs::write(&ext_wav1, &wav_bytes).unwrap();
    let mut wav_bytes_2 = wav_bytes.clone();
    wav_bytes_2[44] = 0x11; // slightly different bytes
    std::fs::write(&ext_wav2, &wav_bytes_2).unwrap();

    let storage = Storage::new(tmp.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // 1. Direct browser upload into subfolder returns portable relative path
    let up = engine
        .upload_capture_file("wav", "UploadedCab.wav".into(), Some("MyCabs".into()), &wav_bytes)
        .unwrap();
    assert_eq!(up["path"].as_str(), Some("irs/MyCabs/UploadedCab.wav"));
    assert!(tmp.join("irs/MyCabs/UploadedCab.wav").is_file());

    // 2. Loading an external file into an IR Cab slot auto-imports it locally with a portable path
    engine.load_plugin_into_slot(0, "builtin:ir_cab", None).unwrap();
    let stored = engine
        .set_slot_file(0, ext_wav1.to_string_lossy().to_string())
        .unwrap();
    assert!(
        stored.starts_with("irs/"),
        "expected portable relative path starting with irs/, got '{}'",
        stored
    );
    assert_eq!(
        engine.full_state().rig.slots[0].as_ref().unwrap().file_path.as_deref(),
        Some(stored.as_str())
    );

    // 3. Import external folder recursively (idempotent deduplication on 2nd run)
    let imp1 = engine
        .import_capture_folder("wav", ext_dir.to_string_lossy().to_string(), Some("ImportedPack".into()))
        .unwrap();
    assert_eq!(imp1["imported"].as_u64(), Some(2));
    let imp2 = engine
        .import_capture_folder("wav", ext_dir.to_string_lossy().to_string(), Some("ImportedPack".into()))
        .unwrap();
    assert_eq!(imp2["imported"].as_u64(), Some(0));
    assert_eq!(imp2["skipped"].as_u64(), Some(2));

    // 4. Simulate a legacy rig on disk holding an external absolute path -> Consolidate rewrites it to portable!
    let mut legacy_rig = rig_core::Rig::new_empty("Legacy iCloud Rig");
    legacy_rig.slots[0] = Some(rig_core::SlotBlock {
        plugin_uid: "builtin:ir_cab".into(),
        name: "Cabinet IR Loader".into(),
        custom_name: None,
        custom_category: None,
        custom_color: None,
        manufacturer: "RigFoundry".into(),
        format: rig_core::PluginFormat::Builtin,
        category: rig_core::PluginCategory::Cab,
        enabled: true,
        lane: 0,
        strip: rig_core::SlotStrip::default(),
        params: std::collections::HashMap::new(),
        pinned_params: Vec::new(),
        param_labels: std::collections::HashMap::new(),
        param_overrides: std::collections::HashMap::new(),
        state_b64: None,
        file_path: Some(ext_wav2.to_string_lossy().to_string()),
        preset_name: None,
    });
    engine.storage.save_rig(&mut legacy_rig).unwrap();

    let cons = engine.consolidate_capture_library(true).unwrap();
    assert!(cons["rigs_updated"].as_u64().unwrap_or(0) >= 1);
    let reloaded = engine.storage.load_rig(&legacy_rig.id).unwrap();
    let rel_path = reloaded.slots[0].as_ref().unwrap().file_path.as_deref().unwrap();
    assert!(
        rel_path.starts_with("irs/"),
        "expected consolidated rig path under irs/, got '{}'",
        rel_path
    );
    assert!(engine.storage.resolve_resource_path(rel_path).is_file());

    // 5. Delete local file succeeds, and traversal outside nam/irs is rejected
    engine.delete_capture_file("irs/MyCabs/UploadedCab.wav".into()).unwrap();
    assert!(!tmp.join("irs/MyCabs/UploadedCab.wav").exists());
    assert!(engine.delete_capture_file("../config.json".into()).is_err());

    let _ = std::fs::remove_dir_all(tmp);
    let _ = std::fs::remove_dir_all(ext_dir);
}

#[test]
fn test_cross_platform_sync_manifest_preview_bundle_and_resource_streaming() {
    let dir_a = std::env::temp_dir().join(format!("rigfoundry_sync_a_{}", uuid::Uuid::new_v4()));
    let dir_b = std::env::temp_dir().join(format!("rigfoundry_sync_b_{}", uuid::Uuid::new_v4()));
    let eng_a = RigEngine::new(Storage::new(dir_a.clone()).unwrap()).unwrap();
    let eng_b = RigEngine::new(Storage::new(dir_b.clone()).unwrap()).unwrap();

    // Persist peer URL on device A
    eng_a.set_sync_peer_url(Some("http://192.168.4.65:8787/".into())).unwrap();
    assert_eq!(eng_a.full_state().config.sync_peer_url.as_deref(), Some("http://192.168.4.65:8787"));

    // Populate device A with a local IR, a custom rig referencing it, and a Block Preset
    let wav = make_tiny_mono_wav_bytes();
    let up = eng_a
        .upload_capture_file("wav", "FloorCab.wav".into(), Some("SyncPack".into()), &wav)
        .unwrap();
    let rel_ir = up["path"].as_str().unwrap().to_string();
    assert_eq!(rel_ir, "irs/SyncPack/FloorCab.wav");

    let rig_a = eng_a.create_new_rig("Touring Lead Rig".into()).unwrap();
    eng_a.load_plugin_into_slot(0, "builtin:overdrive", None).unwrap();
    eng_a.set_slot_param(0, 0, 0.77).unwrap();
    eng_a.load_plugin_into_slot(1, "builtin:ir_cab", None).unwrap();
    eng_a.set_slot_file(1, rel_ir.clone()).unwrap();
    eng_a.save_current_rig().unwrap();
    eng_a.save_block_preset(0, "Touring OD Preset".into()).unwrap();

    // Manifest & dry-run compatibility preview on device B
    let manifest_a = eng_a.build_sync_manifest();
    assert!(manifest_a.resources.iter().any(|r| r.path == rel_ir));
    let preview = eng_b.preview_sync_manifest(&manifest_a);
    let rig_prev = preview.rigs.iter().find(|r| r.id == rig_a.id).expect("rig in preview");
    assert_eq!(rig_prev.change, "new");
    assert_eq!(rig_prev.compatibility, "ready");
    assert!(preview.missing_resources.contains(&rel_ir));

    // Stream missing resource from A -> B
    let bytes = eng_a.read_sync_resource(&rel_ir).unwrap();
    assert_eq!(bytes, wav);
    let (clean_p, _, written1) = eng_b.write_sync_resource(&rel_ir, &bytes).unwrap();
    assert_eq!(clean_p, rel_ir);
    assert!(written1);
    // Second write of identical bytes is deduplicated
    let (_, _, written2) = eng_b.write_sync_resource(&rel_ir, &bytes).unwrap();
    assert!(!written2);

    // Export bundle from A and import into B
    let bundle = eng_a
        .export_rig_bundle(rig_server::sync::SyncExportOpts {
            rig_ids: Some(vec![rig_a.id.clone()]),
            include_setlists: true,
            include_block_presets: true,
            include_global_eq: true,
            include_resources: true,
        })
        .unwrap();
    assert_eq!(bundle.rigs.len(), 1);
    assert_eq!(bundle.resources.len(), 1);

    let imp = eng_b
        .import_rig_bundle(rig_server::sync::SyncImportRequest {
            bundle,
            auto_map_plugins: true,
            overwrite_existing: true,
            substitutions: Vec::new(),
        })
        .unwrap();
    assert_eq!(imp.rigs_added, 1);
    assert_eq!(imp.block_presets_synced, 1);
    assert!(eng_b.full_state().rigs.iter().any(|r| r.id == rig_a.id));
    assert!(eng_b.list_block_presets().iter().any(|p| p.name == "Touring OD Preset"));

    // Subsequent preview on B now reports rig as "same" and zero missing resources!
    let preview2 = eng_b.preview_sync_manifest(&manifest_a);
    let rig_prev2 = preview2.rigs.iter().find(|r| r.id == rig_a.id).unwrap();
    assert_eq!(rig_prev2.change, "same");
    assert!(preview2.missing_resources.is_empty());

    let _ = std::fs::remove_dir_all(dir_a);
    let _ = std::fs::remove_dir_all(dir_b);
}

#[test]
fn test_cross_platform_plugin_substitution_rules_preview_import_and_persist() {
    let dir_a = std::env::temp_dir().join(format!("rigfoundry-sub-a-{}", Uuid::new_v4()));
    let dir_b = std::env::temp_dir().join(format!("rigfoundry-sub-b-{}", Uuid::new_v4()));
    let storage_a = Storage::new(dir_a.clone()).unwrap();
    let storage_b = Storage::new(dir_b.clone()).unwrap();
    let eng_a = RigEngine::new(storage_a).unwrap();
    let eng_b = RigEngine::new(storage_b).unwrap();

    // Create a rig on device A containing a macOS-only AU plugin (with macOS "Vendor: Name" prefix!)
    let mut rig = eng_a.create_new_rig("Mac AU Rig".to_string()).unwrap();
    let mut au_block = rig_core::SlotBlock {
        plugin_uid: "au:CosmicVerb".into(),
        name: "Acme Audio, LLC: CosmicVerb".into(),
        custom_name: None,
        custom_category: None,
        custom_color: None,
        manufacturer: "Acme Audio".into(),
        format: rig_core::PluginFormat::Au,
        category: rig_core::PluginCategory::Reverb,
        enabled: true,
        lane: 0,
        strip: rig_core::SlotStrip::default(),
        params: std::collections::HashMap::new(),
        pinned_params: Vec::new(),
        param_labels: std::collections::HashMap::new(),
        param_overrides: std::collections::HashMap::new(),
        state_b64: Some("AQID".into()),
        file_path: None,
        preset_name: None,
    };
    au_block.params.insert(0, 0.77);
    rig.slots[0] = Some(au_block);
    eng_a.storage.save_rig(&mut rig).unwrap();

    // Without rules, device B reports the rig as "partial" with CosmicVerb missing
    let manifest_a = eng_a.build_sync_manifest();
    let p_before = eng_b.preview_sync_manifest(&manifest_a);
    let r_before = p_before.rigs.iter().find(|r| r.id == rig.id).unwrap();
    assert_eq!(r_before.compatibility, "partial");
    assert_eq!(r_before.plugin_checks[0].status, "missing");

    // Save a substitution rule on device B: CosmicVerb -> builtin:reverb (Studio Plate)
    let saved = eng_b
        .set_sync_substitutions(vec![rig_core::PluginSubstitutionRule {
            source_name: "CosmicVerb".into(),
            source_format: None,
            target_uid: "builtin:reverb".into(),
            target_name: String::new(),
            target_format: None,
        }])
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].target_name, "Studio Plate");
    assert_eq!(saved[0].target_format, Some(rig_core::PluginFormat::Builtin));

    // Preview now reports "mapped" with via_rule = true!
    let p_after = eng_b.preview_sync_manifest(&manifest_a);
    let r_after = p_after.rigs.iter().find(|r| r.id == rig.id).unwrap();
    assert_eq!(r_after.compatibility, "mapped");
    assert_eq!(r_after.plugin_checks[0].status, "mapped");
    assert!(r_after.plugin_checks[0].via_rule);
    assert_eq!(
        r_after.plugin_checks[0].mapped_to_uid.as_deref(),
        Some("builtin:reverb")
    );

    // Import bundle into B: slot 0 is rewritten cleanly to Studio Plate with cleared incompatible state/params
    let bundle = eng_a
        .export_rig_bundle(rig_server::sync::SyncExportOpts {
            rig_ids: Some(vec![rig.id.clone()]),
            include_setlists: false,
            include_block_presets: false,
            include_global_eq: false,
            include_resources: false,
        })
        .unwrap();
    let imp = eng_b
        .import_rig_bundle(rig_server::sync::SyncImportRequest {
            bundle,
            auto_map_plugins: true,
            overwrite_existing: true,
            substitutions: Vec::new(),
        })
        .unwrap();
    assert_eq!(imp.rigs_added, 1);
    assert_eq!(imp.plugins_mapped, 1);
    assert!(imp.missing_plugins.is_empty());

    let imported = eng_b.storage.load_rig(&rig.id).unwrap();
    let b0 = imported.slots[0].as_ref().expect("slot 0 substituted");
    assert_eq!(b0.plugin_uid, "builtin:reverb");
    assert_eq!(b0.name, "Studio Plate");
    assert_eq!(b0.format, rig_core::PluginFormat::Builtin);
    assert!(b0.state_b64.is_none());
    assert!(b0.params.is_empty());

    // Persistence check: reload engine B from disk and verify substitution rule persisted
    let eng_b_reloaded = RigEngine::new(Storage::new(dir_b.clone()).unwrap()).unwrap();
    assert_eq!(eng_b_reloaded.get_sync_substitutions().len(), 1);
    assert_eq!(eng_b_reloaded.get_sync_substitutions()[0].target_uid, "builtin:reverb");

    let _ = std::fs::remove_dir_all(dir_a);
    let _ = std::fs::remove_dir_all(dir_b);
}

#[test]
fn test_quick_slot_footswitch_midi_learn_reuses_global_cc_and_auto_expands_to_16() {
    let dir = std::env::temp_dir().join(format!("rigfoundry-quickfs-{}", Uuid::new_v4()));
    let storage = Storage::new(dir.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // Start with a fresh rig where all 6 default footswitches are unassigned ("none")
    engine.create_new_rig("Quick FS Rig".to_string()).unwrap();

    // Load plugins into slots 0, 1, 2
    engine.load_plugin_into_slot(0, "builtin:compressor", Some(0)).unwrap();
    engine.load_plugin_into_slot(1, "builtin:overdrive", Some(0)).unwrap();
    engine.load_plugin_into_slot(2, "builtin:chorus", Some(0)).unwrap();

    // Pre-populate a global MIDI binding CC 24 -> FS 4 (index 3)
    engine.add_midi_binding(
        rig_core::MidiTrigger::Cc { channel: 1, controller: 24 },
        rig_core::MidiTarget::Footswitch { index: 3 },
    );

    // 1. Quick-learn slot 0 with a brand-new CC 21 -> picks FS 1 (index 0) and binds CC 21 -> FS 1
    engine.start_midi_learn(rig_core::MidiTarget::QuickSlotFootswitch { slot: 0 });
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 21 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC21".into(),
    });
    let st1 = engine.full_state();
    assert!(st1.midi_learn_target.is_none());
    assert_eq!(st1.rig.footswitches[0].mode, "stomp");
    assert_eq!(st1.rig.footswitches[0].target_slot, Some(0));
    assert!(st1.config.midi_bindings.iter().any(|b| {
        b.trigger == rig_core::MidiTrigger::Cc { channel: 1, controller: 21 }
            && b.target == rig_core::MidiTarget::Footswitch { index: 0 }
    }));

    // 2. Quick-learn slot 1 with CC 24 (already globally bound to FS 4) -> reuses FS 4 without breaking global binding!
    engine.start_midi_learn(rig_core::MidiTarget::QuickSlotFootswitch { slot: 1 });
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 24 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC24".into(),
    });
    let st2 = engine.full_state();
    assert_eq!(st2.rig.footswitches[3].mode, "stomp");
    assert_eq!(st2.rig.footswitches[3].target_slot, Some(1));
    assert_eq!(st2.rig.footswitches[0].target_slot, Some(0));

    // 3. Fill all 6 default footswitches and quick-learn slot 2 with CC 30 -> auto-expands to 7 (up to 16!)
    let mut full6 = st2.rig.footswitches.clone();
    for fs in &mut full6 {
        if fs.mode == "none" {
            fs.mode = "stomp".into();
            fs.target_slot = Some(0);
        }
    }
    engine.set_footswitches_and_pedals(full6, None);
    assert_eq!(engine.full_state().rig.footswitches.len(), 6);

    engine.start_midi_learn(rig_core::MidiTarget::QuickSlotFootswitch { slot: 2 });
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 30 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC30".into(),
    });
    let st3 = engine.full_state();
    assert_eq!(st3.rig.footswitches.len(), 7);
    assert_eq!(st3.rig.footswitches[6].mode, "stomp");
    assert_eq!(st3.rig.footswitches[6].target_slot, Some(2));

    // 4. Verify up to 16 footswitches are supported and clamped at MAX_FOOTSWITCHES (16)
    let bank16 = rig_core::FootswitchAssignment::default_bank(16);
    engine.set_footswitches_and_pedals(bank16, None);
    assert_eq!(engine.full_state().rig.footswitches.len(), 16);

    // MIDI CC for stomp footswitches maps CC == 0 -> OFF and CC > 0 -> ON directly!
    engine.start_midi_learn(rig_core::MidiTarget::QuickSlotFootswitch { slot: 2 });
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 30 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC30".into(),
    });
    // CC 30 = 0 -> slot 2 OFF (bypassed)
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 30 },
        raw_value: 0,
        value: 0.0,
        description: "Ch1 CC30 (0)".into(),
    });
    assert!(!engine.full_state().rig.slots[2].as_ref().unwrap().enabled);
    // Repeated CC 30 = 0 stays OFF
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 30 },
        raw_value: 0,
        value: 0.0,
        description: "Ch1 CC30 (0)".into(),
    });
    assert!(!engine.full_state().rig.slots[2].as_ref().unwrap().enabled);
    // CC 30 > 0 -> slot 2 ON (enabled)
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 30 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC30 (127)".into(),
    });
    assert!(engine.full_state().rig.slots[2].as_ref().unwrap().enabled);

    // Direct SlotBypass MIDI CC also maps CC == 0 -> OFF and CC > 0 -> ON
    engine.add_midi_binding(
        rig_core::MidiTrigger::Cc { channel: 1, controller: 31 },
        rig_core::MidiTarget::SlotBypass { slot: 1 },
    );
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 31 },
        raw_value: 0,
        value: 0.0,
        description: "Ch1 CC31 (0)".into(),
    });
    assert!(!engine.full_state().rig.slots[1].as_ref().unwrap().enabled);
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 31 },
        raw_value: 64,
        value: 64.0 / 127.0,
        description: "Ch1 CC31 (64)".into(),
    });
    assert!(engine.full_state().rig.slots[1].as_ref().unwrap().enabled);

    // 5. Verify MIDI Learn & Toggle for Tuner updates tuner_active cleanly (show -> hide)
    assert!(!engine.full_state().tuner_active);
    engine.start_midi_learn(rig_core::MidiTarget::TunerToggle);
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 60 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC60".into(),
    });
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 60 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC60".into(),
    });
    assert!(engine.full_state().tuner_active, "MIDI CC 60 should open Tuner");
    engine.handle_midi_event(rig_audio::MidiEventMsg {
        trigger: rig_core::MidiTrigger::Cc { channel: 1, controller: 60 },
        raw_value: 127,
        value: 1.0,
        description: "Ch1 CC60".into(),
    });
    assert!(!engine.full_state().tuner_active, "Second MIDI CC 60 press should close Tuner");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_draft_autosave_recovery_and_discard() {
    let dir = std::env::temp_dir().join(format!("rigfoundry-draft-test-{}", Uuid::new_v4()));
    let storage = Storage::new(dir.clone()).unwrap();
    let engine = RigEngine::new(storage.clone()).unwrap();

    // Create two clean rigs so we can test switching back and forth.
    let rig_a = engine.create_new_rig("Draft Rig A".into()).unwrap();
    let rig_b = engine.create_new_rig("Draft Rig B".into()).unwrap();
    engine.load_rig_by_id(&rig_a.id).unwrap();

    let st0 = engine.full_state();
    assert!(!st0.history.dirty);
    assert!(st0.history.draft_saved_at.is_none());
    assert!(!st0.history.restored_from_draft);
    assert!(storage.load_rig_draft(&rig_a.id).unwrap().is_none());

    // 1. Editing Rig A marks dirty and immediately autosaves a draft WITHOUT mutating committed .rig.json.
    engine.load_plugin_into_slot(0, "builtin:ir_cab", Some(0)).unwrap();
    engine.set_tempo(142.0);
    engine.flush_pending_draft(true);

    let st_dirty = engine.full_state();
    assert!(st_dirty.history.dirty);
    assert!(st_dirty.history.draft_saved_at.is_some());
    assert!(
        st_dirty.rigs.iter().find(|r| r.id == rig_a.id).unwrap().has_draft,
        "Rig summary should flag has_draft"
    );

    let committed = storage.load_rig(&rig_a.id).unwrap();
    assert!(committed.slots[0].is_none(), "Committed .rig.json must remain untouched until explicit Save");
    assert!((committed.tempo_bpm - 120.0).abs() < 0.01);

    let draft_on_disk = storage.load_rig_draft(&rig_a.id).unwrap().expect("Draft file must exist");
    assert_eq!(draft_on_disk.slots[0].as_ref().unwrap().plugin_uid, "builtin:ir_cab");
    assert!((draft_on_disk.tempo_bpm - 142.0).abs() < 0.01);

    // 2. Restarting RigEngine automatically recovers the draft with Undo/A-B pointing at saved original.
    drop(engine);
    let engine2 = RigEngine::new(storage.clone()).unwrap();
    let st_rec = engine2.full_state();
    assert_eq!(st_rec.rig.id, rig_a.id);
    assert!(st_rec.history.dirty);
    assert!(st_rec.history.restored_from_draft);
    assert!(st_rec.history.can_undo);
    assert_eq!(st_rec.rig.slots[0].as_ref().unwrap().plugin_uid, "builtin:ir_cab");
    assert!((st_rec.rig.tempo_bpm - 142.0).abs() < 0.01);

    // 3. Keeping draft while switching to Rig B preserves Rig A's draft, and switching back restores it.
    engine2.load_rig_with_options(&rig_b.id, false).unwrap();
    assert_eq!(engine2.full_state().rig.id, rig_b.id);
    assert!(!engine2.full_state().history.dirty);
    assert!(storage.load_rig_draft(&rig_a.id).unwrap().is_some());

    engine2.load_rig_with_options(&rig_a.id, false).unwrap();
    assert!(engine2.full_state().history.dirty);
    assert!(engine2.full_state().history.restored_from_draft);
    assert!((engine2.full_state().rig.tempo_bpm - 142.0).abs() < 0.01);

    // 4. Undoing all the way back to saved original clears dirty & removes draft file.
    engine2.undo();
    assert!(!engine2.full_state().history.dirty);
    assert!(storage.load_rig_draft(&rig_a.id).unwrap().is_none());

    // Redo restores dirty and re-persists draft; then Discard & Switch to Rig B deletes Rig A's draft.
    engine2.redo();
    assert!(engine2.full_state().history.dirty);
    assert!(storage.load_rig_draft(&rig_a.id).unwrap().is_some());

    engine2.load_rig_with_options(&rig_b.id, true).unwrap();
    assert!(
        storage.load_rig_draft(&rig_a.id).unwrap().is_none(),
        "Discard & Switch must delete outgoing draft"
    );

    // 5. Edit Rig B, then discard_active_draft reverts DSP & deletes draft.
    engine2.set_tempo(155.0);
    engine2.flush_pending_draft(true);
    assert!(engine2.full_state().history.dirty);
    assert!(storage.load_rig_draft(&rig_b.id).unwrap().is_some());

    engine2.discard_active_draft().unwrap();
    let st_rev = engine2.full_state();
    assert!(!st_rev.history.dirty);
    assert!(!st_rev.history.restored_from_draft);
    assert!((st_rev.rig.tempo_bpm - 120.0).abs() < 0.01);
    assert!(storage.load_rig_draft(&rig_b.id).unwrap().is_none());

    // 6. Edit Rig B and Save commits .rig.json and deletes draft.
    engine2.set_tempo(134.0);
    engine2.flush_pending_draft(true);
    assert!(storage.load_rig_draft(&rig_b.id).unwrap().is_some());

    engine2.save_current_rig().unwrap();
    let st_saved = engine2.full_state();
    assert!(!st_saved.history.dirty);
    assert!(st_saved.history.draft_saved_at.is_none());
    assert!(storage.load_rig_draft(&rig_b.id).unwrap().is_none());
    assert!((storage.load_rig(&rig_b.id).unwrap().tempo_bpm - 134.0).abs() < 0.01);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_slot_custom_label_rename_footswitch_sync_and_reset() {
    let dir = std::env::temp_dir().join(format!("rigfoundry-slot-label-{}", Uuid::new_v4()));
    let storage = Storage::new(dir.clone()).unwrap();
    let engine = RigEngine::new(storage.clone()).unwrap();

    let rig = engine.create_new_rig("Pedalboard Labels".into()).unwrap();
    engine.load_plugin_into_slot(0, "builtin:nam", Some(0)).unwrap();

    // Assign FS 1 as a stomp for Slot 0 with default plugin name
    let mut fs = engine.full_state().rig.footswitches;
    fs[0].mode = "stomp".into();
    fs[0].target_slot = Some(0);
    fs[0].label = engine.full_state().rig.slots[0].as_ref().unwrap().name.clone();
    engine.set_footswitches(fs);

    // Rename Slot 0 to "Morning Glory" with Overdrive/Distortion icon + custom amber color
    let disp = engine
        .set_slot_appearance(
            0,
            Some("  Morning Glory  ".into()),
            Some(rig_core::PluginCategory::Distortion),
            Some("#f59e0b".into()),
        )
        .unwrap();
    assert_eq!(disp, "Morning Glory");

    let st = engine.full_state();
    let blk = st.rig.slots[0].as_ref().unwrap();
    assert_eq!(blk.custom_name.as_deref(), Some("Morning Glory"));
    assert_eq!(blk.custom_category, Some(rig_core::PluginCategory::Distortion));
    assert_eq!(blk.display_category(), rig_core::PluginCategory::Distortion);
    assert_eq!(blk.custom_color.as_deref(), Some("#f59e0b"));
    assert_eq!(blk.display_name(), "Morning Glory");
    assert_eq!(blk.name, "Tube Amp / NAM", "Canonical plugin name must stay intact");
    assert_eq!(
        st.rig.footswitches[0].label, "Morning Glory",
        "Stomp footswitch label should sync to custom slot label"
    );

    // Save & reload preserves custom_name, custom_category, and custom_color
    engine.save_current_rig().unwrap();
    let saved = storage.load_rig(&rig.id).unwrap();
    let s0 = saved.slots[0].as_ref().unwrap();
    assert_eq!(s0.custom_name.as_deref(), Some("Morning Glory"));
    assert_eq!(s0.custom_category, Some(rig_core::PluginCategory::Distortion));
    assert_eq!(s0.custom_color.as_deref(), Some("#f59e0b"));

    // Reset appearance clears custom label, icon, and color cleanly
    let reset_disp = engine.set_slot_appearance(0, None, None, None).unwrap();
    assert_eq!(reset_disp, "Tube Amp / NAM");
    let st2 = engine.full_state();
    let b2 = st2.rig.slots[0].as_ref().unwrap();
    assert!(b2.custom_name.is_none());
    assert!(b2.custom_category.is_none());
    assert!(b2.custom_color.is_none());
    assert_eq!(st2.rig.footswitches[0].label, "Tube Amp / NAM");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_space_convolution_reverb_preview_library_and_sync() {
    let dir = std::env::temp_dir().join(format!("rigfoundry-space-conv-{}", Uuid::new_v4()));
    let storage = Storage::new(dir.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    engine.create_new_rig("Space Convolution Rig".into()).unwrap();
    engine.load_plugin_into_slot(0, "builtin:conv_reverb", Some(0)).unwrap();

    let st = engine.full_state();
    let rt = st.slot_runtimes[0].as_ref().expect("slot 0 runtime");
    assert_eq!(rt.params.len(), 15);
    assert_eq!(rt.params[12].name, "Mod");
    assert_eq!(rt.params[13].name, "Mod Rate");
    assert_eq!(rt.params[14].name, "Trails");
    let pv = rt.ir_preview.as_ref().expect("Space Convolution should expose ir_preview");
    assert!(!pv.is_external);
    assert!(pv.source_name.contains("Large Hall"));
    assert_eq!(pv.peaks_l.len(), 128);

    // Switch built-in space to Combo Spring (index 3 / 6) -> preview updates immediately
    engine.set_slot_param(0, 0, 3.0 / 6.0).unwrap();
    let pv2 = engine.full_state().slot_runtimes[0]
        .as_ref()
        .unwrap()
        .ir_preview
        .clone()
        .unwrap();
    assert!(pv2.source_name.contains("Combo Spring"));

    // Switch built-in space to Another World (index 6 / 6) -> preview updates immediately
    engine.set_slot_param(0, 0, 1.0).unwrap();
    let pv_aw = engine.full_state().slot_runtimes[0]
        .as_ref()
        .unwrap()
        .ir_preview
        .clone()
        .unwrap();
    assert!(pv_aw.source_name.contains("Another World"));
    assert!(pv_aw.duration_secs > 8.0);

    // Upload a reverb IR into reverbs/, verify library & sync manifest discover it, and load it
    let wav = make_tiny_mono_wav_bytes();
    let up = engine
        .upload_capture_file("reverb", "HallTail.wav".into(), Some("Halls".into()), &wav)
        .unwrap();
    let rel_path = up["path"].as_str().unwrap().to_string();
    assert_eq!(rel_path, "reverbs/Halls/HallTail.wav");

    let lib = engine.list_capture_library(Some("reverb"));
    assert!(
        lib["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"].as_str() == Some("reverbs/Halls/HallTail.wav"))
    );
    let manifest = engine.build_sync_manifest();
    assert!(manifest.resources.iter().any(|r| r.path == "reverbs/Halls/HallTail.wav"));

    let stored = engine.set_slot_file(0, rel_path.clone()).unwrap();
    assert_eq!(stored, "reverbs/Halls/HallTail.wav");
    engine.save_current_rig().unwrap();

    // Verify full bundle export/import & direct resource streaming for reverbs/
    let streamed = engine.read_sync_resource(&rel_path).unwrap();
    assert_eq!(streamed, wav);
    let bundle = engine
        .export_rig_bundle(rig_server::sync::SyncExportOpts {
            rig_ids: Some(vec![engine.full_state().rig.id]),
            include_setlists: false,
            include_block_presets: false,
            include_global_eq: false,
            include_resources: true,
        })
        .unwrap();
    assert!(
        bundle.resources.iter().any(|r| r.path == "reverbs/Halls/HallTail.wav"),
        "reverbs/ resource must be embedded in exported bundle"
    );
    let dir_peer = std::env::temp_dir().join(format!("rigfoundry-space-peer-{}", Uuid::new_v4()));
    let peer = RigEngine::new(Storage::new(dir_peer.clone()).unwrap()).unwrap();
    let imp = peer
        .import_rig_bundle(rig_server::sync::SyncImportRequest {
            bundle,
            auto_map_plugins: true,
            overwrite_existing: true,
            substitutions: Vec::new(),
        })
        .unwrap();
    assert_eq!(imp.rigs_added, 1);
    assert_eq!(imp.resources_written, 1);
    let _ = std::fs::remove_dir_all(dir_peer);

    let pv_ext = engine.full_state().slot_runtimes[0]
        .as_ref()
        .unwrap()
        .ir_preview
        .clone()
        .unwrap();
    assert!(pv_ext.is_external);
    assert_eq!(pv_ext.source_name, "HallTail.wav");

    // Clearing file returns cleanly to Built-In Space
    engine.set_slot_file(0, String::new()).unwrap();
    let pv_back = engine.full_state().slot_runtimes[0]
        .as_ref()
        .unwrap()
        .ir_preview
        .clone()
        .unwrap();
    assert!(!pv_back.is_external);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_midi_cc_tap_tempo_four_taps_and_single_shot_zero() {
    use rig_audio::MidiEventMsg;
    use rig_core::{MidiTarget, MidiTrigger};

    let dir = std::env::temp_dir().join(format!("rigfoundry-midi-tap-{}", Uuid::new_v4()));
    let storage = Storage::new(dir.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    engine.create_new_rig("Tap Tempo Rig".into()).unwrap();
    engine.load_plugin_into_slot(0, "builtin:delay", Some(0)).unwrap();
    engine.set_slot_param(0, 5, 1.0).unwrap(); // Tempo Sync ON
    engine.set_slot_param(0, 6, 5.0 / 18.0).unwrap(); // 1/4 note

    // 1. MIDI Learn CC 64 -> TapTempo
    engine.start_midi_learn(MidiTarget::TapTempo);
    let cc64_press = MidiEventMsg {
        trigger: MidiTrigger::Cc { channel: 1, controller: 64 },
        value: 1.0,
        raw_value: 127,
        description: "Ch 1 CC 64 (127)".into(),
    };
    let cc64_release = MidiEventMsg {
        trigger: MidiTrigger::Cc { channel: 1, controller: 64 },
        value: 0.0,
        raw_value: 0,
        description: "Ch 1 CC 64 (0)".into(),
    };
    engine.handle_midi_event(cc64_press.clone());
    assert!(engine.full_state().midi_learn_target.is_none());
    assert!(engine
        .full_state()
        .config
        .midi_bindings
        .iter()
        .any(|b| matches!(b.target, MidiTarget::TapTempo)));

    // 2. Tap 4 times at ~300 ms intervals (~200 BPM), with momentary raw_value=0 releases ignored!
    for tap in 0..4 {
        engine.handle_midi_event(cc64_press.clone());
        std::thread::sleep(std::time::Duration::from_millis(45));
        engine.handle_midi_event(cc64_release.clone());
        if tap < 3 {
            std::thread::sleep(std::time::Duration::from_millis(255));
        }
    }
    let bpm1 = engine.full_state().rig.tempo_bpm;
    assert!(
        (175.0..=225.0).contains(&bpm1),
        "Expected ~200 BPM from 4x 300ms CC taps (ignoring val=0 release), got {}",
        bpm1
    );

    // 3. Test single-shot CC value=0 controller on a fresh engine (no prior >0 event)
    let dir2 = std::env::temp_dir().join(format!("rigfoundry-midi-tap0-{}", Uuid::new_v4()));
    let engine2 = RigEngine::new(Storage::new(dir2.clone()).unwrap()).unwrap();
    engine2.add_midi_binding(
        MidiTrigger::Cc { channel: 1, controller: 64 },
        MidiTarget::TapTempo,
    );
    for tap in 0..3 {
        engine2.handle_midi_event(cc64_release.clone());
        if tap < 2 {
            std::thread::sleep(std::time::Duration::from_millis(350));
        }
    }
    let bpm2 = engine2.full_state().rig.tempo_bpm;
    assert!(
        (150.0..=195.0).contains(&bpm2),
        "Expected ~171 BPM from single-shot CC val=0 taps, got {}",
        bpm2
    );

    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

#[test]
fn test_starter_rigs_auto_select_default_di_loops() {
    let dir = std::env::temp_dir().join(format!("rigfoundry-default-di-{}", Uuid::new_v4()));
    let storage = Storage::new(dir.clone()).unwrap();
    let engine = RigEngine::new(storage).unwrap();

    // First starter rig ("63 AC30 Crunch") auto-selects Short Rhythm.wav on startup
    let st1 = engine.full_state();
    assert_eq!(st1.rig.name, "63 AC30 Crunch");
    assert_eq!(st1.test_wav_name.as_deref(), Some("Short Rhythm"));

    // Switching to "65 Deluxe Ambient" auto-selects Slow Ambient.wav
    let ambient = st1
        .rigs
        .iter()
        .find(|r| r.name == "65 Deluxe Ambient")
        .expect("65 Deluxe Ambient starter rig")
        .id
        .clone();
    engine.load_rig_by_id(&ambient).unwrap();
    let st2 = engine.full_state();
    assert_eq!(st2.rig.name, "65 Deluxe Ambient");
    assert_eq!(st2.test_wav_name.as_deref(), Some("Slow Ambient"));

    // Switching back to "63 AC30 Crunch" restores Short Rhythm.wav
    engine.load_rig_by_id(&st1.rig.id).unwrap();
    let st3 = engine.full_state();
    assert_eq!(st3.test_wav_name.as_deref(), Some("Short Rhythm"));

    // User can bind another DI loop as the rig's default (normalized to portable di/...), save, and clear it
    let finger_abs = dir.join("di").join("Finger Slop.wav").to_string_lossy().to_string();
    let stored = engine.set_rig_default_di(Some(finger_abs)).unwrap();
    assert_eq!(stored.as_deref(), Some("di/Finger Slop.wav"));
    assert_eq!(engine.full_state().rig.default_di_wav.as_deref(), Some("di/Finger Slop.wav"));
    assert_eq!(engine.full_state().test_wav_name.as_deref(), Some("Finger Slop"));

    let cleared = engine.set_rig_default_di(None).unwrap();
    assert_eq!(cleared, None);
    assert_eq!(engine.full_state().rig.default_di_wav, None);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "Inspects parameter metadata on installed host AU/VST3 plugins"]
fn inspect_real_plugin_param_types() {
    let real_storage = Storage::new(Storage::default_root()).unwrap();
    let cached = real_storage.load_plugin_catalog();
    let host = rig_plugins::PluginHost::new(cached.clone());

    for desc in cached.iter().filter(|p| p.format != rig_core::PluginFormat::Builtin).take(4) {
            println!("\n=== {} [{}] ===", desc.name, desc.format.label());
            match host.load_processor(&desc.uid, 48000.0, 128) {
                Ok((_, proc)) => {
                    for p in proc.parameters().into_iter().take(20) {
                        println!(
                            "  [{:2}] {:20} kind={:10} unit={:8} range=[{:.1}..{:.1}] disp={:?} choices({}): {:?}",
                            p.index,
                            p.name,
                            p.kind,
                            p.unit,
                            p.min,
                            p.max,
                            p.display_value,
                            p.value_strings.len(),
                            p.value_strings.iter().take(6).collect::<Vec<_>>()
                        );
                    }
                }
                Err(e) => println!("  Load failed: {}", e),
            }
        }
}
