use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{Local, Utc};
use serde::{Deserialize, Serialize};
use sysinfo::Disks;
use tauri::{AppHandle, Emitter, Manager};
use walkdir::WalkDir;

use crate::core::ai::{get_engine_dir, get_models_dir, is_llama_engine_busy};
use crate::core::background::{backgrounds_dir_from_root, get_background_storage_root, BackgroundSettings};
use crate::core::cache::{
    check_storage_gc_barrier, estimate_reclaimable_gc, file_identity, run_targeted_gc, CachePaths,
    TargetedGcFlags,
};
use crate::core::crash_history::CrashHistoryDb;
use crate::core::fs_utils::is_safe_single_name;
use crate::core::java::{clear_java_cache, load_java_config};
use crate::core::launcher::RunningInstances;
use crate::core::mojang::{get_dawnland_dir, get_minecraft_base};
use crate::core::screenshots::{get_thumbnail_cache_dir, ScreenshotsDb};
use crate::core::statistics::StatisticsDb;
use crate::core::task::TaskManager;
use crate::core::translation::{get_translations_db_path, vacuum_default_db};
use crate::error::AppError;

const BACKGROUND_CONFIG_FILENAME: &str = "background.json";
const LLAMA_LOG_FILENAME: &str = "llama-server.log";

const SQLITE_DB_FILES: [(&str, &str); 5] = [
    ("tasks", "tasks.db"),
    ("crash_history", "crash_history.db"),
    ("statistics", "statistics.db"),
    ("screenshots", "screenshots.db"),
    ("translations", "translations.db"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageScanProgress {
    pub stage: String,
    pub progress: u8,
    pub total: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskVolumeInfo {
    pub mount_point: String,
    pub name: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub is_primary: bool,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageCategorySummary {
    pub id: String,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub tier: u8,
    pub path: String,
    pub cleanable_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceStorageItem {
    pub id: String,
    pub display_name: String,
    pub logical_bytes: u64,
    pub exclusive_reclaimable_bytes: u64,
    pub shared_hardlink_bytes: u64,
    pub cleanable_bytes: u64,
    pub logs_bytes: u64,
    pub crash_reports_bytes: u64,
    pub natives_bytes: u64,
    pub file_count: u64,
    pub is_running: bool,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiModelStorageItem {
    pub filename: String,
    pub size_bytes: u64,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiEngineStorageItem {
    pub installed: bool,
    pub size_bytes: u64,
    pub log_bytes: u64,
    pub is_busy: bool,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JdkStorageItem {
    pub name: String,
    pub path: String,
    pub source: String,
    pub size_bytes: u64,
    pub is_in_use: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseStorageItem {
    pub id: String,
    pub filename: String,
    pub size_bytes: u64,
    pub wal_shm_bytes: u64,
    pub exists: bool,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageOverview {
    pub total_logical_bytes: u64,
    pub total_physical_bytes: u64,
    pub hardlink_saved_bytes: u64,
    pub total_reclaimable_bytes: u64,
    pub minecraft_base_path: String,
    pub dawnland_dir_path: String,
    pub app_data_dir_path: Option<String>,
    pub custom_java_dir_path: Option<String>,
    pub scanned_at_epoch_ms: u64,
    pub volumes: Vec<DiskVolumeInfo>,
    pub categories: Vec<StorageCategorySummary>,
    pub cleanable_items: Vec<StorageCategorySummary>,
    pub instances: Vec<InstanceStorageItem>,
    pub ai_models: Vec<AiModelStorageItem>,
    pub ai_engine: AiEngineStorageItem,
    pub jdks: Vec<JdkStorageItem>,
    pub databases: Vec<DatabaseStorageItem>,
    pub configs_bytes: u64,
    pub configs_file_count: u64,
    pub active_background_bytes: u64,
    pub stale_backgrounds_bytes: u64,
    pub screenshot_thumbs_bytes: u64,
    pub mod_cache_bytes: u64,
    pub version_cache_bytes: u64,
    pub temp_bytes: u64,
    pub launcher_logs_bytes: u64,
    pub launcher_logs_reclaimable_bytes: u64,
    pub instance_logs_bytes: u64,
    pub instance_crash_reports_bytes: u64,
    pub instance_natives_bytes: u64,
    pub ai_engine_log_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedCleanupItem {
    pub category: String,
    pub target: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageCleanReport {
    pub freed_bytes: u64,
    pub removed_files: u64,
    pub category_freed_bytes: HashMap<String, u64>,
    pub skipped_items: Vec<SkippedCleanupItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DeleteStorageTarget {
    AiModel { filename: String },
    AiEngine,
    PortableJdk { path: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteStorageItemResult {
    pub freed_bytes: u64,
    pub removed_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseCompactReport {
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub freed_bytes: u64,
    pub cleared_tasks: bool,
    pub compacted_databases: Vec<String>,
    pub failed_databases: Vec<String>,
}

#[derive(Debug, Clone)]
struct StorageRoots {
    minecraft_base: PathBuf,
    dawnland_dir: PathBuf,
    app_data_dir: Option<PathBuf>,
    custom_java_dir: Option<PathBuf>,
}

#[derive(Default)]
struct PhysicalLedger {
    seen: HashSet<(u64, u64)>,
    total_logical: u64,
    total_physical: u64,
}

impl PhysicalLedger {
    fn record_file(&mut self, path: &Path, fallback_size: u64) -> (u64, u64) {
        match file_identity(path) {
            Ok(id) => {
                let size = id.size;
                self.total_logical = self.total_logical.saturating_add(size);
                if (id.volume_id == 0 && id.file_id == 0)
                    || self.seen.insert((id.volume_id, id.file_id))
                {
                    self.total_physical = self.total_physical.saturating_add(size);
                    (size, size)
                } else {
                    (size, 0)
                }
            }
            Err(_) => {
                self.total_logical = self.total_logical.saturating_add(fallback_size);
                self.total_physical = self.total_physical.saturating_add(fallback_size);
                (fallback_size, fallback_size)
            }
        }
    }
}

#[derive(Default)]
struct SizeBucket {
    logical: u64,
    physical: u64,
    files: u64,
}

impl SizeBucket {
    fn record(&mut self, ledger: &mut PhysicalLedger, path: &Path, fallback_size: u64) -> (u64, u64) {
        let (logical, physical) = ledger.record_file(path, fallback_size);
        self.logical = self.logical.saturating_add(logical);
        self.physical = self.physical.saturating_add(physical);
        self.files = self.files.saturating_add(1);
        (logical, physical)
    }
}

fn emit_progress(app: &AppHandle, stage: &str, progress: u8, total: u8) {
    let _ = app.emit(
        "storage-scan-progress",
        StorageScanProgress {
            stage: stage.to_string(),
            progress,
            total,
        },
    );
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn clean_display_path(path: &Path) -> String {
    let s = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{}", stripped);
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    s
}

fn normalize_for_compare(path: &Path) -> PathBuf {
    let s = clean_display_path(path);
    #[cfg(windows)]
    {
        PathBuf::from(s.to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(s)
    }
}

fn path_is_inside(candidate: &Path, root: &Path) -> bool {
    let cand_norm = normalize_for_compare(candidate);
    let root_norm = normalize_for_compare(root);
    cand_norm.starts_with(&root_norm)
}

fn path_is_strictly_inside(candidate: &Path, root: &Path) -> bool {
    let cand_norm = normalize_for_compare(candidate);
    let root_norm = normalize_for_compare(root);
    cand_norm != root_norm && cand_norm.starts_with(&root_norm)
}

fn is_today_active_launcher_log(filename: &str) -> bool {
    let today_utc = Utc::now().format("%Y-%m-%d").to_string();
    let today_local = Local::now().format("%Y-%m-%d").to_string();
    let is_dawnland_log = filename == "dawnland.log" || filename.starts_with("dawnland.log.");
    if !is_dawnland_log {
        return false;
    }
    filename == "dawnland.log" || filename.ends_with(&today_utc) || filename.ends_with(&today_local)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveBackgroundConfig {
    NoneConfigured,
    Active(String),
    Unreadable(String),
}

fn read_active_background_config(app_data_dir: &Path) -> ActiveBackgroundConfig {
    let config_path = app_data_dir.join(BACKGROUND_CONFIG_FILENAME);
    let content = match std::fs::read_to_string(&config_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ActiveBackgroundConfig::NoneConfigured;
        }
        Err(e) => {
            return ActiveBackgroundConfig::Unreadable(e.to_string());
        }
    };
    match serde_json::from_str::<BackgroundSettings>(&content) {
        Ok(parsed) => match parsed.sanitized().image_file {
            Some(file) => ActiveBackgroundConfig::Active(file),
            None => ActiveBackgroundConfig::NoneConfigured,
        },
        Err(e) => ActiveBackgroundConfig::Unreadable(e.to_string()),
    }
}

fn read_instance_display_name(inst_dir: &Path, fallback_id: &str) -> String {
    let config_path = inst_dir.join("dlml.json");
    if let Ok(content) = std::fs::read_to_string(config_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(name) = val
                .get("displayName")
                .or_else(|| val.get("display_name"))
                .or_else(|| val.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return name.to_string();
            }
        }
    }
    fallback_id.to_string()
}

fn scan_dir_into_bucket(dir: &Path, ledger: &mut PhysicalLedger, bucket: &mut SizeBucket) {
    if !dir.is_dir() {
        return;
    }
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_file() {
            let fallback = entry.metadata().map(|m| m.len()).unwrap_or(0);
            bucket.record(ledger, entry.path(), fallback);
        }
    }
}

fn resolve_disk_volumes(roots: &StorageRoots) -> Vec<DiskVolumeInfo> {
    let disks = Disks::new_with_refreshed_list();
    let mut role_targets: Vec<(&str, &Path)> = vec![
        ("minecraft", &roots.minecraft_base),
        ("dawnland", &roots.dawnland_dir),
    ];
    if let Some(ref app_data) = roots.app_data_dir {
        role_targets.push(("app_data", app_data.as_path()));
    }
    if let Some(ref custom_jdk) = roots.custom_java_dir {
        role_targets.push(("custom_jdk", custom_jdk.as_path()));
    }

    let mut volumes_map: HashMap<String, DiskVolumeInfo> = HashMap::new();
    let primary_canon = std::fs::canonicalize(&roots.minecraft_base)
        .unwrap_or_else(|_| roots.minecraft_base.clone());

    for (role, target_path) in role_targets {
        let canon = std::fs::canonicalize(target_path).unwrap_or_else(|_| target_path.to_path_buf());
        let target_norm = normalize_for_compare(&canon);

        let matched = disks
            .list()
            .iter()
            .filter(|disk| {
                let mount_norm = normalize_for_compare(disk.mount_point());
                target_norm.starts_with(&mount_norm)
            })
            .max_by_key(|disk| clean_display_path(disk.mount_point()).len());

        if let Some(disk) = matched {
            let mount_str = clean_display_path(disk.mount_point());
            let key = mount_str.to_ascii_lowercase();
            let is_primary = {
                let prim_norm = normalize_for_compare(&primary_canon);
                let mount_norm = normalize_for_compare(disk.mount_point());
                prim_norm.starts_with(&mount_norm) && role == "minecraft"
            };
            let entry = volumes_map.entry(key).or_insert_with(|| {
                let total = disk.total_space();
                let available = disk.available_space();
                DiskVolumeInfo {
                    mount_point: mount_str,
                    name: disk.name().to_string_lossy().to_string(),
                    total_bytes: total,
                    available_bytes: available,
                    used_bytes: total.saturating_sub(available),
                    is_primary,
                    roles: Vec::new(),
                }
            });
            if is_primary {
                entry.is_primary = true;
            }
            if !entry.roles.iter().any(|r| r == role) {
                entry.roles.push(role.to_string());
            }
        }
    }

    let mut volumes: Vec<DiskVolumeInfo> = volumes_map.into_values().collect();
    volumes.sort_by(|a, b| b.is_primary.cmp(&a.is_primary).then_with(|| a.mount_point.cmp(&b.mount_point)));
    volumes
}

async fn resolve_storage_roots(app: &AppHandle) -> StorageRoots {
    let minecraft_base = get_minecraft_base().clone();
    let dawnland_dir = get_dawnland_dir().clone();
    let app_data_dir = get_background_storage_root(app).ok();
    let default_runtimes = dawnland_dir.join("runtimes");
    let custom_java_dir = load_java_config()
        .await
        .custom_download_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| {
            let p_norm = normalize_for_compare(p);
            let def_norm = normalize_for_compare(&default_runtimes);
            p_norm != def_norm
        });

    StorageRoots {
        minecraft_base,
        dawnland_dir,
        app_data_dir,
        custom_java_dir,
    }
}

fn build_storage_overview_blocking(
    roots: &StorageRoots,
    running_instances: &HashSet<String>,
    running_java_paths: &[PathBuf],
    ai_engine_busy: bool,
    on_stage: impl Fn(&str, u8, u8),
) -> StorageOverview {
    let total_stages = 6u8;
    let mut ledger = PhysicalLedger::default();

    let running_lower: HashSet<String> = running_instances
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let running_java_canon: Vec<PathBuf> = running_java_paths
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();

    // Stage 1: Instances (.minecraft/versions/*) + root .minecraft/logs & crash-reports
    on_stage("instances", 1, total_stages);
    let versions_dir = roots.minecraft_base.join("versions");
    let mut instances_bucket = SizeBucket::default();
    let mut instance_logs_bucket = SizeBucket::default();
    let mut instance_crashes_bucket = SizeBucket::default();
    let mut instance_natives_bucket = SizeBucket::default();
    let mut instances = Vec::new();

    if versions_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&versions_dir) {
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_dir() {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().to_string();
                let inst_dir = entry.path();
                let display_name = read_instance_display_name(&inst_dir, &id);
                let is_running = running_lower.contains(&id.to_ascii_lowercase());

                let mut inst_logical = 0u64;
                let mut inst_files = 0u64;
                let mut inst_logs = 0u64;
                let mut inst_crashes = 0u64;
                let mut inst_natives = 0u64;
                // (volume_id, file_id) -> (count_inside_instance, os_nlink, file_size)
                let mut inst_id_counts: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
                let mut inst_unidentified_bytes = 0u64;

                for sub in WalkDir::new(&inst_dir).follow_links(false).into_iter().flatten() {
                    if !sub.file_type().is_file() {
                        continue;
                    }
                    let path = sub.path();
                    let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
                    let rel = match path.strip_prefix(&inst_dir) {
                        Ok(r) => r,
                        Err(_) => continue,
                    };
                    let top_comp = rel
                        .components()
                        .next()
                        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase());

                    match top_comp.as_deref() {
                        Some("logs") => {
                            let (logical, _) = instance_logs_bucket.record(&mut ledger, path, fallback);
                            inst_logs = inst_logs.saturating_add(logical);
                        }
                        Some("crash-reports") => {
                            let (logical, _) = instance_crashes_bucket.record(&mut ledger, path, fallback);
                            inst_crashes = inst_crashes.saturating_add(logical);
                        }
                        Some("natives") => {
                            let (logical, _) = instance_natives_bucket.record(&mut ledger, path, fallback);
                            inst_natives = inst_natives.saturating_add(logical);
                        }
                        _ => {
                            let (logical, _) = instances_bucket.record(&mut ledger, path, fallback);
                            inst_logical = inst_logical.saturating_add(logical);
                            inst_files = inst_files.saturating_add(1);
                            match file_identity(path) {
                                Ok(fid) if !(fid.volume_id == 0 && fid.file_id == 0) => {
                                    let entry = inst_id_counts
                                        .entry((fid.volume_id, fid.file_id))
                                        .or_insert((0, fid.nlink, fid.size));
                                    entry.0 = entry.0.saturating_add(1);
                                }
                                _ => {
                                    inst_unidentified_bytes = inst_unidentified_bytes.saturating_add(logical);
                                }
                            }
                        }
                    }
                }

                let mut exclusive_bytes = inst_unidentified_bytes;
                for (count_in_inst, os_nlink, size) in inst_id_counts.values() {
                    if *os_nlink <= 1 || *count_in_inst >= *os_nlink {
                        exclusive_bytes = exclusive_bytes.saturating_add(*size);
                    }
                }
                exclusive_bytes = exclusive_bytes.min(inst_logical);
                let shared_bytes = inst_logical.saturating_sub(exclusive_bytes);
                let cleanable = inst_logs
                    .saturating_add(inst_crashes)
                    .saturating_add(inst_natives);

                instances.push(InstanceStorageItem {
                    id,
                    display_name,
                    logical_bytes: inst_logical,
                    exclusive_reclaimable_bytes: exclusive_bytes,
                    shared_hardlink_bytes: shared_bytes,
                    cleanable_bytes: cleanable,
                    logs_bytes: inst_logs,
                    crash_reports_bytes: inst_crashes,
                    natives_bytes: inst_natives,
                    file_count: inst_files,
                    is_running,
                    path: clean_display_path(&inst_dir),
                });
            }
        }
    }
    instances.sort_by(|a, b| b.logical_bytes.cmp(&a.logical_bytes).then_with(|| a.display_name.cmp(&b.display_name)));

    // Root .minecraft/logs & .minecraft/crash-reports
    scan_dir_into_bucket(&roots.minecraft_base.join("logs"), &mut ledger, &mut instance_logs_bucket);
    scan_dir_into_bucket(
        &roots.minecraft_base.join("crash-reports"),
        &mut ledger,
        &mut instance_crashes_bucket,
    );

    // Stage 2: Shared game files (.minecraft/assets, libraries) + global_assets
    on_stage("shared_game_files", 2, total_stages);
    let mut shared_game_bucket = SizeBucket::default();
    let assets_dir = roots.minecraft_base.join("assets");
    let libraries_dir = roots.minecraft_base.join("libraries");
    scan_dir_into_bucket(&assets_dir, &mut ledger, &mut shared_game_bucket);
    scan_dir_into_bucket(&libraries_dir, &mut ledger, &mut shared_game_bucket);

    let global_assets_dir = roots.minecraft_base.join("global_assets");
    let mut global_assets_bucket = SizeBucket::default();
    scan_dir_into_bucket(&global_assets_dir, &mut ledger, &mut global_assets_bucket);

    // Stage 3: Global mod cache pool (.dawnland/pools/objects) + GC estimate
    on_stage("mod_pool", 3, total_stages);
    let pools_dir = roots.dawnland_dir.join("pools");
    let mut mod_pool_bucket = SizeBucket::default();
    scan_dir_into_bucket(&pools_dir, &mut ledger, &mut mod_pool_bucket);

    let cache_paths = CachePaths {
        dawnland_dir: roots.dawnland_dir.clone(),
        minecraft_base: roots.minecraft_base.clone(),
    };
    let gc_estimate = estimate_reclaimable_gc(&cache_paths);

    // Stage 4: Caches, temp files, launcher logs, backgrounds
    on_stage("caches_and_logs", 4, total_stages);
    let mut temp_bucket = SizeBucket::default();
    let temp_dir = roots.dawnland_dir.join("temp");
    scan_dir_into_bucket(&temp_dir, &mut ledger, &mut temp_bucket);

    let mut caches_bucket = SizeBucket::default();
    let mut mod_cache_bucket = SizeBucket::default();
    let mut version_cache_bucket = SizeBucket::default();
    let mut screenshot_thumbs_bucket = SizeBucket::default();

    let mod_cache_dir = roots.minecraft_base.join(".mod_cache");
    scan_dir_into_bucket(&mod_cache_dir, &mut ledger, &mut mod_cache_bucket);
    caches_bucket.logical = caches_bucket.logical.saturating_add(mod_cache_bucket.logical);
    caches_bucket.physical = caches_bucket.physical.saturating_add(mod_cache_bucket.physical);
    caches_bucket.files = caches_bucket.files.saturating_add(mod_cache_bucket.files);

    let thumb_dir = get_thumbnail_cache_dir(&roots.minecraft_base);
    let dawnland_cache_dir = roots.dawnland_dir.join("cache");
    if dawnland_cache_dir.is_dir() {
        for sub in WalkDir::new(&dawnland_cache_dir).follow_links(false).into_iter().flatten() {
            if !sub.file_type().is_file() {
                continue;
            }
            let path = sub.path();
            let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
            if path_is_inside(path, &thumb_dir) {
                let (l, p) = screenshot_thumbs_bucket.record(&mut ledger, path, fallback);
                caches_bucket.logical = caches_bucket.logical.saturating_add(l);
                caches_bucket.physical = caches_bucket.physical.saturating_add(p);
                caches_bucket.files = caches_bucket.files.saturating_add(1);
            } else {
                let (l, p) = version_cache_bucket.record(&mut ledger, path, fallback);
                caches_bucket.logical = caches_bucket.logical.saturating_add(l);
                caches_bucket.physical = caches_bucket.physical.saturating_add(p);
                caches_bucket.files = caches_bucket.files.saturating_add(1);
            }
        }
    }

    let mut launcher_logs_bucket = SizeBucket::default();
    let mut launcher_logs_reclaimable = 0u64;
    let launcher_logs_dir = roots.dawnland_dir.join("logs");
    if launcher_logs_dir.is_dir() {
        for sub in WalkDir::new(&launcher_logs_dir).follow_links(false).into_iter().flatten() {
            if !sub.file_type().is_file() {
                continue;
            }
            let path = sub.path();
            let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
            let (logical, _) = launcher_logs_bucket.record(&mut ledger, path, fallback);
            let fname = sub.file_name().to_string_lossy();
            if !is_today_active_launcher_log(&fname) {
                launcher_logs_reclaimable = launcher_logs_reclaimable.saturating_add(logical);
            }
        }
    }

    // app_data_dir/backgrounds (active vs unreferenced)
    let mut active_bg_bucket = SizeBucket::default();
    let mut stale_bg_bucket = SizeBucket::default();
    if let Some(ref app_data_dir) = roots.app_data_dir {
        let bg_config = read_active_background_config(app_data_dir);
        let bg_config_unreadable = match &bg_config {
            ActiveBackgroundConfig::Unreadable(reason) => {
                tracing::warn!(
                    "Skipping stale background classification because background.json could not be read/parsed: {}",
                    reason
                );
                true
            }
            _ => false,
        };
        let bg_dir = backgrounds_dir_from_root(app_data_dir);
        if bg_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&bg_dir) {
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() || !ft.is_file() {
                        continue;
                    }
                    let path = entry.path();
                    let fallback = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    let fname = entry.file_name().to_string_lossy().to_string();
                    let is_protected = bg_config_unreadable
                        || matches!(&bg_config, ActiveBackgroundConfig::Active(active) if active == &fname);
                    if is_protected {
                        active_bg_bucket.record(&mut ledger, &path, fallback);
                    } else {
                        let (l, p) = stale_bg_bucket.record(&mut ledger, &path, fallback);
                        caches_bucket.logical = caches_bucket.logical.saturating_add(l);
                        caches_bucket.physical = caches_bucket.physical.saturating_add(p);
                        caches_bucket.files = caches_bucket.files.saturating_add(1);
                    }
                }
            }
        }
    }

    // Stage 5: Local AI models, AI engine, portable JDKs
    on_stage("ai_and_java", 5, total_stages);
    let models_dir = roots.dawnland_dir.join("models");
    let mut ai_models_bucket = SizeBucket::default();
    let mut ai_models = Vec::new();
    if models_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&models_dir) {
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_file() {
                    continue;
                }
                let path = entry.path();
                let fallback = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let (logical, _) = ai_models_bucket.record(&mut ledger, &path, fallback);
                ai_models.push(AiModelStorageItem {
                    filename: entry.file_name().to_string_lossy().to_string(),
                    size_bytes: logical,
                    path: clean_display_path(&path),
                });
            }
        }
    }
    ai_models.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.filename.cmp(&b.filename)));

    let engine_dir = roots.dawnland_dir.join("ai_engine");
    let mut ai_engine_bucket = SizeBucket::default();
    let mut ai_engine_log_bucket = SizeBucket::default();
    let mut engine_installed = false;
    if engine_dir.is_dir() {
        for sub in WalkDir::new(&engine_dir).follow_links(false).into_iter().flatten() {
            if !sub.file_type().is_file() {
                continue;
            }
            let path = sub.path();
            let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
            let fname = sub.file_name().to_string_lossy();
            if fname == LLAMA_LOG_FILENAME {
                ai_engine_log_bucket.record(&mut ledger, path, fallback);
            } else {
                ai_engine_bucket.record(&mut ledger, path, fallback);
                engine_installed = true;
            }
        }
    }
    let ai_engine = AiEngineStorageItem {
        installed: engine_installed,
        size_bytes: ai_engine_bucket.logical,
        log_bytes: ai_engine_log_bucket.logical,
        is_busy: ai_engine_busy,
        path: clean_display_path(&engine_dir),
    };

    let mut jdks_bucket = SizeBucket::default();
    let mut jdks = Vec::new();
    let mut jdk_roots: Vec<(&str, PathBuf)> = vec![("default", roots.dawnland_dir.join("runtimes"))];
    if let Some(ref custom_dir) = roots.custom_java_dir {
        jdk_roots.push(("custom", custom_dir.clone()));
    }

    for (source, jdk_root) in jdk_roots {
        if !jdk_root.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&jdk_root) {
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_dir() {
                    continue;
                }
                let dir_path = entry.path();
                let mut item_bucket = SizeBucket::default();
                scan_dir_into_bucket(&dir_path, &mut ledger, &mut item_bucket);
                jdks_bucket.logical = jdks_bucket.logical.saturating_add(item_bucket.logical);
                jdks_bucket.physical = jdks_bucket.physical.saturating_add(item_bucket.physical);
                jdks_bucket.files = jdks_bucket.files.saturating_add(item_bucket.files);

                let canon_dir = std::fs::canonicalize(&dir_path).unwrap_or_else(|_| dir_path.clone());
                let is_in_use = running_java_canon
                    .iter()
                    .any(|exe| path_is_inside(exe, &canon_dir));

                jdks.push(JdkStorageItem {
                    name: entry.file_name().to_string_lossy().to_string(),
                    path: clean_display_path(&dir_path),
                    source: source.to_string(),
                    size_bytes: item_bucket.logical,
                    is_in_use,
                });
            }
        }
    }
    jdks.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.name.cmp(&b.name)));

    // Stage 6: Databases, configs, .dawnland/instances, and any remaining files
    on_stage("databases_and_configs", 6, total_stages);
    let mut db_config_bucket = SizeBucket::default();
    let mut databases = Vec::new();
    let mut accounted_dawnland_db_files: HashSet<String> = HashSet::new();

    for (db_id, filename) in SQLITE_DB_FILES {
        let db_path = roots.dawnland_dir.join(filename);
        let wal_path = roots.dawnland_dir.join(format!("{}-wal", filename));
        let shm_path = roots.dawnland_dir.join(format!("{}-shm", filename));

        accounted_dawnland_db_files.insert(filename.to_string());
        accounted_dawnland_db_files.insert(format!("{}-wal", filename));
        accounted_dawnland_db_files.insert(format!("{}-shm", filename));

        let mut db_bytes = 0u64;
        let mut wal_shm_bytes = 0u64;
        let exists = db_path.is_file();
        if exists {
            let fallback = std::fs::symlink_metadata(&db_path).map(|m| m.len()).unwrap_or(0);
            let (l, _) = db_config_bucket.record(&mut ledger, &db_path, fallback);
            db_bytes = l;
        }
        for sidecar in [&wal_path, &shm_path] {
            if sidecar.is_file() {
                let fallback = std::fs::symlink_metadata(sidecar).map(|m| m.len()).unwrap_or(0);
                let (l, _) = db_config_bucket.record(&mut ledger, sidecar, fallback);
                wal_shm_bytes = wal_shm_bytes.saturating_add(l);
            }
        }

        databases.push(DatabaseStorageItem {
            id: db_id.to_string(),
            filename: filename.to_string(),
            size_bytes: db_bytes,
            wal_shm_bytes,
            exists,
            path: clean_display_path(&db_path),
        });
    }

    let mut configs_bytes = active_bg_bucket.logical;
    let mut configs_file_count = active_bg_bucket.files;
    db_config_bucket.logical = db_config_bucket.logical.saturating_add(active_bg_bucket.logical);
    db_config_bucket.physical = db_config_bucket.physical.saturating_add(active_bg_bucket.physical);
    db_config_bucket.files = db_config_bucket.files.saturating_add(active_bg_bucket.files);

    // Top-level files under .dawnland (all known & custom configs)
    if roots.dawnland_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&roots.dawnland_dir) {
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_file() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().to_string();
                if accounted_dawnland_db_files.contains(&fname) {
                    continue;
                }
                let path = entry.path();
                let fallback = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let (l, _) = db_config_bucket.record(&mut ledger, &path, fallback);
                configs_bytes = configs_bytes.saturating_add(l);
                configs_file_count = configs_file_count.saturating_add(1);
            }
        }
    }

    // .dawnland/instances (server metadata)
    let dawnland_instances_dir = roots.dawnland_dir.join("instances");
    if dawnland_instances_dir.is_dir() {
        let mut srv_bucket = SizeBucket::default();
        scan_dir_into_bucket(&dawnland_instances_dir, &mut ledger, &mut srv_bucket);
        db_config_bucket.logical = db_config_bucket.logical.saturating_add(srv_bucket.logical);
        db_config_bucket.physical = db_config_bucket.physical.saturating_add(srv_bucket.physical);
        db_config_bucket.files = db_config_bucket.files.saturating_add(srv_bucket.files);
        configs_bytes = configs_bytes.saturating_add(srv_bucket.logical);
        configs_file_count = configs_file_count.saturating_add(srv_bucket.files);
    }

    // app_data_dir/background.json
    if let Some(ref app_data_dir) = roots.app_data_dir {
        let bg_cfg = app_data_dir.join(BACKGROUND_CONFIG_FILENAME);
        if bg_cfg.is_file() {
            let fallback = std::fs::symlink_metadata(&bg_cfg).map(|m| m.len()).unwrap_or(0);
            let (l, _) = db_config_bucket.record(&mut ledger, &bg_cfg, fallback);
            configs_bytes = configs_bytes.saturating_add(l);
            configs_file_count = configs_file_count.saturating_add(1);
        }
    }

    // Aggregate Tier 1 cleanable items
    let logs_and_crashes_logical = launcher_logs_bucket
        .logical
        .saturating_add(instance_logs_bucket.logical)
        .saturating_add(instance_crashes_bucket.logical)
        .saturating_add(ai_engine_log_bucket.logical);
    let logs_and_crashes_physical = launcher_logs_bucket
        .physical
        .saturating_add(instance_logs_bucket.physical)
        .saturating_add(instance_crashes_bucket.physical)
        .saturating_add(ai_engine_log_bucket.physical);
    let logs_and_crashes_files = launcher_logs_bucket
        .files
        .saturating_add(instance_logs_bucket.files)
        .saturating_add(instance_crashes_bucket.files)
        .saturating_add(ai_engine_log_bucket.files);
    let logs_and_crashes_reclaimable = launcher_logs_reclaimable
        .saturating_add(instance_logs_bucket.logical)
        .saturating_add(instance_crashes_bucket.logical)
        .saturating_add(if ai_engine_busy { 0 } else { ai_engine_log_bucket.logical });

    let caches_reclaimable = gc_estimate
        .mod_cache_bytes
        .saturating_add(gc_estimate.version_cache_bytes)
        .saturating_add(screenshot_thumbs_bucket.logical)
        .saturating_add(stale_bg_bucket.logical)
        .min(caches_bucket.logical);

    let shared_reclaimable = gc_estimate
        .shared_assets_orphan_bytes
        .saturating_add(gc_estimate.shared_libraries_orphan_bytes)
        .min(shared_game_bucket.logical);

    let pool_reclaimable = gc_estimate.pool_orphan_bytes.min(mod_pool_bucket.logical);

    let categories = vec![
        StorageCategorySummary {
            id: "instances".to_string(),
            logical_bytes: instances_bucket.logical,
            physical_bytes: instances_bucket.physical,
            reclaimable_bytes: 0,
            file_count: instances_bucket.files,
            tier: 3,
            path: clean_display_path(&versions_dir),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "shared_game_files".to_string(),
            logical_bytes: shared_game_bucket.logical,
            physical_bytes: shared_game_bucket.physical,
            reclaimable_bytes: shared_reclaimable,
            file_count: shared_game_bucket.files,
            tier: 1,
            path: clean_display_path(&assets_dir),
            cleanable_id: Some("shared_assets_libraries".to_string()),
        },
        StorageCategorySummary {
            id: "mod_pool".to_string(),
            logical_bytes: mod_pool_bucket.logical,
            physical_bytes: mod_pool_bucket.physical,
            reclaimable_bytes: pool_reclaimable,
            file_count: mod_pool_bucket.files,
            tier: 1,
            path: clean_display_path(&pools_dir),
            cleanable_id: Some("pool_orphans".to_string()),
        },
        StorageCategorySummary {
            id: "ai_models".to_string(),
            logical_bytes: ai_models_bucket.logical,
            physical_bytes: ai_models_bucket.physical,
            reclaimable_bytes: ai_models_bucket.logical,
            file_count: ai_models_bucket.files,
            tier: 2,
            path: clean_display_path(&models_dir),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "ai_engine".to_string(),
            logical_bytes: ai_engine_bucket.logical,
            physical_bytes: ai_engine_bucket.physical,
            reclaimable_bytes: ai_engine_bucket.logical,
            file_count: ai_engine_bucket.files,
            tier: 2,
            path: clean_display_path(&engine_dir),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "portable_jdks".to_string(),
            logical_bytes: jdks_bucket.logical,
            physical_bytes: jdks_bucket.physical,
            reclaimable_bytes: jdks_bucket.logical,
            file_count: jdks_bucket.files,
            tier: 2,
            path: clean_display_path(&roots.dawnland_dir.join("runtimes")),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "caches".to_string(),
            logical_bytes: caches_bucket.logical,
            physical_bytes: caches_bucket.physical,
            reclaimable_bytes: caches_reclaimable,
            file_count: caches_bucket.files,
            tier: 1,
            path: clean_display_path(&dawnland_cache_dir),
            cleanable_id: Some("caches".to_string()),
        },
        StorageCategorySummary {
            id: "temp_files".to_string(),
            logical_bytes: temp_bucket.logical,
            physical_bytes: temp_bucket.physical,
            reclaimable_bytes: temp_bucket.logical,
            file_count: temp_bucket.files,
            tier: 1,
            path: clean_display_path(&temp_dir),
            cleanable_id: Some("temp_files".to_string()),
        },
        StorageCategorySummary {
            id: "logs_and_crashes".to_string(),
            logical_bytes: logs_and_crashes_logical,
            physical_bytes: logs_and_crashes_physical,
            reclaimable_bytes: logs_and_crashes_reclaimable,
            file_count: logs_and_crashes_files,
            tier: 1,
            path: clean_display_path(&launcher_logs_dir),
            cleanable_id: Some("logs_and_crashes".to_string()),
        },
        StorageCategorySummary {
            id: "instance_natives".to_string(),
            logical_bytes: instance_natives_bucket.logical,
            physical_bytes: instance_natives_bucket.physical,
            reclaimable_bytes: instance_natives_bucket.logical,
            file_count: instance_natives_bucket.files,
            tier: 1,
            path: clean_display_path(&versions_dir),
            cleanable_id: Some("instance_natives".to_string()),
        },
        StorageCategorySummary {
            id: "databases_and_configs".to_string(),
            logical_bytes: db_config_bucket.logical,
            physical_bytes: db_config_bucket.physical,
            reclaimable_bytes: 0,
            file_count: db_config_bucket.files,
            tier: 3,
            path: clean_display_path(&roots.dawnland_dir),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "global_assets".to_string(),
            logical_bytes: global_assets_bucket.logical,
            physical_bytes: global_assets_bucket.physical,
            reclaimable_bytes: 0,
            file_count: global_assets_bucket.files,
            tier: 3,
            path: clean_display_path(&global_assets_dir),
            cleanable_id: None,
        },
    ];

    let cleanable_items = vec![
        StorageCategorySummary {
            id: "pool_orphans".to_string(),
            logical_bytes: mod_pool_bucket.logical,
            physical_bytes: mod_pool_bucket.physical,
            reclaimable_bytes: pool_reclaimable,
            file_count: gc_estimate.pool_orphan_files,
            tier: 1,
            path: clean_display_path(&pools_dir),
            cleanable_id: Some("pool_orphans".to_string()),
        },
        StorageCategorySummary {
            id: "shared_assets_libraries".to_string(),
            logical_bytes: shared_game_bucket.logical,
            physical_bytes: shared_game_bucket.physical,
            reclaimable_bytes: shared_reclaimable,
            file_count: shared_game_bucket.files,
            tier: 1,
            path: clean_display_path(&assets_dir),
            cleanable_id: Some("shared_assets_libraries".to_string()),
        },
        StorageCategorySummary {
            id: "temp_files".to_string(),
            logical_bytes: temp_bucket.logical,
            physical_bytes: temp_bucket.physical,
            reclaimable_bytes: temp_bucket.logical,
            file_count: temp_bucket.files,
            tier: 1,
            path: clean_display_path(&temp_dir),
            cleanable_id: Some("temp_files".to_string()),
        },
        StorageCategorySummary {
            id: "caches".to_string(),
            logical_bytes: caches_bucket.logical,
            physical_bytes: caches_bucket.physical,
            reclaimable_bytes: caches_reclaimable,
            file_count: caches_bucket.files,
            tier: 1,
            path: clean_display_path(&dawnland_cache_dir),
            cleanable_id: Some("caches".to_string()),
        },
        StorageCategorySummary {
            id: "logs_and_crashes".to_string(),
            logical_bytes: logs_and_crashes_logical,
            physical_bytes: logs_and_crashes_physical,
            reclaimable_bytes: logs_and_crashes_reclaimable,
            file_count: logs_and_crashes_files,
            tier: 1,
            path: clean_display_path(&launcher_logs_dir),
            cleanable_id: Some("logs_and_crashes".to_string()),
        },
        StorageCategorySummary {
            id: "instance_natives".to_string(),
            logical_bytes: instance_natives_bucket.logical,
            physical_bytes: instance_natives_bucket.physical,
            reclaimable_bytes: instance_natives_bucket.logical,
            file_count: instance_natives_bucket.files,
            tier: 1,
            path: clean_display_path(&versions_dir),
            cleanable_id: Some("instance_natives".to_string()),
        },
    ];

    let total_reclaimable_bytes: u64 = cleanable_items
        .iter()
        .map(|c| c.reclaimable_bytes)
        .fold(0u64, u64::saturating_add);

    let volumes = resolve_disk_volumes(roots);
    let hardlink_saved_bytes = ledger.total_logical.saturating_sub(ledger.total_physical);

    StorageOverview {
        total_logical_bytes: ledger.total_logical,
        total_physical_bytes: ledger.total_physical,
        hardlink_saved_bytes,
        total_reclaimable_bytes,
        minecraft_base_path: clean_display_path(&roots.minecraft_base),
        dawnland_dir_path: clean_display_path(&roots.dawnland_dir),
        app_data_dir_path: roots.app_data_dir.as_deref().map(clean_display_path),
        custom_java_dir_path: roots.custom_java_dir.as_deref().map(clean_display_path),
        scanned_at_epoch_ms: now_epoch_ms(),
        volumes,
        categories,
        cleanable_items,
        instances,
        ai_models,
        ai_engine,
        jdks,
        databases,
        configs_bytes,
        configs_file_count,
        active_background_bytes: active_bg_bucket.logical,
        stale_backgrounds_bytes: stale_bg_bucket.logical,
        screenshot_thumbs_bytes: screenshot_thumbs_bucket.logical,
        mod_cache_bytes: mod_cache_bucket.logical,
        version_cache_bytes: version_cache_bucket.logical,
        temp_bytes: temp_bucket.logical,
        launcher_logs_bytes: launcher_logs_bucket.logical,
        launcher_logs_reclaimable_bytes: launcher_logs_reclaimable,
        instance_logs_bytes: instance_logs_bucket.logical,
        instance_crash_reports_bytes: instance_crashes_bucket.logical,
        instance_natives_bytes: instance_natives_bucket.logical,
        ai_engine_log_bytes: ai_engine_log_bucket.logical,
    }
}

fn remove_dir_contents_counting(dir: &Path, skip_file: &dyn Fn(&str) -> bool) -> (u64, u64) {
    if !dir.is_dir() {
        return (0, 0);
    }
    let mut freed = 0u64;
    let mut removed = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if skip_file(&fname) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            let len = meta.len();
            if std::fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(len);
                removed = removed.saturating_add(1);
            }
        } else if meta.is_dir() {
            let (sub_f, sub_r) = remove_dir_contents_counting(&path, &|_| false);
            freed = freed.saturating_add(sub_f);
            removed = removed.saturating_add(sub_r);
            let _ = std::fs::remove_dir(&path);
        }
    }
    (freed, removed)
}

fn clean_stale_backgrounds(app_data_dir: &Path) -> (u64, u64, Option<SkippedCleanupItem>) {
    let bg_dir = backgrounds_dir_from_root(app_data_dir);
    let active_bg = match read_active_background_config(app_data_dir) {
        ActiveBackgroundConfig::Unreadable(reason) => {
            tracing::warn!(
                "Skipping stale background cleanup because background.json could not be read/parsed: {}",
                reason
            );
            let has_regular_file = bg_dir.is_dir()
                && std::fs::read_dir(&bg_dir)
                    .ok()
                    .map(|entries| {
                        entries.flatten().any(|e| {
                            e.file_type()
                                .map(|ft| !ft.is_symlink() && ft.is_file())
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);
            let skipped = if has_regular_file {
                Some(SkippedCleanupItem {
                    category: "caches".to_string(),
                    target: "backgrounds".to_string(),
                    reason: "background_config_unreadable".to_string(),
                })
            } else {
                None
            };
            return (0, 0, skipped);
        }
        ActiveBackgroundConfig::Active(name) => Some(name),
        ActiveBackgroundConfig::NoneConfigured => None,
    };
    let (freed, removed) =
        remove_dir_contents_counting(&bg_dir, &|fname| active_bg.as_deref() == Some(fname));
    (freed, removed, None)
}

fn list_instance_dirs_blocking(versions_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut result = Vec::new();
    let Ok(entries) = std::fs::read_dir(versions_dir) else {
        return result;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        result.push((id, entry.path()));
    }
    result
}

async fn clean_single_instance_dirs(
    id: &str,
    inst_path: &Path,
    category: &str,
    subdirs: &[&'static str],
    running_instances: Option<&RunningInstances>,
    task_manager: Option<&TaskManager>,
) -> Result<(u64, u64, Option<SkippedCleanupItem>), String> {
    let has_target = subdirs.iter().any(|sub| inst_path.join(sub).is_dir());
    if !has_target {
        return Ok((0, 0, None));
    }

    let inst_lock = crate::core::drop_install::get_instance_lock(id);
    let Ok(_inst_guard) = inst_lock.try_lock() else {
        return Ok((
            0,
            0,
            Some(SkippedCleanupItem {
                category: category.to_string(),
                target: id.to_string(),
                reason: "instance_running".to_string(),
            }),
        ));
    };

    if let Some(ri) = running_instances {
        if ri.is_instance_running(id).await {
            return Ok((
                0,
                0,
                Some(SkippedCleanupItem {
                    category: category.to_string(),
                    target: id.to_string(),
                    reason: "instance_running".to_string(),
                }),
            ));
        }
    }

    if let Some(tm) = task_manager {
        if tm.is_instance_busy(id).await || tm.is_instance_starting(id) {
            return Ok((
                0,
                0,
                Some(SkippedCleanupItem {
                    category: category.to_string(),
                    target: id.to_string(),
                    reason: "active_task".to_string(),
                }),
            ));
        }
    }

    let dirs_to_clean: Vec<PathBuf> = subdirs.iter().map(|sub| inst_path.join(sub)).collect();
    let (freed, removed) = tokio::task::spawn_blocking(move || {
        let mut total_freed = 0u64;
        let mut total_removed = 0u64;
        for dir in dirs_to_clean {
            let (f, r) = remove_dir_contents_counting(&dir, &|_| false);
            total_freed = total_freed.saturating_add(f);
            total_removed = total_removed.saturating_add(r);
        }
        (total_freed, total_removed)
    })
    .await
    .map_err(|e| format!("Instance cleanup task failed: {}", e))?;

    Ok((freed, removed, None))
}

fn clean_launcher_logs_preserving_today(dawnland_dir: &Path) -> (u64, u64) {
    let logs_dir = dawnland_dir.join("logs");
    remove_dir_contents_counting(&logs_dir, &is_today_active_launcher_log)
}

fn measure_dir_bytes(path: &Path) -> u64 {
    if path.is_file() {
        return std::fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    if !path.is_dir() {
        return 0;
    }
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .fold(0u64, u64::saturating_add)
}

fn measure_all_sqlite_bytes(dawnland_dir: &Path) -> u64 {
    let mut total = 0u64;
    for (_, filename) in SQLITE_DB_FILES {
        for suffix in ["", "-wal", "-shm"] {
            let p = dawnland_dir.join(format!("{}{}", filename, suffix));
            if p.is_file() {
                let len = std::fs::symlink_metadata(&p).map(|m| m.len()).unwrap_or(0);
                total = total.saturating_add(len);
            }
        }
    }
    total
}

#[tauri::command]
pub async fn scan_storage_overview(app: AppHandle) -> Result<StorageOverview, AppError> {
    let roots = resolve_storage_roots(&app).await;
    let running_instances = if let Some(ri) = app.try_state::<RunningInstances>() {
        ri.get_running_instances().await
    } else {
        HashSet::new()
    };
    let running_java_paths = if let Some(ri) = app.try_state::<RunningInstances>() {
        ri.get_running_java_paths().await
    } else {
        Vec::new()
    };
    let ai_busy = is_llama_engine_busy().await;

    let app_clone = app.clone();
    let overview = tokio::task::spawn_blocking(move || {
        build_storage_overview_blocking(
            &roots,
            &running_instances,
            &running_java_paths,
            ai_busy,
            |stage, progress, total| emit_progress(&app_clone, stage, progress, total),
        )
    })
    .await
    .map_err(|e| AppError::from(format!("Storage scan task failed: {}", e)))?;

    tracing::debug!(
        "Storage scan completed: logical={} physical={} saved={} reclaimable={}",
        overview.total_logical_bytes,
        overview.total_physical_bytes,
        overview.hardlink_saved_bytes,
        overview.total_reclaimable_bytes
    );

    Ok(overview)
}

#[tauri::command]
pub async fn clean_storage_categories(
    app: AppHandle,
    categories: Vec<String>,
) -> Result<StorageCleanReport, AppError> {
    let selected: HashSet<String> = categories.into_iter().collect();
    let mut report = StorageCleanReport {
        freed_bytes: 0,
        removed_files: 0,
        category_freed_bytes: HashMap::new(),
        skipped_items: Vec::new(),
    };

    if selected.is_empty() {
        return Ok(report);
    }

    let roots = resolve_storage_roots(&app).await;
    let gc_flags = TargetedGcFlags {
        pool_orphans: selected.contains("pool_orphans"),
        mod_cache: selected.contains("caches"),
        version_cache: selected.contains("caches"),
        shared_assets_libraries: selected.contains("shared_assets_libraries"),
    };

    // 1. Run targeted GC via cache.rs (enforces GcOperationPermit & active task barriers)
    if gc_flags.pool_orphans
        || gc_flags.mod_cache
        || gc_flags.version_cache
        || gc_flags.shared_assets_libraries
    {
        match run_targeted_gc(&app, gc_flags).await {
            Ok(gc_report) => {
                if let Some(reason) = gc_report.skipped_reason {
                    for cat in ["pool_orphans", "shared_assets_libraries", "caches"] {
                        if selected.contains(cat) {
                            report.skipped_items.push(SkippedCleanupItem {
                                category: cat.to_string(),
                                target: cat.to_string(),
                                reason: reason.clone(),
                            });
                        }
                    }
                } else {
                    report.freed_bytes = report.freed_bytes.saturating_add(gc_report.freed_bytes);
                    let removed = gc_report
                        .removed_pool_objects
                        .saturating_add(gc_report.removed_tmp_files)
                        .saturating_add(gc_report.removed_mod_cache_entries)
                        .saturating_add(gc_report.removed_mod_icons)
                        .saturating_add(gc_report.removed_version_caches)
                        .saturating_add(gc_report.removed_assets)
                        .saturating_add(gc_report.removed_libraries);
                    report.removed_files = report.removed_files.saturating_add(removed);
                    if gc_flags.pool_orphans {
                        report
                            .category_freed_bytes
                            .insert("pool_orphans".to_string(), gc_report.freed_bytes);
                    }
                }
            }
            Err(err) => {
                tracing::warn!("Targeted GC failed during storage cleanup: {}", err);
                report.skipped_items.push(SkippedCleanupItem {
                    category: "caches".to_string(),
                    target: "cache_gc".to_string(),
                    reason: err,
                });
            }
        }
    }

    // 2. Temp files (.dawnland/temp) — guarded by active task barrier
    if selected.contains("temp_files") {
        if let Some(reason) = check_storage_gc_barrier(Some(&app)).await {
            report.skipped_items.push(SkippedCleanupItem {
                category: "temp_files".to_string(),
                target: "temp".to_string(),
                reason,
            });
        } else {
            let temp_dir = roots.dawnland_dir.join("temp");
            let (freed, removed) = tokio::task::spawn_blocking(move || {
                remove_dir_contents_counting(&temp_dir, &|_| false)
            })
            .await
            .map_err(|e| AppError::from(format!("Temp cleanup task failed: {}", e)))?;
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.removed_files = report.removed_files.saturating_add(removed);
            report.category_freed_bytes.insert("temp_files".to_string(), freed);
        }
    }

    // 3. Screenshot thumbnails & stale backgrounds (part of `caches`)
    if selected.contains("caches") {
        let thumb_dir = get_thumbnail_cache_dir(&roots.minecraft_base);
        let app_data_dir = roots.app_data_dir.clone();
        let (freed, removed, skipped_bg) = tokio::task::spawn_blocking(move || {
            let (f1, r1) = remove_dir_contents_counting(&thumb_dir, &|_| false);
            let (f2, r2, skip) = app_data_dir
                .as_deref()
                .map(clean_stale_backgrounds)
                .unwrap_or((0, 0, None));
            (f1.saturating_add(f2), r1.saturating_add(r2), skip)
        })
        .await
        .map_err(|e| AppError::from(format!("Extra cache cleanup task failed: {}", e)))?;
        report.freed_bytes = report.freed_bytes.saturating_add(freed);
        report.removed_files = report.removed_files.saturating_add(removed);
        *report
            .category_freed_bytes
            .entry("caches".to_string())
            .or_insert(0) += freed;
        if let Some(skip) = skipped_bg {
            report.skipped_items.push(skip);
        }
    }

    let running_instances_state = app.try_state::<RunningInstances>();
    let task_manager_state = app.try_state::<TaskManager>();

    // 4. Logs & crash reports (protect today's active launcher log, skip busy/running instances & busy llama log)
    if selected.contains("logs_and_crashes") {
        let ai_busy = is_llama_engine_busy().await;
        let dawnland_dir = roots.dawnland_dir.clone();
        let minecraft_base = roots.minecraft_base.clone();

        let (mut total_freed, mut total_removed, mut skipped_list, instance_dirs) =
            tokio::task::spawn_blocking(move || {
                let mut total_freed = 0u64;
                let mut total_removed = 0u64;
                let mut skipped_list = Vec::new();

                let (f_l, r_l) = clean_launcher_logs_preserving_today(&dawnland_dir);
                total_freed = total_freed.saturating_add(f_l);
                total_removed = total_removed.saturating_add(r_l);

                let llama_log = dawnland_dir.join("ai_engine").join(LLAMA_LOG_FILENAME);
                if llama_log.is_file() {
                    if ai_busy {
                        skipped_list.push(SkippedCleanupItem {
                            category: "logs_and_crashes".to_string(),
                            target: LLAMA_LOG_FILENAME.to_string(),
                            reason: "ai_engine_busy".to_string(),
                        });
                    } else {
                        let len = std::fs::symlink_metadata(&llama_log)
                            .map(|m| m.len())
                            .unwrap_or(0);
                        if std::fs::remove_file(&llama_log).is_ok() {
                            total_freed = total_freed.saturating_add(len);
                            total_removed = total_removed.saturating_add(1);
                        }
                    }
                }

                let (f_rl, r_rl) =
                    remove_dir_contents_counting(&minecraft_base.join("logs"), &|_| false);
                let (f_rc, r_rc) =
                    remove_dir_contents_counting(&minecraft_base.join("crash-reports"), &|_| false);
                total_freed = total_freed.saturating_add(f_rl).saturating_add(f_rc);
                total_removed = total_removed.saturating_add(r_rl).saturating_add(r_rc);

                let instance_dirs = list_instance_dirs_blocking(&minecraft_base.join("versions"));
                (total_freed, total_removed, skipped_list, instance_dirs)
            })
            .await
            .map_err(|e| AppError::from(format!("Log cleanup task failed: {}", e)))?;

        for (id, inst_path) in instance_dirs {
            let (f, r, skip) = clean_single_instance_dirs(
                &id,
                &inst_path,
                "logs_and_crashes",
                &["logs", "crash-reports"],
                running_instances_state.as_deref(),
                task_manager_state.as_deref(),
            )
            .await
            .map_err(AppError::from)?;
            total_freed = total_freed.saturating_add(f);
            total_removed = total_removed.saturating_add(r);
            if let Some(s) = skip {
                skipped_list.push(s);
            }
        }

        report.freed_bytes = report.freed_bytes.saturating_add(total_freed);
        report.removed_files = report.removed_files.saturating_add(total_removed);
        report
            .category_freed_bytes
            .insert("logs_and_crashes".to_string(), total_freed);
        report.skipped_items.extend(skipped_list);
    }

    // 5. Instance natives (skip busy/running instances using per-instance lock & live re-check)
    if selected.contains("instance_natives") {
        let versions_dir = roots.minecraft_base.join("versions");
        let instance_dirs =
            tokio::task::spawn_blocking(move || list_instance_dirs_blocking(&versions_dir))
                .await
                .map_err(|e| AppError::from(format!("Natives cleanup scan failed: {}", e)))?;

        let mut total_freed = 0u64;
        let mut total_removed = 0u64;
        let mut skipped_list = Vec::new();

        for (id, inst_path) in instance_dirs {
            let (f, r, skip) = clean_single_instance_dirs(
                &id,
                &inst_path,
                "instance_natives",
                &["natives"],
                running_instances_state.as_deref(),
                task_manager_state.as_deref(),
            )
            .await
            .map_err(AppError::from)?;
            total_freed = total_freed.saturating_add(f);
            total_removed = total_removed.saturating_add(r);
            if let Some(s) = skip {
                skipped_list.push(s);
            }
        }

        report.freed_bytes = report.freed_bytes.saturating_add(total_freed);
        report.removed_files = report.removed_files.saturating_add(total_removed);
        report
            .category_freed_bytes
            .insert("instance_natives".to_string(), total_freed);
        report.skipped_items.extend(skipped_list);
    }

    tracing::info!(
        "Storage cleanup completed: freed={} bytes, removed={} files, skipped={}",
        report.freed_bytes,
        report.removed_files,
        report.skipped_items.len()
    );

    Ok(report)
}

fn validate_jdk_deletion_path(
    target_path: &Path,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    if !target_path.exists() {
        return Err("JDK directory does not exist".to_string());
    }
    let meta = std::fs::symlink_metadata(target_path)
        .map_err(|e| format!("Failed to inspect JDK path: {}", e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("Target JDK path must be a regular directory".to_string());
    }
    let canon_target = std::fs::canonicalize(target_path)
        .map_err(|e| format!("Failed to canonicalize JDK path: {}", e))?;

    let is_direct_child_of_allowed_root = allowed_roots.iter().any(|root| {
        if let Ok(canon_root) = std::fs::canonicalize(root) {
            if let Some(parent) = canon_target.parent() {
                return normalize_for_compare(parent) == normalize_for_compare(&canon_root);
            }
        }
        false
    });

    if !is_direct_child_of_allowed_root {
        return Err("Target path is outside allowed portable JDK directories".to_string());
    }
    Ok(canon_target)
}

#[tauri::command]
pub async fn delete_storage_item(
    app: AppHandle,
    target: DeleteStorageTarget,
) -> Result<DeleteStorageItemResult, AppError> {
    match target {
        DeleteStorageTarget::AiModel { filename } => {
            if !is_safe_single_name(&filename) {
                return Err(AppError::from(format!("Invalid model filename: {}", filename)));
            }
            if is_llama_engine_busy().await {
                return Err(AppError::from("AI_ENGINE_BUSY".to_string()));
            }
            let models_dir = get_models_dir();
            let file_path = models_dir.join(&filename);
            let freed = tokio::task::spawn_blocking(move || -> Result<u64, String> {
                if !file_path.exists() {
                    return Err("Model file not found".to_string());
                }
                let canon_models = std::fs::canonicalize(&models_dir)
                    .map_err(|e| format!("Failed to resolve models dir: {}", e))?;
                let canon_file = std::fs::canonicalize(&file_path)
                    .map_err(|e| format!("Failed to resolve model path: {}", e))?;
                if !path_is_strictly_inside(&canon_file, &canon_models) {
                    return Err("Model path escapes models directory".to_string());
                }
                let meta = std::fs::symlink_metadata(&canon_file)
                    .map_err(|e| format!("Failed to stat model file: {}", e))?;
                if !meta.is_file() {
                    return Err("Target is not a regular file".to_string());
                }
                let len = meta.len();
                std::fs::remove_file(&canon_file)
                    .map_err(|e| format!("Failed to remove model file: {}", e))?;
                Ok(len)
            })
            .await
            .map_err(|e| AppError::from(format!("Model delete task failed: {}", e)))?
            .map_err(AppError::from)?;

            tracing::info!("Deleted local AI model {} ({} bytes)", filename, freed);
            Ok(DeleteStorageItemResult {
                freed_bytes: freed,
                removed_path: clean_display_path(&get_models_dir().join(&filename)),
            })
        }
        DeleteStorageTarget::AiEngine => {
            if is_llama_engine_busy().await {
                return Err(AppError::from("AI_ENGINE_BUSY".to_string()));
            }
            let engine_dir = get_engine_dir();
            let freed = tokio::task::spawn_blocking(move || -> Result<u64, String> {
                if !engine_dir.exists() {
                    return Ok(0);
                }
                let size = measure_dir_bytes(&engine_dir);
                std::fs::remove_dir_all(&engine_dir)
                    .map_err(|e| format!("Failed to remove AI engine directory: {}", e))?;
                Ok(size)
            })
            .await
            .map_err(|e| AppError::from(format!("AI engine delete task failed: {}", e)))?
            .map_err(AppError::from)?;

            tracing::info!("Deleted local AI engine ({} bytes)", freed);
            Ok(DeleteStorageItemResult {
                freed_bytes: freed,
                removed_path: clean_display_path(&get_engine_dir()),
            })
        }
        DeleteStorageTarget::PortableJdk { path } => {
            let roots = resolve_storage_roots(&app).await;
            let mut allowed_roots = vec![roots.dawnland_dir.join("runtimes")];
            if let Some(custom) = roots.custom_java_dir {
                allowed_roots.push(custom);
            }
            // Exclude concurrent launch startup until the JDK deletion completes so a launch
            // cannot resolve or spawn a game from a JDK being removed.
            let _launch_startup_guard = crate::core::launcher::LAUNCH_STARTUP_LOCK.write().await;
            let running_java_paths = if let Some(ri) = app.try_state::<RunningInstances>() {
                ri.get_running_java_paths().await
            } else {
                Vec::new()
            };

            let target_buf = PathBuf::from(&path);
            let (removed_path, freed) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, u64), String> {
                let canon_target = validate_jdk_deletion_path(&target_buf, &allowed_roots)?;
                for exe in &running_java_paths {
                    let canon_exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.clone());
                    if path_is_inside(&canon_exe, &canon_target) {
                        return Err("JDK_IN_USE".to_string());
                    }
                }
                let size = measure_dir_bytes(&canon_target);
                std::fs::remove_dir_all(&canon_target)
                    .map_err(|e| format!("Failed to remove portable JDK directory: {}", e))?;
                Ok((canon_target, size))
            })
            .await
            .map_err(|e| AppError::from(format!("JDK delete task failed: {}", e)))?
            .map_err(AppError::from)?;
            drop(_launch_startup_guard);

            let _ = clear_java_cache().await;
            tracing::info!(
                "Deleted portable JDK {} ({} bytes)",
                crate::logger::redact::redact_user_paths(&clean_display_path(&removed_path)),
                freed
            );
            Ok(DeleteStorageItemResult {
                freed_bytes: freed,
                removed_path: clean_display_path(&removed_path),
            })
        }
    }
}

#[tauri::command]
pub async fn compact_storage_databases(
    app: AppHandle,
    clear_finished_tasks: bool,
) -> Result<DatabaseCompactReport, AppError> {
    let dawnland_dir = get_dawnland_dir().clone();
    let d_before = dawnland_dir.clone();
    let before_bytes = tokio::task::spawn_blocking(move || measure_all_sqlite_bytes(&d_before))
        .await
        .map_err(|e| AppError::from(format!("DB measure failed: {}", e)))?;

    let mut compacted = Vec::new();
    let mut failed = Vec::new();
    let mut cleared_tasks = false;

    if let Some(tm) = app.try_state::<TaskManager>() {
        if clear_finished_tasks {
            if let Err(e) = tm.clear_history().await {
                tracing::warn!("Failed to clear finished task history before vacuum: {}", e);
            } else {
                cleared_tasks = true;
            }
        }
        match tm.vacuum_db().await {
            Ok(()) => compacted.push("tasks.db".to_string()),
            Err(e) => {
                tracing::warn!("Failed to vacuum tasks.db: {}", e);
                failed.push("tasks.db".to_string());
            }
        }
    }

    if let Some(crash_db) = app.try_state::<CrashHistoryDb>() {
        match crash_db.vacuum().await {
            Ok(()) => compacted.push("crash_history.db".to_string()),
            Err(e) => {
                tracing::warn!("Failed to vacuum crash_history.db: {}", e);
                failed.push("crash_history.db".to_string());
            }
        }
    }

    if let Some(stats_db) = app.try_state::<StatisticsDb>() {
        match stats_db.vacuum().await {
            Ok(()) => compacted.push("statistics.db".to_string()),
            Err(e) => {
                tracing::warn!("Failed to vacuum statistics.db: {}", e);
                failed.push("statistics.db".to_string());
            }
        }
    }

    if let Some(screenshots_db) = app.try_state::<ScreenshotsDb>() {
        match screenshots_db.vacuum().await {
            Ok(()) => compacted.push("screenshots.db".to_string()),
            Err(e) => {
                tracing::warn!("Failed to vacuum screenshots.db: {}", e);
                failed.push("screenshots.db".to_string());
            }
        }
    }

    if get_translations_db_path().is_file() {
        match vacuum_default_db().await {
            Ok(()) => compacted.push("translations.db".to_string()),
            Err(e) => {
                tracing::warn!("Failed to vacuum translations.db: {}", e);
                failed.push("translations.db".to_string());
            }
        }
    }

    let d_after = dawnland_dir;
    let after_bytes = tokio::task::spawn_blocking(move || measure_all_sqlite_bytes(&d_after))
        .await
        .map_err(|e| AppError::from(format!("DB measure failed: {}", e)))?;

    let freed_bytes = before_bytes.saturating_sub(after_bytes);
    tracing::info!(
        "Database compaction finished: before={} after={} freed={} compacted={:?} failed={:?}",
        before_bytes,
        after_bytes,
        freed_bytes,
        compacted,
        failed
    );

    Ok(DatabaseCompactReport {
        before_bytes,
        after_bytes,
        freed_bytes,
        cleared_tasks,
        compacted_databases: compacted,
        failed_databases: failed,
    })
}

fn validate_open_path(candidate: &Path, allowed_roots: &[PathBuf]) -> Result<PathBuf, String> {
    if !candidate.exists() {
        return Err("Directory does not exist".to_string());
    }
    let canon_candidate = std::fs::canonicalize(candidate)
        .map_err(|e| format!("Failed to resolve path: {}", e))?;
    let allowed = allowed_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|canon_root| path_is_inside(&canon_candidate, &canon_root))
            .unwrap_or(false)
    });
    if !allowed {
        return Err("Path is outside allowed Dawnland directories".to_string());
    }
    if canon_candidate.is_file() {
        Ok(canon_candidate
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(canon_candidate))
    } else {
        Ok(canon_candidate)
    }
}

#[tauri::command]
pub async fn open_storage_path(app: AppHandle, path: String) -> Result<(), AppError> {
    let roots = resolve_storage_roots(&app).await;
    let mut allowed_roots = vec![roots.minecraft_base, roots.dawnland_dir];
    if let Some(app_data) = roots.app_data_dir {
        allowed_roots.push(app_data);
    }
    if let Some(custom_jdk) = roots.custom_java_dir {
        allowed_roots.push(custom_jdk);
    }
    let target = PathBuf::from(&path);
    let validated = tokio::task::spawn_blocking(move || validate_open_path(&target, &allowed_roots))
        .await
        .map_err(|e| AppError::from(format!("Open path task failed: {}", e)))?
        .map_err(AppError::from)?;

    open::that_detached(&validated)
        .map_err(|e| AppError::from(format!("Failed to open directory: {}", e)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_hardlink_physical_dedup_and_instance_exclusivity() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");
        let pool_dir = dawnland.join("pools").join("objects").join("ab");
        let inst_a = mc_base.join("versions").join("InstA").join("mods");
        let inst_b = mc_base.join("versions").join("InstB").join("mods");
        let inst_a_logs = mc_base.join("versions").join("InstA").join("logs");

        std::fs::create_dir_all(&pool_dir).unwrap();
        std::fs::create_dir_all(&inst_a).unwrap();
        std::fs::create_dir_all(&inst_b).unwrap();
        std::fs::create_dir_all(&inst_a_logs).unwrap();

        let shared_pool_file = pool_dir.join("abcdef");
        let payload = vec![42u8; 4096];
        std::fs::write(&shared_pool_file, &payload).unwrap();
        std::fs::hard_link(&shared_pool_file, inst_a.join("shared.jar")).unwrap();
        std::fs::hard_link(&shared_pool_file, inst_b.join("shared.jar")).unwrap();

        // Exclusive file in InstA only
        std::fs::write(inst_a.join("unique.jar"), vec![1u8; 2048]).unwrap();
        // Cleanable log in InstA
        std::fs::write(inst_a_logs.join("old.log"), vec![2u8; 512]).unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: None,
            custom_java_dir: None,
        };

        let overview = build_storage_overview_blocking(
            &roots,
            &HashSet::new(),
            &[],
            false,
            |_, _, _| {},
        );

        // Total logical = 4096*3 (pool + InstA + InstB) + 2048 (unique) + 512 (log)
        assert_eq!(overview.total_logical_bytes, 4096 * 3 + 2048 + 512);
        // Total physical = 4096 (deduped) + 2048 + 512
        assert_eq!(overview.total_physical_bytes, 4096 + 2048 + 512);
        assert_eq!(overview.hardlink_saved_bytes, 4096 * 2);

        let a = overview.instances.iter().find(|i| i.id == "InstA").unwrap();
        assert_eq!(a.logical_bytes, 4096 + 2048);
        assert_eq!(a.exclusive_reclaimable_bytes, 2048);
        assert_eq!(a.shared_hardlink_bytes, 4096);
        assert_eq!(a.logs_bytes, 512);

        let b = overview.instances.iter().find(|i| i.id == "InstB").unwrap();
        assert_eq!(b.logical_bytes, 4096);
        assert_eq!(b.exclusive_reclaimable_bytes, 0);
        assert_eq!(b.shared_hardlink_bytes, 4096);
    }

    #[test]
    fn test_all_four_roots_discovery() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");
        let app_data = tmp.path().join("app_data");
        let custom_jdk = tmp.path().join("custom_jdks");

        std::fs::create_dir_all(mc_base.join("global_assets").join("mod_groups")).unwrap();
        std::fs::write(mc_base.join("global_assets").join("mod_groups").join("preset.json"), vec![0u8; 100]).unwrap();

        std::fs::create_dir_all(dawnland.join("models")).unwrap();
        std::fs::write(dawnland.join("models").join("tiny.gguf"), vec![0u8; 1024]).unwrap();

        std::fs::create_dir_all(dawnland.join("runtimes").join("jdk-21")).unwrap();
        std::fs::write(dawnland.join("runtimes").join("jdk-21").join("java"), vec![0u8; 500]).unwrap();

        std::fs::create_dir_all(custom_jdk.join("jdk-17")).unwrap();
        std::fs::write(custom_jdk.join("jdk-17").join("java"), vec![0u8; 700]).unwrap();

        let bg_dir = app_data.join("backgrounds");
        std::fs::create_dir_all(&bg_dir).unwrap();
        std::fs::write(bg_dir.join("bg-active.png"), vec![0u8; 300]).unwrap();
        std::fs::write(bg_dir.join("bg-old.png"), vec![0u8; 200]).unwrap();
        std::fs::write(
            app_data.join("background.json"),
            r#"{"mode":"custom","imageFile":"bg-active.png","blurPx":0,"fit":"cover"}"#,
        )
        .unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: Some(app_data),
            custom_java_dir: Some(custom_jdk),
        };

        let overview = build_storage_overview_blocking(
            &roots,
            &HashSet::new(),
            &[],
            false,
            |_, _, _| {},
        );

        assert_eq!(overview.ai_models.len(), 1);
        assert_eq!(overview.ai_models[0].filename, "tiny.gguf");
        assert_eq!(overview.jdks.len(), 2);
        assert!(overview.jdks.iter().any(|j| j.source == "default" && j.name == "jdk-21"));
        assert!(overview.jdks.iter().any(|j| j.source == "custom" && j.name == "jdk-17"));
        assert_eq!(overview.active_background_bytes, 300);
        assert_eq!(overview.stale_backgrounds_bytes, 200);
        let global_assets = overview.categories.iter().find(|c| c.id == "global_assets").unwrap();
        assert_eq!(global_assets.logical_bytes, 100);
    }

    #[test]
    fn test_clean_launcher_logs_preserves_today_and_stale_bg() {
        let tmp = TempDir::new().unwrap();
        let dawnland = tmp.path().join(".dawnland");
        let logs = dawnland.join("logs");
        let app_data = tmp.path().join("app_data");
        let bg_dir = app_data.join("backgrounds");

        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&bg_dir).unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        let today_log = logs.join(format!("dawnland.log.{}", today));
        let old_log = logs.join("dawnland.log.2020-01-01");
        std::fs::write(&today_log, b"today").unwrap();
        std::fs::write(&old_log, b"old-log-data").unwrap();

        let (freed, removed) = clean_launcher_logs_preserving_today(&dawnland);
        assert_eq!(freed, b"old-log-data".len() as u64);
        assert_eq!(removed, 1);
        assert!(today_log.exists());
        assert!(!old_log.exists());

        std::fs::write(bg_dir.join("bg-keep.png"), b"keep").unwrap();
        std::fs::write(bg_dir.join("bg-stale.png"), b"stale").unwrap();
        std::fs::write(
            app_data.join("background.json"),
            r#"{"mode":"custom","imageFile":"bg-keep.png","blurPx":0,"fit":"cover"}"#,
        )
        .unwrap();

        let (bg_freed, bg_removed, bg_skip) = clean_stale_backgrounds(&app_data);
        assert_eq!(bg_freed, b"stale".len() as u64);
        assert_eq!(bg_removed, 1);
        assert!(bg_skip.is_none());
        assert!(bg_dir.join("bg-keep.png").exists());
        assert!(!bg_dir.join("bg-stale.png").exists());
    }

    #[test]
    fn test_unreadable_or_corrupt_background_config_skips_cleanup_and_protects_scan() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");
        let app_data = tmp.path().join("app_data");
        let bg_dir = app_data.join("backgrounds");
        std::fs::create_dir_all(&mc_base).unwrap();
        std::fs::create_dir_all(&dawnland).unwrap();
        std::fs::create_dir_all(&bg_dir).unwrap();

        let active_img = bg_dir.join("bg-current.png");
        std::fs::write(&active_img, vec![9u8; 400]).unwrap();
        std::fs::write(app_data.join("background.json"), b"{corrupt json").unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: Some(app_data.clone()),
            custom_java_dir: None,
        };
        let overview = build_storage_overview_blocking(
            &roots,
            &HashSet::new(),
            &[],
            false,
            |_, _, _| {},
        );
        assert_eq!(overview.stale_backgrounds_bytes, 0);
        assert_eq!(overview.active_background_bytes, 400);

        let (freed, removed, skipped) = clean_stale_backgrounds(&app_data);
        assert_eq!(freed, 0);
        assert_eq!(removed, 0);
        let skip = skipped.expect("expected background skip item");
        assert_eq!(skip.reason, "background_config_unreadable");
        assert!(active_img.exists());
    }

    #[tokio::test]
    async fn test_per_instance_cleanup_skips_when_instance_lock_held() {
        let tmp = TempDir::new().unwrap();
        let inst_path = tmp.path().join("LockedInst");
        let logs_dir = inst_path.join("logs");
        let crash_dir = inst_path.join("crash-reports");
        let natives_dir = inst_path.join("natives");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&crash_dir).unwrap();
        std::fs::create_dir_all(&natives_dir).unwrap();
        std::fs::write(logs_dir.join("latest.log"), b"log").unwrap();
        std::fs::write(crash_dir.join("crash.txt"), b"crash").unwrap();
        std::fs::write(natives_dir.join("lwjgl.dll"), b"native").unwrap();

        let lock = crate::core::drop_install::get_instance_lock("LockedInst");
        let _guard = lock.lock().await;

        let (f1, r1, s1) = clean_single_instance_dirs(
            "LockedInst",
            &inst_path,
            "logs_and_crashes",
            &["logs", "crash-reports"],
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(f1, 0);
        assert_eq!(r1, 0);
        assert_eq!(s1.unwrap().reason, "instance_running");

        let (f2, r2, s2) = clean_single_instance_dirs(
            "LockedInst",
            &inst_path,
            "instance_natives",
            &["natives"],
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(f2, 0);
        assert_eq!(r2, 0);
        assert_eq!(s2.unwrap().reason, "instance_running");

        assert!(logs_dir.join("latest.log").exists());
        assert!(crash_dir.join("crash.txt").exists());
        assert!(natives_dir.join("lwjgl.dll").exists());
    }

    #[test]
    fn test_jdk_and_open_path_traversal_rejected() {
        let tmp = TempDir::new().unwrap();
        let allowed_root = tmp.path().join("runtimes");
        let outside = tmp.path().join("outside");
        let valid_jdk = allowed_root.join("jdk-21");
        std::fs::create_dir_all(&valid_jdk).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        assert!(validate_jdk_deletion_path(&valid_jdk, std::slice::from_ref(&allowed_root)).is_ok());
        assert!(validate_jdk_deletion_path(&allowed_root, std::slice::from_ref(&allowed_root)).is_err());
        assert!(validate_jdk_deletion_path(&outside, std::slice::from_ref(&allowed_root)).is_err());

        assert!(validate_open_path(&valid_jdk, std::slice::from_ref(&allowed_root)).is_ok());
        assert!(validate_open_path(&outside, &[allowed_root]).is_err());
    }

    #[test]
    fn test_sqlite_vacuum_compacts_db() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("sample.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t (id INTEGER PRIMARY KEY, data TEXT);").unwrap();
        for i in 0..500 {
            conn.execute(
                "INSERT INTO t (data) VALUES (?1)",
                [format!("{}-{}", i, "x".repeat(512))],
            )
            .unwrap();
        }
        conn.execute("DELETE FROM t", []).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let before = std::fs::metadata(&db_path).unwrap().len();
        conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let after = std::fs::metadata(&db_path).unwrap().len();
        assert!(after < before, "Expected VACUUM to shrink DB ({} -> {})", before, after);
    }

    #[test]
    fn test_inherited_version_cache_counted_but_not_reclaimable() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");

        let inst_dir = mc_base.join("versions").join("FabricInst");
        let base_cache = dawnland.join("cache").join("1.21.1");
        std::fs::create_dir_all(&inst_dir).unwrap();
        std::fs::create_dir_all(&base_cache).unwrap();

        std::fs::write(
            inst_dir.join("FabricInst.json"),
            r#"{"id":"FabricInst","inheritsFrom":"1.21.1"}"#,
        )
        .unwrap();
        std::fs::write(base_cache.join("1.21.1.jar"), vec![7u8; 2048]).unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: None,
            custom_java_dir: None,
        };

        let overview = build_storage_overview_blocking(
            &roots,
            &HashSet::new(),
            &[],
            false,
            |_, _, _| {},
        );

        assert_eq!(overview.version_cache_bytes, 2048);
        let caches = overview
            .cleanable_items
            .iter()
            .find(|c| c.id == "caches")
            .unwrap();
        assert_eq!(caches.reclaimable_bytes, 0);
    }
}
