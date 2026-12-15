use crate::model::{
    AppConfig, BlockPreset, FootswitchAssignment, PluginCategory, PluginDescriptor, PluginFormat,
    Rig, RoutingTopology, SceneSlotState, Setlist, SlotBlock, SlotStrip,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// File-based storage manager for RigFoundry rigs, setlists, plugin catalog & config.
#[derive(Debug, Clone)]
pub struct Storage {
    root: PathBuf,
}

impl Storage {
    pub fn default_root() -> PathBuf {
        let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        let root = base.join("RigFoundry");
        let legacy = base.join("RigBuilder");
        if !root.exists() && legacy.exists() {
            let _ = fs::rename(&legacy, &root);
        }
        root
    }

    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("rigs"))?;
        fs::create_dir_all(root.join("drafts"))?;
        fs::create_dir_all(root.join("setlists"))?;
        fs::create_dir_all(root.join("block_presets"))?;
        fs::create_dir_all(root.join("irs"))?;
        fs::create_dir_all(root.join("reverbs"))?;
        fs::create_dir_all(root.join("nam"))?;
        fs::create_dir_all(root.join("di"))?;
        fs::create_dir_all(root.join("plugins").join("vst3"))?;
        fs::create_dir_all(root.join("plugins").join("lv2"))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn irs_dir(&self) -> PathBuf {
        self.root.join("irs")
    }

    pub fn reverbs_dir(&self) -> PathBuf {
        self.root.join("reverbs")
    }

    pub fn nam_dir(&self) -> PathBuf {
        self.root.join("nam")
    }

    pub fn di_dir(&self) -> PathBuf {
        self.root.join("di")
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }

    pub fn vst3_plugins_dir(&self) -> PathBuf {
        self.root.join("plugins").join("vst3")
    }

    pub fn lv2_plugins_dir(&self) -> PathBuf {
        self.root.join("plugins").join("lv2")
    }

    fn rigs_dir(&self) -> PathBuf {
        self.root.join("rigs")
    }

    pub fn drafts_dir(&self) -> PathBuf {
        self.root.join("drafts")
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
        let _ = self.delete_rig_draft(id);
        Ok(())
    }

    fn validate_rig_id(id: &str) -> Result<&str> {
        let trimmed = id.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
        {
            anyhow::bail!("Invalid rig id");
        }
        Ok(trimmed)
    }

    fn draft_path(&self, id: &str) -> Result<PathBuf> {
        let id = Self::validate_rig_id(id)?;
        Ok(self.drafts_dir().join(format!("{}.draft.json", id)))
    }

    /// Atomically persist an autosaved draft for a rig without modifying its committed `.rig.json`.
    pub fn save_rig_draft(&self, rig: &Rig) -> Result<DateTime<Utc>> {
        let mut copy = rig.clone();
        copy.normalize();
        let ts = Utc::now();
        copy.updated_at = ts;
        let dir = self.drafts_dir();
        fs::create_dir_all(&dir)?;
        let path = self.draft_path(&copy.id)?;
        let tmp = dir.join(format!("{}.draft.json.tmp", copy.id));
        let json = serde_json::to_string_pretty(&copy)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &path)?;
        Ok(ts)
    }

    /// Load an autosaved draft for `id` if one exists on disk.
    pub fn load_rig_draft(&self, id: &str) -> Result<Option<Rig>> {
        let path = self.draft_path(id)?;
        if !path.exists() {
            return Ok(None);
        }
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read rig draft {}", path.display()))?;
        let mut rig: Rig = serde_json::from_str(&content)?;
        rig.normalize();
        Ok(Some(rig))
    }

    /// Remove an autosaved draft for `id` if present.
    pub fn delete_rig_draft(&self, id: &str) -> Result<()> {
        let path = self.draft_path(id)?;
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Return the set of rig IDs that currently have an autosaved draft on disk.
    pub fn list_draft_rig_ids(&self) -> HashSet<String> {
        let mut ids = HashSet::new();
        let Ok(entries) = fs::read_dir(self.drafts_dir()) else {
            return ids;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if let Some(id) = s.strip_suffix(".draft.json") {
                if !id.is_empty() {
                    ids.insert(id.to_string());
                }
            }
        }
        ids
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

    /// Sanitizes an optional relative subfolder path (e.g. `"Tone Junkie/AC30"`), stripping
    /// leading/trailing separators and rejecting traversal segments (`..`).
    pub fn sanitize_rel_subpath(raw: &str) -> PathBuf {
        let mut out = PathBuf::new();
        for part in raw.replace('\\', "/").split('/') {
            let p = part.trim();
            if p.is_empty() || p == "." || p == ".." {
                continue;
            }
            out.push(p);
        }
        out
    }

    /// Returns a forward-slash portable relative path (`"nam/..."` or `"irs/..."`) if `path`
    /// lies inside RigFoundry's local `nam/` or `irs/` library directories.
    pub fn to_portable_resource_path(&self, path: &Path) -> Option<String> {
        let root_canon = fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let p_canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let rel = p_canon
            .strip_prefix(&root_canon)
            .or_else(|_| path.strip_prefix(&self.root))
            .ok()?;
        let mut comps: Vec<String> = Vec::new();
        for c in rel.components() {
            match c {
                std::path::Component::Normal(os) => comps.push(os.to_string_lossy().to_string()),
                _ => return None,
            }
        }
        if comps.len() >= 2
            && (comps[0] == "nam" || comps[0] == "irs" || comps[0] == "reverbs")
        {
            Some(comps.join("/"))
        } else {
            None
        }
    }

    /// Returns true if `stored` is already a portable relative local resource (`nam/...`, `irs/...`, or `reverbs/...`)
    /// or an absolute path located inside this storage's local resource folders.
    pub fn is_local_resource_path(&self, stored: &str) -> bool {
        let trimmed = stored.trim();
        if trimmed.is_empty() {
            return false;
        }
        let norm = trimmed.replace('\\', "/");
        if (norm.starts_with("nam/") || norm.starts_with("irs/") || norm.starts_with("reverbs/"))
            && !norm.contains("..")
        {
            return true;
        }
        let p = PathBuf::from(trimmed);
        p.is_absolute() && self.to_portable_resource_path(&p).is_some()
    }

    fn find_file_by_name_in(dir: &Path, target_name: &str, depth: usize) -> Option<PathBuf> {
        if depth > 8 || !dir.is_dir() {
            return None;
        }
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if let Some(found) = Self::find_file_by_name_in(&p, target_name, depth + 1) {
                    return Some(found);
                }
            } else if p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case(target_name))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
        None
    }

    /// Resolves a stored resource path (portable relative `nam/...` or `irs/...`, or legacy
    /// absolute path) to an absolute path on disk. If a legacy absolute path is missing
    /// (e.g. moved across machines or evicted from iCloud), falls back to matching by filename
    /// inside RigFoundry's local `nam/` or `irs/` folders.
    pub fn resolve_resource_path(&self, stored: &str) -> PathBuf {
        let trimmed = stored.trim();
        if trimmed.is_empty() {
            return PathBuf::new();
        }
        let norm = trimmed.replace('\\', "/");
        if norm.starts_with("nam/") || norm.starts_with("irs/") || norm.starts_with("reverbs/") {
            let clean = Self::sanitize_rel_subpath(&norm);
            return self.root.join(clean);
        }
        let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
            dirs::home_dir()
                .map(|h| h.join(rest))
                .unwrap_or_else(|| PathBuf::from(trimmed))
        } else {
            PathBuf::from(trimmed)
        };
        if expanded.is_file() {
            return expanded;
        }
        // Smart cross-machine fallback: locate by filename in local nam/ or irs/
        if let Some(fname) = expanded.file_name().and_then(|n| n.to_str()) {
            let ext = expanded
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            let search_dirs: Vec<PathBuf> = if ext == "nam" {
                vec![self.nam_dir()]
            } else if matches!(ext.as_str(), "sdir" | "aif" | "aiff" | "aifc") {
                vec![self.reverbs_dir()]
            } else if ext == "wav" {
                vec![self.irs_dir(), self.reverbs_dir()]
            } else {
                Vec::new()
            };
            for dir in search_dirs {
                if let Some(found) = Self::find_file_by_name_in(&dir, fname, 0) {
                    return found;
                }
            }
        }
        expanded
    }

    fn resource_dest_root(&self, kind: &str) -> Result<(&'static str, PathBuf)> {
        match kind.to_ascii_lowercase().as_str() {
            "nam" => Ok(("nam", self.nam_dir())),
            "wav" | "ir" => Ok(("irs", self.irs_dir())),
            "reverb" | "sdir" | "aif" | "aiff" => Ok(("reverbs", self.reverbs_dir())),
            other => anyhow::bail!("Unsupported capture kind '{}'", other),
        }
    }

    fn write_dedup_resource(
        &self,
        kind: &str,
        filename: &str,
        subfolder: Option<&str>,
        bytes: &[u8],
    ) -> Result<(String, bool)> {
        let (prefix, base_dir) = self.resource_dest_root(kind)?;

        // Clean filename (basename only, no path separators)
        let raw_name = Path::new(filename)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .trim();
        if raw_name.is_empty() || raw_name.starts_with('.') {
            anyhow::bail!("Invalid file name '{}'", filename);
        }
        let stem = Path::new(raw_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("capture")
            .trim();
        let raw_ext = Path::new(raw_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        let ext = raw_ext.to_ascii_lowercase();
        let out_ext: String = if prefix == "nam" {
            if ext != "nam" {
                anyhow::bail!("Expected a .nam file, got '{}'", raw_name);
            }
            "nam".into()
        } else if prefix == "reverbs" {
            if !matches!(ext.as_str(), "wav" | "aif" | "aiff" | "aifc" | "sdir") {
                anyhow::bail!(
                    "Expected a .wav, .aif, .aiff, or .SDIR reverb IR file, got '{}'",
                    raw_name
                );
            }
            if ext == "sdir" {
                "SDIR".into()
            } else {
                ext.clone()
            }
        } else {
            if ext != "wav" {
                anyhow::bail!("Expected a .wav file, got '{}'", raw_name);
            }
            "wav".into()
        };

        let sub = subfolder.map(Self::sanitize_rel_subpath).unwrap_or_default();
        let target_dir = if sub.as_os_str().is_empty() {
            base_dir.clone()
        } else {
            base_dir.join(&sub)
        };
        fs::create_dir_all(&target_dir)?;

        // Check exact name first; deduplicate if different content exists
        for idx in 1..=999usize {
            let candidate_name = if idx == 1 {
                format!("{}.{}", stem, out_ext)
            } else {
                format!("{}_{}.{}", stem, idx, out_ext)
            };
            let candidate = target_dir.join(&candidate_name);
            if candidate.exists() {
                if let Ok(existing_meta) = fs::metadata(&candidate) {
                    if existing_meta.len() == bytes.len() as u64 {
                        if let Ok(existing_bytes) = fs::read(&candidate) {
                            if existing_bytes == bytes {
                                let rel = self
                                    .to_portable_resource_path(&candidate)
                                    .unwrap_or_else(|| format!("{}/{}", prefix, candidate_name));
                                return Ok((rel, false));
                            }
                        }
                    }
                }
                continue;
            }
            fs::write(&candidate, bytes)?;
            let rel = self
                .to_portable_resource_path(&candidate)
                .unwrap_or_else(|| format!("{}/{}", prefix, candidate_name));
            return Ok((rel, true));
        }
        anyhow::bail!("Too many duplicate filenames for '{}'", raw_name)
    }

    /// Copies an external `.nam` or `.wav` file into RigFoundry's local `nam/` or `irs/` folder.
    /// Returns `(portable_relative_path, copied_new_file)`. If the file is already inside local
    /// storage, returns its portable relative path with `copied = false`.
    pub fn import_resource_file(
        &self,
        kind: &str,
        src: &Path,
        subfolder: Option<&str>,
    ) -> Result<(String, bool)> {
        if let Some(existing_rel) = self.to_portable_resource_path(src) {
            return Ok((existing_rel, false));
        }
        let bytes = fs::read(src)
            .with_context(|| format!("Failed to read capture file '{}'", src.display()))?;
        let fname = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("Invalid source file name"))?;
        self.write_dedup_resource(kind, fname, subfolder, &bytes)
    }

    /// Saves uploaded `.nam` or `.wav` bytes directly into RigFoundry's local `nam/` or `irs/` folder.
    pub fn save_uploaded_resource(
        &self,
        kind: &str,
        filename: &str,
        subfolder: Option<&str>,
        bytes: &[u8],
    ) -> Result<(String, bool)> {
        if bytes.is_empty() {
            anyhow::bail!("Uploaded file is empty");
        }
        self.write_dedup_resource(kind, filename, subfolder, bytes)
    }

    /// Deletes a `.nam` or `.wav` file strictly inside RigFoundry's local `nam/` or `irs/` folders.
    pub fn delete_local_resource(&self, stored: &str) -> Result<String> {
        let resolved = self.resolve_resource_path(stored);
        let portable = self
            .to_portable_resource_path(&resolved)
            .ok_or_else(|| anyhow::anyhow!("Only files inside RigFoundry's local library can be deleted"))?;
        let fname = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&portable)
            .to_string();
        if resolved.is_file() {
            fs::remove_file(&resolved)?;
        }
        // Clean up empty nested subfolders inside nam/, irs/, or reverbs/
        let stop_nam = fs::canonicalize(self.nam_dir()).unwrap_or_else(|_| self.nam_dir());
        let stop_irs = fs::canonicalize(self.irs_dir()).unwrap_or_else(|_| self.irs_dir());
        let stop_reverbs = fs::canonicalize(self.reverbs_dir()).unwrap_or_else(|_| self.reverbs_dir());
        let mut parent = resolved.parent().map(|p| p.to_path_buf());
        while let Some(dir) = parent {
            let dir_c = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if dir_c == stop_nam || dir_c == stop_irs || dir_c == stop_reverbs {
                break;
            }
            if fs::read_dir(&dir).map(|mut it| it.next().is_none()).unwrap_or(false) {
                let _ = fs::remove_dir(&dir);
                parent = dir.parent().map(|p| p.to_path_buf());
            } else {
                break;
            }
        }
        Ok(fname)
    }

    /// Locate the bundled `starter/` directory containing default `.nam`, cab `.wav` IR,
    /// and reverb convolution `.wav` assets across macOS `.app` bundles, Linux deployments,
    /// and local dev checkouts.
    pub fn discover_starter_assets_dir() -> Option<PathBuf> {
        if let Ok(env_dir) = std::env::var("RIGFOUNDRY_STARTER_DIR") {
            let p = PathBuf::from(env_dir);
            if p.is_dir() {
                return Some(p);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                // macOS .app bundle: Contents/MacOS/<bin> -> Contents/Resources/starter
                if let Some(contents_dir) = exe_dir.parent() {
                    let mac_res = contents_dir.join("Resources").join("starter");
                    if mac_res.is_dir() {
                        return Some(mac_res);
                    }
                }
                // Linux / standalone binary sibling: <app_dir>/starter
                let sibling = exe_dir.join("starter");
                if sibling.is_dir() {
                    return Some(sibling);
                }
            }
        }
        // Workspace dev checkout fallback
        let cwd_starter = PathBuf::from("assets").join("starter");
        if cwd_starter.is_dir() {
            return Some(cwd_starter);
        }
        let manifest_starter = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("starter");
        if manifest_starter.is_dir() {
            return Some(manifest_starter);
        }
        None
    }

    /// One-time copy of bundled starter `.nam`, `.wav` IR, reverb convolution, and DI loop assets
    /// into `<root>/{irs,nam,reverbs,di}` on first launch. Existing user files are never overwritten,
    /// and marker files ensure files intentionally deleted later are not recreated.
    pub fn seed_starter_assets_from(&self, starter_dir: &Path) -> Result<usize> {
        if !starter_dir.is_dir() {
            return Ok(0);
        }

        fn copy_missing_tree(src: &Path, dst: &Path, copied: &mut usize) -> Result<()> {
            if !src.is_dir() {
                return Ok(());
            }
            fs::create_dir_all(dst)?;
            for entry in fs::read_dir(src)? {
                let entry = entry?;
                let name = entry.file_name();
                if name.to_string_lossy().starts_with('.') {
                    continue;
                }
                let src_path = entry.path();
                let dst_path = dst.join(&name);
                if src_path.is_dir() {
                    copy_missing_tree(&src_path, &dst_path, copied)?;
                } else if src_path.is_file() && !dst_path.exists() {
                    fs::copy(&src_path, &dst_path).with_context(|| {
                        format!(
                            "Failed to copy starter asset {} -> {}",
                            src_path.display(),
                            dst_path.display()
                        )
                    })?;
                    *copied += 1;
                }
            }
            Ok(())
        }

        let mut copied = 0usize;
        let marker = self.root.join(".starter_assets_seeded_v1");
        if !marker.exists() {
            for sub in ["irs", "nam", "reverbs"] {
                let src_sub = starter_dir.join(sub);
                if src_sub.is_dir() {
                    copy_missing_tree(&src_sub, &self.root.join(sub), &mut copied)?;
                }
            }
            let _ = fs::write(&marker, b"1\n");
        }

        let di_marker = self.root.join(".starter_di_seeded_v1");
        if !di_marker.exists() {
            let src_di = starter_dir.join("di");
            if src_di.is_dir() {
                copy_missing_tree(&src_di, &self.root.join("di"), &mut copied)?;
            }
            let _ = fs::write(&di_marker, b"1\n");
        }

        Ok(copied)
    }

    /// Seed starter assets & starter rigs on first launch so the signal chain feels alive immediately.
    pub fn ensure_starter_data(&self) -> Result<Rig> {
        if let Some(starter_dir) = Self::discover_starter_assets_dir() {
            let _ = self.seed_starter_assets_from(&starter_dir);
        }
        let existing = self.list_rigs()?;
        if let Some(first) = existing.into_iter().next() {
            return Ok(first);
        }

        let mut rig1 = Rig::new_empty("63 AC30 Crunch");
        rig1.color = "#f59e0b".into();
        rig1.tempo_bpm = 112.0;
        rig1.routing = RoutingTopology::Straight;
        rig1.slots[0] = Some(SlotBlock {
            plugin_uid: "builtin:compressor".into(),
            name: "Optical Comp".into(),
            manufacturer: "RigFoundry".into(),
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
            custom_name: None,
            custom_category: None,
            custom_color: None,
        });
        rig1.slots[1] = Some(SlotBlock {
            plugin_uid: "builtin:nam".into(),
            name: "Tube Amp / NAM".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Amp,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([
                (0, 0.40),
                (1, 0.50),
                (2, 0.50),
                (3, 0.50),
                (4, 0.75),
                (5, 1.0),
            ]),
            pinned_params: vec![0, 1, 2, 3, 4],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: Some("nam/MG OD.nam".into()),
            preset_name: None,
            custom_name: Some("MG OD".into()),
            custom_category: Some(PluginCategory::Distortion),
            custom_color: None,
        });
        rig1.slots[2] = Some(SlotBlock {
            plugin_uid: "builtin:nam".into(),
            name: "Tube Amp / NAM".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Amp,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([
                (0, 0.40),
                (1, 0.50),
                (2, 0.52),
                (3, 0.52),
                (4, 0.62),
                (5, 1.0),
            ]),
            pinned_params: vec![0, 1, 2, 3, 4],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: Some("nam/63 AC30 NC.nam".into()),
            preset_name: None,
            custom_name: Some("63 AC30 NC".into()),
            custom_category: None,
            custom_color: None,
        });
        rig1.slots[3] = Some(SlotBlock {
            plugin_uid: "builtin:ir_cab".into(),
            name: "IR Cab Loader".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Cab,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([(0, 0.15), (1, 0.45), (2, 0.50)]),
            pinned_params: vec![0, 1, 2],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: Some("irs/GB25.wav".into()),
            preset_name: None,
            custom_name: Some("GB25 Cab".into()),
            custom_category: None,
            custom_color: None,
        });
        rig1.slots[5] = Some(SlotBlock {
            plugin_uid: "builtin:chorus".into(),
            name: "Dimension Chorus".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Modulation,
            enabled: false,
            lane: 0,
            strip: SlotStrip { mix: 0.45, ..SlotStrip::default() },
            params: HashMap::from([(0, 0.30), (1, 0.50)]),
            pinned_params: vec![0, 1],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
            custom_name: None,
            custom_category: None,
            custom_color: None,
        });
        rig1.slots[6] = Some(SlotBlock {
            plugin_uid: "builtin:delay".into(),
            name: "Tape Echo".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Delay,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 1.0, ..SlotStrip::default() },
            params: HashMap::from([
                (0, 0.24),
                (1, 0.38),
                (2, 0.55),
                (3, 0.30),
                (4, 0.22),
                (5, 0.0),
                (6, 5.0 / 18.0),
                (7, 0.5),
                (8, 1.0),
            ]),
            pinned_params: vec![0, 1, 2, 3, 4, 5, 6],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
            custom_name: None,
            custom_category: None,
            custom_color: None,
        });
        rig1.slots[8] = Some(SlotBlock {
            plugin_uid: "builtin:conv_reverb".into(),
            name: "Space Convolution".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Reverb,
            enabled: false,
            lane: 0,
            strip: SlotStrip { mix: 1.0, ..SlotStrip::default() },
            params: HashMap::from([
                (0, 0.0),
                (1, 0.28),
                (2, 0.06),
                (3, 1.0),
                (4, 0.20),
                (5, 0.55),
                (6, 0.667),
                (7, 0.0),
                (8, 0.50),
                (9, 12.0 / 18.0),
                (10, 12.0 / 18.0),
                (11, 0.0),
                (12, 0.15),
                (13, 0.38),
                (14, 1.0),
            ]),
            pinned_params: vec![1, 2, 3, 4, 5, 11, 12],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: Some("reverbs/Convolutions/Spacee.wav".into()),
            preset_name: None,
            custom_name: Some("Spacee Reverb".into()),
            custom_category: None,
            custom_color: None,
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
                    (2, SceneSlotState::On),
                    (3, SceneSlotState::On),
                    (5, SceneSlotState::On),
                    (6, SceneSlotState::On),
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
                    (2, SceneSlotState::On),
                    (3, SceneSlotState::On),
                    (5, SceneSlotState::Off),
                    (6, SceneSlotState::Off),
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
                    (2, SceneSlotState::On),
                    (3, SceneSlotState::On),
                    (5, SceneSlotState::Off),
                    (6, SceneSlotState::On),
                ]),
            },
            FootswitchAssignment {
                index: 3,
                label: "MG OD".into(),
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
                target_slot: Some(6),
                scene_slots: HashMap::new(),
            },
            FootswitchAssignment {
                index: 5,
                label: "CHORUS".into(),
                color: "#3b82f6".into(),
                mode: "stomp".into(),
                target_slot: Some(5),
                scene_slots: HashMap::new(),
            },
        ];
        self.save_rig(&mut rig1)?;

        let mut rig2 = Rig::new_empty("65 Deluxe Ambient");
        rig2.color = "#3b82f6".into();
        rig2.tempo_bpm = 74.0;
        rig2.routing = RoutingTopology::Straight;
        rig2.slots[0] = Some(SlotBlock {
            plugin_uid: "builtin:compressor".into(),
            name: "Optical Comp".into(),
            manufacturer: "RigFoundry".into(),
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
            custom_name: None,
            custom_category: None,
            custom_color: None,
        });
        rig2.slots[1] = Some(SlotBlock {
            plugin_uid: "builtin:nam".into(),
            name: "Tube Amp / NAM".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Amp,
            enabled: true,
            lane: 0,
            strip: SlotStrip::default(),
            params: HashMap::from([
                (0, 0.38),
                (1, 0.50),
                (2, 0.50),
                (3, 0.52),
                (4, 0.62),
                (5, 1.0),
            ]),
            pinned_params: vec![0, 1, 2, 3, 4],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: Some("nam/65 Dlx.nam".into()),
            preset_name: None,
            custom_name: Some("65 Deluxe".into()),
            custom_category: None,
            custom_color: None,
        });
        rig2.slots[3] = Some(SlotBlock {
            plugin_uid: "builtin:chorus".into(),
            name: "Dimension Chorus".into(),
            manufacturer: "RigFoundry".into(),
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
            custom_name: None,
            custom_category: None,
            custom_color: None,
        });
        rig2.slots[4] = Some(SlotBlock {
            plugin_uid: "builtin:delay".into(),
            name: "Tape Echo".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Delay,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 1.0, ..SlotStrip::default() },
            params: HashMap::from([
                (0, 0.36),
                (1, 0.5),
                (2, 0.45),
                (3, 0.40),
                (4, 0.30),
                (5, 1.0),
                (6, 7.0 / 18.0), // 1/8 dotted synced to 74 BPM!
                (7, 0.5),
                (8, 1.0),
            ]),
            pinned_params: vec![0, 1, 2, 3, 4, 5, 6],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: None,
            preset_name: None,
            custom_name: None,
            custom_category: None,
            custom_color: None,
        });
        rig2.slots[5] = Some(SlotBlock {
            plugin_uid: "builtin:conv_reverb".into(),
            name: "Space Convolution".into(),
            manufacturer: "RigFoundry".into(),
            format: PluginFormat::Builtin,
            category: PluginCategory::Reverb,
            enabled: true,
            lane: 0,
            strip: SlotStrip { mix: 1.0, ..SlotStrip::default() },
            params: HashMap::from([
                (0, 1.0), // Another World fallback if file removed
                (1, 0.44),
                (2, 0.10),
                (3, 1.0),
                (4, 0.22),
                (5, 0.58),
                (6, 0.78),
                (7, 0.0),
                (8, 0.50),
                (9, 12.0 / 18.0),
                (10, 12.0 / 18.0),
                (11, 0.22),
                (12, 0.32),
                (13, 0.36),
                (14, 1.0),
            ]),
            pinned_params: vec![1, 2, 3, 4, 5, 11, 12],
            param_labels: HashMap::new(),
            param_overrides: HashMap::new(),
            state_b64: None,
            file_path: Some("reverbs/Convolutions/Spacee.wav".into()),
            preset_name: None,
            custom_name: Some("Spacee Ambient".into()),
            custom_category: None,
            custom_color: None,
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

#[cfg(test)]
mod starter_asset_tests {
    use super::*;

    #[test]
    fn test_starter_assets_seed_once_without_overwriting() {
        let tmp = std::env::temp_dir().join(format!("rigfoundry_starter_test_{}", Uuid::new_v4()));
        let storage = Storage::new(tmp.clone()).unwrap();
        let starter = Storage::discover_starter_assets_dir()
            .expect("workspace assets/starter directory should be discoverable");

        // Pre-place a custom file with the same name as a starter IR to verify no overwrite
        let existing_ir = storage.irs_dir().join("GB25.wav");
        fs::write(&existing_ir, b"CUSTOM_USER_IR").unwrap();

        let copied = storage.seed_starter_assets_from(&starter).unwrap();
        assert_eq!(copied, 8, "Expected 8 missing starter files copied (skipping pre-existing GB25.wav)");
        assert_eq!(fs::read(&existing_ir).unwrap(), b"CUSTOM_USER_IR");
        assert!(storage.nam_dir().join("63 AC30 GB.nam").is_file());
        assert!(storage.nam_dir().join("63 AC30 NC.nam").is_file());
        assert!(storage.nam_dir().join("65 Dlx.nam").is_file());
        assert!(storage.nam_dir().join("MG OD.nam").is_file());
        assert!(storage.reverbs_dir().join("Convolutions/Spacee.wav").is_file());
        assert!(storage.di_dir().join("Finger Slop.wav").is_file());
        assert!(storage.di_dir().join("Short Rhythm.wav").is_file());
        assert!(storage.di_dir().join("Slow Ambient.wav").is_file());

        // Delete seeded files and re-run: markers prevent re-creating user-deleted files
        fs::remove_file(storage.nam_dir().join("MG OD.nam")).unwrap();
        fs::remove_file(storage.di_dir().join("Short Rhythm.wav")).unwrap();
        let copied_again = storage.seed_starter_assets_from(&starter).unwrap();
        assert_eq!(copied_again, 0);
        assert!(!storage.nam_dir().join("MG OD.nam").exists());
        assert!(!storage.di_dir().join("Short Rhythm.wav").exists());

        let _ = fs::remove_dir_all(tmp);
    }

    #[test]
    fn test_starter_rigs_wire_seeded_assets() {
        let tmp = std::env::temp_dir().join(format!("rigfoundry_starter_rigs_{}", Uuid::new_v4()));
        let storage = Storage::new(tmp.clone()).unwrap();
        let first = storage.ensure_starter_data().unwrap();
        assert_eq!(first.name, "63 AC30 Crunch");
        assert!(
            !first.slots[8].as_ref().expect("Spacee Reverb slot").enabled,
            "Spacee Reverb should be disabled by default in 63 AC30 Crunch"
        );

        let rigs = storage.list_rigs().unwrap();
        assert_eq!(rigs.len(), 2);

        let mut referenced_files: Vec<String> = Vec::new();
        for rig in &rigs {
            for slot in rig.slots.iter().flatten() {
                if let Some(fp) = &slot.file_path {
                    assert!(
                        storage.resolve_resource_path(fp).is_file(),
                        "Starter rig '{}' references missing seeded asset '{}'",
                        rig.name,
                        fp
                    );
                    referenced_files.push(fp.clone());
                }
            }
        }
        assert!(referenced_files.iter().any(|p| p == "nam/MG OD.nam"));
        assert!(referenced_files.iter().any(|p| p == "nam/63 AC30 NC.nam"));
        assert!(referenced_files.iter().any(|p| p == "irs/GB25.wav"));
        assert!(referenced_files.iter().any(|p| p == "reverbs/Convolutions/Spacee.wav"));
        assert!(referenced_files.iter().any(|p| p == "nam/65 Dlx.nam"));

        let _ = fs::remove_dir_all(tmp);
    }
}
