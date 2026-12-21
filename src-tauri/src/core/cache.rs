use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{watch, Mutex};

use crate::core::launcher::{should_use_library, InstanceConfig};
use crate::core::mod_parser::ModParser;
use crate::core::mojang::{maven_name_to_path, AssetIndexMeta, Library, VersionMeta};
use crate::core::settings::{
    load_launcher_settings_strict, CacheRetentionPolicy, LauncherSettings,
};
use crate::models::instance::AssetManifest;

const AUTO_GC_DEBOUNCE_SECS: u64 = 3;
const STARTUP_GC_DELAY_SECS: u64 = 5;
const TMP_ORPHAN_GRACE_SECS: u64 = 3600;
const VERSION_CACHE_TTL_SECS: u64 = 15 * 24 * 60 * 60;
const MAX_INHERITANCE_DEPTH: usize = 8;

static GC_QUEUED: AtomicBool = AtomicBool::new(false);
static GC_DEFERRED: AtomicBool = AtomicBool::new(false);
static GC_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static DEFERRED_RETRY_DISPATCHES: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Default)]
struct GcGateState {
    active_ops: usize,
    gc_running: bool,
}

static GATE_STATE: LazyLock<std::sync::Mutex<GcGateState>> =
    LazyLock::new(|| std::sync::Mutex::new(GcGateState::default()));

static GC_RUNNING_TX: LazyLock<watch::Sender<bool>> = LazyLock::new(|| {
    let (tx, _rx) = watch::channel(false);
    tx
});

fn register_app_handle(app: &AppHandle) {
    let _ = APP_HANDLE.set(app.clone());
}

/// Permit held by any active task, download, instance mutation, or running game so cache GC
/// cannot race with ongoing operations and new operations wait until an in-flight sweep finishes.
pub struct GcOperationPermit {
    active: bool,
}

impl Drop for GcOperationPermit {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let became_idle = {
            let mut state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
            state.active_ops = state.active_ops.saturating_sub(1);
            state.active_ops == 0 && !state.gc_running
        };
        if became_idle && GC_DEFERRED.load(Ordering::Acquire) {
            notify_deferred_gc();
        }
    }
}

/// Acquire an admission permit for an operation that reads or mutates cached/shared files.
///
/// Invariant: `gc_running` can only become `true` when `active_ops == 0`, so nested calls made
/// while an outer permit is already active never suspend and cannot deadlock.
pub async fn acquire_operation_permit(app: Option<&AppHandle>) -> GcOperationPermit {
    if let Some(handle) = app {
        register_app_handle(handle);
    }

    loop {
        let rx_opt = {
            let mut state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
            if !state.gc_running {
                state.active_ops += 1;
                None
            } else {
                Some(GC_RUNNING_TX.subscribe())
            }
        };

        if let Some(mut rx) = rx_opt {
            let _ = rx.wait_for(|running| !*running).await;
        } else {
            return GcOperationPermit { active: true };
        }
    }
}

struct GcSweepGuard;

impl Drop for GcSweepGuard {
    fn drop(&mut self) {
        let mut state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
        state.gc_running = false;
        let _ = GC_RUNNING_TX.send(false);
    }
}

#[derive(Debug, Clone)]
pub struct CachePaths {
    pub dawnland_dir: PathBuf,
    pub minecraft_base: PathBuf,
}

impl CachePaths {
    pub fn current() -> Self {
        Self {
            dawnland_dir: crate::core::mojang::get_dawnland_dir().clone(),
            minecraft_base: crate::core::mojang::get_minecraft_base().clone(),
        }
    }

    pub fn pools_objects_dir(&self) -> PathBuf {
        self.dawnland_dir.join("pools").join("objects")
    }

    pub fn version_cache_dir(&self) -> PathBuf {
        self.dawnland_dir.join("cache")
    }

    pub fn retention_state_path(&self) -> PathBuf {
        self.dawnland_dir.join("gc_retention.json")
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.minecraft_base.join("versions")
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.minecraft_base.join("assets")
    }

    pub fn libraries_dir(&self) -> PathBuf {
        self.minecraft_base.join("libraries")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcMode {
    Auto,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheGcReport {
    pub freed_bytes: u64,
    pub removed_pool_objects: u64,
    pub removed_tmp_files: u64,
    pub removed_mod_cache_entries: u64,
    pub removed_mod_icons: u64,
    pub removed_version_caches: u64,
    pub removed_assets: u64,
    pub removed_libraries: u64,
    pub skipped_reason: Option<String>,
}

/// Schedule a startup cache sweep after a short non-blocking delay.
pub fn trigger_startup_gc(app: AppHandle) {
    register_app_handle(&app);
    schedule_auto_gc(app, Duration::from_secs(STARTUP_GC_DELAY_SECS));
}

/// Schedule a debounced automatic unreferenced cache cleanup.
pub fn trigger_auto_gc(app: AppHandle) {
    register_app_handle(&app);
    schedule_auto_gc(app, Duration::from_secs(AUTO_GC_DEBOUNCE_SECS));
}

/// Notify the cache GC coordinator when an operation that does not hold an `AppHandle` finishes.
pub fn notify_deferred_gc() {
    if !GC_DEFERRED.load(Ordering::Acquire) {
        return;
    }
    let Some(app) = APP_HANDLE.get().cloned() else {
        let is_gate_idle = {
            let state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
            state.active_ops == 0 && !state.gc_running
        };
        if is_gate_idle
            && !crate::downloader::download::has_active_downloads()
            && !crate::core::drop_install::has_busy_instance_locks()
            && GC_DEFERRED.swap(false, Ordering::SeqCst)
        {
            DEFERRED_RETRY_DISPATCHES.fetch_add(1, Ordering::SeqCst);
        }
        return;
    };
    on_active_task_finished(app);
}

/// Notify the cache GC coordinator when an active background task or game process finishes.
pub fn on_active_task_finished(app: AppHandle) {
    register_app_handle(&app);
    if !GC_DEFERRED.load(Ordering::Acquire) {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            notify_deferred_gc_if_idle(app).await;
        });
    }
}

async fn notify_deferred_gc_if_idle(app: AppHandle) {
    register_app_handle(&app);
    if !GC_DEFERRED.load(Ordering::Acquire) {
        return;
    }
    let paths = CachePaths::current();
    if is_any_barrier_active(Some(&app), &paths).await.is_some() {
        return;
    }
    if GC_DEFERRED.swap(false, Ordering::SeqCst) {
        DEFERRED_RETRY_DISPATCHES.fetch_add(1, Ordering::SeqCst);
        trigger_auto_gc(app);
    }
}

fn schedule_auto_gc(app: AppHandle, delay: Duration) {
    register_app_handle(&app);
    if GC_QUEUED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let lock = GC_LOCK.lock().await;
        GC_QUEUED.store(false, Ordering::SeqCst);

        let settings = match load_launcher_settings_strict().await {
            Ok(s) => s,
            Err(e) => {
                GC_DEFERRED.store(false, Ordering::SeqCst);
                tracing::warn!(
                    "Auto cache GC skipped because launcher settings could not be loaded: {}",
                    e
                );
                return;
            }
        };
        if !settings.auto_clean_cache {
            GC_DEFERRED.store(false, Ordering::SeqCst);
            tracing::debug!("Auto cache GC skipped (disabled by user setting)");
            return;
        }

        let paths = CachePaths::current();
        let mut report = run_gc_with_barriers(Some(&app), &paths, GcMode::Auto, &settings).await;

        // Record deferred retry and perform one atomic re-check so an operation finishing
        // concurrently cannot miss `GC_DEFERRED = true`.
        if report.skipped_reason.as_deref() == Some("active_task") {
            GC_DEFERRED.store(true, Ordering::SeqCst);
            if is_any_barrier_active(Some(&app), &paths).await.is_none()
                && GC_DEFERRED.swap(false, Ordering::SeqCst)
            {
                report = run_gc_with_barriers(Some(&app), &paths, GcMode::Auto, &settings).await;
                if report.skipped_reason.as_deref() == Some("active_task") {
                    GC_DEFERRED.store(true, Ordering::SeqCst);
                }
            }
        } else {
            GC_DEFERRED.store(false, Ordering::SeqCst);
        }

        drop(lock);

        if report.skipped_reason.is_none() && report.freed_bytes > 0 {
            let _ = app.emit("cache-gc-completed", &report);
        }
    });
}

/// Legacy startup helper kept for direct invocations; obeys auto-GC rules safely.
pub async fn cleanup_expired_cache() {
    let settings = match load_launcher_settings_strict().await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "Expired cache cleanup skipped because launcher settings could not be loaded: {}",
                e
            );
            return;
        }
    };
    if !settings.auto_clean_cache {
        return;
    }
    let _guard = GC_LOCK.lock().await;
    let paths = CachePaths::current();
    let _ = run_gc_with_barriers(None, &paths, GcMode::Auto, &settings).await;
}

/// Manually clear safe-to-remove version cache folders under `.dawnland/cache`.
#[tauri::command]
pub async fn clean_dawnland_cache(app: AppHandle) -> Result<(), String> {
    register_app_handle(&app);
    let _guard = GC_LOCK.lock().await;
    let paths = CachePaths::current();
    let _sweep_guard = try_enter_gc_sweep(Some(&app), &paths)
        .await
        .map_err(|reason| format!("Cannot clear cache while active operation is running ({})", reason))?;

    let paths_clone = paths.clone();
    let ignore_stale_status = has_verified_runtime_state(Some(&app));
    tokio::task::spawn_blocking(move || {
        let now_secs = now_epoch_secs();
        let mut retention = RetentionState::load(&paths_clone);
        let res = clean_dawnland_cache_smart(
            &paths_clone,
            0,
            true,
            now_secs,
            &mut retention,
            ignore_stale_status,
        );
        if res.is_ok() {
            retention.save(&paths_clone);
        }
        res.map(|_| ())
    })
    .await
    .map_err(|e| format!("Dawnland cache cleanup join error: {}", e))??;

    tracing::info!("Manually cleared unreferenced dawnland cache");
    Ok(())
}

/// Legacy command returning total freed bytes for existing callers.
#[tauri::command]
pub async fn clean_global_mod_cache(app: AppHandle) -> Result<u64, String> {
    let report = clean_unreferenced_cache(app).await?;
    Ok(report.freed_bytes)
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TargetedGcFlags {
    pub pool_orphans: bool,
    pub mod_cache: bool,
    pub version_cache: bool,
    pub shared_assets_libraries: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StorageGcEstimate {
    pub pool_orphan_bytes: u64,
    pub pool_orphan_files: u64,
    pub shared_assets_orphan_bytes: u64,
    pub shared_libraries_orphan_bytes: u64,
    pub mod_cache_bytes: u64,
    pub version_cache_bytes: u64,
}

pub(crate) async fn check_storage_gc_barrier(app: Option<&AppHandle>) -> Option<String> {
    let paths = CachePaths::current();
    check_non_gate_barriers(app, &paths).await
}

fn apply_targeted_pool_gc(
    paths: &CachePaths,
    now_secs: u64,
    retention: &mut RetentionState,
    report: &mut CacheGcReport,
) {
    match clean_pools_objects(paths, 0, 0, now_secs, retention) {
        Ok((freed, objects, tmps)) => {
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.removed_pool_objects = objects;
            report.removed_tmp_files = tmps;
        }
        Err(err) => {
            tracing::warn!("Targeted pool GC aborted safely: {}", err);
        }
    }
}

fn apply_targeted_mod_cache_gc(paths: &CachePaths, report: &mut CacheGcReport) {
    match ModParser::prune_unreferenced(&paths.minecraft_base, 0) {
        Ok(stats) => {
            report.freed_bytes = report.freed_bytes.saturating_add(stats.freed_bytes);
            report.removed_mod_cache_entries = stats.removed_entries;
            report.removed_mod_icons = stats.removed_icons;
        }
        Err(err) => {
            tracing::warn!("Targeted mod cache GC aborted safely: {}", err);
        }
    }
}

fn apply_targeted_version_cache_gc(
    paths: &CachePaths,
    now_secs: u64,
    retention: &mut RetentionState,
    trust_runtime_barriers: bool,
    report: &mut CacheGcReport,
) {
    match clean_dawnland_cache_smart(paths, 0, true, now_secs, retention, trust_runtime_barriers) {
        Ok((freed, removed)) => {
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.removed_version_caches = removed;
        }
        Err(err) => {
            tracing::warn!("Targeted version cache GC aborted safely: {}", err);
        }
    }
}

fn apply_targeted_shared_assets_gc(
    paths: &CachePaths,
    now_secs: u64,
    retention: &mut RetentionState,
    report: &mut CacheGcReport,
) {
    match clean_shared_minecraft_assets(paths, 0, 0, now_secs, retention) {
        Ok((freed, assets, libraries)) => {
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.removed_assets = assets;
            report.removed_libraries = libraries;
        }
        Err(err) => {
            tracing::warn!("Targeted shared assets/libraries GC aborted safely: {}", err);
        }
    }
}

fn run_targeted_gc_blocking(
    paths: &CachePaths,
    targets: TargetedGcFlags,
    trust_runtime_barriers: bool,
) -> CacheGcReport {
    let mut report = CacheGcReport::default();
    let now_secs = now_epoch_secs();
    let mut retention = RetentionState::load(paths);

    if targets.pool_orphans {
        apply_targeted_pool_gc(paths, now_secs, &mut retention, &mut report);
    }
    if targets.mod_cache {
        apply_targeted_mod_cache_gc(paths, &mut report);
    }
    if targets.version_cache {
        apply_targeted_version_cache_gc(
            paths,
            now_secs,
            &mut retention,
            trust_runtime_barriers,
            &mut report,
        );
    }
    if targets.shared_assets_libraries {
        apply_targeted_shared_assets_gc(paths, now_secs, &mut retention, &mut report);
    }

    retention.save(paths);
    report
}

pub(crate) async fn run_targeted_gc(
    app: &AppHandle,
    targets: TargetedGcFlags,
) -> Result<CacheGcReport, String> {
    register_app_handle(app);
    let _guard = GC_LOCK.lock().await;
    let paths = CachePaths::current();
    let sweep_guard = match try_enter_gc_sweep(Some(app), &paths).await {
        Ok(guard) => guard,
        Err(reason) => {
            return Ok(CacheGcReport {
                skipped_reason: Some(reason),
                ..Default::default()
            });
        }
    };

    let trust_runtime_barriers = has_verified_runtime_state(Some(app));
    let paths_clone = paths.clone();
    let report = tokio::task::spawn_blocking(move || {
        run_targeted_gc_blocking(&paths_clone, targets, trust_runtime_barriers)
    })
    .await
    .map_err(|e| format!("Targeted GC task join error: {}", e))?;

    drop(sweep_guard);

    if report.skipped_reason.is_none() {
        let _ = app.emit("cache-gc-completed", &report);
    }

    Ok(report)
}

fn is_temp_cache_name(name: &str) -> bool {
    name.ends_with(".tmp") || name.ends_with(".part")
}

fn estimate_pool_orphan_subdir(
    top_path: &Path,
    live_hashes: &HashSet<String>,
    est: &mut StorageGcEstimate,
) {
    let Ok(files) = std::fs::read_dir(top_path) else {
        return;
    };
    for file_entry in files.flatten() {
        let Ok(file_ft) = file_entry.file_type() else {
            continue;
        };
        if file_ft.is_symlink() || !file_ft.is_file() {
            continue;
        }
        let file_path = file_entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&file_path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let file_name = file_entry.file_name().to_string_lossy().to_string();
        if is_temp_cache_name(&file_name) {
            est.pool_orphan_bytes = est.pool_orphan_bytes.saturating_add(meta.len());
            est.pool_orphan_files = est.pool_orphan_files.saturating_add(1);
            continue;
        }
        let base_hash = file_name
            .trim_end_matches(".part")
            .trim_end_matches(".tmp")
            .to_ascii_lowercase();
        if live_hashes.contains(&base_hash) {
            continue;
        }
        if matches!(file_hardlink_count(&file_path), Ok(nlink) if nlink <= 1) {
            est.pool_orphan_bytes = est.pool_orphan_bytes.saturating_add(meta.len());
            est.pool_orphan_files = est.pool_orphan_files.saturating_add(1);
        }
    }
}

fn estimate_pool_orphans(paths: &CachePaths, est: &mut StorageGcEstimate) {
    let objects_dir = paths.pools_objects_dir();
    if !is_real_dir_path(&objects_dir) {
        return;
    }
    let Ok(live_hashes) = collect_live_pool_hashes(&paths.versions_dir()) else {
        return;
    };
    let Ok(top_entries) = std::fs::read_dir(&objects_dir) else {
        return;
    };
    for top_entry in top_entries.flatten() {
        let Ok(top_ft) = top_entry.file_type() else {
            continue;
        };
        if top_ft.is_symlink() {
            continue;
        }
        let top_path = top_entry.path();
        if top_ft.is_file() {
            let name = top_entry.file_name().to_string_lossy().to_string();
            if is_temp_cache_name(&name) {
                if let Ok(meta) = std::fs::symlink_metadata(&top_path) {
                    est.pool_orphan_bytes = est.pool_orphan_bytes.saturating_add(meta.len());
                    est.pool_orphan_files = est.pool_orphan_files.saturating_add(1);
                }
            }
            continue;
        }
        if top_ft.is_dir() {
            estimate_pool_orphan_subdir(&top_path, &live_hashes, est);
        }
    }
}

fn estimate_shared_asset_objects_subdir(
    sub_path: &Path,
    asset_hashes: &HashSet<String>,
    bytes: &mut u64,
) {
    let Ok(files) = std::fs::read_dir(sub_path) else {
        return;
    };
    for file_entry in files.flatten() {
        let Ok(file_ft) = file_entry.file_type() else {
            continue;
        };
        if file_ft.is_symlink() || !file_ft.is_file() {
            continue;
        }
        let name = file_entry.file_name().to_string_lossy().to_string();
        let hash_lower = name.to_ascii_lowercase();
        if is_temp_cache_name(&name) || !asset_hashes.contains(&hash_lower) {
            if let Ok(meta) = std::fs::symlink_metadata(file_entry.path()) {
                *bytes = bytes.saturating_add(meta.len());
            }
        }
    }
}

fn estimate_shared_asset_objects(
    assets_dir: &Path,
    asset_hashes: &HashSet<String>,
    bytes: &mut u64,
) {
    let objects_dir = assets_dir.join("objects");
    if !is_real_dir_path(&objects_dir) {
        return;
    }
    let Ok(subdirs) = std::fs::read_dir(&objects_dir) else {
        return;
    };
    for sub_entry in subdirs.flatten() {
        let Ok(sub_ft) = sub_entry.file_type() else {
            continue;
        };
        if sub_ft.is_symlink() {
            continue;
        }
        let sub_path = sub_entry.path();
        if sub_ft.is_file() {
            let name = sub_entry.file_name().to_string_lossy().to_string();
            if is_temp_cache_name(&name) {
                if let Ok(meta) = std::fs::symlink_metadata(&sub_path) {
                    *bytes = bytes.saturating_add(meta.len());
                }
            }
            continue;
        }
        if sub_ft.is_dir() {
            estimate_shared_asset_objects_subdir(&sub_path, asset_hashes, bytes);
        }
    }
}

fn estimate_shared_asset_indexes(
    assets_dir: &Path,
    asset_index_ids: &HashSet<String>,
    bytes: &mut u64,
) {
    let indexes_dir = assets_dir.join("indexes");
    if !is_real_dir_path(&indexes_dir) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&indexes_dir) else {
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
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !asset_index_ids.contains(stem) {
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                *bytes = bytes.saturating_add(meta.len());
            }
        }
    }
}

fn estimate_shared_log_configs(
    assets_dir: &Path,
    log_configs: &HashSet<String>,
    bytes: &mut u64,
) {
    let log_configs_dir = assets_dir.join("log_configs");
    if !is_real_dir_path(&log_configs_dir) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&log_configs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !log_configs.contains(&name) {
            if let Ok(meta) = std::fs::symlink_metadata(entry.path()) {
                *bytes = bytes.saturating_add(meta.len());
            }
        }
    }
}

fn estimate_shared_assets_and_libs(paths: &CachePaths, est: &mut StorageGcEstimate) {
    let Ok(refs) = collect_shared_asset_references(paths) else {
        return;
    };
    let assets_dir = paths.assets_dir();
    if is_real_dir_path(&assets_dir) {
        estimate_shared_asset_objects(&assets_dir, &refs.asset_hashes, &mut est.shared_assets_orphan_bytes);
        estimate_shared_asset_indexes(&assets_dir, &refs.asset_index_ids, &mut est.shared_assets_orphan_bytes);
        estimate_shared_log_configs(&assets_dir, &refs.log_configs, &mut est.shared_assets_orphan_bytes);
    }
    let libs_dir = paths.libraries_dir();
    if is_real_dir_path(&libs_dir) {
        estimate_unreferenced_libraries(&libs_dir, &libs_dir, &refs, &mut est.shared_libraries_orphan_bytes);
    }
}

fn entry_size_no_symlinks(path: &Path, is_file: bool) -> u64 {
    if is_file {
        return std::fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    let mut total = 0u64;
    for sub in walkdir::WalkDir::new(path).follow_links(false).into_iter().flatten() {
        if sub.file_type().is_file() {
            if let Ok(meta) = std::fs::symlink_metadata(sub.path()) {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn estimate_version_cache_orphans(paths: &CachePaths, est: &mut StorageGcEstimate) {
    let version_cache_dir = paths.version_cache_dir();
    if !is_real_dir_path(&version_cache_dir) {
        return;
    }
    let Ok(refs) = collect_version_cache_references(paths) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&version_cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "screenshot_thumbs" || refs.inherits_targets.contains(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
            continue;
        }
        if newest_content_mtime_secs_no_symlinks(&path).is_none() {
            continue;
        }
        let size = entry_size_no_symlinks(&path, ft.is_file());
        est.version_cache_bytes = est.version_cache_bytes.saturating_add(size);
    }
}

pub(crate) fn estimate_reclaimable_gc(paths: &CachePaths) -> StorageGcEstimate {
    let mut est = StorageGcEstimate::default();

    // 1. Orphan pool objects (.dawnland/pools/objects)
    estimate_pool_orphans(paths, &mut est);

    // 2. Shared assets & libraries
    estimate_shared_assets_and_libs(paths, &mut est);

    // 3. Mod cache (.minecraft/.mod_cache) — only unreferenced icons (mirrors prune_unreferenced)
    est.mod_cache_bytes = ModParser::estimate_unreferenced_icon_bytes(&paths.minecraft_base).unwrap_or(0);

    // 4. Version cache under .dawnland/cache (exclude screenshot_thumbs and active inheritsFrom targets)
    estimate_version_cache_orphans(paths, &mut est);

    est
}

fn estimate_unreferenced_libraries(
    root: &Path,
    current: &Path,
    refs: &SharedAssetReferences,
    bytes: &mut u64,
) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            estimate_unreferenced_libraries(root, &path, refs, bytes);
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_norm = normalize_rel_path(&rel.to_string_lossy());
        let name = entry.file_name().to_string_lossy().to_string();
        let is_temp = name.ends_with(".tmp") || name.ends_with(".part");
        if is_temp
            || (!refs.library_relpaths.contains(&rel_norm)
                && !is_protected_fml_processor_lib(&rel_norm, &refs.mc_versions))
        {
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                *bytes = bytes.saturating_add(meta.len());
            }
        }
    }
}

/// Run an immediate user-initiated cache GC pass across Tier 1 (and Tier 2 if opted in).
#[tauri::command]
pub async fn clean_unreferenced_cache(app: AppHandle) -> Result<CacheGcReport, String> {
    register_app_handle(&app);
    let _guard = GC_LOCK.lock().await;
    let settings = load_launcher_settings_strict().await?;
    let paths = CachePaths::current();
    let report = run_gc_with_barriers(Some(&app), &paths, GcMode::Manual, &settings).await;

    if report.skipped_reason.is_none() {
        GC_DEFERRED.store(false, Ordering::SeqCst);
        let _ = app.emit("cache-gc-completed", &report);
    }

    Ok(report)
}

fn has_verified_runtime_state(app: Option<&AppHandle>) -> bool {
    app.is_some_and(|handle| {
        handle.try_state::<crate::core::task::TaskManager>().is_some()
            && handle
                .try_state::<crate::core::launcher::RunningInstances>()
                .is_some()
    })
}

async fn check_runtime_barriers(app: Option<&AppHandle>) -> Option<String> {
    if let Some(handle) = app {
        if let Some(tm) = handle.try_state::<crate::core::task::TaskManager>() {
            if tm.has_active_tasks().await {
                tracing::debug!("Cache GC blocked: TaskManager has active or starting tasks");
                return Some("active_task".to_string());
            }
        }
        if let Some(running) = handle.try_state::<crate::core::launcher::RunningInstances>() {
            if running.has_running_instances().await {
                tracing::debug!("Cache GC blocked: RunningInstances reports active game process");
                return Some("active_task".to_string());
            }
        }
    }

    if crate::downloader::download::has_active_downloads() {
        tracing::debug!("Cache GC blocked: active downloads or pool download locks in flight");
        return Some("active_task".to_string());
    }

    if crate::core::drop_install::has_busy_instance_locks() {
        tracing::debug!("Cache GC blocked: per-instance operation lock is held");
        return Some("active_task".to_string());
    }

    None
}

async fn check_non_gate_barriers(app: Option<&AppHandle>, paths: &CachePaths) -> Option<String> {
    if let Some(reason) = check_runtime_barriers(app).await {
        return Some(reason);
    }

    if has_verified_runtime_state(app) {
        return None;
    }

    let paths_clone = paths.clone();
    let busy_detail =
        tokio::task::spawn_blocking(move || find_busy_instance_config(&paths_clone))
            .await
            .unwrap_or_else(|_| Some("spawn_blocking join error".to_string()));

    if let Some(detail) = busy_detail {
        tracing::debug!("Cache GC blocked by on-disk instance config: {}", detail);
        Some("active_task".to_string())
    } else {
        None
    }
}

async fn is_any_barrier_active(app: Option<&AppHandle>, paths: &CachePaths) -> Option<String> {
    {
        let state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
        if state.active_ops > 0 || state.gc_running {
            tracing::debug!(
                "Cache GC barrier active in GATE_STATE (active_ops={}, gc_running={})",
                state.active_ops,
                state.gc_running
            );
            return Some("active_task".to_string());
        }
    }
    check_non_gate_barriers(app, paths).await
}

async fn try_enter_gc_sweep(
    app: Option<&AppHandle>,
    paths: &CachePaths,
) -> Result<GcSweepGuard, String> {
    if let Some(handle) = app {
        register_app_handle(handle);
    }

    if let Some(reason) = check_non_gate_barriers(app, paths).await {
        return Err(reason);
    }

    let guard = {
        let mut state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
        if state.active_ops > 0 || state.gc_running {
            tracing::debug!(
                "Cache GC sweep entry blocked by GATE_STATE (active_ops={}, gc_running={})",
                state.active_ops,
                state.gc_running
            );
            return Err("active_task".to_string());
        }
        if crate::downloader::download::has_active_downloads() {
            tracing::debug!("Cache GC sweep entry blocked by active downloads");
            return Err("active_task".to_string());
        }
        if crate::core::drop_install::has_busy_instance_locks() {
            tracing::debug!("Cache GC sweep entry blocked by busy instance lock");
            return Err("active_task".to_string());
        }
        state.gc_running = true;
        let _ = GC_RUNNING_TX.send(true);
        GcSweepGuard
    };

    // Re-check tasks, running games, and (when runtime managers are unavailable) on-disk
    // instance statuses while `gc_running` blocks new work.
    if let Some(reason) = check_non_gate_barriers(app, paths).await {
        drop(guard);
        return Err(reason);
    }

    if has_verified_runtime_state(app) {
        let paths_clone = paths.clone();
        if let Ok(Some(stale_detail)) =
            tokio::task::spawn_blocking(move || find_busy_instance_config(&paths_clone)).await
        {
            tracing::warn!(
                "Proceeding with cache GC while runtime barriers are idle; ignoring stale/unreadable instance config ({})",
                stale_detail
            );
        }
    }

    Ok(guard)
}

fn find_busy_instance_config(paths: &CachePaths) -> Option<String> {
    for (root_label, root) in [
        ("versions", paths.versions_dir()),
        ("cache", paths.version_cache_dir()),
    ] {
        if !is_real_dir_path(&root) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&root) else {
            return Some(format!("{}: unreadable directory", root_label));
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return Some(format!("{}: unreadable directory entry", root_label));
            };
            let Ok(ft) = entry.file_type() else {
                return Some(format!("{}: unreadable entry file type", root_label));
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            let dir = entry.path();
            let dir_name = entry.file_name().to_string_lossy().to_string();
            let config_path = dir.join("dlml.json");
            if !is_real_file_path(&config_path) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&config_path) else {
                return Some(format!("{}/{}: unreadable dlml.json", root_label, dir_name));
            };
            let Ok(config) = serde_json::from_str::<InstanceConfig>(&content) else {
                return Some(format!("{}/{}: unparseable dlml.json", root_label, dir_name));
            };
            let status = config.effective_status();
            if status.is_busy() || status.is_running() {
                return Some(format!("{}/{}: status={:?}", root_label, dir_name, status));
            }
        }
    }
    None
}

fn has_busy_instance_configs(paths: &CachePaths) -> bool {
    find_busy_instance_config(paths).is_some()
}

async fn run_gc_with_barriers(
    app: Option<&AppHandle>,
    paths: &CachePaths,
    mode: GcMode,
    settings: &LauncherSettings,
) -> CacheGcReport {
    let sweep_guard = match try_enter_gc_sweep(app, paths).await {
        Ok(guard) => guard,
        Err(reason) => {
            return CacheGcReport {
                skipped_reason: Some(reason),
                ..Default::default()
            };
        }
    };

    let trust_runtime_barriers = has_verified_runtime_state(app);
    let paths_clone = paths.clone();
    let settings_clone = settings.clone();
    let report = match tokio::task::spawn_blocking(move || {
        execute_gc_blocking_at_with_options(
            &paths_clone,
            mode,
            &settings_clone,
            now_epoch_secs(),
            trust_runtime_barriers,
        )
    })
    .await
    {
        Ok(report) => report,
        Err(err) => {
            tracing::error!("Cache GC blocking task panicked or cancelled: {}", err);
            CacheGcReport {
                skipped_reason: Some("internal_error".to_string()),
                ..Default::default()
            }
        }
    };

    drop(sweep_guard);
    report
}

pub(crate) fn execute_gc_blocking(
    paths: &CachePaths,
    mode: GcMode,
    settings: &LauncherSettings,
) -> CacheGcReport {
    execute_gc_blocking_at(paths, mode, settings, now_epoch_secs())
}

fn execute_gc_blocking_at(
    paths: &CachePaths,
    mode: GcMode,
    settings: &LauncherSettings,
    now_secs: u64,
) -> CacheGcReport {
    execute_gc_blocking_at_with_options(paths, mode, settings, now_secs, false)
}

fn execute_gc_blocking_at_with_options(
    paths: &CachePaths,
    mode: GcMode,
    settings: &LauncherSettings,
    now_secs: u64,
    trust_runtime_barriers: bool,
) -> CacheGcReport {
    let mut report = CacheGcReport::default();

    let gate_blocked = {
        let state = GATE_STATE.lock().unwrap_or_else(|p| p.into_inner());
        !state.gc_running && state.active_ops > 0
    };
    let config_blocked = !trust_runtime_barriers && has_busy_instance_configs(paths);
    if gate_blocked
        || crate::downloader::download::has_active_downloads()
        || crate::core::drop_install::has_busy_instance_locks()
        || config_blocked
    {
        report.skipped_reason = Some("active_task".to_string());
        return report;
    }

    let retention_secs = match mode {
        GcMode::Auto => settings.cache_retention_policy.retention_secs(),
        GcMode::Manual => CacheRetentionPolicy::Immediate.retention_secs(),
    };
    let tmp_grace_secs = match mode {
        GcMode::Auto => retention_secs.max(TMP_ORPHAN_GRACE_SECS),
        GcMode::Manual => 0,
    };

    let mut retention = RetentionState::load(paths);

    // Tier 1A: Global CAS pool (.dawnland/pools/objects)
    match clean_pools_objects(paths, retention_secs, tmp_grace_secs, now_secs, &mut retention) {
        Ok((freed, objects, tmps)) => {
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.removed_pool_objects = objects;
            report.removed_tmp_files = tmps;
        }
        Err(err) => {
            tracing::warn!("Tier 1A pool GC aborted safely: {}", err);
        }
    }

    // Tier 1B: Mod parser SQLite + icon PNG cache (.minecraft/.mod_cache)
    match ModParser::prune_unreferenced(&paths.minecraft_base, retention_secs) {
        Ok(stats) => {
            report.freed_bytes = report.freed_bytes.saturating_add(stats.freed_bytes);
            report.removed_mod_cache_entries = stats.removed_entries;
            report.removed_mod_icons = stats.removed_icons;
        }
        Err(err) => {
            tracing::warn!("Tier 1B mod cache GC aborted safely: {}", err);
        }
    }

    // Tier 1C: Vanilla version cache & staging (.dawnland/cache)
    match clean_dawnland_cache_smart(
        paths,
        retention_secs,
        mode == GcMode::Manual,
        now_secs,
        &mut retention,
        trust_runtime_barriers,
    ) {
        Ok((freed, removed)) => {
            report.freed_bytes = report.freed_bytes.saturating_add(freed);
            report.removed_version_caches = removed;
        }
        Err(err) => {
            tracing::warn!("Tier 1C version cache GC aborted safely: {}", err);
        }
    }

    // Tier 2 (Opt-in, default OFF): Shared Vanilla/Loader assets & libraries
    if settings.auto_clean_shared_assets {
        match clean_shared_minecraft_assets(
            paths,
            retention_secs,
            tmp_grace_secs,
            now_secs,
            &mut retention,
        ) {
            Ok((freed, assets, libraries)) => {
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
                report.removed_assets = assets;
                report.removed_libraries = libraries;
            }
            Err(err) => {
                tracing::warn!("Tier 2 shared assets/libraries GC aborted safely: {}", err);
            }
        }
    }

    retention.save(paths);

    if report.freed_bytes > 0 {
        tracing::info!(
            "Cache GC finished ({:?}): freed {} bytes (pools={}, tmp={}, mod_db={}, icons={}, ver_cache={}, assets={}, libs={})",
            mode,
            report.freed_bytes,
            report.removed_pool_objects,
            report.removed_tmp_files,
            report.removed_mod_cache_entries,
            report.removed_mod_icons,
            report.removed_version_caches,
            report.removed_assets,
            report.removed_libraries
        );
    }

    report
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn metadata_mtime_secs(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file_age_secs(metadata: &std::fs::Metadata, now_secs: u64) -> u64 {
    now_secs.saturating_sub(metadata_mtime_secs(metadata))
}

fn is_within_retention(metadata: &std::fs::Metadata, now_secs: u64, retention_secs: u64) -> bool {
    retention_secs > 0 && file_age_secs(metadata, now_secs) < retention_secs
}

fn is_real_dir_path(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
}

fn is_real_file_path(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
}

/// Persistent unreferenced timestamps (`key -> epoch_secs` when entry first became unreferenced).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RetentionState {
    #[serde(default)]
    entries: BTreeMap<String, u64>,
    #[serde(skip)]
    dirty: bool,
}

impl RetentionState {
    fn load(paths: &CachePaths) -> Self {
        let path = paths.retention_state_path();
        if !is_real_file_path(&path) {
            return Self::default();
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&content).unwrap_or_default()
    }

    fn save(&self, paths: &CachePaths) {
        if !self.dirty {
            return;
        }
        let path = paths.retention_state_path();
        if self.entries.is_empty() && !is_real_file_path(&path) {
            return;
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(content) = serde_json::to_string_pretty(self) else {
            return;
        };
        let tmp_path = path.with_extension("json.tmp");
        if std::fs::write(&tmp_path, content).is_ok() {
            #[cfg(windows)]
            {
                let _ = std::fs::remove_file(&path);
            }
            if std::fs::rename(&tmp_path, &path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
    }

    fn clear(&mut self, key: &str) {
        if self.entries.remove(key).is_some() {
            self.dirty = true;
        }
    }

    fn prune_missing_in_prefixes(&mut self, prefixes: &[&str], present_keys: &HashSet<String>) {
        let before = self.entries.len();
        self.entries.retain(|k, _| {
            let in_scope = prefixes.iter().any(|p| k.starts_with(p));
            !in_scope || present_keys.contains(k)
        });
        if self.entries.len() != before {
            self.dirty = true;
        }
    }

    /// Evaluate whether an unreferenced cache item should be deleted now.
    /// When `retention_secs > 0`, newly unreferenced items record `now_secs` so their grace
    /// period starts when references vanish rather than backdating from old file mtime.
    /// If the file on disk was refreshed after `since`, the timer advances to that mtime.
    fn should_delete(
        &mut self,
        key: &str,
        disk_mtime_secs: u64,
        now_secs: u64,
        retention_secs: u64,
    ) -> bool {
        if retention_secs == 0 {
            return true;
        }
        let clamped_disk = disk_mtime_secs.min(now_secs);
        match self.entries.get(key).copied() {
            None => {
                self.entries.insert(key.to_string(), now_secs);
                self.dirty = true;
                false
            }
            Some(since) => {
                let effective_since = if clamped_disk > since {
                    self.entries.insert(key.to_string(), clamped_disk);
                    self.dirty = true;
                    clamped_disk
                } else {
                    since
                };
                now_secs.saturating_sub(effective_since) >= retention_secs
            }
        }
    }
}

fn is_safe_relative_path(rel: &str) -> bool {
    let p = Path::new(rel);
    if p.is_absolute() {
        return false;
    }
    p.components().all(|c| !matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
}

fn append_disable_suffix(path: &Path) -> Option<PathBuf> {
    path.file_name().map(|name| {
        let mut os = name.to_os_string();
        os.push(".disable");
        path.with_file_name(os)
    })
}

/// Barrier 3 for Tier 1A: inspect every instance's `assets.json` and confirm the file exists
/// (enabled or `.disable`) on disk before treating its SHA-1 as referenced.
fn collect_live_pool_hashes(versions_dir: &Path) -> Result<HashSet<String>, String> {
    let mut live_hashes = HashSet::new();
    if !versions_dir.exists() {
        return Ok(live_hashes);
    }

    let entries = std::fs::read_dir(versions_dir)
        .map_err(|e| format!("Failed to read versions directory: {}", e))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read version entry: {}", e))?;
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let instance_dir = entry.path();
        let assets_path = instance_dir.join("assets.json");
        if !assets_path.exists() {
            continue;
        }
        let content = std::fs::read_to_string(&assets_path)
            .map_err(|e| format!("Failed to read {}: {}", assets_path.display(), e))?;
        if content.trim().is_empty() {
            continue;
        }
        let manifest: AssetManifest = serde_json::from_str(&content)
            .map_err(|e| format!("Failed to parse {}: {}", assets_path.display(), e))?;

        for (rel_path, record) in manifest.assets {
            let Some(sha1) = record.hash_sha1.as_deref() else {
                continue;
            };
            let hash_lower = sha1.trim().to_ascii_lowercase();
            if hash_lower.is_empty() || !is_safe_relative_path(&rel_path) {
                continue;
            }
            let disk_path = instance_dir.join(&rel_path);
            let exists_enabled = disk_path.exists();
            let exists_disabled = append_disable_suffix(&disk_path).is_some_and(|p| p.exists());
            if exists_enabled || exists_disabled {
                live_hashes.insert(hash_lower);
            }
        }
    }

    Ok(live_hashes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FileIdentity {
    pub volume_id: u64,
    pub file_id: u64,
    pub nlink: u64,
    pub size: u64,
}

#[cfg(windows)]
pub(crate) fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: [u32; 2],
        ft_last_access_time: [u32; 2],
        ft_last_write_time: [u32; 2],
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    extern "system" {
        fn GetFileInformationByHandle(
            h_file: *mut std::ffi::c_void,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x0000_0007)
        .open(path)?;
    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::uninit();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(FileIdentity {
        volume_id: u64::from(info.dw_volume_serial_number),
        file_id: (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low),
        nlink: u64::from(info.n_number_of_links),
        size: (u64::from(info.n_file_size_high) << 32) | u64::from(info.n_file_size_low),
    })
}

#[cfg(windows)]
fn file_hardlink_count(path: &Path) -> std::io::Result<u64> {
    file_identity(path).map(|id| id.nlink)
}

#[cfg(unix)]
pub(crate) fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    Ok(FileIdentity {
        volume_id: meta.dev(),
        file_id: meta.ino(),
        nlink: meta.nlink(),
        size: meta.len(),
    })
}

#[cfg(unix)]
fn file_hardlink_count(path: &Path) -> std::io::Result<u64> {
    file_identity(path).map(|id| id.nlink)
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok(FileIdentity {
        volume_id: 0,
        file_id: 0,
        nlink: 1,
        size: meta.len(),
    })
}

#[cfg(not(any(windows, unix)))]
fn file_hardlink_count(_path: &Path) -> std::io::Result<u64> {
    Ok(2)
}

fn clean_pools_objects(
    paths: &CachePaths,
    retention_secs: u64,
    tmp_grace_secs: u64,
    now_secs: u64,
    retention: &mut RetentionState,
) -> Result<(u64, u64, u64), String> {
    let objects_dir = paths.pools_objects_dir();
    if !is_real_dir_path(&objects_dir) {
        return Ok((0, 0, 0));
    }

    let versions_dir = paths.versions_dir();
    let live_hashes = collect_live_pool_hashes(&versions_dir)?;

    let mut freed_bytes = 0u64;
    let mut removed_objects = 0u64;
    let mut removed_tmps = 0u64;
    let mut seen_keys: HashSet<String> = HashSet::new();

    let top_entries = std::fs::read_dir(&objects_dir)
        .map_err(|e| format!("Failed to read pools/objects: {}", e))?;

    for top_entry in top_entries.flatten() {
        let Ok(top_ft) = top_entry.file_type() else {
            continue;
        };
        if top_ft.is_symlink() {
            continue;
        }
        let top_path = top_entry.path();
        if top_ft.is_file() {
            let name = top_entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".tmp") || name.ends_with(".part") {
                if let Ok(meta) = std::fs::symlink_metadata(&top_path) {
                    if !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                        && !is_within_retention(&meta, now_secs, tmp_grace_secs)
                    {
                        let len = meta.len();
                        if std::fs::remove_file(&top_path).is_ok() {
                            freed_bytes = freed_bytes.saturating_add(len);
                            removed_tmps += 1;
                        }
                    }
                }
            }
            continue;
        }

        if !top_ft.is_dir() {
            continue;
        }

        if let Ok(files) = std::fs::read_dir(&top_path) {
            for file_entry in files.flatten() {
                let Ok(file_ft) = file_entry.file_type() else {
                    continue;
                };
                if file_ft.is_symlink() || !file_ft.is_file() {
                    continue;
                }
                let file_path = file_entry.path();
                let Ok(metadata) = std::fs::symlink_metadata(&file_path) else {
                    continue;
                };
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                    continue;
                }

                let file_name = file_entry.file_name().to_string_lossy().to_string();
                let is_temp = file_name.ends_with(".tmp") || file_name.ends_with(".part");
                let base_hash = file_name
                    .trim_end_matches(".part")
                    .trim_end_matches(".tmp")
                    .to_ascii_lowercase();
                let retention_key = format!("pool:{}", base_hash);

                if !is_temp {
                    seen_keys.insert(retention_key.clone());
                    if live_hashes.contains(&base_hash) {
                        retention.clear(&retention_key);
                        continue;
                    }
                }

                // Barrier 2: Non-blocking per-hash download lock prevents racing an active download.
                let Some(_dl_guard) =
                    crate::downloader::download::try_lock_download_for_gc(&base_hash)
                else {
                    continue;
                };

                if is_temp {
                    if is_within_retention(&metadata, now_secs, tmp_grace_secs) {
                        continue;
                    }
                    let len = metadata.len();
                    if std::fs::remove_file(&file_path).is_ok() {
                        freed_bytes = freed_bytes.saturating_add(len);
                        removed_tmps += 1;
                    }
                    continue;
                }

                // Re-verify live references under the hash lock to eliminate TOCTOU windows.
                if let Ok(rechecked) = collect_live_pool_hashes(&versions_dir) {
                    if rechecked.contains(&base_hash) {
                        retention.clear(&retention_key);
                        continue;
                    }
                } else {
                    continue;
                }

                // Barrier 4: Protect any file with hardlink count > 1 (or unreadable link count).
                match file_hardlink_count(&file_path) {
                    Ok(nlink) if nlink <= 1 => {}
                    _ => {
                        retention.clear(&retention_key);
                        continue;
                    }
                }

                let disk_mtime = metadata_mtime_secs(&metadata);
                if !retention.should_delete(&retention_key, disk_mtime, now_secs, retention_secs) {
                    continue;
                }

                let len = metadata.len();
                if std::fs::remove_file(&file_path).is_ok() {
                    retention.clear(&retention_key);
                    freed_bytes = freed_bytes.saturating_add(len);
                    removed_objects += 1;
                }
            }
        }

        // Remove prefix directory if completely empty.
        let _ = std::fs::remove_dir(&top_path);
    }

    retention.prune_missing_in_prefixes(&["pool:"], &seen_keys);
    Ok((freed_bytes, removed_objects, removed_tmps))
}

#[derive(Default)]
struct VersionCacheReferences {
    inherits_targets: HashSet<String>,
    mc_versions: HashSet<String>,
}

fn is_valid_single_component(id: &str) -> bool {
    let mut components = Path::new(id).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
        && !id.contains('/')
        && !id.contains('\\')
}

async fn is_real_non_empty_file_async(path: &Path) -> bool {
    let Ok(meta) = tokio::fs::symlink_metadata(path).await else {
        return false;
    };
    !meta.file_type().is_symlink() && meta.file_type().is_file() && meta.len() > 0
}

/// Checks whether a shared dependency cache directory holds valid core version artifacts.
pub(crate) async fn is_dependency_cache_complete(dir: &Path, version_id: &str) -> bool {
    if !is_valid_single_component(version_id) {
        return false;
    }
    let Ok(dir_meta) = tokio::fs::symlink_metadata(dir).await else {
        return false;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return false;
    }

    let json_path = dir.join(format!("{}.json", version_id));
    if !is_real_non_empty_file_async(&json_path).await {
        return false;
    }
    let Ok(content) = tokio::fs::read_to_string(&json_path).await else {
        return false;
    };
    let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&content) else {
        return false;
    };

    // Inherited loader dependency caches rely on a base version jar and do not ship their own jar.
    if json_val
        .get("inheritsFrom")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }

    let jar_path = dir.join(format!("{}.jar", version_id));
    is_real_non_empty_file_async(&jar_path).await
}

/// Collects all inherited cache target IDs referenced by installed instances; returns None on scan error to fail closed.
pub(crate) fn collect_inherited_cache_targets_in_dirs(
    versions_dir: &Path,
    cache_dir: &Path,
) -> Option<HashSet<String>> {
    match collect_version_cache_references_in_dirs(versions_dir, cache_dir) {
        Ok(refs) => Some(refs.inherits_targets),
        Err(err) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::cache",
                "Failed to scan version cache references (failing closed): {}",
                crate::logger::redact::redact_user_paths(&err)
            );
            None
        }
    }
}

/// Returns whether `target_id` is referenced via `inheritsFrom` by any installed instance (fails closed on scan error).
pub(crate) fn is_version_cache_referenced_in_dirs(
    versions_dir: &Path,
    cache_dir: &Path,
    target_id: &str,
) -> bool {
    collect_inherited_cache_targets_in_dirs(versions_dir, cache_dir)
        .is_none_or(|targets| targets.contains(target_id))
}

#[derive(Debug, Clone)]
pub(crate) struct DependencyCachePreState {
    versions_dir: PathBuf,
    cache_dir: PathBuf,
    was_referenced: bool,
}

async fn is_version_cache_referenced_async(
    versions_dir: PathBuf,
    cache_dir: PathBuf,
    target_id: String,
) -> bool {
    tokio::task::spawn_blocking(move || {
        is_version_cache_referenced_in_dirs(&versions_dir, &cache_dir, &target_id)
    })
    .await
    .unwrap_or(true)
}

async fn reset_dependency_dlml_ready(target_dir: &Path) {
    let dlml_path = target_dir.join("dlml.json");
    if tokio::fs::symlink_metadata(&dlml_path)
        .await
        .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
    {
        let _ = crate::core::launcher::update_instance_config(target_dir, |c| {
            c.set_status(crate::core::launcher::InstanceStatus::Ready);
        })
        .await;
    }
}

/// Captures inheritance references for a dependency cache before installation.
pub(crate) async fn capture_dependency_cache_pre_state(
    versions_dir: PathBuf,
    cache_dir: PathBuf,
    target_id: &str,
) -> DependencyCachePreState {
    let was_referenced = is_version_cache_referenced_async(
        versions_dir.clone(),
        cache_dir.clone(),
        target_id.to_string(),
    )
    .await;

    DependencyCachePreState {
        versions_dir,
        cache_dir,
        was_referenced,
    }
}

/// Cleans up a failed dependency install only when unreferenced or incomplete; preserves complete referenced caches.
pub(crate) async fn cleanup_failed_dependency_cache(
    pre_state: &DependencyCachePreState,
    target_dir: &Path,
    target_id: &str,
) {
    let currently_complete = is_dependency_cache_complete(target_dir, target_id).await;
    let currently_referenced = is_version_cache_referenced_async(
        pre_state.versions_dir.clone(),
        pre_state.cache_dir.clone(),
        target_id.to_string(),
    )
    .await;

    let is_referenced = pre_state.was_referenced || currently_referenced;
    let should_remove = !is_referenced || !currently_complete;

    if !should_remove {
        tracing::info!(
            target: "dawnland_launcher_lib::cache",
            "Preserving complete referenced dependency cache {} and resetting status to Ready",
            crate::logger::redact::redact_user_paths(&target_dir.display().to_string())
        );
        reset_dependency_dlml_ready(target_dir).await;
        return;
    }

    match tokio::fs::remove_dir_all(target_dir).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::cache",
                "Failed to remove incomplete dependency cache {}: {}",
                crate::logger::redact::redact_user_paths(&target_dir.display().to_string()),
                err
            );
            crate::core::launcher::mark_instance_install_failed(target_dir).await;
        }
    }
}

fn collect_version_cache_references(paths: &CachePaths) -> Result<VersionCacheReferences, String> {
    collect_version_cache_references_in_dirs(&paths.versions_dir(), &paths.version_cache_dir())
}

fn collect_version_cache_references_in_dirs(
    versions_dir: &Path,
    cache_dir: &Path,
) -> Result<VersionCacheReferences, String> {
    let mut refs = VersionCacheReferences::default();
    if !versions_dir.exists() {
        return Ok(refs);
    }

    let entries = std::fs::read_dir(versions_dir)
        .map_err(|e| format!("Failed to read versions directory: {}", e))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read version dir entry: {}", e))?;
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let inst_dir = entry.path();
        let inst_id = entry.file_name().to_string_lossy().to_string();

        let dlml_path = inst_dir.join("dlml.json");
        if is_real_file_path(&dlml_path) {
            if let Ok(content) = std::fs::read_to_string(&dlml_path) {
                if let Ok(cfg) = serde_json::from_str::<InstanceConfig>(&content) {
                    if let Some(mc_ver) = cfg.mc_version {
                        if !mc_ver.is_empty() {
                            refs.mc_versions.insert(mc_ver);
                        }
                    }
                }
            }
        }

        // Trace inheritance chains up to MAX_INHERITANCE_DEPTH so runtime parents survive GC.
        let mut cursor_id = Some(inst_id);
        let mut visited = HashSet::new();
        for _ in 0..MAX_INHERITANCE_DEPTH {
            let Some(current_id) = cursor_id.take() else {
                break;
            };
            if !visited.insert(current_id.clone()) {
                break;
            }
            let Some(json_val) =
                read_version_json_for_chain_in_dirs(versions_dir, cache_dir, &current_id)?
            else {
                continue;
            };
            if let Some(cv) = json_val.get("clientVersion").and_then(|v| v.as_str()) {
                if !cv.is_empty() {
                    refs.mc_versions.insert(cv.to_string());
                }
            }
            if let Some(parent_id) = json_val.get("inheritsFrom").and_then(|v| v.as_str()) {
                if !parent_id.is_empty() {
                    refs.inherits_targets.insert(parent_id.to_string());
                    refs.mc_versions.insert(parent_id.to_string());
                    cursor_id = Some(parent_id.to_string());
                }
            }
        }
    }

    Ok(refs)
}

fn read_version_json_for_chain(
    paths: &CachePaths,
    version_id: &str,
) -> Result<Option<serde_json::Value>, String> {
    read_version_json_for_chain_in_dirs(&paths.versions_dir(), &paths.version_cache_dir(), version_id)
}

fn read_version_json_for_chain_in_dirs(
    versions_dir: &Path,
    cache_dir: &Path,
    version_id: &str,
) -> Result<Option<serde_json::Value>, String> {
    if !is_valid_single_component(version_id) {
        return Ok(None);
    }
    let candidates = [
        versions_dir.join(version_id).join(format!("{}.json", version_id)),
        cache_dir.join(version_id).join(format!("{}.json", version_id)),
        versions_dir
            .join(version_id)
            .join(format!("{}.json.bak", version_id)),
    ];
    for candidate in candidates {
        if is_real_file_path(&candidate) {
            let content = std::fs::read_to_string(&candidate)
                .map_err(|e| format!("Failed to read {}: {}", candidate.display(), e))?;
            let val: serde_json::Value = serde_json::from_str(&content)
                .map_err(|e| format!("Failed to parse {}: {}", candidate.display(), e))?;
            return Ok(Some(val));
        }
    }
    Ok(None)
}

/// Returns the newest modification timestamp (epoch seconds) across all regular files inside `path`
/// without following symlinks, falling back to `path`'s own mtime only if no regular files exist.
fn newest_content_mtime_secs_no_symlinks(path: &Path) -> Option<u64> {
    fn visit(p: &Path, best: &mut Option<u64>) {
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            return;
        }
        if ft.is_file() {
            let secs = metadata_mtime_secs(&meta);
            *best = Some(best.map_or(secs, |cur| cur.max(secs)));
            return;
        }
        if ft.is_dir() {
            if let Ok(entries) = std::fs::read_dir(p) {
                for entry in entries.flatten() {
                    visit(&entry.path(), best);
                }
            }
        }
    }

    let meta = std::fs::symlink_metadata(path).ok()?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return None;
    }
    if ft.is_file() {
        return Some(metadata_mtime_secs(&meta));
    }
    if !ft.is_dir() {
        return None;
    }
    let mut best_file_ts = None;
    visit(path, &mut best_file_ts);
    best_file_ts.or_else(|| Some(metadata_mtime_secs(&meta)))
}

/// Recursively deletes regular files and directories without following symlinks.
/// Returns `(freed_bytes, fully_removed)`. Any symlink stops recursion for that entry.
fn safe_remove_dir_all_no_symlinks(path: &Path) -> (u64, bool) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return (0, false);
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        return (0, false);
    }
    if ft.is_file() {
        let len = meta.len();
        return if std::fs::remove_file(path).is_ok() {
            (len, true)
        } else {
            (0, false)
        };
    }
    if !ft.is_dir() {
        return (0, false);
    }

    let Ok(entries) = std::fs::read_dir(path) else {
        return (0, false);
    };
    let mut freed = 0u64;
    let mut all_children_removed = true;
    for entry in entries.flatten() {
        let (child_freed, child_removed) = safe_remove_dir_all_no_symlinks(&entry.path());
        freed = freed.saturating_add(child_freed);
        if !child_removed {
            all_children_removed = false;
        }
    }
    let dir_removed = if all_children_removed {
        std::fs::remove_dir(path).is_ok()
    } else {
        false
    };
    (freed, dir_removed)
}

fn clean_dawnland_cache_smart(
    paths: &CachePaths,
    retention_secs: u64,
    force_manual_ttl: bool,
    now_secs: u64,
    retention: &mut RetentionState,
    ignore_stale_status: bool,
) -> Result<(u64, u64), String> {
    let cache_dir = paths.version_cache_dir();
    if !is_real_dir_path(&cache_dir) {
        return Ok((0, 0));
    }

    let refs = collect_version_cache_references(paths)?;
    let mut freed_bytes = 0u64;
    let mut removed_count = 0u64;
    let mut seen_keys: HashSet<String> = HashSet::new();

    let entries = std::fs::read_dir(&cache_dir)
        .map_err(|e| format!("Failed to read dawnland cache dir: {}", e))?;

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
            continue;
        }
        let entry_path = entry.path();
        let entry_name = entry.file_name().to_string_lossy().to_string();
        let retention_key = format!("ver_cache:{}", entry_name);
        seen_keys.insert(retention_key.clone());

        if refs.inherits_targets.contains(&entry_name) {
            retention.clear(&retention_key);
            continue;
        }

        if !ignore_stale_status && ft.is_dir() {
            let dlml_path = entry_path.join("dlml.json");
            if is_real_file_path(&dlml_path) {
                if let Ok(content) = std::fs::read_to_string(&dlml_path) {
                    if let Ok(cfg) = serde_json::from_str::<InstanceConfig>(&content) {
                        let status = cfg.effective_status();
                        if status.is_busy() || status.is_running() {
                            retention.clear(&retention_key);
                            continue;
                        }
                    }
                }
            }
        }

        let Some(content_mtime_secs) = newest_content_mtime_secs_no_symlinks(&entry_path) else {
            continue;
        };

        if refs.mc_versions.contains(&entry_name) {
            // Active flattened speed-caches remain referenced until deleted/expired past 15d TTL.
            retention.clear(&retention_key);
            if !force_manual_ttl {
                let required_age = retention_secs.max(VERSION_CACHE_TTL_SECS);
                if now_secs.saturating_sub(content_mtime_secs) < required_age {
                    continue;
                }
            }
        } else if !force_manual_ttl
            && !retention.should_delete(&retention_key, content_mtime_secs, now_secs, retention_secs)
        {
            continue;
        }

        let (entry_freed, removed_ok) = if ft.is_dir() {
            safe_remove_dir_all_no_symlinks(&entry_path)
        } else if let Ok(meta) = std::fs::symlink_metadata(&entry_path) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                (0, false)
            } else {
                let len = meta.len();
                if std::fs::remove_file(&entry_path).is_ok() {
                    (len, true)
                } else {
                    (0, false)
                }
            }
        } else {
            (0, false)
        };
        freed_bytes = freed_bytes.saturating_add(entry_freed);
        if removed_ok {
            retention.clear(&retention_key);
            removed_count += 1;
        }
    }

    retention.prune_missing_in_prefixes(&["ver_cache:"], &seen_keys);
    Ok((freed_bytes, removed_count))
}

#[derive(Default)]
struct SharedAssetReferences {
    asset_index_ids: HashSet<String>,
    asset_hashes: HashSet<String>,
    log_configs: HashSet<String>,
    library_relpaths: HashSet<String>,
    mc_versions: HashSet<String>,
}

fn normalize_rel_path(rel: &str) -> String {
    let slash = rel.replace('\\', "/");
    let trimmed = slash.trim_start_matches('/');
    #[cfg(windows)]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

fn resolve_maven_path_extended(name: &str) -> Option<String> {
    if let Some(at_idx) = name.find('@') {
        let base = &name[..at_idx];
        let ext = &name[at_idx + 1..];
        let std_path = maven_name_to_path(base)?;
        return Some(format!("{}.{}", std_path.trim_end_matches(".jar"), ext));
    }
    maven_name_to_path(name)
}

fn extract_library_paths_from_arg_str(raw: &str, out: &mut HashSet<String>) {
    const MARKER: &str = "${library_directory}";
    for chunk in raw.split("${classpath_separator}") {
        for token in chunk.split(|c: char| {
            matches!(c, ';' | ':' | ',' | '"' | '\'') || c.is_whitespace()
        }) {
            let mut cursor = token;
            while let Some(pos) = cursor.find(MARKER) {
                let after = &cursor[pos + MARKER.len()..];
                let rel_clean = after.trim_start_matches(['/', '\\']);
                if !rel_clean.is_empty() && !rel_clean.contains('$') {
                    out.insert(normalize_rel_path(rel_clean));
                }
                cursor = after;
            }
        }
    }
}

fn collect_arg_library_paths(args_val: Option<&serde_json::Value>, out: &mut HashSet<String>) {
    let Some(items) = args_val.and_then(|v| v.as_array()) else {
        return;
    };
    for item in items {
        if let Some(s) = item.as_str() {
            extract_library_paths_from_arg_str(s, out);
        } else if let Some(val) = item.get("value") {
            if let Some(s) = val.as_str() {
                extract_library_paths_from_arg_str(s, out);
            } else if let Some(arr) = val.as_array() {
                for sub in arr {
                    if let Some(s) = sub.as_str() {
                        extract_library_paths_from_arg_str(s, out);
                    }
                }
            }
        }
    }
}

fn collect_library_entries(lib: &Library, os: &str, arch: &str, out: &mut HashSet<String>) {
    if !should_use_library(lib, os, arch) {
        return;
    }

    if let Some(downloads) = &lib.downloads {
        if let Some(artifact) = &downloads.artifact {
            if let Some(path) = &artifact.path {
                out.insert(normalize_rel_path(path));
            }
        }
        if let Some(classifiers) = &downloads.classifiers {
            let mut target_keys: HashSet<&str> = HashSet::new();
            if let Some(natives) = &lib.natives {
                for os_key in match os {
                    "windows" => ["windows", "natives-windows"].as_slice(),
                    "macos" => ["osx", "macos", "osx-arm64", "natives-osx", "natives-macos"].as_slice(),
                    "linux" => ["linux", "linux-x86", "natives-linux"].as_slice(),
                    _ => [].as_slice(),
                } {
                    if let Some(v) = natives.get(*os_key) {
                        target_keys.insert(v.as_str());
                    }
                }
            }
            let default_prefix = match os {
                "windows" => "natives-windows",
                "macos" => "natives-osx",
                "linux" => "natives-linux",
                _ => "",
            };
            for (key, artifact) in classifiers {
                let matches = target_keys.contains(key.as_str())
                    || (!default_prefix.is_empty() && key.starts_with(default_prefix))
                    || (os == "macos" && key.starts_with("natives-macos"));
                if matches {
                    if let Some(path) = &artifact.path {
                        out.insert(normalize_rel_path(path));
                    }
                }
            }
        }
    }

    if let Some(name) = &lib.name {
        if let Some(path) = resolve_maven_path_extended(name) {
            out.insert(normalize_rel_path(&path));
        }
        if let Some(natives) = &lib.natives {
            let base_no_ext = name.split('@').next().unwrap_or(name);
            for os_key in match os {
                "windows" => ["windows", "natives-windows"].as_slice(),
                "macos" => ["osx", "macos", "osx-arm64", "natives-osx", "natives-macos"].as_slice(),
                "linux" => ["linux", "linux-x86", "natives-linux"].as_slice(),
                _ => [].as_slice(),
            } {
                if let Some(classifier) = natives.get(*os_key) {
                    let expanded = classifier.replace("${arch}", if arch == "x86" { "32" } else { "64" });
                    let coord = format!("{}:{}", base_no_ext, expanded);
                    if let Some(path) = resolve_maven_path_extended(&coord) {
                        out.insert(normalize_rel_path(&path));
                    }
                }
            }
        }
    }
}

fn collect_shared_asset_references(paths: &CachePaths) -> Result<SharedAssetReferences, String> {
    let mut refs = SharedAssetReferences::default();
    let versions_dir = paths.versions_dir();
    if !versions_dir.exists() {
        return Ok(refs);
    }

    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    let version_entries = std::fs::read_dir(&versions_dir)
        .map_err(|e| format!("Failed to read versions directory: {}", e))?;

    for entry in version_entries {
        let entry = entry.map_err(|e| format!("Failed to inspect version dir: {}", e))?;
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let inst_dir = entry.path();
        let inst_id = entry.file_name().to_string_lossy().to_string();

        // Always treat any subdirectory inside versions/ as potentially valid;
        // fail-safe abort Tier 2 if its primary version JSON is missing or corrupted.
        let primary_json_path = inst_dir.join(format!("{}.json", inst_id));
        if !is_real_file_path(&primary_json_path) {
            return Err(format!(
                "Missing primary version JSON {} in versions/{}; aborting shared GC for safety",
                primary_json_path.display(),
                inst_id
            ));
        }

        let dlml_path = inst_dir.join("dlml.json");
        if is_real_file_path(&dlml_path) {
            if let Ok(cfg_str) = std::fs::read_to_string(&dlml_path) {
                if let Ok(cfg) = serde_json::from_str::<InstanceConfig>(&cfg_str) {
                    if let Some(mc_ver) = cfg.mc_version {
                        if !mc_ver.is_empty() {
                            refs.mc_versions.insert(mc_ver);
                        }
                    }
                }
            }
        }

        let mut cursor = Some(inst_id.clone());
        let mut visited = HashSet::new();
        for depth in 0..MAX_INHERITANCE_DEPTH {
            let Some(current_id) = cursor.take() else {
                break;
            };
            if !visited.insert(current_id.clone()) {
                break;
            }
            let Some(raw_val) = read_version_json_for_chain(paths, &current_id)? else {
                return Err(format!(
                    "Unresolved inheritance parent '{}' while scanning '{}'",
                    current_id, inst_id
                ));
            };
            let meta: VersionMeta = serde_json::from_value(raw_val.clone()).map_err(|e| {
                format!("Failed to parse VersionMeta for '{}': {}", current_id, e)
            })?;

            if let Some(idx_id) = meta.asset_index.as_ref().map(|a| a.id.trim()).filter(|s| !s.is_empty()) {
                refs.asset_index_ids.insert(idx_id.to_string());
            }
            if let Some(assets_name) = meta.assets.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                refs.asset_index_ids.insert(assets_name.to_string());
            }

            if let Some(log_id) = raw_val
                .pointer("/logging/client/file/id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                refs.log_configs.insert(log_id.to_string());
            }

            if let Some(cv) = raw_val
                .get("clientVersion")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                refs.mc_versions.insert(cv.to_string());
            }

            if let Some(libs) = &meta.libraries {
                for lib in libs {
                    collect_library_entries(lib, os, arch, &mut refs.library_relpaths);
                }
            }

            if let Some(legacy_args) = &meta.minecraft_arguments {
                extract_library_paths_from_arg_str(legacy_args, &mut refs.library_relpaths);
            }

            if let Some(args) = &meta.arguments {
                collect_arg_library_paths(args.jvm.as_ref(), &mut refs.library_relpaths);
                collect_arg_library_paths(args.game.as_ref(), &mut refs.library_relpaths);
            }

            if let Some(parent_id) = meta.inherits_from.as_deref().filter(|s| !s.is_empty()) {
                refs.mc_versions.insert(parent_id.to_string());
                if depth + 1 == MAX_INHERITANCE_DEPTH {
                    return Err(format!(
                        "Inheritance chain exceeded max depth for '{}'",
                        inst_id
                    ));
                }
                cursor = Some(parent_id.to_string());
            } else {
                // Leaf profile (either vanilla instance or pre-flattened).
                refs.mc_versions.insert(current_id);
            }
        }
    }

    // Resolve asset object hashes for every referenced asset index; abort if any index is missing,
    // symlinked, corrupt, or incomplete (`objects` missing or any object lacks a non-empty hash).
    let indexes_dir = paths.assets_dir().join("indexes");
    for index_id in &refs.asset_index_ids {
        let index_path = indexes_dir.join(format!("{}.json", index_id));
        if !is_real_file_path(&index_path) {
            return Err(format!(
                "Referenced asset index {} is missing; aborting shared assets GC",
                index_path.display()
            ));
        }
        let content = std::fs::read_to_string(&index_path)
            .map_err(|e| format!("Failed to read {}: {}", index_path.display(), e))?;
        let parsed: AssetIndexMeta = serde_json::from_str(&content)
            .map_err(|e| format!("Failed to parse {}: {}", index_path.display(), e))?;
        let objects = parsed.objects.ok_or_else(|| {
            format!(
                "Asset index {} omits 'objects'; aborting shared assets GC for safety",
                index_path.display()
            )
        })?;
        for (asset_key, obj) in objects {
            let hash = obj
                .hash
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .ok_or_else(|| {
                    format!(
                        "Asset index {} entry '{}' omits object hash; aborting shared assets GC for safety",
                        index_path.display(),
                        asset_key
                    )
                })?;
            refs.asset_hashes.insert(hash.to_ascii_lowercase());
        }
    }

    Ok(refs)
}

fn is_protected_fml_processor_lib(rel_norm: &str, mc_versions: &HashSet<String>) -> bool {
    const PREFIXES: [&str; 3] = [
        "net/minecraft/client/",
        "de/oceanlabs/mcp/mcp_config/",
        "net/neoforged/neoform/",
    ];
    for prefix in PREFIXES {
        if let Some(rest) = rel_norm.strip_prefix(prefix) {
            if let Some(version_segment) = rest.split('/').next() {
                let is_match = mc_versions.iter().any(|mc| {
                    let mc_norm = normalize_rel_path(mc);
                    version_segment == mc_norm
                        || version_segment.starts_with(&format!("{}-", mc_norm))
                });
                if is_match {
                    return true;
                }
            }
        }
    }
    false
}

fn clean_shared_minecraft_assets(
    paths: &CachePaths,
    retention_secs: u64,
    tmp_grace_secs: u64,
    now_secs: u64,
    retention: &mut RetentionState,
) -> Result<(u64, u64, u64), String> {
    let refs = collect_shared_asset_references(paths)?;

    let mut freed_bytes = 0u64;
    let mut removed_assets = 0u64;
    let mut removed_libraries = 0u64;
    let mut seen_keys: HashSet<String> = HashSet::new();

    let assets_dir = paths.assets_dir();
    if is_real_dir_path(&assets_dir) {
        // 1. assets/objects/<prefix>/<hash>
        let objects_dir = assets_dir.join("objects");
        if is_real_dir_path(&objects_dir) {
            if let Ok(subdirs) = std::fs::read_dir(&objects_dir) {
                for sub_entry in subdirs.flatten() {
                    let Ok(sub_ft) = sub_entry.file_type() else {
                        continue;
                    };
                    if sub_ft.is_symlink() {
                        continue;
                    }
                    let sub_path = sub_entry.path();
                    if sub_ft.is_file() {
                        let name = sub_entry.file_name().to_string_lossy().to_string();
                        if name.ends_with(".tmp") || name.ends_with(".part") {
                            if let Ok(meta) = std::fs::symlink_metadata(&sub_path) {
                                if !meta.file_type().is_symlink()
                                    && meta.file_type().is_file()
                                    && !is_within_retention(&meta, now_secs, tmp_grace_secs)
                                {
                                    let len = meta.len();
                                    if std::fs::remove_file(&sub_path).is_ok() {
                                        freed_bytes = freed_bytes.saturating_add(len);
                                        removed_assets += 1;
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if !sub_ft.is_dir() {
                        continue;
                    }
                    if let Ok(files) = std::fs::read_dir(&sub_path) {
                        for file_entry in files.flatten() {
                            let Ok(file_ft) = file_entry.file_type() else {
                                continue;
                            };
                            if file_ft.is_symlink() || !file_ft.is_file() {
                                continue;
                            }
                            let file_path = file_entry.path();
                            let Ok(meta) = std::fs::symlink_metadata(&file_path) else {
                                continue;
                            };
                            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                                continue;
                            }
                            let name = file_entry.file_name().to_string_lossy().to_string();
                            let is_temp = name.ends_with(".tmp") || name.ends_with(".part");
                            let hash_lower = name.to_ascii_lowercase();
                            let retention_key = format!("asset_obj:{}", hash_lower);

                            if !is_temp {
                                seen_keys.insert(retention_key.clone());
                                if refs.asset_hashes.contains(&hash_lower) {
                                    retention.clear(&retention_key);
                                    continue;
                                }
                            }

                            let should_delete = if is_temp {
                                !is_within_retention(&meta, now_secs, tmp_grace_secs)
                            } else {
                                retention.should_delete(
                                    &retention_key,
                                    metadata_mtime_secs(&meta),
                                    now_secs,
                                    retention_secs,
                                )
                            };
                            if !should_delete {
                                continue;
                            }
                            let len = meta.len();
                            if std::fs::remove_file(&file_path).is_ok() {
                                if !is_temp {
                                    retention.clear(&retention_key);
                                }
                                freed_bytes = freed_bytes.saturating_add(len);
                                removed_assets += 1;
                            }
                        }
                    }
                    let _ = std::fs::remove_dir(&sub_path);
                }
            }
        }

        // 2. assets/indexes/<id>.json
        let indexes_dir = assets_dir.join("indexes");
        if is_real_dir_path(&indexes_dir) {
            if let Ok(entries) = std::fs::read_dir(&indexes_dir) {
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() || !ft.is_file() {
                        continue;
                    }
                    let path = entry.path();
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if path.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    let retention_key = format!("asset_idx:{}", stem);
                    seen_keys.insert(retention_key.clone());
                    if refs.asset_index_ids.contains(stem) {
                        retention.clear(&retention_key);
                        continue;
                    }
                    if let Ok(meta) = std::fs::symlink_metadata(&path) {
                        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                            continue;
                        }
                        if !retention.should_delete(
                            &retention_key,
                            metadata_mtime_secs(&meta),
                            now_secs,
                            retention_secs,
                        ) {
                            continue;
                        }
                        let len = meta.len();
                        if std::fs::remove_file(&path).is_ok() {
                            retention.clear(&retention_key);
                            freed_bytes = freed_bytes.saturating_add(len);
                            removed_assets += 1;
                        }
                    }
                }
            }
        }

        // 3. assets/log_configs/<id>
        let log_configs_dir = assets_dir.join("log_configs");
        if is_real_dir_path(&log_configs_dir) {
            if let Ok(entries) = std::fs::read_dir(&log_configs_dir) {
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() || !ft.is_file() {
                        continue;
                    }
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().to_string();
                    let retention_key = format!("log_cfg:{}", name);
                    seen_keys.insert(retention_key.clone());
                    if refs.log_configs.contains(&name) {
                        retention.clear(&retention_key);
                        continue;
                    }
                    if let Ok(meta) = std::fs::symlink_metadata(&path) {
                        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                            continue;
                        }
                        if !retention.should_delete(
                            &retention_key,
                            metadata_mtime_secs(&meta),
                            now_secs,
                            retention_secs,
                        ) {
                            continue;
                        }
                        let len = meta.len();
                        if std::fs::remove_file(&path).is_ok() {
                            retention.clear(&retention_key);
                            freed_bytes = freed_bytes.saturating_add(len);
                            removed_assets += 1;
                        }
                    }
                }
            }
        }
    }

    // 4. libraries/**
    let libs_dir = paths.libraries_dir();
    if is_real_dir_path(&libs_dir) {
        clean_libraries_recursive(
            &libs_dir,
            &libs_dir,
            &refs,
            now_secs,
            retention_secs,
            tmp_grace_secs,
            retention,
            &mut seen_keys,
            &mut freed_bytes,
            &mut removed_libraries,
        );
    }

    retention.prune_missing_in_prefixes(&["asset_obj:", "asset_idx:", "log_cfg:", "lib:"], &seen_keys);
    Ok((freed_bytes, removed_assets, removed_libraries))
}

#[allow(clippy::too_many_arguments)]
fn clean_libraries_recursive(
    root: &Path,
    current: &Path,
    refs: &SharedAssetReferences,
    now_secs: u64,
    retention_secs: u64,
    tmp_grace_secs: u64,
    retention: &mut RetentionState,
    seen_keys: &mut HashSet<String>,
    freed_bytes: &mut u64,
    removed_libraries: &mut u64,
) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            clean_libraries_recursive(
                root,
                &path,
                refs,
                now_secs,
                retention_secs,
                tmp_grace_secs,
                retention,
                seen_keys,
                freed_bytes,
                removed_libraries,
            );
            let _ = std::fs::remove_dir(&path);
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_norm = normalize_rel_path(&rel.to_string_lossy());
        let name = entry.file_name().to_string_lossy().to_string();
        let is_temp = name.ends_with(".tmp") || name.ends_with(".part");
        let retention_key = format!("lib:{}", rel_norm);

        if !is_temp {
            seen_keys.insert(retention_key.clone());
            if refs.library_relpaths.contains(&rel_norm)
                || is_protected_fml_processor_lib(&rel_norm, &refs.mc_versions)
            {
                retention.clear(&retention_key);
                continue;
            }
        }

        let should_delete = if is_temp {
            !is_within_retention(&meta, now_secs, tmp_grace_secs)
        } else {
            retention.should_delete(
                &retention_key,
                metadata_mtime_secs(&meta),
                now_secs,
                retention_secs,
            )
        };
        if !should_delete {
            continue;
        }

        let len = meta.len();
        if std::fs::remove_file(&path).is_ok() {
            if !is_temp {
                retention.clear(&retention_key);
            }
            *freed_bytes = freed_bytes.saturating_add(len);
            *removed_libraries += 1;
        }
    }
}

#[cfg(test)]
pub(crate) static CACHE_TEST_MUTEX: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::launcher::InstanceStatus;
    use crate::models::instance::{AssetCategory, AssetRecord, AssetSourceType};
    use tempfile::tempdir;

    fn build_test_paths(root: &Path) -> CachePaths {
        CachePaths {
            dawnland_dir: root.join(".dawnland"),
            minecraft_base: root.join(".minecraft"),
        }
    }

    fn make_record(sha1: &str) -> AssetRecord {
        AssetRecord {
            project_id: None,
            version_id: None,
            source_type: AssetSourceType::LocalImport,
            download_url: None,
            hash_sha1: Some(sha1.to_string()),
            hash_sha512: None,
            size: None,
            enabled: true,
            category: AssetCategory::Mod,
            managed_by_modpack: false,
            display_name_zh: None,
            original_filename: None,
            original_rel_path: None,
        }
    }

    fn write_manifest(inst_dir: &Path, entries: Vec<(&str, AssetRecord)>) {
        let mut manifest = AssetManifest::default();
        for (rel, rec) in entries {
            manifest.assets.insert(rel.to_string(), rec);
        }
        std::fs::write(
            inst_dir.join("assets.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn write_dlml_config(inst_dir: &Path, status: InstanceStatus, mc_version: Option<&str>) {
        let cfg = InstanceConfig {
            status,
            mc_version: mc_version.map(str::to_string),
            ..Default::default()
        };
        std::fs::write(
            inst_dir.join("dlml.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
    }

    fn backdate_path(path: &Path, age_secs: u64) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        if meta.file_type().is_symlink() {
            return;
        }
        if meta.file_type().is_dir() {
            for entry in std::fs::read_dir(path).unwrap().flatten() {
                backdate_path(&entry.path(), age_secs);
            }
            return;
        }
        let target_time = SystemTime::now() - Duration::from_secs(age_secs);
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(target_time).unwrap();
    }

    #[tokio::test]
    async fn test_tier1_pool_barriers_preserve_valid_links_and_clean_orphans_and_ghosts() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let inst_dir = paths.versions_dir().join("inst-a");
        let mods_dir = inst_dir.join("mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Ready, Some("1.20.1"));

        let h_enabled = "aa11111111111111111111111111111111111111";
        let h_disabled = "bb22222222222222222222222222222222222222";
        let h_crossdisk = "cc33333333333333333333333333333333333333";
        let h_ghost = "dd44444444444444444444444444444444444444";
        let h_orphan = "ee55555555555555555555555555555555555555";
        let h_ext_hardlink = "ff66666666666666666666666666666666666666";

        for (hash, data) in [
            (h_enabled, b"enabled-mod".as_slice()),
            (h_disabled, b"disabled-mod".as_slice()),
            (h_crossdisk, b"crossdisk-mod".as_slice()),
            (h_ghost, b"ghost-mod-bytes".as_slice()),
            (h_orphan, b"orphan-mod-bytes".as_slice()),
            (h_ext_hardlink, b"ext-hardlink".as_slice()),
        ] {
            let obj_dir = paths.pools_objects_dir().join(&hash[0..2]);
            std::fs::create_dir_all(&obj_dir).unwrap();
            std::fs::write(obj_dir.join(hash), data).unwrap();
        }

        // Hardlink enabled and .disable mods; simulate cross-disk copy (nlink == 1); leave ghost absent on disk.
        std::fs::hard_link(
            paths.pools_objects_dir().join(&h_enabled[0..2]).join(h_enabled),
            mods_dir.join("enabled.jar"),
        )
        .unwrap();
        std::fs::hard_link(
            paths.pools_objects_dir().join(&h_disabled[0..2]).join(h_disabled),
            mods_dir.join("disabled.jar.disable"),
        )
        .unwrap();
        std::fs::write(mods_dir.join("crossdisk.jar"), b"crossdisk-mod").unwrap();

        // Simulate third-party external hardlink not tracked in assets.json -> protected by Barrier 4!
        let external_file = dir.path().join("external_untracked.jar");
        std::fs::hard_link(
            paths.pools_objects_dir().join(&h_ext_hardlink[0..2]).join(h_ext_hardlink),
            &external_file,
        )
        .unwrap();

        write_manifest(
            &inst_dir,
            vec![
                ("mods/enabled.jar", make_record(h_enabled)),
                ("mods/disabled.jar", make_record(h_disabled)),
                ("mods/crossdisk.jar", make_record(h_crossdisk)),
                ("mods/ghost_deleted_externally.jar", make_record(h_ghost)),
            ],
        );

        let settings = LauncherSettings::default(); // Auto + Immediate retention + shared OFF
        let report = execute_gc_blocking(&paths, GcMode::Auto, &settings);

        assert_eq!(report.skipped_reason, None);
        assert_eq!(report.removed_pool_objects, 2); // h_ghost + h_orphan
        assert_eq!(
            report.freed_bytes,
            (b"ghost-mod-bytes".len() + b"orphan-mod-bytes".len()) as u64
        );

        assert!(paths.pools_objects_dir().join(&h_enabled[0..2]).join(h_enabled).exists());
        assert!(paths.pools_objects_dir().join(&h_disabled[0..2]).join(h_disabled).exists());
        assert!(paths.pools_objects_dir().join(&h_crossdisk[0..2]).join(h_crossdisk).exists());
        assert!(paths.pools_objects_dir().join(&h_ext_hardlink[0..2]).join(h_ext_hardlink).exists());
        assert!(!paths.pools_objects_dir().join(&h_ghost[0..2]).join(h_ghost).exists());
        assert!(!paths.pools_objects_dir().join(&h_orphan[0..2]).join(h_orphan).exists());
    }

    #[tokio::test]
    async fn test_corrupt_assets_json_aborts_pool_gc_safely() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let inst_dir = paths.versions_dir().join("inst-corrupt");
        std::fs::create_dir_all(&inst_dir).unwrap();
        std::fs::write(inst_dir.join("assets.json"), b"{invalid json").unwrap();

        let h_orphan = "aa99999999999999999999999999999999999999";
        let obj_dir = paths.pools_objects_dir().join("aa");
        std::fs::create_dir_all(&obj_dir).unwrap();
        std::fs::write(obj_dir.join(h_orphan), b"must-not-delete").unwrap();

        let report = execute_gc_blocking(&paths, GcMode::Manual, &LauncherSettings::default());
        assert_eq!(report.removed_pool_objects, 0);
        assert!(obj_dir.join(h_orphan).exists());
    }

    #[tokio::test]
    async fn test_busy_instance_barrier_and_retention_policies() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let inst_dir = paths.versions_dir().join("inst-busy");
        std::fs::create_dir_all(&inst_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Installing, Some("1.20.1"));

        let h_orphan = "1122334455667788990011223344556677889900";
        let obj_dir = paths.pools_objects_dir().join("11");
        std::fs::create_dir_all(&obj_dir).unwrap();
        let obj_path = obj_dir.join(h_orphan);
        let tmp_path = obj_dir.join(format!("{}.tmp", h_orphan));
        std::fs::write(&obj_path, b"orphan").unwrap();
        std::fs::write(&tmp_path, b"partial").unwrap();

        // Busy instance aborts GC regardless of Manual/Auto.
        let busy_report = execute_gc_blocking(&paths, GcMode::Manual, &LauncherSettings::default());
        assert_eq!(busy_report.skipped_reason.as_deref(), Some("active_task"));
        assert!(obj_path.exists());

        // Set instance Ready and switch policy to 24h retention -> fresh files stay.
        write_dlml_config(&inst_dir, InstanceStatus::Ready, Some("1.20.1"));
        let settings_24h = LauncherSettings {
            cache_retention_policy: CacheRetentionPolicy::Hours24,
            ..Default::default()
        };

        let kept_report = execute_gc_blocking(&paths, GcMode::Auto, &settings_24h);
        assert_eq!(kept_report.skipped_reason, None);
        assert_eq!(kept_report.removed_pool_objects, 0);
        assert!(obj_path.exists());
        assert!(tmp_path.exists());

        // Immediate retention in Auto mode deletes completed orphan immediately, preserves <1h .tmp.
        let immediate_auto = execute_gc_blocking(&paths, GcMode::Auto, &LauncherSettings::default());
        assert_eq!(immediate_auto.removed_pool_objects, 1);
        assert_eq!(immediate_auto.removed_tmp_files, 0);
        assert!(!obj_path.exists());
        assert!(tmp_path.exists());

        // Backdate .tmp > 1h -> Auto cleans .tmp too.
        backdate_path(&tmp_path, TMP_ORPHAN_GRACE_SECS + 10);
        let tmp_cleaned = execute_gc_blocking(&paths, GcMode::Auto, &LauncherSettings::default());
        assert_eq!(tmp_cleaned.removed_tmp_files, 1);
        assert!(!tmp_path.exists());
    }

    #[tokio::test]
    async fn test_barrier2_download_lock_skips_locked_pool_object() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let h_locked = "ab12121212121212121212121212121212121212";
        let obj_dir = paths.pools_objects_dir().join("ab");
        std::fs::create_dir_all(&obj_dir).unwrap();
        let obj_path = obj_dir.join(h_locked);
        std::fs::write(&obj_path, b"downloading-bytes").unwrap();

        let dl_mutex = crate::downloader::download::get_download_lock(h_locked).await;
        let dl_guard = dl_mutex.lock().await;

        let skipped = execute_gc_blocking(&paths, GcMode::Manual, &LauncherSettings::default());
        assert_eq!(skipped.removed_pool_objects, 0);
        assert!(obj_path.exists());

        drop(dl_guard);
        let cleaned = execute_gc_blocking(&paths, GcMode::Manual, &LauncherSettings::default());
        assert_eq!(cleaned.removed_pool_objects, 1);
        assert!(!obj_path.exists());
    }

    #[tokio::test]
    async fn test_tier1c_dawnland_cache_preserves_inherits_from_over_15_days() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let inst_dir = paths.versions_dir().join("fabric-inst");
        std::fs::create_dir_all(&inst_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Ready, Some("1.20.1"));
        std::fs::write(
            inst_dir.join("fabric-inst.json"),
            r#"{"id":"fabric-inst","inheritsFrom":"1.20.1"}"#,
        )
        .unwrap();

        let flat_inst = paths.versions_dir().join("vanilla-flat");
        std::fs::create_dir_all(&flat_inst).unwrap();
        write_dlml_config(&flat_inst, InstanceStatus::Ready, Some("1.18.2"));
        std::fs::write(flat_inst.join("vanilla-flat.json"), r#"{"id":"vanilla-flat"}"#).unwrap();

        let flat_old = paths.versions_dir().join("vanilla-old");
        std::fs::create_dir_all(&flat_old).unwrap();
        write_dlml_config(&flat_old, InstanceStatus::Ready, Some("1.17.1"));
        std::fs::write(flat_old.join("vanilla-old.json"), r#"{"id":"vanilla-old"}"#).unwrap();

        let inherited_cache = paths.version_cache_dir().join("1.20.1");
        let fresh_speed_cache = paths.version_cache_dir().join("1.18.2");
        let expired_speed_cache = paths.version_cache_dir().join("1.17.1");
        let orphan_cache = paths.version_cache_dir().join("1.19.4");

        for (d, id) in [
            (&inherited_cache, "1.20.1"),
            (&fresh_speed_cache, "1.18.2"),
            (&expired_speed_cache, "1.17.1"),
            (&orphan_cache, "1.19.4"),
        ] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(format!("{}.json", id)), format!(r#"{{"id":"{}"}}"#, id)).unwrap();
        }

        let inherited_json = inherited_cache.join("1.20.1.json");
        backdate_path(&inherited_cache, 30 * 24 * 3600);
        backdate_path(&expired_speed_cache, 20 * 24 * 3600);

        let report = execute_gc_blocking(&paths, GcMode::Auto, &LauncherSettings::default());
        // orphan_cache (1.19.4, unreferenced) + expired_speed_cache (1.17.1, >15d flattened speed cache)
        assert_eq!(report.removed_version_caches, 2);
        assert!(inherited_json.exists());
        assert!(fresh_speed_cache.exists());
        assert!(!expired_speed_cache.exists());
        assert!(!orphan_cache.exists());
    }

    #[tokio::test]
    async fn test_tier2_shared_assets_and_libraries_opt_in_and_forge_neoforge_protection() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        // Instance: Forge/NeoForge-style profile inheriting 1.21.1 + library_directory JVM arg
        let inst_dir = paths.versions_dir().join("neoforge-1.21.1");
        std::fs::create_dir_all(&inst_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Ready, Some("1.21.1"));

        let child_json = serde_json::json!({
            "id": "neoforge-1.21.1",
            "inheritsFrom": "1.21.1",
            "libraries": [
                {
                    "downloads": {
                        "artifact": { "path": "net/neoforged/fancymodloader/loader/4.0.0/loader-4.0.0.jar" }
                    }
                },
                {
                    "name": "com.example:winonly:1.0",
                    "rules": [{ "action": "allow", "os": { "name": "windows" } }]
                },
                {
                    "name": "com.example:linuxonly:1.0",
                    "rules": [{ "action": "allow", "os": { "name": "linux" } }]
                }
            ],
            "arguments": {
                "jvm": ["-p", "${library_directory}/cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar"]
            }
        });
        std::fs::write(
            inst_dir.join("neoforge-1.21.1.json"),
            serde_json::to_string_pretty(&child_json).unwrap(),
        )
        .unwrap();

        let parent_dir = paths.version_cache_dir().join("1.21.1");
        std::fs::create_dir_all(&parent_dir).unwrap();
        let parent_json = serde_json::json!({
            "id": "1.21.1",
            "assetIndex": { "id": "17" },
            "assets": "17",
            "logging": { "client": { "file": { "id": "client-1.12.xml" } } },
            "libraries": [
                { "downloads": { "artifact": { "path": "com/mojang/brigadier/1.2.9/brigadier-1.2.9.jar" } } }
            ]
        });
        std::fs::write(
            parent_dir.join("1.21.1.json"),
            serde_json::to_string_pretty(&parent_json).unwrap(),
        )
        .unwrap();

        // Assets setup: 17.json (active) + 5.json (orphan)
        let indexes_dir = paths.assets_dir().join("indexes");
        std::fs::create_dir_all(&indexes_dir).unwrap();
        std::fs::write(
            indexes_dir.join("17.json"),
            r#"{"objects":{"minecraft/sounds/click.ogg":{"hash":"aa10101010101010101010101010101010101010","size":5}}}"#,
        )
        .unwrap();
        std::fs::write(indexes_dir.join("5.json"), r#"{"objects":{}}"#).unwrap();

        let obj_alive = paths.assets_dir().join("objects").join("aa").join("aa10101010101010101010101010101010101010");
        let obj_orphan = paths.assets_dir().join("objects").join("bb").join("bb20202020202020202020202020202020202020");
        std::fs::create_dir_all(obj_alive.parent().unwrap()).unwrap();
        std::fs::create_dir_all(obj_orphan.parent().unwrap()).unwrap();
        std::fs::write(&obj_alive, b"sound").unwrap();
        std::fs::write(&obj_orphan, b"dead-sound").unwrap();

        let log_alive = paths.assets_dir().join("log_configs").join("client-1.12.xml");
        let log_orphan = paths.assets_dir().join("log_configs").join("client-1.7.xml");
        std::fs::create_dir_all(log_alive.parent().unwrap()).unwrap();
        std::fs::write(&log_alive, b"<Configuration/>").unwrap();
        std::fs::write(&log_orphan, b"<Old/>").unwrap();

        // Libraries setup: standard, module-path arg, Forge/NeoForge patched + neoform, plus orphans
        let lib_paths = [
            ("net/neoforged/fancymodloader/loader/4.0.0/loader-4.0.0.jar", true),
            ("cpw/mods/bootstraplauncher/2.0.2/bootstraplauncher-2.0.2.jar", true),
            ("com/mojang/brigadier/1.2.9/brigadier-1.2.9.jar", true),
            ("net/minecraft/client/1.21.1-20240613/client-1.21.1-20240613-srg.jar", true),
            ("net/neoforged/neoform/1.21.1-20240613/neoform-1.21.1-20240613.zip", true),
            ("net/minecraft/client/1.19.2-patched/client-1.19.2-patched.jar", false),
            ("com/unused/orphan/1.0/orphan-1.0.jar", false),
        ];
        for (rel, _) in &lib_paths {
            let p = paths.libraries_dir().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"jar").unwrap();
        }

        // First: default settings (autoCleanSharedAssets = false) must NOT touch Tier 2.
        let off_report = execute_gc_blocking(&paths, GcMode::Auto, &LauncherSettings::default());
        assert_eq!(off_report.removed_assets, 0);
        assert_eq!(off_report.removed_libraries, 0);
        assert!(obj_orphan.exists());

        // Now enable autoCleanSharedAssets = true.
        let on_settings = LauncherSettings {
            auto_clean_shared_assets: true,
            ..Default::default()
        };
        let on_report = execute_gc_blocking(&paths, GcMode::Auto, &on_settings);
        assert_eq!(on_report.removed_assets, 3); // obj_orphan + 5.json + client-1.7.xml
        assert_eq!(on_report.removed_libraries, 2); // 1.19.2-patched + orphan-1.0

        assert!(obj_alive.exists());
        assert!(indexes_dir.join("17.json").exists());
        assert!(log_alive.exists());
        assert!(!obj_orphan.exists());
        assert!(!indexes_dir.join("5.json").exists());
        assert!(!log_orphan.exists());

        for (rel, should_keep) in &lib_paths {
            let exists = paths.libraries_dir().join(rel).exists();
            assert_eq!(exists, *should_keep, "unexpected state for library {}", rel);
        }

        // Corrupt 17.json -> fail-safe aborts Tier 2 cleanly.
        std::fs::write(indexes_dir.join("17.json"), b"{corrupt").unwrap();
        let late_orphan = paths.libraries_dir().join("com/unused/new/1.0/new-1.0.jar");
        std::fs::create_dir_all(late_orphan.parent().unwrap()).unwrap();
        std::fs::write(&late_orphan, b"keep-on-abort").unwrap();
        let aborted = execute_gc_blocking(&paths, GcMode::Auto, &on_settings);
        assert_eq!(aborted.removed_libraries, 0);
        assert!(late_orphan.exists());
    }

    #[tokio::test]
    async fn test_running_instance_status_blocks_gc() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let inst_dir = paths.versions_dir().join("inst-running");
        std::fs::create_dir_all(&inst_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Running, Some("1.21.1"));

        let h_orphan = "cc11223344556677889900112233445566778899";
        let obj_path = paths.pools_objects_dir().join("cc").join(h_orphan);
        std::fs::create_dir_all(obj_path.parent().unwrap()).unwrap();
        std::fs::write(&obj_path, b"keep-while-running").unwrap();

        let shared_lib = paths.libraries_dir().join("com/example/running/1.0/running-1.0.jar");
        std::fs::create_dir_all(shared_lib.parent().unwrap()).unwrap();
        std::fs::write(&shared_lib, b"keep-lib").unwrap();

        let settings = LauncherSettings {
            auto_clean_shared_assets: true,
            ..Default::default()
        };
        let blocked = execute_gc_blocking(&paths, GcMode::Manual, &settings);
        assert_eq!(blocked.skipped_reason.as_deref(), Some("active_task"));
        assert!(obj_path.exists());
        assert!(shared_lib.exists());
    }

    #[tokio::test]
    async fn test_gate_blocks_new_operations_during_sweep_and_defers_retry() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        // 1. Active operation blocks sweep entry and triggers deferred retry on permit drop.
        let permit = acquire_operation_permit(None).await;
        assert_eq!(
            try_enter_gc_sweep(None, &paths).await.err().as_deref(),
            Some("active_task")
        );

        let before_dispatches = DEFERRED_RETRY_DISPATCHES.load(Ordering::SeqCst);
        GC_DEFERRED.store(true, Ordering::SeqCst);
        drop(permit);
        tokio::task::yield_now().await;
        assert_eq!(
            DEFERRED_RETRY_DISPATCHES.load(Ordering::SeqCst),
            before_dispatches + 1
        );
        assert!(!GC_DEFERRED.load(Ordering::SeqCst));

        // 2. Active GC sweep blocks new operations until sweep guard drops.
        let sweep = try_enter_gc_sweep(None, &paths)
            .await
            .expect("idle gate allows entering sweep");
        let waiter = tokio::spawn(async move {
            let _op = acquire_operation_permit(None).await;
        });

        let timed_out = tokio::time::timeout(Duration::from_millis(40), async {
            assert!(!waiter.is_finished(), "operation must block while sweep runs");
            tokio::time::sleep(Duration::from_millis(30)).await;
        })
        .await;
        assert!(timed_out.is_ok());

        drop(sweep);
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("waiter must resume once sweep completes")
            .expect("waiter task succeeded");
    }

    #[tokio::test]
    async fn test_incomplete_asset_index_aborts_tier2_gc() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let inst_dir = paths.versions_dir().join("1.21.1");
        std::fs::create_dir_all(&inst_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Ready, Some("1.21.1"));
        std::fs::write(
            inst_dir.join("1.21.1.json"),
            r#"{"id":"1.21.1","assetIndex":{"id":"17"}}"#,
        )
        .unwrap();

        let indexes_dir = paths.assets_dir().join("indexes");
        std::fs::create_dir_all(&indexes_dir).unwrap();
        let orphan_obj = paths
            .assets_dir()
            .join("objects")
            .join("dd")
            .join("dd11111111111111111111111111111111111111");
        std::fs::create_dir_all(orphan_obj.parent().unwrap()).unwrap();
        std::fs::write(&orphan_obj, b"asset-bytes").unwrap();

        let settings = LauncherSettings {
            auto_clean_shared_assets: true,
            ..Default::default()
        };

        // Case 1: valid JSON omitting `objects` key must abort Tier 2 safely.
        std::fs::write(indexes_dir.join("17.json"), r#"{"virtual":false}"#).unwrap();
        let report1 = execute_gc_blocking(&paths, GcMode::Manual, &settings);
        assert_eq!(report1.removed_assets, 0);
        assert!(orphan_obj.exists());

        // Case 2: object entry omitting `hash` must abort Tier 2 safely.
        std::fs::write(
            indexes_dir.join("17.json"),
            r#"{"objects":{"minecraft/sounds/click.ogg":{"size":5}}}"#,
        )
        .unwrap();
        let report2 = execute_gc_blocking(&paths, GcMode::Manual, &settings);
        assert_eq!(report2.removed_assets, 0);
        assert!(orphan_obj.exists());
    }

    #[tokio::test]
    async fn test_legacy_minecraft_arguments_and_classpath_separator_libs_protected() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let legacy_dir = paths.versions_dir().join("legacy-1.12.2");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        write_dlml_config(&legacy_dir, InstanceStatus::Ready, Some("1.12.2"));
        std::fs::write(
            legacy_dir.join("legacy-1.12.2.json"),
            serde_json::json!({
                "id": "legacy-1.12.2",
                "minecraftArguments": "--username ${auth_player_name} ${library_directory}/com/legacy/tweak/1.0/tweak-1.0.jar",
                "arguments": {
                    "jvm": [
                        "-p",
                        "${library_directory}/org/joined/mod-a/1.0/mod-a-1.0.jar${classpath_separator}${library_directory}/org/joined/mod-b/2.0/mod-b-2.0.jar"
                    ]
                }
            })
            .to_string(),
        )
        .unwrap();

        let protected = [
            "com/legacy/tweak/1.0/tweak-1.0.jar",
            "org/joined/mod-a/1.0/mod-a-1.0.jar",
            "org/joined/mod-b/2.0/mod-b-2.0.jar",
        ];
        for rel in protected {
            let p = paths.libraries_dir().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"protected-jar").unwrap();
        }
        let orphan_lib = paths.libraries_dir().join("com/unused/old/1.0/old-1.0.jar");
        std::fs::create_dir_all(orphan_lib.parent().unwrap()).unwrap();
        std::fs::write(&orphan_lib, b"dead-jar").unwrap();

        let settings = LauncherSettings {
            auto_clean_shared_assets: true,
            ..Default::default()
        };
        let report = execute_gc_blocking(&paths, GcMode::Manual, &settings);
        assert_eq!(report.removed_libraries, 1);
        assert!(!orphan_lib.exists());
        for rel in protected {
            assert!(
                paths.libraries_dir().join(rel).exists(),
                "library '{}' should remain protected",
                rel
            );
        }
    }

    #[tokio::test]
    async fn test_refreshed_file_in_old_version_cache_dir_preserved() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let flat_inst = paths.versions_dir().join("vanilla-1.18.2");
        std::fs::create_dir_all(&flat_inst).unwrap();
        write_dlml_config(&flat_inst, InstanceStatus::Ready, Some("1.18.2"));
        std::fs::write(flat_inst.join("vanilla-1.18.2.json"), r#"{"id":"vanilla-1.18.2"}"#)
            .unwrap();

        let speed_cache = paths.version_cache_dir().join("1.18.2");
        std::fs::create_dir_all(&speed_cache).unwrap();
        let cached_json = speed_cache.join("1.18.2.json");
        std::fs::write(&cached_json, r#"{"id":"1.18.2"}"#).unwrap();

        // Backdate file to 20 days ago, then refresh the file content in-place.
        backdate_path(&speed_cache, 20 * 24 * 3600);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let old_dir_time = SystemTime::now() - Duration::from_secs(20 * 24 * 3600);
            let dir_handle = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(0x0200_0000)
                .open(&speed_cache)
                .unwrap();
            let _ = dir_handle.set_modified(old_dir_time);
        }
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&cached_json)
                .unwrap();
            use std::io::Write;
            (&f).write_all(br#"{"id":"1.18.2","refreshed":true}"#).unwrap();
            let _ = f.set_modified(SystemTime::now());
        }

        let report = execute_gc_blocking(&paths, GcMode::Auto, &LauncherSettings::default());
        assert_eq!(report.removed_version_caches, 0);
        assert!(cached_json.exists());
    }

    #[tokio::test]
    async fn test_unreferenced_retention_starts_at_first_unreferenced_pass_even_for_old_files() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let old_hash = "aa77777777777777777777777777777777777777";
        let old_pool = paths.pools_objects_dir().join("aa").join(old_hash);
        std::fs::create_dir_all(old_pool.parent().unwrap()).unwrap();
        std::fs::write(&old_pool, b"old-pool-data").unwrap();
        backdate_path(&old_pool, 30 * 86_400);

        let old_ver_cache = paths.version_cache_dir().join("1.19.4");
        std::fs::create_dir_all(&old_ver_cache).unwrap();
        std::fs::write(old_ver_cache.join("1.19.4.json"), r#"{"id":"1.19.4"}"#).unwrap();
        backdate_path(&old_ver_cache, 30 * 86_400);

        let old_lib = paths.libraries_dir().join("com/old/dep/1.0/dep-1.0.jar");
        let reactivated_lib = paths.libraries_dir().join("com/old/re/1.0/re-1.0.jar");
        for p in [&old_lib, &reactivated_lib] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"old-lib-data").unwrap();
            backdate_path(p, 30 * 86_400);
        }

        let settings = LauncherSettings {
            cache_retention_policy: CacheRetentionPolicy::Hours24,
            auto_clean_shared_assets: true,
            ..Default::default()
        };

        let t0 = now_epoch_secs().saturating_add(10_000);
        // Pass 1 at t0: marks all old files as newly unreferenced at t0 -> none deleted yet!
        let r1 = execute_gc_blocking_at(&paths, GcMode::Auto, &settings, t0);
        assert_eq!(r1.removed_pool_objects, 0);
        assert_eq!(r1.removed_version_caches, 0);
        assert_eq!(r1.removed_libraries, 0);

        // Pass 2 at t0 + 86_399: 1 second before 24h expires -> still kept!
        let r2 = execute_gc_blocking_at(&paths, GcMode::Auto, &settings, t0 + 86_399);
        assert_eq!(r2.removed_pool_objects, 0);
        assert_eq!(r2.removed_version_caches, 0);
        assert_eq!(r2.removed_libraries, 0);

        // Temporarily reference `reactivated_lib` via an instance at t0 + 50_000.
        let inst_dir = paths.versions_dir().join("temp-ref");
        std::fs::create_dir_all(&inst_dir).unwrap();
        write_dlml_config(&inst_dir, InstanceStatus::Ready, Some("1.20.1"));
        std::fs::write(
            inst_dir.join("temp-ref.json"),
            r#"{"id":"temp-ref","libraries":[{"downloads":{"artifact":{"path":"com/old/re/1.0/re-1.0.jar"}}}]}"#,
        )
        .unwrap();
        let _ = execute_gc_blocking_at(&paths, GcMode::Auto, &settings, t0 + 50_000);
        std::fs::remove_dir_all(&inst_dir).unwrap();

        // Pass 3 at t0 + 86_400: continuously-unreferenced items expire & delete,
        // while `reactivated_lib` starts a fresh 24h window at t0 + 86_400!
        let r3 = execute_gc_blocking_at(&paths, GcMode::Auto, &settings, t0 + 86_400);
        assert_eq!(r3.removed_pool_objects, 1);
        assert_eq!(r3.removed_version_caches, 1);
        assert_eq!(r3.removed_libraries, 1);
        assert!(!old_pool.exists());
        assert!(!old_ver_cache.exists());
        assert!(!old_lib.exists());
        assert!(reactivated_lib.exists());

        // Pass 4 at t0 + 86_400 + 86_400: reactivated_lib now expires & is deleted.
        let r4 = execute_gc_blocking_at(&paths, GcMode::Auto, &settings, t0 + 2 * 86_400);
        assert_eq!(r4.removed_libraries, 1);
        assert!(!reactivated_lib.exists());
    }

    #[tokio::test]
    async fn test_symlinks_outside_cache_are_never_traversed_or_deleted() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        let outside_file = outside.path().join("user_save.dat");
        std::fs::write(&outside_file, b"must-never-delete").unwrap();

        std::fs::create_dir_all(paths.libraries_dir()).unwrap();
        std::fs::create_dir_all(paths.pools_objects_dir()).unwrap();
        std::fs::create_dir_all(paths.version_cache_dir()).unwrap();
        std::fs::create_dir_all(paths.assets_dir().join("objects")).unwrap();

        let links = [
            paths.libraries_dir().join("linked_libs"),
            paths.pools_objects_dir().join("ab"),
            paths.version_cache_dir().join("linked_cache"),
            paths.assets_dir().join("objects").join("cc"),
        ];

        for link in &links {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(outside.path(), link).unwrap();
            }
            #[cfg(windows)]
            {
                let status = std::process::Command::new("cmd")
                    .args([
                        "/C",
                        "mklink",
                        "/J",
                        &link.to_string_lossy(),
                        &outside.path().to_string_lossy(),
                    ])
                    .status();
                if status.map(|s| !s.success()).unwrap_or(true) {
                    return;
                }
            }
        }

        let settings = LauncherSettings {
            auto_clean_shared_assets: true,
            ..Default::default()
        };
        let report = execute_gc_blocking(&paths, GcMode::Manual, &settings);
        assert_eq!(report.removed_pool_objects, 0);
        assert_eq!(report.removed_version_caches, 0);
        assert_eq!(report.removed_assets, 0);
        assert_eq!(report.removed_libraries, 0);
        assert!(outside_file.exists());
    }

    #[tokio::test]
    async fn test_verified_runtime_barriers_ignore_stale_disk_configs_and_clean_stale_cache() {
        let _test_guard = CACHE_TEST_MUTEX.lock().await;
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());

        // 1. Stale Installing config in .dawnland/cache + stale Running/corrupt configs in versions/
        let stale_cache_dir = paths.version_cache_dir().join("1.20.4");
        std::fs::create_dir_all(&stale_cache_dir).unwrap();
        write_dlml_config(&stale_cache_dir, InstanceStatus::Installing, Some("1.20.4"));
        std::fs::write(stale_cache_dir.join("1.20.4.json"), r#"{"id":"1.20.4"}"#).unwrap();

        let referenced_cache_dir = paths.version_cache_dir().join("1.20.1");
        std::fs::create_dir_all(&referenced_cache_dir).unwrap();
        write_dlml_config(&referenced_cache_dir, InstanceStatus::Installing, Some("1.20.1"));
        std::fs::write(referenced_cache_dir.join("1.20.1.json"), r#"{"id":"1.20.1"}"#).unwrap();

        let running_inst_dir = paths.versions_dir().join("stale-running-inst");
        std::fs::create_dir_all(&running_inst_dir).unwrap();
        write_dlml_config(&running_inst_dir, InstanceStatus::Running, Some("1.20.1"));
        std::fs::write(
            running_inst_dir.join("stale-running-inst.json"),
            r#"{"id":"stale-running-inst","inheritsFrom":"1.20.1"}"#,
        )
        .unwrap();

        let corrupt_inst_dir = paths.versions_dir().join("corrupt-dlml-inst");
        std::fs::create_dir_all(&corrupt_inst_dir).unwrap();
        std::fs::write(corrupt_inst_dir.join("dlml.json"), "{ invalid json").unwrap();

        // Standalone execution without verified runtime managers remains fail-closed.
        let standalone = execute_gc_blocking(&paths, GcMode::Manual, &LauncherSettings::default());
        assert_eq!(standalone.skipped_reason.as_deref(), Some("active_task"));
        assert!(stale_cache_dir.exists());

        // When runtime barriers (TaskManager, RunningInstances, GATE_STATE, locks) are verified idle,
        // stale/corrupt dlml.json on disk must NOT trigger a false active_task skip.
        let verified = execute_gc_blocking_at_with_options(
            &paths,
            GcMode::Manual,
            &LauncherSettings::default(),
            now_epoch_secs(),
            true,
        );
        assert_eq!(verified.skipped_reason, None);
        assert_eq!(verified.removed_version_caches, 1);
        assert!(!stale_cache_dir.exists());
        // Inherited parent cache remains protected even if its dlml.json was stale.
        assert!(referenced_cache_dir.exists());
    }

    #[tokio::test]
    async fn test_cleanup_failed_dependency_cache_protects_preexisting_complete_referenced_caches() {
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let versions_dir = paths.versions_dir();
        let cache_dir = paths.version_cache_dir();

        // Transitive inheritance chain: versions/my-modpack -> cache/fabric-dep -> cache/1.20.1
        let inst_dir = versions_dir.join("my-modpack");
        tokio::fs::create_dir_all(&inst_dir).await.unwrap();
        tokio::fs::write(
            inst_dir.join("my-modpack.json"),
            r#"{"id":"my-modpack","inheritsFrom":"fabric-dep"}"#,
        )
        .await
        .unwrap();

        let fabric_dep_dir = cache_dir.join("fabric-dep");
        tokio::fs::create_dir_all(&fabric_dep_dir).await.unwrap();
        write_dlml_config(&fabric_dep_dir, InstanceStatus::Installing, Some("1.20.1"));
        tokio::fs::write(
            fabric_dep_dir.join("fabric-dep.json"),
            r#"{"id":"fabric-dep","inheritsFrom":"1.20.1"}"#,
        )
        .await
        .unwrap();

        // (a) Pre-existing complete referenced vanilla cache -> preserved and reset to Ready.
        let vanilla_dep_dir = cache_dir.join("1.20.1");
        tokio::fs::create_dir_all(&vanilla_dep_dir).await.unwrap();
        write_dlml_config(&vanilla_dep_dir, InstanceStatus::Installing, Some("1.20.1"));
        tokio::fs::write(vanilla_dep_dir.join("1.20.1.json"), r#"{"id":"1.20.1"}"#)
            .await
            .unwrap();
        tokio::fs::write(vanilla_dep_dir.join("1.20.1.jar"), b"dummy jar bytes")
            .await
            .unwrap();

        let vanilla_pre = capture_dependency_cache_pre_state(
            versions_dir.clone(),
            cache_dir.clone(),
            "1.20.1",
        )
        .await;
        cleanup_failed_dependency_cache(&vanilla_pre, &vanilla_dep_dir, "1.20.1").await;
        assert!(vanilla_dep_dir.exists());
        assert!(vanilla_dep_dir.join("1.20.1.jar").exists());
        let vanilla_cfg: InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(vanilla_dep_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(vanilla_cfg.status, InstanceStatus::Ready);

        // (e) Transitive inherited loader dependency cache without local jar -> also preserved & reset to Ready.
        let fabric_pre = capture_dependency_cache_pre_state(
            versions_dir.clone(),
            cache_dir.clone(),
            "fabric-dep",
        )
        .await;
        cleanup_failed_dependency_cache(&fabric_pre, &fabric_dep_dir, "fabric-dep").await;
        assert!(fabric_dep_dir.exists());
        let fabric_cfg: InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(fabric_dep_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(fabric_cfg.status, InstanceStatus::Ready);

        // (b) Absent before install -> partial directory written during failed install is removed.
        let fresh_dep_dir = cache_dir.join("1.21.1");
        let fresh_pre = capture_dependency_cache_pre_state(
            versions_dir.clone(),
            cache_dir.clone(),
            "1.21.1",
        )
        .await;
        tokio::fs::create_dir_all(&fresh_dep_dir).await.unwrap();
        tokio::fs::write(fresh_dep_dir.join("1.21.1.json"), r#"{"id":"1.21.1"}"#)
            .await
            .unwrap();
        cleanup_failed_dependency_cache(&fresh_pre, &fresh_dep_dir, "1.21.1").await;
        assert!(!fresh_dep_dir.exists());

        // (c) Pre-existing genuinely incomplete referenced cache (missing jar) -> removed.
        let broken_inst_dir = versions_dir.join("broken-modpack");
        tokio::fs::create_dir_all(&broken_inst_dir).await.unwrap();
        tokio::fs::write(
            broken_inst_dir.join("broken-modpack.json"),
            r#"{"id":"broken-modpack","inheritsFrom":"1.19.4"}"#,
        )
        .await
        .unwrap();
        let incomplete_dep_dir = cache_dir.join("1.19.4");
        tokio::fs::create_dir_all(&incomplete_dep_dir).await.unwrap();
        write_dlml_config(&incomplete_dep_dir, InstanceStatus::Installing, Some("1.19.4"));
        tokio::fs::write(incomplete_dep_dir.join("1.19.4.json"), r#"{"id":"1.19.4"}"#)
            .await
            .unwrap();
        let incomplete_pre = capture_dependency_cache_pre_state(
            versions_dir.clone(),
            cache_dir.clone(),
            "1.19.4",
        )
        .await;
        cleanup_failed_dependency_cache(&incomplete_pre, &incomplete_dep_dir, "1.19.4").await;
        assert!(!incomplete_dep_dir.exists());

        // (d) Pre-existing complete unreferenced cache -> removed on failed retry.
        let unreferenced_dep_dir = cache_dir.join("1.18.2");
        tokio::fs::create_dir_all(&unreferenced_dep_dir)
            .await
            .unwrap();
        write_dlml_config(
            &unreferenced_dep_dir,
            InstanceStatus::Installing,
            Some("1.18.2"),
        );
        tokio::fs::write(unreferenced_dep_dir.join("1.18.2.json"), r#"{"id":"1.18.2"}"#)
            .await
            .unwrap();
        tokio::fs::write(unreferenced_dep_dir.join("1.18.2.jar"), b"dummy jar bytes")
            .await
            .unwrap();
        let unreferenced_pre = capture_dependency_cache_pre_state(
            versions_dir,
            cache_dir,
            "1.18.2",
        )
        .await;
        cleanup_failed_dependency_cache(&unreferenced_pre, &unreferenced_dep_dir, "1.18.2").await;
        assert!(!unreferenced_dep_dir.exists());
    }

    #[tokio::test]
    async fn test_cleanup_failed_dependency_cache_preserves_newly_completed_referenced_cache() {
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let versions_dir = paths.versions_dir();
        let cache_dir = paths.version_cache_dir();

        // 1. Pre-created incomplete dir (only dlml.json Installing) that completes json+jar before failure/cancel
        let inst_1204 = versions_dir.join("modded-1.20.4");
        tokio::fs::create_dir_all(&inst_1204).await.unwrap();
        tokio::fs::write(
            inst_1204.join("modded-1.20.4.json"),
            r#"{"id":"modded-1.20.4","inheritsFrom":"1.20.4"}"#,
        )
        .await
        .unwrap();

        let dep_1204 = cache_dir.join("1.20.4");
        tokio::fs::create_dir_all(&dep_1204).await.unwrap();
        write_dlml_config(&dep_1204, InstanceStatus::Installing, Some("1.20.4"));

        let pre_1204 =
            capture_dependency_cache_pre_state(versions_dir.clone(), cache_dir.clone(), "1.20.4")
                .await;
        tokio::fs::write(dep_1204.join("1.20.4.json"), r#"{"id":"1.20.4"}"#)
            .await
            .unwrap();
        tokio::fs::write(dep_1204.join("1.20.4.jar"), b"jar bytes")
            .await
            .unwrap();
        cleanup_failed_dependency_cache(&pre_1204, &dep_1204, "1.20.4").await;
        assert!(dep_1204.exists());
        assert!(dep_1204.join("1.20.4.json").exists());
        assert!(dep_1204.join("1.20.4.jar").exists());
        let cfg_1204: InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(dep_1204.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cfg_1204.status, InstanceStatus::Ready);

        // 2. Absent dir before capture (!pre_existed) that finishes downloading core artifacts before failure/cancel
        let inst_1206 = versions_dir.join("modded-1.20.6");
        tokio::fs::create_dir_all(&inst_1206).await.unwrap();
        tokio::fs::write(
            inst_1206.join("modded-1.20.6.json"),
            r#"{"id":"modded-1.20.6","inheritsFrom":"1.20.6"}"#,
        )
        .await
        .unwrap();

        let dep_1206 = cache_dir.join("1.20.6");
        let pre_1206 =
            capture_dependency_cache_pre_state(versions_dir.clone(), cache_dir.clone(), "1.20.6")
                .await;
        tokio::fs::create_dir_all(&dep_1206).await.unwrap();
        write_dlml_config(&dep_1206, InstanceStatus::Installing, Some("1.20.6"));
        tokio::fs::write(dep_1206.join("1.20.6.json"), r#"{"id":"1.20.6"}"#)
            .await
            .unwrap();
        tokio::fs::write(dep_1206.join("1.20.6.jar"), b"jar bytes")
            .await
            .unwrap();
        cleanup_failed_dependency_cache(&pre_1206, &dep_1206, "1.20.6").await;
        assert!(dep_1206.exists());
        let cfg_1206: InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(dep_1206.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cfg_1206.status, InstanceStatus::Ready);

        // 3. Previously complete referenced cache whose jar is missing at cleanup (!currently_complete) -> removed
        let inst_1192 = versions_dir.join("modded-1.19.2");
        tokio::fs::create_dir_all(&inst_1192).await.unwrap();
        tokio::fs::write(
            inst_1192.join("modded-1.19.2.json"),
            r#"{"id":"modded-1.19.2","inheritsFrom":"1.19.2"}"#,
        )
        .await
        .unwrap();

        let dep_1192 = cache_dir.join("1.19.2");
        tokio::fs::create_dir_all(&dep_1192).await.unwrap();
        write_dlml_config(&dep_1192, InstanceStatus::Installing, Some("1.19.2"));
        tokio::fs::write(dep_1192.join("1.19.2.json"), r#"{"id":"1.19.2"}"#)
            .await
            .unwrap();
        tokio::fs::write(dep_1192.join("1.19.2.jar"), b"jar bytes")
            .await
            .unwrap();
        let pre_1192 = capture_dependency_cache_pre_state(versions_dir, cache_dir, "1.19.2").await;
        tokio::fs::remove_file(dep_1192.join("1.19.2.jar"))
            .await
            .unwrap();
        cleanup_failed_dependency_cache(&pre_1192, &dep_1192, "1.19.2").await;
        assert!(!dep_1192.exists());
    }

    #[test]
    fn test_estimate_reclaimable_gc_covers_all_buckets() {
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        let versions_dir = paths.versions_dir();
        let inst_dir = versions_dir.join("Inst1");
        std::fs::create_dir_all(inst_dir.join("mods")).unwrap();
        std::fs::write(
            inst_dir.join("Inst1.json"),
            r#"{
                "id": "Inst1",
                "inheritsFrom": "1.21.1",
                "assetIndex": {"id": "17"},
                "logging": {"client": {"file": {"id": "client-1.12.xml"}}},
                "libraries": [{"name": "com.example:live:1.0", "downloads": {"artifact": {"path": "com/example/live/1.0/live-1.0.jar"}}}]
            }"#,
        )
        .unwrap();

        // Pool objects: 1 live (hardlinked into Inst1/mods), 1 orphan, 1 top-level .tmp, 1 nested .part
        let pool_ab = paths.pools_objects_dir().join("ab");
        std::fs::create_dir_all(&pool_ab).unwrap();
        let live_pool = pool_ab.join("abcdef123456");
        let orphan_pool = pool_ab.join("abdeadbeef00");
        std::fs::write(&live_pool, vec![1u8; 100]).unwrap();
        std::fs::hard_link(&live_pool, inst_dir.join("mods").join("live.jar")).unwrap();
        std::fs::write(&orphan_pool, vec![2u8; 200]).unwrap();
        std::fs::write(pool_ab.join("tempobj.part"), vec![3u8; 30]).unwrap();
        std::fs::write(paths.pools_objects_dir().join("stray.tmp"), vec![4u8; 40]).unwrap();

        // Shared assets: indexes, objects, log_configs
        let indexes_dir = paths.assets_dir().join("indexes");
        let objects_aa = paths.assets_dir().join("objects").join("aa");
        let log_configs_dir = paths.assets_dir().join("log_configs");
        std::fs::create_dir_all(&indexes_dir).unwrap();
        std::fs::create_dir_all(&objects_aa).unwrap();
        std::fs::create_dir_all(&log_configs_dir).unwrap();
        std::fs::write(
            indexes_dir.join("17.json"),
            r#"{"objects":{"sound.ogg":{"hash":"aa1111111111","size":50}}}"#,
        )
        .unwrap();
        std::fs::write(indexes_dir.join("99.json"), vec![5u8; 60]).unwrap();
        std::fs::write(objects_aa.join("aa1111111111"), vec![6u8; 50]).unwrap();
        std::fs::write(objects_aa.join("aa9999999999"), vec![7u8; 70]).unwrap();
        std::fs::write(
            paths.assets_dir().join("objects").join("top.tmp"),
            vec![8u8; 15],
        )
        .unwrap();
        std::fs::write(log_configs_dir.join("client-1.12.xml"), vec![9u8; 20]).unwrap();
        std::fs::write(log_configs_dir.join("obsolete.xml"), vec![1u8; 25]).unwrap();

        // Shared libraries: 1 live, 1 orphan
        let live_lib = paths.libraries_dir().join("com/example/live/1.0/live-1.0.jar");
        let orphan_lib = paths.libraries_dir().join("com/example/old/1.0/old-1.0.jar");
        std::fs::create_dir_all(live_lib.parent().unwrap()).unwrap();
        std::fs::create_dir_all(orphan_lib.parent().unwrap()).unwrap();
        std::fs::write(&live_lib, vec![1u8; 80]).unwrap();
        std::fs::write(&orphan_lib, vec![2u8; 90]).unwrap();

        // Version cache: 1 active inheritsFrom target (excluded), 1 screenshot_thumbs (excluded), 1 orphan dir, 1 orphan file
        let vc = paths.version_cache_dir();
        std::fs::create_dir_all(vc.join("1.21.1")).unwrap();
        std::fs::write(vc.join("1.21.1").join("1.21.1.json"), r#"{"id":"1.21.1"}"#).unwrap();
        std::fs::write(vc.join("1.21.1").join("1.21.1.jar"), vec![1u8; 500]).unwrap();
        std::fs::create_dir_all(vc.join("screenshot_thumbs")).unwrap();
        std::fs::write(vc.join("screenshot_thumbs").join("t.jpg"), vec![2u8; 400]).unwrap();
        std::fs::create_dir_all(vc.join("1.19.4")).unwrap();
        std::fs::write(vc.join("1.19.4").join("1.19.4.jar"), vec![3u8; 110]).unwrap();
        std::fs::write(vc.join("stray.bin"), vec![4u8; 12]).unwrap();

        let est = estimate_reclaimable_gc(&paths);
        assert_eq!(est.pool_orphan_bytes, 200 + 30 + 40);
        assert_eq!(est.pool_orphan_files, 3);
        assert_eq!(est.shared_assets_orphan_bytes, 60 + 70 + 15 + 25);
        assert_eq!(est.shared_libraries_orphan_bytes, 90);
        assert_eq!(est.version_cache_bytes, 110 + 12);
    }

    #[test]
    fn test_entry_size_and_temp_name_helpers() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("a.tmp");
        std::fs::write(&file, vec![0u8; 42]).unwrap();
        assert!(is_temp_cache_name("a.tmp"));
        assert!(is_temp_cache_name("b.part"));
        assert!(!is_temp_cache_name("c.jar"));
        assert_eq!(entry_size_no_symlinks(&file, true), 42);
        assert_eq!(entry_size_no_symlinks(dir.path(), false), 42);
    }

    #[test]
    fn test_run_targeted_gc_blocking_cleans_all_selected_targets() {
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        std::fs::create_dir_all(paths.versions_dir()).unwrap();

        // Orphan pool object + stray temp files
        let pool_ab = paths.pools_objects_dir().join("ab");
        std::fs::create_dir_all(&pool_ab).unwrap();
        let orphan_obj = pool_ab.join("abdeadbeef1111");
        std::fs::write(&orphan_obj, vec![1u8; 256]).unwrap();
        std::fs::write(pool_ab.join("stale.part"), vec![2u8; 64]).unwrap();
        std::fs::write(paths.pools_objects_dir().join("stray.tmp"), vec![3u8; 32]).unwrap();

        // Unreferenced version cache
        let vc_old = paths.version_cache_dir().join("1.19.4");
        std::fs::create_dir_all(&vc_old).unwrap();
        std::fs::write(vc_old.join("1.19.4.jar"), vec![4u8; 512]).unwrap();

        // Unreferenced shared asset index, object, log config, and library
        let indexes_dir = paths.assets_dir().join("indexes");
        let objects_cc = paths.assets_dir().join("objects").join("cc");
        let log_configs_dir = paths.assets_dir().join("log_configs");
        let orphan_lib = paths.libraries_dir().join("com/example/unused/1.0/unused-1.0.jar");
        std::fs::create_dir_all(&indexes_dir).unwrap();
        std::fs::create_dir_all(&objects_cc).unwrap();
        std::fs::create_dir_all(&log_configs_dir).unwrap();
        std::fs::create_dir_all(orphan_lib.parent().unwrap()).unwrap();
        std::fs::write(indexes_dir.join("99.json"), vec![5u8; 48]).unwrap();
        std::fs::write(objects_cc.join("cc0000000000"), vec![6u8; 72]).unwrap();
        std::fs::write(log_configs_dir.join("old.xml"), vec![7u8; 24]).unwrap();
        std::fs::write(&orphan_lib, vec![8u8; 128]).unwrap();

        // Make targeted GC run with all four flags enabled
        let report = run_targeted_gc_blocking(
            &paths,
            TargetedGcFlags {
                pool_orphans: true,
                mod_cache: true,
                version_cache: true,
                shared_assets_libraries: true,
            },
            true,
        );
        assert!(report.freed_bytes > 0);
        assert!(report.removed_pool_objects >= 1 || report.removed_tmp_files >= 1);
        assert_eq!(report.removed_version_caches, 1);
        assert!(report.removed_assets >= 1);
        assert_eq!(report.removed_libraries, 1);
        assert!(!vc_old.exists());
        assert!(!orphan_lib.exists());
    }

    #[test]
    fn test_run_targeted_gc_blocking_noop_when_all_flags_false() {
        let dir = tempdir().unwrap();
        let paths = build_test_paths(dir.path());
        std::fs::create_dir_all(paths.versions_dir()).unwrap();
        let vc_old = paths.version_cache_dir().join("1.19.4");
        std::fs::create_dir_all(&vc_old).unwrap();
        std::fs::write(vc_old.join("1.19.4.jar"), vec![1u8; 64]).unwrap();

        let report = run_targeted_gc_blocking(
            &paths,
            TargetedGcFlags {
                pool_orphans: false,
                mod_cache: false,
                version_cache: false,
                shared_assets_libraries: false,
            },
            true,
        );
        assert_eq!(report.freed_bytes, 0);
        assert_eq!(report.removed_version_caches, 0);
        assert!(vc_old.exists());
    }
}
