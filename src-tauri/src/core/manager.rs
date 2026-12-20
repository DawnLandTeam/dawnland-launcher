//! Instance Manager - Local Instance Scanning Engine
//! Provides functionality to scan and manage installed game instances.

#![allow(dead_code)]
#![allow(unused_variables)]

use crate::core::mojang::get_minecraft_base;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::LazyLock;
use tokio::sync::Mutex;
use tauri::Manager;

pub static MANIFEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

static INSTANCE_MOD_INSTALL_LOCKS: LazyLock<
    Mutex<std::collections::HashMap<String, std::sync::Arc<Mutex<()>>>>,
> = LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Acquire a per-instance lock serializing duplicate checks and mod installation commits.
/// Lock ordering: ALWAYS acquire this lock BEFORE `MANIFEST_LOCK` or `get_path_lock` to avoid deadlocks.
pub(crate) async fn get_instance_mod_install_lock(
    instance_id: &str,
) -> std::sync::Arc<Mutex<()>> {
    let mut map = INSTANCE_MOD_INSTALL_LOCKS.lock().await;
    map.entry(instance_id.to_string())
        .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
        .clone()
}

static PATH_LOCKS: LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Get an asynchronous lock for a specific filesystem destination to serialize concurrent writes.
pub fn get_path_lock(path: &std::path::Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut map = PATH_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(path.to_path_buf())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

const ALLOWED_PRESET_DOWNLOAD_HOST_SUFFIXES: [&str; 3] = [
    "forgecdn.net",
    "curseforge.com",
    "modrinth.com",
];

/// Validates that a preset download URL is strictly HTTPS and targets approved provider hosts.
pub fn validate_preset_download_url(url: &reqwest::Url) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err(format!("Unsupported download scheme: {}", url.scheme()));
    }
    let Some(raw_host) = url.host_str() else {
        return Err("Download URL is missing a host".to_string());
    };
    let host_unbracketed = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);

    if let Ok(ip) = host_unbracketed.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) if crate::core::instance_icon::is_disallowed_ipv4(v4) => {
                return Err("Download URL points to a disallowed IPv4 address".to_string());
            }
            std::net::IpAddr::V6(v6) if crate::core::instance_icon::is_disallowed_ipv6(v6) => {
                return Err("Download URL points to a disallowed IPv6 address".to_string());
            }
            _ => return Err("Direct IP download URLs are not allowed for presets".to_string()),
        }
    }

    let d = host_unbracketed.trim_end_matches('.').to_ascii_lowercase();
    if d == "localhost"
        || d.ends_with(".localhost")
        || d.ends_with(".local")
        || d.ends_with(".internal")
    {
        return Err("Download URL points to a local domain".to_string());
    }

    let allowed = ALLOWED_PRESET_DOWNLOAD_HOST_SUFFIXES
        .iter()
        .any(|suffix| d == *suffix || d.ends_with(&format!(".{}", suffix)));
    if !allowed {
        return Err(format!("Download host '{}' is not in approved provider list", d));
    }
    Ok(())
}

/// Returns true only when `url` is an HTTP(S) URL with no userinfo targeting a loopback host.
#[cfg(any(test, feature = "e2e"))]
pub(crate) fn is_e2e_loopback_url(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host_unbracketed = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    if host_unbracketed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host_unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Rewrites an HTTPS `cdn.modrinth.com` URL to a validated loopback `cdn_base` mirror.
#[cfg(any(test, feature = "e2e"))]
pub(crate) fn rewrite_modrinth_cdn_url_with_base(
    url: &str,
    cdn_base: &str,
) -> Option<reqwest::Url> {
    let orig = reqwest::Url::parse(url).ok()?;
    if orig.scheme() != "https"
        || orig.host_str() != Some("cdn.modrinth.com")
        || orig.port().is_some()
        || !orig.username().is_empty()
        || orig.password().is_some()
    {
        return None;
    }

    let cdn_base = cdn_base.trim().trim_end_matches('/');
    if cdn_base.is_empty() {
        return None;
    }

    let base_url = match reqwest::Url::parse(cdn_base) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::manager",
                "Ignoring invalid DAWNLAND_E2E_MODRINTH_CDN_BASE: {}",
                err
            );
            return None;
        }
    };

    if !is_e2e_loopback_url(&base_url) || base_url.query().is_some() || base_url.fragment().is_some()
    {
        tracing::warn!(
            target: "dawnland_launcher_lib::manager",
            "Ignoring non-loopback or unsafe DAWNLAND_E2E_MODRINTH_CDN_BASE"
        );
        return None;
    }

    let mut rewritten_str = format!("{}{}", cdn_base, orig.path());
    if let Some(query) = orig.query() {
        rewritten_str.push('?');
        rewritten_str.push_str(query);
    }

    let rewritten = reqwest::Url::parse(&rewritten_str).ok()?;
    if !is_e2e_loopback_url(&rewritten) || rewritten.origin() != base_url.origin() {
        tracing::warn!(
            target: "dawnland_launcher_lib::manager",
            "Ignoring E2E Modrinth CDN rewrite that escaped loopback origin"
        );
        return None;
    }

    Some(rewritten)
}

/// Rewrites an HTTPS `cdn.modrinth.com` URL when `DAWNLAND_E2E_MODRINTH_CDN_BASE` points to loopback.
#[cfg(feature = "e2e")]
pub(crate) fn rewrite_e2e_modrinth_cdn_url(url: &str) -> Option<reqwest::Url> {
    let cdn_base = std::env::var("DAWNLAND_E2E_MODRINTH_CDN_BASE").ok()?;
    rewrite_modrinth_cdn_url_with_base(url, &cdn_base)
}

/// HTTP client configured for preset downloads that validates host/scheme on each redirect.
pub static PRESET_DOWNLOAD_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("Too many redirects while downloading preset asset");
        }
        if let Err(reason) = validate_preset_download_url(attempt.url()) {
            return attempt.error(reason);
        }
        attempt.follow()
    });
    crate::core::utils::http_client_builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .redirect(policy)
        .build()
        .unwrap_or_else(|e| {
            tracing::warn!("Failed to build preset download HTTP client: {}", e);
            crate::core::utils::get_http_client().clone()
        })
});

/// Represents a scanned installed instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceItem {
    /// Unique identifier (folder name)
    pub id: String,
    /// Display name (same as id by default)
    pub name: String,
    /// Minecraft version (e.g., "1.20.1")
    pub mc_version: String,
    /// Loader type: "Vanilla" or "Fabric"
    pub loader_type: String,
    /// Loader version (if any, e.g., "0.16.9")
    pub loader_version: Option<String>,
    /// Modpack Version (if any)
    pub modpack_version: Option<String>,
    /// Modpack Type (e.g., "CurseForge" or "Modrinth")
    pub modpack_type: Option<String>,
    pub modpack_project_id: Option<String>,
    /// Server ID this instance is bound to (optional)
    pub server_id: Option<String>,
    /// Modpack Version ID for online modpacks (optional)
    pub pack_version_id: Option<String>,
    /// Modpack File Name for local zips (optional)
    pub pack_file_name: Option<String>,
    /// State machine lifecycle status of the instance
    pub status: crate::models::instance::InstanceStatus,
    /// Absolute path of the cached instance icon (optional)
    pub icon_path: Option<String>,
}

#[tauri::command]
pub async fn get_instance_saves(instance_id: String) -> Result<Vec<String>, String> {
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&instance_id);
    let saves_dir = instance_dir.join("saves");

    if !tokio::fs::try_exists(&saves_dir).await.unwrap_or(false) {
        return Ok(Vec::new());
    }

    let mut saves = Vec::new();
    let mut entries = tokio::fs::read_dir(&saves_dir)
        .await
        .map_err(|e| format!("Failed to read saves directory: {}", e))?;

    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                let path = entry.path();
                let is_dir = tokio::fs::metadata(&path).await.map(|m| m.is_dir()).unwrap_or(false);
                if is_dir {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        saves.push(name.to_string());
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                return Err(format!("Failed to read entry in saves directory: {}", e));
            }
        }
    }

    Ok(saves)
}

#[tauri::command]
pub async fn get_instance_datapack_dir(instance_id: String, world_name: String) -> Result<String, String> {
    if !crate::core::fs_utils::is_safe_single_name(&instance_id)
        || !crate::core::fs_utils::is_safe_single_name(&world_name)
    {
        return Err("Invalid instance ID or world name".to_string());
    }
    let base_dir = get_minecraft_base();
    let datapack_dir = base_dir
        .join("versions")
        .join(&instance_id)
        .join("saves")
        .join(&world_name)
        .join("datapacks");

    if !tokio::fs::try_exists(&datapack_dir).await.unwrap_or(false) {
        tokio::fs::create_dir_all(&datapack_dir)
            .await
            .map_err(|e| format!("Failed to create datapack directory: {}", e))?;
    }

    Ok(datapack_dir.to_string_lossy().to_string())
}

pub struct InstanceTaskContext<'a> {
    pub starting_instances: Option<&'a std::sync::RwLock<std::collections::HashSet<String>>>,
    pub active_tasks: Option<&'a tokio::sync::RwLock<std::collections::HashMap<String, std::sync::Arc<crate::core::task::manager::TaskWorkerHandle>>>>,
    pub tasks: &'a [crate::core::task::TaskState],
    pub running_instances: Option<&'a std::collections::HashSet<String>>,
}

impl<'a> InstanceTaskContext<'a> {
    pub fn is_starting(&self, id: &str) -> bool {
        self.starting_instances
            .and_then(|s| s.read().ok())
            .map(|set| set.iter().any(|existing| existing.eq_ignore_ascii_case(id)))
            .unwrap_or(false)
    }

    pub fn is_running(&self, id: &str) -> bool {
        let id_lower = id.to_lowercase();
        self.running_instances
            .map(|set| set.iter().any(|k| k.to_lowercase() == id_lower))
            .unwrap_or(false)
    }

    pub async fn is_busy(&self, id: &str) -> bool {
        if let Some(active) = self.active_tasks {
            let active = active.read().await;
            active.values().any(|h| h.instance_id.as_deref() == Some(id))
        } else {
            false
        }
    }

    pub async fn is_task_worker_active(&self, task_id: &str, instance_id: &str) -> bool {
        if let Some(active) = self.active_tasks {
            let active = active.read().await;
            active.get(task_id).is_some_and(|h| {
                h.instance_id.as_deref() == Some(instance_id)
                    && (h.task_type.is_core_installation() || h.task_type.is_update())
            })
        } else {
            false
        }
    }
}

pub async fn scan_installed_instances_internal(
    versions_dir: &std::path::Path,
    task_ctx: &InstanceTaskContext<'_>,
) -> Result<(Vec<InstanceItem>, Vec<crate::core::instance_icon::IconBackfillCandidate>), String> {
    let mut instances = Vec::new();
    let mut icon_backfill = Vec::new();

    let mut entries = tokio::fs::read_dir(versions_dir)
        .await
        .map_err(|e| format!("Failed to read versions directory: {}", e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read directory entry: {}", e))?
    {
        let path = entry.path();
        if path.is_dir() {
            let id = entry.file_name().to_string_lossy().to_string();
            let json_path = path.join(format!("{}.json", id));
            let config_path = path.join("dlml.json");

            if json_path.exists() || config_path.exists() {
                // Check if instance is hidden via dlml.json
                let mut is_hidden = false;
                let mut status = crate::models::instance::InstanceStatus::Ready;
                let mut server_id = None;
                let mut pack_version_id = None;
                let mut pack_file_name = None;
                let mut icon_name = None;
                let mut config_opt: Option<crate::core::launcher::InstanceConfig> = None;

                if config_path.exists() {
                    if let Ok(content) = tokio::fs::read_to_string(&config_path).await {
                        let has_legacy_fields = crate::core::launcher::InstanceConfig::has_legacy_status_in_json(&content);
                        if let Ok(mut config) =
                            serde_json::from_str::<crate::core::launcher::InstanceConfig>(&content)
                        {
                            if has_legacy_fields {
                                if let Ok(cleaned) = crate::core::launcher::update_instance_config(&path, |_| {}).await {
                                    config = cleaned;
                                }
                            }
                            is_hidden = config.hidden;
                            status = config.effective_status();
                            server_id = config.server_id.clone();
                            pack_version_id = config.pack_version_id.clone();
                            pack_file_name = config.pack_file_name.clone();
                            icon_name = config.icon.clone();
                            config_opt = Some(config);
                        }
                    }
                }

                let icon_path =
                    crate::core::instance_icon::resolve_icon_path(&path, icon_name.as_deref()).await;

                let is_busy = task_ctx.is_busy(&id).await;
                let is_starting = task_ctx.is_starting(&id);
                let mut has_valid_task = is_starting || is_busy;

                for task in task_ctx.tasks {
                    if task.task_type.instance_id().as_deref() == Some(&id) && task.status.is_active() {
                        has_valid_task = true;
                    }
                }

                // Filter core installation and update tasks targeting this instance
                let mut core_tasks: Vec<&crate::core::task::TaskState> = task_ctx
                    .tasks
                    .iter()
                    .filter(|t| {
                        t.task_type.instance_id().as_deref() == Some(&id)
                            && (t.task_type.is_core_installation() || t.task_type.is_update())
                    })
                    .collect();

                // Sort by latest (updated_at, then created_at) descending
                core_tasks.sort_by_key(|t| std::cmp::Reverse((t.updated_at, t.created_at)));

                // Derive status from the most relevant (latest active) core task
                let mut matched_core_task = None;
                for t in &core_tasks {
                    if t.status.is_active() {
                        matched_core_task = Some(*t);
                        break;
                    }
                }

                if let Some(task) = matched_core_task {
                    let is_active_task = task.status.is_active();
                    if task.task_type.is_update() {
                        if task.status == crate::core::task::TaskStatus::Cancelling {
                            status = crate::models::instance::InstanceStatus::CancellingUpdate;
                        } else if status == crate::models::instance::InstanceStatus::Ready
                            && is_active_task
                        {
                            status = crate::models::instance::InstanceStatus::Updating;
                        }
                    } else if task.status == crate::core::task::TaskStatus::Cancelling {
                        status = crate::models::instance::InstanceStatus::CancellingInstall;
                    } else if matches!(
                        status,
                        crate::models::instance::InstanceStatus::Ready
                            | crate::models::instance::InstanceStatus::InstallFailed
                    ) && is_active_task
                    {
                        status = crate::models::instance::InstanceStatus::Installing;
                    }
                }

                if status == crate::models::instance::InstanceStatus::Ready && task_ctx.is_running(&id) {
                    status = crate::models::instance::InstanceStatus::Running;
                } else if status == crate::models::instance::InstanceStatus::Running
                    && task_ctx.running_instances.is_some()
                    && !task_ctx.is_running(&id)
                {
                    tracing::warn!(
                        "Instance {} is marked as Running on disk without an active process; resetting status to Ready.",
                        id
                    );
                    if config_path.exists()
                        && crate::core::launcher::update_instance_config(&path, |config| {
                            config.set_status(crate::models::instance::InstanceStatus::Ready);
                        })
                        .await
                        .is_ok()
                    {
                        status = crate::models::instance::InstanceStatus::Ready;
                    }
                }

                // If it is installing, updating, or cancelling, check if its corresponding task exists and is not cancelled
                if status.is_busy() && !has_valid_task {
                    // Check if installation startup or modification is recent (under 60s)
                    let is_recently_modified = if let Ok(meta) = tokio::fs::metadata(&config_path).await {
                        meta.modified().ok().and_then(|m| m.elapsed().ok()).map(|d| d.as_secs() < 60).unwrap_or(false)
                    } else if let Ok(meta) = tokio::fs::metadata(&path).await {
                        meta.modified().ok().and_then(|m| m.elapsed().ok()).map(|d| d.as_secs() < 60).unwrap_or(false)
                    } else {
                        false
                    };

                    if is_recently_modified {
                        tracing::info!("Instance {} was created or modified recently; skipping zombie cleanup as installation startup or cancellation may be in progress", id);
                    } else {
                        // For first time installation, clean up stale zombie instances (> 60s without active task)
                        if matches!(
                            status,
                            crate::models::instance::InstanceStatus::Installing
                                | crate::models::instance::InstanceStatus::CancellingInstall
                        ) {
                            let has_retryable_failed_task = status
                                == crate::models::instance::InstanceStatus::Installing
                                && task_ctx.tasks.iter().any(|t| {
                                    t.task_type.instance_id().as_deref() == Some(&id)
                                        && t.status == crate::core::task::TaskStatus::Failed
                                        && t.task_type.is_core_installation()
                                        && !t.task_type.is_update()
                                });
                            if has_retryable_failed_task {
                                tracing::info!(
                                    "Marking stale installing instance {} as InstallFailed for retry",
                                    id
                                );
                                crate::core::launcher::mark_instance_install_failed(&path).await;
                            } else {
                                tracing::info!("Cleaning up zombie installing instance: {}", id);
                                if let Err(err) = tokio::fs::remove_dir_all(&path).await {
                                    tracing::warn!(
                                        "Failed to remove zombie installing instance {}: {}",
                                        id,
                                        err
                                    );
                                    crate::core::launcher::mark_instance_install_failed(&path).await;
                                }
                            }
                            continue;
                        } else {
                            tracing::warn!("Instance {} is marked as {:?} without active task. Skipping zombie auto-cleanup and resetting status.", id, status);
                            if config_path.exists()
                                && crate::core::launcher::update_instance_config(&path, |config| {
                                    config.set_status(crate::models::instance::InstanceStatus::Ready);
                                })
                                .await
                                .is_ok()
                            {
                                status = crate::models::instance::InstanceStatus::Ready;
                            }
                        }
                    }
                }

                if is_hidden {
                    continue;
                }

                if status.is_install_failed() {
                    tracing::debug!("Skipping failed installation directory {}", id);
                    continue;
                }

                // An instance MUST have its basic {id}.json file unless it is currently actively installing, updating, or cancelling
                if !status.is_busy() && !json_path.exists() {
                    tracing::warn!(
                        "Skipping invalid/empty instance directory {}: missing {}.json",
                        id,
                        id
                    );
                    continue;
                }

                // Read version JSON to extract metadata
                match tokio::fs::read_to_string(&json_path).await {
                    Ok(content) => {
                        let parsed_json_opt: Option<serde_json::Value> = serde_json::from_str(&content).ok();
                        // Parse basic info from JSON
                        let (
                            mut mc_version,
                            mut loader_type,
                            mut modpack_version,
                            mut modpack_type,
                            mut modpack_project_id,
                        ) = parse_version_json(&content, &id);

                        let mut loader_version = None;

                        if let Some(ref config) = config_opt {
                            if let Some(ref mc) = config.mc_version {
                                if !mc.is_empty() { mc_version = mc.clone(); }
                            }
                            if let Some(ref ld) = config.loader_type {
                                loader_type = format!("{:?}", ld);
                            }
                            if let Some(ref lv) = config.loader_version {
                                if !lv.is_empty() { loader_version = Some(lv.clone()); }
                            }
                            if config.modpack_version.is_some() {
                                modpack_version = config.modpack_version.clone();
                            }
                            if config.modpack_type.is_some() {
                                modpack_type = config.modpack_type.clone();
                            }
                            if config.modpack_project_id.is_some() {
                                modpack_project_id = config.modpack_project_id.clone();
                            }
                        }

                        if loader_version.is_none() && loader_type != "Vanilla" {
                            if let Some(ref json) = parsed_json_opt {
                                loader_version = crate::core::mod_loader::extract_loader_version_from_json(json, &id);
                            }
                        }

                        // Resolve actual MC version if it's pointing to a loader instance
                        if !is_known_mc_version(&mc_version) {
                            let mut current_version = mc_version.clone();
                            let mut depth = 0;
                            let mut reached_root = false;
                            while !is_known_mc_version(&current_version) && depth < 5 {
                                let inherited_path = versions_dir
                                    .join(&current_version)
                                    .join(format!("{}.json", current_version));
                                if let Ok(inherited_content) =
                                    tokio::fs::read_to_string(&inherited_path).await
                                {
                                    let (real_mc, ..) =
                                        parse_version_json(&inherited_content, &current_version);
                                    if real_mc == current_version || real_mc.is_empty() {
                                        reached_root = true;
                                        break;
                                    }
                                    current_version = real_mc;
                                } else {
                                    break;
                                }
                                depth += 1;
                            }

                            if is_known_mc_version(&current_version) || reached_root {
                                mc_version = current_version;
                            } else if let Some(extracted) =
                                extract_mc_version_from_id(&current_version)
                            {
                                mc_version = extracted;
                            } else if let Some(extracted) = extract_mc_version_from_id(&mc_version)
                            {
                                mc_version = extracted;
                            }
                        }

                        // Queue a background icon back-fill for modpack instances missing one
                        if icon_path.is_none() && !status.is_busy() {
                            if let (Some(mp_type), Some(pid)) = (&modpack_type, &modpack_project_id) {
                                if !pid.trim().is_empty() {
                                    icon_backfill.push(crate::core::instance_icon::IconBackfillCandidate {
                                        instance_id: id.clone(),
                                        instance_dir: path.clone(),
                                        modpack_type: mp_type.clone(),
                                        project_id: pid.clone(),
                                    });
                                }
                            }
                        }

                        instances.push(InstanceItem {
                            id: id.clone(),
                            name: id.clone(),
                            mc_version,
                            loader_type,
                            loader_version,
                            modpack_version,
                            modpack_type,
                            modpack_project_id,
                            server_id,
                            pack_version_id,
                            pack_file_name,
                            status,
                            icon_path: icon_path.map(|p| p.to_string_lossy().to_string()),
                        });
                    }
                    Err(e) => {
                        tracing::warn!("Failed to read version JSON for {}: {}", id, e);
                        let mut mc_version = extract_mc_version_from_id(&id).unwrap_or_default();
                        let mut loader_type = "Vanilla".to_string();
                        let mut loader_version = None;
                        let mut modpack_version = None;
                        let mut modpack_type = None;
                        let mut modpack_project_id = None;

                        if let Some(ref config) = config_opt {
                            if let Some(ref mc) = config.mc_version {
                                if !mc.is_empty() { mc_version = mc.clone(); }
                            }
                            if let Some(ref ld) = config.loader_type {
                                loader_type = format!("{:?}", ld);
                            }
                            if let Some(ref lv) = config.loader_version {
                                if !lv.is_empty() { loader_version = Some(lv.clone()); }
                            }
                            if config.modpack_version.is_some() {
                                modpack_version = config.modpack_version.clone();
                            }
                            if config.modpack_type.is_some() {
                                modpack_type = config.modpack_type.clone();
                            }
                            if config.modpack_project_id.is_some() {
                                modpack_project_id = config.modpack_project_id.clone();
                            }
                        }

                        // Add with default/parsed values
                        instances.push(InstanceItem {
                            id: id.clone(),
                            name: id.clone(),
                            mc_version,
                            loader_type,
                            loader_version,
                            modpack_version,
                            modpack_type,
                            modpack_project_id,
                            server_id,
                            pack_version_id,
                            pack_file_name,
                            status,
                            icon_path: icon_path.map(|p| p.to_string_lossy().to_string()),
                        });
                    }
                }
            }
        }
    }

    // Sort by name
    instances.sort_by(|a, b| a.name.cmp(&b.name));

    Ok((instances, icon_backfill))
}

struct ScanSharedState {
    in_flight_tx: Option<tokio::sync::broadcast::Sender<Result<Vec<InstanceItem>, String>>>,
    last_completed_at: Option<std::time::Instant>,
    last_result: Option<Vec<InstanceItem>>,
}

static SCAN_STATE: LazyLock<Mutex<ScanSharedState>> = LazyLock::new(|| {
    Mutex::new(ScanSharedState {
        in_flight_tx: None,
        last_completed_at: None,
        last_result: None,
    })
});

/// Invalidate the short-lived instance scan cache after mutating instance metadata or folders.
pub async fn invalidate_instance_scan_cache() {
    let mut state = SCAN_STATE.lock().await;
    state.last_completed_at = None;
    state.last_result = None;
}

/// Scan all locally installed instances from the versions directory.
/// Protected by Singleflight coalescing and a 200ms throttle cache against concurrent avalanche.
#[tauri::command]
pub async fn scan_installed_instances(
    app: tauri::AppHandle,
    task_manager: tauri::State<'_, crate::core::task::TaskManager>,
) -> Result<Vec<InstanceItem>, String> {
    let mut rx_opt = None;
    {
        let mut state = SCAN_STATE.lock().await;
        // 1. Throttle / Debounce cache: if completed within last 200ms, return cached
        if let (Some(completed_at), Some(ref res)) = (state.last_completed_at, &state.last_result) {
            if completed_at.elapsed() < std::time::Duration::from_millis(200) {
                return Ok(res.clone());
            }
        }
        // 2. In-flight coalescing: join existing scan if in progress
        if let Some(ref tx) = state.in_flight_tx {
            rx_opt = Some(tx.subscribe());
        } else {
            let (tx, _) = tokio::sync::broadcast::channel(1);
            state.in_flight_tx = Some(tx);
        }
    }

    if let Some(mut rx) = rx_opt {
        match rx.recv().await {
            Ok(res) => return res,
            Err(_) => {
                // Sender was dropped or lagged, continue to fresh scan fallback
            }
        }
    }

    // Execute actual scan
    let res = scan_installed_instances_impl(&app, &task_manager).await;

    // Broadcast result and update cache
    {
        let mut state = SCAN_STATE.lock().await;
        if let Some(tx) = state.in_flight_tx.take() {
            let _ = tx.send(res.clone());
        }
        if let Ok(ref instances) = res {
            state.last_completed_at = Some(std::time::Instant::now());
            state.last_result = Some(instances.clone());
        }
    }

    res
}

async fn scan_installed_instances_impl(
    app: &tauri::AppHandle,
    task_manager: &crate::core::task::TaskManager,
) -> Result<Vec<InstanceItem>, String> {
    tracing::debug!("Scanning installed instances...");

    let base_dir = get_minecraft_base();
    let versions_dir = base_dir.join("versions");

    if !versions_dir.exists() {
        tracing::debug!("Versions directory does not exist, returning empty list");
        return Ok(Vec::new());
    }

    // Load running instances from launcher state
    let running_instances_set: std::collections::HashSet<String> =
        if let Some(state) = app.try_state::<crate::core::launcher::RunningInstances>() {
            state.get_running_instances().await
        } else {
            std::collections::HashSet::new()
        };

    // Load all tasks from DB once to avoid locking inside loop
    let tasks = task_manager.load_history().await.unwrap_or_default();
    let mut task_ctx = task_manager.task_context(&tasks);
    task_ctx.running_instances = Some(&running_instances_set);

    let (instances, icon_backfill) =
        scan_installed_instances_internal(&versions_dir, &task_ctx).await?;

    crate::core::instance_icon::schedule_icon_backfill(app.clone(), icon_backfill);

    tracing::debug!("Found {} installed instances", instances.len());
    Ok(instances)
}

/// Parse version JSON content to extract Minecraft version and loader type.
pub fn parse_version_json(
    content: &str,
    id: &str,
) -> (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    // Try to parse as JSON
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(json) => {
            // Determine loader type based on id first, then inheritsFrom, then mainClass
            let id_lower = id.to_lowercase();
            let inherits_from = json
                .get("inheritsFrom")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let inherits_lower = inherits_from.to_lowercase();

            let loader_type =
                if id_lower.contains("neoforge") || inherits_lower.contains("neoforge") {
                    "NeoForge"
                } else if id_lower.contains("forge") || inherits_lower.contains("forge") {
                    "Forge"
                } else if id_lower.contains("fabric") || inherits_lower.contains("fabric") {
                    "Fabric"
                } else {
                    let main_class = json.get("mainClass").and_then(|v| v.as_str()).unwrap_or("");
                    let mc_args = json
                        .get("minecraftArguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");

                    let mut check_forge = false;
                    let mut check_fabric = false;
                    let mut check_neoforge = false;

                    let mut check_str = |s: &str| {
                        let lower = s.to_lowercase();
                        if lower.contains("fabric") {
                            check_fabric = true;
                        }
                        if lower.contains("neoforge") {
                            check_neoforge = true;
                        }
                        if lower.contains("forge")
                            || lower.contains("fml")
                            || lower.contains("bootstraplauncher")
                        {
                            check_forge = true;
                        }
                    };

                    check_str(main_class);
                    check_str(mc_args);

                    if let Some(args) = json.get("arguments") {
                        if let Some(game) = args.get("game") {
                            if let Some(arr) = game.as_array() {
                                for item in arr {
                                    if let Some(s) = item.as_str() {
                                        check_str(s);
                                    } else if let Some(obj) = item.as_object() {
                                        if let Some(value) = obj.get("value") {
                                            match value {
                                                serde_json::Value::String(s) => check_str(s),
                                                serde_json::Value::Array(values) => {
                                                    for v in values {
                                                        if let Some(s) = v.as_str() {
                                                            check_str(s);
                                                        }
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if check_fabric {
                        "Fabric"
                    } else if check_neoforge {
                        "NeoForge"
                    } else if check_forge {
                        "Forge"
                    } else {
                        "Vanilla"
                    }
                };

            // Extract Minecraft version
            // For Fabric/Forge, inheritsFrom contains the base version
            let mc_version = json
                .get("inheritsFrom")
                .and_then(|v| v.as_str())
                .map(String::from)
                .or_else(|| {
                    json.get("clientVersion")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                })
                .or_else(|| json.get("id").and_then(|v| v.as_str()).map(String::from))
                .unwrap_or_else(|| {
                    // Fallback to folder name if nothing else works
                    extract_mc_version_from_id(id).unwrap_or_default()
                });

            // Extract Modpack Info
            let modpack_version = json
                .get("modpackVersion")
                .and_then(|v| v.as_str())
                .map(String::from);
            let modpack_type = json
                .get("modpackType")
                .and_then(|v| v.as_str())
                .map(String::from);
            let modpack_project_id = json
                .get("modpackProjectId")
                .and_then(|v| v.as_str())
                .map(String::from);

            (
                mc_version,
                loader_type.to_string(),
                modpack_version,
                modpack_type,
                modpack_project_id,
            )
        }
        Err(_) => {
            // Fallback: extract from id
            let loader_type = if id.to_lowercase().contains("fabric") {
                "Fabric"
            } else if id.to_lowercase().contains("forge") {
                "Forge"
            } else if id.to_lowercase().contains("neoforge") {
                "NeoForge"
            } else {
                "Vanilla"
            };
            (
                extract_mc_version_from_id(id).unwrap_or_default(),
                loader_type.to_string(),
                None,
                None,
                None,
            )
        }
    }
}

/// Covers 2026-2030 year-based Minecraft versions while staying below legacy
/// Forge 1.15/1.16 majors (31.x-36.x) and modern Forge majors (37.x+).
const YEAR_BASED_MC_VERSION_RANGE: std::ops::RangeInclusive<u32> = 26..=30;

fn has_loader_keyword(ver: &str) -> bool {
    let lower = ver.to_lowercase();
    ["fabric", "forge", "neoforge", "quilt", "optifine", "loader"]
        .iter()
        .any(|kw| lower.contains(kw))
}

fn is_year_based_mc_numeric(numeric: &str) -> bool {
    let segments: Vec<&str> = numeric.split('.').collect();
    if !(2..=3).contains(&segments.len())
        || segments
            .iter()
            .any(|seg| seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let Ok(major) = segments[0].parse::<u32>() else {
        return false;
    };
    if !YEAR_BASED_MC_VERSION_RANGE.contains(&major) {
        return false;
    }
    let Ok(minor) = segments[1].parse::<u32>() else {
        return false;
    };
    if !(1..=12).contains(&minor) {
        return false;
    }
    if let Some(patch_str) = segments.get(2) {
        let Ok(patch) = patch_str.parse::<u32>() else {
            return false;
        };
        if patch > 15 {
            return false;
        }
    }
    true
}

/// Returns true if `ver` is a classic `1.x` Minecraft version string
/// (e.g. `1.15.2`, `1.16.4`, `1.20.1`, `1.21.4-pre1`), rejecting loader IDs.
pub(crate) fn is_classic_mc_version(ver: &str) -> bool {
    let trimmed = ver.trim();
    if trimmed.is_empty() || has_loader_keyword(trimmed) {
        return false;
    }
    let numeric_prefix = trimmed.split('-').next().unwrap_or(trimmed);
    let segments: Vec<&str> = numeric_prefix.split('.').collect();
    if !(2..=3).contains(&segments.len())
        || segments
            .iter()
            .any(|seg| seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    segments[0] == "1"
}

fn is_classic_snapshot(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 5
        && token.is_ascii()
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2] == b'w'
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
        && (bytes.len() == 5 || bytes[5].is_ascii_alphabetic())
}

/// Returns true if `ver` looks like a concrete Minecraft version string
/// (classic `1.x`, year-based `26.x+`, or classic snapshot `YYwWWa`),
/// rejecting loader/wrapper instance IDs.
pub(crate) fn is_known_mc_version(ver: &str) -> bool {
    let trimmed = ver.trim();
    if trimmed.is_empty() || has_loader_keyword(trimmed) {
        return false;
    }
    if is_classic_snapshot(trimmed) || is_classic_mc_version(trimmed) {
        return true;
    }

    let numeric_prefix = trimmed.split('-').next().unwrap_or(trimmed);
    is_year_based_mc_numeric(numeric_prefix)
}

/// Extract Minecraft version from instance ID string.
fn extract_mc_version_from_id(id: &str) -> Option<String> {
    // Common patterns: "1.20.1", "1.20.1-Fabric", "Fabric-1.20.1-0.15.11",
    // "26.1-neoforge-26.1.0.5", "fabric-loader-0.16.9-26.1.2", "forge-26.1-55.0.1".
    let parts: Vec<&str> = id.split(['-', '_']).collect();

    // Pass 1: Classic "1.x" numeric version tokens.
    for part in &parts {
        if part.starts_with("1.")
            && part.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && !part.ends_with('.')
        {
            let dots = part.matches('.').count();
            if (1..=3).contains(&dots) {
                return Some((*part).to_string());
            }
        }
    }

    // Pass 2: Classic snapshot tokens (e.g. "24w14a").
    for part in &parts {
        if is_classic_snapshot(part) {
            return Some((*part).to_string());
        }
    }

    // Pass 3: Year-based version tokens ("26.1", "26.1.2", etc.) with loader-version guards.
    for (i, part) in parts.iter().enumerate() {
        if !is_year_based_mc_numeric(part) {
            continue;
        }

        if let Some(prev) = i.checked_sub(1).and_then(|idx| parts.get(idx)) {
            let prev_lower = prev.to_lowercase();
            if prev_lower == "loader" {
                continue;
            }
            if prev_lower == "forge" || prev_lower == "neoforge" {
                let next_starts_digit = parts
                    .get(i + 1)
                    .and_then(|s| s.bytes().next())
                    .is_some_and(|b| b.is_ascii_digit());
                if !next_starts_digit {
                    continue;
                }
            }
        }

        return Some((*part).to_string());
    }

    None
}

/// Get detailed information about a specific instance.
#[tauri::command]
pub async fn get_instance_details(version_id: String) -> Result<InstanceItem, String> {
    let base_dir = get_minecraft_base();
    get_instance_details_in_base(base_dir, &version_id).await
}

pub(crate) async fn get_instance_details_in_base(
    base_dir: &std::path::Path,
    version_id: &str,
) -> Result<InstanceItem, String> {
    let instance_dir = base_dir.join("versions").join(version_id);
    let json_path = instance_dir.join(format!("{}.json", version_id));

    if !json_path.exists() {
        return Err(format!("Instance {} not found", version_id));
    }

    let content = tokio::fs::read_to_string(&json_path)
        .await
        .map_err(|e| format!("Failed to read version JSON: {}", e))?;

    let (mut mc_version, mut loader_type, mut modpack_version, mut modpack_type, mut modpack_project_id) =
        parse_version_json(&content, version_id);

    // Read dlml.json for core metadata and bindings
    let config_path = instance_dir.join("dlml.json");
    let mut server_id = None;
    let mut pack_version_id = None;
    let mut pack_file_name = None;
    let mut status = crate::models::instance::InstanceStatus::Ready;
    let mut icon_name = None;
    let mut loader_version = None;

    if config_path.exists() {
        if let Ok(content) = tokio::fs::read_to_string(&config_path).await {
            let has_legacy_fields = crate::core::launcher::InstanceConfig::has_legacy_status_in_json(&content);
            if let Ok(mut config) =
                serde_json::from_str::<crate::core::launcher::InstanceConfig>(&content)
            {
                if has_legacy_fields {
                    if let Ok(cleaned) = crate::core::launcher::update_instance_config(&instance_dir, |_| {}).await {
                        config = cleaned;
                    }
                }
                status = config.effective_status();
                server_id = config.server_id.clone();
                pack_version_id = config.pack_version_id.clone();
                pack_file_name = config.pack_file_name.clone();
                icon_name = config.icon.clone();
                
                // Override metadata with dlml.json if available
                if let Some(mc) = &config.mc_version {
                    if !mc.is_empty() { mc_version = mc.clone(); }
                }
                if let Some(ld) = &config.loader_type {
                    loader_type = format!("{:?}", ld);
                }
                if config.modpack_version.is_some() {
                    modpack_version = config.modpack_version.clone();
                }
                if config.modpack_type.is_some() {
                    modpack_type = config.modpack_type.clone();
                }
                if config.modpack_project_id.is_some() {
                    modpack_project_id = config.modpack_project_id.clone();
                }
                if let Some(lv) = &config.loader_version {
                    if !lv.is_empty() {
                        loader_version = Some(lv.clone());
                    }
                }
            }
        }
    }

    // Resolve actual MC version if still missing or invalid
    if !is_known_mc_version(&mc_version) {
        let mut current_version = mc_version.clone();
        let mut depth = 0;
        let mut reached_root = false;
        while !is_known_mc_version(&current_version) && depth < 5 {
            let inherited_path = base_dir
                .join("versions")
                .join(&current_version)
                .join(format!("{}.json", current_version));
            if let Ok(inherited_content) = tokio::fs::read_to_string(&inherited_path).await {
                let (real_mc, ..) = parse_version_json(&inherited_content, &current_version);
                if real_mc == current_version || real_mc.is_empty() {
                    reached_root = true;
                    break;
                }
                current_version = real_mc;
            } else {
                break;
            }
            depth += 1;
        }

        if is_known_mc_version(&current_version) || reached_root {
            mc_version = current_version;
        } else if let Some(extracted) = extract_mc_version_from_id(&current_version) {
            mc_version = extracted;
        } else if let Some(extracted) = extract_mc_version_from_id(&mc_version) {
            mc_version = extracted;
        }
    }

    let icon_path = crate::core::instance_icon::resolve_icon_path(&instance_dir, icon_name.as_deref())
        .await
        .map(|p| p.to_string_lossy().to_string());

    if loader_version.is_none() && loader_type != "Vanilla" {
        if let Ok(c) = tokio::fs::read_to_string(&json_path).await {
            if let Ok(pj) = serde_json::from_str::<serde_json::Value>(&c) {
                loader_version = crate::core::mod_loader::extract_loader_version_from_json(&pj, version_id);
            }
        }
    }

    Ok(InstanceItem {
        id: version_id.to_string(),
        name: version_id.to_string(),
        mc_version,
        loader_type,
        loader_version,
        modpack_version,
        modpack_type,
        modpack_project_id,
        server_id,
        pack_version_id,
        pack_file_name,
        status,
        icon_path,
    })
}

/// Compute the base directory for a specific instance/version.
///
/// Centralizes the instance layout so commands stay in sync if the structure changes.
fn get_instance_dir(version_id: &str) -> std::path::PathBuf {
    get_minecraft_base().join("versions").join(version_id)
}

/// Open the instance folder in the system file manager.
#[tauri::command]
pub async fn open_instance_folder(version_id: String) -> Result<(), String> {
    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    let instance_dir = get_instance_dir(&version_id);

    // Ensure directory exists — create it if missing so the user sees an empty folder
    tokio::fs::create_dir_all(&instance_dir)
        .await
        .map_err(|e| format!("Failed to create instance directory: {}", e))?;

    // Open in system file manager (Explorer / Finder / xdg-open)
    open::that(&instance_dir).map_err(|e| format!("Failed to open folder: {}", e))?;

    tracing::info!("Opened instance folder: {}", instance_dir.display());
    Ok(())
}

/// Open a specific subfolder of an instance in the system file manager.
#[tauri::command]
pub async fn open_instance_subfolder(version_id: String, subfolder: String) -> Result<(), String> {
    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    let mut target_dir = get_instance_dir(&version_id);

    // Prevent path traversal
    if subfolder.contains("..") || subfolder.contains("/") || subfolder.contains("\\") {
        return Err("Invalid subfolder name".to_string());
    }

    target_dir = target_dir.join(subfolder);

    // Ensure directory exists (async, idempotent)
    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|e| format!("Failed to create directory: {}", e))?;

    open::that(&target_dir).map_err(|e| format!("Failed to open folder: {}", e))?;

    tracing::info!("Opened instance subfolder: {}", target_dir.display());
    Ok(())
}

async fn check_instance_busy(
    version_id: &str,
    instance_dir: &std::path::Path,
    task_manager: &crate::core::task::TaskManager,
) -> bool {
    if task_manager.is_instance_starting(version_id) || task_manager.is_instance_busy(version_id).await {
        return true;
    }

    let config_path = instance_dir.join("dlml.json");
    if config_path.exists() {
        if let Ok(content) = tokio::fs::read_to_string(&config_path).await {
            if let Ok(config) = serde_json::from_str::<crate::core::launcher::InstanceConfig>(&content) {
                if config.effective_status().is_busy() {
                    return true;
                }
            }
        }
    }
    
    let tasks = task_manager.load_history().await.unwrap_or_default();
    for task in &tasks {
        if let Some(tid) = task.task_type.instance_id() {
            if tid == version_id && task.status.is_active() {
                return true;
            }
        }
    }
    false
}

/// Delete an instance (removes version directory).
#[tauri::command]
pub async fn delete_instance(
    version_id: String,
    app: tauri::AppHandle,
    task_manager: tauri::State<'_, crate::core::task::TaskManager>,
    running_instances: tauri::State<'_, crate::core::launcher::RunningInstances>,
) -> Result<(), String> {
    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err(format!("Invalid instance name: {}", version_id));
    }
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&version_id);

    if !instance_dir.exists() {
        return Err(format!("Instance {} not found", version_id));
    }

    {
        let map = running_instances.0.lock().await;
        if map.contains_key(&version_id) {
            return Err(format!("Cannot delete instance {} because it is currently running", version_id));
        }
    }

    if check_instance_busy(&version_id, &instance_dir, &task_manager).await {
        return Err(format!("Cannot delete instance {} while it is installing or updating", version_id));
    }

    // Coordinate instance deletion with asset applications via per-instance lock
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let instance_lock = crate::core::drop_install::get_instance_lock(&version_id);
    let _instance_guard = instance_lock.lock().await;

    if check_instance_busy(&version_id, &instance_dir, &task_manager).await {
        return Err(format!("Cannot delete instance {} while it is installing or updating", version_id));
    }

    if !instance_dir.exists() {
        return Ok(());
    }

    // Use blocking remove_dir_all since the recursive directory removal
    // doesn't work well with async
    tokio::task::spawn_blocking(move || {
        std::fs::remove_dir_all(&instance_dir)
            .map_err(|e| format!("Failed to delete instance directory: {}", e))
    })
    .await
    .map_err(|e| format!("Task join error: {}", e))??;

    if let Some(stats_db) = app.try_state::<crate::core::statistics::StatisticsDb>() {
        if let Err(e) = stats_db.delete_stats(version_id.clone()).await {
            tracing::warn!("Failed to delete statistics for instance {}: {}", version_id, e);
        }
    }

    if let Some(screenshots_db) = app.try_state::<crate::core::screenshots::ScreenshotsDb>() {
        if let Err(e) = screenshots_db.delete_instance(version_id.clone()).await {
            tracing::warn!(
                "Failed to delete screenshot favorites for instance {}: {}",
                version_id,
                e
            );
        }
    }

    tracing::info!("Deleted instance: {}", version_id);

    // Automatically trigger debounced garbage collection of the global mod cache
    crate::core::cache::trigger_auto_gc(app);

    Ok(())
}

async fn rename_file_case_safe(
    old_path: &std::path::Path,
    new_path: &std::path::Path,
    is_case_only: bool,
) -> Result<bool, String> {
    if !tokio::fs::try_exists(old_path)
        .await
        .map_err(|e| format!("Failed to check {:?}: {}", old_path, e))?
    {
        return Ok(false);
    }
    if is_case_only {
        let tmp_path = old_path.with_file_name(format!(
            ".dlml_rename_tmp_{}",
            uuid::Uuid::new_v4().simple()
        ));
        tokio::fs::rename(old_path, &tmp_path)
            .await
            .map_err(|e| format!("Failed to stage rename for {:?}: {}", old_path, e))?;
        if let Err(e) = tokio::fs::rename(&tmp_path, new_path).await {
            let _ = tokio::fs::rename(&tmp_path, old_path).await;
            return Err(format!("Failed to finalize rename to {:?}: {}", new_path, e));
        }
    } else {
        tokio::fs::rename(old_path, new_path)
            .await
            .map_err(|e| format!("Failed to rename {:?} to {:?}: {}", old_path, new_path, e))?;
    }
    Ok(true)
}

async fn rename_dir_case_safe(
    old_dir: &std::path::Path,
    new_dir: &std::path::Path,
    is_case_only: bool,
) -> Result<(), String> {
    if is_case_only {
        let parent = old_dir
            .parent()
            .ok_or_else(|| "Instance directory has no parent".to_string())?;
        let temp_dir = parent.join(format!(".rename_tmp_{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::rename(old_dir, &temp_dir)
            .await
            .map_err(|e| format!("Failed to stage instance directory rename: {}", e))?;
        if let Err(e) = tokio::fs::rename(&temp_dir, new_dir).await {
            let _ = tokio::fs::rename(&temp_dir, old_dir).await;
            return Err(format!("Failed to finalize instance directory rename: {}", e));
        }
    } else {
        tokio::fs::rename(old_dir, new_dir)
            .await
            .map_err(|e| format!("Failed to rename instance directory: {}", e))?;
    }
    Ok(())
}

fn rebase_task_dest_path(
    dest_path: &str,
    old_dir: &std::path::Path,
    new_dir: &std::path::Path,
) -> Option<String> {
    if let Ok(rel) = std::path::Path::new(dest_path).strip_prefix(old_dir) {
        return Some(new_dir.join(rel).to_string_lossy().to_string());
    }
    let norm_dest = dest_path.replace('\\', "/");
    let norm_old = old_dir.to_string_lossy().replace('\\', "/");
    let norm_old_trimmed = norm_old.trim_end_matches('/');
    if let Some(rest) = norm_dest.strip_prefix(norm_old_trimmed) {
        if rest.is_empty() || rest.starts_with('/') {
            let rel_trimmed = rest.trim_start_matches('/');
            let mut rebased = new_dir.to_path_buf();
            for part in rel_trimmed.split('/').filter(|p| !p.is_empty()) {
                rebased.push(part);
            }
            return Some(rebased.to_string_lossy().to_string());
        }
    }
    None
}

struct DependentInstanceJson {
    id: String,
    json_path: std::path::PathBuf,
    orig_bytes: Vec<u8>,
    json_val: serde_json::Value,
}

async fn collect_dependent_instance_jsons(
    versions_dir: &std::path::Path,
    target_id: &str,
) -> Result<Vec<DependentInstanceJson>, String> {
    let mut dependents = Vec::new();
    let mut entries = tokio::fs::read_dir(versions_dir)
        .await
        .map_err(|e| format!("Failed to read versions directory: {}", e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read versions entry: {}", e))?
    {
        let entry_path = entry.path();
        let is_dir = match tokio::fs::metadata(&entry_path).await {
            Ok(m) => m.is_dir(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "Failed to inspect instance directory {:?}: {}",
                    entry_path, e
                ));
            }
        };
        if !is_dir {
            continue;
        }
        let other_id = entry.file_name().to_string_lossy().to_string();
        if other_id == target_id {
            continue;
        }
        let other_json_path = entry_path.join(format!("{}.json", other_id));
        if !tokio::fs::try_exists(&other_json_path).await.map_err(|e| {
            format!(
                "Failed to check dependent instance JSON {:?}: {}",
                other_json_path, e
            )
        })? {
            continue;
        }
        let orig_bytes = tokio::fs::read(&other_json_path).await.map_err(|e| {
            format!(
                "Failed to read dependent instance JSON {:?}: {}",
                other_json_path, e
            )
        })?;
        let json_val = match serde_json::from_slice::<serde_json::Value>(&orig_bytes) {
            Ok(val) => val,
            Err(e) => {
                tracing::warn!(
                    "Skipping malformed version JSON {:?} while scanning dependents of {}: {}",
                    other_json_path,
                    target_id,
                    e
                );
                continue;
            }
        };
        let inherits_matches = json_val
            .get("inheritsFrom")
            .and_then(|v| v.as_str())
            .is_some_and(|v| v == target_id);
        if inherits_matches {
            dependents.push(DependentInstanceJson {
                id: other_id,
                json_path: other_json_path,
                orig_bytes,
                json_val,
            });
        }
    }
    Ok(dependents)
}

async fn find_dependent_instances(
    versions_dir: &std::path::Path,
    target_id: &str,
) -> Result<Vec<String>, String> {
    let dependents = collect_dependent_instance_jsons(versions_dir, target_id).await?;
    Ok(dependents.into_iter().map(|d| d.id).collect())
}

enum VersionJsonPlan {
    None,
    RenameRaw,
    Update {
        orig_bytes: Vec<u8>,
        updated_bytes: Vec<u8>,
    },
}

struct DependentJsonUpdate {
    json_path: std::path::PathBuf,
    orig_bytes: Vec<u8>,
    updated_bytes: Vec<u8>,
}

struct RenameCommitPlan {
    version_json: VersionJsonPlan,
    dlml_orig_bytes: Option<Vec<u8>>,
    tasks_update: Option<(Vec<u8>, Vec<u8>)>,
    dependent_updates: Vec<DependentJsonUpdate>,
}

enum RollbackStep {
    RenameDir {
        from: std::path::PathBuf,
        to: std::path::PathBuf,
        is_case_only: bool,
    },
    RenameFile {
        from: std::path::PathBuf,
        to: std::path::PathBuf,
        is_case_only: bool,
    },
    RestoreVersionJsonFromBackup {
        new_json_path: std::path::PathBuf,
        old_json_path: std::path::PathBuf,
        backup_json: std::path::PathBuf,
        orig_bytes: Vec<u8>,
    },
    RestoreFile {
        path: std::path::PathBuf,
        orig_bytes: Vec<u8>,
    },
}

/// Read, validate, and prepare all metadata transformations before mutating the filesystem.
async fn prepare_rename_commit_plan(
    versions_dir: &std::path::Path,
    old_dir: &std::path::Path,
    new_dir: &std::path::Path,
    old_id: &str,
    new_id: &str,
) -> Result<RenameCommitPlan, String> {
    // 1. Validate dlml.json if present so malformed configs fail before any directory rename
    let old_config_path = old_dir.join("dlml.json");
    let (dlml_orig_bytes, dlml_mc) = if tokio::fs::try_exists(&old_config_path)
        .await
        .map_err(|e| format!("Failed to check dlml.json: {}", e))?
    {
        let orig_bytes = tokio::fs::read(&old_config_path)
            .await
            .map_err(|e| format!("Failed to read instance config: {}", e))?;
        let config = serde_json::from_slice::<crate::core::launcher::InstanceConfig>(&orig_bytes)
            .map_err(|e| format!("Failed to parse instance config: {}", e))?;
        let mc_version = config.mc_version.filter(|s| !s.trim().is_empty());
        (Some(orig_bytes), mc_version)
    } else {
        (None, None)
    };

    // 2. Read and prepare <old_id>.json -> <new_id>.json
    let old_json_path = old_dir.join(format!("{}.json", old_id));
    let version_json = if tokio::fs::try_exists(&old_json_path)
        .await
        .map_err(|e| format!("Failed to check version JSON: {}", e))?
    {
        let orig_bytes = tokio::fs::read(&old_json_path)
            .await
            .map_err(|e| format!("Failed to read version JSON: {}", e))?;
        if let Ok(content) = std::str::from_utf8(&orig_bytes) {
            if let Ok(mut json_val) = serde_json::from_str::<serde_json::Value>(content) {
                if let Some(obj) = json_val.as_object_mut() {
                    let has_inherits = obj
                        .get("inheritsFrom")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty());
                    let has_client_version = obj
                        .get("clientVersion")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty());
                    if !has_inherits && !has_client_version {
                        let (parsed_mc, ..) = parse_version_json(content, old_id);
                        let preserved_mc = dlml_mc.unwrap_or(parsed_mc);
                        if !preserved_mc.is_empty() {
                            obj.insert(
                                "clientVersion".to_string(),
                                serde_json::json!(preserved_mc),
                            );
                        }
                    }
                    obj.insert("id".to_string(), serde_json::json!(new_id));
                }
                let updated = serde_json::to_string_pretty(&json_val)
                    .map_err(|e| format!("Failed to serialize version JSON: {}", e))?;
                VersionJsonPlan::Update {
                    orig_bytes,
                    updated_bytes: updated.into_bytes(),
                }
            } else {
                VersionJsonPlan::RenameRaw
            }
        } else {
            VersionJsonPlan::RenameRaw
        }
    } else {
        VersionJsonPlan::None
    };

    // 3. Validate and prepare modpack_tasks.json destination path rebasing
    let old_tasks_path = old_dir.join("modpack_tasks.json");
    let tasks_update = if tokio::fs::try_exists(&old_tasks_path)
        .await
        .map_err(|e| format!("Failed to check modpack_tasks.json: {}", e))?
    {
        let orig_bytes = tokio::fs::read(&old_tasks_path)
            .await
            .map_err(|e| format!("Failed to read modpack_tasks.json: {}", e))?;
        let mut tasks = serde_json::from_slice::<Vec<crate::downloader::DownloadTask>>(&orig_bytes)
            .map_err(|e| format!("Failed to parse modpack_tasks.json: {}", e))?;
        let mut changed = false;
        for task in &mut tasks {
            if let Some(updated_dest) = rebase_task_dest_path(&task.dest_path, old_dir, new_dir) {
                task.dest_path = updated_dest;
                changed = true;
            }
        }
        if changed {
            let serialized = serde_json::to_string_pretty(&tasks)
                .map_err(|e| format!("Failed to serialize modpack_tasks.json: {}", e))?;
            Some((orig_bytes, serialized.into_bytes()))
        } else {
            None
        }
    } else {
        None
    };

    // 4. Collect and prepare dependent instances' inheritsFrom updates
    let dependents = collect_dependent_instance_jsons(versions_dir, old_id).await?;
    let mut dependent_updates = Vec::with_capacity(dependents.len());
    for mut dep in dependents {
        if let Some(obj) = dep.json_val.as_object_mut() {
            obj.insert("inheritsFrom".to_string(), serde_json::json!(new_id));
        }
        let updated = serde_json::to_string_pretty(&dep.json_val).map_err(|e| {
            format!(
                "Failed to serialize dependent instance JSON for {}: {}",
                dep.id, e
            )
        })?;
        dependent_updates.push(DependentJsonUpdate {
            json_path: dep.json_path,
            orig_bytes: dep.orig_bytes,
            updated_bytes: updated.into_bytes(),
        });
    }

    Ok(RenameCommitPlan {
        version_json,
        dlml_orig_bytes,
        tasks_update,
        dependent_updates,
    })
}

async fn swap_version_json_with_backup(
    old_json_path: &std::path::Path,
    new_json_path: &std::path::Path,
    updated_bytes: &[u8],
) -> Result<std::path::PathBuf, String> {
    let parent = old_json_path
        .parent()
        .ok_or_else(|| "Version JSON path has no parent directory".to_string())?;
    let unique = uuid::Uuid::new_v4().simple();
    let temp_json = parent.join(format!(".dlml_rename_tmp_{}", unique));
    let backup_json = parent.join(format!(".dlml_rename_bak_{}", unique));

    crate::core::fs_utils::write_file_atomic(&temp_json, updated_bytes)
        .await
        .map_err(|e| format!("Failed to write temporary version JSON: {}", e))?;

    if let Err(e) = tokio::fs::rename(old_json_path, &backup_json).await {
        let _ = tokio::fs::remove_file(&temp_json).await;
        return Err(format!("Failed to backup old version JSON: {}", e));
    }
    if let Err(e) = tokio::fs::rename(&temp_json, new_json_path).await {
        let _ = tokio::fs::rename(&backup_json, old_json_path).await;
        let _ = tokio::fs::remove_file(&temp_json).await;
        return Err(format!("Failed to finalize version JSON rename: {}", e));
    }

    Ok(backup_json)
}

async fn restore_version_json_from_backup(
    new_json_path: &std::path::Path,
    old_json_path: &std::path::Path,
    backup_json: &std::path::Path,
    orig_bytes: &[u8],
) -> Result<(), String> {
    let mut remove_err: Option<String> = None;
    if tokio::fs::try_exists(new_json_path).await.unwrap_or(false) {
        if let Err(e) = tokio::fs::remove_file(new_json_path).await {
            remove_err = Some(format!("Failed to remove {:?}: {}", new_json_path, e));
        }
    }

    if tokio::fs::try_exists(backup_json).await.unwrap_or(false) {
        match tokio::fs::rename(backup_json, old_json_path).await {
            Ok(()) => return remove_err.map_or(Ok(()), Err),
            Err(rename_err) => {
                crate::core::fs_utils::write_file_atomic(old_json_path, orig_bytes)
                    .await
                    .map_err(|write_err| {
                        format!(
                            "Failed to restore {:?} from backup ({}) or fallback write ({})",
                            old_json_path, rename_err, write_err
                        )
                    })?;
                let _ = tokio::fs::remove_file(backup_json).await;
                return remove_err.map_or(Ok(()), Err);
            }
        }
    }

    crate::core::fs_utils::write_file_atomic(old_json_path, orig_bytes)
        .await
        .map_err(|e| format!("Failed to restore {:?}: {}", old_json_path, e))?;
    remove_err.map_or(Ok(()), Err)
}

async fn execute_rollback(steps: Vec<RollbackStep>) -> Vec<String> {
    let mut errors = Vec::new();
    for step in steps.into_iter().rev() {
        let res = match step {
            RollbackStep::RenameDir {
                from,
                to,
                is_case_only,
            } => rename_dir_case_safe(&from, &to, is_case_only).await,
            RollbackStep::RenameFile {
                from,
                to,
                is_case_only,
            } => rename_file_case_safe(&from, &to, is_case_only)
                .await
                .map(|_| ()),
            RollbackStep::RestoreVersionJsonFromBackup {
                new_json_path,
                old_json_path,
                backup_json,
                orig_bytes,
            } => {
                restore_version_json_from_backup(
                    &new_json_path,
                    &old_json_path,
                    &backup_json,
                    &orig_bytes,
                )
                .await
            }
            RollbackStep::RestoreFile { path, orig_bytes } => {
                crate::core::fs_utils::write_file_atomic(&path, &orig_bytes)
                    .await
                    .map_err(|e| format!("Failed to restore {:?}: {}", path, e))
            }
        };
        if let Err(e) = res {
            tracing::error!("Instance rename rollback step failed: {}", e);
            errors.push(e);
        }
    }
    errors
}

struct RenameTarget<'a> {
    old_dir: &'a std::path::Path,
    new_dir: &'a std::path::Path,
    old_id: &'a str,
    new_id: &'a str,
    is_case_only: bool,
}

#[derive(Default)]
struct RenameTxState {
    rollback: Vec<RollbackStep>,
    cleanup_files: Vec<std::path::PathBuf>,
}

async fn apply_rename_plan_steps(
    target: &RenameTarget<'_>,
    plan: RenameCommitPlan,
    tx: &mut RenameTxState,
) -> Result<(), String> {
    let old_dir = target.old_dir;
    let new_dir = target.new_dir;
    let old_id = target.old_id;
    let new_id = target.new_id;
    let is_case_only = target.is_case_only;

    // 1. Rename instance directory
    rename_dir_case_safe(old_dir, new_dir, is_case_only).await?;
    tx.rollback.push(RollbackStep::RenameDir {
        from: new_dir.to_path_buf(),
        to: old_dir.to_path_buf(),
        is_case_only,
    });

    // 2. Rename <old_id>.jar -> <new_id>.jar and <old_id>.json.bak -> <new_id>.json.bak
    let old_jar_path = new_dir.join(format!("{}.jar", old_id));
    let new_jar_path = new_dir.join(format!("{}.jar", new_id));
    if rename_file_case_safe(&old_jar_path, &new_jar_path, is_case_only).await? {
        tx.rollback.push(RollbackStep::RenameFile {
            from: new_jar_path,
            to: old_jar_path,
            is_case_only,
        });
    }

    let old_bak_path = new_dir.join(format!("{}.json.bak", old_id));
    let new_bak_path = new_dir.join(format!("{}.json.bak", new_id));
    if rename_file_case_safe(&old_bak_path, &new_bak_path, is_case_only).await? {
        tx.rollback.push(RollbackStep::RenameFile {
            from: new_bak_path,
            to: old_bak_path,
            is_case_only,
        });
    }

    // 3. Swap and update <old_id>.json -> <new_id>.json (keep backup until transaction commits)
    let old_json_path = new_dir.join(format!("{}.json", old_id));
    let new_json_path = new_dir.join(format!("{}.json", new_id));
    match plan.version_json {
        VersionJsonPlan::None => {}
        VersionJsonPlan::RenameRaw => {
            if rename_file_case_safe(&old_json_path, &new_json_path, is_case_only).await? {
                tx.rollback.push(RollbackStep::RenameFile {
                    from: new_json_path,
                    to: old_json_path,
                    is_case_only,
                });
            }
        }
        VersionJsonPlan::Update {
            orig_bytes,
            updated_bytes,
        } => {
            let backup_json =
                swap_version_json_with_backup(&old_json_path, &new_json_path, &updated_bytes)
                    .await?;
            tx.cleanup_files.push(backup_json.clone());
            tx.rollback.push(RollbackStep::RestoreVersionJsonFromBackup {
                new_json_path,
                old_json_path,
                backup_json,
                orig_bytes,
            });
        }
    }

    // 4. Update dlml.json if present
    if let Some(orig_bytes) = plan.dlml_orig_bytes {
        crate::core::launcher::update_instance_config(new_dir, |config| {
            if config.name.is_some() {
                config.name = Some(new_id.to_string());
            }
        })
        .await?;
        tx.rollback.push(RollbackStep::RestoreFile {
            path: new_dir.join("dlml.json"),
            orig_bytes,
        });
    }

    // 5. Update modpack_tasks.json destination paths if rebased
    if let Some((orig_bytes, updated_bytes)) = plan.tasks_update {
        let tasks_path = new_dir.join("modpack_tasks.json");
        crate::core::fs_utils::write_file_atomic(&tasks_path, &updated_bytes)
            .await
            .map_err(|e| format!("Failed to update modpack_tasks.json: {}", e))?;
        tx.rollback.push(RollbackStep::RestoreFile {
            path: tasks_path,
            orig_bytes,
        });
    }

    // 6. Update any child instances under versions_dir whose inheritsFrom points to old_id
    for dep in plan.dependent_updates {
        crate::core::fs_utils::write_file_atomic(&dep.json_path, &dep.updated_bytes)
            .await
            .map_err(|e| {
                format!(
                    "Failed to update inheritsFrom in dependent instance {:?}: {}",
                    dep.json_path, e
                )
            })?;
        tx.rollback.push(RollbackStep::RestoreFile {
            path: dep.json_path,
            orig_bytes: dep.orig_bytes,
        });
    }

    Ok(())
}

async fn commit_rename_plan(
    old_dir: &std::path::Path,
    new_dir: &std::path::Path,
    old_id: &str,
    new_id: &str,
    is_case_only: bool,
    plan: RenameCommitPlan,
) -> Result<(), String> {
    let target = RenameTarget {
        old_dir,
        new_dir,
        old_id,
        new_id,
        is_case_only,
    };
    let mut tx = RenameTxState::default();

    if let Err(err) = apply_rename_plan_steps(&target, plan, &mut tx).await {
        let rollback_errors = execute_rollback(tx.rollback).await;
        if rollback_errors.is_empty() {
            return Err(err);
        }
        return Err(format!(
            "{} (rollback errors: {})",
            err,
            rollback_errors.join("; ")
        ));
    }

    for path in tx.cleanup_files {
        if let Err(e) = tokio::fs::remove_file(&path).await {
            tracing::warn!(
                "Failed to remove temporary rename backup {:?}: {}",
                path,
                e
            );
        }
    }

    Ok(())
}

/// Core filesystem logic for renaming an instance directory and updating its internal descriptors.
pub async fn rename_instance_in_dir(
    versions_dir: &std::path::Path,
    old_id: &str,
    new_id: &str,
) -> Result<(), String> {
    let new_id = new_id.trim();
    if old_id.is_empty() || new_id.is_empty() {
        return Err("Instance name cannot be empty".to_string());
    }
    if old_id == new_id {
        return Ok(());
    }

    if !crate::core::fs_utils::is_safe_or_existing_instance_id(old_id, versions_dir).await {
        return Err(format!("Invalid instance name: {}", old_id));
    }
    if !crate::core::fs_utils::is_safe_single_name(new_id) {
        return Err(format!("Invalid instance name: {}", new_id));
    }

    let old_dir = versions_dir.join(old_id);
    let old_meta = tokio::fs::metadata(&old_dir)
        .await
        .map_err(|_| format!("Instance {} not found", old_id))?;
    if !old_meta.is_dir() {
        return Err(format!("Instance {} not found", old_id));
    }

    let new_dir = versions_dir.join(new_id);
    let is_case_only = old_id.eq_ignore_ascii_case(new_id);

    // Check case-insensitive name collisions against other entries in versions_dir
    let mut entries = tokio::fs::read_dir(versions_dir)
        .await
        .map_err(|e| format!("Failed to read versions directory: {}", e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read versions entry: {}", e))?
    {
        let existing_name = entry.file_name().to_string_lossy().to_string();
        if existing_name != old_id && existing_name.eq_ignore_ascii_case(new_id) {
            return Err(format!("Instance with name '{}' already exists", new_id));
        }
    }
    if !is_case_only
        && tokio::fs::try_exists(&new_dir)
            .await
            .map_err(|e| format!("Failed to check target instance directory: {}", e))?
    {
        return Err(format!("Instance with name '{}' already exists", new_id));
    }

    let plan = prepare_rename_commit_plan(versions_dir, &old_dir, &new_dir, old_id, new_id).await?;
    commit_rename_plan(&old_dir, &new_dir, old_id, new_id, is_case_only, plan).await
}

/// Rename an existing instance (directory, core metadata files, statistics, and crash history).
#[tauri::command]
pub async fn rename_instance(
    old_id: String,
    new_id: String,
    app: tauri::AppHandle,
    task_manager: tauri::State<'_, crate::core::task::TaskManager>,
    running_instances: tauri::State<'_, crate::core::launcher::RunningInstances>,
) -> Result<(), String> {
    let new_id = new_id.trim().to_string();
    if old_id.is_empty() || new_id.is_empty() {
        return Err("Instance name cannot be empty".to_string());
    }
    if old_id == new_id {
        return Ok(());
    }

    let base_dir = get_minecraft_base();
    let versions_dir = base_dir.join("versions");

    if !crate::core::fs_utils::is_safe_or_existing_instance_id(&old_id, &versions_dir).await {
        return Err(format!("Invalid instance name: {}", old_id));
    }
    if !crate::core::fs_utils::is_safe_single_name(&new_id) {
        return Err(format!("Invalid instance name: {}", new_id));
    }

    let old_dir = versions_dir.join(&old_id);
    let new_dir = versions_dir.join(&new_id);
    if !tokio::fs::try_exists(&old_dir).await.unwrap_or(false) {
        return Err(format!("Instance {} not found", old_id));
    }

    if running_instances.is_instance_running(&old_id).await {
        return Err(format!(
            "Cannot rename instance {} because it is currently running",
            old_id
        ));
    }
    if !old_id.eq_ignore_ascii_case(&new_id) && running_instances.is_instance_running(&new_id).await {
        return Err(format!(
            "Cannot rename to {} because an instance with that name is currently running",
            new_id
        ));
    }

    if check_instance_busy(&old_id, &old_dir, &task_manager).await {
        return Err(format!(
            "Cannot rename instance {} while it is installing or updating",
            old_id
        ));
    }
    if crate::core::launcher::read_instance_status_if_present(&old_dir).await
        == Some(crate::models::instance::InstanceStatus::InstallFailed)
    {
        return Err(format!(
            "Cannot rename instance {} because its installation failed",
            old_id
        ));
    }
    if check_instance_busy(&new_id, &new_dir, &task_manager).await {
        return Err(format!(
            "Cannot rename to {} while another task for that name is active",
            new_id
        ));
    }

    // Check dependent instances if any are currently running
    for dep_id in find_dependent_instances(&versions_dir, &old_id).await? {
        if running_instances.is_instance_running(&dep_id).await {
            return Err(format!(
                "Cannot rename instance {} while dependent instance {} is running",
                old_id, dep_id
            ));
        }
    }

    // Acquire per-instance locks in deterministic lexicographical order to prevent deadlocks
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let (first_key, second_key) = if old_id < new_id {
        (&old_id, &new_id)
    } else {
        (&new_id, &old_id)
    };
    let first_lock = crate::core::drop_install::get_instance_lock(first_key);
    let second_lock = crate::core::drop_install::get_instance_lock(second_key);
    let _first_guard = first_lock.lock().await;
    let _second_guard = second_lock.lock().await;

    // Re-verify runtime & task state after acquiring locks
    if running_instances.is_instance_running(&old_id).await {
        return Err(format!(
            "Cannot rename instance {} because it is currently running",
            old_id
        ));
    }
    if check_instance_busy(&old_id, &old_dir, &task_manager).await {
        return Err(format!(
            "Cannot rename instance {} while it is installing or updating",
            old_id
        ));
    }
    if crate::core::launcher::read_instance_status_if_present(&old_dir).await
        == Some(crate::models::instance::InstanceStatus::InstallFailed)
    {
        return Err(format!(
            "Cannot rename instance {} because its installation failed",
            old_id
        ));
    }
    if check_instance_busy(&new_id, &new_dir, &task_manager).await {
        return Err(format!(
            "Cannot rename to {} while another task for that name is active",
            new_id
        ));
    }

    rename_instance_in_dir(&versions_dir, &old_id, &new_id).await?;

    invalidate_instance_scan_cache().await;
    crate::core::instance_icon::handle_instance_renamed(&old_id, &new_id);

    if let Some(stats_db) = app.try_state::<crate::core::statistics::StatisticsDb>() {
        if let Err(e) = stats_db.rename_stats(old_id.clone(), new_id.clone()).await {
            tracing::warn!(
                "Failed to migrate statistics during rename ({} -> {}): {}",
                old_id,
                new_id,
                e
            );
        }
    }

    if let Some(crash_db) = app.try_state::<crate::core::crash_history::CrashHistoryDb>() {
        if let Err(e) = crash_db.rename_instance(old_id.clone(), new_id.clone()).await {
            tracing::warn!(
                "Failed to migrate crash history during rename ({} -> {}): {}",
                old_id,
                new_id,
                e
            );
        }
    }

    if let Some(screenshots_db) = app.try_state::<crate::core::screenshots::ScreenshotsDb>() {
        if let Err(e) = screenshots_db
            .rename_instance(old_id.clone(), new_id.clone())
            .await
        {
            tracing::warn!(
                "Failed to migrate screenshot favorites during rename ({} -> {}): {}",
                old_id,
                new_id,
                e
            );
        }
    }

    tracing::info!("Renamed instance: {} -> {}", old_id, new_id);
    Ok(())
}

pub async fn instance_has_data_async(instance_dir: &std::path::Path) -> bool {
    let data_folders = [
        "saves",
        "resourcepacks",
        "shaderpacks",
        "screenshots",
        "servers.dat",
    ];
    for folder in &data_folders {
        if tokio::fs::try_exists(instance_dir.join(folder)).await.unwrap_or(false) {
            return true;
        }
    }
    false
}

#[tauri::command]
pub async fn check_instance_data(version_id: String) -> Result<bool, String> {
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&version_id);
    Ok(instance_has_data_async(&instance_dir).await)
}

// ============================================================================
// Local Mod Management
// ============================================================================

/// Represents a local mod file
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModItem {
    /// Filename of the mod
    pub filename: String,
    /// Whether the mod is enabled (not .jar.disabled)
    pub enabled: bool,
    /// File size in bytes
    pub size: u64,
    pub mod_id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub icon_url: Option<String>,
    pub managed_by_modpack: bool,
    pub provides: Vec<String>,
    pub original_filename: Option<String>,
    pub zh_name: Option<String>,
    pub zh_summary: Option<String>,
    pub source: Option<String>,
    pub project_id: Option<String>,
    pub slug: Option<String>,
    pub wiki_id: Option<u32>,
    pub trust_level: Option<u8>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LocalDatapackItem {
    pub filename: String,
    pub is_dir: bool,
    pub size: u64,
    pub managed_by_modpack: bool,
    pub original_filename: Option<String>,
    pub zh_name: Option<String>,
    pub zh_summary: Option<String>,
    pub source: Option<String>,
    pub project_id: Option<String>,
    pub slug: Option<String>,
    pub wiki_id: Option<u32>,
    pub trust_level: Option<u8>,
}

pub(crate) fn asset_source_to_str(src: &crate::models::instance::AssetSourceType) -> Option<String> {
    match src {
        crate::models::instance::AssetSourceType::Modrinth => Some("modrinth".to_string()),
        crate::models::instance::AssetSourceType::CurseForge => Some("curseforge".to_string()),
        _ => None,
    }
}

struct EnrichQuery {
    category: crate::models::instance::AssetCategory,
    source: Option<String>,
    project_id: Option<String>,
    sha1: Option<String>,
    mod_id: Option<String>,
    raw_name: Option<String>,
    embedded_zh: Option<String>,
}

#[derive(Default, Clone)]
struct EnrichResult {
    zh_name: Option<String>,
    zh_summary: Option<String>,
    source: Option<String>,
    project_id: Option<String>,
    slug: Option<String>,
    wiki_id: Option<u32>,
    trust_level: Option<u8>,
}

async fn batch_enrich_local_metadata(queries: Vec<EnrichQuery>) -> Vec<EnrichResult> {
    if queries.is_empty() {
        return Vec::new();
    }
    tokio::task::spawn_blocking(move || {
        let session = crate::core::translation::TranslationDb::open_default()
            .and_then(|d| d.open_lookup_session())
            .ok();
        queries
            .into_iter()
            .map(|q| {
                let hash_map = session
                    .as_ref()
                    .and_then(|s| q.sha1.as_deref().and_then(|sha| s.get_hash_mapping(sha)));
                let source = hash_map
                    .as_ref()
                    .map(|h| h.source.clone())
                    .or_else(|| q.source.clone());
                let project_id = hash_map
                    .as_ref()
                    .map(|h| h.project_id.clone())
                    .or_else(|| q.project_id.clone());
                let slug = hash_map
                    .as_ref()
                    .map(|h| h.slug.clone())
                    .filter(|s| !s.is_empty());
                let raw_name = hash_map
                    .as_ref()
                    .and_then(|h| h.raw_name.clone())
                    .or_else(|| q.raw_name.clone());

                let found = session.as_ref().and_then(|s| {
                    s.lookup(
                        &q.category,
                        source.as_deref(),
                        project_id.as_deref(),
                        slug.as_deref(),
                        q.mod_id.as_deref(),
                        raw_name.as_deref(),
                    )
                });

                if let Some(t) = found {
                    EnrichResult {
                        zh_name: Some(t.zh_name),
                        zh_summary: t.zh_summary,
                        source,
                        project_id,
                        slug,
                        wiki_id: t.wiki_id,
                        trust_level: Some(t.trust_level),
                    }
                } else if let Some(emb) = q.embedded_zh {
                    EnrichResult {
                        zh_name: Some(emb),
                        zh_summary: None,
                        source,
                        project_id,
                        slug,
                        wiki_id: None,
                        trust_level: Some(crate::core::translation::TRUST_AUTHOR_LANG),
                    }
                } else {
                    EnrichResult {
                        zh_name: None,
                        zh_summary: None,
                        source,
                        project_id,
                        slug,
                        wiki_id: None,
                        trust_level: None,
                    }
                }
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

pub(crate) async fn load_sanitized_manifest(instance_dir: &std::path::Path) -> crate::models::instance::AssetManifest {
    let _lock = MANIFEST_LOCK.lock().await;
    let assets_path = instance_dir.join("assets.json");
    let mut manifest = if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
        serde_json::from_str::<crate::models::instance::AssetManifest>(&content).unwrap_or_default()
    } else {
        crate::models::instance::AssetManifest::default()
    };
    let (_, dirty) =
        crate::core::resource_rename_ops::sanitize_polluted_modpack_manifest(instance_dir, &mut manifest).await;
    if dirty {
        if let Ok(json) = serde_json::to_string_pretty(&manifest) {
            let _ = crate::core::fs_utils::write_file_atomic(&assets_path, json.as_bytes()).await;
        }
    }
    manifest
}

#[tauri::command]
pub async fn get_installed_datapacks(version_id: String, world_name: String) -> Result<Vec<LocalDatapackItem>, String> {
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&version_id);
    let datapacks_dir = instance_dir.join("saves").join(&world_name).join("datapacks");

    if !tokio::fs::try_exists(&datapacks_dir).await.unwrap_or(false) {
        return Ok(Vec::new());
    }
    
    let mut manifest_records: std::collections::HashMap<String, crate::models::instance::AssetRecord> = std::collections::HashMap::new();
    let prefix = format!("saves/{}/datapacks/", world_name);
    let manifest = load_sanitized_manifest(&instance_dir).await;
    for (path_key, record) in manifest.assets {
        if path_key.starts_with(&prefix) {
            if let Some(filename) = std::path::Path::new(&path_key).file_name() {
                let base_name = filename.to_string_lossy().to_string();
                manifest_records.insert(base_name, record);
            }
        }
    }

    let mut raw_items = Vec::new();
    let mut queries = Vec::new();
    let mut entries = tokio::fs::read_dir(&datapacks_dir)
        .await
        .map_err(|e| format!("Failed to read datapacks directory: {}", e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read directory entry: {}", e))?
    {
        let path = entry.path();
        let filename = entry.file_name().to_string_lossy().to_string();
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|e| e.to_string())?;

        let is_dir = metadata.is_dir();
        
        // Basic filtering
        if !is_dir && !filename.ends_with(".zip") {
            continue;
        }

        let rec_opt = manifest_records.get(&filename);
        let original_filename = rec_opt
            .and_then(|r| r.original_filename.clone())
            .or_else(|| Some(crate::core::resource_naming::strip_known_zh_prefixes(&filename)));
        let (stem, _) = crate::core::resource_naming::split_stem_and_ext(
            original_filename.as_deref().unwrap_or(&filename),
        );
        queries.push(EnrichQuery {
            category: crate::models::instance::AssetCategory::Datapack,
            source: rec_opt.and_then(|r| asset_source_to_str(&r.source_type)),
            project_id: rec_opt.and_then(|r| r.project_id.clone()),
            sha1: rec_opt.and_then(|r| r.hash_sha1.clone()),
            mod_id: None,
            raw_name: if stem.is_empty() { None } else { Some(stem) },
            embedded_zh: rec_opt.and_then(|r| r.display_name_zh.clone()),
        });
        raw_items.push((filename, is_dir, metadata.len(), rec_opt.map(|r| r.managed_by_modpack).unwrap_or(false), original_filename, rec_opt.and_then(|r| r.display_name_zh.clone())));
    }

    let enriched = batch_enrich_local_metadata(queries).await;
    let mut datapacks = Vec::with_capacity(raw_items.len());
    for (idx, (filename, is_dir, size, managed, original_filename, manifest_zh)) in
        raw_items.into_iter().enumerate()
    {
        let er = enriched.get(idx).cloned().unwrap_or_default();
        datapacks.push(LocalDatapackItem {
            filename,
            is_dir,
            size,
            managed_by_modpack: managed,
            original_filename,
            zh_name: er.zh_name.or(manifest_zh),
            zh_summary: er.zh_summary,
            source: er.source,
            project_id: er.project_id,
            slug: er.slug,
            wiki_id: er.wiki_id,
            trust_level: er.trust_level,
        });
    }

    Ok(datapacks)
}

#[tauri::command]
pub async fn delete_local_datapack(
    app: tauri::AppHandle,
    version_id: String,
    world_name: String,
    filename: String,
) -> Result<(), String> {
    if !crate::core::fs_utils::is_safe_single_name(&version_id)
        || !crate::core::fs_utils::is_safe_single_name(&world_name)
        || !crate::core::fs_utils::is_safe_single_name(&filename)
    {
        return Err("Invalid instance, world, or datapack filename".to_string());
    }

    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let base_dir = get_minecraft_base();
    let datapacks_dir = base_dir.join("versions").join(&version_id).join("saves").join(&world_name).join("datapacks");
    let target = datapacks_dir.join(&filename);

    if tokio::fs::try_exists(&target).await.unwrap_or(false) {
        let metadata = tokio::fs::metadata(&target).await.map_err(|e| e.to_string())?;
        if metadata.is_dir() {
            tokio::fs::remove_dir_all(&target).await.map_err(|e| e.to_string())?;
        } else {
            tokio::fs::remove_file(&target).await.map_err(|e| e.to_string())?;
        }
    }
    
    delete_asset_from_manifest(&version_id, &format!("saves/{}/datapacks/{}", world_name, filename)).await;
    // Fallback for ghost records created with backslashes due to a path serialization bug
    delete_asset_from_manifest(&version_id, &format!("saves\\{}\\datapacks\\{}", world_name, filename)).await;

    drop(_op_permit);
    crate::core::cache::trigger_auto_gc(app);

    Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAssetItem {
    pub filename: String,
    pub is_dir: bool,
    pub size: u64,
    pub managed_by_modpack: bool,
    pub original_filename: Option<String>,
    pub zh_name: Option<String>,
    pub zh_summary: Option<String>,
    pub source: Option<String>,
    pub project_id: Option<String>,
    pub slug: Option<String>,
    pub wiki_id: Option<u32>,
    pub trust_level: Option<u8>,
}

async fn get_assets_in_dir(dir: std::path::PathBuf, version_id: &str, prefix: &str) -> Result<Vec<LocalAssetItem>, String> {
    if !tokio::fs::try_exists(&dir).await.unwrap_or(false) {
        return Ok(Vec::new());
    }

    let category = if prefix.starts_with("shaderpacks") {
        crate::models::instance::AssetCategory::ShaderPack
    } else if prefix.starts_with("saves") {
        crate::models::instance::AssetCategory::Save
    } else {
        crate::models::instance::AssetCategory::ResourcePack
    };

    let mut manifest_records: std::collections::HashMap<String, crate::models::instance::AssetRecord> = std::collections::HashMap::new();
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(version_id);
    let manifest = load_sanitized_manifest(&instance_dir).await;
    for (path_key, record) in manifest.assets {
        if path_key.starts_with(prefix) {
            if let Some(filename) = std::path::Path::new(&path_key).file_name() {
                let base_name = filename.to_string_lossy().to_string();
                manifest_records.insert(base_name, record);
            }
        }
    }

    let mut raw_items = Vec::new();
    let mut queries = Vec::new();
    let mut entries = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
    while let Some(entry) = entries.next_entry().await.map_err(|e| e.to_string())? {
        let path = entry.path();
        let filename = entry.file_name().to_string_lossy().to_string();
        let metadata = tokio::fs::metadata(&path).await.map_err(|e| e.to_string())?;
        
        let mut size = metadata.len();
        if metadata.is_dir() {
            size = 0;
        }

        let rec_opt = manifest_records.get(&filename);
        let original_filename = rec_opt
            .and_then(|r| r.original_filename.clone())
            .or_else(|| Some(crate::core::resource_naming::strip_known_zh_prefixes(&filename)));
        let (stem, _) = crate::core::resource_naming::split_stem_and_ext(
            original_filename.as_deref().unwrap_or(&filename),
        );
        queries.push(EnrichQuery {
            category: category.clone(),
            source: rec_opt.and_then(|r| asset_source_to_str(&r.source_type)),
            project_id: rec_opt.and_then(|r| r.project_id.clone()),
            sha1: rec_opt.and_then(|r| r.hash_sha1.clone()),
            mod_id: None,
            raw_name: if stem.is_empty() { None } else { Some(stem) },
            embedded_zh: rec_opt.and_then(|r| r.display_name_zh.clone()),
        });
        raw_items.push((filename, metadata.is_dir(), size, rec_opt.map(|r| r.managed_by_modpack).unwrap_or(false), original_filename, rec_opt.and_then(|r| r.display_name_zh.clone())));
    }

    let enriched = batch_enrich_local_metadata(queries).await;
    let mut assets = Vec::with_capacity(raw_items.len());
    for (idx, (filename, is_dir, size, managed, original_filename, manifest_zh)) in
        raw_items.into_iter().enumerate()
    {
        let er = enriched.get(idx).cloned().unwrap_or_default();
        assets.push(LocalAssetItem {
            filename,
            is_dir,
            size,
            managed_by_modpack: managed,
            original_filename,
            zh_name: er.zh_name.or(manifest_zh),
            zh_summary: er.zh_summary,
            source: er.source,
            project_id: er.project_id,
            slug: er.slug,
            wiki_id: er.wiki_id,
            trust_level: er.trust_level,
        });
    }
    Ok(assets)
}

async fn delete_asset_in_dir(dir: std::path::PathBuf, filename: String) -> Result<(), String> {
    if filename.contains('/') || filename.contains('\\') || filename == ".." || filename == "." {
        return Err("Invalid filename".to_string());
    }
    let target = dir.join(&filename);
    if tokio::fs::try_exists(&target).await.unwrap_or(false) {
        let metadata = tokio::fs::metadata(&target).await.map_err(|e| e.to_string())?;
        if metadata.is_dir() {
            tokio::fs::remove_dir_all(&target).await.map_err(|e| e.to_string())?;
        } else {
            tokio::fs::remove_file(&target).await.map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn get_installed_resourcepacks(version_id: String) -> Result<Vec<LocalAssetItem>, String> {
    let dir = get_minecraft_base().join("versions").join(&version_id).join("resourcepacks");
    get_assets_in_dir(dir, &version_id, "resourcepacks/").await
}

#[tauri::command]
pub async fn delete_local_resourcepack(
    app: tauri::AppHandle,
    version_id: String,
    filename: String,
) -> Result<(), String> {
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let dir = get_minecraft_base().join("versions").join(&version_id).join("resourcepacks");
    delete_asset_in_dir(dir, filename.clone()).await?;
    delete_asset_from_manifest(&version_id, &format!("resourcepacks/{}", filename)).await;
    drop(_op_permit);
    crate::core::cache::trigger_auto_gc(app);
    Ok(())
}

#[tauri::command]
pub async fn get_installed_shaders(version_id: String) -> Result<Vec<LocalAssetItem>, String> {
    let dir = get_minecraft_base().join("versions").join(&version_id).join("shaderpacks");
    get_assets_in_dir(dir, &version_id, "shaderpacks/").await
}

#[tauri::command]
pub async fn delete_local_shader(
    app: tauri::AppHandle,
    version_id: String,
    filename: String,
) -> Result<(), String> {
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let dir = get_minecraft_base().join("versions").join(&version_id).join("shaderpacks");
    delete_asset_in_dir(dir, filename.clone()).await?;
    delete_asset_from_manifest(&version_id, &format!("shaderpacks/{}", filename)).await;
    // Fallback cleanup for the previous bug where shaders were incorrectly registered as resourcepacks
    delete_asset_from_manifest(&version_id, &format!("resourcepacks/{}", filename)).await;
    drop(_op_permit);
    crate::core::cache::trigger_auto_gc(app);
    Ok(())
}

#[tauri::command]
pub async fn get_installed_worlds(version_id: String) -> Result<Vec<LocalAssetItem>, String> {
    let dir = get_minecraft_base().join("versions").join(&version_id).join("saves");
    get_assets_in_dir(dir, &version_id, "saves/").await
}

#[tauri::command]
pub async fn delete_local_world(
    app: tauri::AppHandle,
    version_id: String,
    world_name: String,
) -> Result<(), String> {
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let dir = get_minecraft_base().join("versions").join(&version_id).join("saves");
    delete_asset_in_dir(dir, world_name.clone()).await?;
    delete_asset_from_manifest(&version_id, &format!("saves/{}", world_name)).await;
    drop(_op_permit);
    crate::core::cache::trigger_auto_gc(app);
    Ok(())
}

// Global custom assets logic
#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct OnlinePreset {
    pub name: String,
    pub mods: Vec<PresetMod>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct PresetMod {
    pub source: String, // "modrinth" or "curseforge"
    pub project_id: String,
    pub name: String,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct ResolvedPresetMod {
    pub source: String,
    pub project_id: String,
    pub project_name: String,
    pub file_id: String,
    pub filename: String,
    pub download_url: String,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
    pub dependencies: Option<Vec<crate::core::modrinth::UnifiedDependency>>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct ResolvePresetResult {
    pub resolved_mods: Vec<ResolvedPresetMod>,
    pub failed_mods: Vec<PresetMod>,
}

#[tauri::command]
pub async fn get_custom_assets(asset_type: String) -> Result<Vec<LocalAssetItem>, String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    let dir = get_minecraft_base().join("global_assets").join(&asset_type);
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;

    let mut results = Vec::new();
    let mut entries = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
    
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file_type = match entry.file_type().await {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let filename = entry.file_name().to_string_lossy().to_string();
        if filename.starts_with('.') {
            continue;
        }

        let is_dir = file_type.is_dir();
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        let is_valid = if is_dir {
            // Directories ending in .json are not valid presets or asset folders
            if ext == "json" {
                false
            } else {
                matches!(asset_type.as_str(), "shaderpacks" | "resourcepacks")
            }
        } else {
            match asset_type.as_str() {
                "mod_groups" => ext == "json" || ext == "jar",
                "shaderpacks" | "resourcepacks" => ext == "json" || ext == "zip",
                _ => false,
            }
        };

        if is_valid {
            let size_bytes = if is_dir {
                0
            } else {
                entry.metadata().await.map(|m| m.len()).unwrap_or(0)
            };

            results.push(LocalAssetItem {
                filename,
                is_dir,
                size: size_bytes,
                managed_by_modpack: false,
                original_filename: None,
                zh_name: None,
                zh_summary: None,
                source: None,
                project_id: None,
                slug: None,
                wiki_id: None,
                trust_level: None,
            });
        }
    }

    results.sort_by(|a, b| {
        let a_is_json = a.filename.ends_with(".json");
        let b_is_json = b.filename.ends_with(".json");
        match (a_is_json, b_is_json) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.filename.to_lowercase().cmp(&b.filename.to_lowercase()),
        }
    });
    
    Ok(results)
}

#[tauri::command]
pub async fn get_asset_presets(asset_type: String) -> Result<Vec<LocalAssetItem>, String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    let dir = get_minecraft_base().join("global_assets").join(&asset_type);
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;

    let mut results = Vec::new();
    let mut entries = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
    
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "json") {
            let filename = entry.file_name().to_string_lossy().to_string();
            let metadata = entry.metadata().await.ok();
            let size_bytes = metadata.map(|m| m.len()).unwrap_or(0);
            
            results.push(LocalAssetItem {
                filename,
                is_dir: false,
                size: size_bytes,
                managed_by_modpack: false,
                original_filename: None,
                zh_name: None,
                zh_summary: None,
                source: None,
                project_id: None,
                slug: None,
                wiki_id: None,
                trust_level: None,
            });
        }
    }
    
    Ok(results)
}

#[tauri::command]
pub async fn delete_custom_asset(asset_type: String, filename: String) -> Result<(), String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    let dir = get_minecraft_base().join("global_assets").join(&asset_type);
    delete_asset_in_dir(dir, filename).await
}

#[tauri::command]
pub async fn open_custom_asset_folder(asset_type: String) -> Result<(), String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    let dir = get_minecraft_base().join("global_assets").join(&asset_type);
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    
    if let Err(e) = open::that(dir) {
        tracing::error!("Failed to open global asset folder: {}", e);
        return Err(e.to_string());
    }
    Ok(())
}

#[tauri::command]
pub async fn apply_custom_asset_to_instance(
    version_id: String,
    asset_type: String,
    filename: String,
) -> Result<(), String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    if !crate::core::fs_utils::is_safe_single_name(&version_id) || !crate::core::fs_utils::is_safe_single_name(&filename) {
        return Err("Invalid instance ID or filename".to_string());
    }

    let base_dir = get_minecraft_base();
    let src_path = base_dir.join("global_assets").join(&asset_type).join(&filename);
    if !src_path.exists() {
        return Err(format!("Source asset '{}' not found in global_assets/{}", filename, asset_type));
    }

    let is_dir = tokio::fs::metadata(&src_path).await.map(|m| m.is_dir()).unwrap_or(false);
    let ext = std::path::Path::new(&filename).extension().and_then(|e| e.to_str()).unwrap_or("");
    if !is_dir && ext.eq_ignore_ascii_case("json") {
        return Err("Preset configuration files cannot be applied as raw assets; use resolve_preset_for_instance".to_string());
    }

    // Coordinate apply operations with instance deletion via per-instance lock
    let _op_permit = crate::core::cache::acquire_operation_permit(None).await;
    let instance_lock = crate::core::drop_install::get_instance_lock(&version_id);
    let _instance_guard = instance_lock.lock().await;

    let instance_dir = base_dir.join("versions").join(&version_id);
    if !instance_dir.exists() {
        return Err(format!("Instance '{}' not found", version_id));
    }

    let (folder_name, category) = match asset_type.as_str() {
        "shaderpacks" => ("shaderpacks", crate::models::instance::AssetCategory::ShaderPack),
        "resourcepacks" => ("resourcepacks", crate::models::instance::AssetCategory::ResourcePack),
        "mod_groups" => ("mods", crate::models::instance::AssetCategory::Mod),
        _ => return Err("Unsupported asset type".to_string()),
    };

    let target_dir = instance_dir.join(folder_name);
    tokio::fs::create_dir_all(&target_dir).await.map_err(|e| e.to_string())?;
    let target_path = target_dir.join(&filename);

    if !target_path.starts_with(&target_dir) {
        return Err("Target path escapes asset directory".to_string());
    }

    // Reject destination symlinks
    if let Ok(meta) = tokio::fs::symlink_metadata(&target_path).await {
        if meta.file_type().is_symlink() {
            return Err(format!("Destination '{}' is a symlink and cannot be overwritten", filename));
        }
    }

    // Serialize concurrent writes to target_path across local applies and installs
    let path_lock = get_path_lock(&target_path);
    let _path_guard = path_lock.lock().await;

    if is_dir {
        let temp_dir = target_dir.join(format!(".dir_tmp_{}_{}", filename, uuid::Uuid::new_v4().simple()));
        crate::core::utils::copy_dir_all(&src_path, &temp_dir).await
            .map_err(|e| format!("Failed to copy directory: {}", e))?;
        if target_path.exists() {
            if let Err(e) = tokio::fs::remove_dir_all(&target_path).await {
                let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                return Err(format!("Failed to clean existing directory before replace: {}", e));
            }
        }
        if let Err(e) = tokio::fs::rename(&temp_dir, &target_path).await {
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return Err(format!("Failed to commit replaced directory: {}", e));
        }
    } else {
        if target_path.is_dir() {
            tokio::fs::remove_dir_all(&target_path).await
                .map_err(|e| format!("Failed to remove directory conflicting with target file: {}", e))?;
        }
        let temp_file = target_dir.join(format!(".file_tmp_{}_{}", filename, uuid::Uuid::new_v4().simple()));
        tokio::fs::copy(&src_path, &temp_file).await
            .map_err(|e| format!("Failed to copy file: {}", e))?;
        if target_path.exists() {
            let _ = tokio::fs::remove_file(&target_path).await;
        }
        if let Err(e) = tokio::fs::rename(&temp_file, &target_path).await {
            let _ = tokio::fs::remove_file(&temp_file).await;
            return Err(format!("Failed to commit copied file: {}", e));
        }
    }

    // Register into assets.json
    let rel_key = format!("{}/{}", folder_name, filename);
    let size = if !is_dir {
        tokio::fs::metadata(&target_path).await.map(|m| m.len()).ok()
    } else {
        Some(0)
    };
    let hash_sha1 = if !is_dir {
        let p = target_path.clone();
        tokio::task::spawn_blocking(move || crate::downloader::download::compute_sha1_sync(&p))
            .await
            .ok()
            .and_then(|r| r.ok())
    } else {
        None
    };

    save_asset_to_manifest(&version_id, rel_key, crate::models::instance::AssetRecord {
        category,
        source_type: crate::models::instance::AssetSourceType::LocalImport,
        project_id: None,
        version_id: None,
        download_url: None,
        hash_sha1,
        hash_sha512: None,
        size,
        enabled: true,
        managed_by_modpack: false,
        original_filename: None,
        original_rel_path: None,
        display_name_zh: None,
    }).await?;

    Ok(())
}

#[tauri::command]
pub async fn resolve_preset_for_instance(preset_name: String, asset_type: String, version_id: String) -> Result<ResolvePresetResult, String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    
    // Get instance details
    let instance = get_instance_details(version_id.clone()).await?;
    let mc_version = instance.mc_version.clone();
    let loader = instance.loader_type.to_lowercase();
    
    let clean_name = preset_name.replace("/", "").replace("\\", "");
    let clean_name = if clean_name.to_lowercase().ends_with(".json") {
        &clean_name[..clean_name.len() - 5]
    } else {
        &clean_name
    };
    if !crate::core::fs_utils::is_safe_single_name(clean_name) {
        return Err("Invalid preset name".to_string());
    }
    let file_path = get_minecraft_base().join("global_assets").join(&asset_type).join(format!("{}.json", clean_name));
    
    let meta = tokio::fs::metadata(&file_path).await.map_err(|e| e.to_string())?;
    if meta.is_dir() {
        return Err("Preset target is a directory, not a preset JSON file".to_string());
    }

    let preset_content = tokio::fs::read_to_string(&file_path).await.map_err(|e| e.to_string())?;
    let preset: OnlinePreset = serde_json::from_str(&preset_content).map_err(|e| e.to_string())?;
    
    let mut resolved_mods = Vec::new();
    let mut failed_mods = Vec::new();
    let loaders = if asset_type == "mod_groups" {
        vec![loader.clone()]
    } else {
        vec![]
    };

    for pm in preset.mods {
        let files_result = if pm.source == "modrinth" {
            let res = crate::core::modrinth::get_modrinth_mod_files(pm.project_id.clone(), mc_version.clone(), loaders.clone()).await;
            match res {
                Ok(files) if files.is_empty() && asset_type != "mod_groups" => {
                    crate::core::modrinth::get_modrinth_mod_files(pm.project_id.clone(), "".to_string(), vec![]).await
                }
                other => other,
            }
        } else if pm.source == "curseforge" {
            let res = crate::core::curseforge::get_cf_mod_files(pm.project_id.clone(), mc_version.clone(), loaders.clone()).await;
            match res {
                Ok(files) if files.is_empty() && asset_type != "mod_groups" => {
                    crate::core::curseforge::get_cf_mod_files(pm.project_id.clone(), "".to_string(), vec![]).await
                }
                other => other,
            }
        } else {
            tracing::warn!("Unknown source '{}' for mod '{}', skipping", pm.source, pm.name);
            continue;
        };

        match files_result {
            Ok(files) => {
                if let Some(best) = files.into_iter().next() {
                    resolved_mods.push(ResolvedPresetMod {
                        source: pm.source.clone(),
                        project_id: pm.project_id.clone(),
                        project_name: pm.name.clone(),
                        file_id: best.id,
                        filename: best.filename,
                        download_url: best.download_url,
                        hash: best.hash,
                        file_size: best.file_size,
                        dependencies: Some(best.dependencies),
                    });
                } else {
                    failed_mods.push(pm);
                }
            }
            Err(_) => failed_mods.push(pm),
        }
    }
    
    Ok(ResolvePresetResult { resolved_mods, failed_mods })
}

#[tauri::command]
pub async fn download_resolved_preset(
    app: tauri::AppHandle,
    version_id: String,
    resolved_mods: Vec<ResolvedPresetMod>
) -> Result<(), String> {
    for rm in resolved_mods {
        crate::commands::install_mod_to_instance(
            app.clone(),
            crate::core::manager::InstallModOptions {
                source: rm.source,
                project_id: rm.project_id,
                mod_name: None,
                instance_id: Some(version_id.clone()),
                target_dir: None,
                download_url: rm.download_url,
                file_id: rm.file_id,
                dependencies: rm.dependencies,
                keep_both: Some(false),
                fail_on_duplicate: None,
                slug: None,
                original_filename: None,
                version_number: None,
            }
        ).await.map_err(|e| format!("{:?}", e))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn add_mod_to_preset(preset_name: String, asset_type: String, source: String, project_id: String, project_name: String) -> Result<(), String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    
    let clean_name = preset_name.replace("/", "").replace("\\", "").replace(".json", "");
    if !crate::core::fs_utils::is_safe_single_name(&clean_name) {
        return Err("Invalid preset name".to_string());
    }
    let file_path = get_minecraft_base().join("global_assets").join(&asset_type).join(format!("{}.json", clean_name));
    
    let mut preset = if tokio::fs::try_exists(&file_path).await.unwrap_or(false) {
        let content = tokio::fs::read_to_string(&file_path).await.map_err(|e| e.to_string())?;
        serde_json::from_str::<OnlinePreset>(&content).unwrap_or(OnlinePreset {
            name: preset_name.clone(),
            mods: vec![],
        })
    } else {
        OnlinePreset {
            name: preset_name.clone(),
            mods: vec![],
        }
    };

    if !preset.mods.iter().any(|m| m.project_id == project_id && m.source == source) {
        preset.mods.push(PresetMod { source, project_id, name: project_name });
    }

    let json_content = serde_json::to_string_pretty(&preset).map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(file_path.parent().unwrap()).await.map_err(|e| e.to_string())?;
    tokio::fs::write(&file_path, json_content).await.map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
pub async fn get_preset_details(asset_type: String, preset_name: String) -> Result<OnlinePreset, String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    
    let clean_name = preset_name.replace("/", "").replace("\\", "").replace(".json", "");
    if !crate::core::fs_utils::is_safe_single_name(&clean_name) {
        return Err("Invalid preset name".to_string());
    }
    let file_path = get_minecraft_base().join("global_assets").join(&asset_type).join(format!("{}.json", clean_name));
    
    match tokio::fs::try_exists(&file_path).await {
        Ok(true) => {},
        Ok(false) => return Err("Preset not found".to_string()),
        Err(e) => return Err(format!("Failed to check if preset exists: {}", e)),
    }
    
    let content = tokio::fs::read_to_string(&file_path).await.map_err(|e| e.to_string())?;
    let preset: OnlinePreset = serde_json::from_str(&content).map_err(|e| e.to_string())?;
    
    Ok(preset)
}

#[tauri::command]
pub async fn update_preset(asset_type: String, preset_name: String, preset: OnlinePreset) -> Result<(), String> {
    if !["mod_groups", "shaderpacks", "resourcepacks"].contains(&asset_type.as_str()) {
        return Err("Invalid asset type".to_string());
    }
    
    let clean_name = preset_name.replace("/", "").replace("\\", "").replace(".json", "");
    if !crate::core::fs_utils::is_safe_single_name(&clean_name) {
        return Err("Invalid preset name".to_string());
    }
    let file_path = get_minecraft_base().join("global_assets").join(&asset_type).join(format!("{}.json", clean_name));
    
    let json_content = serde_json::to_string_pretty(&preset).map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(file_path.parent().unwrap()).await.map_err(|e| e.to_string())?;
    tokio::fs::write(&file_path, json_content).await.map_err(|e| e.to_string())?;
    
    Ok(())
}



async fn is_non_empty_icon_file(path: &std::path::Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|m| m.is_file() && m.len() > 0)
}

async fn get_mod_icon_url(
    meta: &crate::core::mod_parser::ModMetadata,
    parser: &crate::core::mod_parser::ModParser,
    cache_key: &str,
) -> Option<String> {
    for candidate in parser.icon_candidate_paths(meta, cache_key) {
        if is_non_empty_icon_file(&candidate).await {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

async fn resolve_mod_metadata(
    path: &std::path::Path,
    cache_key: &str,
    cache_entries: &mut std::collections::HashMap<String, crate::core::mod_parser::ModMetadata>,
    parser: &crate::core::mod_parser::ModParser,
    skip_parsing: bool,
    loader_type: Option<String>,
) -> (crate::core::mod_parser::ModMetadata, Option<String>) {
    let cached_opt = cache_entries.get(cache_key).cloned();
    if let Some(ref m) = cached_opt {
        let icon_url = get_mod_icon_url(m, parser, cache_key).await;
        if !m.has_icon || icon_url.is_some() || skip_parsing {
            return (m.clone(), icon_url);
        }
        tracing::debug!(
            "Cached icon missing on disk for {}, re-parsing archive to repair",
            cache_key
        );
    }
    if skip_parsing {
        return (crate::core::mod_parser::ModMetadata::default(), None);
    }
    let path_clone = path.to_path_buf();
    let key_clone = cache_key.to_string();
    let parser_clone = parser.clone();
    let loader_type_clone = loader_type.clone();
    let had_cached_details = cached_opt.as_ref().is_some_and(|m| !m.is_empty());
    let parsed_opt = tokio::task::spawn_blocking(move || {
        let parsed =
            parser_clone.try_parse_mod(&path_clone, &key_clone, loader_type_clone.as_deref())?;
        if had_cached_details && parsed.is_empty() {
            return None;
        }
        parser_clone.set_cache_entry(&key_clone, &parsed);
        Some(parsed)
    })
    .await
    .ok()
    .flatten();

    let m = match parsed_opt {
        Some(parsed) => {
            cache_entries.insert(cache_key.to_string(), parsed.clone());
            parsed
        }
        None => cached_opt.unwrap_or_default(),
    };

    let icon_url = get_mod_icon_url(&m, parser, cache_key).await;
    (m, icon_url)
}

/// Get list of installed mods for a specific instance
#[tauri::command]
pub async fn get_installed_mods(version_id: String, skip_parsing: Option<bool>) -> Result<Vec<LocalModItem>, String> {
    tracing::debug!("Getting installed mods for instance: {}", version_id);

    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    let _op_permit = crate::core::cache::acquire_operation_permit(None).await;
    let base_dir = get_minecraft_base();
    let mods_dir = base_dir.join("versions").join(&version_id).join("mods");

    if !mods_dir.exists() {
        tracing::debug!("Mods directory does not exist for {}", version_id);
        return Ok(Vec::new());
    }

    let instance = match crate::core::manager::get_instance_details(version_id.clone()).await {
        Ok(i) => i,
        Err(_) => return Ok(Vec::new()),
    };
    let loader_type = instance.loader_type.clone();

    let skip = skip_parsing.unwrap_or(false);
    struct ScannedModEntry {
        path: std::path::PathBuf,
        actual_filename: String,
        enabled: bool,
        size: u64,
        cache_key: String,
    }

    let mut scanned = Vec::new();
    let mut entries = tokio::fs::read_dir(&mods_dir)
        .await
        .map_err(|e| format!("Failed to read mods directory: {}", e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read directory entry: {}", e))?
    {
        let path = entry.path();
        let filename = entry.file_name().to_string_lossy().to_string();

        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            continue;
        }

        let mut actual_filename = filename.clone();
        let mut enabled = true;

        if filename.ends_with(".jar.disable") {
            actual_filename = filename.trim_end_matches(".disable").to_string();
            enabled = false;
        } else if !filename.ends_with(".jar") {
            continue;
        }

        let mtime = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let cache_key = crate::core::mod_parser::build_mod_cache_key(
            &actual_filename,
            metadata.len(),
            mtime,
            &loader_type,
        );
        scanned.push(ScannedModEntry {
            path,
            actual_filename,
            enabled,
            size: metadata.len(),
            cache_key,
        });
    }

    if scanned.is_empty() {
        tracing::debug!("Found 0 mods for instance {}", version_id);
        return Ok(Vec::new());
    }

    let mut manifest_records: std::collections::HashMap<String, crate::models::instance::AssetRecord> =
        std::collections::HashMap::new();
    let instance_dir = base_dir.join("versions").join(&version_id);
    let manifest = load_sanitized_manifest(&instance_dir).await;
    for (path_key, record) in manifest.assets {
        if let Some(filename) = std::path::Path::new(&path_key).file_name() {
            let base_name = filename
                .to_string_lossy()
                .to_string()
                .trim_end_matches(".disable")
                .to_string();
            manifest_records.insert(base_name, record);
        }
    }

    let parser = crate::core::mod_parser::ModParser::new(base_dir);
    let keys_to_load: Vec<String> = scanned.iter().map(|s| s.cache_key.clone()).collect();
    let parser_for_load = parser.clone();
    let mut cache_entries = tokio::task::spawn_blocking(move || {
        parser_for_load.load_cache_entries_for_keys(&keys_to_load)
    })
    .await
    .unwrap_or_default();

    let mut resolved_metas: Vec<Option<crate::core::mod_parser::ModMetadata>> =
        vec![None; scanned.len()];
    let mut resolved_icons: Vec<Option<String>> = vec![None; scanned.len()];
    let mut parse_jobs = Vec::new();

    for (idx, item) in scanned.iter().enumerate() {
        let cached_opt = cache_entries.get(&item.cache_key).cloned();
        if let Some(ref m) = cached_opt {
            let icon_url = get_mod_icon_url(m, &parser, &item.cache_key).await;
            if !m.has_icon || icon_url.is_some() || skip {
                resolved_metas[idx] = Some(m.clone());
                resolved_icons[idx] = icon_url;
                continue;
            }
            tracing::debug!(
                "Cached icon missing on disk for {}, re-parsing archive to repair",
                item.cache_key
            );
        }
        if skip {
            resolved_metas[idx] = Some(crate::core::mod_parser::ModMetadata::default());
            continue;
        }
        let had_cached_details = cached_opt.as_ref().is_some_and(|m| !m.is_empty());
        parse_jobs.push((
            idx,
            item.path.clone(),
            item.cache_key.clone(),
            had_cached_details,
        ));
    }

    if !parse_jobs.is_empty() {
        use futures_util::StreamExt;

        let parsed_results: Vec<(usize, String, Option<crate::core::mod_parser::ModMetadata>)> =
            futures_util::stream::iter(parse_jobs.into_iter().map(
                |(idx, path_clone, key_clone, had_cached_details)| {
                    let parser_clone = parser.clone();
                    let loader_clone = loader_type.clone();
                    async move {
                        let parsed_opt = tokio::task::spawn_blocking(move || {
                            let parsed = parser_clone.try_parse_mod(
                                &path_clone,
                                &key_clone,
                                Some(loader_clone.as_str()),
                            )?;
                            if had_cached_details && parsed.is_empty() {
                                return None;
                            }
                            Some(parsed)
                        })
                        .await
                        .ok()
                        .flatten();
                        (idx, parsed_opt)
                    }
                },
            ))
            .buffer_unordered(4)
            .map(|(idx, parsed_opt)| {
                let key = scanned[idx].cache_key.clone();
                (idx, key, parsed_opt)
            })
            .collect()
            .await;

        let mut newly_parsed_for_cache = Vec::new();
        for (idx, key, parsed_opt) in parsed_results {
            let final_meta = match parsed_opt {
                Some(parsed) => {
                    newly_parsed_for_cache.push((key.clone(), parsed.clone()));
                    cache_entries.insert(key.clone(), parsed.clone());
                    parsed
                }
                None => cache_entries.get(&key).cloned().unwrap_or_default(),
            };
            resolved_icons[idx] = get_mod_icon_url(&final_meta, &parser, &key).await;
            resolved_metas[idx] = Some(final_meta);
        }

        if !newly_parsed_for_cache.is_empty() {
            let parser_for_save = parser.clone();
            let _ = tokio::task::spawn_blocking(move || {
                parser_for_save.set_cache_entries_batch(&newly_parsed_for_cache);
            })
            .await;
        }
    }

    let mut mods = Vec::with_capacity(scanned.len());
    let mut queries = Vec::with_capacity(scanned.len());
    let mut manifest_zhs = Vec::with_capacity(scanned.len());

    for (idx, item) in scanned.into_iter().enumerate() {
        let meta = resolved_metas[idx].take().unwrap_or_default();
        let icon_url = resolved_icons[idx].take();

        let rec_opt = manifest_records.get(&item.actual_filename);
        let is_managed = rec_opt.map(|r| r.managed_by_modpack).unwrap_or(false);
        let original_filename = rec_opt
            .and_then(|r| r.original_filename.clone())
            .or_else(|| {
                Some(crate::core::resource_naming::strip_known_zh_prefixes(
                    &item.actual_filename,
                ))
            });
        let manifest_zh = rec_opt.and_then(|r| r.display_name_zh.clone());

        queries.push(EnrichQuery {
            category: crate::models::instance::AssetCategory::Mod,
            source: rec_opt.and_then(|r| asset_source_to_str(&r.source_type)),
            project_id: rec_opt.and_then(|r| r.project_id.clone()),
            sha1: rec_opt.and_then(|r| r.hash_sha1.clone()),
            mod_id: meta.mod_id.clone(),
            raw_name: meta.name.clone(),
            embedded_zh: manifest_zh.clone().or(meta.zh_name_embedded.clone()),
        });
        manifest_zhs.push(manifest_zh);

        mods.push(LocalModItem {
            filename: item.actual_filename,
            enabled: item.enabled,
            size: item.size,
            mod_id: meta.mod_id,
            name: meta.name,
            version: meta.version,
            icon_url,
            managed_by_modpack: is_managed,
            provides: meta.provides,
            original_filename,
            zh_name: None,
            zh_summary: None,
            source: None,
            project_id: None,
            slug: None,
            wiki_id: None,
            trust_level: None,
        });
    }

    let enriched = batch_enrich_local_metadata(queries).await;
    for (idx, (m, manifest_zh)) in mods.iter_mut().zip(manifest_zhs).enumerate() {
        let er = enriched.get(idx).cloned().unwrap_or_default();
        m.zh_name = er.zh_name.or(manifest_zh);
        m.zh_summary = er.zh_summary;
        m.source = er.source;
        m.project_id = er.project_id;
        m.slug = er.slug;
        m.wiki_id = er.wiki_id;
        m.trust_level = er.trust_level;
    }

    // Sort by filename
    mods.sort_by(|a, b| a.filename.cmp(&b.filename));

    tracing::debug!("Found {} mods for instance {}", mods.len(), version_id);
    Ok(mods)
}

/// Toggle mod enabled/disabled status
#[tauri::command]
pub async fn toggle_mod_status(
    version_id: String,
    filename: String,
    enable: bool,
) -> Result<(), String> {
    tracing::info!(
        "Toggling mod {} for instance {} to enabled={}",
        filename,
        version_id,
        enable
    );

    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    if !crate::core::fs_utils::is_safe_single_name(&filename) {
        return Err("Invalid mod filename".to_string());
    }
    let _op_permit = crate::core::cache::acquire_operation_permit(None).await;
    let base_dir = get_minecraft_base();
    let mods_dir = base_dir.join("versions").join(&version_id).join("mods");
    let enabled_file = mods_dir.join(&filename);
    let disabled_file = mods_dir.join(format!("{}.disable", filename));

    let (src_file, dst_file) = if enable {
        (disabled_file, enabled_file)
    } else {
        (enabled_file, disabled_file)
    };

    if !src_file.exists() {
        if dst_file.exists() {
            // Already in desired state, but we should still ensure assets.json is updated below
        } else {
            return Err(format!("Mod file not found: {}", src_file.display()));
        }
    } else {
        if dst_file.exists() {
            return Err(format!(
                "Mod already exists in target location: {}",
                dst_file.display()
            ));
        }

        tokio::fs::rename(&src_file, &dst_file)
            .await
            .map_err(|e| format!("Failed to move mod file: {}", e))?;
    }

    // Also update the enabled status in assets.json
    let assets_path = base_dir.join("versions").join(&version_id).join("assets.json");
    if assets_path.exists() {
        let _lock = MANIFEST_LOCK.lock().await;
        let content = tokio::fs::read_to_string(&assets_path)
            .await
            .map_err(|e| format!("Failed to read assets.json: {}", e))?;
        let mut manifest = serde_json::from_str::<crate::models::instance::AssetManifest>(&content)
            .map_err(|e| format!("Failed to parse assets.json: {}", e))?;
        let path_key = format!("mods/{}", filename);
        if let Some(record) = manifest.assets.get_mut(&path_key) {
            record.enabled = enable;
            let json = serde_json::to_string_pretty(&manifest)
                .map_err(|e| format!("Failed to serialize assets.json: {}", e))?;
            let temp_assets_path = base_dir
                .join("versions")
                .join(&version_id)
                .join(format!(".assets_{}.json.tmp", uuid::Uuid::new_v4().simple()));
            tokio::fs::write(&temp_assets_path, json)
                .await
                .map_err(|e| format!("Failed to write assets.json temp: {}", e))?;
            tokio::fs::rename(&temp_assets_path, &assets_path)
                .await
                .map_err(|e| format!("Failed to commit assets.json: {}", e))?;
        }
    }

    tracing::info!(
        "Toggled mod {} to enabled={} for instance {}",
        filename,
        enable,
        version_id
    );
    Ok(())
}

/// Disable all enabled mods whose name/id/filename fuzzy-matches the given mod_name.
/// Returns the display names of disabled mods. Used by the AI crash analysis one-click fix.
#[tauri::command]
pub async fn disable_mod_by_name(
    version_id: String,
    mod_name: String,
) -> Result<Vec<String>, String> {
    tracing::info!("Disabling mods matching '{}' in instance {}", mod_name, version_id);

    let mods = get_installed_mods(version_id.clone(), None).await?;
    let needle = mod_name.to_lowercase();
    let mut disabled = Vec::new();

    for m in &mods {
        if !m.enabled {
            continue;
        }

        let name_match = m.name.as_ref().is_some_and(|n| n.to_lowercase().contains(&needle));
        let id_match = m.mod_id.as_ref().is_some_and(|i| i.to_lowercase().contains(&needle));
        let file_match = m.filename.to_lowercase().contains(&needle);

        if name_match || id_match || file_match {
            match toggle_mod_status(version_id.clone(), m.filename.clone(), false).await {
                Ok(_) => {
                    let mod_display = m.name.clone().unwrap_or_else(|| m.filename.clone());
                    tracing::info!("Disabled mod '{}' (matched '{}')", mod_display, mod_name);
                    disabled.push(mod_display);
                }
                Err(e) => {
                    tracing::warn!("Failed to disable mod '{}': {}", m.filename, e);
                }
            }
        }
    }

    if disabled.is_empty() {
        return Err(format!(
            "No enabled mod matching '{}' was found in instance {}",
            mod_name, version_id
        ));
    }

    Ok(disabled)
}

/// A single warning from a prelaunch mod dependency check.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrelaunchWarning {
    pub kind: String,
    pub dependency_id: String,
    pub required_by: String,
}

/// Result of a prelaunch check: list of warnings and total mod count.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrelaunchCheckResult {
    pub warnings: Vec<PrelaunchWarning>,
    pub mod_count: usize,
}

/// Scan installed mods and detect missing dependencies before launching.
#[tauri::command]
pub async fn prelaunch_check(version_id: String) -> Result<PrelaunchCheckResult, String> {
    tracing::info!("Running prelaunch check for instance: {}", version_id);

    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    let _op_permit = crate::core::cache::acquire_operation_permit(None).await;
    let base_dir = get_minecraft_base();
    prelaunch_check_in_base(base_dir, &version_id).await
}

pub(crate) async fn prelaunch_check_in_base(
    base_dir: &std::path::Path,
    version_id: &str,
) -> Result<PrelaunchCheckResult, String> {
    if !crate::core::fs_utils::is_safe_single_name(version_id) {
        return Err("Invalid instance ID".to_string());
    }

    let instance_dir = base_dir.join("versions").join(version_id);
    match crate::core::launcher::get_instance_config_at(&instance_dir).await {
        Ok(config) if !config.enable_prelaunch_check => {
            tracing::info!(
                "Prelaunch check disabled for instance {}, skipping",
                version_id
            );
            return Ok(PrelaunchCheckResult {
                warnings: vec![],
                mod_count: 0,
            });
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(
                "Failed to read instance config for {} during prelaunch check, defaulting to enabled: {}",
                version_id,
                err.message
            );
        }
    }

    let mods_dir = instance_dir.join("mods");
    if !mods_dir.exists() {
        return Ok(PrelaunchCheckResult { warnings: vec![], mod_count: 0 });
    }

    // Collect enabled .jar file paths in mods directory
    let mut jar_entries = Vec::new();
    let mut entries = tokio::fs::read_dir(&mods_dir)
        .await
        .map_err(|e| format!("Failed to read mods directory: {}", e))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read directory entry: {}", e))?
    {
        let path = entry.path();
        let filename = entry.file_name().to_string_lossy().to_string();
        if !filename.ends_with(".jar") {
            continue;
        }
        if let Ok(metadata) = tokio::fs::metadata(&path).await {
            if metadata.is_file() {
                jar_entries.push((filename, path));
            }
        }
    }

    if jar_entries.is_empty() {
        return Ok(PrelaunchCheckResult { warnings: vec![], mod_count: 0 });
    }

    let instance = match get_instance_details_in_base(base_dir, version_id).await {
        Ok(i) => i,
        Err(_) => return Ok(PrelaunchCheckResult { warnings: vec![], mod_count: 0 }),
    };
    let loader_type = instance.loader_type.clone();
    if loader_type.eq_ignore_ascii_case("vanilla") {
        return Ok(PrelaunchCheckResult { warnings: vec![], mod_count: jar_entries.len() });
    }

    // Parse all mod metadata in a blocking thread (parse_mod uses sync IO)
    let base_dir_for_parser = base_dir.to_path_buf();
    let loader_type_for_parser = loader_type.clone();
    let metas = tokio::task::spawn_blocking(move || {
        let parser = crate::core::mod_parser::ModParser::new(&base_dir_for_parser);
        let mut cache = parser.load_all_cache();
        jar_entries.iter().map(|(filename, path)| {
            let (size, mtime) = if let Ok(metadata) = std::fs::metadata(path) {
                let mt = metadata.modified().ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (metadata.len(), mt)
            } else {
                (0, 0)
            };
            let cache_key = crate::core::mod_parser::build_mod_cache_key(
                filename,
                size,
                mtime,
                &loader_type_for_parser,
            );

            if let Some(cached_meta) = cache.get(&cache_key) {
                cached_meta.clone()
            } else {
                let parsed_meta = parser.parse_mod(path, &cache_key, Some(&loader_type_for_parser));
                parser.set_cache_entry(&cache_key, &parsed_meta);
                cache.insert(cache_key, parsed_meta.clone());
                parsed_meta
            }
        }).collect::<Vec<_>>()
    })
    .await
    .map_err(|e| format!("Blocking task failed: {}", e))?;

    let warnings = evaluate_prelaunch_warnings(&metas, &loader_type);

    tracing::info!("Prelaunch check: {} mods, {} warnings", metas.len(), warnings.len());
    Ok(PrelaunchCheckResult { warnings, mod_count: metas.len() })
}

/// Evaluate missing mod dependency warnings from parsed mod metadata for a target instance loader.
fn evaluate_prelaunch_warnings(
    metas: &[crate::core::mod_parser::ModMetadata],
    loader_type: &str,
) -> Vec<PrelaunchWarning> {
    if loader_type.eq_ignore_ascii_case("vanilla") {
        return Vec::new();
    }

    // Collect installed mod ids (lowercase for case-insensitive matching)
    let mut installed_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for meta in metas {
        if let Some(ref id) = meta.mod_id {
            installed_ids.insert(id.to_lowercase());
        }
        for provided in &meta.provides {
            installed_ids.insert(provided.to_lowercase());
        }
    }

    let is_forge_family = loader_type.eq_ignore_ascii_case("forge")
        || loader_type.eq_ignore_ascii_case("neoforge");
    let is_fabric_family = loader_type.eq_ignore_ascii_case("fabric")
        || loader_type.eq_ignore_ascii_case("quilt");
    let has_sinytra_connector = is_forge_family
        && (installed_ids.contains("connector")
            || installed_ids.contains("connectormod")
            || installed_ids.contains("sinytra_connector"));

    // Platform-level dependencies that are always present
    const PLATFORM_DEPS: &[&str] = &[
        "minecraft", "java", "fabricloader", "quilt_loader", "quiltloader",
        "forge", "neoforge", "minecraftforge", "fml", "mcp",
    ];

    let mut warnings = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for meta in metas {
        let meta_is_fabric = meta.detected_loader.as_deref().is_some_and(|l| {
            l.eq_ignore_ascii_case("fabric") || l.eq_ignore_ascii_case("quilt")
        });
        let meta_is_forge = meta.detected_loader.as_deref().is_some_and(|l| {
            l.eq_ignore_ascii_case("forge") || l.eq_ignore_ascii_case("neoforge")
        });

        // Do not report cross-loader dependencies unless a bridge (Sinytra Connector) is present
        if is_forge_family && meta_is_fabric && !has_sinytra_connector {
            continue;
        }
        if is_fabric_family && meta_is_forge {
            continue;
        }

        let display_name = meta.name.clone()
            .or_else(|| meta.mod_id.clone())
            .unwrap_or_default();

        for dep in &meta.depends {
            let dep_lower = dep.to_lowercase();
            if PLATFORM_DEPS.contains(&dep_lower.as_str()) {
                continue;
            }
            if !installed_ids.contains(&dep_lower) {
                let key = format!("{}|{}", dep_lower, display_name);
                if seen.insert(key) {
                    warnings.push(PrelaunchWarning {
                        kind: "missing_dependency".to_string(),
                        dependency_id: dep.clone(),
                        required_by: display_name.clone(),
                    });
                }
            }
        }
    }

    warnings
}

/// Delete a local mod file
#[tauri::command]
pub async fn delete_local_mod(
    app: tauri::AppHandle,
    version_id: String,
    filename: String,
    is_enabled: Option<bool>,
) -> Result<(), String> {
    tracing::info!("Deleting mod {} from instance {}", filename, version_id);

    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    if !crate::core::fs_utils::is_safe_single_name(&filename) {
        return Err("Invalid mod filename".to_string());
    }
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let base_dir = get_minecraft_base();
    let mods_dir = base_dir.join("versions").join(&version_id).join("mods");

    let mod_file = mods_dir.join(&filename);
    let disabled_file = mods_dir.join(format!("{}.disable", filename));

    let (primary, fallback) = match is_enabled {
        Some(true) => (&mod_file, &disabled_file),
        Some(false) => (&disabled_file, &mod_file),
        None => (&mod_file, &disabled_file),
    };

    if primary.exists() {
        tokio::fs::remove_file(primary)
            .await
            .map_err(|e| format!("Failed to delete mod file {}: {}", primary.display(), e))?;
    } else if fallback.exists() {
        tokio::fs::remove_file(fallback)
            .await
            .map_err(|e| format!("Failed to delete mod file {}: {}", fallback.display(), e))?;
    } else {
        return Err(format!(
            "Mod file not found for '{}' in instance '{}'",
            filename, version_id
        ));
    }

    // Only remove from assets.json if both the enabled and disabled variants are gone
    if !mod_file.exists() && !disabled_file.exists() {
        delete_asset_from_manifest(&version_id, &format!("mods/{}", filename)).await;
    }

    tracing::info!("Deleted mod {} from instance {}", filename, version_id);
    crate::core::cache::trigger_auto_gc(app);
    Ok(())
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModInstallProgress {
    event: String,
    filename: String,
    content_length: Option<u64>,
    chunk_length: Option<usize>,
}

async fn download_mod_file_stream(
    app: &tauri::AppHandle,
    client: &reqwest::Client,
    url: &str,
    target_path: &std::path::Path,
    filename: &str,
) -> Result<(), String> {
    use futures_util::StreamExt;
    use tauri::Emitter;
    use tokio::io::AsyncWriteExt;

    let _op_permit = crate::core::cache::acquire_operation_permit(Some(app)).await;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to download mod: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "Download failed with status: {}",
            response.status()
        ));
    }

    let content_length = response.content_length();

    let _ = app.emit(
        "mod-install-progress",
        ModInstallProgress {
            event: "Started".to_string(),
            filename: filename.to_string(),
            content_length,
            chunk_length: None,
        },
    );

    let mut file = tokio::fs::File::create(target_path)
        .await
        .map_err(|e| format!("Failed to create mod file: {}", e))?;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Chunk error: {}", e))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Write error: {}", e))?;

        let _ = app.emit(
            "mod-install-progress",
            ModInstallProgress {
                event: "Progress".to_string(),
                filename: filename.to_string(),
                content_length: None,
                chunk_length: Some(chunk.len()),
            },
        );
    }

    file.flush()
        .await
        .map_err(|e| format!("Flush error: {}", e))?;

    let _ = app.emit(
        "mod-install-progress",
        ModInstallProgress {
            event: "Finished".to_string(),
            filename: filename.to_string(),
            content_length: None,
            chunk_length: None,
        },
    );

    Ok(())
}

fn extract_filename_from_url(url: &str, project_id: &str) -> String {
    let url_filename = url
        .split('/')
        .next_back()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string();

    let decoded = urlencoding::decode(&url_filename)
        .map(|c| c.into_owned())
        .unwrap_or(url_filename);

    let leaf = decoded
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();

    let safe_project_id: String = project_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let fallback_stem = if safe_project_id.is_empty() {
        "mod"
    } else {
        safe_project_id.as_str()
    };

    if leaf.is_empty() || !crate::core::fs_utils::is_safe_single_name(leaf) {
        format!("{}.jar", fallback_stem)
    } else if !leaf.contains('.') {
        format!("{}.jar", leaf)
    } else {
        leaf.to_string()
    }
}


pub async fn register_manual_asset_with_metadata(
    instance_id: &str,
    path_key: &str,
    category: crate::models::instance::AssetCategory,
    source_str: &str,
    project_id: &str,
    download_url: &str,
) -> Result<(), String> {
    register_manual_asset_full(instance_id, path_key, category, source_str, project_id, None, download_url).await
}

pub async fn register_manual_asset_full(
    instance_id: &str,
    path_key: &str,
    category: crate::models::instance::AssetCategory,
    source_str: &str,
    project_id: &str,
    version_id: Option<&str>,
    download_url: &str,
) -> Result<(), String> {
    register_manual_asset_with_naming(
        instance_id,
        path_key,
        category,
        source_str,
        project_id,
        version_id,
        download_url,
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn register_manual_asset_with_naming(
    instance_id: &str,
    path_key: &str,
    category: crate::models::instance::AssetCategory,
    source_str: &str,
    project_id: &str,
    version_id: Option<&str>,
    download_url: &str,
    original_filename: Option<String>,
    display_name_zh: Option<String>,
) -> Result<(), String> {
    let base_dir = crate::core::mojang::get_minecraft_base();
    let full_path = base_dir.join("versions").join(instance_id).join(path_key);
    
    let size = tokio::fs::metadata(&full_path).await.map(|m| m.len()).ok();
    let hash_sha1 = if full_path.exists() {
        let p = full_path.clone();
        tokio::task::spawn_blocking(move || crate::downloader::download::compute_sha1_sync(&p))
            .await
            .ok()
            .and_then(|r| r.ok())
    } else {
        None
    };

    let source_type = match source_str {
        "modrinth" => crate::models::instance::AssetSourceType::Modrinth,
        "curseforge" => crate::models::instance::AssetSourceType::CurseForge,
        _ => crate::models::instance::AssetSourceType::CustomUrl,
    };
    
    let filename = std::path::Path::new(path_key).file_name().unwrap_or_default().to_string_lossy().to_string();

    save_asset_to_manifest(instance_id, path_key.to_string(), crate::models::instance::AssetRecord {
        category,
        source_type,
        project_id: Some(project_id.to_string()),
        version_id: version_id.map(|v| v.to_string()),
        download_url: Some(download_url.to_string()),
        hash_sha1,
        hash_sha512: None,
        size,
        enabled: !filename.ends_with(".disable"),
        managed_by_modpack: false,
        original_filename,
        original_rel_path: None,
        display_name_zh,
    }).await
}

pub async fn set_asset_naming_metadata(
    instance_id: &str,
    path_key: &str,
    original_filename: Option<String>,
    display_name_zh: Option<String>,
) {
    let base_dir = get_minecraft_base();
    set_asset_naming_metadata_in_base(
        base_dir,
        instance_id,
        path_key,
        original_filename,
        display_name_zh,
    )
    .await;
}

pub(crate) async fn set_asset_naming_metadata_in_base(
    base_dir: &std::path::Path,
    instance_id: &str,
    path_key: &str,
    original_filename: Option<String>,
    display_name_zh: Option<String>,
) {
    let _lock = MANIFEST_LOCK.lock().await;
    let instance_dir = base_dir.join("versions").join(instance_id);
    let assets_path = instance_dir.join("assets.json");
    if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
        if let Ok(mut manifest) = serde_json::from_str::<crate::models::instance::AssetManifest>(&content) {
            if let Some(rec) = manifest.assets.get_mut(path_key) {
                if rec.original_filename.is_none() && original_filename.is_some() {
                    rec.original_filename = original_filename;
                }
                if display_name_zh.is_some() {
                    rec.display_name_zh = display_name_zh;
                }
                if let Ok(json) = serde_json::to_string_pretty(&manifest) {
                    let _ = crate::core::fs_utils::write_file_atomic(&assets_path, json.as_bytes()).await;
                }
            }
        }
    }
}

pub async fn save_asset_to_manifest(instance_id: &str, path_key: String, record: crate::models::instance::AssetRecord) -> Result<(), String> {
    let _lock = MANIFEST_LOCK.lock().await;
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(instance_id);
    let assets_path = instance_dir.join("assets.json");
    let mut manifest = if assets_path.exists() {
        let content = tokio::fs::read_to_string(&assets_path)
            .await
            .map_err(|e| format!("Failed to read assets.json: {}", e))?;
        serde_json::from_str::<crate::models::instance::AssetManifest>(&content)
            .map_err(|e| format!("Failed to parse assets.json: {}", e))?
    } else {
        crate::models::instance::AssetManifest::default()
    };
    manifest.assets.insert(path_key, record);
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize assets.json: {}", e))?;
    let temp_assets_path = instance_dir.join(format!(".assets_{}.json.tmp", uuid::Uuid::new_v4().simple()));
    if let Err(e) = tokio::fs::write(&temp_assets_path, &json).await {
        let _ = tokio::fs::remove_file(&temp_assets_path).await;
        return Err(format!("Failed to write temp assets.json: {}", e));
    }
    if let Err(e) = tokio::fs::rename(&temp_assets_path, &assets_path).await {
        let _ = tokio::fs::remove_file(&temp_assets_path).await;
        return Err(format!("Failed to commit assets.json: {}", e));
    }
    Ok(())
}

pub async fn delete_asset_from_manifest(instance_id: &str, path_key: &str) -> Result<(), String> {
    let _lock = MANIFEST_LOCK.lock().await;
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(instance_id);
    let assets_path = instance_dir.join("assets.json");
    if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
        if let Ok(mut manifest) = serde_json::from_str::<crate::models::instance::AssetManifest>(&content) {
            if manifest.assets.remove(path_key).is_some() {
                if let Ok(json) = serde_json::to_string_pretty(&manifest) {
                    let temp_assets_path = instance_dir.join(format!(".assets_{}.json.tmp", uuid::Uuid::new_v4().simple()));
                    if tokio::fs::write(&temp_assets_path, &json).await.is_ok() {
                        let _ = tokio::fs::rename(&temp_assets_path, &assets_path).await;
                    }
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledModEntry {
    filename: String,
    download_url: Option<String>,
}

type InstalledModsMap = std::collections::HashMap<String, Vec<InstalledModEntry>>;

fn strip_disable_suffix_ci(name: &str) -> &str {
    const SUFFIX: &str = ".disable";
    if name.len() >= SUFFIX.len() {
        let split_at = name.len() - SUFFIX.len();
        if name.is_char_boundary(split_at) && name[split_at..].eq_ignore_ascii_case(SUFFIX) {
            return &name[..split_at];
        }
    }
    name
}

fn upsert_installed_mod_entry(
    map: &mut InstalledModsMap,
    mod_key: String,
    filename: String,
    download_url: Option<String>,
    keep_both: bool,
) {
    // Enforce 1-to-1 path ownership across projects while preserving other files under each project.
    for entries in map.values_mut() {
        entries.retain(|e| e.filename != filename);
    }
    map.retain(|_, entries| !entries.is_empty());

    let new_entry = InstalledModEntry {
        filename: filename.clone(),
        download_url,
    };
    if keep_both {
        let entries = map.entry(mod_key).or_default();
        if let Some(existing) = entries.iter_mut().find(|e| e.filename == filename) {
            *existing = new_entry;
        } else {
            entries.push(new_entry);
        }
    } else {
        map.insert(mod_key, vec![new_entry]);
    }
}

/// Helper function to load installed mods mapping from `assets.json`
async fn load_installed_mods_json(instance_id: &str) -> InstalledModsMap {
    let base_dir = get_minecraft_base();
    load_installed_mods_json_in_base(base_dir, instance_id).await
}

async fn load_installed_mods_json_in_base(
    base_dir: &std::path::Path,
    instance_id: &str,
) -> InstalledModsMap {
    let _lock = MANIFEST_LOCK.lock().await;
    let assets_path = base_dir.join("versions").join(instance_id).join("assets.json");
    let mut map: InstalledModsMap = std::collections::HashMap::new();
    if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
        if let Ok(manifest) = serde_json::from_str::<crate::models::instance::AssetManifest>(&content) {
            for (path_key, record) in manifest.assets {
                if record.category != crate::models::instance::AssetCategory::Mod
                    && !path_key.starts_with("mods/")
                {
                    continue;
                }
                if let Some(pid) = record.project_id {
                    let source_prefix = match record.source_type {
                        crate::models::instance::AssetSourceType::Modrinth => "modrinth",
                        crate::models::instance::AssetSourceType::CurseForge => "curseforge",
                        _ => "unknown",
                    };
                    let mod_key = format!("{}_{}", source_prefix, pid);
                    if let Some(filename) = std::path::Path::new(&path_key).file_name() {
                        let name_str = filename.to_string_lossy();
                        let base_name = strip_disable_suffix_ci(&name_str).to_string();
                        let entries = map.entry(mod_key).or_default();
                        if !entries.iter().any(|e| e.filename == base_name) {
                            entries.push(InstalledModEntry {
                                filename: base_name,
                                download_url: record.download_url,
                            });
                        }
                    }
                }
            }
        }
    }
    map
}

async fn save_installed_mods_json(instance_id: &str, map: &InstalledModsMap) {
    let base_dir = get_minecraft_base();
    save_installed_mods_json_in_base(base_dir, instance_id, map).await;
}

async fn save_installed_mods_json_in_base(
    base_dir: &std::path::Path,
    instance_id: &str,
    map: &InstalledModsMap,
) {
    let _lock = MANIFEST_LOCK.lock().await;
    let instance_dir = base_dir.join("versions").join(instance_id);
    let assets_path = instance_dir.join("assets.json");
    let mut manifest = if tokio::fs::try_exists(&assets_path).await.unwrap_or(false) {
        if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
            serde_json::from_str::<crate::models::instance::AssetManifest>(&content).unwrap_or_default()
        } else {
            crate::models::instance::AssetManifest::default()
        }
    } else {
        crate::models::instance::AssetManifest::default()
    };

    // Remove old versions or uninstalled mods that were tracked by project_id unless retained in `map`
    let mut to_remove = Vec::new();
    for (path_key, record) in &manifest.assets {
        if record.category == crate::models::instance::AssetCategory::Mod && !record.managed_by_modpack {
            if let Some(pid) = &record.project_id {
                let source_str = match record.source_type {
                    crate::models::instance::AssetSourceType::Modrinth => "modrinth",
                    crate::models::instance::AssetSourceType::CurseForge => "curseforge",
                    _ => "unknown",
                };
                let expected_mod_key = format!("{}_{}", source_str, pid);
                let is_retained = map.get(&expected_mod_key).is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        let expected_path_key = format!("mods/{}", entry.filename);
                        let expected_disabled_key = format!("mods/{}.disable", entry.filename);
                        path_key == &expected_path_key || path_key == &expected_disabled_key
                    })
                });
                if !is_retained {
                    to_remove.push(path_key.clone());
                }
            }
        }
    }
    for k in to_remove {
        manifest.assets.remove(&k);
    }

    // Insert or update every retained/new filename per project
    for (mod_key, entries) in map {
        let Some((source_str, pid)) = mod_key.split_once('_') else {
            continue;
        };
        let source_type = match source_str {
            "modrinth" => crate::models::instance::AssetSourceType::Modrinth,
            "curseforge" => crate::models::instance::AssetSourceType::CurseForge,
            _ => crate::models::instance::AssetSourceType::CustomUrl,
        };

        for entry in entries {
            let path_key = format!("mods/{}", entry.filename);
            let disabled_key = format!("mods/{}.disable", entry.filename);

            let enabled_path = instance_dir.join(&path_key);
            let disabled_path = instance_dir.join(&disabled_key);
            let (disk_path, disk_enabled) = if tokio::fs::try_exists(&enabled_path).await.unwrap_or(false) {
                (Some(enabled_path), Some(true))
            } else if tokio::fs::try_exists(&disabled_path).await.unwrap_or(false) {
                (Some(disabled_path), Some(false))
            } else {
                (None, None)
            };

            let (size, hash_sha1) = if let Some(full_path) = disk_path {
                let sz = tokio::fs::metadata(&full_path).await.map(|m| m.len()).ok();
                let sha1 = tokio::task::spawn_blocking(move || {
                    crate::downloader::download::compute_sha1_sync(&full_path)
                })
                .await
                .ok()
                .and_then(|r| r.ok());
                (sz, sha1)
            } else {
                (None, None)
            };

            let target_key = if manifest.assets.contains_key(&path_key) {
                path_key
            } else if manifest.assets.contains_key(&disabled_key) {
                disabled_key
            } else {
                path_key
            };

            if let Some(existing) = manifest.assets.get_mut(&target_key) {
                existing.project_id = Some(pid.to_string());
                existing.source_type = source_type.clone();
                if size.is_some() {
                    existing.size = size;
                }
                if entry.download_url.is_some() {
                    existing.download_url = entry.download_url.clone();
                }
                if hash_sha1.is_some() {
                    existing.hash_sha1 = hash_sha1;
                }
                if let Some(en) = disk_enabled {
                    existing.enabled = en;
                }
            } else {
                manifest.assets.insert(
                    target_key,
                    crate::models::instance::AssetRecord {
                        category: crate::models::instance::AssetCategory::Mod,
                        source_type: source_type.clone(),
                        project_id: Some(pid.to_string()),
                        version_id: None,
                        download_url: entry.download_url.clone(),
                        hash_sha1,
                        hash_sha512: None,
                        size,
                        enabled: disk_enabled.unwrap_or_else(|| !entry.filename.ends_with(".disable")),
                        managed_by_modpack: false,
                        original_filename: None,
                        original_rel_path: None,
                        display_name_zh: None,
                    },
                );
            }
        }
    }

    if let Ok(json) = serde_json::to_string_pretty(&manifest) {
        let _ = crate::core::fs_utils::write_file_atomic(&assets_path, json.as_bytes()).await;
    }
}

pub(crate) async fn commit_staged_mod_in_base(
    base_dir: &std::path::Path,
    translations_db_path: Option<PathBuf>,
    version_id: &str,
    staging_path: &std::path::Path,
    options: &InstallModOptions,
    app_handle: Option<&tauri::AppHandle>,
) -> Result<String, String> {
    if !crate::core::fs_utils::is_safe_single_name(version_id) {
        let _ = tokio::fs::remove_file(staging_path).await;
        return Err("Invalid instance ID".to_string());
    }

    let instance_lock = get_instance_mod_install_lock(version_id).await;
    let _instance_guard = instance_lock.lock().await;

    let instance_dir = base_dir.join("versions").join(version_id);
    let mods_dir = instance_dir.join("mods");
    if !tokio::fs::try_exists(&mods_dir).await.unwrap_or(false) {
        if let Err(e) = tokio::fs::create_dir_all(&mods_dir).await {
            let _ = tokio::fs::remove_file(staging_path).await;
            return Err(format!("Failed to create mods directory: {}", e));
        }
    }

    let raw_filename = options
        .original_filename
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| extract_filename_from_url(&options.download_url, &options.project_id));

    let keep_both = options.keep_both.unwrap_or(false);

    // Repeat duplicate detection under the per-instance install lock before committing the file
    if options.fail_on_duplicate.unwrap_or(false) && !keep_both {
        let recheck_res = crate::core::mod_duplicate::check_duplicate_mods_in_base_with_db(
            base_dir,
            translations_db_path,
            crate::core::mod_duplicate::CheckDuplicateModsRequest {
                version_id: version_id.to_string(),
                source: options.source.clone(),
                project_id: options.project_id.clone(),
                slug: options.slug.clone().unwrap_or_default(),
                title: options.mod_name.clone().unwrap_or_default(),
                target_filename: Some(raw_filename.clone()),
            },
        )
        .await;

        match recheck_res {
            Err(e) => {
                let _ = tokio::fs::remove_file(staging_path).await;
                return Err(format!("Duplicate mod check failed before commit: {}", e));
            }
            Ok(recheck) if !recheck.duplicates.is_empty() => {
                let _ = tokio::fs::remove_file(staging_path).await;
                let conflict_names: Vec<String> =
                    recheck.duplicates.into_iter().map(|d| d.filename).collect();
                return Err(format!(
                    "Duplicate mod detected before install commit: {}",
                    conflict_names.join(", ")
                ));
            }
            Ok(_) => {}
        }
    }

    let mut installed_map = load_installed_mods_json_in_base(base_dir, version_id).await;
    let mod_key = format!("{}_{}", options.source, options.project_id);
    let ignore_old: Vec<String> = if keep_both {
        Vec::new()
    } else {
        installed_map
            .get(&mod_key)
            .map(|entries| entries.iter().map(|e| e.filename.clone()).collect())
            .unwrap_or_default()
    };

    let (mc_ver, loader_type) = match get_instance_details_in_base(base_dir, version_id).await {
        Ok(item) => (Some(item.mc_version), Some(item.loader_type)),
        Err(_) => (None, None),
    };

    let resolved = crate::core::resource_rename_ops::resolve_download_target(
        crate::core::resource_rename_ops::DownloadTargetInput {
            target_dir: mods_dir.clone(),
            category: crate::models::instance::AssetCategory::Mod,
            raw_original_filename: raw_filename,
            source: Some(options.source.clone()),
            project_id: Some(options.project_id.clone()),
            slug: options.slug.clone(),
            mod_id: None,
            en_name: options.mod_name.clone(),
            version_number: options.version_number.clone(),
            mc_version: mc_ver,
            loader: loader_type,
            zh_name_override: None,
            existing_paths_to_ignore: ignore_old,
        },
    )
    .await;

    let filename = std::path::Path::new(&resolved.final_filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&resolved.final_filename)
        .to_string();
    if !crate::core::fs_utils::is_safe_single_name(&filename) {
        let _ = tokio::fs::remove_file(staging_path).await;
        return Err(format!("Unsafe resolved mod filename rejected: {}", filename));
    }

    let target_path = mods_dir.join(&filename);
    if !target_path.starts_with(&mods_dir) {
        let _ = tokio::fs::remove_file(staging_path).await;
        return Err("Target path escapes mods directory".to_string());
    }

    if let Ok(meta) = tokio::fs::symlink_metadata(&target_path).await {
        if meta.file_type().is_symlink() {
            let _ = tokio::fs::remove_file(staging_path).await;
            return Err(format!(
                "Destination '{}' is a symlink and cannot be overwritten",
                filename
            ));
        }
    }

    let move_result = {
        let path_lock = get_path_lock(&target_path);
        let _path_guard = path_lock.lock().await;
        crate::core::fs_utils::atomic_move(staging_path, &target_path, true).await
    };
    if let Err(e) = move_result {
        let _ = tokio::fs::remove_file(staging_path).await;
        return Err(format!("Failed to commit staged mod file: {}", e));
    }

    if !keep_both {
        let mut removed_any = false;
        if let Some(old_entries) = installed_map.get(&mod_key) {
            for old_entry in old_entries {
                if old_entry.filename != filename {
                    let old_main = mods_dir.join(&old_entry.filename);
                    let old_disabled = mods_dir.join(format!("{}.disable", old_entry.filename));
                    if tokio::fs::remove_file(old_main).await.is_ok() {
                        removed_any = true;
                    }
                    if tokio::fs::remove_file(old_disabled).await.is_ok() {
                        removed_any = true;
                    }
                }
            }
        }
        if removed_any {
            if let Some(app) = app_handle {
                crate::core::cache::trigger_auto_gc(app.clone());
            }
        }
    }

    upsert_installed_mod_entry(
        &mut installed_map,
        mod_key,
        filename.clone(),
        Some(options.download_url.clone()),
        keep_both,
    );
    save_installed_mods_json_in_base(base_dir, version_id, &installed_map).await;
    set_asset_naming_metadata_in_base(
        base_dir,
        version_id,
        &format!("mods/{}", filename),
        Some(resolved.original_filename),
        resolved.display_name_zh,
    )
    .await;

    Ok(filename)
}

/// Install a mod to a specific instance (download + save)
pub async fn install_mod_to_instance(
    app: tauri::AppHandle,
    options: InstallModOptions,
    ctx: Option<crate::core::task::TaskContext>,
) -> Result<String, String> {
    let version_id = options
        .instance_id
        .clone()
        .ok_or_else(|| "instance_id is required".to_string())?;
    let mod_source = options.source.clone();
    let project_id = options.project_id.clone();
    let download_url = options.download_url.clone();
    let dependencies = options.dependencies.clone();

    tracing::info!(
        "Installing mod {} from {} to instance {}",
        project_id,
        mod_source,
        version_id
    );

    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let base_dir = get_minecraft_base();
    let mods_dir = base_dir.join("versions").join(&version_id).join("mods");

    if !tokio::fs::try_exists(&mods_dir).await.unwrap_or(false) {
        tokio::fs::create_dir_all(&mods_dir)
            .await
            .map_err(|e| format!("Failed to create mods directory: {}", e))?;
    }

    let item = crate::core::manager::get_instance_details(version_id.clone())
        .await
        .map_err(|e| format!("Failed to load instance details: {}", e))?;
    let mc_version = item.mc_version;
    let loader = item.loader_type;

    let client = crate::core::utils::get_http_client().clone();

    let staging_path = mods_dir.join(format!(".dl_mod_{}.tmp", uuid::Uuid::new_v4().simple()));
    let download_res = if let Some(ref c) = ctx {
        download_mod_file_task(c, &client, &download_url, &staging_path).await
    } else {
        download_mod_file_stream(&app, &client, &download_url, &staging_path, &project_id).await
    };
    if let Err(e) = download_res {
        let _ = tokio::fs::remove_file(&staging_path).await;
        return Err(e);
    }

    let filename = commit_staged_mod_in_base(
        base_dir,
        None,
        &version_id,
        &staging_path,
        &options,
        Some(&app),
    )
    .await?;

    tracing::info!(
        "Installed mod {} to instance {} (file: {})",
        project_id,
        version_id,
        filename
    );

    // Await dependency resolution and downloading sequentially
    let mut replaced_old_file = false;
    if let Some(deps) = dependencies {
        let req_deps: Vec<_> = deps.into_iter().filter(|d| d.required).collect();
        if !req_deps.is_empty() {
            tracing::debug!(
                "Found {} required dependencies for mod {}. Initiating download.",
                req_deps.len(),
                project_id
            );
            for dep in req_deps {
                let dep_key = format!("{}_{}", mod_source, dep.project_id);
                let resolved_pair: Option<(String, String)> = if mod_source == "modrinth" {
                    if let Some(vid) = dep.version_id {
                        tracing::debug!("Fetching Modrinth dependency version: {}", vid);
                        let mut found_pair = None;
                        if let Ok(res) = client
                            .get(format!("https://api.modrinth.com/v2/version/{}", vid))
                            .send()
                            .await
                        {
                            if let Ok(json) = res.json::<serde_json::Value>().await {
                                if let Some(files) = json.get("files").and_then(|f| f.as_array()) {
                                    if let Some(primary) = files.first() {
                                        if let (Some(url), Some(fname)) = (
                                            primary.get("url").and_then(|u| u.as_str()),
                                            primary.get("filename").and_then(|f| f.as_str()),
                                        ) {
                                            found_pair = Some((url.to_string(), fname.to_string()));
                                        }
                                    }
                                }
                            }
                        }
                        found_pair
                    } else {
                        let pid = &dep.project_id;
                        tracing::debug!(
                            "Fetching Modrinth dependency project (latest compatible): {}",
                            pid
                        );
                        crate::core::modrinth::get_modrinth_mod_files(
                            pid.clone(),
                            mc_version.clone(),
                            vec![loader.clone()],
                        )
                        .await
                        .ok()
                        .and_then(|files| files.into_iter().next())
                        .map(|primary| (primary.download_url, primary.filename))
                    }
                } else if mod_source == "curseforge" {
                    tracing::debug!("Fetching CurseForge dependency project: {}", dep.project_id);
                    crate::core::curseforge::get_cf_mod_files(
                        dep.project_id.clone(),
                        mc_version.clone(),
                        vec![loader.clone()],
                    )
                    .await
                    .ok()
                    .and_then(|files| files.into_iter().next())
                    .map(|primary| (primary.download_url, primary.filename))
                } else {
                    None
                };

                if let Some((url, raw_fname)) = resolved_pair {
                    let dep_staging = mods_dir.join(format!(
                        ".dl_dep_{}.tmp",
                        uuid::Uuid::new_v4().simple()
                    ));
                    let dep_dl = if let Some(ref c) = ctx {
                        download_mod_file_task(c, &client, &url, &dep_staging).await
                    } else {
                        download_mod_file_stream(&app, &client, &url, &dep_staging, &raw_fname)
                            .await
                    };
                    if dep_dl.is_err() {
                        let _ = tokio::fs::remove_file(&dep_staging).await;
                        continue;
                    }

                    let instance_lock = get_instance_mod_install_lock(&version_id).await;
                    let _instance_guard = instance_lock.lock().await;
                    let mut installed_map = load_installed_mods_json(&version_id).await;
                    let ignore_old: Vec<String> = installed_map
                        .get(&dep_key)
                        .map(|entries| entries.iter().map(|e| e.filename.clone()).collect())
                        .unwrap_or_default();
                    let dep_resolved = crate::core::resource_rename_ops::resolve_download_target(
                        crate::core::resource_rename_ops::DownloadTargetInput {
                            target_dir: mods_dir.clone(),
                            category: crate::models::instance::AssetCategory::Mod,
                            raw_original_filename: raw_fname,
                            source: Some(mod_source.clone()),
                            project_id: Some(dep.project_id.clone()),
                            slug: None,
                            mod_id: None,
                            en_name: dep.name.clone(),
                            version_number: None,
                            mc_version: Some(mc_version.clone()),
                            loader: Some(loader.clone()),
                            zh_name_override: None,
                            existing_paths_to_ignore: ignore_old,
                        },
                    )
                    .await;
                    let fname = dep_resolved.final_filename;
                    if !crate::core::fs_utils::is_safe_single_name(&fname) {
                        let _ = tokio::fs::remove_file(&dep_staging).await;
                        return Err("Invalid dependency filename".to_string());
                    }
                    let dep_path = mods_dir.join(&fname);
                    if !dep_path.starts_with(&mods_dir) {
                        let _ = tokio::fs::remove_file(&dep_staging).await;
                        return Err("Target path escapes mods directory".to_string());
                    }
                    if crate::core::fs_utils::atomic_move(&dep_staging, &dep_path, true)
                        .await
                        .is_err()
                    {
                        let _ = tokio::fs::remove_file(&dep_staging).await;
                        continue;
                    }
                    if let Some(old_entries) = installed_map.get(&dep_key) {
                        for old_entry in old_entries {
                            if old_entry.filename != fname
                                && tokio::fs::remove_file(mods_dir.join(&old_entry.filename))
                                    .await
                                    .is_ok()
                            {
                                replaced_old_file = true;
                            }
                            if tokio::fs::remove_file(
                                mods_dir.join(format!("{}.disable", old_entry.filename)),
                            )
                            .await
                            .is_ok()
                            {
                                replaced_old_file = true;
                            }
                        }
                    }
                    upsert_installed_mod_entry(
                        &mut installed_map,
                        dep_key,
                        fname.clone(),
                        Some(url),
                        false,
                    );
                    save_installed_mods_json(&version_id, &installed_map).await;
                    set_asset_naming_metadata(
                        &version_id,
                        &format!("mods/{}", fname),
                        Some(dep_resolved.original_filename),
                        dep_resolved.display_name_zh,
                    )
                    .await;
                }
            }
        }
    }

    if replaced_old_file {
        crate::core::cache::trigger_auto_gc(app);
    }

    Ok(filename)
}

/// Import a local mod file into an instance
#[tauri::command]
pub async fn import_local_mod_to_instance(
    version_id: String,
    file_path: String,
) -> Result<String, String> {
    if !crate::core::fs_utils::is_safe_single_name(&version_id) {
        return Err("Invalid instance ID".to_string());
    }
    let _op_permit = crate::core::cache::acquire_operation_permit(None).await;
    let base_dir = get_minecraft_base();
    let mods_dir = base_dir.join("versions").join(&version_id).join("mods");

    if !mods_dir.exists() {
        tokio::fs::create_dir_all(&mods_dir)
            .await
            .map_err(|e| format!("Failed to create mods directory: {}", e))?;
    }

    let path = std::path::Path::new(&file_path);
    if !path.exists() || !path.is_file() {
        return Err(format!("File does not exist: {}", file_path));
    }

    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown.jar")
        .to_string();

    let target_path = mods_dir.join(&filename);

    tokio::fs::copy(&path, &target_path)
        .await
        .map_err(|e| format!("Failed to copy mod file: {}", e))?;

    tracing::info!("Imported local mod {} to instance {}", filename, version_id);
    Ok(filename)
}

/// Bind an installed instance to a specific server for updates
#[tauri::command]
pub async fn bind_instance_to_server(
    instance_id: String,
    server_id: String,
    pack_version_id: Option<String>,
    pack_file_name: Option<String>,
) -> Result<(), String> {
    tracing::info!(
        "Binding instance {} to server {} (packVersionId: {:?}, packFileName: {:?})",
        instance_id,
        server_id,
        pack_version_id,
        pack_file_name
    );

    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&instance_id);

    if !instance_dir.exists() {
        return Err(format!(
            "Instance directory does not exist: {}",
            instance_id
        ));
    }

    crate::core::launcher::update_instance_config(&instance_dir, |config| {
        config.server_id = Some(server_id);
        config.pack_version_id = pack_version_id;
        config.pack_file_name = pack_file_name;
    })
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_mc_version_from_id() {
        assert_eq!(
            extract_mc_version_from_id("1.20.1"),
            Some("1.20.1".to_string())
        );
        assert_eq!(
            extract_mc_version_from_id("1.19.4-Fabric-0.15.7"),
            Some("1.19.4".to_string())
        );
        assert_eq!(
            extract_mc_version_from_id("Fabric-1.18.2-0.14.21"),
            Some("1.18.2".to_string())
        );
        assert_eq!(
            extract_mc_version_from_id("NeoForge-1.20.4-20.4.80-beta"),
            Some("1.20.4".to_string())
        );
        assert_eq!(
            extract_mc_version_from_id("1.8.9-forge1.8.9-11.15.1.2318-1.8.9"),
            Some("1.8.9".to_string())
        );
        assert_eq!(extract_mc_version_from_id("invalid-version"), None);
        assert_eq!(extract_mc_version_from_id("47.1.0"), None); // Forge version shouldn't be extracted
    }

    #[test]
    fn test_parse_version_json() {
        let vanilla_json = r#"{
            "id": "1.20.1",
            "type": "release"
        }"#;
        let (mc, loader, mv, _mt, _mpid) = parse_version_json(vanilla_json, "1.20.1");
        assert_eq!(mc, "1.20.1");
        assert_eq!(loader, "Vanilla");
        assert_eq!(mv, None);

        let fabric_json = r#"{
            "id": "fabric-loader-0.15.7-1.20.1",
            "inheritsFrom": "1.20.1",
            "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "modpackVersion": "1.0.0",
            "modpackType": "CurseForge"
        }"#;
        let (mc, loader, mv, mt, _mpid) =
            parse_version_json(fabric_json, "fabric-loader-0.15.7-1.20.1");
        assert_eq!(mc, "1.20.1");
        assert_eq!(loader, "Fabric");
        assert_eq!(mv, Some("1.0.0".to_string()));
        assert_eq!(mt, Some("CurseForge".to_string()));

        let forge_json = r#"{
            "id": "1.20.1-forge-47.2.20",
            "inheritsFrom": "1.20.1",
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher"
        }"#;
        let (mc, loader, _mv, _mt, _mpid) = parse_version_json(forge_json, "1.20.1-forge-47.2.20");
        assert_eq!(mc, "1.20.1");
        assert_eq!(loader, "Forge");

        let neoforge_json = r#"{
            "id": "1.20.4-neoforge-20.4.80",
            "inheritsFrom": "1.20.4"
        }"#;
        let (mc, loader, _mv, _mt, _mpid) =
            parse_version_json(neoforge_json, "1.20.4-neoforge-20.4.80");
        assert_eq!(mc, "1.20.4");
        assert_eq!(loader, "NeoForge");
    }

    #[test]
    fn test_is_known_mc_version_and_extract_year_based() {
        for valid in [
            "1.20",
            "1.20.1",
            "1.21.4-pre1",
            "1.21.4-rc1",
            "26.1",
            "26.1.2",
            "26.2-pre-1",
            "26.3-snapshot-4",
            "26.1-rc-1",
            "24w14a",
        ] {
            assert!(is_known_mc_version(valid), "expected valid: {valid}");
        }

        for invalid in [
            "",
            "26.1.0.5",
            "26.0.63",
            "31.2.63",
            "35.1.4",
            "47.1.0",
            "55.0.1",
            "fabric-loader-0.16.9-26.1.2",
            "forge-26.1-55.0.1",
            "26.1-neoforge-26.1.0.5",
            "DawnlandPack",
            "quilt-loader-0.25.0-1.20.4",
            "1.20.1-optifine",
        ] {
            assert!(!is_known_mc_version(invalid), "expected invalid: {invalid}");
        }

        assert!(is_classic_mc_version("1.16.4"));
        assert!(!is_classic_mc_version("26.1"));
        assert!(!is_classic_mc_version("35.1.4"));

        assert_eq!(extract_mc_version_from_id("31.2.63"), None);
        assert_eq!(extract_mc_version_from_id("35.1.4"), None);
        assert_eq!(extract_mc_version_from_id("26.0.63"), None);
        assert_eq!(
            extract_mc_version_from_id("forge-35.1.4-1.16.4").as_deref(),
            Some("1.16.4")
        );
        assert_eq!(
            extract_mc_version_from_id("forge-31.2.63-1.15.2").as_deref(),
            Some("1.15.2")
        );

        assert_eq!(
            extract_mc_version_from_id("1.20.4-neoforge-20.4.80").as_deref(),
            Some("1.20.4")
        );
        assert_eq!(
            extract_mc_version_from_id("1.20.1-forge-47.2.20").as_deref(),
            Some("1.20.1")
        );
        assert_eq!(
            extract_mc_version_from_id("fabric-loader-0.15.7-1.20.1").as_deref(),
            Some("1.20.1")
        );
        assert_eq!(
            extract_mc_version_from_id("26.1-neoforge-26.1.0.5").as_deref(),
            Some("26.1")
        );
        assert_eq!(
            extract_mc_version_from_id("fabric-loader-0.16.9-26.1.2").as_deref(),
            Some("26.1.2")
        );
        assert_eq!(
            extract_mc_version_from_id("forge-26.1-55.0.1").as_deref(),
            Some("26.1")
        );
        assert_eq!(
            extract_mc_version_from_id("neoforge-26.1"),
            None
        );
        assert_eq!(
            extract_mc_version_from_id("24w14a-custom").as_deref(),
            Some("24w14a")
        );
    }

    #[tokio::test]
    async fn test_get_instance_details_resolves_year_based_mc_versions() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");

        for (inst_id, json, expected_mc) in [
            (
                "26.1",
                r#"{"id":"26.1","type":"release"}"#,
                "26.1",
            ),
            (
                "26.2-pre-1",
                r#"{"id":"26.2-pre-1","type":"snapshot"}"#,
                "26.2-pre-1",
            ),
            (
                "26.3-snapshot-4",
                r#"{"id":"26.3-snapshot-4","type":"snapshot"}"#,
                "26.3-snapshot-4",
            ),
            (
                "fabric-loader-0.16.9-26.1.2",
                r#"{"id":"fabric-loader-0.16.9-26.1.2","inheritsFrom":"26.1.2"}"#,
                "26.1.2",
            ),
            (
                "forge-26.1-55.0.1",
                r#"{"id":"forge-26.1-55.0.1","inheritsFrom":"26.1"}"#,
                "26.1",
            ),
        ] {
            let inst_dir = versions_dir.join(inst_id);
            tokio::fs::create_dir_all(&inst_dir)
                .await
                .expect("create dir");
            tokio::fs::write(inst_dir.join(format!("{inst_id}.json")), json)
                .await
                .expect("write version json");

            let item = get_instance_details_in_base(temp.path(), inst_id)
                .await
                .expect("get_instance_details_in_base");
            assert_eq!(item.mc_version, expected_mc, "mc_version for {inst_id}");
        }
    }

    #[tokio::test]
    async fn test_scan_installed_instances_keeps_updating_instance_after_task_cancellation() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "DawnlandPack";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "DawnlandPack",
            "inheritsFrom": "26.1.2"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{
            "icon": "icon.png",
            "mcVersion": "26.1.2",
            "loaderType": "NeoForge",
            "modpackVersion": "0.13.0-beta",
            "modpackType": "CurseForge",
            "modpackProjectId": "1148445",
            "isInstalling": false,
            "isUpdating": true
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let mut task = crate::core::task::TaskState::new(
            "task_1".to_string(),
            crate::core::task::TaskType::InstallModpack {
                zip_path: "test.zip".to_string(),
                instance_name: inst_id.to_string(),
                is_update: true,
                project_id: Some("1148445".to_string()),
                server_id: Some("33".to_string()),
                pack_version_id: Some("9343763".to_string()),
                pack_file_name: None,
            },
        );
        task.status = crate::core::task::TaskStatus::Cancelled;
        task.error = Some("Task cancelled".to_string());

        let tasks = vec![task];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        let item = &instances[0];
        assert_eq!(item.id, inst_id);
        assert_eq!(item.name, inst_id);
        assert_eq!(item.mc_version, "26.1.2");
        assert_eq!(item.loader_type, "NeoForge");
        assert_eq!(item.modpack_version.as_deref(), Some("0.13.0-beta"));
        assert_eq!(item.modpack_type.as_deref(), Some("CurseForge"));
        assert_eq!(item.modpack_project_id.as_deref(), Some("1148445"));
        assert_eq!(item.status, crate::models::instance::InstanceStatus::Updating);

        // Verify dlml.json on disk has been migrated: old fields removed, new status written
        let updated_dlml = tokio::fs::read_to_string(inst_dir.join("dlml.json"))
            .await
            .expect("read updated dlml.json");
        assert!(updated_dlml.contains("\"status\": \"updating\""));
        assert!(!updated_dlml.contains("isUpdating"));
        assert!(!updated_dlml.contains("isInstalling"));
    }

    #[tokio::test]
    async fn test_scan_installed_instances_marks_cancelling_when_dlml_is_cancelling() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "DawnlandPack";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "DawnlandPack",
            "inheritsFrom": "26.1.2"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{
            "icon": "icon.png",
            "mcVersion": "26.1.2",
            "loaderType": "NeoForge",
            "modpackVersion": "0.13.0-beta",
            "modpackType": "CurseForge",
            "modpackProjectId": "1148445",
            "isUpdating": true,
            "isCancelling": true
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let tasks = vec![];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        let item = &instances[0];
        assert_eq!(item.id, inst_id);
        assert_eq!(item.status, crate::models::instance::InstanceStatus::CancellingUpdate);

        let updated_dlml = tokio::fs::read_to_string(inst_dir.join("dlml.json"))
            .await
            .expect("read updated dlml.json");
        assert!(updated_dlml.contains("\"status\": \"cancellingUpdate\""));
        assert!(!updated_dlml.contains("isUpdating"));
        assert!(!updated_dlml.contains("isCancelling"));
    }

    #[tokio::test]
    async fn test_scan_installed_instances_detects_running_status() {
        use std::collections::HashSet;
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "RunningPack";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "RunningPack",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{
            "mcVersion": "1.20.1",
            "loaderType": "Vanilla",
            "status": "ready"
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let mut running_set = HashSet::new();
        running_set.insert(inst_id.to_string());

        let tasks = vec![];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: Some(&running_set),
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Running);
    }

    #[tokio::test]
    async fn test_scan_installed_instances_completed_update_task_does_not_promote_ready() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "ReadyPackWithDoneUpdate";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "ReadyPackWithDoneUpdate",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{
            "status": "ready"
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let mut completed_task = crate::core::task::TaskState::new(
            "task_update_done".to_string(),
            crate::core::task::TaskType::InstallModpack {
                zip_path: "test.zip".to_string(),
                instance_name: inst_id.to_string(),
                is_update: true,
                project_id: None,
                server_id: None,
                pack_version_id: None,
                pack_file_name: None,
            },
        );
        completed_task.status = crate::core::task::TaskStatus::Completed;

        let tasks = vec![completed_task];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Ready);
    }

    #[tokio::test]
    async fn test_scan_installed_instances_active_update_task_promotes_ready() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "ReadyPackWithRunningUpdate";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "ReadyPackWithRunningUpdate",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{
            "status": "ready"
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let mut running_task = crate::core::task::TaskState::new(
            "task_update_running".to_string(),
            crate::core::task::TaskType::InstallModpack {
                zip_path: "test.zip".to_string(),
                instance_name: inst_id.to_string(),
                is_update: true,
                project_id: None,
                server_id: None,
                pack_version_id: None,
                pack_file_name: None,
            },
        );
        running_task.status = crate::core::task::TaskStatus::Running;

        let tasks = vec![running_task];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Updating);
    }

    #[tokio::test]
    async fn test_scan_installed_instances_migrates_legacy_idle_to_ready() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "IdlePack";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "IdlePack",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{
            "mcVersion": "1.20.1",
            "loaderType": "Vanilla",
            "status": "idle"
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let tasks = vec![];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Ready);

        // Verify dlml.json on disk was rewritten from "idle" to "ready"
        let updated_dlml = tokio::fs::read_to_string(inst_dir.join("dlml.json"))
            .await
            .expect("read updated dlml.json");
        assert!(updated_dlml.contains("\"status\": \"ready\""));
        assert!(!updated_dlml.contains("\"status\": \"idle\""));
        assert!(!updated_dlml.contains("\"idle\""));
    }

    #[tokio::test]
    async fn test_scan_installed_instances_mod_download_task_does_not_promote_ready() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "ReadyPackWithModDownload";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "ReadyPackWithModDownload",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{ "status": "ready" }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let mut mod_task = crate::core::task::TaskState::new(
            "task_mod_running".to_string(),
            crate::core::task::TaskType::InstallMod {
                source: "modrinth".into(),
                project_id: "mod1".into(),
                file_id: "f1".into(),
                mod_name: Some("testmod".into()),
                download_url: "http://example.com/mod.jar".into(),
                instance_id: Some(inst_id.to_string()),
                target_dir: None,
                dependencies: None,
                keep_both: None,
                fail_on_duplicate: None,
                slug: None,
                original_filename: None,
                version_number: None,
            },
        );
        mod_task.status = crate::core::task::TaskStatus::Running;

        let tasks = vec![mod_task];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        // Status must NOT be promoted to Installing!
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Ready);
    }

    #[tokio::test]
    async fn test_scan_installed_instances_prefers_latest_active_task_over_old_history() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "PackWithHistoryAndActive";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "PackWithHistoryAndActive",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{ "status": "ready" }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        // Old completed installation task appearing FIRST in the slice
        let mut old_task = crate::core::task::TaskState::new(
            "old_install".to_string(),
            crate::core::task::TaskType::InstallVanilla {
                version_id: "1.20.1".into(),
                version_json_url: "".into(),
                custom_instance_name: Some(inst_id.to_string()),
                is_dependency: None,
            },
        );
        old_task.status = crate::core::task::TaskStatus::Completed;
        old_task.created_at = 100;
        old_task.updated_at = 150;

        // Newer active update task appearing SECOND in the slice
        let mut new_update_task = crate::core::task::TaskState::new(
            "new_update".to_string(),
            crate::core::task::TaskType::InstallModpack {
                zip_path: "p.zip".into(),
                instance_name: inst_id.to_string(),
                is_update: true,
                project_id: None,
                server_id: None,
                pack_version_id: None,
                pack_file_name: None,
            },
        );
        new_update_task.status = crate::core::task::TaskStatus::Running;
        new_update_task.created_at = 200;
        new_update_task.updated_at = 250;

        let tasks = vec![old_task, new_update_task];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        // Must derive status from new active update task (Updating), not stopping at old completed task
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Updating);
    }

    #[tokio::test]
    async fn test_scan_installed_instances_cancelled_update_with_running_mod_stays_ready() {
        use std::collections::HashMap;
        use std::sync::Arc;
        use tempfile::tempdir;
        use tokio::sync::RwLock;
        use tokio_util::sync::CancellationToken;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_id = "ReadyPackCancelledUpdateRunningMod";
        let inst_dir = versions_dir.join(inst_id);
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let version_json = r#"{
            "id": "ReadyPackCancelledUpdateRunningMod",
            "inheritsFrom": "1.20.1"
        }"#;
        tokio::fs::write(inst_dir.join(format!("{}.json", inst_id)), version_json)
            .await
            .expect("write version json");

        let dlml_json = r#"{ "status": "ready" }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        // Old cancelled update task in DB history
        let mut cancelled_update = crate::core::task::TaskState::new(
            "old_cancelled_update".to_string(),
            crate::core::task::TaskType::InstallModpack {
                zip_path: "p.zip".into(),
                instance_name: inst_id.to_string(),
                is_update: true,
                project_id: None,
                server_id: None,
                pack_version_id: None,
                pack_file_name: None,
            },
        );
        cancelled_update.status = crate::core::task::TaskStatus::Cancelled;

        // Currently running mod download task on the same instance
        let mut running_mod = crate::core::task::TaskState::new(
            "running_mod".to_string(),
            crate::core::task::TaskType::InstallMod {
                source: "modrinth".into(),
                project_id: "mod1".into(),
                file_id: "f1".into(),
                mod_name: Some("testmod".into()),
                download_url: "http://example.com/mod.jar".into(),
                instance_id: Some(inst_id.to_string()),
                target_dir: None,
                dependencies: None,
                keep_both: None,
                fail_on_duplicate: None,
                slug: None,
                original_filename: None,
                version_number: None,
            },
        );
        running_mod.status = crate::core::task::TaskStatus::Running;

        let (_, done_rx) = tokio::sync::watch::channel(false);
        let running_mod_type = running_mod.task_type.clone();
        let active_tasks_map = HashMap::from([(
            "running_mod".to_string(),
            Arc::new(crate::core::task::manager::TaskWorkerHandle {
                cancel_token: Arc::new(CancellationToken::new()),
                done_rx,
                instance_id: Some(inst_id.to_string()),
                task_type: running_mod_type,
                state: Arc::new(RwLock::new(running_mod.clone())),
            }),
        )]);
        let active_tasks_lock = RwLock::new(active_tasks_map);

        let tasks = vec![cancelled_update, running_mod];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: Some(&active_tasks_lock),
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert_eq!(instances.len(), 1);
        // Reported status must stay Ready, NOT CancellingUpdate!
        assert_eq!(instances[0].status, crate::models::instance::InstanceStatus::Ready);
    }

    #[tokio::test]
    async fn test_scan_installed_instances_install_failed_and_external_semantics() {
        use std::collections::HashMap;
        use std::sync::Arc;
        use tempfile::tempdir;
        use tokio::sync::RwLock;
        use tokio_util::sync::CancellationToken;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        tokio::fs::create_dir_all(&versions_dir).await.unwrap();

        // 1. InstallFailed instance without active task -> skipped (not shown as Ready) and directory preserved
        let failed_idle = versions_dir.join("FailedIdlePack");
        tokio::fs::create_dir_all(&failed_idle).await.unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &failed_idle.join("dlml.json"),
            &crate::core::launcher::InstanceConfig {
                status: crate::models::instance::InstanceStatus::InstallFailed,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // 2. InstallFailed instance WITH active retry task -> promoted to Installing and visible
        let failed_retrying = versions_dir.join("FailedRetryingPack");
        tokio::fs::create_dir_all(&failed_retrying).await.unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &failed_retrying.join("dlml.json"),
            &crate::core::launcher::InstanceConfig {
                mc_version: Some("1.21.1".into()),
                status: crate::models::instance::InstanceStatus::InstallFailed,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut retry_task = crate::core::task::TaskState::new(
            "retry_modpack".to_string(),
            crate::core::task::TaskType::InstallModpack {
                zip_path: "p.zip".into(),
                instance_name: "FailedRetryingPack".into(),
                is_update: false,
                project_id: None,
                server_id: None,
                pack_version_id: None,
                pack_file_name: None,
            },
        );
        retry_task.status = crate::core::task::TaskStatus::Running;
        let (_, done_rx) = tokio::sync::watch::channel(false);
        let active_tasks_lock = RwLock::new(HashMap::from([(
            "retry_modpack".to_string(),
            Arc::new(crate::core::task::manager::TaskWorkerHandle {
                cancel_token: Arc::new(CancellationToken::new()),
                done_rx,
                instance_id: Some("FailedRetryingPack".to_string()),
                task_type: retry_task.task_type.clone(),
                state: Arc::new(RwLock::new(retry_task.clone())),
            }),
        )]));

        // 3. Zombie CancellingInstall (>60s old, no active task) -> removed (NOT reset to Ready)
        let zombie_cancelling = versions_dir.join("ZombieCancellingInstall");
        tokio::fs::create_dir_all(&zombie_cancelling).await.unwrap();
        let zombie_cfg_path = zombie_cancelling.join("dlml.json");
        crate::core::launcher::write_instance_config_atomic(
            &zombie_cfg_path,
            &crate::core::launcher::InstanceConfig {
                status: crate::models::instance::InstanceStatus::CancellingInstall,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&zombie_cfg_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        // 4. External-launcher instance (no dlml.json, has <id>.json) -> preserved and scanned as Ready
        let external_inst = versions_dir.join("ExternalLauncher121");
        tokio::fs::create_dir_all(&external_inst).await.unwrap();
        tokio::fs::write(
            external_inst.join("ExternalLauncher121.json"),
            r#"{"id":"ExternalLauncher121","inheritsFrom":"1.21.1"}"#,
        )
        .await
        .unwrap();

        let tasks = vec![retry_task];
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: Some(&active_tasks_lock),
            tasks: &tasks,
            running_instances: None,
        };

        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .expect("scan instances");

        assert!(failed_idle.exists(), "InstallFailed dir should remain for retry");
        assert!(!zombie_cancelling.exists(), "Zombie CancellingInstall should be cleaned up");
        assert!(external_inst.exists());
        assert!(!external_inst.join("dlml.json").exists());

        assert_eq!(instances.len(), 2);
        let retrying = instances.iter().find(|i| i.id == "FailedRetryingPack").unwrap();
        assert_eq!(retrying.status, crate::models::instance::InstanceStatus::Installing);
        let external = instances.iter().find(|i| i.id == "ExternalLauncher121").unwrap();
        assert_eq!(external.status, crate::models::instance::InstanceStatus::Ready);
    }

    #[test]
    fn test_validate_preset_download_url() {
        let ok_mr = reqwest::Url::parse("https://cdn.modrinth.com/data/P7dR8mSH/versions/1.0/mod.jar").unwrap();
        let ok_cf = reqwest::Url::parse("https://edge.forgecdn.net/files/123/456/mod.jar").unwrap();
        let ok_cf2 = reqwest::Url::parse("https://media.forgecdn.net/files/123/456/mod.jar").unwrap();
        let ok_cf3 = reqwest::Url::parse("https://curseforge.com/api/v1/mods/123").unwrap();

        assert!(validate_preset_download_url(&ok_mr).is_ok());
        assert!(validate_preset_download_url(&ok_cf).is_ok());
        assert!(validate_preset_download_url(&ok_cf2).is_ok());
        assert!(validate_preset_download_url(&ok_cf3).is_ok());

        let bad_scheme = reqwest::Url::parse("http://cdn.modrinth.com/data/mod.jar").unwrap();
        assert!(validate_preset_download_url(&bad_scheme).is_err());

        let bad_host = reqwest::Url::parse("https://evil.com/mod.jar").unwrap();
        assert!(validate_preset_download_url(&bad_host).is_err());

        let bad_local = reqwest::Url::parse("https://localhost/mod.jar").unwrap();
        assert!(validate_preset_download_url(&bad_local).is_err());

        let bad_ip = reqwest::Url::parse("https://127.0.0.1/mod.jar").unwrap();
        assert!(validate_preset_download_url(&bad_ip).is_err());

        let bad_private = reqwest::Url::parse("https://192.168.1.1/mod.jar").unwrap();
        assert!(validate_preset_download_url(&bad_private).is_err());
    }

    #[test]
    fn test_rewrite_modrinth_cdn_url_with_base() {
        let orig = "https://cdn.modrinth.com/data/P7dR8mSH/versions/1.0/mod.jar?download=1";

        let ipv4 = rewrite_modrinth_cdn_url_with_base(orig, "http://127.0.0.1:45678/modrinth-cdn")
            .expect("ipv4 loopback rewrite");
        assert_eq!(
            ipv4.as_str(),
            "http://127.0.0.1:45678/modrinth-cdn/data/P7dR8mSH/versions/1.0/mod.jar?download=1"
        );

        let ipv6 = rewrite_modrinth_cdn_url_with_base(orig, "http://[::1]:45678/modrinth-cdn/")
            .expect("ipv6 loopback rewrite");
        assert_eq!(
            ipv6.as_str(),
            "http://[::1]:45678/modrinth-cdn/data/P7dR8mSH/versions/1.0/mod.jar?download=1"
        );

        let localhost =
            rewrite_modrinth_cdn_url_with_base(orig, "http://localhost:45678/modrinth-cdn")
                .expect("localhost loopback rewrite");
        assert_eq!(
            localhost.as_str(),
            "http://localhost:45678/modrinth-cdn/data/P7dR8mSH/versions/1.0/mod.jar?download=1"
        );

        for bad_base in [
            "https://evil.example.com/cdn",
            "http://192.168.1.5:8080/cdn",
            "http://0.0.0.0:8080/cdn",
            "http://127.0.0.1@evil.com/cdn",
            "http://localhost.evil.com/cdn",
            "file:///etc/passwd",
            "http://127.0.0.1:8080?x=1",
        ] {
            assert!(
                rewrite_modrinth_cdn_url_with_base(orig, bad_base).is_none(),
                "expected base '{}' to be rejected",
                bad_base
            );
        }

        assert!(rewrite_modrinth_cdn_url_with_base(
            "https://evil.example.com/mod.jar",
            "http://127.0.0.1:45678/modrinth-cdn"
        )
        .is_none());
        assert!(rewrite_modrinth_cdn_url_with_base(
            "http://cdn.modrinth.com/mod.jar",
            "http://127.0.0.1:45678/modrinth-cdn"
        )
        .is_none());
    }

    #[tokio::test]
    async fn test_rename_instance_in_dir_updates_files_and_metadata() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("1.20.1");
        tokio::fs::create_dir_all(old_dir.join("mods"))
            .await
            .expect("create old dir");

        let version_json = r#"{
            "id": "1.20.1",
            "type": "release"
        }"#;
        tokio::fs::write(old_dir.join("1.20.1.json"), version_json)
            .await
            .expect("write version json");
        tokio::fs::write(old_dir.join("1.20.1.jar"), b"fake-jar")
            .await
            .expect("write jar");

        let dlml_json = r#"{
            "name": "1.20.1",
            "status": "ready"
        }"#;
        tokio::fs::write(old_dir.join("dlml.json"), dlml_json)
            .await
            .expect("write dlml.json");

        let mod_dest = old_dir.join("mods").join("sodium.jar");
        let tasks = vec![crate::downloader::DownloadTask::new(
            "https://example.com/sodium.jar".to_string(),
            mod_dest.to_string_lossy().to_string(),
            None,
            None,
        )];
        tokio::fs::write(
            old_dir.join("modpack_tasks.json"),
            serde_json::to_string_pretty(&tasks).unwrap(),
        )
        .await
        .expect("write modpack_tasks.json");

        // Also create a child instance inheriting from 1.20.1
        let child_dir = versions_dir.join("ChildPack");
        tokio::fs::create_dir_all(&child_dir).await.unwrap();
        tokio::fs::write(
            child_dir.join("ChildPack.json"),
            r#"{ "id": "ChildPack", "inheritsFrom": "1.20.1" }"#,
        )
        .await
        .unwrap();

        rename_instance_in_dir(&versions_dir, "1.20.1", "SurvivalPack")
            .await
            .expect("rename should succeed");

        assert!(!old_dir.exists());
        let new_dir = versions_dir.join("SurvivalPack");
        assert!(new_dir.exists());
        assert!(!new_dir.join("1.20.1.json").exists());
        assert!(!new_dir.join("1.20.1.jar").exists());
        assert!(new_dir.join("SurvivalPack.jar").exists());

        let new_json_content = tokio::fs::read_to_string(new_dir.join("SurvivalPack.json"))
            .await
            .expect("read new json");
        let parsed: serde_json::Value = serde_json::from_str(&new_json_content).unwrap();
        assert_eq!(parsed.get("id").and_then(|v| v.as_str()), Some("SurvivalPack"));
        assert_eq!(parsed.get("clientVersion").and_then(|v| v.as_str()), Some("1.20.1"));

        let new_dlml = tokio::fs::read_to_string(new_dir.join("dlml.json"))
            .await
            .expect("read dlml.json");
        let parsed_dlml: crate::core::launcher::InstanceConfig =
            serde_json::from_str(&new_dlml).unwrap();
        assert_eq!(parsed_dlml.name.as_deref(), Some("SurvivalPack"));

        let updated_tasks_str = tokio::fs::read_to_string(new_dir.join("modpack_tasks.json"))
            .await
            .expect("read modpack_tasks.json");
        let updated_tasks: Vec<crate::downloader::DownloadTask> =
            serde_json::from_str(&updated_tasks_str).unwrap();
        assert_eq!(
            updated_tasks[0].dest_path,
            new_dir.join("mods").join("sodium.jar").to_string_lossy().to_string()
        );

        let child_json = tokio::fs::read_to_string(child_dir.join("ChildPack.json"))
            .await
            .unwrap();
        let parsed_child: serde_json::Value = serde_json::from_str(&child_json).unwrap();
        assert_eq!(
            parsed_child.get("inheritsFrom").and_then(|v| v.as_str()),
            Some("SurvivalPack")
        );
    }

    #[tokio::test]
    async fn test_rename_instance_in_dir_case_only_and_conflicts() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let inst_a = versions_dir.join("TestPack");
        let inst_b = versions_dir.join("OtherPack");
        tokio::fs::create_dir_all(&inst_a).await.unwrap();
        tokio::fs::create_dir_all(&inst_b).await.unwrap();

        tokio::fs::write(
            inst_a.join("TestPack.json"),
            r#"{ "id": "TestPack", "clientVersion": "1.20.1" }"#,
        )
        .await
        .unwrap();
        tokio::fs::write(inst_a.join("TestPack.jar"), b"jar").await.unwrap();
        tokio::fs::write(
            inst_b.join("OtherPack.json"),
            r#"{ "id": "OtherPack", "clientVersion": "1.20.1" }"#,
        )
        .await
        .unwrap();

        // Case-only rename on same instance should succeed
        rename_instance_in_dir(&versions_dir, "TestPack", "testpack")
            .await
            .expect("case-only rename should succeed");

        let entries: Vec<String> = std::fs::read_dir(&versions_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(entries.contains(&"testpack".to_string()));
        assert!(!entries.contains(&"TestPack".to_string()));

        let renamed_dir = versions_dir.join("testpack");
        let renamed_files: Vec<String> = std::fs::read_dir(&renamed_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(renamed_files.contains(&"testpack.json".to_string()));
        assert!(renamed_files.contains(&"testpack.jar".to_string()));
        assert!(!renamed_files.contains(&"TestPack.json".to_string()));
        assert!(!renamed_files.contains(&"TestPack.jar".to_string()));

        let json_str = tokio::fs::read_to_string(renamed_dir.join("testpack.json"))
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed.get("id").and_then(|v| v.as_str()), Some("testpack"));

        // Case-insensitive conflict against another instance should fail
        let conflict_err = rename_instance_in_dir(&versions_dir, "testpack", "otherpack")
            .await
            .expect_err("case-insensitive collision with another instance must fail");
        assert!(conflict_err.contains("already exists"));

        // Invalid path characters and reserved names must fail
        assert!(rename_instance_in_dir(&versions_dir, "testpack", "bad/name")
            .await
            .is_err());
        assert!(rename_instance_in_dir(&versions_dir, "testpack", "CON")
            .await
            .is_err());
        assert!(rename_instance_in_dir(&versions_dir, "testpack", "trailing.")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_rename_instance_in_dir_malformed_dlml_preserves_old_instance() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("1.20.1");
        tokio::fs::create_dir_all(&old_dir).await.unwrap();

        let orig_version_json = r#"{ "id": "1.20.1", "type": "release" }"#;
        tokio::fs::write(old_dir.join("1.20.1.json"), orig_version_json)
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.jar"), b"jar-bytes")
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.json.bak"), b"bak-bytes")
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("dlml.json"), "{ malformed json")
            .await
            .unwrap();

        let child_dir = versions_dir.join("ChildPack");
        tokio::fs::create_dir_all(&child_dir).await.unwrap();
        tokio::fs::write(
            child_dir.join("ChildPack.json"),
            r#"{ "id": "ChildPack", "inheritsFrom": "1.20.1" }"#,
        )
        .await
        .unwrap();

        let err = rename_instance_in_dir(&versions_dir, "1.20.1", "SurvivalPack")
            .await
            .expect_err("malformed dlml.json must fail rename");
        assert!(err.contains("parse instance config"));

        assert!(old_dir.exists());
        assert!(!versions_dir.join("SurvivalPack").exists());
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("1.20.1.json"))
                .await
                .unwrap(),
            orig_version_json
        );
        assert!(old_dir.join("1.20.1.jar").exists());
        assert!(old_dir.join("1.20.1.json.bak").exists());

        let child_json: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(child_dir.join("ChildPack.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            child_json.get("inheritsFrom").and_then(|v| v.as_str()),
            Some("1.20.1")
        );

        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &[],
            running_instances: None,
        };
        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .unwrap();
        assert!(instances.iter().any(|item| item.id == "1.20.1"));
    }

    #[tokio::test]
    async fn test_rename_instance_in_dir_malformed_modpack_tasks_preserves_old_instance() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("1.20.1");
        tokio::fs::create_dir_all(&old_dir).await.unwrap();

        tokio::fs::write(
            old_dir.join("1.20.1.json"),
            r#"{ "id": "1.20.1", "clientVersion": "1.20.1" }"#,
        )
        .await
        .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.jar"), b"jar")
            .await
            .unwrap();
        tokio::fs::write(
            old_dir.join("dlml.json"),
            r#"{ "name": "1.20.1", "status": "ready" }"#,
        )
        .await
        .unwrap();
        tokio::fs::write(old_dir.join("modpack_tasks.json"), "{ invalid tasks")
            .await
            .unwrap();

        let err = rename_instance_in_dir(&versions_dir, "1.20.1", "SurvivalPack")
            .await
            .expect_err("malformed modpack_tasks.json must fail rename");
        assert!(err.contains("modpack_tasks.json"));

        assert!(old_dir.exists());
        assert!(!versions_dir.join("SurvivalPack").exists());
        assert!(old_dir.join("1.20.1.json").exists());
        assert!(old_dir.join("1.20.1.jar").exists());
    }

    #[tokio::test]
    async fn test_rename_instance_in_dir_blocked_jar_rolls_back_directory() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("1.20.1");
        tokio::fs::create_dir_all(&old_dir).await.unwrap();

        let orig_json = r#"{ "id": "1.20.1", "type": "release" }"#;
        tokio::fs::write(old_dir.join("1.20.1.json"), orig_json)
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.jar"), b"jar-bytes")
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.json.bak"), b"bak-bytes")
            .await
            .unwrap();

        // Create a non-empty directory at the target jar name so renaming 1.20.1.jar fails
        let blocking_dir = old_dir.join("SurvivalPack.jar");
        tokio::fs::create_dir_all(&blocking_dir).await.unwrap();
        tokio::fs::write(blocking_dir.join("lock"), b"x")
            .await
            .unwrap();

        let err = rename_instance_in_dir(&versions_dir, "1.20.1", "SurvivalPack")
            .await
            .expect_err("blocked jar rename must fail");
        assert!(!err.is_empty());

        assert!(old_dir.exists());
        assert!(!versions_dir.join("SurvivalPack").exists());
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("1.20.1.json"))
                .await
                .unwrap(),
            orig_json
        );
        assert!(old_dir.join("1.20.1.jar").exists());
        assert!(old_dir.join("1.20.1.json.bak").exists());
    }

    #[tokio::test]
    async fn test_commit_rename_plan_rolls_back_all_mutated_files_on_dependent_failure() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("1.20.1");
        let new_dir = versions_dir.join("SurvivalPack");
        tokio::fs::create_dir_all(old_dir.join("mods"))
            .await
            .unwrap();

        let orig_version_json = r#"{ "id": "1.20.1", "type": "release" }"#;
        tokio::fs::write(old_dir.join("1.20.1.json"), orig_version_json)
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.jar"), b"jar-bytes")
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.json.bak"), b"bak-bytes")
            .await
            .unwrap();

        let orig_dlml = r#"{ "name": "1.20.1", "status": "ready" }"#;
        tokio::fs::write(old_dir.join("dlml.json"), orig_dlml)
            .await
            .unwrap();

        let tasks = vec![crate::downloader::DownloadTask::new(
            "https://example.com/sodium.jar".to_string(),
            old_dir
                .join("mods")
                .join("sodium.jar")
                .to_string_lossy()
                .to_string(),
            None,
            None,
        )];
        let orig_tasks = serde_json::to_string_pretty(&tasks).unwrap();
        tokio::fs::write(old_dir.join("modpack_tasks.json"), &orig_tasks)
            .await
            .unwrap();

        let child_a_dir = versions_dir.join("ChildA");
        tokio::fs::create_dir_all(&child_a_dir).await.unwrap();
        let orig_child_a = r#"{ "id": "ChildA", "inheritsFrom": "1.20.1" }"#;
        tokio::fs::write(child_a_dir.join("ChildA.json"), orig_child_a)
            .await
            .unwrap();

        let mut plan = prepare_rename_commit_plan(
            &versions_dir,
            &old_dir,
            &new_dir,
            "1.20.1",
            "SurvivalPack",
        )
        .await
        .expect("prepare plan");

        // Inject a failing second dependent update where an intermediate path component is a regular file
        let blocker_file = versions_dir.join("write_blocker_file");
        tokio::fs::write(&blocker_file, b"not-a-dir")
            .await
            .unwrap();
        plan.dependent_updates.push(DependentJsonUpdate {
            json_path: blocker_file.join("ChildB.json"),
            orig_bytes: Vec::new(),
            updated_bytes: br#"{"id":"ChildB","inheritsFrom":"SurvivalPack"}"#.to_vec(),
        });

        let err = commit_rename_plan(&old_dir, &new_dir, "1.20.1", "SurvivalPack", false, plan)
            .await
            .expect_err("second dependent write failure must fail commit");
        assert!(err.contains("inheritsFrom"));

        // Verify full rollback of directory, internal files, configs, tasks, and ChildA
        assert!(old_dir.exists());
        assert!(!new_dir.exists());
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("1.20.1.json"))
                .await
                .unwrap(),
            orig_version_json
        );
        assert!(!old_dir.join("SurvivalPack.json").exists());
        assert!(old_dir.join("1.20.1.jar").exists());
        assert!(!old_dir.join("SurvivalPack.jar").exists());
        assert!(old_dir.join("1.20.1.json.bak").exists());
        assert!(!old_dir.join("SurvivalPack.json.bak").exists());
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("dlml.json"))
                .await
                .unwrap(),
            orig_dlml
        );
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("modpack_tasks.json"))
                .await
                .unwrap(),
            orig_tasks
        );
        assert_eq!(
            tokio::fs::read_to_string(child_a_dir.join("ChildA.json"))
                .await
                .unwrap(),
            orig_child_a
        );

        // No leftover temporary backup/staging files
        let mut dir_entries = tokio::fs::read_dir(&old_dir).await.unwrap();
        while let Some(entry) = dir_entries.next_entry().await.unwrap() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with(".dlml_rename_"),
                "unexpected leftover temp file: {}",
                name
            );
        }

        // Instance remains scannable under old name
        let task_ctx = InstanceTaskContext {
            starting_instances: None,
            active_tasks: None,
            tasks: &[],
            running_instances: None,
        };
        let (instances, _) = scan_installed_instances_internal(&versions_dir, &task_ctx)
            .await
            .unwrap();
        assert!(instances.iter().any(|item| item.id == "1.20.1"));
        assert!(!instances.iter().any(|item| item.id == "SurvivalPack"));
    }

    #[tokio::test]
    async fn test_commit_rename_plan_case_only_rolls_back_casing_and_contents() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("TestPack");
        let new_dir = versions_dir.join("testpack");
        tokio::fs::create_dir_all(&old_dir).await.unwrap();

        let orig_version_json = r#"{ "id": "TestPack", "clientVersion": "1.20.1" }"#;
        tokio::fs::write(old_dir.join("TestPack.json"), orig_version_json)
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("TestPack.jar"), b"jar")
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("TestPack.json.bak"), b"bak")
            .await
            .unwrap();

        let child_a_dir = versions_dir.join("ChildA");
        tokio::fs::create_dir_all(&child_a_dir).await.unwrap();
        let orig_child_a = r#"{ "id": "ChildA", "inheritsFrom": "TestPack" }"#;
        tokio::fs::write(child_a_dir.join("ChildA.json"), orig_child_a)
            .await
            .unwrap();

        let mut plan =
            prepare_rename_commit_plan(&versions_dir, &old_dir, &new_dir, "TestPack", "testpack")
                .await
                .expect("prepare case-only plan");

        let blocker_file = versions_dir.join("write_blocker_file");
        tokio::fs::write(&blocker_file, b"not-a-dir")
            .await
            .unwrap();
        plan.dependent_updates.push(DependentJsonUpdate {
            json_path: blocker_file.join("ChildB.json"),
            orig_bytes: Vec::new(),
            updated_bytes: br#"{"id":"ChildB","inheritsFrom":"testpack"}"#.to_vec(),
        });

        let err = commit_rename_plan(&old_dir, &new_dir, "TestPack", "testpack", true, plan)
            .await
            .expect_err("failing dependent write must fail case-only commit");
        assert!(err.contains("inheritsFrom"));

        // Verify exact casing of directory and internal files is restored
        let mut version_entries = Vec::new();
        let mut rd = tokio::fs::read_dir(&versions_dir).await.unwrap();
        while let Some(e) = rd.next_entry().await.unwrap() {
            version_entries.push(e.file_name().to_string_lossy().to_string());
        }
        assert!(version_entries.contains(&"TestPack".to_string()));
        assert!(!version_entries.contains(&"testpack".to_string()));

        let mut inst_entries = Vec::new();
        let mut inst_rd = tokio::fs::read_dir(&old_dir).await.unwrap();
        while let Some(e) = inst_rd.next_entry().await.unwrap() {
            inst_entries.push(e.file_name().to_string_lossy().to_string());
        }
        assert!(inst_entries.contains(&"TestPack.json".to_string()));
        assert!(inst_entries.contains(&"TestPack.jar".to_string()));
        assert!(inst_entries.contains(&"TestPack.json.bak".to_string()));
        assert!(!inst_entries.contains(&"testpack.json".to_string()));
        assert!(!inst_entries.contains(&"testpack.jar".to_string()));
        assert!(!inst_entries.contains(&"testpack.json.bak".to_string()));
        assert!(!inst_entries.iter().any(|n| n.starts_with(".dlml_rename_")));

        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("TestPack.json"))
                .await
                .unwrap(),
            orig_version_json
        );
        assert_eq!(
            tokio::fs::read_to_string(child_a_dir.join("ChildA.json"))
                .await
                .unwrap(),
            orig_child_a
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_rename_instance_in_dir_readonly_modpack_tasks_and_dependent_propagate_and_rollback(
    ) {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");
        let old_dir = versions_dir.join("1.20.1");
        tokio::fs::create_dir_all(old_dir.join("mods"))
            .await
            .unwrap();

        let orig_version_json = r#"{ "id": "1.20.1", "type": "release" }"#;
        tokio::fs::write(old_dir.join("1.20.1.json"), orig_version_json)
            .await
            .unwrap();
        tokio::fs::write(old_dir.join("1.20.1.jar"), b"jar")
            .await
            .unwrap();
        let orig_dlml = r#"{ "name": "1.20.1", "status": "ready" }"#;
        tokio::fs::write(old_dir.join("dlml.json"), orig_dlml)
            .await
            .unwrap();

        let tasks = vec![crate::downloader::DownloadTask::new(
            "https://example.com/sodium.jar".to_string(),
            old_dir
                .join("mods")
                .join("sodium.jar")
                .to_string_lossy()
                .to_string(),
            None,
            None,
        )];
        let orig_tasks = serde_json::to_string_pretty(&tasks).unwrap();
        let tasks_path = old_dir.join("modpack_tasks.json");
        tokio::fs::write(&tasks_path, &orig_tasks).await.unwrap();

        let mut tasks_perms = tokio::fs::metadata(&tasks_path).await.unwrap().permissions();
        tasks_perms.set_readonly(true);
        tokio::fs::set_permissions(&tasks_path, tasks_perms)
            .await
            .unwrap();

        let tasks_err = rename_instance_in_dir(&versions_dir, "1.20.1", "SurvivalPack")
            .await
            .expect_err("read-only modpack_tasks.json write failure must propagate");
        assert!(tasks_err.contains("modpack_tasks.json"));

        // Clear read-only before asserting / next phase
        let mut tasks_perms_rw = tokio::fs::metadata(&tasks_path).await.unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        tasks_perms_rw.set_readonly(false);
        tokio::fs::set_permissions(&tasks_path, tasks_perms_rw)
            .await
            .unwrap();

        assert!(old_dir.exists());
        assert!(!versions_dir.join("SurvivalPack").exists());
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("1.20.1.json"))
                .await
                .unwrap(),
            orig_version_json
        );
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("dlml.json"))
                .await
                .unwrap(),
            orig_dlml
        );
        assert_eq!(
            tokio::fs::read_to_string(&tasks_path).await.unwrap(),
            orig_tasks
        );

        // Now verify read-only dependent instance JSON failure also propagates and rolls back everything
        let child_a_dir = versions_dir.join("ChildA");
        let child_b_dir = versions_dir.join("ChildB");
        tokio::fs::create_dir_all(&child_a_dir).await.unwrap();
        tokio::fs::create_dir_all(&child_b_dir).await.unwrap();
        let orig_child_a = r#"{ "id": "ChildA", "inheritsFrom": "1.20.1" }"#;
        let orig_child_b = r#"{ "id": "ChildB", "inheritsFrom": "1.20.1" }"#;
        tokio::fs::write(child_a_dir.join("ChildA.json"), orig_child_a)
            .await
            .unwrap();
        let child_b_json = child_b_dir.join("ChildB.json");
        tokio::fs::write(&child_b_json, orig_child_b).await.unwrap();

        let mut child_b_perms = tokio::fs::metadata(&child_b_json)
            .await
            .unwrap()
            .permissions();
        child_b_perms.set_readonly(true);
        tokio::fs::set_permissions(&child_b_json, child_b_perms)
            .await
            .unwrap();

        let dep_err = rename_instance_in_dir(&versions_dir, "1.20.1", "SurvivalPack")
            .await
            .expect_err("read-only dependent JSON write failure must propagate");
        assert!(dep_err.contains("inheritsFrom"));

        let mut child_b_perms_rw = tokio::fs::metadata(&child_b_json)
            .await
            .unwrap()
            .permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        child_b_perms_rw.set_readonly(false);
        tokio::fs::set_permissions(&child_b_json, child_b_perms_rw)
            .await
            .unwrap();

        assert!(old_dir.exists());
        assert!(!versions_dir.join("SurvivalPack").exists());
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("1.20.1.json"))
                .await
                .unwrap(),
            orig_version_json
        );
        assert_eq!(
            tokio::fs::read_to_string(old_dir.join("dlml.json"))
                .await
                .unwrap(),
            orig_dlml
        );
        assert_eq!(
            tokio::fs::read_to_string(&tasks_path).await.unwrap(),
            orig_tasks
        );
        assert_eq!(
            tokio::fs::read_to_string(child_a_dir.join("ChildA.json"))
                .await
                .unwrap(),
            orig_child_a
        );
        assert_eq!(
            tokio::fs::read_to_string(&child_b_json).await.unwrap(),
            orig_child_b
        );
    }

    #[test]
    fn test_evaluate_prelaunch_warnings_cross_loader_and_sinytra() {
        use crate::core::mod_parser::ModMetadata;

        let fabric_mod = ModMetadata {
            mod_id: Some("sodium".to_string()),
            name: Some("Sodium".to_string()),
            version: Some("0.5.0".to_string()),
            has_icon: false,
            depends: vec!["fabric".to_string(), "fabricloader".to_string()],
            provides: vec![],
            detected_loader: Some("Fabric".to_string()),
            zh_name_embedded: None,
        };

        // Forge without Sinytra Connector: Fabric fallback metadata must not emit "missing: fabric"
        let warnings_no_connector = evaluate_prelaunch_warnings(std::slice::from_ref(&fabric_mod), "Forge");
        assert!(warnings_no_connector.is_empty());

        // Forge with Sinytra Connector, missing Fabric API
        let connector_mod = ModMetadata {
            mod_id: Some("connector".to_string()),
            name: Some("Sinytra Connector".to_string()),
            version: Some("1.0.0".to_string()),
            has_icon: false,
            depends: vec![],
            provides: vec![],
            detected_loader: Some("Forge".to_string()),
            zh_name_embedded: None,
        };
        let warnings_with_connector =
            evaluate_prelaunch_warnings(&[fabric_mod.clone(), connector_mod.clone()], "Forge");
        assert_eq!(warnings_with_connector.len(), 1);
        assert_eq!(warnings_with_connector[0].dependency_id, "fabric");
        assert_eq!(warnings_with_connector[0].required_by, "Sodium");

        // Forge with Sinytra Connector + Forgified Fabric API providing "fabric"
        let ffapi_mod = ModMetadata {
            mod_id: Some("fabric_api".to_string()),
            name: Some("Forgified Fabric API".to_string()),
            version: Some("0.92.0".to_string()),
            has_icon: false,
            depends: vec![],
            provides: vec!["fabric".to_string(), "fabric-api".to_string()],
            detected_loader: Some("Forge".to_string()),
            zh_name_embedded: None,
        };
        let warnings_satisfied =
            evaluate_prelaunch_warnings(&[fabric_mod, connector_mod, ffapi_mod], "Forge");
        assert!(warnings_satisfied.is_empty());
    }

    #[test]
    fn test_evaluate_prelaunch_warnings_vanilla_skips_checks() {
        use crate::core::mod_parser::ModMetadata;

        let forge_mod = ModMetadata {
            mod_id: Some("example".to_string()),
            name: Some("Example".to_string()),
            version: Some("1.0.0".to_string()),
            has_icon: false,
            depends: vec!["missing_lib".to_string()],
            provides: vec![],
            detected_loader: Some("Forge".to_string()),
            zh_name_embedded: None,
        };
        assert!(evaluate_prelaunch_warnings(&[forge_mod], "Vanilla").is_empty());
    }

    #[tokio::test]
    async fn test_prelaunch_check_in_base_respects_enable_prelaunch_check() {
        use std::io::Write;
        use tempfile::tempdir;
        use zip::write::SimpleFileOptions;

        let dir = tempdir().expect("tempdir");
        let base_dir = dir.path();
        let instance_id = "fabric_pack";
        let inst_dir = base_dir.join("versions").join(instance_id);
        let mods_dir = inst_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await.unwrap();

        tokio::fs::write(
            inst_dir.join(format!("{}.json", instance_id)),
            r#"{"id":"fabric_pack","inheritsFrom":"1.20.1"}"#,
        )
        .await
        .unwrap();
        tokio::fs::write(
            inst_dir.join("dlml.json"),
            r#"{"mcVersion":"1.20.1","loaderType":"Fabric","status":"ready"}"#,
        )
        .await
        .unwrap();

        let broken_mod_jar = mods_dir.join("broken-mod.jar");
        {
            let file = std::fs::File::create(&broken_mod_jar).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("fabric.mod.json", opts).unwrap();
            zip.write_all(
                br#"{
                    "schemaVersion": 1,
                    "id": "broken_mod",
                    "version": "1.0.0",
                    "name": "Broken Mod",
                    "depends": {
                        "missing_dep_lib": "*"
                    }
                }"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }

        // Default (missing enablePrelaunchCheck) runs check and detects warning
        let res_default = prelaunch_check_in_base(base_dir, instance_id)
            .await
            .unwrap();
        assert_eq!(res_default.mod_count, 1);
        assert_eq!(res_default.warnings.len(), 1);
        assert_eq!(res_default.warnings[0].dependency_id, "missing_dep_lib");

        // Disable prelaunch check -> skips scanning and returns no warnings
        crate::core::launcher::set_instance_prelaunch_check_at(&inst_dir, false)
            .await
            .unwrap();
        let res_disabled = prelaunch_check_in_base(base_dir, instance_id)
            .await
            .unwrap();
        assert_eq!(res_disabled.mod_count, 0);
        assert!(res_disabled.warnings.is_empty());

        // Re-enable -> detects warning again
        crate::core::launcher::set_instance_prelaunch_check_at(&inst_dir, true)
            .await
            .unwrap();
        let res_reenabled = prelaunch_check_in_base(base_dir, instance_id)
            .await
            .unwrap();
        assert_eq!(res_reenabled.mod_count, 1);
        assert_eq!(res_reenabled.warnings.len(), 1);
    }

    #[tokio::test]
    async fn test_resolve_mod_metadata_repairs_missing_icon_and_clears_stale_has_icon() {
        use std::io::Write;
        use tempfile::tempdir;
        use zip::write::SimpleFileOptions;

        let dir = tempdir().expect("tempdir");
        let jar_with_icon = dir.path().join("EuphoriaPatcher-1.10.5.jar");
        {
            let file = std::fs::File::create(&jar_with_icon).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("META-INF/neoforge.mods.toml", opts).unwrap();
            zip.write_all(
                br#"[[mods]]
modId="euphoria_patcher"
displayName="Euphoria Patcher"
version="1.10.5"
logoFile="icon.png"
"#,
            )
            .unwrap();
            zip.start_file("icon.png", opts).unwrap();
            zip.write_all(b"\x89PNG\r\n\x1a\nicon-data").unwrap();
            zip.finish().unwrap();
        }

        let parser = crate::core::mod_parser::ModParser::new(dir.path());
        let mut cache_entries = parser.load_all_cache();
        let key_with_icon = crate::core::mod_parser::build_mod_cache_key(
            "EuphoriaPatcher-1.10.5.jar",
            100,
            1,
            "NeoForge",
        );

        // Initial parse populates cache.db and writes euphoria_patcher.png
        let (meta1, url1) = resolve_mod_metadata(
            &jar_with_icon,
            &key_with_icon,
            &mut cache_entries,
            &parser,
            false,
            Some("NeoForge".to_string()),
        )
        .await;
        assert!(meta1.has_icon);
        let expected_icon_path = parser.get_icon_path("euphoria_patcher");
        assert_eq!(url1.as_deref(), Some(expected_icon_path.to_string_lossy().as_ref()));
        assert!(expected_icon_path.exists());

        // Simulate deleted icon PNG while cache.db still has has_icon = true
        tokio::fs::remove_file(&expected_icon_path).await.unwrap();
        assert!(!expected_icon_path.exists());

        // With skip_parsing = true, must return None rather than a 404 v4_...png fallback path
        let (meta_skip, url_skip) = resolve_mod_metadata(
            &jar_with_icon,
            &key_with_icon,
            &mut cache_entries,
            &parser,
            true,
            Some("NeoForge".to_string()),
        )
        .await;
        assert!(meta_skip.has_icon);
        assert_eq!(url_skip, None);

        // With skip_parsing = false, self-heals by re-extracting euphoria_patcher.png
        let (meta_repaired, url_repaired) = resolve_mod_metadata(
            &jar_with_icon,
            &key_with_icon,
            &mut cache_entries,
            &parser,
            false,
            Some("NeoForge".to_string()),
        )
        .await;
        assert!(meta_repaired.has_icon);
        assert_eq!(
            url_repaired.as_deref(),
            Some(expected_icon_path.to_string_lossy().as_ref())
        );
        assert!(expected_icon_path.exists());

        // Stale cache entry claiming has_icon = true for a JAR without an icon gets corrected
        let jar_without_icon = dir.path().join("NoIcon.jar");
        {
            let file = std::fs::File::create(&jar_without_icon).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("META-INF/mods.toml", opts).unwrap();
            zip.write_all(
                br#"[[mods]]
modId="no_icon_mod"
displayName="No Icon Mod"
version="1.0.0"
logoFile="missing.png"
"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let key_without_icon =
            crate::core::mod_parser::build_mod_cache_key("NoIcon.jar", 50, 1, "Forge");
        let stale_meta = crate::core::mod_parser::ModMetadata {
            mod_id: Some("no_icon_mod".to_string()),
            name: Some("No Icon Mod".to_string()),
            version: Some("1.0.0".to_string()),
            has_icon: true,
            ..Default::default()
        };
        parser.set_cache_entry(&key_without_icon, &stale_meta);
        cache_entries.insert(key_without_icon.clone(), stale_meta);

        let (corrected_meta, corrected_url) = resolve_mod_metadata(
            &jar_without_icon,
            &key_without_icon,
            &mut cache_entries,
            &parser,
            false,
            Some("Forge".to_string()),
        )
        .await;
        assert!(!corrected_meta.has_icon);
        assert_eq!(corrected_url, None);
        let reloaded = parser.load_all_cache();
        assert_eq!(reloaded.get(&key_without_icon).map(|m| m.has_icon), Some(false));

        // When a repair parse cannot open/decode the archive, preserve the existing cached entry
        let key_preserved =
            crate::core::mod_parser::build_mod_cache_key("BrokenRepair.jar", 77, 1, "NeoForge");
        let cached_rich = crate::core::mod_parser::ModMetadata {
            mod_id: Some("preserved_mod".to_string()),
            name: Some("Preserved Mod".to_string()),
            version: Some("2.1.0".to_string()),
            has_icon: true,
            depends: vec!["some_dep".to_string()],
            provides: vec!["sub_mod".to_string()],
            detected_loader: Some("NeoForge".to_string()),
            zh_name_embedded: Some("保留模组".to_string()),
        };
        parser.set_cache_entry(&key_preserved, &cached_rich);
        cache_entries.insert(key_preserved.clone(), cached_rich.clone());

        let corrupt_jar = dir.path().join("BrokenRepair.jar");
        tokio::fs::write(&corrupt_jar, b"not-a-zip-archive")
            .await
            .unwrap();

        let (preserved_meta, preserved_url) = resolve_mod_metadata(
            &corrupt_jar,
            &key_preserved,
            &mut cache_entries,
            &parser,
            false,
            Some("NeoForge".to_string()),
        )
        .await;
        assert_eq!(preserved_meta.mod_id.as_deref(), Some("preserved_mod"));
        assert_eq!(preserved_meta.name.as_deref(), Some("Preserved Mod"));
        assert_eq!(preserved_meta.version.as_deref(), Some("2.1.0"));
        assert_eq!(preserved_meta.depends, vec!["some_dep".to_string()]);
        assert!(preserved_meta.has_icon);
        assert_eq!(preserved_url, None);

        let reloaded_after_failure = parser.load_all_cache();
        let db_entry = reloaded_after_failure.get(&key_preserved).unwrap();
        assert_eq!(db_entry.mod_id.as_deref(), Some("preserved_mod"));
        assert_eq!(db_entry.name.as_deref(), Some("Preserved Mod"));
        assert!(db_entry.has_icon);
    }

    #[tokio::test]
    async fn test_keep_both_retains_all_asset_records_and_files_in_manifest() {
        use std::io::Write;
        use tempfile::tempdir;
        use zip::write::SimpleFileOptions;

        let dir = tempdir().unwrap();
        let base_dir = dir.path();
        let inst_id = "inst-keep-both";
        let inst_dir = base_dir.join("versions").join(inst_id);
        let mods_dir = inst_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await.unwrap();
        tokio::fs::write(
            inst_dir.join(format!("{}.json", inst_id)),
            format!(r#"{{"id":"{}","inheritsFrom":"1.20.1"}}"#, inst_id),
        )
        .await
        .unwrap();
        tokio::fs::write(
            inst_dir.join("dlml.json"),
            r#"{"mcVersion":"1.20.1","loaderType":"Fabric"}"#,
        )
        .await
        .unwrap();

        let write_jar = |path: &std::path::Path, mod_id: &str, version: &str| {
            let file = std::fs::File::create(path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("fabric.mod.json", opts).unwrap();
            let payload = format!(
                r#"{{"schemaVersion":1,"id":"{}","name":"Litematica","version":"{}"}}"#,
                mod_id, version
            );
            zip.write_all(payload.as_bytes()).unwrap();
            zip.finish().unwrap();
        };

        // Pre-existing disabled file tracked in assets.json with localization metadata
        let old_filename = "litematica-fabric-1.20.1-0.15.3.jar";
        write_jar(
            &mods_dir.join(format!("{}.disable", old_filename)),
            "litematica",
            "0.15.3",
        );

        let mut initial_manifest = crate::models::instance::AssetManifest::default();
        initial_manifest.assets.insert(
            format!("mods/{}", old_filename),
            crate::models::instance::AssetRecord {
                category: crate::models::instance::AssetCategory::Mod,
                source_type: crate::models::instance::AssetSourceType::Modrinth,
                project_id: Some("bEpr0Arc".to_string()),
                version_id: None,
                download_url: Some("https://cdn.modrinth.com/old.jar".to_string()),
                hash_sha1: None,
                hash_sha512: None,
                size: None,
                enabled: false,
                managed_by_modpack: false,
                original_filename: Some(old_filename.to_string()),
                original_rel_path: None,
                display_name_zh: Some("投影".to_string()),
            },
        );
        tokio::fs::write(
            inst_dir.join("assets.json"),
            serde_json::to_string_pretty(&initial_manifest).unwrap(),
        )
        .await
        .unwrap();

        let db_path = dir.path().join("translations.db");
        let _db = crate::core::translation::TranslationDb::open_at(db_path.clone()).unwrap();

        // Install a newer version with keep_both = true
        let staging_new = mods_dir.join(".dl_mod_keepboth.tmp");
        write_jar(&staging_new, "litematica", "0.15.4");
        let new_opts = InstallModOptions {
            source: "modrinth".to_string(),
            project_id: "bEpr0Arc".to_string(),
            mod_name: Some("Litematica".to_string()),
            instance_id: Some(inst_id.to_string()),
            target_dir: None,
            download_url: "https://cdn.modrinth.com/new.jar".to_string(),
            file_id: "file-new".to_string(),
            dependencies: None,
            keep_both: Some(true),
            fail_on_duplicate: Some(false),
            slug: Some("litematica".to_string()),
            original_filename: Some("litematica-fabric-1.20.1-0.15.4.jar".to_string()),
            version_number: Some("0.15.4".to_string()),
        };

        let installed_new = commit_staged_mod_in_base(
            base_dir,
            Some(db_path.clone()),
            inst_id,
            &staging_new,
            &new_opts,
            None,
        )
        .await
        .unwrap();

        assert!(mods_dir.join(format!("{}.disable", old_filename)).exists());
        assert!(mods_dir.join(&installed_new).exists());

        let manifest_after_keep: crate::models::instance::AssetManifest = serde_json::from_str(
            &tokio::fs::read_to_string(inst_dir.join("assets.json"))
                .await
                .unwrap(),
        )
        .unwrap();

        let old_rec = manifest_after_keep
            .assets
            .get(&format!("mods/{}", old_filename))
            .expect("old mod record MUST be retained in assets.json on Keep Both");
        assert_eq!(old_rec.project_id.as_deref(), Some("bEpr0Arc"));
        assert_eq!(
            old_rec.source_type,
            crate::models::instance::AssetSourceType::Modrinth
        );
        assert_eq!(old_rec.original_filename.as_deref(), Some(old_filename));
        assert_eq!(old_rec.display_name_zh.as_deref(), Some("投影"));
        assert!(!old_rec.enabled);

        let new_rec = manifest_after_keep
            .assets
            .get(&format!("mods/{}", installed_new))
            .expect("new mod record MUST also be saved in assets.json on Keep Both");
        assert_eq!(new_rec.project_id.as_deref(), Some("bEpr0Arc"));
        assert_eq!(
            new_rec.source_type,
            crate::models::instance::AssetSourceType::Modrinth
        );
        assert!(new_rec.enabled);

        // Replacing later (keep_both = false) removes all earlier tracked files for the same project
        let staging_replace = mods_dir.join(".dl_mod_replace.tmp");
        write_jar(&staging_replace, "litematica", "0.15.5");
        let replace_opts = InstallModOptions {
            keep_both: Some(false),
            original_filename: Some("litematica-fabric-1.20.1-0.15.5.jar".to_string()),
            version_number: Some("0.15.5".to_string()),
            download_url: "https://cdn.modrinth.com/v0155.jar".to_string(),
            file_id: "file-v0155".to_string(),
            ..new_opts
        };

        let installed_final = commit_staged_mod_in_base(
            base_dir,
            Some(db_path),
            inst_id,
            &staging_replace,
            &replace_opts,
            None,
        )
        .await
        .unwrap();

        assert!(!mods_dir.join(format!("{}.disable", old_filename)).exists());
        assert!(!mods_dir.join(&installed_new).exists());
        assert!(mods_dir.join(&installed_final).exists());

        let manifest_after_replace: crate::models::instance::AssetManifest = serde_json::from_str(
            &tokio::fs::read_to_string(inst_dir.join("assets.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(manifest_after_replace.assets.len(), 1);
        assert!(manifest_after_replace
            .assets
            .contains_key(&format!("mods/{}", installed_final)));
    }

    #[tokio::test]
    async fn test_concurrent_commit_staged_mod_blocks_second_duplicate_and_cleans_staging() {
        use std::io::Write;
        use tempfile::tempdir;
        use zip::write::SimpleFileOptions;

        let dir = tempdir().unwrap();
        let base_dir = dir.path();
        let inst_id = "inst-concurrent-check";
        let inst_dir = base_dir.join("versions").join(inst_id);
        let mods_dir = inst_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await.unwrap();
        tokio::fs::write(
            inst_dir.join(format!("{}.json", inst_id)),
            format!(r#"{{"id":"{}","inheritsFrom":"1.20.1"}}"#, inst_id),
        )
        .await
        .unwrap();
        tokio::fs::write(
            inst_dir.join("dlml.json"),
            r#"{"mcVersion":"1.20.1","loaderType":"Fabric"}"#,
        )
        .await
        .unwrap();

        let db_path = dir.path().join("translations.db");
        let _db = crate::core::translation::TranslationDb::open_at(db_path.clone()).unwrap();

        let write_litematica = |path: &std::path::Path, version: &str| {
            let file = std::fs::File::create(path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zip.start_file("fabric.mod.json", opts).unwrap();
            let payload = format!(
                r#"{{"schemaVersion":1,"id":"litematica","name":"Litematica","version":"{}"}}"#,
                version
            );
            zip.write_all(payload.as_bytes()).unwrap();
            zip.finish().unwrap();
        };

        let staging_mr = mods_dir.join(".dl_mod_mr.tmp");
        let staging_cf = mods_dir.join(".dl_mod_cf.tmp");
        write_litematica(&staging_mr, "0.15.4");
        write_litematica(&staging_cf, "0.15.4");

        let opts_mr = InstallModOptions {
            source: "modrinth".to_string(),
            project_id: "bEpr0Arc".to_string(),
            mod_name: Some("Litematica".to_string()),
            instance_id: Some(inst_id.to_string()),
            target_dir: None,
            download_url: "https://cdn.modrinth.com/litematica.jar".to_string(),
            file_id: "mr-1".to_string(),
            dependencies: None,
            keep_both: Some(false),
            fail_on_duplicate: Some(true),
            slug: Some("litematica".to_string()),
            original_filename: Some("litematica-fabric-1.20.1-0.15.4.jar".to_string()),
            version_number: Some("0.15.4".to_string()),
        };

        let opts_cf = InstallModOptions {
            source: "curseforge".to_string(),
            project_id: "308892".to_string(),
            mod_name: Some("Litematica".to_string()),
            instance_id: Some(inst_id.to_string()),
            target_dir: None,
            download_url: "https://mediafilez.forgecdn.net/litematica.jar".to_string(),
            file_id: "cf-1".to_string(),
            dependencies: None,
            keep_both: Some(false),
            fail_on_duplicate: Some(true),
            slug: Some("litematica".to_string()),
            original_filename: Some("litematica-cf-0.15.4.jar".to_string()),
            version_number: Some("0.15.4".to_string()),
        };

        let (res_a, res_b) = tokio::join!(
            commit_staged_mod_in_base(
                base_dir,
                Some(db_path.clone()),
                inst_id,
                &staging_mr,
                &opts_mr,
                None,
            ),
            commit_staged_mod_in_base(
                base_dir,
                Some(db_path),
                inst_id,
                &staging_cf,
                &opts_cf,
                None,
            ),
        );

        let outcomes = [&res_a, &res_b];
        assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(outcomes.iter().filter(|r| r.is_err()).count(), 1);

        let err_msg = outcomes.iter().find_map(|r| r.as_ref().err()).unwrap();
        assert!(err_msg.contains("Duplicate mod detected before install commit"));

        // Both staging files must be gone (one moved, one removed on failure)
        assert!(!staging_mr.exists());
        assert!(!staging_cf.exists());

        // Exactly one JAR remains on disk and one record in assets.json
        let jar_count = std::fs::read_dir(&mods_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".jar"))
            .count();
        assert_eq!(jar_count, 1);

        let manifest: crate::models::instance::AssetManifest = serde_json::from_str(
            &tokio::fs::read_to_string(inst_dir.join("assets.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.assets.len(), 1);
    }
}

async fn download_mod_file_task(
    ctx: &crate::core::task::TaskContext,
    client: &reqwest::Client,
    url: &str,
    target_path: &std::path::Path,
) -> Result<(), String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    // Validate URL scheme and host (under e2e feature, allow loopback-only Modrinth CDN redirect)
    #[cfg(feature = "e2e")]
    let (parsed_url, rewritten_loopback_origin) = match rewrite_e2e_modrinth_cdn_url(url) {
        Some(rewritten) => {
            let origin = rewritten.origin();
            (rewritten, Some(origin))
        }
        None => {
            let parsed = reqwest::Url::parse(url)
                .map_err(|e| format!("Invalid download URL: {}", e))?;
            validate_preset_download_url(&parsed)?;
            (parsed, None)
        }
    };
    #[cfg(not(feature = "e2e"))]
    let parsed_url = {
        let parsed =
            reqwest::Url::parse(url).map_err(|e| format!("Invalid download URL: {}", e))?;
        validate_preset_download_url(&parsed)?;
        parsed
    };

    let mut response = client
        .get(parsed_url)
        .send()
        .await
        .map_err(|e| format!("Failed to download file: {}", e))?;

    // Validate URL after any redirects (never bypass validation for non-loopback or cross-origin targets)
    #[cfg(feature = "e2e")]
    {
        let allowed_loopback = rewritten_loopback_origin.as_ref().is_some_and(|expected| {
            is_e2e_loopback_url(response.url()) && response.url().origin() == *expected
        });
        if !allowed_loopback {
            validate_preset_download_url(response.url())?;
        }
    }
    #[cfg(not(feature = "e2e"))]
    validate_preset_download_url(response.url())?;

    if !response.status().is_success() {
        return Err(format!(
            "Download failed with status: {}",
            response.status()
        ));
    }

    let content_length = response.content_length().unwrap_or(0);
    ctx.update_progress(0, content_length, "Starting download...")
        .await;

    let target_dir = target_path.parent().ok_or_else(|| "Invalid target path parent".to_string())?;
    tokio::fs::create_dir_all(target_dir).await.map_err(|e| e.to_string())?;

    let file_stem = target_path.file_name().unwrap_or_default().to_string_lossy();
    let temp_path = target_dir.join(format!(".{}_{}.tmp", file_stem, uuid::Uuid::new_v4().simple()));

    let mut file = match tokio::fs::File::create(&temp_path).await {
        Ok(f) => f,
        Err(e) => return Err(format!("Failed to create temporary download file: {}", e)),
    };

    let mut downloaded = 0;
    let write_res: Result<(), String> = async {
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("Chunk error: {}", e))?
        {
            if ctx.is_cancelled() {
                return Err("Cancelled".to_string());
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("Write error: {}", e))?;

            downloaded += chunk.len() as u64;
            ctx.update_progress(downloaded, content_length, "Downloading...")
                .await;
        }

        file.flush()
            .await
            .map_err(|e| format!("Flush error: {}", e))?;

        drop(file);
        Ok(())
    }.await;

    if let Err(e) = write_res {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(e);
    }

    if content_length > 0 && downloaded != content_length {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(format!("Download incomplete: expected {} bytes, got {}", content_length, downloaded));
    }

    if target_path.is_dir() {
        let _ = tokio::fs::remove_dir_all(target_path).await;
    } else if target_path.exists() {
        let _ = tokio::fs::remove_file(target_path).await;
    }

    if let Err(e) = tokio::fs::rename(&temp_path, target_path).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(format!("Failed to finalize download file: {}", e));
    }

    let final_len = if content_length == 0 {
        100
    } else {
        content_length
    };
    ctx.update_progress(final_len, final_len, "Download completed")
        .await;
    Ok(())
}

pub struct InstallPresetTask {
    pub options: InstallPresetOptions,
    pub app: tauri::AppHandle,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallPresetOptions {
    pub preset_name: String,
    pub asset_type: String,
    pub instance_id: String,
    pub mods: Vec<crate::core::manager::ResolvedPresetMod>,
}

#[async_trait::async_trait]
impl crate::core::task::ExecutableTask for InstallPresetTask {
    async fn execute(
        &self,
        ctx: crate::core::task::TaskContext,
    ) -> Result<(), crate::core::task::TaskError> {
        let options = &self.options;
        if !crate::core::fs_utils::is_safe_single_name(&options.instance_id) {
            return Err(crate::core::task::TaskError::ExecutionError("Invalid instance ID".to_string()));
        }

        let mut sub_tasks = Vec::new();
        for m in &options.mods {
            let name = if !m.project_name.is_empty() { m.project_name.clone() } else { m.project_id.clone() };
            sub_tasks.push(crate::core::task::state::SubTaskState {
                key: m.project_id.clone(),
                name,
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 10,
            });
        }
        ctx.init_sub_tasks(sub_tasks).await;

        use futures::StreamExt;
        
        let mods = options.mods.clone();
        let instance_id = options.instance_id.clone();
        let asset_type = options.asset_type.clone();
        let app = self.app.clone();

        let results = futures::stream::iter(mods)
            .map(|m| {
                let app = app.clone();
                let ctx = ctx.with_sub_task(&m.project_id);
                let instance_id = instance_id.clone();
                let asset_type = asset_type.clone();
                async move {
                    ctx.update_progress(0, 100, "Starting download...").await;

                    if ctx.is_cancelled() {
                        return Err(crate::core::task::TaskError::ExecutionError("Cancelled".to_string()));
                    }

                    match asset_type.as_str() {
                        "shaderpacks" | "resourcepacks" => {
                            let folder_name = if asset_type == "shaderpacks" { "shaderpacks" } else { "resourcepacks" };
                            let category = if asset_type == "shaderpacks" {
                                crate::models::instance::AssetCategory::ShaderPack
                            } else {
                                crate::models::instance::AssetCategory::ResourcePack
                            };
                            let base_dir = crate::core::mojang::get_minecraft_base();
                            let target_dir = base_dir.join("versions").join(&instance_id).join(folder_name);
                            if !target_dir.exists() {
                                tokio::fs::create_dir_all(&target_dir).await.map_err(|e| crate::core::task::TaskError::ExecutionError(e.to_string()))?;
                            }
                            let raw_filename = if !m.filename.is_empty() {
                                m.filename.clone()
                            } else {
                                extract_filename_from_url(&m.download_url, &m.project_id)
                            };
                            let raw_leaf = std::path::Path::new(&raw_filename)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("");
                            if raw_leaf.is_empty() || !crate::core::fs_utils::is_safe_single_name(raw_leaf) {
                                return Err(crate::core::task::TaskError::ExecutionError(format!("Invalid filename '{}'", raw_filename)));
                            }
                            let resolved = crate::core::resource_rename_ops::resolve_download_target(
                                crate::core::resource_rename_ops::DownloadTargetInput {
                                    target_dir: target_dir.clone(),
                                    category: category.clone(),
                                    raw_original_filename: raw_leaf.to_string(),
                                    source: Some(m.source.clone()),
                                    project_id: Some(m.project_id.clone()),
                                    slug: None,
                                    mod_id: None,
                                    en_name: Some(m.project_name.clone()),
                                    version_number: None,
                                    mc_version: None,
                                    loader: None,
                                    zh_name_override: None,
                                    existing_paths_to_ignore: vec![raw_leaf.to_string()],
                                },
                            )
                            .await;
                            let clean_filename = resolved.final_filename.as_str();
                            if !crate::core::fs_utils::is_safe_single_name(clean_filename) {
                                return Err(crate::core::task::TaskError::ExecutionError(format!("Unsafe resolved preset filename: {}", clean_filename)));
                            }
                            let target_path = target_dir.join(clean_filename);
                            if !target_path.starts_with(&target_dir) {
                                return Err(crate::core::task::TaskError::ExecutionError("Target path escapes asset directory".to_string()));
                            }

                            if let Ok(meta) = tokio::fs::symlink_metadata(&target_path).await {
                                if meta.file_type().is_symlink() {
                                    return Err(crate::core::task::TaskError::ExecutionError(format!("Destination '{}' is a symlink and cannot be overwritten", clean_filename)));
                                }
                            }

                            let path_lock = get_path_lock(&target_path);
                            let _path_guard = path_lock.lock().await;

                            let parsed_download_url = reqwest::Url::parse(&m.download_url)
                                .map_err(|e| crate::core::task::TaskError::ExecutionError(format!("Invalid download URL: {}", e)))?;
                            validate_preset_download_url(&parsed_download_url)
                                .map_err(crate::core::task::TaskError::ExecutionError)?;

                            let mut matches_existing = false;
                            if target_path.exists() {
                                let rel_key = format!("{}/{}", folder_name, clean_filename);
                                let manifest_record = {
                                    let _manifest_guard = MANIFEST_LOCK.lock().await;
                                    let manifest_path = base_dir.join("versions").join(&instance_id).join("assets.json");
                                    if manifest_path.exists() {
                                        tokio::fs::read_to_string(&manifest_path)
                                            .await
                                            .ok()
                                            .and_then(|content| serde_json::from_str::<crate::models::instance::AssetManifest>(&content).ok())
                                            .and_then(|manifest| manifest.assets.get(&rel_key).cloned())
                                    } else {
                                        None
                                    }
                                };

                                let (project_matches, record_size, record_hash) = if let Some(ref record) = manifest_record {
                                    let p_match = record.project_id.as_deref() == Some(&m.project_id);
                                    let u_match = record.download_url.as_deref() == Some(&m.download_url);
                                    let v_match = !m.file_id.is_empty() && record.version_id.as_deref() == Some(&m.file_id);
                                    (p_match && (u_match || v_match), record.size, record.hash_sha1.clone())
                                } else {
                                    (false, None, None)
                                };

                                let has_verification_criterion = m.file_size.is_some() || record_size.is_some() || m.hash.is_some() || record_hash.is_some();

                                if has_verification_criterion {
                                    let mut verified = manifest_record.is_none() || project_matches;

                                    if verified {
                                        let expected_size = m.file_size.or(record_size);
                                        if let Some(expected_size) = expected_size {
                                            if let Ok(meta) = tokio::fs::metadata(&target_path).await {
                                                if meta.len() != expected_size {
                                                    verified = false;
                                                }
                                            } else {
                                                verified = false;
                                            }
                                        }
                                    }

                                    if verified {
                                        let expected_hash = m.hash.as_ref().or(record_hash.as_ref());
                                        if let Some(expected_hash) = expected_hash {
                                            let p = target_path.clone();
                                            match tokio::task::spawn_blocking(move || crate::downloader::download::compute_sha1_sync(&p)).await {
                                                Ok(Ok(actual_hash)) => {
                                                    if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                                                        verified = false;
                                                    }
                                                }
                                                _ => {
                                                    verified = false;
                                                }
                                            }
                                        }
                                    }

                                    matches_existing = verified;
                                }
                            }

                            if !matches_existing {
                                download_mod_file_task(&ctx, &PRESET_DOWNLOAD_HTTP_CLIENT, &m.download_url, &target_path)
                                    .await
                                    .map_err(crate::core::task::TaskError::ExecutionError)?;
                            } else {
                                ctx.update_progress(100, 100, "File already exists and matches").await;
                            }

                            register_manual_asset_with_naming(
                                &instance_id,
                                &format!("{}/{}", folder_name, clean_filename),
                                category,
                                &m.source,
                                &m.project_id,
                                if m.file_id.is_empty() { None } else { Some(&m.file_id) },
                                &m.download_url,
                                Some(resolved.original_filename),
                                resolved.display_name_zh,
                            ).await.map_err(crate::core::task::TaskError::ExecutionError)?;
                        }
                        _ => {
                            let parsed_download_url = reqwest::Url::parse(&m.download_url)
                                .map_err(|e| crate::core::task::TaskError::ExecutionError(format!("Invalid download URL: {}", e)))?;
                            validate_preset_download_url(&parsed_download_url)
                                .map_err(crate::core::task::TaskError::ExecutionError)?;

                            let result = install_mod_to_instance(
                                app,
                                InstallModOptions {
                                    source: m.source.clone(),
                                    project_id: m.project_id.clone(),
                                    mod_name: Some(m.project_name.clone()),
                                    instance_id: Some(instance_id),
                                    target_dir: None,
                                    download_url: m.download_url.clone(),
                                    file_id: m.file_id.clone(),
                                    dependencies: m.dependencies.clone(),
                                    keep_both: Some(false),
                                    fail_on_duplicate: None,
                                    slug: None,
                                    original_filename: None,
                                    version_number: None,
                                },
                                Some(ctx.clone()),
                            ).await;

                            if let Err(e) = result {
                                tracing::error!("Failed to install preset mod {}: {}", m.project_id, e);
                                return Err(crate::core::task::TaskError::ExecutionError(format!("Failed to install {}: {}", m.project_id, e)));
                            }
                        }
                    }

                    ctx.update_progress(100, 100, "Completed").await;
                    Ok(())
                }
            })
            .buffered(1) // Execute sequentially to prevent instance config race conditions
            .collect::<Vec<Result<(), crate::core::task::TaskError>>>()
            .await;

        for res in results {
            res?;
        }

        Ok(())
    }
}

pub struct InstallModTask {
    pub options: InstallModOptions,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallModOptions {
    pub source: String,
    pub project_id: String,
    pub mod_name: Option<String>,
    pub instance_id: Option<String>,
    pub target_dir: Option<String>,
    pub download_url: String,
    pub file_id: String,
    pub dependencies: Option<Vec<crate::core::modrinth::UnifiedDependency>>,
    pub keep_both: Option<bool>,
    #[serde(default)]
    pub fail_on_duplicate: Option<bool>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub original_filename: Option<String>,
    #[serde(default)]
    pub version_number: Option<String>,
}

pub struct DownloadDependencyContext<'a> {
    pub dep: &'a crate::core::modrinth::UnifiedDependency,
    pub dep_ctx: &'a crate::core::task::TaskContext,
    pub client: &'a reqwest::Client,
    pub target_dir_path: &'a std::path::Path,
    pub version_id_opt: &'a Option<String>,
    pub mc_version: &'a str,
    pub loader: &'a str,
}

impl InstallModTask {
    fn get_required_dependencies(&self) -> Vec<crate::core::modrinth::UnifiedDependency> {
        self.options.dependencies.clone().unwrap_or_default().into_iter().filter(|d| d.required).collect()
    }

    fn prepare_sub_tasks(&self) -> Vec<crate::core::task::state::SubTaskState> {
        let options = &self.options;
        let mut sub_tasks = vec![crate::core::task::state::SubTaskState {
            key: "main".to_string(),
            name: format!("{} (Main)", options.mod_name.clone().unwrap_or_else(|| options.project_id.clone())),
            status: crate::core::task::state::SubTaskStatus::Pending,
            current: 0,
            total: 100,
            weight: 50,
        }];

        let req_deps = self.get_required_dependencies();
        let dep_weight = if req_deps.is_empty() { 0 } else { 50 / req_deps.len() as u32 };

        for dep in req_deps {
            sub_tasks.push(crate::core::task::state::SubTaskState {
                key: dep.project_id.clone(),
                name: format!("Dependency: {}", dep.name.clone().unwrap_or_else(|| dep.project_id.clone())),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: dep_weight,
            });
        }
        sub_tasks
    }

    async fn get_target_dir(&self) -> Result<(std::path::PathBuf, Option<String>), crate::core::task::TaskError> {
        if let Some(vid) = &self.options.instance_id {
            let base_dir = crate::core::mojang::get_minecraft_base();
            let mods_dir = base_dir.join("versions").join(vid).join("mods");
            if !mods_dir.exists() { tokio::fs::create_dir_all(&mods_dir).await.ok(); }
            Ok((mods_dir, Some(vid.clone())))
        } else if let Some(td) = &self.options.target_dir {
            let p = std::path::PathBuf::from(td);
            if !p.exists() { tokio::fs::create_dir_all(&p).await.ok(); }
            Ok((p, None))
        } else {
            Err(crate::core::task::TaskError::ExecutionError("No target directory or instance specified".to_string()))
        }
    }

    async fn download_main_mod(
        &self,
        main_ctx: &crate::core::task::TaskContext,
        client: &reqwest::Client,
        target_dir_path: &std::path::Path,
        version_id_opt: &Option<String>,
    ) -> Result<(), crate::core::task::TaskError> {
        let options = &self.options;
        if let Some(vid) = version_id_opt {
            let staging_path = target_dir_path.join(format!(
                ".dl_mod_{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));
            if let Err(e) = download_mod_file_task(main_ctx, client, &options.download_url, &staging_path).await {
                let _ = tokio::fs::remove_file(&staging_path).await;
                return Err(crate::core::task::TaskError::ExecutionError(e));
            }
            commit_staged_mod_in_base(
                get_minecraft_base(),
                None,
                vid,
                &staging_path,
                options,
                Some(&main_ctx.app_handle),
            )
            .await
            .map_err(crate::core::task::TaskError::ExecutionError)?;
            return Ok(());
        }

        let raw_filename = options
            .original_filename
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| extract_filename_from_url(&options.download_url, &options.project_id));
        let resolved = crate::core::resource_rename_ops::resolve_download_target(
            crate::core::resource_rename_ops::DownloadTargetInput {
                target_dir: target_dir_path.to_path_buf(),
                category: crate::models::instance::AssetCategory::Mod,
                raw_original_filename: raw_filename,
                source: Some(options.source.clone()),
                project_id: Some(options.project_id.clone()),
                slug: options.slug.clone(),
                mod_id: None,
                en_name: options.mod_name.clone(),
                version_number: options.version_number.clone(),
                mc_version: None,
                loader: None,
                zh_name_override: None,
                existing_paths_to_ignore: Vec::new(),
            },
        )
        .await;

        let filename = resolved.final_filename;
        if !crate::core::fs_utils::is_safe_single_name(&filename) {
            return Err(crate::core::task::TaskError::ExecutionError(format!(
                "Unsafe resolved mod filename rejected: {}",
                filename
            )));
        }
        let target_path = target_dir_path.join(&filename);
        if !target_path.starts_with(target_dir_path) {
            return Err(crate::core::task::TaskError::ExecutionError(
                "Target path escapes mods directory".to_string(),
            ));
        }

        if !target_path.exists() {
            download_mod_file_task(main_ctx, client, &options.download_url, &target_path)
                .await
                .map_err(crate::core::task::TaskError::ExecutionError)?;
        } else {
            main_ctx.update_progress(100, 100, "File already exists").await;
        }
        Ok(())
    }

    async fn download_dependencies(
        &self,
        ctx: &crate::core::task::TaskContext,
        client: &reqwest::Client,
        target_dir_path: &std::path::Path,
        version_id_opt: &Option<String>,
    ) -> Result<(), crate::core::task::TaskError> {
        let req_deps = self.get_required_dependencies();
        if req_deps.is_empty() { return Ok(()); }

        let (mc_version, loader) = if let Some(vid) = version_id_opt {
            if let Ok(item) = get_instance_details(vid.clone()).await {
                (item.mc_version, item.loader_type)
            } else { ("".to_string(), "".to_string()) }
        } else { ("".to_string(), "".to_string()) };

        for dep in req_deps {
            if ctx.is_cancelled() { return Err(crate::core::task::TaskError::ExecutionError("Cancelled".to_string())); }
            let dep_ctx = ctx.with_sub_task(&dep.project_id);
            dep_ctx.update_progress(0, 100, "Resolving dependency...").await;

            let ctx_info = DownloadDependencyContext {
                dep: &dep,
                dep_ctx: &dep_ctx,
                client,
                target_dir_path,
                version_id_opt,
                mc_version: &mc_version,
                loader: &loader,
            };
            let result = self.download_single_dependency(ctx_info).await;
            if let Err(e) = result { tracing::warn!("Failed to resolve dependency {}: {:?}", dep.project_id, e); }
        }
        Ok(())
    }

    async fn download_single_dependency(
        &self,
        ctx: DownloadDependencyContext<'_>,
    ) -> Result<(), crate::core::task::TaskError> {
        let dep_key = format!("{}_{}", self.options.source, ctx.dep.project_id);
        let has_instance = ctx.version_id_opt.is_some();

        let (url, raw_fname) = if self.options.source == "modrinth" {
            self.resolve_modrinth_dep(ctx.dep, ctx.client, has_instance, ctx.mc_version, ctx.loader).await?
        } else if self.options.source == "curseforge" {
            self.resolve_curseforge_dep(ctx.dep, ctx.client, has_instance, ctx.mc_version, ctx.loader).await?
        } else {
            return Err(crate::core::task::TaskError::ExecutionError("Unknown source".to_string()));
        };
        if !crate::core::fs_utils::is_safe_single_name(&raw_fname) {
            return Err(crate::core::task::TaskError::ExecutionError(format!(
                "Unsafe dependency filename rejected: {}",
                raw_fname
            )));
        }

        if let Some(v_id) = ctx.version_id_opt {
            let dep_staging = ctx.target_dir_path.join(format!(
                ".dl_dep_{}.tmp",
                uuid::Uuid::new_v4().simple()
            ));
            if let Err(e) = download_mod_file_task(ctx.dep_ctx, ctx.client, &url, &dep_staging).await {
                let _ = tokio::fs::remove_file(&dep_staging).await;
                return Err(crate::core::task::TaskError::ExecutionError(e));
            }

            let instance_lock = get_instance_mod_install_lock(v_id).await;
            let _instance_guard = instance_lock.lock().await;
            let mut installed_map = load_installed_mods_json(v_id).await;
            let ignore_old: Vec<String> = installed_map
                .get(&dep_key)
                .map(|entries| entries.iter().map(|e| e.filename.clone()).collect())
                .unwrap_or_default();
            let resolved = crate::core::resource_rename_ops::resolve_download_target(
                crate::core::resource_rename_ops::DownloadTargetInput {
                    target_dir: ctx.target_dir_path.to_path_buf(),
                    category: crate::models::instance::AssetCategory::Mod,
                    raw_original_filename: raw_fname,
                    source: Some(self.options.source.clone()),
                    project_id: Some(ctx.dep.project_id.clone()),
                    slug: None,
                    mod_id: None,
                    en_name: ctx.dep.name.clone(),
                    version_number: None,
                    mc_version: if ctx.mc_version.is_empty() { None } else { Some(ctx.mc_version.to_string()) },
                    loader: if ctx.loader.is_empty() { None } else { Some(ctx.loader.to_string()) },
                    zh_name_override: None,
                    existing_paths_to_ignore: ignore_old,
                },
            )
            .await;
            let fname = resolved.final_filename;
            if !crate::core::fs_utils::is_safe_single_name(&fname) {
                let _ = tokio::fs::remove_file(&dep_staging).await;
                return Err(crate::core::task::TaskError::ExecutionError(format!(
                    "Unsafe resolved dependency filename rejected: {}",
                    fname
                )));
            }
            let dep_path = ctx.target_dir_path.join(&fname);
            if !dep_path.starts_with(ctx.target_dir_path) {
                let _ = tokio::fs::remove_file(&dep_staging).await;
                return Err(crate::core::task::TaskError::ExecutionError(
                    "Target path escapes mods directory".to_string(),
                ));
            }
            if let Err(e) = crate::core::fs_utils::atomic_move(&dep_staging, &dep_path, true).await {
                let _ = tokio::fs::remove_file(&dep_staging).await;
                return Err(crate::core::task::TaskError::ExecutionError(format!(
                    "Failed to commit dependency file: {}",
                    e
                )));
            }

            if let Some(old_entries) = installed_map.get(&dep_key) {
                let mut removed_any = false;
                for old_entry in old_entries {
                    if old_entry.filename != fname {
                        if tokio::fs::remove_file(ctx.target_dir_path.join(&old_entry.filename))
                            .await
                            .is_ok()
                        {
                            removed_any = true;
                        }
                        if tokio::fs::remove_file(
                            ctx.target_dir_path.join(format!("{}.disable", old_entry.filename)),
                        )
                        .await
                        .is_ok()
                        {
                            removed_any = true;
                        }
                    }
                }
                if removed_any {
                    crate::core::cache::trigger_auto_gc(ctx.dep_ctx.app_handle.clone());
                }
            }

            upsert_installed_mod_entry(
                &mut installed_map,
                dep_key,
                fname.clone(),
                Some(url.to_string()),
                false,
            );
            save_installed_mods_json(v_id, &installed_map).await;
            set_asset_naming_metadata(
                v_id,
                &format!("mods/{}", fname),
                Some(resolved.original_filename),
                resolved.display_name_zh,
            )
            .await;
            return Ok(());
        }

        let resolved = crate::core::resource_rename_ops::resolve_download_target(
            crate::core::resource_rename_ops::DownloadTargetInput {
                target_dir: ctx.target_dir_path.to_path_buf(),
                category: crate::models::instance::AssetCategory::Mod,
                raw_original_filename: raw_fname,
                source: Some(self.options.source.clone()),
                project_id: Some(ctx.dep.project_id.clone()),
                slug: None,
                mod_id: None,
                en_name: ctx.dep.name.clone(),
                version_number: None,
                mc_version: None,
                loader: None,
                zh_name_override: None,
                existing_paths_to_ignore: Vec::new(),
            },
        )
        .await;
        let fname = resolved.final_filename;
        if !crate::core::fs_utils::is_safe_single_name(&fname) {
            return Err(crate::core::task::TaskError::ExecutionError(format!(
                "Unsafe resolved dependency filename rejected: {}",
                fname
            )));
        }
        let dep_path = ctx.target_dir_path.join(&fname);
        if !dep_path.starts_with(ctx.target_dir_path) {
            return Err(crate::core::task::TaskError::ExecutionError(
                "Target path escapes mods directory".to_string(),
            ));
        }

        if !dep_path.exists() {
            download_mod_file_task(ctx.dep_ctx, ctx.client, &url, &dep_path)
                .await
                .map_err(crate::core::task::TaskError::ExecutionError)?;
        } else {
            ctx.dep_ctx.update_progress(100, 100, "File exists").await;
        }
        Ok(())
    }

    async fn resolve_modrinth_dep(
        &self,
        dep: &crate::core::modrinth::UnifiedDependency,
        client: &reqwest::Client,
        has_instance: bool,
        mc_version: &str,
        loader: &str,
    ) -> Result<(String, String), crate::core::task::TaskError> {
        if let Some(vid) = &dep.version_id {
            if let Ok(res) = client.get(format!("https://api.modrinth.com/v2/version/{}", vid)).send().await {
                if let Ok(json) = res.json::<serde_json::Value>().await {
                    if let Some(files) = json.get("files").and_then(|f| f.as_array()) {
                        if let Some(primary) = files.first() {
                            if let (Some(url), Some(fname)) = (primary.get("url").and_then(|u| u.as_str()), primary.get("filename").and_then(|f| f.as_str())) {
                                return Ok((url.to_string(), fname.to_string()));
                            }
                        }
                    }
                }
            }
            Err(crate::core::task::TaskError::ExecutionError("Modrinth dep version files not found".to_string()))
        } else {
            let pid = &dep.project_id;
            if has_instance && !mc_version.is_empty() {
                if let Ok(files) = crate::core::modrinth::get_modrinth_mod_files(pid.clone(), mc_version.to_string(), vec![loader.to_string()]).await {
                    if let Some(primary) = files.first() {
                        return Ok((primary.download_url.clone(), primary.filename.clone()));
                    }
                }
            } else {
                if let Ok(res) = client.get(format!("https://api.modrinth.com/v2/project/{}/version", pid)).send().await {
                    if let Ok(versions) = res.json::<Vec<serde_json::Value>>().await {
                        if let Some(latest_ver) = versions.first() {
                            if let Some(files) = latest_ver.get("files").and_then(|f| f.as_array()) {
                                if let Some(primary) = files.first() {
                                    if let (Some(url), Some(fname)) = (primary.get("url").and_then(|u| u.as_str()), primary.get("filename").and_then(|f| f.as_str())) {
                                        return Ok((url.to_string(), fname.to_string()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(crate::core::task::TaskError::ExecutionError("Modrinth dep mod files not found".to_string()))
        }
    }

    async fn resolve_curseforge_dep(
        &self,
        dep: &crate::core::modrinth::UnifiedDependency,
        client: &reqwest::Client,
        has_instance: bool,
        mc_version: &str,
        loader: &str,
    ) -> Result<(String, String), crate::core::task::TaskError> {
        if has_instance && !mc_version.is_empty() {
            if let Ok(files) = crate::core::curseforge::get_cf_mod_files(dep.project_id.clone(), mc_version.to_string(), vec![loader.to_string()]).await {
                if let Some(primary) = files.first() {
                    return Ok((primary.download_url.clone(), primary.filename.clone()));
                }
            }
            Err(crate::core::task::TaskError::ExecutionError("CF dep files not found".to_string()))
        } else {
            let cf_url = crate::core::curseforge::build_cf_url(&format!("/mods/{}/files", dep.project_id), None);
            if let Ok(req) = crate::core::curseforge::cf_request(client, reqwest::Method::GET, &cf_url) {
                if let Ok(res) = req.send().await {
                    if let Ok(files_res) = res.json::<crate::core::curseforge::CfFilesResponse>().await {
                        let mut sorted_files = files_res.data;
                        sorted_files.retain(|f| f.parent_project_file_id.unwrap_or(0) == 0 && !f.is_server_pack.unwrap_or(false));
                        sorted_files.sort_by_key(|b| std::cmp::Reverse(b.id));
                        if let Some(primary) = sorted_files.first() {
                            let fname = primary.file_name.clone();
                            let url = primary.download_url.clone().unwrap_or_else(|| crate::core::curseforge::get_fallback_download_url(primary.id, &fname));
                            return Ok((url, fname));
                        }
                    }
                }
            }
            Err(crate::core::task::TaskError::ExecutionError("CF dep files empty".to_string()))
        }
    }
}

#[async_trait::async_trait]
impl crate::core::task::ExecutableTask for InstallModTask {
    async fn execute(
        &self,
        ctx: crate::core::task::TaskContext,
    ) -> Result<(), crate::core::task::TaskError> {
        ctx.init_sub_tasks(self.prepare_sub_tasks()).await;
        let client = crate::core::utils::get_http_client();
        let (target_dir_path, version_id_opt) = self.get_target_dir().await?;

        self.download_main_mod(&ctx.with_sub_task("main"), client, &target_dir_path, &version_id_opt).await?;
        self.download_dependencies(&ctx, client, &target_dir_path, &version_id_opt).await?;

        Ok(())
    }
}

pub struct InstallDatapackTask {
    pub options: InstallDatapackOptions,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallDatapackOptions {
    pub source: String,
    pub project_id: String,
    pub pack_name: String,
    pub instance_id: Option<String>,
    pub target_dir: Option<String>,
    pub download_url: String,
    pub file_id: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub original_filename: Option<String>,
    #[serde(default)]
    pub version_number: Option<String>,
}

#[async_trait::async_trait]
impl crate::core::task::ExecutableTask for InstallDatapackTask {
    async fn execute(
        &self,
        ctx: crate::core::task::TaskContext,
    ) -> Result<(), crate::core::task::TaskError> {
        let options = &self.options;
        let client = crate::core::utils::get_http_client();

        let target_dir_path = if let Some(td) = &options.target_dir {
            let p = std::path::PathBuf::from(td);
            if !tokio::fs::try_exists(&p).await.unwrap_or(false) {
                tokio::fs::create_dir_all(&p).await.ok();
            }
            p
        } else {
            return Err(crate::core::task::TaskError::ExecutionError(
                "No target directory specified for datapack install".to_string(),
            ));
        };

        let raw_filename = options
            .original_filename
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| extract_filename_from_url(&options.download_url, &options.project_id));
        let resolved = crate::core::resource_rename_ops::resolve_download_target(
            crate::core::resource_rename_ops::DownloadTargetInput {
                target_dir: target_dir_path.clone(),
                category: crate::models::instance::AssetCategory::Datapack,
                raw_original_filename: raw_filename,
                source: Some(options.source.clone()),
                project_id: Some(options.project_id.clone()),
                slug: options.slug.clone(),
                mod_id: None,
                en_name: Some(options.pack_name.clone()),
                version_number: options.version_number.clone(),
                mc_version: None,
                loader: None,
                zh_name_override: None,
                existing_paths_to_ignore: Vec::new(),
            },
        )
        .await;
        let filename = resolved.final_filename;
        if !crate::core::fs_utils::is_safe_single_name(&filename) {
            return Err(crate::core::task::TaskError::ExecutionError(format!(
                "Unsafe resolved datapack filename rejected: {}",
                filename
            )));
        }
        let target_path = target_dir_path.join(&filename);
        if !target_path.starts_with(&target_dir_path) {
            return Err(crate::core::task::TaskError::ExecutionError(
                "Target path escapes datapacks directory".to_string(),
            ));
        }

        ctx.init_sub_tasks(vec![crate::core::task::state::SubTaskState {
            key: "download".to_string(),
            name: "Downloading Datapack".to_string(),
            status: crate::core::task::state::SubTaskStatus::Pending,
            current: 0,
            total: 100,
            weight: 100,
        }])
        .await;

        let sub_ctx = ctx.with_sub_task("download");
        download_mod_file_task(&sub_ctx, client, &options.download_url, &target_path)
            .await
            .map_err(crate::core::task::TaskError::ExecutionError)?;

        let mut components = target_dir_path.components();
        let mut found_versions = false;
        let mut instance_id_opt = None;
        
        while let Some(comp) = components.next() {
            if !found_versions && comp.as_os_str() == "versions" {
                found_versions = true;
                if let Some(std::path::Component::Normal(vid_os)) = components.next() {
                    instance_id_opt = Some(vid_os.to_string_lossy().to_string());
                    break;
                }
            }
        }
        
        if let Some(vid) = instance_id_opt {
            let rest: std::path::PathBuf = components.collect();
            let path_key = rest.join(&filename).to_string_lossy().replace("\\", "/");
            let _ = register_manual_asset_with_naming(
                &vid,
                &path_key,
                crate::models::instance::AssetCategory::Datapack,
                &options.source,
                &options.project_id,
                Some(&options.file_id),
                &options.download_url,
                Some(resolved.original_filename),
                resolved.display_name_zh,
            )
            .await;
        }

        Ok(())
    }
}

pub struct InstallResourcepackTask {
    pub options: InstallResourcepackOptions,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallResourcepackOptions {
    pub source: String,
    pub project_id: String,
    pub pack_name: String,
    pub instance_id: Option<String>,
    pub target_dir: Option<String>,
    pub download_url: String,
    pub file_id: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub original_filename: Option<String>,
    #[serde(default)]
    pub version_number: Option<String>,
}

#[async_trait::async_trait]
impl crate::core::task::ExecutableTask for InstallResourcepackTask {
    async fn execute(
        &self,
        ctx: crate::core::task::TaskContext,
    ) -> Result<(), crate::core::task::TaskError> {
        let options = &self.options;

        let client = crate::core::utils::get_http_client();

        let target_dir_path = if let Some(vid) = &options.instance_id {
            let base_dir = crate::core::mojang::get_minecraft_base();
            let rp_dir = base_dir.join("versions").join(vid).join("resourcepacks");
            if !rp_dir.exists() {
                tokio::fs::create_dir_all(&rp_dir).await.ok();
            }
            rp_dir
        } else if let Some(td) = &options.target_dir {
            let p = std::path::PathBuf::from(td);
            if !p.exists() {
                tokio::fs::create_dir_all(&p).await.ok();
            }
            p
        } else {
            return Err(crate::core::task::TaskError::ExecutionError(
                "No target directory or instance specified".to_string(),
            ));
        };

        let raw_filename = options
            .original_filename
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| extract_filename_from_url(&options.download_url, &options.project_id));
        let resolved = crate::core::resource_rename_ops::resolve_download_target(
            crate::core::resource_rename_ops::DownloadTargetInput {
                target_dir: target_dir_path.clone(),
                category: crate::models::instance::AssetCategory::ResourcePack,
                raw_original_filename: raw_filename,
                source: Some(options.source.clone()),
                project_id: Some(options.project_id.clone()),
                slug: options.slug.clone(),
                mod_id: None,
                en_name: Some(options.pack_name.clone()),
                version_number: options.version_number.clone(),
                mc_version: None,
                loader: None,
                zh_name_override: None,
                existing_paths_to_ignore: Vec::new(),
            },
        )
        .await;
        let filename = resolved.final_filename;
        if !crate::core::fs_utils::is_safe_single_name(&filename) {
            return Err(crate::core::task::TaskError::ExecutionError(format!(
                "Unsafe resolved resourcepack filename rejected: {}",
                filename
            )));
        }
        let target_path = target_dir_path.join(&filename);
        if !target_path.starts_with(&target_dir_path) {
            return Err(crate::core::task::TaskError::ExecutionError(
                "Target path escapes resourcepacks directory".to_string(),
            ));
        }

        if !target_path.exists() {
            download_mod_file_task(&ctx, client, &options.download_url, &target_path)
                .await
                .map_err(crate::core::task::TaskError::ExecutionError)?;
        } else {
            ctx.update_progress(100, 100, "File already exists").await;
        }

        if let Some(vid) = &options.instance_id {
            let _ = register_manual_asset_with_naming(
                vid,
                &format!("resourcepacks/{}", filename),
                crate::models::instance::AssetCategory::ResourcePack,
                &options.source,
                &options.project_id,
                Some(&options.file_id),
                &options.download_url,
                Some(resolved.original_filename),
                resolved.display_name_zh,
            )
            .await;
        }

        Ok(())
    }
}

pub struct InstallShaderpackTask {
    pub options: InstallShaderpackOptions,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallShaderpackOptions {
    pub source: String,
    pub project_id: String,
    pub pack_name: String,
    pub instance_id: Option<String>,
    pub target_dir: Option<String>,
    pub download_url: String,
    pub file_id: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub original_filename: Option<String>,
    #[serde(default)]
    pub version_number: Option<String>,
}

#[async_trait::async_trait]
impl crate::core::task::ExecutableTask for InstallShaderpackTask {
    async fn execute(
        &self,
        ctx: crate::core::task::TaskContext,
    ) -> Result<(), crate::core::task::TaskError> {
        let options = &self.options;

        let client = crate::core::utils::get_http_client();

        let target_dir_path = if let Some(vid) = &options.instance_id {
            let base_dir = crate::core::mojang::get_minecraft_base();
            let rp_dir = base_dir.join("versions").join(vid).join("shaderpacks");
            if !rp_dir.exists() {
                tokio::fs::create_dir_all(&rp_dir).await.ok();
            }
            rp_dir
        } else if let Some(td) = &options.target_dir {
            let p = std::path::PathBuf::from(td);
            if !p.exists() {
                tokio::fs::create_dir_all(&p).await.ok();
            }
            p
        } else {
            return Err(crate::core::task::TaskError::ExecutionError(
                "No target directory or instance specified".to_string(),
            ));
        };

        let raw_filename = options
            .original_filename
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| extract_filename_from_url(&options.download_url, &options.project_id));
        let resolved = crate::core::resource_rename_ops::resolve_download_target(
            crate::core::resource_rename_ops::DownloadTargetInput {
                target_dir: target_dir_path.clone(),
                category: crate::models::instance::AssetCategory::ShaderPack,
                raw_original_filename: raw_filename,
                source: Some(options.source.clone()),
                project_id: Some(options.project_id.clone()),
                slug: options.slug.clone(),
                mod_id: None,
                en_name: Some(options.pack_name.clone()),
                version_number: options.version_number.clone(),
                mc_version: None,
                loader: None,
                zh_name_override: None,
                existing_paths_to_ignore: Vec::new(),
            },
        )
        .await;
        let filename = resolved.final_filename;
        if !crate::core::fs_utils::is_safe_single_name(&filename) {
            return Err(crate::core::task::TaskError::ExecutionError(format!(
                "Unsafe resolved shaderpack filename rejected: {}",
                filename
            )));
        }
        let target_path = target_dir_path.join(&filename);
        if !target_path.starts_with(&target_dir_path) {
            return Err(crate::core::task::TaskError::ExecutionError(
                "Target path escapes shaderpacks directory".to_string(),
            ));
        }

        if !target_path.exists() {
            download_mod_file_task(&ctx, client, &options.download_url, &target_path)
                .await
                .map_err(crate::core::task::TaskError::ExecutionError)?;
        } else {
            ctx.update_progress(100, 100, "File already exists").await;
        }

        if let Some(vid) = &options.instance_id {
            let _ = register_manual_asset_with_naming(
                vid,
                &format!("shaderpacks/{}", filename),
                crate::models::instance::AssetCategory::ShaderPack,
                &options.source,
                &options.project_id,
                Some(&options.file_id),
                &options.download_url,
                Some(resolved.original_filename),
                resolved.display_name_zh,
            )
            .await;
        }

        Ok(())
    }
}

pub struct InstallWorldTask {
    pub options: InstallWorldOptions,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InstallWorldOptions {
    pub source: String,
    pub project_id: String,
    pub pack_name: String,
    pub instance_id: Option<String>,
    pub target_dir: Option<String>,
    pub download_url: String,
    pub file_id: String,
}

async fn extract_world_zip(
    zip_path: std::path::PathBuf,
    target_dir_path: std::path::PathBuf,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&zip_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;

        for i in 0..archive.len() {
            let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
            let outpath = match file.enclosed_name() {
                Some(path) => target_dir_path.join(path),
                None => continue,
            };

            if file.name().ends_with('/') {
                std::fs::create_dir_all(&outpath).map_err(|e| e.to_string())?;
            } else {
                if let Some(p) = outpath.parent() {
                    if !p.exists() {
                        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                    }
                }
                let mut outfile = std::fs::File::create(&outpath).map_err(|e| e.to_string())?;
                std::io::copy(&mut file, &mut outfile).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }).await.map_err(|e| e.to_string())?
}

#[async_trait::async_trait]
impl crate::core::task::ExecutableTask for InstallWorldTask {
    async fn execute(
        &self,
        ctx: crate::core::task::TaskContext,
    ) -> Result<(), crate::core::task::TaskError> {
        let options = &self.options;
        let client = crate::core::utils::get_http_client();
        
        let target_dir_path = if let Some(vid) = &options.instance_id {
            let base_dir = crate::core::mojang::get_minecraft_base();
            let saves_dir = base_dir.join("versions").join(vid).join("saves");
            if !saves_dir.exists() { tokio::fs::create_dir_all(&saves_dir).await.ok(); }
            saves_dir
        } else if let Some(td) = &options.target_dir {
            let p = std::path::PathBuf::from(td);
            if !p.exists() { tokio::fs::create_dir_all(&p).await.ok(); }
            p
        } else {
            return Err(crate::core::task::TaskError::ExecutionError("No target directory or instance specified".to_string()));
        };

        let filename = extract_filename_from_url(&options.download_url, &options.project_id);
        let temp_dir = std::env::temp_dir().join(format!("dawnland_world_{}", options.file_id));
        if !temp_dir.exists() { tokio::fs::create_dir_all(&temp_dir).await.ok(); }
        let temp_zip_path = temp_dir.join(&filename);

        ctx.init_sub_tasks(vec![
            crate::core::task::state::SubTaskState {
                key: "download".to_string(), name: "Downloading World".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending, current: 0, total: 100, weight: 50,
            },
            crate::core::task::state::SubTaskState {
                key: "extract".to_string(), name: "Extracting World".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending, current: 0, total: 100, weight: 50,
            },
        ]).await;

        let download_ctx = ctx.with_sub_task("download");
        download_ctx.update_progress(0, 100, "Downloading world file...").await;
        download_mod_file_task(&download_ctx, client, &options.download_url, &temp_zip_path)
            .await.map_err(crate::core::task::TaskError::ExecutionError)?;

        let extract_ctx = ctx.with_sub_task("extract");
        extract_ctx.update_progress(0, 100, "Extracting world...").await;
        
        extract_world_zip(temp_zip_path.clone(), target_dir_path).await.map_err(crate::core::task::TaskError::ExecutionError)?;

        tokio::fs::remove_dir_all(temp_dir).await.ok();
        extract_ctx.update_progress(100, 100, "World extracted").await;

        if let Some(vid) = &options.instance_id {
            let folder_name = filename.trim_end_matches(".zip");
            register_manual_asset_with_metadata(vid, &format!("saves/{}", folder_name), crate::models::instance::AssetCategory::Save, &options.source, &options.project_id, &options.download_url).await;
        }
        ctx.update_progress(100, 100, "World installed successfully").await;

        Ok(())
    }
}

#[tauri::command]
pub async fn get_instance_mod_mapping(
    version_id: String,
) -> Result<std::collections::HashMap<String, String>, String> {
    let map = load_installed_mods_json(&version_id).await;
    let mut result = std::collections::HashMap::new();
    for (k, entries) in map {
        if let Some(first) = entries.first() {
            result.insert(k, first.filename.clone());
        }
    }
    
    if let Ok(mods) = get_installed_mods(version_id, Some(false)).await {
        for m in mods {
            if m.enabled {
                if let Some(id) = &m.mod_id {
                    result.insert(format!("modid_{}", id), m.filename.clone());
                }
                for pid in &m.provides {
                    result.insert(format!("modid_{}", pid), m.filename.clone());
                }
            }
        }
    }
    
    Ok(result)
}

#[tauri::command]
pub async fn download_mod_to_directory(
    mod_project: crate::core::modrinth::UnifiedModProject,
    file_id: String,
    target_dir: String,
    dependencies: Vec<crate::core::modrinth::UnifiedDependency>,
) -> Result<(), String> {
    Ok(())
}
