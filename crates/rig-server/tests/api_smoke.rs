use rig_core::Storage;
use rig_server::RigEngine;
use uuid::Uuid;

#[test]
fn test_engine_rig_lifecycle_and_scenes() {
    let tmp = std::env::temp_dir().join(format!("rigbuilder-test-{}", Uuid::new_v4()));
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
    let saved = engine.save_rig_as("Stage Lead Test".into()).unwrap();
    assert_eq!(saved.name, "Stage Lead Test");
    assert!(engine.full_state().rigs.iter().any(|r| r.id == saved.id));

    let _ = std::fs::remove_dir_all(tmp);
}
