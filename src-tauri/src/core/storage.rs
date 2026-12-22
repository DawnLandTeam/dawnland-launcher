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

impl SizeBucket {
    fn add_bucket(&mut self, other: &SizeBucket) {
        self.logical = self.logical.saturating_add(other.logical);
        self.physical = self.physical.saturating_add(other.physical);
        self.files = self.files.saturating_add(other.files);
    }
}

struct InstanceScanBuckets {
    instances: SizeBucket,
    logs: SizeBucket,
    crashes: SizeBucket,
    natives: SizeBucket,
}

fn scan_single_instance_overview(
    inst_dir: &Path,
    id: String,
    is_running: bool,
    ledger: &mut PhysicalLedger,
    buckets: &mut InstanceScanBuckets,
) -> InstanceStorageItem {
    let display_name = read_instance_display_name(inst_dir, &id);
    let mut inst_logical = 0u64;
    let mut inst_files = 0u64;
    let mut inst_logs = 0u64;
    let mut inst_crashes = 0u64;
    let mut inst_natives = 0u64;
    let mut inst_id_counts: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    let mut inst_unidentified_bytes = 0u64;

    for sub in WalkDir::new(inst_dir).follow_links(false).into_iter().flatten() {
        if !sub.file_type().is_file() {
            continue;
        }
        let path = sub.path();
        let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
        let Ok(rel) = path.strip_prefix(inst_dir) else {
            continue;
        };
        let top_comp = rel
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase());

        match top_comp.as_deref() {
            Some("logs") => {
                let (logical, _) = buckets.logs.record(ledger, path, fallback);
                inst_logs = inst_logs.saturating_add(logical);
            }
            Some("crash-reports") => {
                let (logical, _) = buckets.crashes.record(ledger, path, fallback);
                inst_crashes = inst_crashes.saturating_add(logical);
            }
            Some("natives") => {
                let (logical, _) = buckets.natives.record(ledger, path, fallback);
                inst_natives = inst_natives.saturating_add(logical);
            }
            _ => {
                let (logical, _) = buckets.instances.record(ledger, path, fallback);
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

    let exclusive_raw = inst_id_counts
        .values()
        .filter(|(count_in_inst, os_nlink, _)| *os_nlink <= 1 || *count_in_inst >= *os_nlink)
        .fold(inst_unidentified_bytes, |acc, (_, _, size)| acc.saturating_add(*size));
    let exclusive_bytes = exclusive_raw.min(inst_logical);
    let shared_bytes = inst_logical.saturating_sub(exclusive_bytes);
    let cleanable = inst_logs
        .saturating_add(inst_crashes)
        .saturating_add(inst_natives);

    InstanceStorageItem {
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
        path: clean_display_path(inst_dir),
    }
}

fn scan_all_instances_overview(
    versions_dir: &Path,
    running_lower: &HashSet<String>,
    ledger: &mut PhysicalLedger,
) -> (InstanceScanBuckets, Vec<InstanceStorageItem>) {
    let mut buckets = InstanceScanBuckets {
        instances: SizeBucket::default(),
        logs: SizeBucket::default(),
        crashes: SizeBucket::default(),
        natives: SizeBucket::default(),
    };
    let mut instances = Vec::new();
    if let Ok(entries) = std::fs::read_dir(versions_dir) {
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            let is_running = running_lower.contains(&id.to_ascii_lowercase());
            instances.push(scan_single_instance_overview(
                &entry.path(),
                id,
                is_running,
                ledger,
                &mut buckets,
            ));
        }
    }
    instances.sort_by(|a, b| {
        b.logical_bytes
            .cmp(&a.logical_bytes)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    (buckets, instances)
}

struct CachesAndLogsScan {
    temp: SizeBucket,
    caches: SizeBucket,
    mod_cache: SizeBucket,
    version_cache: SizeBucket,
    screenshot_thumbs: SizeBucket,
    launcher_logs: SizeBucket,
    launcher_logs_reclaimable: u64,
    active_bg: SizeBucket,
    stale_bg: SizeBucket,
}

fn scan_backgrounds_overview(
    app_data_dir: &Path,
    ledger: &mut PhysicalLedger,
    active_bg: &mut SizeBucket,
    stale_bg: &mut SizeBucket,
    caches: &mut SizeBucket,
) {
    let bg_config = read_active_background_config(app_data_dir);
    let bg_config_unreadable = if let ActiveBackgroundConfig::Unreadable(ref reason) = bg_config {
        tracing::warn!(
            "Skipping stale background classification because background.json could not be read/parsed: {}",
            reason
        );
        true
    } else {
        false
    };
    let bg_dir = backgrounds_dir_from_root(app_data_dir);
    let Ok(entries) = std::fs::read_dir(&bg_dir) else {
        return;
    };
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
            active_bg.record(ledger, &path, fallback);
        } else {
            let (l, p) = stale_bg.record(ledger, &path, fallback);
            caches.logical = caches.logical.saturating_add(l);
            caches.physical = caches.physical.saturating_add(p);
            caches.files = caches.files.saturating_add(1);
        }
    }
}

fn scan_dawnland_cache_dir_split(
    dawnland_cache_dir: &Path,
    thumb_dir: &Path,
    ledger: &mut PhysicalLedger,
    caches: &mut SizeBucket,
) -> (SizeBucket, SizeBucket) {
    let mut version_cache = SizeBucket::default();
    let mut screenshot_thumbs = SizeBucket::default();
    if !dawnland_cache_dir.is_dir() {
        return (version_cache, screenshot_thumbs);
    }
    for sub in WalkDir::new(dawnland_cache_dir).follow_links(false).into_iter().flatten() {
        if !sub.file_type().is_file() {
            continue;
        }
        let path = sub.path();
        let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
        let target = if path_is_inside(path, thumb_dir) {
            &mut screenshot_thumbs
        } else {
            &mut version_cache
        };
        let (l, p) = target.record(ledger, path, fallback);
        caches.logical = caches.logical.saturating_add(l);
        caches.physical = caches.physical.saturating_add(p);
        caches.files = caches.files.saturating_add(1);
    }
    (version_cache, screenshot_thumbs)
}

fn scan_launcher_logs_dir(launcher_logs_dir: &Path, ledger: &mut PhysicalLedger) -> (SizeBucket, u64) {
    let mut launcher_logs = SizeBucket::default();
    let mut reclaimable = 0u64;
    if !launcher_logs_dir.is_dir() {
        return (launcher_logs, reclaimable);
    }
    for sub in WalkDir::new(launcher_logs_dir).follow_links(false).into_iter().flatten() {
        if !sub.file_type().is_file() {
            continue;
        }
        let path = sub.path();
        let fallback = sub.metadata().map(|m| m.len()).unwrap_or(0);
        let (logical, _) = launcher_logs.record(ledger, path, fallback);
        if !is_today_active_launcher_log(&sub.file_name().to_string_lossy()) {
            reclaimable = reclaimable.saturating_add(logical);
        }
    }
    (launcher_logs, reclaimable)
}

fn scan_caches_and_logs_overview(roots: &StorageRoots, ledger: &mut PhysicalLedger) -> CachesAndLogsScan {
    let mut temp = SizeBucket::default();
    scan_dir_into_bucket(&roots.dawnland_dir.join("temp"), ledger, &mut temp);

    let mut caches = SizeBucket::default();
    let mut mod_cache = SizeBucket::default();
    scan_dir_into_bucket(&roots.minecraft_base.join(".mod_cache"), ledger, &mut mod_cache);
    caches.add_bucket(&mod_cache);

    let thumb_dir = get_thumbnail_cache_dir(&roots.minecraft_base);
    let (version_cache, screenshot_thumbs) =
        scan_dawnland_cache_dir_split(&roots.dawnland_dir.join("cache"), &thumb_dir, ledger, &mut caches);
    let (launcher_logs, launcher_logs_reclaimable) =
        scan_launcher_logs_dir(&roots.dawnland_dir.join("logs"), ledger);

    let mut active_bg = SizeBucket::default();
    let mut stale_bg = SizeBucket::default();
    if let Some(ref app_data_dir) = roots.app_data_dir {
        scan_backgrounds_overview(app_data_dir, ledger, &mut active_bg, &mut stale_bg, &mut caches);
    }

    CachesAndLogsScan {
        temp,
        caches,
        mod_cache,
        version_cache,
        screenshot_thumbs,
        launcher_logs,
        launcher_logs_reclaimable,
        active_bg,
        stale_bg,
    }
}

struct AiAndJavaScan {
    ai_models_bucket: SizeBucket,
    ai_models: Vec<AiModelStorageItem>,
    ai_engine_bucket: SizeBucket,
    ai_engine_log_bucket: SizeBucket,
    ai_engine: AiEngineStorageItem,
    jdks_bucket: SizeBucket,
    jdks: Vec<JdkStorageItem>,
}

fn scan_ai_models_overview(models_dir: &Path, ledger: &mut PhysicalLedger) -> (SizeBucket, Vec<AiModelStorageItem>) {
    let mut bucket = SizeBucket::default();
    let mut items = Vec::new();
    if let Ok(entries) = std::fs::read_dir(models_dir) {
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_file() {
                continue;
            }
            let path = entry.path();
            let fallback = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let (logical, _) = bucket.record(ledger, &path, fallback);
            items.push(AiModelStorageItem {
                filename: entry.file_name().to_string_lossy().to_string(),
                size_bytes: logical,
                path: clean_display_path(&path),
            });
        }
    }
    items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.filename.cmp(&b.filename)));
    (bucket, items)
}

fn scan_portable_jdks_overview(
    roots: &StorageRoots,
    running_java_canon: &[PathBuf],
    ledger: &mut PhysicalLedger,
) -> (SizeBucket, Vec<JdkStorageItem>) {
    let mut jdks_bucket = SizeBucket::default();
    let mut jdks = Vec::new();
    let mut jdk_roots: Vec<(&str, PathBuf)> = vec![("default", roots.dawnland_dir.join("runtimes"))];
    if let Some(ref custom_dir) = roots.custom_java_dir {
        jdk_roots.push(("custom", custom_dir.clone()));
    }

    for (source, jdk_root) in jdk_roots {
        let Ok(entries) = std::fs::read_dir(&jdk_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            let dir_path = entry.path();
            let mut item_bucket = SizeBucket::default();
            scan_dir_into_bucket(&dir_path, ledger, &mut item_bucket);
            jdks_bucket.add_bucket(&item_bucket);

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
    jdks.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.name.cmp(&b.name)));
    (jdks_bucket, jdks)
}

fn scan_ai_and_java_overview(
    roots: &StorageRoots,
    running_java_canon: &[PathBuf],
    ai_engine_busy: bool,
    ledger: &mut PhysicalLedger,
) -> AiAndJavaScan {
    let (ai_models_bucket, ai_models) = scan_ai_models_overview(&roots.dawnland_dir.join("models"), ledger);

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
            if sub.file_name().to_string_lossy() == LLAMA_LOG_FILENAME {
                ai_engine_log_bucket.record(ledger, path, fallback);
            } else {
                ai_engine_bucket.record(ledger, path, fallback);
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
    let (jdks_bucket, jdks) = scan_portable_jdks_overview(roots, running_java_canon, ledger);

    AiAndJavaScan {
        ai_models_bucket,
        ai_models,
        ai_engine_bucket,
        ai_engine_log_bucket,
        ai_engine,
        jdks_bucket,
        jdks,
    }
}

fn scan_single_sqlite_db_entry(
    dawnland_dir: &Path,
    db_id: &str,
    filename: &str,
    accounted: &mut HashSet<String>,
    bucket: &mut SizeBucket,
    ledger: &mut PhysicalLedger,
) -> DatabaseStorageItem {
    let db_path = dawnland_dir.join(filename);
    let wal_path = dawnland_dir.join(format!("{}-wal", filename));
    let shm_path = dawnland_dir.join(format!("{}-shm", filename));
    accounted.insert(filename.to_string());
    accounted.insert(format!("{}-wal", filename));
    accounted.insert(format!("{}-shm", filename));

    let exists = db_path.is_file();
    let db_bytes = if exists {
        let fallback = std::fs::symlink_metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        bucket.record(ledger, &db_path, fallback).0
    } else {
        0
    };
    let mut wal_shm_bytes = 0u64;
    for sidecar in [&wal_path, &shm_path] {
        if sidecar.is_file() {
            let fallback = std::fs::symlink_metadata(sidecar).map(|m| m.len()).unwrap_or(0);
            wal_shm_bytes = wal_shm_bytes.saturating_add(bucket.record(ledger, sidecar, fallback).0);
        }
    }
    DatabaseStorageItem {
        id: db_id.to_string(),
        filename: filename.to_string(),
        size_bytes: db_bytes,
        wal_shm_bytes,
        exists,
        path: clean_display_path(&db_path),
    }
}

fn scan_top_level_dawnland_configs(
    dawnland_dir: &Path,
    accounted: &HashSet<String>,
    bucket: &mut SizeBucket,
    ledger: &mut PhysicalLedger,
) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut count = 0u64;
    let Ok(entries) = std::fs::read_dir(dawnland_dir) else {
        return (bytes, count);
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if accounted.contains(&fname) {
            continue;
        }
        let fallback = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let (l, _) = bucket.record(ledger, &entry.path(), fallback);
        bytes = bytes.saturating_add(l);
        count = count.saturating_add(1);
    }
    (bytes, count)
}

fn scan_databases_and_configs_overview(
    roots: &StorageRoots,
    active_bg: &SizeBucket,
    ledger: &mut PhysicalLedger,
) -> (SizeBucket, Vec<DatabaseStorageItem>, u64, u64) {
    let mut db_config_bucket = SizeBucket::default();
    let mut databases = Vec::new();
    let mut accounted: HashSet<String> = HashSet::new();

    for (db_id, filename) in SQLITE_DB_FILES {
        databases.push(scan_single_sqlite_db_entry(
            &roots.dawnland_dir,
            db_id,
            filename,
            &mut accounted,
            &mut db_config_bucket,
            ledger,
        ));
    }

    db_config_bucket.add_bucket(active_bg);
    let (extra_bytes, extra_count) = scan_top_level_dawnland_configs(
        &roots.dawnland_dir,
        &accounted,
        &mut db_config_bucket,
        ledger,
    );
    let mut configs_bytes = active_bg.logical.saturating_add(extra_bytes);
    let mut configs_file_count = active_bg.files.saturating_add(extra_count);

    let dawnland_instances_dir = roots.dawnland_dir.join("instances");
    if dawnland_instances_dir.is_dir() {
        let mut srv_bucket = SizeBucket::default();
        scan_dir_into_bucket(&dawnland_instances_dir, ledger, &mut srv_bucket);
        db_config_bucket.add_bucket(&srv_bucket);
        configs_bytes = configs_bytes.saturating_add(srv_bucket.logical);
        configs_file_count = configs_file_count.saturating_add(srv_bucket.files);
    }

    if let Some(ref app_data_dir) = roots.app_data_dir {
        let bg_cfg = app_data_dir.join(BACKGROUND_CONFIG_FILENAME);
        if bg_cfg.is_file() {
            let fallback = std::fs::symlink_metadata(&bg_cfg).map(|m| m.len()).unwrap_or(0);
            let (l, _) = db_config_bucket.record(ledger, &bg_cfg, fallback);
            configs_bytes = configs_bytes.saturating_add(l);
            configs_file_count = configs_file_count.saturating_add(1);
        }
    }

    (db_config_bucket, databases, configs_bytes, configs_file_count)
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

    on_stage("instances", 1, total_stages);
    let versions_dir = roots.minecraft_base.join("versions");
    let (mut inst_buckets, instances) =
        scan_all_instances_overview(&versions_dir, &running_lower, &mut ledger);
    scan_dir_into_bucket(&roots.minecraft_base.join("logs"), &mut ledger, &mut inst_buckets.logs);
    scan_dir_into_bucket(
        &roots.minecraft_base.join("crash-reports"),
        &mut ledger,
        &mut inst_buckets.crashes,
    );

    on_stage("shared_game_files", 2, total_stages);
    let assets_dir = roots.minecraft_base.join("assets");
    let mut shared_game_bucket = SizeBucket::default();
    scan_dir_into_bucket(&assets_dir, &mut ledger, &mut shared_game_bucket);
    scan_dir_into_bucket(&roots.minecraft_base.join("libraries"), &mut ledger, &mut shared_game_bucket);
    let global_assets_dir = roots.minecraft_base.join("global_assets");
    let mut global_assets_bucket = SizeBucket::default();
    scan_dir_into_bucket(&global_assets_dir, &mut ledger, &mut global_assets_bucket);

    on_stage("mod_pool", 3, total_stages);
    let pools_dir = roots.dawnland_dir.join("pools");
    let mut mod_pool_bucket = SizeBucket::default();
    scan_dir_into_bucket(&pools_dir, &mut ledger, &mut mod_pool_bucket);
    let gc_estimate = estimate_reclaimable_gc(&CachePaths {
        dawnland_dir: roots.dawnland_dir.clone(),
        minecraft_base: roots.minecraft_base.clone(),
    });

    on_stage("caches_and_logs", 4, total_stages);
    let cl = scan_caches_and_logs_overview(roots, &mut ledger);

    on_stage("ai_and_java", 5, total_stages);
    let aj = scan_ai_and_java_overview(roots, &running_java_canon, ai_engine_busy, &mut ledger);

    on_stage("databases_and_configs", 6, total_stages);
    let (db_config_bucket, databases, configs_bytes, configs_file_count) =
        scan_databases_and_configs_overview(roots, &cl.active_bg, &mut ledger);

    let logs_and_crashes_logical = cl.launcher_logs.logical
        .saturating_add(inst_buckets.logs.logical)
        .saturating_add(inst_buckets.crashes.logical)
        .saturating_add(aj.ai_engine_log_bucket.logical);
    let logs_and_crashes_physical = cl.launcher_logs.physical
        .saturating_add(inst_buckets.logs.physical)
        .saturating_add(inst_buckets.crashes.physical)
        .saturating_add(aj.ai_engine_log_bucket.physical);
    let logs_and_crashes_files = cl.launcher_logs.files
        .saturating_add(inst_buckets.logs.files)
        .saturating_add(inst_buckets.crashes.files)
        .saturating_add(aj.ai_engine_log_bucket.files);
    let logs_and_crashes_reclaimable = cl.launcher_logs_reclaimable
        .saturating_add(inst_buckets.logs.logical)
        .saturating_add(inst_buckets.crashes.logical)
        .saturating_add(if ai_engine_busy { 0 } else { aj.ai_engine_log_bucket.logical });

    let caches_reclaimable = gc_estimate
        .mod_cache_bytes
        .saturating_add(gc_estimate.version_cache_bytes)
        .saturating_add(cl.screenshot_thumbs.logical)
        .saturating_add(cl.stale_bg.logical)
        .min(cl.caches.logical);
    let shared_reclaimable = gc_estimate
        .shared_assets_orphan_bytes
        .saturating_add(gc_estimate.shared_libraries_orphan_bytes)
        .min(shared_game_bucket.logical);
    let pool_reclaimable = gc_estimate.pool_orphan_bytes.min(mod_pool_bucket.logical);

    let models_dir = roots.dawnland_dir.join("models");
    let engine_dir = roots.dawnland_dir.join("ai_engine");
    let dawnland_cache_dir = roots.dawnland_dir.join("cache");
    let temp_dir = roots.dawnland_dir.join("temp");
    let launcher_logs_dir = roots.dawnland_dir.join("logs");

    let categories = vec![
        StorageCategorySummary {
            id: "instances".to_string(),
            logical_bytes: inst_buckets.instances.logical,
            physical_bytes: inst_buckets.instances.physical,
            reclaimable_bytes: 0,
            file_count: inst_buckets.instances.files,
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
            logical_bytes: aj.ai_models_bucket.logical,
            physical_bytes: aj.ai_models_bucket.physical,
            reclaimable_bytes: aj.ai_models_bucket.logical,
            file_count: aj.ai_models_bucket.files,
            tier: 2,
            path: clean_display_path(&models_dir),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "ai_engine".to_string(),
            logical_bytes: aj.ai_engine_bucket.logical,
            physical_bytes: aj.ai_engine_bucket.physical,
            reclaimable_bytes: aj.ai_engine_bucket.logical,
            file_count: aj.ai_engine_bucket.files,
            tier: 2,
            path: clean_display_path(&engine_dir),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "portable_jdks".to_string(),
            logical_bytes: aj.jdks_bucket.logical,
            physical_bytes: aj.jdks_bucket.physical,
            reclaimable_bytes: aj.jdks_bucket.logical,
            file_count: aj.jdks_bucket.files,
            tier: 2,
            path: clean_display_path(&roots.dawnland_dir.join("runtimes")),
            cleanable_id: None,
        },
        StorageCategorySummary {
            id: "caches".to_string(),
            logical_bytes: cl.caches.logical,
            physical_bytes: cl.caches.physical,
            reclaimable_bytes: caches_reclaimable,
            file_count: cl.caches.files,
            tier: 1,
            path: clean_display_path(&dawnland_cache_dir),
            cleanable_id: Some("caches".to_string()),
        },
        StorageCategorySummary {
            id: "temp_files".to_string(),
            logical_bytes: cl.temp.logical,
            physical_bytes: cl.temp.physical,
            reclaimable_bytes: cl.temp.logical,
            file_count: cl.temp.files,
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
            logical_bytes: inst_buckets.natives.logical,
            physical_bytes: inst_buckets.natives.physical,
            reclaimable_bytes: inst_buckets.natives.logical,
            file_count: inst_buckets.natives.files,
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
            logical_bytes: cl.temp.logical,
            physical_bytes: cl.temp.physical,
            reclaimable_bytes: cl.temp.logical,
            file_count: cl.temp.files,
            tier: 1,
            path: clean_display_path(&temp_dir),
            cleanable_id: Some("temp_files".to_string()),
        },
        StorageCategorySummary {
            id: "caches".to_string(),
            logical_bytes: cl.caches.logical,
            physical_bytes: cl.caches.physical,
            reclaimable_bytes: caches_reclaimable,
            file_count: cl.caches.files,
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
            logical_bytes: inst_buckets.natives.logical,
            physical_bytes: inst_buckets.natives.physical,
            reclaimable_bytes: inst_buckets.natives.logical,
            file_count: inst_buckets.natives.files,
            tier: 1,
            path: clean_display_path(&versions_dir),
            cleanable_id: Some("instance_natives".to_string()),
        },
    ];

    let total_reclaimable_bytes = cleanable_items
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
        ai_models: aj.ai_models,
        ai_engine: aj.ai_engine,
        jdks: aj.jdks,
        databases,
        configs_bytes,
        configs_file_count,
        active_background_bytes: cl.active_bg.logical,
        stale_backgrounds_bytes: cl.stale_bg.logical,
        screenshot_thumbs_bytes: cl.screenshot_thumbs.logical,
        mod_cache_bytes: cl.mod_cache.logical,
        version_cache_bytes: cl.version_cache.logical,
        temp_bytes: cl.temp.logical,
        launcher_logs_bytes: cl.launcher_logs.logical,
        launcher_logs_reclaimable_bytes: cl.launcher_logs_reclaimable,
        instance_logs_bytes: inst_buckets.logs.logical,
        instance_crash_reports_bytes: inst_buckets.crashes.logical,
        instance_natives_bytes: inst_buckets.natives.logical,
        ai_engine_log_bytes: aj.ai_engine_log_bucket.logical,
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

async fn clean_targeted_gc_category(
    app: &AppHandle,
    selected: &HashSet<String>,
    report: &mut StorageCleanReport,
) {
    let gc_flags = TargetedGcFlags {
        pool_orphans: selected.contains("pool_orphans"),
        mod_cache: selected.contains("caches"),
        version_cache: selected.contains("caches"),
        shared_assets_libraries: selected.contains("shared_assets_libraries"),
    };
    if !(gc_flags.pool_orphans
        || gc_flags.mod_cache
        || gc_flags.version_cache
        || gc_flags.shared_assets_libraries)
    {
        return;
    }

    match run_targeted_gc(app, gc_flags).await {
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
                return;
            }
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

async fn clean_temp_files_category(
    app: &AppHandle,
    roots: &StorageRoots,
    report: &mut StorageCleanReport,
) -> Result<(), AppError> {
    if let Some(reason) = check_storage_gc_barrier(Some(app)).await {
        report.skipped_items.push(SkippedCleanupItem {
            category: "temp_files".to_string(),
            target: "temp".to_string(),
            reason,
        });
        return Ok(());
    }
    let temp_dir = roots.dawnland_dir.join("temp");
    let (freed, removed) = tokio::task::spawn_blocking(move || {
        remove_dir_contents_counting(&temp_dir, &|_| false)
    })
    .await
    .map_err(|e| AppError::from(format!("Temp cleanup task failed: {}", e)))?;
    report.freed_bytes = report.freed_bytes.saturating_add(freed);
    report.removed_files = report.removed_files.saturating_add(removed);
    report
        .category_freed_bytes
        .insert("temp_files".to_string(), freed);
    Ok(())
}

async fn clean_extra_caches_category(
    roots: &StorageRoots,
    report: &mut StorageCleanReport,
) -> Result<(), AppError> {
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
    Ok(())
}

fn clean_llama_log_blocking(dawnland_dir: &Path, ai_busy: bool) -> (u64, u64, Option<SkippedCleanupItem>) {
    let llama_log = dawnland_dir.join("ai_engine").join(LLAMA_LOG_FILENAME);
    if !llama_log.is_file() {
        return (0, 0, None);
    }
    if ai_busy {
        return (
            0,
            0,
            Some(SkippedCleanupItem {
                category: "logs_and_crashes".to_string(),
                target: LLAMA_LOG_FILENAME.to_string(),
                reason: "ai_engine_busy".to_string(),
            }),
        );
    }
    let len = std::fs::symlink_metadata(&llama_log)
        .map(|m| m.len())
        .unwrap_or(0);
    if std::fs::remove_file(&llama_log).is_ok() {
        (len, 1, None)
    } else {
        (0, 0, None)
    }
}

async fn clean_instances_subdirs_category(
    instance_dirs: Vec<(String, PathBuf)>,
    category: &str,
    subdirs: &'static [&'static str],
    running_instances_state: Option<&RunningInstances>,
    task_manager_state: Option<&TaskManager>,
) -> Result<(u64, u64, Vec<SkippedCleanupItem>), AppError> {
    let mut total_freed = 0u64;
    let mut total_removed = 0u64;
    let mut skipped_list = Vec::new();

    for (id, inst_path) in instance_dirs {
        let (f, r, skip) = clean_single_instance_dirs(
            &id,
            &inst_path,
            category,
            subdirs,
            running_instances_state,
            task_manager_state,
        )
        .await
        .map_err(AppError::from)?;
        total_freed = total_freed.saturating_add(f);
        total_removed = total_removed.saturating_add(r);
        if let Some(s) = skip {
            skipped_list.push(s);
        }
    }

    Ok((total_freed, total_removed, skipped_list))
}

async fn clean_logs_and_crashes_category(
    roots: &StorageRoots,
    running_instances_state: Option<&RunningInstances>,
    task_manager_state: Option<&TaskManager>,
    report: &mut StorageCleanReport,
) -> Result<(), AppError> {
    let ai_busy = is_llama_engine_busy().await;
    let dawnland_dir = roots.dawnland_dir.clone();
    let minecraft_base = roots.minecraft_base.clone();

    let (base_freed, base_removed, mut skipped_list, instance_dirs) =
        tokio::task::spawn_blocking(move || {
            let (f_l, r_l) = clean_launcher_logs_preserving_today(&dawnland_dir);
            let (f_ai, r_ai, skip_ai) = clean_llama_log_blocking(&dawnland_dir, ai_busy);
            let (f_rl, r_rl) =
                remove_dir_contents_counting(&minecraft_base.join("logs"), &|_| false);
            let (f_rc, r_rc) =
                remove_dir_contents_counting(&minecraft_base.join("crash-reports"), &|_| false);
            let total_freed = f_l
                .saturating_add(f_ai)
                .saturating_add(f_rl)
                .saturating_add(f_rc);
            let total_removed = r_l
                .saturating_add(r_ai)
                .saturating_add(r_rl)
                .saturating_add(r_rc);
            let skipped = skip_ai.into_iter().collect::<Vec<_>>();
            let instance_dirs = list_instance_dirs_blocking(&minecraft_base.join("versions"));
            (total_freed, total_removed, skipped, instance_dirs)
        })
        .await
        .map_err(|e| AppError::from(format!("Log cleanup task failed: {}", e)))?;

    let (inst_freed, inst_removed, inst_skipped) = clean_instances_subdirs_category(
        instance_dirs,
        "logs_and_crashes",
        &["logs", "crash-reports"],
        running_instances_state,
        task_manager_state,
    )
    .await?;
    let total_freed = base_freed.saturating_add(inst_freed);
    let total_removed = base_removed.saturating_add(inst_removed);
    skipped_list.extend(inst_skipped);

    report.freed_bytes = report.freed_bytes.saturating_add(total_freed);
    report.removed_files = report.removed_files.saturating_add(total_removed);
    report
        .category_freed_bytes
        .insert("logs_and_crashes".to_string(), total_freed);
    report.skipped_items.extend(skipped_list);
    Ok(())
}

async fn clean_instance_natives_category(
    roots: &StorageRoots,
    running_instances_state: Option<&RunningInstances>,
    task_manager_state: Option<&TaskManager>,
    report: &mut StorageCleanReport,
) -> Result<(), AppError> {
    let versions_dir = roots.minecraft_base.join("versions");
    let instance_dirs =
        tokio::task::spawn_blocking(move || list_instance_dirs_blocking(&versions_dir))
            .await
            .map_err(|e| AppError::from(format!("Natives cleanup scan failed: {}", e)))?;

    let (total_freed, total_removed, skipped_list) = clean_instances_subdirs_category(
        instance_dirs,
        "instance_natives",
        &["natives"],
        running_instances_state,
        task_manager_state,
    )
    .await?;

    report.freed_bytes = report.freed_bytes.saturating_add(total_freed);
    report.removed_files = report.removed_files.saturating_add(total_removed);
    report
        .category_freed_bytes
        .insert("instance_natives".to_string(), total_freed);
    report.skipped_items.extend(skipped_list);
    Ok(())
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
    clean_targeted_gc_category(&app, &selected, &mut report).await;

    if selected.contains("temp_files") {
        clean_temp_files_category(&app, &roots, &mut report).await?;
    }
    if selected.contains("caches") {
        clean_extra_caches_category(&roots, &mut report).await?;
    }

    let running_instances_state = app.try_state::<RunningInstances>();
    let task_manager_state = app.try_state::<TaskManager>();

    if selected.contains("logs_and_crashes") {
        clean_logs_and_crashes_category(
            &roots,
            running_instances_state.as_deref(),
            task_manager_state.as_deref(),
            &mut report,
        )
        .await?;
    }
    if selected.contains("instance_natives") {
        clean_instance_natives_category(
            &roots,
            running_instances_state.as_deref(),
            task_manager_state.as_deref(),
            &mut report,
        )
        .await?;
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

async fn delete_ai_model_item(filename: String) -> Result<DeleteStorageItemResult, AppError> {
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

async fn delete_ai_engine_item() -> Result<DeleteStorageItemResult, AppError> {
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

async fn delete_portable_jdk_item(
    app: &AppHandle,
    path: String,
) -> Result<DeleteStorageItemResult, AppError> {
    let roots = resolve_storage_roots(app).await;
    let mut allowed_roots = vec![roots.dawnland_dir.join("runtimes")];
    if let Some(custom) = roots.custom_java_dir {
        allowed_roots.push(custom);
    }
    let _launch_startup_guard = crate::core::launcher::LAUNCH_STARTUP_LOCK.write().await;
    let running_java_paths = if let Some(ri) = app.try_state::<RunningInstances>() {
        ri.get_running_java_paths().await
    } else {
        Vec::new()
    };

    let target_buf = PathBuf::from(&path);
    let (removed_path, freed) =
        tokio::task::spawn_blocking(move || -> Result<(PathBuf, u64), String> {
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

#[tauri::command]
pub async fn delete_storage_item(
    app: AppHandle,
    target: DeleteStorageTarget,
) -> Result<DeleteStorageItemResult, AppError> {
    match target {
        DeleteStorageTarget::AiModel { filename } => delete_ai_model_item(filename).await,
        DeleteStorageTarget::AiEngine => delete_ai_engine_item().await,
        DeleteStorageTarget::PortableJdk { path } => delete_portable_jdk_item(&app, path).await,
    }
}

fn record_vacuum_outcome<E: std::fmt::Display>(
    db_name: &str,
    result: Result<(), E>,
    compacted: &mut Vec<String>,
    failed: &mut Vec<String>,
) {
    match result {
        Ok(()) => compacted.push(db_name.to_string()),
        Err(e) => {
            tracing::warn!("Failed to vacuum {}: {}", db_name, e);
            failed.push(db_name.to_string());
        }
    }
}

async fn compact_tasks_database(
    tm: &TaskManager,
    clear_finished_tasks: bool,
    compacted: &mut Vec<String>,
    failed: &mut Vec<String>,
) -> bool {
    let mut cleared = false;
    if clear_finished_tasks {
        match tm.clear_history().await {
            Ok(_) => cleared = true,
            Err(e) => tracing::warn!("Failed to clear finished task history before vacuum: {}", e),
        }
    }
    record_vacuum_outcome("tasks.db", tm.vacuum_db().await, compacted, failed);
    cleared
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
        cleared_tasks =
            compact_tasks_database(&tm, clear_finished_tasks, &mut compacted, &mut failed).await;
    }
    if let Some(crash_db) = app.try_state::<CrashHistoryDb>() {
        record_vacuum_outcome("crash_history.db", crash_db.vacuum().await, &mut compacted, &mut failed);
    }
    if let Some(stats_db) = app.try_state::<StatisticsDb>() {
        record_vacuum_outcome("statistics.db", stats_db.vacuum().await, &mut compacted, &mut failed);
    }
    if let Some(screenshots_db) = app.try_state::<ScreenshotsDb>() {
        record_vacuum_outcome(
            "screenshots.db",
            screenshots_db.vacuum().await,
            &mut compacted,
            &mut failed,
        );
    }
    if get_translations_db_path().is_file() {
        record_vacuum_outcome(
            "translations.db",
            vacuum_default_db().await,
            &mut compacted,
            &mut failed,
        );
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

    #[tokio::test]
    async fn test_clean_llama_log_and_instance_subdirs_helpers() {
        let tmp = TempDir::new().unwrap();
        let dawnland = tmp.path().join(".dawnland");
        let ai_dir = dawnland.join("ai_engine");
        std::fs::create_dir_all(&ai_dir).unwrap();
        let llama_log = ai_dir.join(LLAMA_LOG_FILENAME);
        std::fs::write(&llama_log, b"llama log content").unwrap();

        // When AI engine is busy, llama log is preserved and skipped
        let (f_busy, r_busy, skip_busy) = clean_llama_log_blocking(&dawnland, true);
        assert_eq!(f_busy, 0);
        assert_eq!(r_busy, 0);
        assert_eq!(skip_busy.unwrap().reason, "ai_engine_busy");
        assert!(llama_log.exists());

        // When idle, llama log is deleted
        let (f_idle, r_idle, skip_idle) = clean_llama_log_blocking(&dawnland, false);
        assert_eq!(f_idle, b"llama log content".len() as u64);
        assert_eq!(r_idle, 1);
        assert!(skip_idle.is_none());
        assert!(!llama_log.exists());

        // Missing file returns zeros
        let (f_none, r_none, skip_none) = clean_llama_log_blocking(&dawnland, false);
        assert_eq!((f_none, r_none), (0, 0));
        assert!(skip_none.is_none());

        // clean_instances_subdirs_category cleans idle instances
        let inst_a = tmp.path().join("IdleA");
        let inst_b = tmp.path().join("IdleB");
        std::fs::create_dir_all(inst_a.join("logs")).unwrap();
        std::fs::create_dir_all(inst_b.join("crash-reports")).unwrap();
        std::fs::write(inst_a.join("logs").join("a.log"), b"1234").unwrap();
        std::fs::write(inst_b.join("crash-reports").join("b.txt"), b"56789").unwrap();

        let (freed, removed, skipped) = clean_instances_subdirs_category(
            vec![("IdleA".to_string(), inst_a.clone()), ("IdleB".to_string(), inst_b.clone())],
            "logs_and_crashes",
            &["logs", "crash-reports"],
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(freed, 9);
        assert_eq!(removed, 2);
        assert!(skipped.is_empty());
        assert!(!inst_a.join("logs").join("a.log").exists());
        assert!(!inst_b.join("crash-reports").join("b.txt").exists());
    }

    #[test]
    fn test_storage_overview_counts_temp_logs_thumbs_and_unreferenced_cache() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");
        std::fs::create_dir_all(dawnland.join("temp").join("sub")).unwrap();
        std::fs::write(dawnland.join("temp").join("sub").join("part.tmp"), vec![1u8; 256]).unwrap();
        std::fs::create_dir_all(dawnland.join("logs")).unwrap();
        std::fs::write(dawnland.join("logs").join("dawnland.log.2020-01-01"), vec![2u8; 128]).unwrap();
        std::fs::create_dir_all(dawnland.join("cache").join("old-ver")).unwrap();
        std::fs::write(dawnland.join("cache").join("old-ver").join("old.jar"), vec![3u8; 512]).unwrap();
        let thumbs = get_thumbnail_cache_dir(&mc_base);
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(thumbs.join("thumb.jpg"), vec![4u8; 64]).unwrap();
        std::fs::create_dir_all(mc_base.join("logs")).unwrap();
        std::fs::write(mc_base.join("logs").join("latest.log"), vec![5u8; 32]).unwrap();
        std::fs::create_dir_all(mc_base.join("crash-reports")).unwrap();
        std::fs::write(mc_base.join("crash-reports").join("crash.txt"), vec![6u8; 48]).unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: None,
            custom_java_dir: None,
        };
        let stages = std::sync::Mutex::new(Vec::new());
        let overview = build_storage_overview_blocking(
            &roots,
            &HashSet::new(),
            &[],
            false,
            |stage, _, _| {
                if let Ok(mut list) = stages.lock() {
                    list.push(stage.to_string());
                }
            },
        );
        assert!(!stages.lock().unwrap().is_empty());
        assert!(overview.total_logical_bytes >= 256 + 128 + 512 + 64 + 32 + 48);
        assert!(overview.total_reclaimable_bytes >= 256 + 128 + 64 + 32 + 48);
        assert!(overview.cleanable_items.iter().any(|c| c.id == "temp_files" && c.reclaimable_bytes >= 256));
        assert!(overview.cleanable_items.iter().any(|c| c.id == "logs_and_crashes" && c.reclaimable_bytes >= 128 + 32 + 48));
    }

    #[test]
    fn test_validate_open_path_and_delete_storage_validation() {
        let tmp = TempDir::new().unwrap();
        let dawnland = tmp.path().join(".dawnland");
        let models = dawnland.join("models");
        std::fs::create_dir_all(&models).unwrap();
        let model_file = models.join("demo.gguf");
        std::fs::write(&model_file, b"gguf").unwrap();
        let outside = tmp.path().join("outside.gguf");
        std::fs::write(&outside, b"bad").unwrap();

        assert!(validate_open_path(&model_file, std::slice::from_ref(&models)).is_ok());
        assert!(validate_open_path(&outside, &[models]).is_err());
    }

    #[test]
    fn test_scan_databases_and_configs_and_today_log_exclusion() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");
        std::fs::create_dir_all(&mc_base).unwrap();
        std::fs::create_dir_all(dawnland.join("logs")).unwrap();
        std::fs::create_dir_all(dawnland.join("cache").join("1.21.1")).unwrap();
        std::fs::create_dir_all(get_thumbnail_cache_dir(&mc_base)).unwrap();

        // Write today's log (not reclaimable) and old log (reclaimable)
        let today = Local::now().format("%Y-%m-%d").to_string();
        std::fs::write(dawnland.join("logs").join(format!("dawnland.log.{}", today)), vec![1u8; 64]).unwrap();
        std::fs::write(dawnland.join("logs").join("dawnland.log.2020-01-01"), vec![2u8; 128]).unwrap();
        std::fs::write(dawnland.join("cache").join("1.21.1").join("v.jar"), vec![3u8; 256]).unwrap();
        std::fs::write(get_thumbnail_cache_dir(&mc_base).join("a.jpg"), vec![4u8; 32]).unwrap();

        // SQLite DB + wal/shm sidecars + extra top-level config file
        let first_db = SQLITE_DB_FILES[0].1;
        std::fs::write(dawnland.join(first_db), vec![5u8; 100]).unwrap();
        std::fs::write(dawnland.join(format!("{}-wal", first_db)), vec![6u8; 40]).unwrap();
        std::fs::write(dawnland.join(format!("{}-shm", first_db)), vec![7u8; 20]).unwrap();
        std::fs::write(dawnland.join("settings.json"), vec![8u8; 55]).unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: None,
            custom_java_dir: None,
        };
        let mut ledger = PhysicalLedger::default();
        let caches_scan = scan_caches_and_logs_overview(&roots, &mut ledger);
        assert_eq!(caches_scan.launcher_logs.logical, 192);
        assert_eq!(caches_scan.launcher_logs_reclaimable, 128);
        assert_eq!(caches_scan.version_cache.logical, 256);
        assert_eq!(caches_scan.screenshot_thumbs.logical, 32);

        let (_bucket, dbs, configs_bytes, configs_count) =
            scan_databases_and_configs_overview(&roots, &caches_scan.active_bg, &mut ledger);
        let db_entry = dbs.iter().find(|d| d.filename == first_db).unwrap();
        assert!(db_entry.exists);
        assert_eq!(db_entry.size_bytes, 100);
        assert_eq!(db_entry.wal_shm_bytes, 60);
        assert_eq!(configs_bytes, 55);
        assert_eq!(configs_count, 1);
    }

    fn make_empty_clean_report() -> StorageCleanReport {
        StorageCleanReport {
            freed_bytes: 0,
            removed_files: 0,
            category_freed_bytes: HashMap::new(),
            skipped_items: Vec::new(),
        }
    }

    #[tokio::test]
    async fn test_clean_extra_caches_logs_crashes_and_natives_categories() {
        let tmp = TempDir::new().unwrap();
        let mc_base = tmp.path().join(".minecraft");
        let dawnland = tmp.path().join(".dawnland");
        let app_data = tmp.path().join("app_data");
        let bg_dir = app_data.join("backgrounds");
        let thumbs = get_thumbnail_cache_dir(&mc_base);

        std::fs::create_dir_all(&bg_dir).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(thumbs.join("t1.jpg"), vec![1u8; 64]).unwrap();
        std::fs::write(bg_dir.join("keep.png"), b"keep").unwrap();
        std::fs::write(bg_dir.join("old.png"), b"stale-bg").unwrap();
        std::fs::write(
            app_data.join(BACKGROUND_CONFIG_FILENAME),
            r#"{"mode":"custom","imageFile":"keep.png","blurPx":0,"fit":"cover"}"#,
        )
        .unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        std::fs::create_dir_all(dawnland.join("logs")).unwrap();
        let today_log = dawnland.join("logs").join(format!("dawnland.log.{}", today));
        let old_log = dawnland.join("logs").join("dawnland.log.2020-01-01");
        std::fs::write(&today_log, b"today").unwrap();
        std::fs::write(&old_log, b"expired-log").unwrap();
        std::fs::create_dir_all(dawnland.join("ai_engine")).unwrap();
        std::fs::write(dawnland.join("ai_engine").join(LLAMA_LOG_FILENAME), b"llama").unwrap();
        std::fs::create_dir_all(mc_base.join("logs")).unwrap();
        std::fs::write(mc_base.join("logs").join("a.log"), b"root-log").unwrap();
        std::fs::create_dir_all(mc_base.join("crash-reports")).unwrap();
        std::fs::write(mc_base.join("crash-reports").join("c.txt"), b"root-crash").unwrap();

        let versions = mc_base.join("versions");
        std::fs::create_dir_all(versions.join("CleanInst").join("logs")).unwrap();
        std::fs::write(versions.join("CleanInst").join("logs").join("i.log"), b"instlog").unwrap();
        std::fs::create_dir_all(versions.join("CleanInst").join("natives")).unwrap();
        std::fs::write(versions.join("CleanInst").join("natives").join("a.dll"), b"dllbytes").unwrap();
        std::fs::create_dir_all(versions.join("NoNativesInst")).unwrap();
        std::fs::create_dir_all(versions.join("BusyInst").join("natives")).unwrap();
        std::fs::write(versions.join("BusyInst").join("natives").join("b.so"), b"so").unwrap();
        std::fs::create_dir_all(versions.join("BusyInst").join("logs")).unwrap();
        std::fs::write(versions.join("BusyInst").join("logs").join("l.log"), b"ll").unwrap();

        let roots = StorageRoots {
            minecraft_base: mc_base,
            dawnland_dir: dawnland,
            app_data_dir: Some(app_data),
            custom_java_dir: None,
        };

        let mut report = make_empty_clean_report();
        clean_extra_caches_category(&roots, &mut report).await.unwrap();
        assert_eq!(report.category_freed_bytes.get("caches").copied().unwrap_or(0), 64 + 8);
        assert!(bg_dir.join("keep.png").exists());
        assert!(!bg_dir.join("old.png").exists());

        let busy_lock = crate::core::drop_install::get_instance_lock("BusyInst");
        let _busy_guard = busy_lock.lock().await;
        clean_logs_and_crashes_category(&roots, None, None, &mut report)
            .await
            .unwrap();
        assert!(today_log.exists());
        assert!(!old_log.exists());
        assert!(report.category_freed_bytes.get("logs_and_crashes").copied().unwrap_or(0) > 0);
        assert!(report.skipped_items.iter().any(|s| s.target == "BusyInst" && s.category == "logs_and_crashes"));

        clean_instance_natives_category(&roots, None, None, &mut report)
            .await
            .unwrap();
        assert!(!versions.join("CleanInst").join("natives").join("a.dll").exists());
        assert!(versions.join("BusyInst").join("natives").join("b.so").exists());
        assert_eq!(report.category_freed_bytes.get("instance_natives").copied().unwrap_or(0), 8);
        assert!(report.skipped_items.iter().any(|s| s.target == "BusyInst" && s.category == "instance_natives"));
    }

    #[tokio::test]
    async fn test_storage_measure_validation_and_helpers() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("single.bin");
        std::fs::write(&file, vec![0u8; 33]).unwrap();
        assert_eq!(measure_dir_bytes(&file), 33);
        assert_eq!(measure_dir_bytes(&tmp.path().join("missing")), 0);
        let nested = tmp.path().join("nested");
        std::fs::create_dir_all(nested.join("sub")).unwrap();
        std::fs::write(nested.join("sub").join("x.bin"), vec![0u8; 17]).unwrap();
        assert_eq!(measure_dir_bytes(&nested), 17);

        let dawnland = tmp.path().join(".dawnland");
        std::fs::create_dir_all(&dawnland).unwrap();
        let db_name = SQLITE_DB_FILES[0].1;
        std::fs::write(dawnland.join(db_name), vec![1u8; 100]).unwrap();
        std::fs::write(dawnland.join(format!("{}-wal", db_name)), vec![2u8; 25]).unwrap();
        std::fs::write(dawnland.join(format!("{}-shm", db_name)), vec![3u8; 15]).unwrap();
        assert_eq!(measure_all_sqlite_bytes(&dawnland), 140);

        let allowed = tmp.path().join("runtimes");
        let grandchild = allowed.join("sub").join("jdk-21");
        std::fs::create_dir_all(&grandchild).unwrap();
        assert!(validate_jdk_deletion_path(&tmp.path().join("nonexistent-jdk"), std::slice::from_ref(&allowed)).is_err());
        assert!(validate_jdk_deletion_path(&file, std::slice::from_ref(&allowed)).is_err());
        assert!(validate_jdk_deletion_path(&grandchild, &[allowed]).is_err());

        assert!(delete_ai_model_item("../evil.gguf".to_string()).await.is_err());

        let mut compacted = Vec::new();
        let mut failed = Vec::new();
        record_vacuum_outcome::<String>("ok.db", Ok(()), &mut compacted, &mut failed);
        record_vacuum_outcome("bad.db", Err("locked"), &mut compacted, &mut failed);
        assert_eq!(compacted, vec!["ok.db".to_string()]);
        assert_eq!(failed, vec!["bad.db".to_string()]);

        assert!(path_is_strictly_inside(&file, tmp.path()));
        assert!(!path_is_strictly_inside(tmp.path(), tmp.path()));
        assert!(!is_today_active_launcher_log("other.log"));
        assert_eq!(read_active_background_config(&nested), ActiveBackgroundConfig::NoneConfigured);
        assert_eq!(read_instance_display_name(&nested, "fallback-id"), "fallback-id");
    }

    #[tokio::test]
    async fn test_clean_single_instance_dirs_fast_returns_and_nested_removal() {
        let tmp = TempDir::new().unwrap();
        let inst = tmp.path().join("FastInst");
        std::fs::create_dir_all(inst.join("logs").join("archive")).unwrap();
        std::fs::write(inst.join("logs").join("archive").join("old.log"), b"nested").unwrap();
        let ri = RunningInstances(std::sync::Arc::new(tokio::sync::Mutex::new(HashMap::new())));

        // Missing target subdir returns zero immediately
        let (f0, r0, s0) = clean_single_instance_dirs("FastInst", &inst, "instance_natives", &["natives"], Some(&ri), None)
            .await
            .unwrap();
        assert_eq!((f0, r0), (0, 0));
        assert!(s0.is_none());

        // Existing nested directory inside logs gets removed cleanly
        let (f1, r1, s1) = clean_single_instance_dirs("FastInst", &inst, "logs_and_crashes", &["logs"], Some(&ri), None)
            .await
            .unwrap();
        assert_eq!(f1, 6);
        assert_eq!(r1, 1);
        assert!(s1.is_none());
        assert!(!inst.join("logs").join("archive").exists());

        // Read display name from dlml.json
        std::fs::write(inst.join("dlml.json"), r#"{"displayName":"My Pack"}"#).unwrap();
        assert_eq!(read_instance_display_name(&inst, "FastInst"), "My Pack");
        assert!(now_epoch_ms() > 0);
        let mut ledger = PhysicalLedger::default();
        let (fl, fp) = ledger.record_file(&tmp.path().join("does-not-exist"), 42);
        assert_eq!((fl, fp), (42, 42));
        let volumes = resolve_disk_volumes(&StorageRoots {
            minecraft_base: tmp.path().to_path_buf(),
            dawnland_dir: tmp.path().to_path_buf(),
            app_data_dir: Some(tmp.path().to_path_buf()),
            custom_java_dir: Some(tmp.path().to_path_buf()),
        });
        assert!(!volumes.is_empty());
    }
}
