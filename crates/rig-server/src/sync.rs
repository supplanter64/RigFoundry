//! Cross-platform Rig & Resource Sync (LAN peer sync + portable `.rigbundle.json` export/import).

use crate::engine::RigEngine;
use anyhow::{anyhow, Result};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use rig_core::{
    BlockPreset, GlobalEqPreset, PluginDescriptor, PluginFormat, PluginSubstitutionRule, Rig,
    Setlist, Storage,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const SYNC_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPluginRef {
    pub uid: String,
    pub name: String,
    pub manufacturer: String,
    pub format: PluginFormat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResourceMeta {
    pub path: String,
    pub kind: String,
    pub size_bytes: u64,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRigMeta {
    pub id: String,
    pub name: String,
    pub color: String,
    pub updated_at: DateTime<Utc>,
    pub slot_count: usize,
    pub plugins: Vec<SyncPluginRef>,
    pub resources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncBlockPresetMeta {
    pub id: String,
    pub name: String,
    pub plugin_uid: String,
    pub plugin_name: String,
    pub manufacturer: String,
    pub format: PluginFormat,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncManifest {
    pub format_version: u32,
    pub device_name: String,
    pub platform: String,
    pub version: String,
    pub rigs: Vec<SyncRigMeta>,
    pub setlists: Vec<Setlist>,
    pub block_presets: Vec<SyncBlockPresetMeta>,
    pub global_eq_presets: Vec<String>,
    pub resources: Vec<SyncResourceMeta>,
    pub plugins: Vec<SyncPluginRef>,
    #[serde(default)]
    pub substitutions: Vec<PluginSubstitutionRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundledResource {
    pub path: String,
    pub hash: String,
    pub data_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RigBundle {
    pub format_version: u32,
    pub exported_at: DateTime<Utc>,
    pub source_device: String,
    pub source_platform: String,
    #[serde(default)]
    pub rigs: Vec<Rig>,
    #[serde(default)]
    pub setlists: Vec<Setlist>,
    #[serde(default)]
    pub block_presets: Vec<BlockPreset>,
    #[serde(default)]
    pub global_eq_presets: Vec<GlobalEqPreset>,
    #[serde(default)]
    pub resources: Vec<BundledResource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPluginCheck {
    pub slot: usize,
    pub name: String,
    pub format: PluginFormat,
    /// "exact" | "mapped" | "missing"
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_to_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_to_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_to_format: Option<PluginFormat>,
    /// True when resolved via a user-defined `PluginSubstitutionRule` rather than automatic name match.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_rule: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRigPreview {
    pub id: String,
    pub name: String,
    /// "new" | "update" | "same"
    pub change: String,
    /// "ready" | "mapped" | "partial"
    pub compatibility: String,
    pub plugin_checks: Vec<SyncPluginCheck>,
    pub missing_resources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPresetPreview {
    pub id: String,
    pub name: String,
    pub change: String,
    pub compatibility: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_to_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreviewReport {
    pub target_device: String,
    pub target_platform: String,
    pub rigs: Vec<SyncRigPreview>,
    pub block_presets: Vec<SyncPresetPreview>,
    pub setlists_count: usize,
    pub eq_presets_count: usize,
    pub missing_resources: Vec<String>,
    pub missing_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncExportOpts {
    #[serde(default)]
    pub rig_ids: Option<Vec<String>>,
    #[serde(default = "default_true")]
    pub include_setlists: bool,
    #[serde(default = "default_true")]
    pub include_block_presets: bool,
    #[serde(default = "default_true")]
    pub include_global_eq: bool,
    #[serde(default = "default_true")]
    pub include_resources: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SyncExportOpts {
    fn default() -> Self {
        Self {
            rig_ids: None,
            include_setlists: true,
            include_block_presets: true,
            include_global_eq: true,
            include_resources: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncImportRequest {
    pub bundle: RigBundle,
    #[serde(default = "default_true")]
    pub auto_map_plugins: bool,
    #[serde(default = "default_true")]
    pub overwrite_existing: bool,
    /// Optional additional substitution rules merged ahead of this device's saved rules.
    #[serde(default)]
    pub substitutions: Vec<PluginSubstitutionRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncImportResult {
    pub ok: bool,
    pub rigs_added: usize,
    pub rigs_updated: usize,
    pub rigs_skipped: usize,
    pub setlists_synced: usize,
    pub block_presets_synced: usize,
    pub eq_presets_synced: usize,
    pub resources_written: usize,
    pub plugins_mapped: usize,
    pub missing_plugins: Vec<String>,
}

/// Fast deterministic 128-bit content hash + byte length (zero external crate deps).
pub fn content_hash(bytes: &[u8]) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x9e3779b97f4a7c15;
    for &b in bytes {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= (b as u64).wrapping_add(0x517cc1b727220a95);
        h2 = h2.rotate_left(7).wrapping_mul(0x94d049bb133111eb);
    }
    format!("{:016x}{:016x}-{}", h1, h2, bytes.len())
}

fn device_name() -> String {
    if let Ok(h) = std::env::var("HOSTNAME") {
        if !h.trim().is_empty() {
            return h.trim().to_string();
        }
    }
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("hostname").output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    "RigFoundry".into()
}

fn platform_name() -> String {
    std::env::consts::OS.to_string()
}

fn normalize_plugin_key(name: &str) -> String {
    // macOS AudioUnits format names as "Manufacturer: PluginName" (e.g. "Valhalla DSP, LLC: ValhallaSupermassive"
    // or "Line 6: Helix Native"), whereas VST3/LV2 use bare "PluginName". Strip the vendor prefix so
    // AU <-> VST3 <-> LV2 auto-mapping and substitution rules match cleanly across platforms!
    let bare = name
        .split_once(": ")
        .map(|(_, rhs)| rhs)
        .unwrap_or(name);
    bare.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

enum PluginResolution<'a> {
    Exact,
    Substituted(&'a PluginDescriptor),
    Mapped(&'a PluginDescriptor),
    Missing,
}

fn resolve_plugin_in_catalog<'a>(
    uid: &str,
    name: &str,
    format: PluginFormat,
    manufacturer: &str,
    catalog: &'a [PluginDescriptor],
    rules: &[PluginSubstitutionRule],
) -> PluginResolution<'a> {
    if uid.starts_with("builtin:") || catalog.iter().any(|d| d.uid == uid) {
        return PluginResolution::Exact;
    }
    let want_name = normalize_plugin_key(name);
    if want_name.is_empty() {
        return PluginResolution::Missing;
    }
    // 1. User-defined substitution rules (prefer exact source_format match before wildcard format)
    let rule_match = rules
        .iter()
        .find(|r| {
            normalize_plugin_key(&r.source_name) == want_name && r.source_format == Some(format)
        })
        .or_else(|| {
            rules.iter().find(|r| {
                normalize_plugin_key(&r.source_name) == want_name && r.source_format.is_none()
            })
        });
    if let Some(rule) = rule_match {
        if let Some(d) = catalog.iter().find(|d| d.uid == rule.target_uid) {
            return PluginResolution::Substituted(d);
        }
    }

    let want_mfr = normalize_plugin_key(manufacturer);
    // 2. Prefer exact normalized name + manufacturer match
    if !want_mfr.is_empty() {
        if let Some(d) = catalog.iter().find(|d| {
            normalize_plugin_key(&d.name) == want_name
                && normalize_plugin_key(&d.manufacturer) == want_mfr
        }) {
            return PluginResolution::Mapped(d);
        }
    }
    // 3. Otherwise match by normalized plugin name (e.g. AU <-> VST3 <-> LV2)
    if let Some(d) = catalog
        .iter()
        .find(|d| normalize_plugin_key(&d.name) == want_name)
    {
        return PluginResolution::Mapped(d);
    }
    PluginResolution::Missing
}

/// Validates and resolves a portable relative resource path (`nam/...`, `irs/...`, or `reverbs/...`).
pub fn validate_portable_resource_rel(rel: &str) -> Result<String> {
    let norm = rel.trim().replace('\\', "/");
    if !(norm.starts_with("nam/") || norm.starts_with("irs/") || norm.starts_with("reverbs/")) {
        return Err(anyhow!(
            "Resource path must start with 'nam/', 'irs/', or 'reverbs/': '{}'",
            rel
        ));
    }
    let clean = Storage::sanitize_rel_subpath(&norm);
    let mut comps: Vec<String> = Vec::new();
    for c in clean.components() {
        if let std::path::Component::Normal(os) = c {
            comps.push(os.to_string_lossy().to_string());
        }
    }
    if comps.len() < 2 || (comps[0] != "nam" && comps[0] != "irs" && comps[0] != "reverbs") {
        return Err(anyhow!("Invalid resource path '{}'", rel));
    }
    let fname = comps.last().unwrap();
    let lower = fname.to_ascii_lowercase();
    if comps[0] == "nam" && !lower.ends_with(".nam") {
        return Err(anyhow!("NAM resource must end with .nam: '{}'", rel));
    }
    if comps[0] == "irs" && !lower.ends_with(".wav") {
        return Err(anyhow!("IR resource must end with .wav: '{}'", rel));
    }
    if comps[0] == "reverbs"
        && !(lower.ends_with(".wav")
            || lower.ends_with(".aif")
            || lower.ends_with(".aiff")
            || lower.ends_with(".aifc")
            || lower.ends_with(".sdir"))
    {
        return Err(anyhow!("Reverb IR resource must be .wav/.aif/.aiff/.sdir: '{}'", rel));
    }
    Ok(comps.join("/"))
}

fn collect_local_resources(storage: &Storage) -> Vec<SyncResourceMeta> {
    let mut out = Vec::new();
    fn walk(
        storage: &Storage,
        dir: &Path,
        kind: &str,
        exts: &[&str],
        depth: usize,
        out: &mut Vec<SyncResourceMeta>,
    ) {
        if depth > 8 || out.len() >= 10_000 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if p.is_dir() {
                walk(storage, &p, kind, exts, depth + 1, out);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
                .unwrap_or(false)
            {
                if let Some(rel) = storage.to_portable_resource_path(&p) {
                    if let Ok(bytes) = std::fs::read(&p) {
                        out.push(SyncResourceMeta {
                            path: rel,
                            kind: kind.to_string(),
                            size_bytes: bytes.len() as u64,
                            hash: content_hash(&bytes),
                        });
                    }
                }
            }
        }
    }
    walk(storage, &storage.nam_dir(), "nam", &["nam"], 0, &mut out);
    walk(storage, &storage.irs_dir(), "wav", &["wav"], 0, &mut out);
    walk(
        storage,
        &storage.reverbs_dir(),
        "reverb",
        &["wav", "aif", "aiff", "aifc", "sdir"],
        0,
        &mut out,
    );
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn normalize_export_path(storage: &Storage, stored: &str, uid_hint: &str) -> (String, Option<PathBuf>) {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let norm = trimmed.replace('\\', "/");
    if (norm.starts_with("nam/") || norm.starts_with("irs/") || norm.starts_with("reverbs/"))
        && !norm.contains("..")
    {
        let abs = storage.resolve_resource_path(&norm);
        return (norm, if abs.is_file() { Some(abs) } else { None });
    }
    let resolved = storage.resolve_resource_path(trimmed);
    if let Some(rel) = storage.to_portable_resource_path(&resolved) {
        return (rel, if resolved.is_file() { Some(resolved) } else { None });
    }
    if resolved.is_file() {
        let fname = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("capture");
        let ext = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let prefix = if uid_hint == "builtin:nam" || ext == "nam" {
            "nam"
        } else if uid_hint == "builtin:conv_reverb"
            || matches!(ext.as_str(), "sdir" | "aif" | "aiff" | "aifc")
        {
            "reverbs"
        } else {
            "irs"
        };
        let parent_sub = resolved
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .filter(|n| {
                !n.is_empty()
                    && !n.eq_ignore_ascii_case("nam")
                    && !n.eq_ignore_ascii_case("irs")
                    && !n.eq_ignore_ascii_case("reverbs")
            })
            .unwrap_or("Imported");
        return (format!("{}/{}/{}", prefix, parent_sub, fname), Some(resolved));
    }
    (trimmed.to_string(), None)
}

impl RigEngine {
    pub fn set_sync_peer_url(&self, url: Option<String>) -> Result<()> {
        let cleaned = url
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        let mut cfg = self.config.lock();
        cfg.sync_peer_url = cleaned;
        self.storage.save_config(&cfg)?;
        drop(cfg);
        self.emit_state_changed();
        Ok(())
    }

    pub fn build_sync_manifest(&self) -> SyncManifest {
        let rigs_list = self.storage.list_rigs().unwrap_or_default();
        let setlists = self.storage.list_setlists().unwrap_or_default();
        let block_presets = self.storage.list_block_presets().unwrap_or_default();
        let eq_presets: Vec<String> = self
            .config
            .lock()
            .global_eq_presets
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let catalog = self.plugin_host.catalog();
        let resources = collect_local_resources(&self.storage);

        let rig_metas = rigs_list
            .into_iter()
            .map(|r| {
                let mut plugins = Vec::new();
                let mut res_refs = Vec::new();
                for b in r.slots.iter().flatten() {
                    plugins.push(SyncPluginRef {
                        uid: b.plugin_uid.clone(),
                        name: b.name.clone(),
                        manufacturer: b.manufacturer.clone(),
                        format: b.format,
                    });
                    if let Some(ref fp) = b.file_path {
                        let (rel, _) = normalize_export_path(&self.storage, fp, &b.plugin_uid);
                        if !rel.is_empty() && !res_refs.contains(&rel) {
                            res_refs.push(rel);
                        }
                    }
                }
                SyncRigMeta {
                    id: r.id,
                    name: r.name,
                    color: r.color,
                    updated_at: r.updated_at,
                    slot_count: r.slots.iter().filter(|s| s.is_some()).count(),
                    plugins,
                    resources: res_refs,
                }
            })
            .collect();

        let preset_metas = block_presets
            .into_iter()
            .map(|p| {
                let resource_path = p.block.file_path.as_deref().and_then(|fp| {
                    let (rel, _) = normalize_export_path(&self.storage, fp, &p.block.plugin_uid);
                    if rel.is_empty() { None } else { Some(rel) }
                });
                SyncBlockPresetMeta {
                    id: p.id,
                    name: p.name,
                    plugin_uid: p.block.plugin_uid,
                    plugin_name: p.block.name,
                    manufacturer: p.block.manufacturer,
                    format: p.block.format,
                    created_at: p.created_at,
                    resource_path,
                }
            })
            .collect();

        let plugin_refs = catalog
            .into_iter()
            .map(|d| SyncPluginRef {
                uid: d.uid,
                name: d.name,
                manufacturer: d.manufacturer,
                format: d.format,
            })
            .collect();

        let substitutions = self.config.lock().sync_plugin_substitutions.clone();

        SyncManifest {
            format_version: SYNC_FORMAT_VERSION,
            device_name: device_name(),
            platform: platform_name(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            rigs: rig_metas,
            setlists,
            block_presets: preset_metas,
            global_eq_presets: eq_presets,
            resources,
            plugins: plugin_refs,
            substitutions,
        }
    }

    pub fn get_sync_substitutions(&self) -> Vec<PluginSubstitutionRule> {
        self.config.lock().sync_plugin_substitutions.clone()
    }

    pub fn set_sync_substitutions(
        &self,
        rules: Vec<PluginSubstitutionRule>,
    ) -> Result<Vec<PluginSubstitutionRule>> {
        let catalog = self.plugin_host.catalog();
        let mut cleaned: Vec<PluginSubstitutionRule> = Vec::new();
        for mut r in rules {
            r.source_name = r.source_name.trim().to_string();
            r.target_uid = r.target_uid.trim().to_string();
            if r.source_name.is_empty() || r.target_uid.is_empty() {
                continue;
            }
            if let Some(desc) = catalog.iter().find(|d| d.uid == r.target_uid) {
                r.target_name = desc.name.clone();
                r.target_format = Some(desc.format);
            }
            let key = normalize_plugin_key(&r.source_name);
            cleaned.retain(|existing| {
                !(normalize_plugin_key(&existing.source_name) == key
                    && existing.source_format == r.source_format)
            });
            cleaned.push(r);
        }
        {
            let mut cfg = self.config.lock();
            cfg.sync_plugin_substitutions = cleaned.clone();
            self.storage.save_config(&cfg)?;
        }
        self.emit_state_changed();
        Ok(cleaned)
    }

    /// Exports a portable `RigBundle` containing rigs, setlists, block presets, global EQ presets,
    /// and (optionally) embedded `.nam` / `.wav` capture bytes.
    pub fn export_rig_bundle(&self, opts: SyncExportOpts) -> Result<RigBundle> {
        let mut rigs = self.storage.list_rigs().unwrap_or_default();
        if let Some(ref ids) = opts.rig_ids {
            let allow: HashSet<&str> = ids.iter().map(|s| s.as_str()).collect();
            rigs.retain(|r| allow.contains(r.id.as_str()));
        }

        let setlists = if opts.include_setlists {
            self.storage.list_setlists().unwrap_or_default()
        } else {
            Vec::new()
        };

        let mut block_presets = if opts.include_block_presets {
            self.storage.list_block_presets().unwrap_or_default()
        } else {
            Vec::new()
        };

        let global_eq_presets = if opts.include_global_eq {
            self.config.lock().global_eq_presets.clone()
        } else {
            Vec::new()
        };

        let mut needed_files: HashMap<String, PathBuf> = HashMap::new();
        for rig in &mut rigs {
            for b in rig.slots.iter_mut().flatten() {
                if let Some(ref fp) = b.file_path.clone() {
                    let (rel, abs_opt) = normalize_export_path(&self.storage, fp, &b.plugin_uid);
                    if !rel.is_empty() {
                        b.file_path = Some(rel.clone());
                        if let Some(abs) = abs_opt {
                            needed_files.entry(rel).or_insert(abs);
                        }
                    }
                }
            }
        }
        for bp in &mut block_presets {
            if let Some(ref fp) = bp.block.file_path.clone() {
                let (rel, abs_opt) = normalize_export_path(&self.storage, fp, &bp.block.plugin_uid);
                if !rel.is_empty() {
                    bp.block.file_path = Some(rel.clone());
                    if let Some(abs) = abs_opt {
                        needed_files.entry(rel).or_insert(abs);
                    }
                }
            }
        }

        let mut resources = Vec::new();
        if opts.include_resources {
            let mut entries: Vec<(String, PathBuf)> = needed_files.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (rel, abs) in entries {
                if validate_portable_resource_rel(&rel).is_ok() {
                    if let Ok(bytes) = std::fs::read(&abs) {
                        resources.push(BundledResource {
                            path: rel,
                            hash: content_hash(&bytes),
                            data_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                        });
                    }
                }
            }
        }

        Ok(RigBundle {
            format_version: SYNC_FORMAT_VERSION,
            exported_at: Utc::now(),
            source_device: device_name(),
            source_platform: platform_name(),
            rigs,
            setlists,
            block_presets,
            global_eq_presets,
            resources,
        })
    }

    /// Computes a dry-run compatibility preview of an incoming `SyncManifest` against THIS device.
    pub fn preview_sync_manifest(&self, incoming: &SyncManifest) -> SyncPreviewReport {
        let local_rigs: HashMap<String, Rig> = self
            .storage
            .list_rigs()
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        let local_presets: HashMap<String, BlockPreset> = self
            .storage
            .list_block_presets()
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        let local_resources: HashMap<String, SyncResourceMeta> = collect_local_resources(&self.storage)
            .into_iter()
            .map(|r| (r.path.clone(), r))
            .collect();
        let catalog = self.plugin_host.catalog();
        let rules = self.config.lock().sync_plugin_substitutions.clone();

        let incoming_res_map: HashMap<&str, &SyncResourceMeta> = incoming
            .resources
            .iter()
            .map(|r| (r.path.as_str(), r))
            .collect();

        let mut missing_res_set: HashSet<String> = HashSet::new();
        let mut missing_bytes: u64 = 0;

        let mut note_res = |rel: &str| {
            let need = match (local_resources.get(rel), incoming_res_map.get(rel)) {
                (Some(loc), Some(inc)) => loc.hash != inc.hash,
                (None, _) => true,
                (Some(_), None) => false,
            };
            if need && missing_res_set.insert(rel.to_string()) {
                if let Some(inc) = incoming_res_map.get(rel) {
                    missing_bytes += inc.size_bytes;
                }
            }
            need
        };

        let mut rig_previews = Vec::new();
        for rm in &incoming.rigs {
            let change = match local_rigs.get(&rm.id) {
                None => "new",
                Some(loc) if loc.updated_at == rm.updated_at && loc.name == rm.name => "same",
                Some(_) => "update",
            };
            let mut checks = Vec::new();
            let mut any_mapped = false;
            let mut any_missing = false;
            for (idx, p) in rm.plugins.iter().enumerate() {
                match resolve_plugin_in_catalog(&p.uid, &p.name, p.format, &p.manufacturer, &catalog, &rules) {
                    PluginResolution::Exact => checks.push(SyncPluginCheck {
                        slot: idx,
                        name: p.name.clone(),
                        format: p.format,
                        status: "exact".into(),
                        mapped_to_uid: None,
                        mapped_to_name: None,
                        mapped_to_format: None,
                        via_rule: false,
                    }),
                    PluginResolution::Substituted(d) => {
                        any_mapped = true;
                        checks.push(SyncPluginCheck {
                            slot: idx,
                            name: p.name.clone(),
                            format: p.format,
                            status: "mapped".into(),
                            mapped_to_uid: Some(d.uid.clone()),
                            mapped_to_name: Some(d.name.clone()),
                            mapped_to_format: Some(d.format),
                            via_rule: true,
                        });
                    }
                    PluginResolution::Mapped(d) => {
                        any_mapped = true;
                        checks.push(SyncPluginCheck {
                            slot: idx,
                            name: p.name.clone(),
                            format: p.format,
                            status: "mapped".into(),
                            mapped_to_uid: Some(d.uid.clone()),
                            mapped_to_name: Some(d.name.clone()),
                            mapped_to_format: Some(d.format),
                            via_rule: false,
                        });
                    }
                    PluginResolution::Missing => {
                        any_missing = true;
                        checks.push(SyncPluginCheck {
                            slot: idx,
                            name: p.name.clone(),
                            format: p.format,
                            status: "missing".into(),
                            mapped_to_uid: None,
                            mapped_to_name: None,
                            mapped_to_format: None,
                            via_rule: false,
                        });
                    }
                }
            }
            let mut rig_missing_res = Vec::new();
            for r in &rm.resources {
                if note_res(r) {
                    rig_missing_res.push(r.clone());
                }
            }
            let compatibility = if any_missing {
                "partial"
            } else if any_mapped {
                "mapped"
            } else {
                "ready"
            };
            rig_previews.push(SyncRigPreview {
                id: rm.id.clone(),
                name: rm.name.clone(),
                change: change.into(),
                compatibility: compatibility.into(),
                plugin_checks: checks,
                missing_resources: rig_missing_res,
            });
        }

        let mut preset_previews = Vec::new();
        for pm in &incoming.block_presets {
            let change = if local_presets.contains_key(&pm.id) {
                "update"
            } else {
                "new"
            };
            if let Some(ref rp) = pm.resource_path {
                note_res(rp);
            }
            let (compat, mapped_to) = match resolve_plugin_in_catalog(
                &pm.plugin_uid,
                &pm.plugin_name,
                pm.format,
                &pm.manufacturer,
                &catalog,
                &rules,
            ) {
                PluginResolution::Exact => ("ready", None),
                PluginResolution::Substituted(d) | PluginResolution::Mapped(d) => {
                    ("mapped", Some(d.name.clone()))
                }
                PluginResolution::Missing => ("partial", None),
            };
            preset_previews.push(SyncPresetPreview {
                id: pm.id.clone(),
                name: pm.name.clone(),
                change: change.into(),
                compatibility: compat.into(),
                mapped_to_name: mapped_to,
            });
        }

        // Also include any standalone local captures from incoming.resources not yet local
        for r in &incoming.resources {
            note_res(&r.path);
        }

        let mut missing_resources: Vec<String> = missing_res_set.into_iter().collect();
        missing_resources.sort();

        SyncPreviewReport {
            target_device: device_name(),
            target_platform: platform_name(),
            rigs: rig_previews,
            block_presets: preset_previews,
            setlists_count: incoming.setlists.len(),
            eq_presets_count: incoming.global_eq_presets.len(),
            missing_resources,
            missing_bytes,
        }
    }

    /// Reads a local `nam/...` or `irs/...` resource file's raw bytes for peer streaming.
    pub fn read_sync_resource(&self, rel_path: &str) -> Result<Vec<u8>> {
        let clean_rel = validate_portable_resource_rel(rel_path)?;
        let abs = self.storage.resolve_resource_path(&clean_rel);
        if self.storage.to_portable_resource_path(&abs).is_none() || !abs.is_file() {
            return Err(anyhow!("Local resource not found: '{}'", clean_rel));
        }
        Ok(std::fs::read(&abs)?)
    }

    /// Writes a received `nam/...` or `irs/...` resource file strictly inside local storage.
    pub fn write_sync_resource(&self, rel_path: &str, bytes: &[u8]) -> Result<(String, String, bool)> {
        if bytes.is_empty() {
            return Err(anyhow!("Resource '{}' is empty", rel_path));
        }
        let clean_rel = validate_portable_resource_rel(rel_path)?;
        let target = self.storage.root().join(Storage::sanitize_rel_subpath(&clean_rel));
        let new_hash = content_hash(bytes);
        if target.is_file() {
            if let Ok(existing) = std::fs::read(&target) {
                if content_hash(&existing) == new_hash {
                    return Ok((clean_rel, new_hash, false));
                }
            }
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, bytes)?;
        Ok((clean_rel, new_hash, true))
    }

    /// Imports a `RigBundle` (from LAN sync or offline `.rigbundle.json`), writing embedded resources,
    /// optionally auto-mapping cross-platform plugins (AU <-> VST3 <-> LV2), and updating rigs/presets/setlists.
    pub fn import_rig_bundle(&self, req: SyncImportRequest) -> Result<SyncImportResult> {
        let catalog = self.plugin_host.catalog();
        let mut effective_rules = req.substitutions.clone();
        effective_rules.extend(self.config.lock().sync_plugin_substitutions.clone());
        let mut resources_written = 0usize;
        let mut plugins_mapped = 0usize;
        let mut missing_plugins: Vec<String> = Vec::new();

        // 1. Write embedded resources first so rigs can immediately resolve them
        for res in &req.bundle.resources {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(res.data_b64.trim())
                .map_err(|e| anyhow!("Invalid base64 for resource '{}': {}", res.path, e))?;
            let (_, _, written) = self.write_sync_resource(&res.path, &bytes)?;
            if written {
                resources_written += 1;
            }
        }

        let mut map_block = |b: &mut rig_core::SlotBlock| {
            match resolve_plugin_in_catalog(
                &b.plugin_uid,
                &b.name,
                b.format,
                &b.manufacturer,
                &catalog,
                &effective_rules,
            ) {
                PluginResolution::Exact => {}
                PluginResolution::Substituted(d) => {
                    if req.auto_map_plugins {
                        let same_plugin = normalize_plugin_key(&b.name) == normalize_plugin_key(&d.name);
                        b.plugin_uid = d.uid.clone();
                        b.name = d.name.clone();
                        b.manufacturer = d.manufacturer.clone();
                        b.format = d.format;
                        b.category = d.category;
                        b.state_b64 = None;
                        if !same_plugin {
                            // Different target plugin has different parameter indices — reset cleanly to defaults
                            b.params.clear();
                        }
                        plugins_mapped += 1;
                    }
                }
                PluginResolution::Mapped(d) => {
                    if req.auto_map_plugins {
                        b.plugin_uid = d.uid.clone();
                        b.format = d.format;
                        // Native AU/VST3 binary chunks don't transfer across different plugin formats
                        b.state_b64 = None;
                        plugins_mapped += 1;
                    }
                }
                PluginResolution::Missing => {
                    let lbl = format!("{} ({})", b.name, b.format.label());
                    if !missing_plugins.contains(&lbl) {
                        missing_plugins.push(lbl);
                    }
                }
            }
        };

        // 2. Import Rigs
        let existing_ids: HashSet<String> = self
            .storage
            .list_rigs()
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let mut rigs_added = 0usize;
        let mut rigs_updated = 0usize;
        let mut rigs_skipped = 0usize;
        let active_id = self.active_rig.lock().id.clone();
        let mut reload_active_rig: Option<Rig> = None;

        for mut rig in req.bundle.rigs {
            let existed = existing_ids.contains(&rig.id);
            if existed && !req.overwrite_existing {
                rigs_skipped += 1;
                continue;
            }
            for b in rig.slots.iter_mut().flatten() {
                map_block(b);
            }
            rig.normalize();
            let preserve_updated = rig.updated_at;
            self.storage.save_rig(&mut rig)?;
            // Preserve source timestamp on sync so repeated previews report "same"
            let path = self.storage.root().join("rigs").join(format!("{}.rig.json", rig.id));
            rig.updated_at = preserve_updated;
            let _ = std::fs::write(&path, serde_json::to_string_pretty(&rig)?);

            if rig.id == active_id {
                reload_active_rig = Some(rig.clone());
            }
            if existed {
                rigs_updated += 1;
            } else {
                rigs_added += 1;
            }
        }
        *self.rigs.lock() = self.storage.list_rigs().unwrap_or_default();

        // 3. Import Setlists
        let mut setlists_synced = 0usize;
        for sl in req.bundle.setlists {
            self.storage.save_setlist(&sl)?;
            setlists_synced += 1;
        }
        *self.setlists.lock() = self.storage.list_setlists().unwrap_or_default();

        // 4. Import Global Block Presets
        let mut block_presets_synced = 0usize;
        for mut bp in req.bundle.block_presets {
            map_block(&mut bp.block);
            self.storage.save_block_preset(&bp)?;
            block_presets_synced += 1;
        }
        self.refresh_block_presets_cache();

        // 5. Import Global EQ Presets (merge by name)
        let mut eq_presets_synced = 0usize;
        if !req.bundle.global_eq_presets.is_empty() {
            let mut cfg = self.config.lock();
            for eqp in req.bundle.global_eq_presets {
                if let Some(existing) = cfg
                    .global_eq_presets
                    .iter_mut()
                    .find(|x| x.name.eq_ignore_ascii_case(&eqp.name))
                {
                    if req.overwrite_existing {
                        *existing = eqp;
                        eq_presets_synced += 1;
                    }
                } else {
                    cfg.global_eq_presets.push(eqp);
                    eq_presets_synced += 1;
                }
            }
            let _ = self.storage.save_config(&cfg);
        }

        // If the active rig itself was updated, refresh in-memory active rig cleanly
        if let Some(updated_active) = reload_active_rig {
            let _ = self.load_rig_by_id(&updated_active.id);
        } else {
            self.emit_state_changed();
        }

        Ok(SyncImportResult {
            ok: true,
            rigs_added,
            rigs_updated,
            rigs_skipped,
            setlists_synced,
            block_presets_synced,
            eq_presets_synced,
            resources_written,
            plugins_mapped,
            missing_plugins,
        })
    }

    pub fn record_discovered_peer(&self, peer: DiscoveredPeer) {
        if peer.instance_id == self.instance_id {
            return;
        }
        let mut guard = self.discovered_peers.lock();
        // Deduplicate by URL so restarting a peer with a fresh instance_id immediately replaces
        // its stale entry instead of showing duplicate chips during the 20s TTL window.
        guard.retain(|_, existing| existing.url != peer.url);
        guard.insert(peer.instance_id.clone(), peer);
    }

    pub fn list_discovered_peers(&self) -> Vec<DiscoveredPeer> {
        let now = std::time::Instant::now();
        let mut guard = self.discovered_peers.lock();
        guard.retain(|_, p| {
            p.last_seen
                .map(|t| now.duration_since(t).as_secs() <= 20)
                .unwrap_or(true)
        });
        let mut out: Vec<DiscoveredPeer> = guard.values().cloned().collect();
        out.sort_by(|a, b| {
            a.device_name
                .to_lowercase()
                .cmp(&b.device_name.to_lowercase())
                .then_with(|| a.url.cmp(&b.url))
        });
        out
    }

    pub fn build_discovery_beacon_json(&self, http_port: u16) -> String {
        let rig_count = self.rigs.lock().len();
        let pkt = DiscoveryPacket {
            app: "rigfoundry".into(),
            kind: "announce".into(),
            instance_id: self.instance_id.clone(),
            device_name: device_name(),
            platform: platform_name(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            port: http_port,
            rig_count,
        };
        serde_json::to_string(&pkt).unwrap_or_default()
    }
}

pub const DISCOVERY_PORT: u16 = 8788;
pub const DISCOVERY_MCAST_ADDR: std::net::Ipv4Addr = std::net::Ipv4Addr::new(239, 255, 77, 87);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub instance_id: String,
    pub device_name: String,
    pub platform: String,
    pub version: String,
    pub url: String,
    pub ip: String,
    pub port: u16,
    pub rig_count: usize,
    #[serde(skip)]
    pub last_seen: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoveryPacket {
    app: String,
    kind: String, // "announce" | "probe"
    #[serde(default)]
    instance_id: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    rig_count: usize,
}

fn bind_discovery_socket() -> Result<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    let _ = sock.set_reuse_port(true);
    let _ = sock.set_broadcast(true);
    let addr = std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT);
    sock.bind(&addr.into())?;
    let _ = sock.join_multicast_v4(&DISCOVERY_MCAST_ADDR, &std::net::Ipv4Addr::UNSPECIFIED);
    let _ = sock.set_multicast_loop_v4(true);
    sock.set_nonblocking(true)?;
    let std_sock: std::net::UdpSocket = sock.into();
    Ok(tokio::net::UdpSocket::from_std(std_sock)?)
}

/// Enumerates the exact directed IPv4 broadcast addresses of all active non-loopback
/// network interfaces (e.g. `192.168.7.255` on a `/22` Wi-Fi subnet, `192.168.1.255` on `/24`),
/// which reliably traverse macOS & Linux Wi-Fi even when `255.255.255.255` or multicast fail.
fn discovery_targets() -> Vec<std::net::SocketAddrV4> {
    let mut addrs: Vec<std::net::Ipv4Addr> = Vec::new();
    #[cfg(unix)]
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) == 0 && !ifap.is_null() {
            let mut cur = ifap;
            while !cur.is_null() {
                let ifa = &*cur;
                let flags = ifa.ifa_flags as i32;
                let up = (flags & libc::IFF_UP) != 0;
                let loopback = (flags & libc::IFF_LOOPBACK) != 0;
                if up && !loopback && !ifa.ifa_addr.is_null() && !ifa.ifa_netmask.is_null() {
                    if (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET
                        && (*ifa.ifa_netmask).sa_family as i32 == libc::AF_INET
                    {
                        let addr_in = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        let mask_in = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                        let ip = u32::from_be(addr_in.sin_addr.s_addr);
                        let mask = u32::from_be(mask_in.sin_addr.s_addr);
                        if mask != 0 && mask != u32::MAX {
                            let brd = std::net::Ipv4Addr::from(ip | !mask);
                            if !addrs.contains(&brd) {
                                addrs.push(brd);
                            }
                        }
                    }
                }
                cur = ifa.ifa_next;
            }
            libc::freeifaddrs(ifap);
        }
    }
    if !addrs.contains(&DISCOVERY_MCAST_ADDR) {
        addrs.push(DISCOVERY_MCAST_ADDR);
    }
    if !addrs.contains(&std::net::Ipv4Addr::BROADCAST) {
        addrs.push(std::net::Ipv4Addr::BROADCAST);
    }
    addrs
        .into_iter()
        .map(|ip| std::net::SocketAddrV4::new(ip, DISCOVERY_PORT))
        .collect()
}

/// Sends a one-shot UDP discovery probe so nearby RigFoundry instances reply immediately.
pub async fn send_discovery_probe() {
    let payload = br#"{"app":"rigfoundry","kind":"probe"}"#;
    if let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await {
        let _ = sock.set_broadcast(true);
        for dst in discovery_targets() {
            let _ = sock.send_to(payload, dst).await;
        }
    }
}

/// Spawns the background UDP multicast/broadcast LAN peer discovery task for this RigFoundry server.
pub fn spawn_lan_discovery(engine: std::sync::Arc<RigEngine>, http_port: u16) {
    tokio::spawn(async move {
        let sock = match bind_discovery_socket() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("LAN peer discovery UDP bind failed: {}", e);
                return;
            }
        };
        let mut last_targets = discovery_targets();
        tracing::info!(
            "LAN peer discovery active on UDP :{} (targets: {:?})",
            DISCOVERY_PORT,
            last_targets
        );

        // Send initial announce + probe right on startup
        let init_msg = engine.build_discovery_beacon_json(http_port);
        let probe = br#"{"app":"rigfoundry","kind":"probe"}"#;
        for dst in &last_targets {
            let _ = sock.send_to(init_msg.as_bytes(), dst).await;
            let _ = sock.send_to(probe, dst).await;
        }

        let mut tick = tokio::time::interval(std::time::Duration::from_secs(3));
        let mut buf = [0u8; 2048];
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let targets = discovery_targets();
                    let changed = targets != last_targets;
                    if changed {
                        tracing::info!("LAN peer discovery targets updated: {:?}", targets);
                        last_targets = targets.clone();
                    }
                    let msg = engine.build_discovery_beacon_json(http_port);
                    for dst in &targets {
                        let _ = sock.send_to(msg.as_bytes(), dst).await;
                        if changed {
                            let _ = sock.send_to(probe, dst).await;
                        }
                    }
                }
                recv = sock.recv_from(&mut buf) => {
                    let Ok((len, src)) = recv else { continue; };
                    let Ok(pkt) = serde_json::from_slice::<DiscoveryPacket>(&buf[..len]) else { continue; };
                    if pkt.app != "rigfoundry" && pkt.app != "rigbuilder" {
                        continue;
                    }
                    if pkt.kind == "probe" {
                        let reply = engine.build_discovery_beacon_json(http_port);
                        let target = std::net::SocketAddr::new(src.ip(), DISCOVERY_PORT);
                        let _ = sock.send_to(reply.as_bytes(), target).await;
                    } else if pkt.kind == "announce" && !pkt.instance_id.is_empty() && pkt.port > 0 {
                        let ip = src.ip().to_string();
                        engine.record_discovered_peer(DiscoveredPeer {
                            instance_id: pkt.instance_id,
                            device_name: if pkt.device_name.is_empty() { ip.clone() } else { pkt.device_name },
                            platform: pkt.platform,
                            version: pkt.version,
                            url: format!("http://{}:{}", ip, pkt.port),
                            ip,
                            port: pkt.port,
                            rig_count: pkt.rig_count,
                            last_seen: Some(std::time::Instant::now()),
                        });
                    }
                }
            }
        }
    });
}
