use crate::model::{
    AppConfig, BlockPreset, FootswitchAssignment, PluginCategory, PluginDescriptor, PluginFormat,
    Rig, RoutingTopology, SceneSlotState, Setlist, SlotBlock, SlotStrip,
};
use anyhow::{Context, Result};
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// File-based storage manager for RigBuilder rigs, setlists, plugin catalog & config.
#[derive(Debug, Clone)]
pub struct Storage {
    root: PathBuf,
}

impl Storage {
    pub fn default_root() -> PathBuf {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("RigBuilder")
    }

    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("rigs"))?;
        fs::create_dir_all(root.join("setlists"))?;
        fs::create_dir_all(root.join("block_presets"))?;
        fs::create_dir_all(root.join("irs"))?;
        fs::create_dir_all(root.join("nam"))?;
        fs::create_dir_all(root.join("di"))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn irs_dir(&self) -> PathBuf {
        self.root.join("irs")
    }

    pub fn nam_dir(&self) -> PathBuf {
        self.root.join("nam")
    }

    pub fn di_dir(&self) -> PathBuf {
        self.root.join("di")
    }

    fn rigs_dir(&self) -> PathBuf {
        self.root.join("rigs")
    }

    fn setlists_dir(&self) -> PathBuf {
        self.root.join("setlists")
    }

    fn block_presets_dir(&self) -> PathBuf {
        self.root.join("block_presets")
    }

    fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }

    fn plugins_path(&self) -> PathBuf {
        self.root.join("plugins.json")
    }

    pub fn load_config(&self) -> AppConfig {
        match fs::read_to_string(self.config_path()) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
            Err(_) => AppConfig::default(),
        }
    }

    pub fn save_config(&self, cfg: &AppConfig) -> Result<()> {
        let json = serde_json::to_string_pretty(cfg)?;
        fs::write(self.config_path(), json)?;
        Ok(())
    }

    pub fn load_plugin_catalog(&self) -> Vec<PluginDescriptor> {
        match fs::read_to_string(self.plugins_path()) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    pub fn save_plugin_catalog(&self, plugins: &[PluginDescriptor]) -> Result<()> {
        let json = serde_json::to_string_pretty(plugins)?;
        fs::write(self.plugins_path(), json)?;
        Ok(())
    }

    pub fn list_rigs(&self) -> Result<Vec<Rig>> {
        let mut rigs = Vec::new();
        for entry in fs::read_dir(self.rigs_dir())? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(mut rig) = serde_json::from_str::<Rig>(&content) {
                        rig.normalize();
                        rigs.push(rig);
                    }
                }
            }
        }
        rigs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(rigs)
    }

    pub fn load_rig(&self, id: &str) -> Result<Rig> {
        let path = self.rigs_dir().join(format!("{}.rig.json", id));
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read rig {}", path.display()))?;
        let mut rig: Rig = serde_json::from_str(&content)?;
        rig.normalize();
        Ok(rig)
    }

    pub fn save_rig(&self, rig: &mut Rig) -> Result<()> {
        rig.normalize();
        rig.updated_at = Utc::now();
        let path = self.rigs_dir().join(format!("{}.rig.json", rig.id));
        let json = serde_json::to_string_pretty(rig)?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn delete_rig(&self, id: &str) -> Result<()> {
        let path = self.rigs_dir().join(format!("{}.rig.json", id));
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn list_setlists(&self) -> Result<Vec<Setlist>> {
        let mut list = Vec::new();
        for entry in fs::read_dir(self.setlists_dir())? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(sl) = serde_json::from_str::<Setlist>(&content) {
                        list.push(sl);
                    }
                }
            }
        }
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(list)
    }

    pub fn save_setlist(&self, setlist: &Setlist) -> Result<()> {
        let path = self.setlists_dir().join(format!("{}.setlist.json", setlist.id));
        let json = serde_json::to_string_pretty(setlist)?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn delete_setlist(&self, id: &str) -> Result<()> {
        let path = self.setlists_dir().join(format!("{}.setlist.json", id));
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn validate_preset_id(id: &str) -> Result<&str> {
        let trimmed = id.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
        {
            anyhow::bail!("Invalid block preset id");
        }
        Ok(trimmed)
    }

    pub fn list_block_presets(&self) -> Result<Vec<BlockPreset>> {
        let dir = self.block_presets_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut list = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(p) = serde_json::from_str::<BlockPreset>(&content) {
                        list.push(p);
                    }
                }
            }
        }
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(list)
    }

    pub fn load_block_preset(&self, id: &str) -> Result<BlockPreset> {
        let id = Self::validate_preset_id(id)?;
        let path = self.block_presets_dir().join(format!("{}.preset.json", id));
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read block preset {}", path.display()))?;
        let preset: BlockPreset = serde_json::from_str(&content)?;
        Ok(preset)
    }

    pub fn save_block_preset(&self, preset: &BlockPreset) -> Result<()> {
        let id = Self::validate_preset_id(&preset.id)?;
        let dir = self.block_presets_dir();
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.preset.json", id));
        let json = serde_json::to_string_pretty(preset)?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn delete_block_preset(&self, id: &str) -> Result<()> {
        let id = Self::validate_preset_id(id)?;
        let path = self.block_presets_dir().join(format!("{}.preset.json", id));
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Seed starter rigs on first launch so the signal chain feels alive immediately.
    pub fn ensure_starter_data(&self) -> Result<Rig> {
        let existing = self.list_rigs()?;
        if let Some(first) = existing.into_iter().next() {
            return Ok(first);
        }

        let mut rig1 = Rig::new_empty("Classic Crunch Studio");
        rig1.color = "#f59e0b".into();
        rig1.tempo_bpm = 112.0;
        rig1.routing = RoutingTopology::Straight;
        rig1.slots[0] = Some(SlotBlock {
            plugin_uid: "builtin:compressor".into(),
            name: "Optical Comp".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Dynamics,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([(0, 0.35), (1, 0.4), (2, 0.5)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig1.slots[1] = Some(SlotBlock {
            plugin_uid: "builtin:overdrive".into(),
            name: "Tube Screamer".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Distortion,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([(0, 0.45), (1, 0.55), (2, 0.6)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig1.slots[2] = Some(SlotBlock {
            plugin_uid: "builtin:eq3".into(),
            name: "Tone Shaper EQ".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Eq,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([(0, 0.52), (1, 0.56), (2, 0.54)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig1.slots[4] = Some(SlotBlock {
            plugin_uid: "builtin:delay".into(),
            name: "Tape Echo".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Delay,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 0.32, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.42), (1, 0.38), (2, 0.55)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig1.slots[8] = Some(SlotBlock {
            plugin_uid: "builtin:chorus".into(),
            name: "Dimension Chorus".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Modulation,
            enabled: false,
            lane: 0,
            strip: SlotStrip { mix: 0.5, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.3), (1, 0.5)]),
            pinned_params: vec![0, 1],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig1.slots[10] = Some(SlotBlock {
            plugin_uid: "builtin:reverb".into(),
            name: "Studio Plate".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Reverb,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 0.25, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.55), (1, 0.45)]),
            pinned_params: vec![0, 1],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig1.footswitches = vec![
            FootswitchAssignment {
                index: 0,
                label: "CLEAN".into(),
                color: "#3ddc97".into(),
                mode: "scene".into(),
                target_slot: None,
                scene_slots: HashMap::from([
                    (0, SceneSlotState::On),
                    (1, SceneSlotState::Off),
                    (4, SceneSlotState::On),
                    (8, SceneSlotState::On),
                    (10, SceneSlotState::On),
                ]),
            },
            FootswitchAssignment {
                index: 1,
                label: "CRUNCH".into(),
                color: "#f59e0b".into(),
                mode: "scene".into(),
                target_slot: None,
                scene_slots: HashMap::from([
                    (0, SceneSlotState::On),
                    (1, SceneSlotState::On),
                    (4, SceneSlotState::Off),
                    (8, SceneSlotState::Off),
                    (10, SceneSlotState::On),
                ]),
            },
            FootswitchAssignment {
                index: 2,
                label: "LEAD".into(),
                color: "#ef4444".into(),
                mode: "scene".into(),
                target_slot: None,
                scene_slots: HashMap::from([
                    (0, SceneSlotState::On),
                    (1, SceneSlotState::On),
                    (4, SceneSlotState::On),
                    (8, SceneSlotState::Off),
                    (10, SceneSlotState::On),
                ]),
            },
            FootswitchAssignment {
                index: 3,
                label: "DRIVE".into(),
                color: "#f59e0b".into(),
                mode: "stomp".into(),
                target_slot: Some(1),
                scene_slots: HashMap::new(),
            },
            FootswitchAssignment {
                index: 4,
                label: "DELAY".into(),
                color: "#3ddc97".into(),
                mode: "stomp".into(),
                target_slot: Some(4),
                scene_slots: HashMap::new(),
            },
            FootswitchAssignment {
                index: 5,
                label: "CHORUS".into(),
                color: "#3b82f6".into(),
                mode: "stomp".into(),
                target_slot: Some(8),
                scene_slots: HashMap::new(),
            },
        ];
        self.save_rig(&mut rig1)?;

        let mut rig2 = Rig::new_empty("Ambient Clean Swell");
        rig2.color = "#3b82f6".into();
        rig2.tempo_bpm = 74.0;
        rig2.routing = RoutingTopology::Straight;
        rig2.slots[0] = Some(SlotBlock {
            plugin_uid: "builtin:compressor".into(),
            name: "Optical Comp".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Dynamics,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([(0, 0.5), (1, 0.5), (2, 0.55)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig2.slots[3] = Some(SlotBlock {
            plugin_uid: "builtin:chorus".into(),
            name: "Dimension Chorus".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Modulation,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 0.45, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.25), (1, 0.6)]),
            pinned_params: vec![0, 1],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig2.slots[4] = Some(SlotBlock {
            plugin_uid: "builtin:delay".into(),
            name: "Tape Echo".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Delay,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 0.4, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.55), (1, 0.5), (2, 0.45)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        rig2.slots[5] = Some(SlotBlock {
            plugin_uid: "builtin:reverb".into(),
            name: "Studio Plate".into(),
            manufacturer: "RigBuilder".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Reverb,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 0.45, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.78), (1, 0.4)]),
            pinned_params: vec![0, 1],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
        });
        self.save_rig(&mut rig2)?;

        let setlist = Setlist {
            id: Uuid::new_v4().to_string(),
            name: "My Live Set".into(),
            rig_ids: vec![rig1.id.clone(), rig2.id.clone()],
        };
        self.save_setlist(&setlist)?;

        Ok(rig1)
    }
}
