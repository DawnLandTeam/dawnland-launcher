#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(unused_variables)]
//! Fabric Mod Loader Integration
//! Provides commands for fetching available Fabric loaders and installing Fabric instances.

use crate::core::mojang::{get_minecraft_base, InstallVanillaTask, VanillaInstallOptions};
use crate::core::task::{ExecutableTask, TaskContext, TaskError, TaskManager, TaskType};
use crate::core::utils::compare_versions;
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

// ============ Fabric API Types ============

/// Root response from Fabric Meta API for loader versions.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FabricLoaderResponse {
    loader: FabricLoaderData,
}

/// The actual loader data from the API response.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FabricLoaderData {
    version: String,
    build: Option<i32>,
    maven: Option<String>,
    #[serde(default)]
    stable: bool,
}

/// Response to frontend: separated stable and unstable versions
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricLoaderList {
    pub stable: Vec<String>,
    pub unstable: Vec<String>,
}

// ============ Constants ============

const FABRIC_META_BASE: &str = "https://meta.fabricmc.net/v2";

// ============ Tauri Commands ============

/// Get available Fabric Loader versions for a given Minecraft version.
/// Returns stable versions first, then unstable versions.
#[tauri::command]
pub async fn get_fabric_loaders(mc_version: String) -> Result<FabricLoaderList, AppError> {
    tracing::debug!("Fetching Fabric loaders for Minecraft {}", mc_version);

    let client = crate::core::utils::get_http_client();

    let settings = crate::core::settings::get_launcher_settings_sync();
    let url = format!("{}/versions/loader/{}", FABRIC_META_BASE, mc_version);
    let url = crate::core::settings::replace_download_url(&url, &settings.download_source);

    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch Fabric loaders: {}", e))?;

    if !response.status().is_success() {
        return Err(format!("Fabric loaders request failed: {}", response.status()).into());
    }

    let loaders: Vec<FabricLoaderResponse> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse Fabric loader response: {}", e))?;

    // Separate stable and unstable versions
    let mut stable_versions: Vec<String> = Vec::new();
    let mut unstable_versions: Vec<String> = Vec::new();

    for loader in &loaders {
        if loader.loader.stable {
            stable_versions.push(loader.loader.version.clone());
        } else {
            unstable_versions.push(loader.loader.version.clone());
        }
    }

    // Sort both lists: numerically descending (newest first)
    stable_versions.sort_by(|a, b| compare_versions(b, a));
    unstable_versions.sort_by(|a, b| compare_versions(b, a));

    tracing::debug!(
        "Found {} stable + {} unstable = {} total Fabric loader versions for MC {}",
        stable_versions.len(),
        unstable_versions.len(),
        stable_versions.len() + unstable_versions.len(),
        mc_version
    );

    Ok(FabricLoaderList {
        stable: stable_versions,
        unstable: unstable_versions,
    })
}

pub struct InstallFabricOptions {
    pub mc_version: String,
    pub fabric_version: String,
    pub custom_instance_name: String,
    pub is_dependency: Option<bool>,
    pub is_existing_instance: Option<bool>,
}

pub struct InstallFabricTask {
    pub options: InstallFabricOptions,
}

impl InstallFabricTask {
    pub fn get_sub_tasks() -> Vec<crate::core::task::state::SubTaskState> {
        let mut tasks = crate::core::mojang::InstallVanillaTask::get_sub_tasks();
        tasks.extend(vec![
            crate::core::task::state::SubTaskState {
                key: "resolve_loader".to_string(),
                name: "Fetch installer".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 5,
            },
            crate::core::task::state::SubTaskState {
                key: "download_loader_libs".to_string(),
                name: "Download loader libraries".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 45,
            },
            crate::core::task::state::SubTaskState {
                key: "install_fabric_api".to_string(),
                name: "Install Fabric API".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 10,
            },
        ]);
        tasks
    }
}

#[async_trait::async_trait]
impl ExecutableTask for InstallFabricTask {
    async fn execute(&self, ctx: TaskContext) -> Result<(), TaskError> {
        let is_existing = self.options.is_existing_instance.unwrap_or(false);
        let is_dep = self.options.is_dependency.unwrap_or(false);
        let custom_instance_name = &self.options.custom_instance_name;
        if !is_dep {
            if let Some(running_state) =
                ctx.app_handle.try_state::<crate::core::launcher::RunningInstances>()
            {
                if running_state.is_instance_running(custom_instance_name).await {
                    return Err(TaskError::ExecutionError("GAME_IS_RUNNING".to_string()));
                }
            }
        }
        let base_dir = get_minecraft_base();
        let cache_root = crate::core::mojang::get_dawnland_cache();
        let instance_dir = if is_dep {
            cache_root.join(custom_instance_name)
        } else {
            base_dir.join("versions").join(custom_instance_name)
        };
        let json_bak = instance_dir.join(format!("{}.json.bak", custom_instance_name));
        let config_bak = instance_dir.join("dlml.json.bak");

        crate::core::mod_loader::execute_loader_install_with_rollback(
            crate::core::mod_loader::LoaderRollbackContext {
                loader_label: "Fabric",
                versions_dir: base_dir.join("versions"),
                cache_root,
                instance_dir: &instance_dir,
                instance_id: custom_instance_name,
                is_existing,
                is_dep,
                json_bak: &json_bak,
                config_bak: &config_bak,
            },
            || ctx.is_cancelled(),
            || self.execute_inner(&ctx, &instance_dir, &json_bak, &config_bak),
        )
        .await
    }
}

impl InstallFabricTask {
    async fn execute_inner(
        &self,
        ctx: &TaskContext,
        instance_dir: &std::path::Path,
        json_bak: &std::path::Path,
        config_bak: &std::path::Path,
    ) -> Result<(), TaskError> {
        let mc_version = &self.options.mc_version;
        let fabric_version = &self.options.fabric_version;
        let custom_instance_name = &self.options.custom_instance_name;
        let is_dependency = self.options.is_dependency;
        tracing::info!(
            "Installing Fabric instance: {} (MC {} + Loader {})",
            custom_instance_name,
            mc_version,
            fabric_version
        );

        let is_dep = is_dependency.unwrap_or(false);

        // Define sub-tasks if running standalone
        if !is_dep && ctx.sub_task_key.is_none() {
            ctx.init_sub_tasks(Self::get_sub_tasks()).await;
        }

        let base_dir = get_minecraft_base();

        let _ = tokio::fs::create_dir_all(instance_dir).await;
        let is_existing = self.options.is_existing_instance.unwrap_or(false);
        if is_existing {
            let json_path = instance_dir.join(format!("{}.json", custom_instance_name));
            let config_path = instance_dir.join("dlml.json");
            if json_path.exists() {
                let _ = crate::core::fs_utils::copy_file_atomic(&json_path, json_bak).await;
            }
            if config_path.exists() {
                let _ = crate::core::fs_utils::copy_file_atomic(&config_path, config_bak).await;
            }

            crate::core::launcher::InstanceConfig::ensure_updating(instance_dir)
                .await
                .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        } else {
            crate::core::launcher::InstanceConfig::ensure_installing(
                instance_dir,
                self.options.is_dependency.unwrap_or(false),
            )
            .await
            .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        }

        let client = crate::core::utils::get_http_client();

        // Step 1: Check if base vanilla version is installed
        let dawnland_cache = crate::core::mojang::get_dawnland_cache();
        let settings = crate::core::settings::load_launcher_settings()
            .await
            .unwrap_or_default();
        let is_dep_val = is_dependency.unwrap_or(false);
        let should_flatten = !settings.enable_instance_inheritance;
        let effective_is_dep = is_dep_val || should_flatten;

        let base_version_dir = if effective_is_dep {
            dawnland_cache.join(mc_version)
        } else {
            base_dir.join("versions").join(mc_version)
        };
        let base_client_jar = base_version_dir.join(format!("{}.jar", mc_version));
        let base_version_json = base_version_dir.join(format!("{}.json", mc_version));

        if custom_instance_name != mc_version {
            ctx.manager
                .wait_for_instance(mc_version, Some(&ctx.id), &ctx.cancel_token)
                .await;
            if ctx.is_cancelled() {
                return Err(TaskError::ExecutionError(
                    "Installation cancelled by user".to_string(),
                ));
            }
        }

        if is_existing {
            let existing_jar = instance_dir.join(format!("{}.jar", custom_instance_name));
            let existing_json = instance_dir.join(format!("{}.json", custom_instance_name));
            let existing_json_bak = instance_dir.join(format!("{}.json.bak", custom_instance_name));
            let json_src = if existing_json.exists() {
                existing_json
            } else {
                existing_json_bak
            };

            let is_vanilla_src = if json_src.exists() {
                tokio::fs::read_to_string(&json_src)
                    .await
                    .map(|c| crate::core::mod_loader::is_pure_vanilla_json(&c, mc_version))
                    .unwrap_or(false)
            } else {
                false
            };

            if is_vanilla_src {
                if existing_jar.exists() && !base_client_jar.exists() {
                    let _ = crate::core::fs_utils::copy_file_atomic(&existing_jar, &base_client_jar).await;
                }
                if !base_version_json.exists() {
                    let _ = crate::core::fs_utils::copy_file_atomic(&json_src, &base_version_json).await;
                }
                let cache_mc_dir = dawnland_cache.join(mc_version);
                let cache_jar = cache_mc_dir.join(format!("{}.jar", mc_version));
                let cache_json = cache_mc_dir.join(format!("{}.json", mc_version));
                if existing_jar.exists() && !cache_jar.exists() {
                    let _ = crate::core::fs_utils::copy_file_atomic(&existing_jar, &cache_jar).await;
                }
                if !cache_json.exists() {
                    let _ = crate::core::fs_utils::copy_file_atomic(&json_src, &cache_json).await;
                }
            }
        }

        let base_is_pure_vanilla = if base_version_json.exists() {
            tokio::fs::read_to_string(&base_version_json)
                .await
                .map(|c| crate::core::mod_loader::is_pure_vanilla_json(&c, mc_version))
                .unwrap_or(false)
        } else {
            false
        };

        if !base_client_jar.exists() || !base_is_pure_vanilla {
            // Need to install base vanilla version first
            tracing::info!(
                "Base Minecraft {} not installed, installing first...",
                mc_version
            );

            ctx.update_progress(0, 0, "Fetching Minecraft version manifest...")
                .await;

            // Get version JSON URL from Mojang
            let manifest_url = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
            let settings = crate::core::settings::get_launcher_settings_sync();
            let manifest_url = crate::core::settings::replace_download_url(
                manifest_url,
                &settings.download_source,
            );

            let manifest_resp = ctx
                .cancellable(
                    client
                        .get(&manifest_url)
                        .timeout(std::time::Duration::from_secs(15))
                        .send(),
                )
                .await?
                .map_err(|e| {
                    TaskError::ExecutionError(format!("Failed to download version JSON: {}", e))
                })?
                .error_for_status()
                .map_err(|e| {
                    TaskError::ExecutionError(format!("HTTP error downloading version JSON: {}", e))
                })?;
            let manifest: serde_json::Value = ctx
                .cancellable(manifest_resp.json())
                .await?
                .map_err(|e| {
                    TaskError::ExecutionError(format!("Failed to parse version manifest: {}", e))
                })?;

            // Find the version URL for requested mc_version
            let version_url = manifest["versions"]
                .as_array()
                .and_then(|versions| {
                    versions
                        .iter()
                        .find(|v| v["id"].as_str() == Some(mc_version))
                })
                .and_then(|v| v["url"].as_str())
                .ok_or_else(|| {
                    TaskError::ExecutionError(format!(
                        "Version {} not found in manifest",
                        mc_version
                    ))
                })?;

            let vanilla_task = InstallVanillaTask {
                options: VanillaInstallOptions {
                    version_id: mc_version.clone(),
                    version_json_url: version_url.to_string(),
                    custom_instance_name: None,
                    is_dependency: Some(effective_is_dep),
                },
            };
            vanilla_task.execute(ctx.clone()).await?;

            tracing::info!("Base vanilla {} installed successfully", mc_version);
        } else {
            tracing::debug!("Base Minecraft {} already installed, skipping", mc_version);
            ctx.with_sub_task("download_vanilla_json")
                .update_progress(100, 100, "Skipped (Already exists)")
                .await;
            ctx.with_sub_task("download_vanilla_libs")
                .update_progress(100, 100, "Skipped (Already exists)")
                .await;
            ctx.with_sub_task("download_vanilla_assets")
                .update_progress(100, 100, "Skipped (Already exists)")
                .await;
            ctx.with_sub_task("download_vanilla_client")
                .update_progress(100, 100, "Skipped (Already exists)")
                .await;
        }

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        let ctx_resolve = ctx.with_sub_task("resolve_loader");

        if !is_dep {
            ctx.set_total_steps(2).await;
            // Step 2: Install Fabric profile
            ctx_resolve
                .update_progress(0, 100, "Fetching Fabric profile...")
                .await;
        } else {
            ctx_resolve
                .update_progress(0, 100, "Fetching Fabric profile...")
                .await;
        }

        // Fetch Fabric profile JSON
        let fabric_url = format!(
            "{}/versions/loader/{}/{}/profile/json",
            FABRIC_META_BASE, mc_version, fabric_version
        );
        let settings = crate::core::settings::get_launcher_settings_sync();
        let fabric_url =
            crate::core::settings::replace_download_url(&fabric_url, &settings.download_source);

        tracing::debug!("Fetching Fabric profile from: {}", fabric_url);

        let profile_resp = ctx
            .cancellable(client.get(&fabric_url).send())
            .await?
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to download Fabric profile: {}", e))
            })?
            .error_for_status()
            .map_err(|e| {
                TaskError::ExecutionError(format!("HTTP error downloading Fabric profile: {}", e))
            })?;
        let profile_json = ctx
            .cancellable(profile_resp.text())
            .await?
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to read Fabric profile: {}", e))
            })?;

        // Parse and modify the profile
        let mut profile: serde_json::Value = serde_json::from_str(&profile_json).map_err(|e| {
            TaskError::ExecutionError(format!("Failed to parse Fabric profile JSON: {}", e))
        })?;

        // Modify id and set inheritsFrom
        if let Some(obj) = profile.as_object_mut() {
            obj.insert("id".to_string(), serde_json::json!(custom_instance_name));

            let settings = crate::core::settings::load_launcher_settings()
                .await
                .unwrap_or_default();
            if !settings.enable_instance_inheritance || custom_instance_name == mc_version {
                crate::core::utils::flatten_instance_json_recursive(mc_version, obj)
                    .await
                    .map_err(TaskError::ExecutionError)?;
                obj.remove("inheritsFrom");
                obj.insert("clientVersion".to_string(), serde_json::json!(mc_version));

                // Any failures are logged but do not fail the overall task.
                let parent_jar = base_version_dir.join(format!("{}.jar", mc_version));
                let dest_jar = instance_dir.join(format!("{}.jar", custom_instance_name));
                crate::core::utils::copy_jar_if_exists_with_logging(&parent_jar, &dest_jar).await;
            } else {
                obj.insert("inheritsFrom".to_string(), serde_json::json!(mc_version));
            }

            // Update logging file reference
            if let Some(logging) = obj.get_mut("logging") {
                if let Some(log_obj) = logging.as_object_mut() {
                    if let Some(client) = log_obj.get_mut("client") {
                        if let Some(c_obj) = client.as_object_mut() {
                            if let Some(file) = c_obj.get_mut("file") {
                                if let Some(file_obj) = file.as_object_mut() {
                                    let log_id = format!("{}-client", mc_version);
                                    file_obj.insert("id".to_string(), serde_json::json!(log_id));
                                }
                            }
                        }
                    }
                }
            }
        }

        // Save Fabric profile
        let version_dir = instance_dir;

        tokio::fs::create_dir_all(version_dir).await.map_err(|e| {
            TaskError::ExecutionError(format!("Failed to create version directory: {}", e))
        })?;

        let version_json_path = version_dir.join(format!("{}.json", custom_instance_name));
        let updated_json = serde_json::to_string_pretty(&profile).map_err(|e| {
            TaskError::ExecutionError(format!("Failed to serialize Fabric profile: {}", e))
        })?;

        crate::core::fs_utils::write_file_atomic(&version_json_path, updated_json.as_bytes())
            .await
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to write Fabric profile: {}", e))
            })?;

        tracing::debug!("Saved Fabric profile to: {:?}", version_json_path);

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        ctx_resolve
            .update_progress(100, 100, "Fabric profile resolved")
            .await;

        // Step 3: Download Fabric libraries
        let ctx_libs = ctx.with_sub_task("download_loader_libs");

        ctx_libs
            .update_progress(0, 0, "Resolving Fabric libraries...")
            .await;

        let libraries: &[serde_json::Value] =
            match profile.get("libraries").and_then(|l| l.as_array()) {
                Some(libs) => libs,
                None => &[],
            };

        let mut tasks: Vec<crate::downloader::DownloadTask> = Vec::new();

        for lib in libraries {
            // Use the helper function that handles both Mojang format and Maven coordinates
            if let Some((download_url, relative_path)) =
                crate::core::mojang::get_library_download_info_from_json(lib)
            {
                let dest = base_dir.join("libraries").join(&relative_path);
                let replaced_url = crate::core::settings::replace_download_url(
                    &download_url,
                    &settings.download_source,
                );
                tracing::trace!(
                    "Added Fabric library: {} -> {}",
                    relative_path,
                    replaced_url
                );
                tasks.push(crate::downloader::DownloadTask::new(
                    replaced_url,
                    dest.to_string_lossy().to_string(),
                    None, // SHA1 not available for Maven coordinates
                    None,
                ));
            }
        }

        let total_tasks = tasks.len();
        tracing::info!("Resolved {} Fabric library files", total_tasks);

        if !tasks.is_empty() {
            crate::downloader::run_batch_download_task(tasks, ctx_libs)
                .await
                .map_err(TaskError::ExecutionError)?;
        }

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        if !is_dependency.unwrap_or(false) {
            crate::core::launcher::apply_global_game_settings(version_dir).await;

            // Step 4: Auto-install Fabric API
            auto_install_fabric_api(
                version_dir,
                mc_version,
                custom_instance_name,
                ctx.with_sub_task("install_fabric_api"),
            )
            .await;
        } else {
            ctx.with_sub_task("install_fabric_api")
                .update_progress(100, 100, "Skipped (Dependency)")
                .await;
        }

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        // Step 5: Update dlml.json config atomically
        crate::core::launcher::update_instance_config(version_dir, |config| {
            config.hidden = is_dependency.unwrap_or(false);
            config.loader_type = Some(crate::models::instance::LoaderType::Fabric);
            config.loader_version = Some(fabric_version.clone());
            config.mc_version = Some(mc_version.clone());
            config.set_status(crate::core::launcher::InstanceStatus::Ready);
        })
        .await
        .map_err(TaskError::ExecutionError)?;

        tracing::debug!("Updated instance config in: {:?}", version_dir);

        if self.options.is_existing_instance.unwrap_or(false) {
            crate::core::cache::trigger_auto_gc(ctx.app_handle.clone());
        }

        // Emit complete
        ctx.update_progress(100, 100, "Complete").await;

        tracing::info!(
            "Fabric instance '{}' installed successfully!",
            custom_instance_name
        );
        Ok(())
    }
}

/// Check if Fabric API is already installed in the instance
async fn is_fabric_api_installed(instance_dir: &std::path::Path) -> bool {
    let mods_dir = instance_dir.join("mods");
    if let Ok(mut entries) = tokio::fs::read_dir(&mods_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if (name.starts_with("fabric-api") || name.starts_with("fabric_api"))
                && (name.ends_with(".jar") || name.ends_with(".disable"))
            {
                return true;
            }
        }
    }

    let assets_path = instance_dir.join("assets.json");
    if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
        if let Ok(manifest) = serde_json::from_str::<crate::models::instance::AssetManifest>(&content) {
            for (path_key, record) in &manifest.assets {
                if let Some(pid) = &record.project_id {
                    let pid_lower = pid.to_lowercase();
                    if pid_lower == "fabric-api" || pid == "p7dr8msh" || pid == "P7dR8mSH" || pid == "306612" {
                        let full_path = instance_dir.join(path_key);
                        if full_path.exists() {
                            return true;
                        }
                    }
                }
            }
        }
    }

    false
}

/// Automatically resolve, download, and register Fabric API for a Fabric instance
async fn auto_install_fabric_api(
    instance_dir: &std::path::Path,
    mc_version: &str,
    instance_name: &str,
    ctx_api: TaskContext,
) {
    if ctx_api.is_cancelled() {
        return;
    }

    ctx_api
        .update_progress(0, 100, "Checking Fabric API...")
        .await;

    let mods_dir = instance_dir.join("mods");
    if let Err(e) = tokio::fs::create_dir_all(&mods_dir).await {
        tracing::warn!("Failed to create mods directory: {}", e);
        ctx_api
            .update_progress(100, 100, "Skipped (Failed to create mods directory)")
            .await;
        return;
    }

    if is_fabric_api_installed(instance_dir).await {
        tracing::debug!(
            "Fabric API already installed in instance {}, skipping auto-install",
            instance_name
        );
        ctx_api
            .update_progress(100, 100, "Fabric API already installed")
            .await;
        return;
    }

    if ctx_api.is_cancelled() {
        return;
    }

    ctx_api
        .update_progress(10, 100, "Searching Fabric API...")
        .await;

    // 1. Search Modrinth
    let mod_file = match ctx_api
        .cancellable(crate::core::modrinth::get_modrinth_mod_files(
            "fabric-api".to_string(),
            mc_version.to_string(),
            vec!["fabric".to_string()],
        ))
        .await
    {
        Ok(Ok(files)) if !files.is_empty() => {
            let file = files
                .iter()
                .find(|f| f.release_type == "release")
                .unwrap_or(&files[0])
                .clone();
            Some((
                file,
                crate::models::instance::AssetSourceType::Modrinth,
                "P7dR8mSH".to_string(),
            ))
        }
        Err(_) => return,
        _ => None,
    };

    if ctx_api.is_cancelled() {
        return;
    }

    // 2. Search CurseForge as fallback
    let mod_file = if let Some(m) = mod_file {
        Some(m)
    } else {
        match ctx_api
            .cancellable(crate::core::curseforge::get_cf_mod_files(
                "306612".to_string(),
                mc_version.to_string(),
                vec!["fabric".to_string()],
            ))
            .await
        {
            Ok(Ok(files)) if !files.is_empty() => {
                let file = files
                    .iter()
                    .find(|f| f.release_type == "release")
                    .unwrap_or(&files[0])
                    .clone();
                Some((
                    file,
                    crate::models::instance::AssetSourceType::CurseForge,
                    "306612".to_string(),
                ))
            }
            Err(_) => return,
            _ => None,
        }
    };

    let (file, source_type, project_id) = match mod_file {
        Some(info) => info,
        None => {
            tracing::warn!(
                "Could not find compatible Fabric API for Minecraft version {}. Skipping Fabric API installation.",
                mc_version
            );
            ctx_api
                .update_progress(100, 100, "Fabric API not found (Skipped)")
                .await;
            return;
        }
    };

    if ctx_api.is_cancelled() {
        return;
    }

    let safe_filename = std::path::Path::new(&file.filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&file.filename);
    let dest = mods_dir.join(safe_filename);
    let rel_path_str = format!("mods/{}", safe_filename);

    if !dest.starts_with(&mods_dir) {
        tracing::warn!("Target path escapes mods directory: {:?}", dest);
        return;
    }

    ctx_api
        .update_progress(20, 100, &format!("Downloading {}...", safe_filename))
        .await;

    let dl_task = crate::downloader::DownloadTask::new(
        file.download_url.clone(),
        dest.to_string_lossy().to_string(),
        file.hash.clone(),
        file.file_size,
    );

    if let Err(e) = crate::downloader::run_batch_download_task(vec![dl_task], ctx_api.clone()).await {
        let _ = tokio::fs::remove_file(&dest).await;
        if ctx_api.is_cancelled() {
            tracing::info!("Fabric API download cancelled by user");
            return;
        }
        tracing::warn!("Failed to download Fabric API: {}. Proceeding without it.", e);
        ctx_api
            .update_progress(100, 100, "Download failed (Skipped)")
            .await;
        return;
    }

    if ctx_api.is_cancelled() {
        let _ = tokio::fs::remove_file(&dest).await;
        tracing::info!("Fabric API installation cancelled by user before manifest update");
        return;
    }

    // Register into assets.json
    let record = crate::models::instance::AssetRecord {
        category: crate::models::instance::AssetCategory::Mod,
        source_type,
        project_id: Some(project_id),
        version_id: Some(file.id),
        download_url: Some(file.download_url),
        hash_sha1: file.hash,
        hash_sha512: None,
        size: file.file_size,
        enabled: true,
        managed_by_modpack: false,
        original_filename: Some(safe_filename.to_string()),
        original_rel_path: Some(rel_path_str.clone()),
        display_name_zh: None,
    };

    if let Err(e) = crate::core::manager::save_asset_to_manifest(instance_name, rel_path_str, record).await {
        tracing::warn!("Failed to save Fabric API to manifest: {}", e);
    }

    ctx_api
        .update_progress(100, 100, "Fabric API installed")
        .await;
    tracing::info!(
        "Fabric API ({}) installed successfully for instance {}",
        safe_filename,
        instance_name
    );
}

/// Install a Fabric instance - automatically installs base vanilla first, then Fabric.
#[tauri::command]
pub async fn install_fabric_instance(
    mc_version: String,
    fabric_version: String,
    custom_instance_name: String,
    is_dependency: Option<bool>,
    app: AppHandle,
) -> Result<String, AppError> {
    if !crate::core::fs_utils::is_safe_single_name(&custom_instance_name)
        || !crate::core::fs_utils::is_safe_single_name(&mc_version)
    {
        return Err(crate::error::DawnlandError::Unknown(
            "Invalid instance name or Minecraft version".to_string(),
        )
        .into());
    }
    let task_manager = app.state::<TaskManager>().inner().clone();

    let Some(_startup_guard) = task_manager.try_start_instance_install(&custom_instance_name) else {
        return Err(crate::error::DawnlandError::Unknown(format!(
            "CONFLICTING_TASK:{}",
            custom_instance_name
        ))
        .into());
    };

    let is_dep = is_dependency.unwrap_or(false);
    if !is_dep {
        if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
            if running_state.is_instance_running(&custom_instance_name).await {
                return Err(crate::error::DawnlandError::Unknown("GAME_IS_RUNNING".to_string()).into());
            }
        }
    }

    if task_manager.is_instance_busy(&custom_instance_name).await {
        return Err(crate::error::DawnlandError::Unknown(format!(
            "CONFLICTING_TASK:{}",
            custom_instance_name
        ))
        .into());
    }

    if let Ok(all_tasks) = task_manager.load_history().await {
        for t in all_tasks {
            if t.status.is_active()
                && t.task_type
                    .instance_id()
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&custom_instance_name))
            {
                return Err(crate::error::DawnlandError::Unknown(format!(
                    "CONFLICTING_TASK:{}",
                    t.task_type.name()
                ))
                .into());
            }
        }
    }

    // Pre-create instance directory and dlml.json synchronously so frontend can detect it immediately
    let base_dir = crate::core::mojang::get_minecraft_base();
    let instance_dir = if is_dep {
        crate::core::mojang::get_dawnland_cache().join(&custom_instance_name)
    } else {
        base_dir.join("versions").join(&custom_instance_name)
    };
    let (dir_existed, config_existed, previous_status) =
        crate::core::launcher::prepare_fresh_install_dir(
            &instance_dir,
            &custom_instance_name,
            is_dep,
        )
        .await
        .map_err(crate::error::DawnlandError::Unknown)?;

    let task = InstallFabricTask {
        options: InstallFabricOptions {
            mc_version: mc_version.clone(),
            fabric_version: fabric_version.clone(),
            custom_instance_name: custom_instance_name.clone(),
            is_dependency,
            is_existing_instance: None,
        },
    };

    let task_id = match task_manager
        .spawn_task(
            TaskType::InstallFabric {
                mc_version: mc_version.clone(),
                fabric_version: fabric_version.clone(),
                custom_instance_name: custom_instance_name.clone(),
                is_dependency,
            },
            task,
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            crate::core::launcher::rollback_precreated_instance_status(
                &instance_dir,
                dir_existed,
                config_existed,
                false,
                previous_status,
            )
            .await;
            return Err(format!("Failed to spawn task: {}", e).into());
        }
    };

    Ok(task_id)
}

/// Check if a base Minecraft version is installed (has client.jar).
#[tauri::command]
pub async fn check_vanilla_installed(mc_version: String) -> Result<bool, AppError> {
    let base_dir = get_minecraft_base();
    let client_jar = base_dir
        .join("versions")
        .join(&mc_version)
        .join(format!("{}.jar", mc_version));

    let installed = client_jar.exists();
    tracing::info!("Vanilla {} installed: {}", mc_version, installed);
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_fabric_loader_response() {
        let json = r#"[
            {
                "loader": {
                    "separator": ".",
                    "build": 1,
                    "maven": "net.fabricmc:fabric-loader:0.15.7",
                    "version": "0.15.7",
                    "stable": true
                }
            },
            {
                "loader": {
                    "separator": ".",
                    "build": 2,
                    "maven": "net.fabricmc:fabric-loader:0.15.8-beta.1",
                    "version": "0.15.8-beta.1",
                    "stable": false
                }
            }
        ]"#;

        let responses: Vec<FabricLoaderResponse> = serde_json::from_str(json).unwrap();
        assert_eq!(responses.len(), 2);

        let stable = &responses[0].loader;
        assert_eq!(stable.version, "0.15.7");
        assert!(stable.stable);
        assert_eq!(stable.build, Some(1));
        assert_eq!(
            stable.maven.as_ref().unwrap(),
            "net.fabricmc:fabric-loader:0.15.7"
        );

        let unstable = &responses[1].loader;
        assert_eq!(unstable.version, "0.15.8-beta.1");
        assert!(!unstable.stable);
    }

    #[test]
    fn test_fabric_subtasks_contain_fabric_api() {
        let subtasks = InstallFabricTask::get_sub_tasks();
        let api_task = subtasks.iter().find(|t| t.key == "install_fabric_api");
        assert!(api_task.is_some(), "install_fabric_api subtask should exist");
        let api_task = api_task.unwrap();
        assert_eq!(api_task.name, "Install Fabric API");
    }

    #[tokio::test]
    async fn test_is_fabric_api_installed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let instance_dir = temp_dir.path();

        // 1. Initially false
        assert!(!is_fabric_api_installed(instance_dir).await);

        // 2. Detected when fabric-api jar in mods/
        let mods_dir = instance_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await.unwrap();
        let jar_path = mods_dir.join("fabric-api-0.92.2+1.20.1.jar");
        tokio::fs::write(&jar_path, b"dummy jar").await.unwrap();
        assert!(is_fabric_api_installed(instance_dir).await);

        // 3. Detected when fabric-api is disabled
        tokio::fs::remove_file(&jar_path).await.unwrap();
        let disabled_path = mods_dir.join("fabric-api-0.92.2+1.20.1.jar.disable");
        tokio::fs::write(&disabled_path, b"dummy jar").await.unwrap();
        assert!(is_fabric_api_installed(instance_dir).await);

        // 4. Detected via assets.json
        tokio::fs::remove_file(&disabled_path).await.unwrap();
        assert!(!is_fabric_api_installed(instance_dir).await);

        let custom_mod_path = mods_dir.join("my-custom-name.jar");
        tokio::fs::write(&custom_mod_path, b"dummy jar").await.unwrap();

        let mut manifest = crate::models::instance::AssetManifest::default();
        manifest.assets.insert(
            "mods/my-custom-name.jar".to_string(),
            crate::models::instance::AssetRecord {
                category: crate::models::instance::AssetCategory::Mod,
                source_type: crate::models::instance::AssetSourceType::Modrinth,
                project_id: Some("P7dR8mSH".to_string()),
                version_id: None,
                download_url: None,
                hash_sha1: None,
                hash_sha512: None,
                size: None,
                enabled: true,
                managed_by_modpack: false,
                original_filename: Some("my-custom-name.jar".to_string()),
                original_rel_path: Some("mods/my-custom-name.jar".to_string()),
                display_name_zh: None,
            },
        );
        let manifest_content = serde_json::to_string(&manifest).unwrap();
        tokio::fs::write(instance_dir.join("assets.json"), manifest_content).await.unwrap();
        assert!(is_fabric_api_installed(instance_dir).await);
    }

    #[tokio::test]
    async fn test_fabric_dependency_failure_triggers_cleanup_or_preservation() {
        let dir = tempfile::tempdir().unwrap();
        let versions_dir = dir.path().join("versions");
        let cache_root = dir.path().join("cache");
        let mut installing_cfg = crate::core::launcher::InstanceConfig {
            hidden: true,
            ..Default::default()
        };
        installing_cfg.set_status(crate::core::launcher::InstanceStatus::Installing);

        // 1. Download error on incomplete Fabric dependency cache -> removed cleanly
        let incomplete_id = "fabric-loader-0.15.7-1.20.1";
        let incomplete_dir = cache_root.join(incomplete_id);
        tokio::fs::create_dir_all(&incomplete_dir).await.unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &incomplete_dir.join("dlml.json"),
            &installing_cfg,
        )
        .await
        .unwrap();

        let json_bak_1 = incomplete_dir.join(format!("{}.json.bak", incomplete_id));
        let config_bak_1 = incomplete_dir.join("dlml.json.bak");
        let err_res = crate::core::mod_loader::execute_loader_install_with_rollback(
            crate::core::mod_loader::LoaderRollbackContext {
                loader_label: "Fabric",
                versions_dir: versions_dir.clone(),
                cache_root: cache_root.clone(),
                instance_dir: &incomplete_dir,
                instance_id: incomplete_id,
                is_existing: false,
                is_dep: true,
                json_bak: &json_bak_1,
                config_bak: &config_bak_1,
            },
            || false,
            || async {
                Err(TaskError::ExecutionError(
                    "Failed to download Fabric libraries".to_string(),
                ))
            },
        )
        .await;
        assert!(err_res.is_err());
        assert!(!incomplete_dir.exists());

        // 2. Cancellation/error on complete referenced Fabric dependency cache -> preserved & reset to Ready
        let complete_id = "fabric-loader-0.15.8-1.20.1";
        let complete_dir = cache_root.join(complete_id);
        tokio::fs::create_dir_all(&complete_dir).await.unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &complete_dir.join("dlml.json"),
            &installing_cfg,
        )
        .await
        .unwrap();
        tokio::fs::write(
            complete_dir.join(format!("{}.json", complete_id)),
            format!(r#"{{"id":"{}","inheritsFrom":"1.20.1"}}"#, complete_id),
        )
        .await
        .unwrap();

        let modpack_dir = versions_dir.join("modpack-fabric");
        tokio::fs::create_dir_all(&modpack_dir).await.unwrap();
        tokio::fs::write(
            modpack_dir.join("modpack-fabric.json"),
            format!(r#"{{"id":"modpack-fabric","inheritsFrom":"{}"}}"#, complete_id),
        )
        .await
        .unwrap();

        let json_bak_2 = complete_dir.join(format!("{}.json.bak", complete_id));
        let config_bak_2 = complete_dir.join("dlml.json.bak");
        let cancel_res = crate::core::mod_loader::execute_loader_install_with_rollback(
            crate::core::mod_loader::LoaderRollbackContext {
                loader_label: "Fabric",
                versions_dir,
                cache_root,
                instance_dir: &complete_dir,
                instance_id: complete_id,
                is_existing: false,
                is_dep: true,
                json_bak: &json_bak_2,
                config_bak: &config_bak_2,
            },
            || true,
            || async {
                Err(TaskError::ExecutionError(
                    "Installation cancelled by user".to_string(),
                ))
            },
        )
        .await;
        assert!(cancel_res.is_err());
        assert!(complete_dir.exists());
        let recovered_cfg: crate::core::launcher::InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(complete_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            recovered_cfg.status,
            crate::core::launcher::InstanceStatus::Ready
        );
    }
}
