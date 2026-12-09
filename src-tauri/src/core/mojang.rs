#![allow(dead_code)]
#![allow(unused_variables)]
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::OnceLock;
use tauri::AppHandle;
use tokio::fs;

// Re-export downloader types (from parent module)
use crate::core::task::{ExecutableTask, TaskContext, TaskError, TaskManager, TaskType};
use crate::downloader::{run_batch_download_task, DownloadTask};

// ============ Global State ============

/// Base directory for Minecraft files: ~/.dawnland/.minecraft
static MINECRAFT_BASE: OnceLock<PathBuf> = OnceLock::new();

/// Get the Minecraft base directory path.
pub fn get_minecraft_base() -> &'static PathBuf {
    MINECRAFT_BASE.get_or_init(|| {
        let base = std::env::current_exe()
            .map(|p| p.parent().unwrap().to_path_buf())
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join(".minecraft")
    })
}

/// Get the Dawnland base directory path.
pub fn get_dawnland_dir() -> &'static PathBuf {
    static DAWNLAND_BASE: OnceLock<PathBuf> = OnceLock::new();
    DAWNLAND_BASE.get_or_init(|| {
        let base = std::env::current_exe()
            .map(|p| p.parent().unwrap().to_path_buf())
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join(".dawnland")
    })
}

/// Get the Dawnland cache directory path.
pub fn get_dawnland_cache() -> PathBuf {
    get_dawnland_dir().join("cache")
}

// Legacy INSTALL_STATE has been removed in favor of TaskManager.
// CANCEL_FLAG is temporarily retained for compatibility with specific legacy call sites
// (e.g., older download tasks) that have not yet been fully migrated to TaskContext cancellation tokens.

static CANCEL_FLAG: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
    std::sync::OnceLock::new();
pub fn get_cancel_flag() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    CANCEL_FLAG
        .get_or_init(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
        .clone()
}

// ============ Mojang API Types ============

/// Version manifest from Mojang (version_manifest_v2.json).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionManifest {
    pub latest: LatestVersions,
    pub versions: Vec<VersionInfo>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestVersions {
    pub release: Option<String>,
    pub snapshot: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub version_type: String,
    pub url: String,
    pub time: Option<String>,
    pub release_time: Option<String>,
}

/// Simplified version info for frontend.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VanillaVersion {
    pub id: String,
    pub version_type: String,
    pub url: String,
}

/// Version metadata (from version's JSON file).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionMeta {
    pub id: String,
    // Inherits from another version (used by Fabric, Forge, etc.)
    #[serde(rename = "inheritsFrom")]
    pub inherits_from: Option<String>,
    // Time fields - optional as some old versions may lack them
    pub time: Option<String>,
    pub release_time: Option<String>,
    // Type - optional because old snapshots may not have it
    #[serde(rename = "type")]
    pub version_type: Option<String>,
    // Main class - some versions may use different entry points
    #[serde(rename = "mainClass")]
    pub main_class: Option<String>,
    // Arguments - old versions use minecraft_arguments, new versions use arguments
    pub minecraft_arguments: Option<String>,
    pub arguments: Option<Arguments>,
    #[serde(rename = "minimumLauncherVersion")]
    pub minimum_launcher_version: Option<u32>,
    // Assets - critical for running the game
    pub assets: Option<String>,
    #[serde(rename = "assetIndex")]
    pub asset_index: Option<AssetIndex>,
    // Downloads - critical for getting client.jar
    pub downloads: Option<Downloads>,
    // Libraries - critical for game runtime
    pub libraries: Option<Vec<Library>>,
    // Java version requested by this profile
    #[serde(rename = "javaVersion")]
    pub java_version: Option<JavaVersion>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    pub component: String,
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndex {
    pub id: String,
    pub total_size: Option<u64>,
    pub url: Option<String>, // URL might be missing in some old versions
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Downloads {
    pub client: Option<DownloadInfo>,
    pub server: Option<DownloadInfo>,
    #[serde(rename = "windows_server")]
    pub windows_server: Option<DownloadInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadInfo {
    pub sha1: Option<String>, // May be missing in old versions
    pub size: Option<u64>,    // May be missing
    pub url: Option<String>,  // Critical - might be missing
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    pub downloads: Option<LibraryDownloads>,
    pub name: Option<String>, // Some libraries may not have a name
    pub url: Option<String>,  // Fabric/Forge use Maven coordinates - base URL
    pub rules: Option<Vec<Rule>>,
    pub extract: Option<ExtractRule>,
    pub natives: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDownloads {
    pub artifact: Option<Artifact>,
    pub classifiers: Option<std::collections::HashMap<String, Artifact>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub path: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractRule {
    pub exclude: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub action: Option<String>, // Some rules may not have action
    pub os: Option<RuleOs>,
    pub features: Option<std::collections::HashMap<String, bool>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleOs {
    pub name: Option<String>,
    pub arch: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Arguments {
    pub game: Option<serde_json::Value>,
    pub jvm: Option<serde_json::Value>,
}

/// Asset index from Mojang (objects map).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndexMeta {
    pub objects: Option<std::collections::HashMap<String, AssetObject>>,
}

// ============ Maven Coordinate Parser ============

/// Convert Maven coordinate to local file path
/// Example: "net.fabricmc:fabric-loader:0.14.22" -> "net/fabricmc/fabric-loader/0.14.22/fabric-loader-0.14.22.jar"
pub fn maven_name_to_path(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() >= 3 {
        let group = parts[0].replace('.', "/");
        let artifact = parts[1];
        let version = parts[2];
        let mut classifier = if parts.len() == 4 {
            format!("-{}", parts[3])
        } else {
            String::new()
        };

        if group == "net/minecraftforge" && artifact == "forge" && classifier.is_empty() {
            classifier = "-universal".to_string();
        }

        Some(format!(
            "{}/{}/{}/{}-{}{}.jar",
            group, artifact, version, artifact, version, classifier
        ))
    } else {
        None
    }
}

/// Get download URL for a library using Maven coordinates (from JSON value)
pub fn get_library_download_info_from_json(lib: &serde_json::Value) -> Option<(String, String)> {
    // Get the library name
    let name = lib.get("name")?.as_str()?;

    // Try standard downloads.artifact first
    if let Some(downloads) = lib.get("downloads") {
        if let Some(artifact) = downloads.get("artifact") {
            if let Some(url) = artifact.get("url").and_then(|u| u.as_str()) {
                if !url.is_empty() {
                    if let Some(path) = artifact.get("path").and_then(|p| p.as_str()) {
                        return Some((url.to_string(), path.to_string()));
                    }
                }
            }
        }
        return None;
    }

    // Fallback to Maven coordinate format (Fabric/Forge style)
    let path = maven_name_to_path(name)?;

    // Determine base URL from lib.url or use default
    let base_url = lib
        .get("url")
        .and_then(|u| u.as_str())
        .unwrap_or("https://libraries.minecraft.net/");

    let download_url = format!("{}{}", base_url, path);

    Some((download_url, format!("libraries/{}", path)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetObject {
    pub hash: Option<String>,
    pub size: Option<u64>,
}

// ============ Rules Parser ============

/// Check if a library should be downloaded for the current system.
pub fn should_download_library(lib: &Library) -> bool {
    // If no name, skip it (shouldn't happen, but safety first)
    if lib.name.is_none() {
        return false;
    }

    // If no rules, always download.
    let rules = match &lib.rules {
        Some(r) if r.is_empty() => return true,
        Some(r) => r,
        None => return true,
    };

    let mut allowed = false;
    if let Some(first) = rules.first() {
        let first_action = first.action.as_deref().unwrap_or("allow");
        if first_action == "allow" {
            allowed = false;
        } else if first_action == "disallow" {
            allowed = true;
        }
    }

    for rule in rules {
        let action = rule.action.as_deref().unwrap_or("allow");
        let mut applies = true;

        if let Some(ref os) = rule.os {
            if let Some(os_name) = &os.name {
                if !matches_current_os(os_name) {
                    applies = false;
                }
            }
            if applies {
                if let Some(ref arch) = os.arch {
                    if !matches_current_arch(arch) {
                        applies = false;
                    }
                }
            }
        }

        if applies {
            if action == "allow" {
                allowed = true;
            } else if action == "disallow" {
                allowed = false;
            }
        }
    }

    allowed
}

/// Check if current OS matches the rule.
fn matches_current_os(rule_os: &str) -> bool {
    let current_os = std::env::consts::OS;
    match rule_os {
        "windows" => current_os == "windows",
        "osx" | "macos" => current_os == "macos",
        "linux" => current_os == "linux",
        _ => false,
    }
}

/// Check if current architecture matches the rule.
fn matches_current_arch(rule_arch: &str) -> bool {
    let current_arch = std::env::consts::ARCH;
    match rule_arch {
        "x86" => current_arch == "x86",
        "x64" | "amd64" => current_arch == "x86_64",
        "arm64" | "aarch64" => current_arch == "aarch64",
        "arm" => current_arch == "arm",
        _ => false,
    }
}

// ============ Tauri Commands ============

/// Fetch all vanilla Minecraft versions from Mojang API.
#[tauri::command]
pub async fn get_vanilla_versions() -> Result<Vec<VanillaVersion>, String> {
    tracing::debug!("Fetching vanilla versions from Mojang...");

    let client = crate::core::utils::get_http_client().clone();

    let settings = crate::core::settings::get_launcher_settings_sync();
    let official_url = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
    let url = crate::core::settings::replace_download_url(
        official_url,
        &settings.download_source,
    );

    async fn fetch_and_parse_manifest(
        client: &reqwest::Client,
        target_url: &str,
    ) -> Result<VersionManifest, String> {
        let response = client
            .get(target_url)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("Failed to fetch version manifest from {target_url}: {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "Version manifest request failed with status: {}",
                response.status()
            ));
        }

        response
            .json::<VersionManifest>()
            .await
            .map_err(|e| format!("Failed to parse version manifest from {target_url}: {e}"))
    }

    let manifest = match fetch_and_parse_manifest(&client, &url).await {
        Ok(m) => m,
        Err(e) if url != official_url => {
            tracing::warn!(
                "Failed to fetch or parse manifest from configured source ({url}): {e}. Retrying official Mojang source..."
            );
            fetch_and_parse_manifest(&client, official_url)
                .await
                .map_err(|e2| format!("Failed to fetch manifest from official source after mirror failure: {e2}"))?
        }
        Err(e) => return Err(e),
    };

    let versions: Vec<VanillaVersion> = manifest
        .versions
        .into_iter()
        .map(|v| VanillaVersion {
            id: v.id,
            version_type: v.version_type,
            url: v.url,
        })
        .collect();

    tracing::debug!("Fetched {} versions", versions.len());
    Ok(versions)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VanillaInstallOptions {
    pub version_id: String,
    pub version_json_url: String,
    pub custom_instance_name: Option<String>,
    pub is_dependency: Option<bool>,
}

pub struct InstallVanillaTask {
    pub options: VanillaInstallOptions,
}

impl InstallVanillaTask {
    pub fn get_sub_tasks() -> Vec<crate::core::task::state::SubTaskState> {
        vec![
            crate::core::task::state::SubTaskState {
                key: "download_vanilla_json".to_string(),
                name: "Fetch vanilla configuration".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 2,
            },
            crate::core::task::state::SubTaskState {
                key: "download_vanilla_libs".to_string(),
                name: "Download library files".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 30,
            },
            crate::core::task::state::SubTaskState {
                key: "download_vanilla_assets".to_string(),
                name: "Download asset files".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 60,
            },
            crate::core::task::state::SubTaskState {
                key: "download_vanilla_client".to_string(),
                name: "Download core files".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 8,
            },
        ]
    }
}

#[async_trait::async_trait]
impl ExecutableTask for InstallVanillaTask {
    async fn execute(&self, ctx: TaskContext) -> Result<(), TaskError> {
        let is_dep = self.options.is_dependency.unwrap_or(false);
        let instance_id = self
            .options
            .custom_instance_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.options.version_id.clone());
        let base_dir = get_minecraft_base();
        let cache_root = get_dawnland_cache();
        let version_dir = if is_dep {
            cache_root.join(&self.options.version_id)
        } else {
            base_dir.join("versions").join(&instance_id)
        };
        Self::execute_with_dependency_cleanup(
            base_dir.join("versions"),
            cache_root,
            &version_dir,
            &self.options.version_id,
            is_dep,
            || self.execute_inner(&ctx, &version_dir, &instance_id),
        )
        .await
    }
}

impl InstallVanillaTask {
    /// Runs `run_inner` and delegates failed/cancelled dependency cleanup to `cleanup_failed_dependency_cache`.
    async fn execute_with_dependency_cleanup<F, Fut>(
        versions_dir: PathBuf,
        cache_root: PathBuf,
        target_dir: &std::path::Path,
        version_id: &str,
        is_dep: bool,
        run_inner: F,
    ) -> Result<(), TaskError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), TaskError>>,
    {
        let dep_pre_state = if is_dep {
            Some(
                crate::core::cache::capture_dependency_cache_pre_state(
                    versions_dir,
                    cache_root,
                    version_id,
                )
                .await,
            )
        } else {
            None
        };

        let res = run_inner().await;
        if res.is_err() {
            if let Some(pre_state) = dep_pre_state.as_ref() {
                crate::core::cache::cleanup_failed_dependency_cache(
                    pre_state,
                    target_dir,
                    version_id,
                )
                .await;
            }
        }
        res
    }

    async fn handle_post_download_cancellation(
        version_dir: &std::path::Path,
        is_dep: bool,
    ) -> Result<(), TaskError> {
        // Dependency cancellations must be evaluated by `cleanup_failed_dependency_cache`
        // in `execute_with_dependency_cleanup` so complete referenced caches are preserved.
        if !is_dep {
            let _ = tokio::fs::remove_dir_all(version_dir).await;
        }
        Err(TaskError::ExecutionError(
            "Installation cancelled by user".to_string(),
        ))
    }

    async fn execute_inner(
        &self,
        ctx: &TaskContext,
        version_dir: &std::path::Path,
        instance_id: &str,
    ) -> Result<(), TaskError> {
        let version_id = &self.options.version_id;
        let is_dependency = self.options.is_dependency;
        let settings = crate::core::settings::get_launcher_settings_sync();
        let version_json_url = crate::core::settings::replace_download_url(
            &self.options.version_json_url,
            &settings.download_source,
        );

        let is_dep = is_dependency.unwrap_or(false);

        // Define sub-tasks if running standalone
        if !is_dep && ctx.sub_task_key.is_none() {
            ctx.init_sub_tasks(Self::get_sub_tasks()).await;
        }

        if !is_dep {
            ctx.set_total_steps(1).await;
            ctx.update_progress(0, 0, &format!("Resolving version: {}", version_id))
                .await;
        } else {
            ctx.update_progress(0, 0, &format!("Resolving version: {}", version_id))
                .await;
        }

        let base_dir = get_minecraft_base();

        let _ = tokio::fs::create_dir_all(version_dir).await;
        crate::core::launcher::InstanceConfig::ensure_installing(
            version_dir,
            is_dep,
        )
        .await
        .map_err(|e| TaskError::ExecutionError(e.to_string()))?;

        let client = crate::core::utils::get_http_client().clone();

        // Step A: Download and save version JSON.
        tracing::debug!("Downloading version JSON from: {}", version_json_url);
        let ctx_json = ctx.with_sub_task("download_vanilla_json");
        ctx_json
            .update_progress(0, 100, "Downloading version JSON")
            .await;

        let version_json_resp = ctx
            .cancellable(client.get(&version_json_url).send())
            .await?
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to download version JSON: {}", e))
            })?
            .error_for_status()
            .map_err(|e| {
                TaskError::ExecutionError(format!("HTTP error downloading version JSON: {}", e))
            })?;
        let version_json_content = ctx
            .cancellable(version_json_resp.text())
            .await?
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to read version JSON: {}", e))
            })?;

        // Parse version metadata.
        let mut json_val: serde_json::Value = serde_json::from_str(&version_json_content)
            .map_err(|e| TaskError::ExecutionError(format!("Failed to parse version JSON: {e}")))?;

        if let Some(obj) = json_val.as_object_mut() {
            obj.insert("id".to_string(), serde_json::json!(instance_id));
        }

        let patched_content = serde_json::to_string_pretty(&json_val)
            .map_err(|e| TaskError::ExecutionError(format!("Failed to serialize modified version JSON: {e}")))?;

        // Save version JSON.
        let version_json_path = version_dir.join(format!("{}.json", instance_id));
        fs::write(&version_json_path, &patched_content)
            .await
            .map_err(|e| TaskError::ExecutionError(format!("Failed to write version JSON: {e}")))?;

        let version_meta: VersionMeta = serde_json::from_str(&version_json_content)
            .map_err(|e| TaskError::ExecutionError(format!("Failed to parse version JSON: {e}")))?;

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        // Step B: Build libraries download queue.
        ctx_json
            .update_progress(100, 100, "Version JSON downloaded")
            .await;
        ctx.update_progress(0, 0, "Resolving libraries").await;
        let mut lib_tasks: Vec<DownloadTask> = Vec::new();

        let libraries = match &version_meta.libraries {
            Some(libs) => libs,
            None => &vec![],
        };

        for lib in libraries {
            if !should_download_library(lib) {
                continue;
            }

            if let Some(ref downloads) = lib.downloads {
                if let Some(ref artifact) = downloads.artifact {
                    let path = artifact
                        .path
                        .as_ref()
                        .map(|p| format!("libraries/{}", p))
                        .unwrap_or_else(|| "libraries/unknown".to_string());
                    let dest = base_dir.join(&path);

                    let url = artifact.url.as_ref().cloned().unwrap_or_default();
                    let url = crate::core::settings::replace_download_url(
                        &url,
                        &settings.download_source,
                    );
                    let hash = artifact.sha1.as_ref().cloned();

                    if !url.is_empty() {
                        tracing::trace!("Added library: {} -> {}", path, url);
                        lib_tasks.push(DownloadTask::new(
                            url,
                            dest.to_string_lossy().to_string(),
                            hash,
                            artifact.size,
                        ));
                    }
                }

                if let Some(ref classifiers) = downloads.classifiers {
                    let default_os_key = match std::env::consts::OS {
                        "windows" => "natives-windows",
                        "macos" => "natives-macos",
                        "linux" => "natives-linux",
                        _ => continue,
                    };

                    let os_name_for_json = match std::env::consts::OS {
                        "windows" => "windows",
                        "macos" => "osx",
                        "linux" => "linux",
                        _ => "",
                    };

                    let classifier_name = if let Some(ref natives) = lib.natives {
                        natives
                            .get(os_name_for_json)
                            .map(|s| s.as_str())
                            .unwrap_or(default_os_key)
                    } else {
                        default_os_key
                    };

                    if let Some(classifier) = classifiers.get(classifier_name) {
                        let path = classifier
                            .path
                            .as_ref()
                            .map(|p| format!("libraries/{}", p))
                            .unwrap_or_else(|| "libraries/unknown".to_string());
                        let dest = base_dir.join(&path);

                        let url = classifier.url.as_ref().cloned().unwrap_or_default();
                        let url = crate::core::settings::replace_download_url(
                            &url,
                            &settings.download_source,
                        );
                        let hash = classifier.sha1.as_ref().cloned();

                        if !url.is_empty() {
                            tracing::trace!("Added library (classifier): {} -> {}", path, url);
                            lib_tasks.push(DownloadTask::new(
                                url,
                                dest.to_string_lossy().to_string(),
                                hash,
                                classifier.size,
                            ));
                        }
                    }
                }
            }
        }

        // Step C: Add client.jar to download queue.
        let mut client_tasks: Vec<DownloadTask> = Vec::new();
        let downloads = match &version_meta.downloads {
            Some(d) => d,
            None => {
                return Err(TaskError::ExecutionError(
                    "Version JSON missing downloads section".to_string(),
                ));
            }
        };

        if let Some(ref client_download) = downloads.client {
            let url = client_download.url.as_ref().cloned().unwrap_or_default();
            let url = crate::core::settings::replace_download_url(&url, &settings.download_source);
            let hash = client_download.sha1.as_ref().cloned();

            if !url.is_empty() {
                let dest = version_dir.join(format!("{}.jar", instance_id));
                client_tasks.push(DownloadTask::new(
                    url,
                    dest.to_string_lossy().to_string(),
                    hash,
                    client_download.size,
                ));
            }
        }

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        // Step D: Download and parse asset index.
        let mut asset_tasks: Vec<DownloadTask> = Vec::new();
        ctx.update_progress(0, 0, "Resolving assets").await;
        let asset_index = match &version_meta.asset_index {
            Some(ai) => ai,
            None => {
                return Err(TaskError::ExecutionError(
                    "Version JSON missing assetIndex".to_string(),
                ));
            }
        };

        let asset_index_url = match &asset_index.url {
            Some(url) if !url.is_empty() => {
                crate::core::settings::replace_download_url(url, &settings.download_source)
            }
            _ => {
                return Err(TaskError::ExecutionError(
                    "Version JSON missing asset index URL".to_string(),
                ));
            }
        };

        let asset_index_resp = ctx
            .cancellable(client.get(&asset_index_url).send())
            .await?
            .map_err(|e| TaskError::ExecutionError(format!("Failed to fetch asset index: {e}")))?
            .error_for_status()
            .map_err(|e| {
                TaskError::ExecutionError(format!("HTTP error fetching asset index: {e}"))
            })?;
        let asset_index_content = ctx
            .cancellable(asset_index_resp.text())
            .await?
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to read asset index response: {e}"))
            })?;

        let asset_index_dir = base_dir.join("assets").join("indexes");
        fs::create_dir_all(&asset_index_dir).await.map_err(|e| {
            TaskError::ExecutionError(format!("Failed to create asset index directory: {e}"))
        })?;

        let asset_index_id = asset_index.id.clone();
        let asset_index_path = asset_index_dir.join(format!("{}.json", asset_index_id));
        fs::write(&asset_index_path, &asset_index_content)
            .await
            .map_err(|e| TaskError::ExecutionError(format!("Failed to write asset index: {e}")))?;

        let asset_index: AssetIndexMeta = serde_json::from_str(&asset_index_content)
            .map_err(|e| TaskError::ExecutionError(format!("Failed to parse asset index: {e}")))?;

        if let Some(objects) = &asset_index.objects {
            for obj in objects.values() {
                let hash = obj.hash.as_ref().unwrap_or(&"".to_string()).clone();
                if hash.len() < 2 || !hash.is_ascii() {
                    continue;
                }

                let hash_prefix = &hash[..2];
                let url = format!(
                    "https://resources.download.minecraft.net/{}/{}",
                    hash_prefix, hash
                );
                let url =
                    crate::core::settings::replace_download_url(&url, &settings.download_source);
                let dest_path = format!("assets/objects/{}/{}", hash_prefix, hash);
                let dest = base_dir.join(&dest_path);

                asset_tasks.push(DownloadTask::new(
                    url,
                    dest.to_string_lossy().to_string(),
                    Some(hash),
                    obj.size,
                ));
            }
        }

        // Step E: Run batch downloads.
        let ctx_libs = ctx.with_sub_task("download_vanilla_libs");
        let ctx_assets = ctx.with_sub_task("download_vanilla_assets");
        let ctx_client = ctx.with_sub_task("download_vanilla_client");

        tokio::try_join!(
            async {
                if !lib_tasks.is_empty() {
                    run_batch_download_task(lib_tasks, ctx_libs).await
                } else {
                    Ok(())
                }
            },
            async {
                if !asset_tasks.is_empty() {
                    run_batch_download_task(asset_tasks, ctx_assets).await
                } else {
                    Ok(())
                }
            },
            async {
                if !client_tasks.is_empty() {
                    run_batch_download_task(client_tasks, ctx_client).await
                } else {
                    Ok(())
                }
            }
        )
        .map_err(TaskError::ExecutionError)?;

        if ctx.is_cancelled() {
            return Self::handle_post_download_cancellation(version_dir, is_dep).await;
        }

        ctx.update_progress(100, 100, "Complete").await;

        let _ = crate::core::launcher::update_instance_config(version_dir, |config| {
            config.hidden = is_dep;
            config.mc_version = Some(version_id.clone());
            config.set_status(crate::core::launcher::InstanceStatus::Ready);
        })
        .await;

        if !is_dep {
            crate::core::launcher::apply_global_game_settings(version_dir).await;
        }

        Ok(())
    }
}

/// Install a vanilla Minecraft version.
#[tauri::command]
pub async fn install_vanilla_version(
    version_id: String,
    version_json_url: String,
    custom_instance_name: Option<String>,
    is_dependency: Option<bool>,
    app: AppHandle,
) -> Result<String, String> {
    use tauri::Manager;
    let task_manager = app.state::<TaskManager>().inner().clone();

    tracing::info!("Starting installation of version: {}", version_id);

    let instance_id = custom_instance_name.clone().filter(|s| !s.trim().is_empty()).unwrap_or(version_id.clone());
    if !crate::core::fs_utils::is_safe_single_name(&instance_id)
        || !crate::core::fs_utils::is_safe_single_name(&version_id)
    {
        return Err("Invalid instance name or Minecraft version".to_string());
    }

    let Some(_startup_guard) = task_manager.try_start_instance_install(&instance_id) else {
        return Err(format!("CONFLICTING_TASK:{}", instance_id));
    };

    let is_dep = is_dependency.unwrap_or(false);
    if !is_dep {
        if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
            if running_state.is_instance_running(&instance_id).await {
                return Err("GAME_IS_RUNNING".to_string());
            }
        }
    }

    if task_manager.is_instance_busy(&instance_id).await {
        return Err(format!("CONFLICTING_TASK:{}", instance_id));
    }

    if let Ok(all_tasks) = task_manager.load_history().await {
        for t in all_tasks {
            if t.status.is_active()
                && t.task_type
                    .instance_id()
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&instance_id))
            {
                return Err(format!("CONFLICTING_TASK:{}", t.task_type.name()));
            }
        }
    }

    // Pre-create instance directory and dlml.json so frontend can detect it immediately
    let base_dir = crate::core::mojang::get_minecraft_base();
    let version_dir = if is_dep {
        crate::core::mojang::get_dawnland_cache().join(&version_id)
    } else {
        base_dir.join("versions").join(&instance_id)
    };
    let (dir_existed, config_existed, previous_status) =
        crate::core::launcher::prepare_fresh_install_dir(&version_dir, &instance_id, is_dep).await?;

    let task = InstallVanillaTask {
        options: VanillaInstallOptions {
            version_id: version_id.clone(),
            version_json_url: version_json_url.clone(),
            custom_instance_name: custom_instance_name.clone(),
            is_dependency,
        },
    };

    let task_id = match task_manager
        .spawn_task(
            TaskType::InstallVanilla {
                version_id: version_id.clone(),
                version_json_url: version_json_url.clone(),
                custom_instance_name,
                is_dependency,
            },
            task,
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            crate::core::launcher::rollback_precreated_instance_status(
                &version_dir,
                dir_existed,
                config_existed,
                false,
                previous_status,
            )
            .await;
            return Err(e.to_string());
        }
    };

    Ok(task_id)
}

/// Get list of installed versions.
#[tauri::command]
pub async fn get_installed_versions() -> Result<Vec<String>, String> {
    let base_dir = get_minecraft_base();
    let versions_dir = base_dir.join("versions");

    if !versions_dir.exists() {
        return Ok(Vec::new());
    }

    let mut versions = Vec::new();

    let entries = fs::read_dir(&versions_dir)
        .await
        .map_err(|e| format!("Failed to read versions directory: {e}"))?;

    let mut dir = tokio::fs::read_dir(&versions_dir)
        .await
        .map_err(|e| format!("Failed to read versions dir: {e}"))?;

    while let Some(entry) = dir
        .next_entry()
        .await
        .map_err(|e| format!("Failed to read entry: {e}"))?
    {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name() {
                let name_str = name.to_string_lossy().to_string();
                // Check if version JSON exists
                let json_path = path.join(format!("{}.json", name_str));
                if json_path.exists() {
                    versions.push(name_str);
                }
            }
        }
    }

    use crate::core::utils::compare_versions;
    // Sort descending (newest versions first)
    versions.sort_by(|a, b| compare_versions(b, a));
    tracing::debug!("Found {} installed versions", versions.len());
    Ok(versions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_maven_name_to_path() {
        // Standard fabric loader format
        let path = maven_name_to_path("net.fabricmc:fabric-loader:0.14.22").unwrap();
        assert_eq!(
            path,
            "net/fabricmc/fabric-loader/0.14.22/fabric-loader-0.14.22.jar"
        );

        // Forge universal special case
        let path = maven_name_to_path("net.minecraftforge:forge:1.16.5-36.2.39").unwrap();
        assert_eq!(
            path,
            "net/minecraftforge/forge/1.16.5-36.2.39/forge-1.16.5-36.2.39-universal.jar"
        );

        // With classifier
        let path = maven_name_to_path("optifine:OptiFine:1.16.5_HD_U_G8:installer").unwrap();
        assert_eq!(
            path,
            "optifine/OptiFine/1.16.5_HD_U_G8/OptiFine-1.16.5_HD_U_G8-installer.jar"
        );

        // Invalid format
        assert!(maven_name_to_path("invalid-format").is_none());
    }

    #[test]
    fn test_should_download_library() {
        let mut lib = Library {
            name: Some("test.lib".into()),
            downloads: None,
            url: None,
            rules: None,
            extract: None,
            natives: None,
        };

        // No rules -> true
        assert!(should_download_library(&lib));

        // Rule allow for windows
        lib.rules = Some(vec![Rule {
            action: Some("allow".into()),
            os: Some(RuleOs {
                name: Some("windows".into()),
                arch: None,
                version: None,
            }),
            features: None,
        }]);

        let is_windows = std::env::consts::OS == "windows";
        assert_eq!(should_download_library(&lib), is_windows);

        // Rule disallow for macos
        lib.rules = Some(vec![
            Rule {
                action: Some("allow".into()),
                os: None,
                features: None,
            },
            Rule {
                action: Some("disallow".into()),
                os: Some(RuleOs {
                    name: Some("osx".into()),
                    arch: None,
                    version: None,
                }),
                features: None,
            },
        ]);

        let is_macos = std::env::consts::OS == "macos";
        assert_eq!(should_download_library(&lib), !is_macos);
    }

    #[test]
    fn test_parse_version_manifest() {
        let json = r#"{
            "latest": {
                "release": "1.20.4",
                "snapshot": "24w14a"
            },
            "versions": [
                {
                    "id": "1.20.4",
                    "type": "release",
                    "url": "https://piston-meta.mojang.com/v1/packages/1.20.4.json",
                    "time": "2023-12-07T14:48:30+00:00",
                    "releaseTime": "2023-12-07T14:48:30+00:00"
                }
            ]
        }"#;

        let manifest: VersionManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.latest.release.unwrap(), "1.20.4");
        assert_eq!(manifest.latest.snapshot.unwrap(), "24w14a");
        assert_eq!(manifest.versions.len(), 1);
        assert_eq!(manifest.versions[0].id, "1.20.4");
        assert_eq!(manifest.versions[0].version_type, "release");
    }

    #[test]
    fn test_parse_version_meta() {
        let json = r#"{
            "id": "1.20.4",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name}",
            "type": "release",
            "javaVersion": {
                "component": "java-runtime-gamma",
                "majorVersion": 17
            },
            "libraries": []
        }"#;

        let meta: VersionMeta = serde_json::from_str(json).unwrap();
        assert_eq!(meta.id, "1.20.4");
        assert_eq!(meta.main_class.unwrap(), "net.minecraft.client.main.Main");
        assert_eq!(
            meta.minecraft_arguments.unwrap(),
            "--username ${auth_player_name}"
        );
        assert_eq!(meta.java_version.unwrap().major_version, 17);
    }

    #[tokio::test]
    async fn test_vanilla_dependency_cancel_preserves_complete_referenced_cache() {
        let dir = tempfile::tempdir().unwrap();
        let versions_dir = dir.path().join("versions");
        let cache_root = dir.path().join("cache");

        // 1. Pre-existing complete referenced dependency cache (1.20.1)
        let dep_dir = cache_root.join("1.20.1");
        tokio::fs::create_dir_all(&dep_dir).await.unwrap();
        tokio::fs::write(dep_dir.join("1.20.1.json"), r#"{"id":"1.20.1"}"#)
            .await
            .unwrap();
        tokio::fs::write(dep_dir.join("1.20.1.jar"), b"jar bytes")
            .await
            .unwrap();
        let mut installing_cfg = crate::core::launcher::InstanceConfig {
            hidden: true,
            ..Default::default()
        };
        installing_cfg.set_status(crate::core::launcher::InstanceStatus::Installing);
        crate::core::launcher::write_instance_config_atomic(
            &dep_dir.join("dlml.json"),
            &installing_cfg,
        )
        .await
        .unwrap();

        let ref_inst_dir = versions_dir.join("modded-1.20.1");
        tokio::fs::create_dir_all(&ref_inst_dir).await.unwrap();
        tokio::fs::write(
            ref_inst_dir.join("modded-1.20.1.json"),
            r#"{"id":"modded-1.20.1","inheritsFrom":"1.20.1"}"#,
        )
        .await
        .unwrap();

        let dep_res = InstallVanillaTask::execute_with_dependency_cleanup(
            versions_dir.clone(),
            cache_root.clone(),
            &dep_dir,
            "1.20.1",
            true,
            || InstallVanillaTask::handle_post_download_cancellation(&dep_dir, true),
        )
        .await;
        assert!(dep_res.is_err());
        assert!(dep_dir.exists());
        assert!(dep_dir.join("1.20.1.json").exists());
        assert!(dep_dir.join("1.20.1.jar").exists());
        let recovered_cfg: crate::core::launcher::InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(dep_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            recovered_cfg.status,
            crate::core::launcher::InstanceStatus::Ready
        );

        // 2. Unreferenced dependency cache (1.19.4) -> removed on cancellation
        let unreferenced_dep_dir = cache_root.join("1.19.4");
        tokio::fs::create_dir_all(&unreferenced_dep_dir)
            .await
            .unwrap();
        tokio::fs::write(
            unreferenced_dep_dir.join("1.19.4.json"),
            r#"{"id":"1.19.4"}"#,
        )
        .await
        .unwrap();
        tokio::fs::write(unreferenced_dep_dir.join("1.19.4.jar"), b"jar bytes")
            .await
            .unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &unreferenced_dep_dir.join("dlml.json"),
            &installing_cfg,
        )
        .await
        .unwrap();

        let unref_res = InstallVanillaTask::execute_with_dependency_cleanup(
            versions_dir.clone(),
            cache_root.clone(),
            &unreferenced_dep_dir,
            "1.19.4",
            true,
            || InstallVanillaTask::handle_post_download_cancellation(&unreferenced_dep_dir, true),
        )
        .await;
        assert!(unref_res.is_err());
        assert!(!unreferenced_dep_dir.exists());

        // 3. Non-dependency instance (is_dep = false) -> removed directly on post-download cancellation
        let standalone_dir = versions_dir.join("standalone-1.20.1");
        tokio::fs::create_dir_all(&standalone_dir).await.unwrap();
        tokio::fs::write(
            standalone_dir.join("standalone-1.20.1.json"),
            r#"{"id":"standalone-1.20.1"}"#,
        )
        .await
        .unwrap();
        let standalone_res = InstallVanillaTask::execute_with_dependency_cleanup(
            versions_dir.clone(),
            cache_root.clone(),
            &standalone_dir,
            "standalone-1.20.1",
            false,
            || InstallVanillaTask::handle_post_download_cancellation(&standalone_dir, false),
        )
        .await;
        assert!(standalone_res.is_err());
        assert!(!standalone_dir.exists());

        // 4. Pre-created incomplete referenced cache (only dlml.json Installing) that completes json+jar before cancellation -> preserved & reset to Ready
        let modded_1204_dir = versions_dir.join("modded-1.20.4");
        tokio::fs::create_dir_all(&modded_1204_dir).await.unwrap();
        tokio::fs::write(
            modded_1204_dir.join("modded-1.20.4.json"),
            r#"{"id":"modded-1.20.4","inheritsFrom":"1.20.4"}"#,
        )
        .await
        .unwrap();

        let precreated_dep_dir = cache_root.join("1.20.4");
        tokio::fs::create_dir_all(&precreated_dep_dir).await.unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &precreated_dep_dir.join("dlml.json"),
            &installing_cfg,
        )
        .await
        .unwrap();

        let retry_res = InstallVanillaTask::execute_with_dependency_cleanup(
            versions_dir,
            cache_root,
            &precreated_dep_dir,
            "1.20.4",
            true,
            || async {
                tokio::fs::write(precreated_dep_dir.join("1.20.4.json"), r#"{"id":"1.20.4"}"#)
                    .await
                    .unwrap();
                tokio::fs::write(precreated_dep_dir.join("1.20.4.jar"), b"jar bytes")
                    .await
                    .unwrap();
                InstallVanillaTask::handle_post_download_cancellation(&precreated_dep_dir, true).await
            },
        )
        .await;
        assert!(retry_res.is_err());
        assert!(precreated_dep_dir.exists());
        assert!(precreated_dep_dir.join("1.20.4.json").exists());
        assert!(precreated_dep_dir.join("1.20.4.jar").exists());
        let recovered_1204_cfg: crate::core::launcher::InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(precreated_dep_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            recovered_1204_cfg.status,
            crate::core::launcher::InstanceStatus::Ready
        );
    }
}
