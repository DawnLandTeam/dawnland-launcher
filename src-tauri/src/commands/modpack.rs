use crate::core::curseforge::get_cf_files_batch;
use crate::core::fabric::{InstallFabricOptions, InstallFabricTask};
use crate::core::forge::{InstallForgeOptions, InstallForgeTask};
use crate::core::modpack::{copy_overrides, copy_overrides_with_progress, extract_zip, parse_modpack_manifest, ModpackType};
use crate::core::mojang::{get_minecraft_base, InstallVanillaTask, VanillaInstallOptions};
use crate::core::task::{ExecutableTask, TaskContext, TaskError, TaskManager, TaskType};
use crate::downloader::{run_batch_download_task, DownloadTask};
use crate::error::{AppError, DawnlandError};
use futures_util::StreamExt;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

// ==========================================
// TASKS
// ==========================================

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct SubTasksInitialized;

#[derive(serde::Serialize, serde::Deserialize)]
struct ModpackResumeContext {
    mc_version: String,
    loader: String,
    tasks: Vec<DownloadTask>,
    overrides_folder: String,
    modpack_version: String,
    modpack_type: String,
}

pub struct InstallModpackOptions {
    pub zip_path: String,
    pub instance_name: String,
    pub is_update: bool,
    pub project_id: Option<String>,
    pub server_id: Option<String>,
    pub pack_version_id: Option<String>,
    pub pack_file_name: Option<String>,
}

async fn protect_existing_instance(instance_dir: &std::path::Path) -> Result<(), String> {
    crate::core::launcher::InstanceConfig::ensure_updating(instance_dir).await
}

fn determine_asset_category(rel_path_str: &str) -> crate::models::instance::AssetCategory {
    if rel_path_str.starts_with("resourcepacks/") {
        crate::models::instance::AssetCategory::ResourcePack
    } else if rel_path_str.starts_with("shaderpacks/") {
        crate::models::instance::AssetCategory::ShaderPack
    } else if rel_path_str.starts_with("saves/") {
        crate::models::instance::AssetCategory::Save
    } else if rel_path_str.starts_with("datapacks/") {
        crate::models::instance::AssetCategory::Datapack
    } else {
        crate::models::instance::AssetCategory::Mod
    }
}

pub struct InstallModpackTask {
    pub options: InstallModpackOptions,
}

impl InstallModpackTask {
    pub fn get_sub_tasks() -> Vec<crate::core::task::state::SubTaskState> {
        vec![
            crate::core::task::state::SubTaskState {
                key: "extract_modpack".to_string(),
                name: "Extract modpack archive".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 5,
            },
            crate::core::task::state::SubTaskState {
                key: "resolve_mods".to_string(),
                name: "Resolve mod downloads".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 5,
            },
            crate::core::task::state::SubTaskState {
                key: "download_mods".to_string(),
                name: "Download mods".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 50,
            },
            crate::core::task::state::SubTaskState {
                key: "apply_overrides".to_string(),
                name: "Apply overrides".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 5,
            },
        ]
    }
}

#[async_trait::async_trait]
impl ExecutableTask for InstallModpackTask {
    async fn execute(&self, ctx: TaskContext) -> Result<(), TaskError> {
        let zip_path = &self.options.zip_path;
        let instance_name = &self.options.instance_name;
        if !crate::core::fs_utils::is_safe_single_name(instance_name) {
            return Err(TaskError::ExecutionError(format!(
                "Invalid instance name: {}",
                instance_name
            )));
        }
        let is_update = self.options.is_update;
        let project_id = &self.options.project_id;

        let instance_lock = crate::core::drop_install::get_instance_lock(instance_name);
        let _instance_guard = instance_lock.lock().await;

        tracing::info!(
            "Starting modpack installation: {} -> {}",
            zip_path,
            instance_name
        );

        let base_dir = get_minecraft_base();
        let temp_dir = base_dir
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(".dawnland")
            .join("temp")
            .join(&ctx.id);
        let instance_dir = base_dir.join("versions").join(instance_name);
        let has_assets_json = instance_dir.join("assets.json").exists();
        let json_path = instance_dir.join(format!("{}.json", instance_name));
        let has_version_json = json_path.exists();

        let _ = tokio::fs::create_dir_all(&instance_dir).await;
        macro_rules! check_not_running {
            () => {
                if let Some(running_state) = ctx.app_handle.try_state::<crate::core::launcher::RunningInstances>() {
                    if running_state.is_instance_running(instance_name).await {
                        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                        return Err(TaskError::ExecutionError("GAME_IS_RUNNING".to_string()));
                    }
                }
            };
        }

        check_not_running!();
        if is_update {
            protect_existing_instance(&instance_dir)
                .await
                .map_err(TaskError::ExecutionError)?;
        } else {
            crate::core::launcher::InstanceConfig::ensure_installing(&instance_dir, false).await.map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        }

        macro_rules! check_cancel {
            () => {
                if ctx.is_cancelled() {
                    tracing::warn!("Modpack installation cancelled, cleaning up...");
                    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
                    return Err(TaskError::ExecutionError(
                        "Installation cancelled by user".to_string(),
                    ));
                }
            };
        }

        if ctx
            .get_context_data::<SubTasksInitialized>()
            .await
            .is_none()
        {
            ctx.init_sub_tasks(Self::get_sub_tasks()).await;
            ctx.set_context_data(&SubTasksInitialized).await;
        }

        // We no longer unconditionally wipe mods/ and resourcepacks/ here.
        // Doing so based merely on !has_assets_json risks deleting user data 
        // if they install over an existing manual instance or if assets.json is corrupted.
        // Safe overlays are preferred over catastrophic data loss.

        let (mc_version, loader, tasks, overrides_folder, modpack_version, modpack_type_str) =
            if let Some(context) = ctx.get_context_data::<ModpackResumeContext>().await {
                tracing::info!(
                    "Found resume context for task {}, skipping extraction and resolution",
                    ctx.id
                );
                (
                    context.mc_version,
                    context.loader,
                    context.tasks,
                    context.overrides_folder,
                    context.modpack_version,
                    context.modpack_type,
                )
            } else {
                let ctx_extract = ctx.with_sub_task("extract_modpack");
                // 1. Emit phase 1: Extracting
                ctx_extract
                    .update_progress(0, 100, "Extracting modpack archive...")
                    .await;

                check_not_running!();

                let zip = PathBuf::from(zip_path);
                let temp = temp_dir.clone();
                extract_zip(zip, temp)
                    .await
                    .map_err(|e| {
                        tracing::error!(target: "frontend", "Failed to extract modpack zip: {}", e);
                        TaskError::ExecutionError(e.to_string())
                    })?;

                ctx_extract
                    .update_progress(100, 100, "Extract complete")
                    .await;
                check_cancel!();

                // 2. Parse Manifest
                let ctx_resolve = ctx.with_sub_task("resolve_mods");
                ctx_resolve
                    .update_progress(0, 100, "Reading modpack manifest...")
                    .await;

                let modpack = parse_modpack_manifest(&temp_dir)
                    .await
                    .map_err(|e| {
                        tracing::error!(target: "frontend", "Failed to parse modpack manifest: {}", e);
                        TaskError::ExecutionError(e.to_string())
                    })?;

                let modpack_type_str = match &modpack {
                    ModpackType::CurseForge(_) => "CurseForge",
                    ModpackType::Modrinth(_) => "Modrinth",
                };

                let existing_assets_map: std::collections::HashMap<String, crate::models::instance::AssetRecord> = {
                    let assets_json_path = instance_dir.join("assets.json");
                    if assets_json_path.exists() {
                        tokio::fs::read_to_string(&assets_json_path)
                            .await
                            .ok()
                            .and_then(|c| serde_json::from_str::<crate::models::instance::AssetManifest>(&c).ok())
                            .map(|m| m.assets)
                            .unwrap_or_default()
                    } else {
                        std::collections::HashMap::new()
                    }
                };
                let naming_settings = crate::core::settings::get_launcher_settings().await;

                let (mc_version, loader, tasks, overrides_folder, modpack_version) = match modpack {
                    ModpackType::CurseForge(manifest) => {
                        ctx_resolve
                            .update_progress(0, 100, "Resolving CurseForge download links...")
                            .await;

                        let mc_version = manifest.minecraft.version.clone();
                        let loader = manifest
                            .minecraft
                            .mod_loaders
                            .first()
                            .map(|l| l.id.clone())
                            .unwrap_or_default();
                        let mp_version = manifest.version.clone();

                        let mut file_id_to_cf_pid: std::collections::HashMap<u32, u32> =
                            std::collections::HashMap::new();
                        let mut unique_cf_pids: std::collections::HashSet<i64> =
                            std::collections::HashSet::new();
                        for mf in &manifest.files {
                            file_id_to_cf_pid.insert(mf.file_id, mf.project_id);
                            unique_cf_pids.insert(mf.project_id as i64);
                        }

                        let file_ids: Vec<u32> = manifest.files.iter().map(|f| f.file_id).collect();

                        // Get URLs from Proxy
                        let resolved_files = get_cf_files_batch(file_ids)
                            .await
                            .map_err(TaskError::ExecutionError)?;

                        check_cancel!();

                        let cf_projects = crate::core::curseforge::get_cf_projects_batch(
                            unique_cf_pids.into_iter().collect(),
                        )
                        .await
                        .unwrap_or_default();
                        let cf_proj_map: std::collections::HashMap<String, crate::core::modrinth::UnifiedModProject> =
                            cf_projects.into_iter().map(|p| (p.project_id.clone(), p)).collect();

                        let lookup_specs: Vec<_> = resolved_files
                            .iter()
                            .map(|file| {
                                let cf_pid = file
                                    .id
                                    .parse::<u32>()
                                    .ok()
                                    .and_then(|fid| file_id_to_cf_pid.get(&fid).copied())
                                    .map(|p| p.to_string())
                                    .unwrap_or_default();
                                let proj = cf_proj_map.get(&cf_pid);
                                (
                                    cf_pid,
                                    proj.map(|p| p.slug.clone()),
                                    proj.map(|p| p.title.clone()),
                                )
                            })
                            .collect();

                        let specs_for_db = lookup_specs.clone();
                        let zh_lookups = tokio::task::spawn_blocking(move || {
                            let session = crate::core::translation::TranslationDb::open_default()
                                .and_then(|d| d.open_lookup_session())
                                .ok();
                            specs_for_db
                                .into_iter()
                                .map(|(pid, slug, title)| {
                                    session.as_ref().and_then(|s| {
                                        s.lookup(
                                            &crate::models::instance::AssetCategory::Mod,
                                            Some("curseforge"),
                                            if pid.is_empty() { None } else { Some(pid.as_str()) },
                                            slug.as_deref(),
                                            None,
                                            title.as_deref(),
                                        )
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .await
                        .unwrap_or_else(|_| vec![None; resolved_files.len()]);

                        let mut used_filenames: std::collections::HashSet<String> =
                            std::collections::HashSet::new();
                        let mut tasks = Vec::new();
                        for ((file, (cf_pid, slug_opt, title_opt)), zh_opt) in resolved_files
                            .into_iter()
                            .zip(lookup_specs)
                            .zip(zh_lookups)
                        {
                            if !crate::core::fs_utils::is_safe_single_name(&file.filename) {
                                tracing::warn!("Skipping unsafe CurseForge mod filename in modpack: {}", file.filename);
                                continue;
                            }

                            let orig_filename = file.filename.clone();
                            let orig_rel_path = format!("mods/{}", orig_filename);
                            let category = determine_asset_category(&orig_rel_path);

                            let mut final_enabled_name = plan_modpack_filename(
                                &naming_settings,
                                &category,
                                &orig_filename,
                                "curseforge",
                                slug_opt.as_deref(),
                                title_opt.as_deref(),
                                Some(&mc_version),
                                Some(&loader),
                                zh_opt.as_ref(),
                                &mut used_filenames,
                            );
                            if !crate::core::fs_utils::is_safe_single_name(&final_enabled_name) {
                                tracing::warn!(
                                    "Unsafe planned modpack filename '{}', falling back to original: {}",
                                    final_enabled_name,
                                    orig_filename
                                );
                                final_enabled_name = orig_filename.clone();
                            }
                            let final_rel_enabled = format!("mods/{}", final_enabled_name);
                            let is_disabled = is_modpack_asset_disabled(
                                &instance_dir,
                                &existing_assets_map,
                                &orig_rel_path,
                                &orig_filename,
                                &final_rel_enabled,
                            );

                            let disk_filename = if is_disabled {
                                format!("{}.disable", final_enabled_name)
                            } else {
                                final_enabled_name.clone()
                            };
                            let dest = instance_dir.join("mods").join(&disk_filename);
                            if !dest.starts_with(&instance_dir) {
                                tracing::warn!("Modpack destination path escapes instance directory: {:?}", dest);
                                continue;
                            }

                            let download_url_clone = file.download_url.clone();
                            let hash_clone = file.hash.clone();
                            let file_id_str = file.id.to_string();
                            let record_pid = if !cf_pid.is_empty() {
                                Some(cf_pid)
                            } else {
                                project_id.clone()
                            };
                            
                            tasks.push(DownloadTask::new(
                                file.download_url,
                                dest.to_string_lossy().to_string(),
                                file.hash,
                                file.file_size,
                            ).with_asset_record(
                                instance_name.clone(),
                                final_rel_enabled,
                                crate::models::instance::AssetRecord {
                                    category,
                                    source_type: crate::models::instance::AssetSourceType::CurseForge,
                                    project_id: record_pid,
                                    version_id: Some(file_id_str),
                                    download_url: Some(download_url_clone),
                                    hash_sha1: hash_clone,
                                    hash_sha512: None,
                                    size: file.file_size,
                                    enabled: !is_disabled,
                                    managed_by_modpack: true,
                                    original_filename: Some(orig_filename),
                                    original_rel_path: Some(orig_rel_path),
                                    display_name_zh: zh_opt.map(|l| l.zh_short_name),
                                }
                            ));
                        }

                        (mc_version, loader, tasks, manifest.overrides, mp_version)
                    }
                    ModpackType::Modrinth(manifest) => {
                        let mc_version = manifest.dependencies.minecraft.clone();
                        let mut loader = String::new();
                        if let Some(forge) = manifest.dependencies.forge {
                            loader = format!("forge-{}", forge);
                        } else if let Some(fabric) = manifest.dependencies.fabric_loader {
                            loader = format!("fabric-{}", fabric);
                        } else if let Some(neoforge) = manifest.dependencies.neoforge {
                            loader = format!("neoforge-{}", neoforge);
                        }
                        let mp_version = manifest.version_id.clone();

                        let all_sha1s: Vec<String> = manifest
                            .files
                            .iter()
                            .filter_map(|f| f.hashes.get("sha1").map(|s| s.to_ascii_lowercase()))
                            .collect();
                        let mut hash_map = resolve_modrinth_pack_hashes(&all_sha1s).await;

                        // Query translations in a single blocking SQLite batch
                        let lookup_inputs: Vec<_> = manifest
                            .files
                            .iter()
                            .map(|f| {
                                let rel = f.path.replace("\\", "/");
                                let cat = determine_asset_category(&rel);
                                let hm = f
                                    .hashes
                                    .get("sha1")
                                    .and_then(|s| hash_map.get(&s.to_ascii_lowercase()));
                                let orig_name = std::path::Path::new(&rel)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("")
                                    .to_string();
                                (
                                    cat,
                                    hm.map(|h| h.project_id.clone()),
                                    hm.map(|h| h.slug.clone()),
                                    hm.and_then(|h| h.raw_name.clone()),
                                    orig_name,
                                )
                            })
                            .collect();

                        let inputs_for_db = lookup_inputs.clone();
                        let zh_lookups = tokio::task::spawn_blocking(move || {
                            let session = crate::core::translation::TranslationDb::open_default()
                                .and_then(|d| d.open_lookup_session())
                                .ok();
                            inputs_for_db
                                .into_iter()
                                .map(|(cat, pid, slug, title, _)| {
                                    session.as_ref().and_then(|s| {
                                        s.lookup(
                                            &cat,
                                            Some("modrinth"),
                                            pid.as_deref(),
                                            slug.as_deref(),
                                            None,
                                            title.as_deref(),
                                        )
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .await
                        .unwrap_or_else(|_| vec![None; manifest.files.len()]);

                        let mut used_by_dir: std::collections::HashMap<String, std::collections::HashSet<String>> =
                            std::collections::HashMap::new();
                        let mut tasks = Vec::new();
                        for ((file, (cat, pid_opt, slug_opt, title_opt, orig_filename)), zh_opt) in manifest
                            .files
                            .into_iter()
                            .zip(lookup_inputs)
                            .zip(zh_lookups)
                        {
                            if !crate::core::fs_utils::is_safe_relative_path(&file.path) {
                                tracing::warn!("Skipping unsafe Modrinth file path in modpack: {}", file.path);
                                continue;
                            }
                            if let Some(url) = file.downloads.first() {
                                let orig_rel_path = file.path.clone().replace("\\", "/");
                                let (parent_rel, _) = orig_rel_path
                                    .rsplit_once('/')
                                    .unwrap_or(("", orig_filename.as_str()));
                                let dir_used = used_by_dir.entry(parent_rel.to_string()).or_default();

                                let mut final_enabled_name = plan_modpack_filename(
                                    &naming_settings,
                                    &cat,
                                    &orig_filename,
                                    "modrinth",
                                    slug_opt.as_deref(),
                                    title_opt.as_deref(),
                                    Some(&mc_version),
                                    Some(&loader),
                                    zh_opt.as_ref(),
                                    dir_used,
                                );
                                if !crate::core::fs_utils::is_safe_single_name(&final_enabled_name) {
                                    tracing::warn!(
                                        "Unsafe planned modpack filename '{}', falling back to original: {}",
                                        final_enabled_name,
                                        orig_filename
                                    );
                                    final_enabled_name = orig_filename.clone();
                                }
                                let final_rel_enabled = if parent_rel.is_empty() {
                                    final_enabled_name.clone()
                                } else {
                                    format!("{}/{}", parent_rel, final_enabled_name)
                                };

                                let is_disabled = is_modpack_asset_disabled(
                                    &instance_dir,
                                    &existing_assets_map,
                                    &orig_rel_path,
                                    &orig_filename,
                                    &final_rel_enabled,
                                );
                                let disk_rel = if is_disabled {
                                    format!("{}.disable", final_rel_enabled)
                                } else {
                                    final_rel_enabled.clone()
                                };
                                let dest = instance_dir.join(&disk_rel);
                                if !dest.starts_with(&instance_dir) {
                                    tracing::warn!("Modpack destination path escapes instance directory: {:?}", dest);
                                    continue;
                                }

                                let hash = file.hashes.get("sha1").cloned();
                                let version_id_opt = hash
                                    .as_deref()
                                    .and_then(|s| hash_map.remove(&s.to_ascii_lowercase()))
                                    .and_then(|h| h.version_id);
                                let hash_clone = hash.clone();
                                let url_clone = url.clone();
                                
                                tasks.push(DownloadTask::new(
                                    url.clone(),
                                    dest.to_string_lossy().to_string(),
                                    hash,
                                    Some(file.file_size),
                                ).with_asset_record(
                                    instance_name.clone(),
                                    final_rel_enabled,
                                    crate::models::instance::AssetRecord {
                                        category: cat,
                                        source_type: crate::models::instance::AssetSourceType::Modrinth,
                                        project_id: pid_opt,
                                        version_id: version_id_opt,
                                        download_url: Some(url_clone),
                                        hash_sha1: hash_clone,
                                        hash_sha512: file.hashes.get("sha512").cloned(),
                                        size: Some(file.file_size),
                                        enabled: !is_disabled,
                                        managed_by_modpack: true,
                                        original_filename: Some(orig_filename),
                                        original_rel_path: Some(orig_rel_path),
                                        display_name_zh: zh_opt.map(|l| l.zh_short_name),
                                    }
                                ));
                            }
                        }

                        (
                            mc_version,
                            loader,
                            tasks,
                            "overrides".to_string(),
                            mp_version,
                        )
                    }
                }; // End of match modpack

                // Save resume context
                let context = ModpackResumeContext {
                    mc_version: mc_version.clone(),
                    loader: loader.clone(),
                    tasks: tasks.clone(),
                    overrides_folder: overrides_folder.clone(),
                    modpack_version: modpack_version.clone(),
                    modpack_type: modpack_type_str.to_string(),
                };
                ctx.set_context_data(&context).await;

                ctx_resolve
                    .update_progress(100, 100, "Manifest resolved")
                    .await;
                (
                    mc_version,
                    loader,
                    tasks,
                    overrides_folder,
                    modpack_version,
                    modpack_type_str.to_string(),
                )
            };

        // Early save to dlml.json so UI shows correct info while downloading (only for fresh install)
        if !is_update && instance_dir.join("dlml.json").exists() {
            let loader_enum = if loader.to_lowercase().contains("forge") && !loader.to_lowercase().contains("neoforge") {
                Some(crate::models::instance::LoaderType::Forge)
            } else if loader.to_lowercase().contains("fabric") {
                Some(crate::models::instance::LoaderType::Fabric)
            } else if loader.to_lowercase().contains("neoforge") {
                Some(crate::models::instance::LoaderType::NeoForge)
            } else if loader.to_lowercase().contains("quilt") {
                Some(crate::models::instance::LoaderType::Quilt)
            } else {
                Some(crate::models::instance::LoaderType::Vanilla)
            };
            let _ = crate::core::launcher::update_instance_config(&instance_dir, |config| {
                config.mc_version = Some(mc_version.clone());
                config.loader_type = loader_enum;
                config.modpack_project_id = project_id.clone();
                config.modpack_type = Some(modpack_type_str.to_string());
                config.modpack_version = Some(modpack_version.clone());
            })
            .await;
        }

        // Advance the icon generation for this instance so any earlier in-flight icon job
        // is invalidated, then spawn the background icon fetch when a project ID is present.
        let clean_pid = project_id
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let icon_generation = crate::core::instance_icon::advance_instance_icon_generation(
            instance_name,
            Some(&modpack_type_str),
            clean_pid,
        );
        if let Some(pid) = clean_pid {
            crate::core::instance_icon::spawn_cache_modpack_icon(
                ctx.app_handle.clone(),
                crate::core::instance_icon::IconBackfillCandidate {
                    instance_id: instance_name.clone(),
                    instance_dir: instance_dir.clone(),
                    modpack_type: modpack_type_str.clone(),
                    project_id: pid.to_string(),
                },
                icon_generation,
            );
        }

        // 3. Setup Instance
        let ctx_vanilla_forge = ctx.clone();
        let mc_version_clone = mc_version.clone();
        let loader_clone = loader.clone();

        let actual_loader_task = tokio::spawn(async move {
            ensure_dependencies(&mc_version_clone, &loader_clone, ctx_vanilla_forge).await
        });

        check_cancel!();

        tokio::fs::create_dir_all(&instance_dir)
            .await
            .map_err(|e| TaskError::ExecutionError(e.to_string()))?;

        // Pre-compute expected mod paths and prepare asset manifest in memory
        let assets_path = instance_dir.join("assets.json");
        let mut manifest: crate::models::instance::AssetManifest = if assets_path.exists() {
            if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
                serde_json::from_str(&content).unwrap_or_default()
            } else {
                crate::models::instance::AssetManifest::default()
            }
        } else {
            crate::models::instance::AssetManifest::default()
        };

        let mut expected_mod_paths = std::collections::HashSet::new();
        for task in &tasks {
            if let Some((path_key, record)) = &task.asset_record {
                expected_mod_paths.insert(path_key.trim_end_matches(".disable").to_string());
                manifest.assets.insert(path_key.clone(), record.clone());
            }
        }

        // 4. Batch Download Mods
        check_cancel!();
        check_not_running!();

        let ctx_download_mods = ctx.with_sub_task("download_mods");

        let download_task = tokio::spawn(async move {
            if !tasks.is_empty() {
                if let Err(e) = run_batch_download_task(tasks, ctx_download_mods.clone()).await {
                    if ctx_download_mods.is_cancelled() {
                        tracing::warn!(
                            "Modpack installation cancelled during batch download, cleaning up..."
                        );
                        return Err(TaskError::ExecutionError(
                            "Installation cancelled by user".to_string(),
                        ));
                    }
                    tracing::warn!(
                        "Installation failed during batch download. Temp dir preserved for resume."
                    );
                    return Err(TaskError::ExecutionError(e));
                }
            }
            Ok(())
        });

        // Wait for both loader installation and mods download to complete
        let (actual_loader_res, download_res) = tokio::join!(actual_loader_task, download_task);

        check_cancel!();

        let actual_loader =
            actual_loader_res.map_err(|e| TaskError::ExecutionError(e.to_string()))??;
        download_res.map_err(|e| TaskError::ExecutionError(e.to_string()))??;



        // Setup Instance JSON based on the resolved loader
        let inherits_from = actual_loader;

        let mut version_json_map = serde_json::Map::new();
        version_json_map.insert("id".to_string(), serde_json::json!(instance_name));
        version_json_map.insert("type".to_string(), serde_json::json!("release"));


        let settings = crate::core::settings::get_launcher_settings_sync();
        if !settings.enable_instance_inheritance {
            crate::core::utils::flatten_instance_json_recursive(
                &inherits_from,
                &mut version_json_map,
            )
            .await
            .map_err(TaskError::ExecutionError)?;
            version_json_map.insert("clientVersion".to_string(), serde_json::json!(mc_version));
            // Copy the vanilla jar to isolated sandbox
            let dawnland_cache = crate::core::mojang::get_dawnland_cache();
            let source_jar = dawnland_cache
                .join(&mc_version)
                .join(format!("{}.jar", mc_version));
            if source_jar.exists() {
                let target_jar = instance_dir.join(format!("{}.jar", instance_name));
                let _ = tokio::fs::copy(&source_jar, &target_jar).await;
            }
        } else {
            version_json_map.insert("inheritsFrom".to_string(), serde_json::json!(inherits_from));

            // Copy from cache to versions
            let dawnland_cache = crate::core::mojang::get_dawnland_cache();
            let versions_dir = base_dir.join("versions");

            // Vanilla
            let vanilla_src = dawnland_cache.join(&mc_version);
            let vanilla_dest = versions_dir.join(&mc_version);
            if vanilla_src.exists() && !vanilla_dest.exists() {
                let _ = crate::core::utils::copy_dir_all(&vanilla_src, &vanilla_dest).await;
            }

            // Loader
            if inherits_from != mc_version {
                let loader_src = dawnland_cache.join(&inherits_from);
                let loader_dest = versions_dir.join(&inherits_from);
                if loader_src.exists() && !loader_dest.exists() {
                    let _ = crate::core::utils::copy_dir_all(&loader_src, &loader_dest).await;
                }
            }
        }

        let version_json = serde_json::Value::Object(version_json_map);

        if let Ok(json_str) = serde_json::to_string_pretty(&version_json) {
            tokio::fs::write(
                instance_dir.join(format!("{}.json", instance_name)),
                json_str,
            )
            .await
            .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        }

        check_cancel!();
        check_not_running!();

        // 5. Apply Overrides
        let ctx_overrides = ctx.with_sub_task("apply_overrides");
        ctx_overrides
            .update_progress(0, 100, "Applying overrides...")
            .await;

        let overrides_dir = temp_dir.join(&overrides_folder);
        if overrides_dir.exists() {
            let src = temp_dir.clone();
            let dst = instance_dir.clone();
            let folder = overrides_folder.clone();
            let cancel_token = ctx.cancel_token.clone();

            let (tx, mut rx) = tokio::sync::mpsc::channel::<(u64, u64, String)>(64);
            let ctx_overrides_clone = ctx_overrides.clone();
            let progress_task = tokio::spawn(async move {
                while let Some((current, total, detail)) = rx.recv().await {
                    let msg = format!("Applying overrides ({}/{}) - {}", current, total, detail);
                    ctx_overrides_clone.update_progress(current, total, &msg).await;
                }
            });

            let copied = copy_overrides_with_progress(&src, &dst, &folder, Some(cancel_token), Some(tx))
                .await
                .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
            let _ = progress_task.await;
            tracing::info!("Applied {} override files to {:?}", copied, dst);
        }
        ctx_overrides
            .update_progress(100, 100, "Overrides applied")
            .await;

        check_cancel!();
        check_not_running!();

        // Perform smart cleanup only AFTER all installation steps and overrides succeed
        // to prevent deleting working mods on failure
        if is_update {
            // First, migrate from legacy modpack_files.json if it exists
            let legacy_modpack_files_path = instance_dir.join("modpack_files.json");
            if legacy_modpack_files_path.exists() {
                if let Ok(content) = tokio::fs::read_to_string(&legacy_modpack_files_path).await {
                    if let Ok(old_files) = serde_json::from_str::<Vec<String>>(&content) {
                        for old_file in old_files {
                            if !crate::core::fs_utils::is_safe_relative_path(&old_file) {
                                tracing::warn!("Skipping unsafe legacy modpack file path during cleanup: {}", old_file);
                                continue;
                            }
                            let file_path = instance_dir.join(&old_file);
                            if let Some(filename) = file_path.file_name() {
                                let name_str = filename.to_string_lossy().to_string();
                                let base_name = name_str.trim_end_matches(".disable").to_string();
                                
                                let mut found = false;
                                for expected in &expected_mod_paths {
                                    let expected_name = std::path::Path::new(expected).file_name().unwrap_or_default().to_string_lossy().to_string();
                                    if expected_name.trim_end_matches(".disable") == base_name {
                                        found = true;
                                        break;
                                    }
                                }
                                
                                if !found {
                                    tracing::info!("Update legacy cleanup: Deleting outdated modpack mod {}", old_file);
                                    let _ = tokio::fs::remove_file(&file_path).await;
                                    let disabled_path = file_path.with_file_name(format!("{}.disable", base_name));
                                    let _ = tokio::fs::remove_file(&disabled_path).await;
                                    let enabled_path = file_path.with_file_name(&base_name);
                                    let _ = tokio::fs::remove_file(&enabled_path).await;
                                }
                            }
                        }
                    }
                }
                let _ = tokio::fs::remove_file(&legacy_modpack_files_path).await;
            }

            // Smart cleanup for existing managed_by_modpack records
            cleanup_outdated_modpack_assets(&mut manifest, &instance_dir, &expected_mod_paths).await;
        }
        
        // Write the fully updated assets.json atomically with shared MANIFEST_LOCK
        tracing::info!("Writing updated assets manifest to {:?}", assets_path);
        let _lock = crate::core::manager::MANIFEST_LOCK.lock().await;
        if let Ok(json_str) = serde_json::to_string_pretty(&manifest) {
            let temp_assets_path = instance_dir.join(format!(".assets_{}.json.tmp", uuid::Uuid::new_v4().simple()));
            if tokio::fs::write(&temp_assets_path, json_str).await.is_ok() {
                let _ = tokio::fs::rename(&temp_assets_path, &assets_path).await;
            }
        }
        drop(_lock);

        // Apply active naming rules to override mods/packs installed by overrides/
        let post_settings = crate::core::settings::get_launcher_settings().await;
        if post_settings.experimental.enable_auto_rename_resources
            && crate::core::settings::resolve_active_template(&post_settings) != "{stem}{ext}"
        {
            if let Ok(Ok(db)) = tokio::task::spawn_blocking(crate::core::translation::TranslationDb::open_default).await {
                if let Ok(plan) = crate::core::resource_rename_ops::build_rename_plan_for_instance(
                    &instance_dir,
                    instance_name,
                    &post_settings,
                    &db,
                    false,
                    None,
                )
                .await
                {
                    let _ = crate::core::resource_rename_ops::execute_rename_plan_in_instance(
                        &instance_dir,
                        &plan,
                        None,
                    )
                    .await;
                }
            }
        }

        // 6. Cleanup Temp
        tracing::info!("Cleaning up temporary directory {:?}", temp_dir);
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;

        check_cancel!();

        tracing::info!("Updating instance configuration to Ready for: {}", instance_name);
        let loader_enum = if loader.to_lowercase().contains("forge") && !loader.to_lowercase().contains("neoforge") {
            Some(crate::models::instance::LoaderType::Forge)
        } else if loader.to_lowercase().contains("fabric") {
            Some(crate::models::instance::LoaderType::Fabric)
        } else if loader.to_lowercase().contains("neoforge") {
            Some(crate::models::instance::LoaderType::NeoForge)
        } else if loader.to_lowercase().contains("quilt") {
            Some(crate::models::instance::LoaderType::Quilt)
        } else {
            Some(crate::models::instance::LoaderType::Vanilla)
        };
        let server_id = self.options.server_id.clone();
        let pack_version_id = self.options.pack_version_id.clone();
        let pack_file_name = self.options.pack_file_name.clone();

        let _ = crate::core::launcher::update_instance_config(&instance_dir, |config| {
            config.set_status(crate::core::launcher::InstanceStatus::Ready);
            config.mc_version = Some(mc_version.clone());
            config.loader_type = loader_enum;
            config.modpack_project_id = project_id.clone();
            config.modpack_type = Some(modpack_type_str.to_string());
            config.modpack_version = Some(modpack_version.clone());
            // When pack_version_id is provided, record it; when absent from options, preserve existing pack_version_id
            if pack_version_id.is_some() {
                config.pack_version_id = pack_version_id;
            }
            if pack_file_name.is_some() {
                config.pack_file_name = pack_file_name;
            }
            if server_id.is_some() {
                config.server_id = server_id;
            }
        })
        .await;

        crate::core::launcher::apply_global_game_settings(&instance_dir).await;

        if is_update {
            crate::core::cache::trigger_auto_gc(ctx.app_handle.clone());
        }

        tracing::info!("Modpack installation completed successfully for: {}", instance_name);

        Ok(())
    }
}

fn spawn_online_pack_monitor(
    ctx_zip: TaskContext,
    downloaded: std::sync::Arc<std::sync::atomic::AtomicU64>,
    total: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    use tracing::Instrument;
    tokio::spawn(
        async move {
            let mut tracker = crate::downloader::SpeedTracker::new(0);
            loop {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                if ctx_zip.is_cancelled() {
                    break;
                }
                let dl = downloaded.load(std::sync::atomic::Ordering::Relaxed);
                let total_size = total.load(std::sync::atomic::Ordering::Relaxed);
                let speed = tracker.update(dl);

                let mb = dl as f64 / 1024.0 / 1024.0;
                let t_mb = total_size as f64 / 1024.0 / 1024.0;
                ctx_zip
                    .update_progress(
                        dl,
                        total_size,
                        &format!("Downloading archive... {:.1} MB / {:.1} MB", mb, t_mb),
                    )
                    .await;
                ctx_zip.update_download_metrics(speed, 1).await;

                if total_size > 0 && dl >= total_size {
                    break;
                }
            }
        }
        .instrument(tracing::Span::current()),
    )
}

pub struct InstallOnlineModpackOptions {
    pub url: String,
    pub instance_name: String,
    pub project_id: Option<String>,
    pub is_update: bool,
    pub server_id: Option<String>,
    pub pack_version_id: Option<String>,
    pub pack_file_name: Option<String>,
}

pub struct InstallOnlineModpackTask {
    pub options: InstallOnlineModpackOptions,
}

#[async_trait::async_trait]
impl ExecutableTask for InstallOnlineModpackTask {
    async fn execute(&self, ctx: TaskContext) -> Result<(), TaskError> {
        let url = &self.options.url;
        let instance_name = &self.options.instance_name;
        if !crate::core::fs_utils::is_safe_single_name(instance_name) {
            return Err(TaskError::ExecutionError(format!(
                "Invalid instance name: {}",
                instance_name
            )));
        }
        let project_id = &self.options.project_id;
        let is_update = self.options.is_update;

        let instance_lock = crate::core::drop_install::get_instance_lock(instance_name);
        let _instance_guard = instance_lock.lock().await;

        tracing::info!(
            "Downloading online modpack from {} to {}",
            url,
            instance_name
        );

        let base_dir = crate::core::mojang::get_minecraft_base();
        let instance_dir = base_dir.join("versions").join(instance_name);
        let temp_dir = base_dir
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(".dawnland")
            .join("temp");
        let temp_zip_path = temp_dir.join(format!("{}.zip", ctx.id));
        let _ = tokio::fs::create_dir_all(&temp_dir).await;
        let _ = tokio::fs::create_dir_all(&instance_dir).await;

        macro_rules! check_not_running {
            () => {
                if let Some(running_state) = ctx.app_handle.try_state::<crate::core::launcher::RunningInstances>() {
                    if running_state.is_instance_running(instance_name).await {
                        let _ = tokio::fs::remove_file(&temp_zip_path).await;
                        return Err(TaskError::ExecutionError("GAME_IS_RUNNING".to_string()));
                    }
                }
            };
        }

        check_not_running!();
        if is_update {
            protect_existing_instance(&instance_dir)
                .await
                .map_err(TaskError::ExecutionError)?;
        } else {
            crate::core::launcher::InstanceConfig::ensure_installing(&instance_dir, false).await.map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        }

        let mut sub_tasks = vec![crate::core::task::state::SubTaskState {
            key: "download_modpack_zip".to_string(),
            name: "Download modpack archive".to_string(),
            status: crate::core::task::state::SubTaskStatus::Pending,
            current: 0,
            total: 100,
            weight: 30,
        }];
        sub_tasks.extend(InstallModpackTask::get_sub_tasks());

        ctx.init_sub_tasks(sub_tasks).await;
        ctx.set_context_data(&SubTasksInitialized).await;

        let ctx_zip = ctx.with_sub_task("download_modpack_zip");
        ctx_zip
            .update_progress(0, 100, "Downloading modpack archive...")
            .await;

        let client = crate::core::utils::get_http_client().clone();
        let backend_pack_path = if url.starts_with('/') {
            Some(url.clone())
        } else {
            crate::core::backend::global()
                .match_backend_path(url)
                .map(|(_, path)| path)
        };

        if let Some(backend_path) = backend_pack_path {
            check_not_running!();

            let total_size_atomic = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let global_downloaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let monitor = spawn_online_pack_monitor(
                ctx_zip.clone(),
                global_downloaded.clone(),
                total_size_atomic.clone(),
            );

            let dl_res = crate::core::backend::global()
                .download_to_file(
                    &client,
                    &backend_path,
                    &temp_zip_path,
                    true,
                    |dl, total| {
                        total_size_atomic.store(total, std::sync::atomic::Ordering::Relaxed);
                        global_downloaded.store(dl, std::sync::atomic::Ordering::Relaxed);
                    },
                    || ctx_zip.is_cancelled(),
                )
                .await;
            monitor.abort();
            if let Err(e) = dl_res {
                let _ = tokio::fs::remove_file(&temp_zip_path).await;
                return Err(TaskError::ExecutionError(e.to_string()));
            }
        } else {
            // Get initial headers to know total_size for skip and progress bar
            let response = client.get(url).send().await.map_err(|e| {
                TaskError::ExecutionError(format!("Failed to start download: {}", e))
            })?;

            if !response.status().is_success() {
                return Err(TaskError::ExecutionError(format!(
                    "Download failed: {}",
                    response.status()
                )));
            }

            let total_size = response.content_length().unwrap_or(0);
            drop(response); // we just wanted the headers

            let mut skip_download = false;
            if total_size > 0 && temp_zip_path.exists() {
                if let Ok(metadata) = tokio::fs::metadata(&temp_zip_path).await {
                    if metadata.len() == total_size {
                        tracing::info!(
                            "Found existing online modpack zip for task {}, skipping download",
                            ctx.id
                        );
                        skip_download = true;
                    }
                }
            }

            if !skip_download {
                check_not_running!();
                let mut task = crate::downloader::DownloadTask::new(
                    url.clone(),
                    temp_zip_path.to_string_lossy().to_string(),
                    None,
                    None,
                );
                task.expected_size = if total_size > 0 { Some(total_size) } else { None };

                let total_size_atomic =
                    std::sync::Arc::new(std::sync::atomic::AtomicU64::new(total_size));
                let global_downloaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                let monitor = spawn_online_pack_monitor(
                    ctx_zip.clone(),
                    global_downloaded.clone(),
                    total_size_atomic,
                );

                if let Err(e) = crate::downloader::download::download_file_task(
                    task,
                    client,
                    &ctx_zip,
                    &global_downloaded,
                )
                .await
                {
                    monitor.abort();
                    let _ = tokio::fs::remove_file(&temp_zip_path).await;
                    return Err(TaskError::ExecutionError(e));
                }
                monitor.abort();
            }
        }

        ctx_zip
            .update_progress(100, 100, "Download complete. Starting installation...")
            .await;

        if ctx.is_cancelled() {
            let _ = tokio::fs::remove_file(&temp_zip_path).await;
            return Err(TaskError::ExecutionError("Installation cancelled by user".to_string()));
        }

        // Instantiate internal modpack task
        let modpack_task = InstallModpackTask {
            options: InstallModpackOptions {
                zip_path: temp_zip_path.to_string_lossy().to_string(),
                instance_name: instance_name.clone(),
                is_update,
                project_id: project_id.clone(),
                server_id: self.options.server_id.clone(),
                pack_version_id: self.options.pack_version_id.clone(),
                pack_file_name: self.options.pack_file_name.clone(),
            },
        };

        check_not_running!();

        // Release outer instance mutex before calling inner task to prevent non-reentrant deadlock
        drop(_instance_guard);

        let result = modpack_task.execute(ctx).await;

        if result.is_ok() {
            // Clean up the downloaded modpack zip archive to save space
            let _ = tokio::fs::remove_file(&temp_zip_path).await;
        }
        // Note: we intentionally do NOT delete the zip file on failure. If the task
        // fails during installation, retaining the fully downloaded zip allows
        // subsequent retries to skip the download phase and resume instantly.

        result
    }
}

// ==========================================
// HELPERS
// ==========================================

async fn ensure_dependencies(
    mc_version: &str,
    loader: &str,
    ctx: TaskContext,
) -> Result<String, TaskError> {
    let base_dir = crate::core::mojang::get_minecraft_base();

    // Check if loader is empty -> means only vanilla
    if loader.is_empty() {
        ctx.manager
            .wait_for_instance(mc_version, Some(&ctx.id), &ctx.cancel_token)
            .await;

        let dawnland_cache = crate::core::mojang::get_dawnland_cache();
        let vanilla_json = dawnland_cache
            .join(mc_version)
            .join(format!("{}.json", mc_version));
        if !vanilla_json.exists() {
            ctx.update_progress(0, 0, &format!("Installing Minecraft {}...", mc_version))
                .await;

            let versions = crate::core::mojang::get_vanilla_versions()
                .await
                .map_err(TaskError::ExecutionError)?;
            let version_info = versions
                .into_iter()
                .find(|v| v.id == mc_version)
                .ok_or_else(|| {
                    TaskError::ExecutionError(format!(
                        "Minecraft version {} not found in Mojang API",
                        mc_version
                    ))
                })?;

            let vanilla_task = InstallVanillaTask {
                options: VanillaInstallOptions {
                    version_id: mc_version.to_string(),
                    version_json_url: version_info.url.clone(),
                    custom_instance_name: None,
                    is_dependency: Some(true),
                },
            };
            ctx.append_sub_tasks(crate::core::mojang::InstallVanillaTask::get_sub_tasks())
                .await;
            vanilla_task.execute(ctx.clone()).await?;
        } else {
            ctx.append_sub_tasks(crate::core::mojang::InstallVanillaTask::get_sub_tasks())
                .await;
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

        return Ok(mc_version.to_string());
    }

    let base_loader = loader
        .strip_suffix(&format!("-{}", mc_version))
        .unwrap_or(loader);
    let custom_instance_name = format!("{}-{}", base_loader, mc_version);

    // Loader is present
    ctx.manager
        .wait_for_instance(&custom_instance_name, Some(&ctx.id), &ctx.cancel_token)
        .await;

    let dawnland_cache = crate::core::mojang::get_dawnland_cache();
    let loader_json = dawnland_cache
        .join(&custom_instance_name)
        .join(format!("{}.json", custom_instance_name));
    if !loader_json.exists() {
        ctx.update_progress(
            0,
            0,
            &format!("Installing dependency {}...", custom_instance_name),
        )
        .await;

        if loader.starts_with("fabric-") {
            ctx.append_sub_tasks(crate::core::fabric::InstallFabricTask::get_sub_tasks())
                .await;
            let loader_version = loader.strip_prefix("fabric-").unwrap().to_string();
            let fabric_task = InstallFabricTask {
                options: InstallFabricOptions {
                    mc_version: mc_version.to_string(),
                    fabric_version: loader_version,
                    custom_instance_name: custom_instance_name.clone(),
                    is_dependency: Some(true),
                    is_existing_instance: None,
                },
            };
            fabric_task.execute(ctx.clone()).await?;
        } else if loader.starts_with("forge-") {
            ctx.append_sub_tasks(crate::core::forge::InstallForgeTask::get_sub_tasks())
                .await;
            let loader_version = loader.strip_prefix("forge-").unwrap().to_string();
            let forge_task = InstallForgeTask {
                options: InstallForgeOptions {
                    mc_version: mc_version.to_string(),
                    loader_version,
                    loader_type: "forge".to_string(),
                    custom_instance_name: custom_instance_name.clone(),
                    is_dependency: Some(true),
                    is_existing_instance: None,
                },
            };
            forge_task.execute(ctx.clone()).await?;
        } else if loader.starts_with("neoforge-") {
            ctx.append_sub_tasks(crate::core::forge::InstallForgeTask::get_sub_tasks())
                .await;
            let loader_version = loader.strip_prefix("neoforge-").unwrap().to_string();
            let forge_task = InstallForgeTask {
                options: InstallForgeOptions {
                    mc_version: mc_version.to_string(),
                    loader_version,
                    loader_type: "neoforge".to_string(),
                    custom_instance_name: custom_instance_name.clone(),
                    is_dependency: Some(true),
                    is_existing_instance: None,
                },
            };
            forge_task.execute(ctx.clone()).await?;
        } else {
            return Err(TaskError::ExecutionError(format!(
                "Unsupported loader type: {}",
                loader
            )));
        }
    } else {
        if loader.starts_with("fabric-") {
            ctx.append_sub_tasks(crate::core::fabric::InstallFabricTask::get_sub_tasks())
                .await;
        } else if loader.starts_with("forge-") || loader.starts_with("neoforge-") {
            ctx.append_sub_tasks(crate::core::forge::InstallForgeTask::get_sub_tasks())
                .await;
        }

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

        ctx.with_sub_task("resolve_loader")
            .update_progress(100, 100, "Skipped (Already exists)")
            .await;
        ctx.with_sub_task("download_loader_libs")
            .update_progress(100, 100, "Skipped (Already exists)")
            .await;

        if loader.starts_with("fabric-") {
            ctx.with_sub_task("install_fabric_api")
                .update_progress(100, 100, "Skipped (Already exists)")
                .await;
        }

        if loader.starts_with("forge-") || loader.starts_with("neoforge-") {
            ctx.with_sub_task("install_loader")
                .update_progress(100, 100, "Skipped (Already exists)")
                .await;
        }
    }

    Ok(custom_instance_name)
}

// ==========================================
// TAURI COMMANDS
// ==========================================

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn install_modpack(
    zip_path: String,
    instance_name: String,
    is_update: bool,
    project_id: Option<String>,
    server_id: Option<String>,
    pack_version_id: Option<String>,
    pack_file_name: Option<String>,
    app: AppHandle,
) -> Result<String, AppError> {
    if !crate::core::fs_utils::is_safe_single_name(&instance_name) {
        return Err(DawnlandError::Unknown("Invalid instance name".to_string()).into());
    }

    let task_manager = app.state::<TaskManager>().inner().clone();

    let Some(_startup_guard) = task_manager.try_start_instance_install(&instance_name) else {
        return Err(DawnlandError::Unknown(format!(
            "CONFLICTING_TASK:{}",
            instance_name
        ))
        .into());
    };

    if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
        if running_state.is_instance_running(&instance_name).await {
            return Err(DawnlandError::Unknown("GAME_IS_RUNNING".to_string()).into());
        }
    }

    if task_manager.is_instance_busy(&instance_name).await {
        return Err(DawnlandError::Unknown(format!(
            "CONFLICTING_TASK:{}",
            instance_name
        ))
        .into());
    }

    // Reject duplicate tasks for the same instance before touching any files or flags
    if let Ok(all_tasks) = task_manager.load_history().await {
        for t in all_tasks {
            if t.status.is_active()
                && t.task_type
                    .instance_id()
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&instance_name))
            {
                return Err(DawnlandError::Unknown(format!(
                    "CONFLICTING_TASK:{}",
                    t.task_type.name()
                ))
                .into());
            }
        }
    }

    let base_dir = crate::core::mojang::get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&instance_name);
    let config_path = instance_dir.join("dlml.json");

    let (dir_existed, config_existed, previous_status) = if !is_update {
        crate::core::launcher::prepare_fresh_install_dir(&instance_dir, &instance_name, false)
            .await
            .map_err(DawnlandError::Unknown)?
    } else {
        let instance_lock = crate::core::drop_install::get_instance_lock(&instance_name);
        let _guard = instance_lock.lock().await;
        if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
            if running_state.is_instance_running(&instance_name).await {
                return Err(DawnlandError::Unknown("GAME_IS_RUNNING".to_string()).into());
            }
        }
        let dir_existed = instance_dir.exists();
        let config_existed = config_path.exists();
        let prev = crate::core::launcher::read_instance_status_if_present(&instance_dir).await;
        protect_existing_instance(&instance_dir)
            .await
            .map_err(DawnlandError::Unknown)?;
        (dir_existed, config_existed, prev)
    };
    crate::core::instance_icon::advance_instance_icon_generation(
        &instance_name,
        None,
        project_id.as_deref(),
    );

    let task = InstallModpackTask {
        options: InstallModpackOptions {
            zip_path: zip_path.clone(),
            instance_name: instance_name.clone(),
            is_update,
            project_id: project_id.clone(),
            server_id: server_id.clone(),
            pack_version_id: pack_version_id.clone(),
            pack_file_name: pack_file_name.clone(),
        },
    };

    let task_id = match task_manager
        .spawn_task(
            TaskType::InstallModpack {
                zip_path: zip_path.clone(),
                instance_name: instance_name.clone(),
                is_update,
                project_id,
                server_id,
                pack_version_id,
                pack_file_name,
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
                is_update,
                previous_status,
            )
            .await;
            return Err(DawnlandError::Unknown(e.to_string()).into());
        }
    };

    Ok(task_id)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn download_and_install_online_modpack(
    url: String,
    instance_name: String,
    project_id: Option<String>,
    is_update: bool,
    server_id: Option<String>,
    pack_version_id: Option<String>,
    pack_file_name: Option<String>,
    app: AppHandle,
) -> Result<String, AppError> {
    if !crate::core::fs_utils::is_safe_single_name(&instance_name) {
        return Err(DawnlandError::Unknown("Invalid instance name".to_string()).into());
    }

    let task_manager = app.state::<TaskManager>().inner().clone();

    let Some(_startup_guard) = task_manager.try_start_instance_install(&instance_name) else {
        return Err(DawnlandError::Unknown(format!(
            "CONFLICTING_TASK:{}",
            instance_name
        ))
        .into());
    };

    if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
        if running_state.is_instance_running(&instance_name).await {
            return Err(DawnlandError::Unknown("GAME_IS_RUNNING".to_string()).into());
        }
    }

    if task_manager.is_instance_busy(&instance_name).await {
        return Err(DawnlandError::Unknown(format!(
            "CONFLICTING_TASK:{}",
            instance_name
        ))
        .into());
    }

    // Reject duplicate tasks for the same instance before touching any files or flags
    if let Ok(all_tasks) = task_manager.load_history().await {
        for t in all_tasks {
            if t.status.is_active()
                && t.task_type
                    .instance_id()
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&instance_name))
            {
                return Err(DawnlandError::Unknown(format!(
                    "CONFLICTING_TASK:{}",
                    t.task_type.name()
                ))
                .into());
            }
        }
    }

    let base_dir = crate::core::mojang::get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&instance_name);
    let config_path = instance_dir.join("dlml.json");

    let (dir_existed, config_existed, previous_status) = if !is_update {
        crate::core::launcher::prepare_fresh_install_dir(&instance_dir, &instance_name, false)
            .await
            .map_err(DawnlandError::Unknown)?
    } else {
        let instance_lock = crate::core::drop_install::get_instance_lock(&instance_name);
        let _guard = instance_lock.lock().await;
        if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
            if running_state.is_instance_running(&instance_name).await {
                return Err(DawnlandError::Unknown("GAME_IS_RUNNING".to_string()).into());
            }
        }
        let dir_existed = instance_dir.exists();
        let config_existed = config_path.exists();
        let prev = crate::core::launcher::read_instance_status_if_present(&instance_dir).await;
        protect_existing_instance(&instance_dir)
            .await
            .map_err(DawnlandError::Unknown)?;
        (dir_existed, config_existed, prev)
    };
    crate::core::instance_icon::advance_instance_icon_generation(
        &instance_name,
        None,
        project_id.as_deref(),
    );

    let task = InstallOnlineModpackTask {
        options: InstallOnlineModpackOptions {
            url: url.clone(),
            instance_name: instance_name.clone(),
            project_id: project_id.clone(),
            is_update,
            server_id: server_id.clone(),
            pack_version_id: pack_version_id.clone(),
            pack_file_name: pack_file_name.clone(),
        },
    };

    let task_id = match task_manager
        .spawn_task(
            TaskType::InstallOnlineModpack {
                url: url.clone(),
                instance_name: instance_name.clone(),
                is_update,
                project_id: project_id.clone(),
                server_id,
                pack_version_id,
                pack_file_name,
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
                is_update,
                previous_status,
            )
            .await;
            return Err(DawnlandError::Unknown(e.to_string()).into());
        }
    };

    Ok(task_id)
}

const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024; // 2 MB limit for manifest inspection

#[tauri::command]
pub async fn get_modpack_name(zip_path: String) -> Result<String, AppError> {
    let name = tokio::task::spawn_blocking(move || -> Result<String, DawnlandError> {
        let file = std::fs::File::open(&zip_path)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to open zip: {}", e)))?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to read zip: {}", e)))?;

        if let Ok(mut manifest_file) = archive.by_name("manifest.json") {
            let mut contents = String::new();
            use std::io::Read;
            if manifest_file.by_ref().take(MAX_MANIFEST_BYTES).read_to_string(&mut contents).is_ok() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&contents) {
                    if let Some(name) = json.get("name").and_then(|n| n.as_str()) {
                        return Ok(name.to_string());
                    }
                }
            }
        }

        if let Ok(mut manifest_file) = archive.by_name("modrinth.index.json") {
            let mut contents = String::new();
            use std::io::Read;
            if manifest_file.by_ref().take(MAX_MANIFEST_BYTES).read_to_string(&mut contents).is_ok() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&contents) {
                    if let Some(name) = json.get("name").and_then(|n| n.as_str()) {
                        return Ok(name.to_string());
                    }
                }
            }
        }

        Err(DawnlandError::Unknown(
            "Could not find manifest.json or modrinth.index.json with a valid name".to_string(),
        ))
    })
    .await
    .map_err(|e| DawnlandError::ProcessError(format!("Task join error: {}", e)))??;

    Ok(name)
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct ModpackArchiveInfo {
    pub name: String,
    pub version: Option<String>,
}

#[tauri::command]
pub async fn get_modpack_info(zip_path: String) -> Result<ModpackArchiveInfo, AppError> {
    let info = tokio::task::spawn_blocking(move || -> Result<ModpackArchiveInfo, DawnlandError> {
        let file = std::fs::File::open(&zip_path)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to open zip: {}", e)))?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to read zip: {}", e)))?;

        if let Ok(mut manifest_file) = archive.by_name("manifest.json") {
            let mut contents = String::new();
            use std::io::Read;
            if manifest_file.by_ref().take(MAX_MANIFEST_BYTES).read_to_string(&mut contents).is_ok() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&contents) {
                    if let Some(name) = json.get("name").and_then(|n| n.as_str()) {
                        let version = json.get("version").and_then(|v| v.as_str()).map(ToString::to_string);
                        return Ok(ModpackArchiveInfo {
                            name: name.to_string(),
                            version,
                        });
                    }
                }
            }
        }

        if let Ok(mut manifest_file) = archive.by_name("modrinth.index.json") {
            let mut contents = String::new();
            use std::io::Read;
            if manifest_file.by_ref().take(MAX_MANIFEST_BYTES).read_to_string(&mut contents).is_ok() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&contents) {
                    if let Some(name) = json.get("name").and_then(|n| n.as_str()) {
                        let version = json.get("versionId").or_else(|| json.get("version")).and_then(|v| v.as_str()).map(ToString::to_string);
                        return Ok(ModpackArchiveInfo {
                            name: name.to_string(),
                            version,
                        });
                    }
                }
            }
        }

        Err(DawnlandError::Unknown(
            "Could not find manifest.json or modrinth.index.json with a valid name".to_string(),
        ))
    })
    .await
    .map_err(|e| DawnlandError::ProcessError(format!("Task join error: {}", e)))??;

    Ok(info)
}

#[allow(clippy::too_many_arguments)]
fn plan_modpack_filename(
    settings: &crate::core::settings::LauncherSettings,
    category: &crate::models::instance::AssetCategory,
    orig_filename: &str,
    source: &str,
    slug: Option<&str>,
    en_name: Option<&str>,
    mc_version: Option<&str>,
    loader: Option<&str>,
    zh_lookup: Option<&crate::core::translation::TranslationLookupResult>,
    used_names: &mut std::collections::HashSet<String>,
) -> String {
    let ctx = crate::core::resource_naming::ResourceNamingContext {
        original_filename: orig_filename.to_string(),
        category: category.clone().into(),
        zh_name: zh_lookup.map(|l| l.zh_short_name.clone()),
        zh_full_name: zh_lookup.map(|l| l.zh_name.clone()),
        en_name: en_name.map(str::to_string),
        slug: slug.map(str::to_string),
        version: None,
        mc_version: mc_version.filter(|s| !s.is_empty()).map(str::to_string),
        loader: loader.filter(|s| !s.is_empty()).map(str::to_string),
        source: Some(source.to_string()),
    };

    let mut desired = crate::core::resource_naming::resolve_filename_for_download(settings, &ctx);
    if !crate::core::fs_utils::is_safe_single_name(&desired) {
        desired = orig_filename.to_string();
    }
    if !used_names.contains(&desired) {
        used_names.insert(desired.clone());
        return desired;
    }

    let (stem, ext) = crate::core::resource_naming::split_stem_and_ext(&desired);
    for idx in 2..=99 {
        let candidate = format!("{} ({}){}", stem, idx, ext);
        if !crate::core::fs_utils::is_safe_single_name(&candidate) {
            continue;
        }
        if !used_names.contains(&candidate) {
            used_names.insert(candidate.clone());
            return candidate;
        }
    }
    desired
}

fn is_modpack_asset_disabled(
    instance_dir: &std::path::Path,
    existing_assets: &std::collections::HashMap<String, crate::models::instance::AssetRecord>,
    orig_rel_path: &str,
    orig_filename: &str,
    final_rel_enabled: &str,
) -> bool {
    let norm_final = final_rel_enabled.trim_end_matches(".disable");
    let norm_orig = orig_rel_path.trim_end_matches(".disable");

    if instance_dir.join(format!("{}.disable", norm_final)).exists()
        || instance_dir.join(format!("{}.disable", norm_orig)).exists()
    {
        return true;
    }

    existing_assets.iter().any(|(k, rec)| {
        let k_norm = k.trim_end_matches(".disable");
        let match_path = k_norm == norm_final
            || k_norm == norm_orig
            || rec
                .original_rel_path
                .as_deref()
                .map(|p| p.trim_end_matches(".disable") == norm_orig)
                .unwrap_or(false)
            || rec.original_filename.as_deref() == Some(orig_filename);
        if !match_path {
            return false;
        }
        !rec.enabled || instance_dir.join(format!("{}.disable", k_norm)).exists()
    })
}

async fn resolve_modrinth_pack_hashes(
    sha1s: &[String],
) -> std::collections::HashMap<String, crate::core::translation::HashMappingEntry> {
    let unique_sha1s: Vec<String> = sha1s
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    if unique_sha1s.is_empty() {
        return std::collections::HashMap::new();
    }

    let sha1_clone = unique_sha1s.clone();
    let mut map = tokio::task::spawn_blocking(move || {
        let mut out = std::collections::HashMap::new();
        if let Ok(session) = crate::core::translation::TranslationDb::open_default()
            .and_then(|db| db.open_lookup_session())
        {
            for s in sha1_clone {
                if let Some(m) = session.get_hash_mapping(&s) {
                    out.insert(s, m);
                }
            }
        }
        out
    })
    .await
    .unwrap_or_default();

    let missing: Vec<String> = unique_sha1s
        .into_iter()
        .filter(|s| !map.contains_key(s))
        .collect();

    if !missing.is_empty() {
        if let Ok(matches) = crate::core::modrinth::get_modrinth_version_files_by_hashes(missing).await {
            let pids: Vec<String> = matches
                .iter()
                .map(|m| m.project_id.clone())
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();
            let projects = crate::core::modrinth::get_modrinth_projects_batch(pids)
                .await
                .unwrap_or_default();
            let proj_map: std::collections::HashMap<String, crate::core::modrinth::UnifiedModProject> =
                projects.into_iter().map(|p| (p.project_id.clone(), p)).collect();

            let mut new_entries = Vec::new();
            for m in matches {
                let sha_lower = m.sha1.to_ascii_lowercase();
                let proj = proj_map.get(&m.project_id);
                let entry = crate::core::translation::HashMappingEntry {
                    sha1: sha_lower.clone(),
                    cf_murmur2: None,
                    source: "modrinth".to_string(),
                    project_id: m.project_id,
                    slug: proj.map(|p| p.slug.clone()).unwrap_or_default(),
                    version_id: Some(m.version_id),
                    category: "mod".to_string(),
                    raw_name: proj.map(|p| p.title.clone()),
                };
                new_entries.push(entry.clone());
                map.insert(sha_lower, entry);
            }

            if !new_entries.is_empty() {
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(db) = crate::core::translation::TranslationDb::open_default() {
                        let _ = db.save_hash_mappings(&new_entries);
                    }
                })
                .await;
            }
        }
    }

    map
}

pub async fn cleanup_outdated_modpack_assets(
    manifest: &mut crate::models::instance::AssetManifest,
    instance_dir: &std::path::Path,
    expected_mod_paths: &std::collections::HashSet<String>,
) {
    let mut to_remove = Vec::new();
    for (path_key, record) in &manifest.assets {
        if record.managed_by_modpack {
            let normalized_path_key = path_key.trim_end_matches(".disable");
            let found = expected_mod_paths
                .iter()
                .any(|expected| expected.trim_end_matches(".disable") == normalized_path_key);
            if !found {
                to_remove.push(path_key.clone());
            }
        }
    }
    for path_key in to_remove {
        if !crate::core::fs_utils::is_safe_relative_path(&path_key) {
            tracing::warn!("Skipping unsafe modpack asset path during cleanup: {}", path_key);
            manifest.assets.remove(&path_key);
            continue;
        }
        tracing::info!("Removing old modpack file from assets: {}", path_key);
        let _ = tokio::fs::remove_file(instance_dir.join(&path_key)).await;
        let _ = tokio::fs::remove_file(instance_dir.join(format!("{}.disable", path_key))).await;
        manifest.assets.remove(&path_key);
    }
}

#[cfg(test)]
mod modpack_naming_tests {
    use super::*;
    use crate::core::settings::{FilenameFormatMode, FilenamePreset, ResourceNamingSettings};
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_modpack_rename_update_cleanup_and_disable_state() {
        let dir = tempdir().unwrap();
        let inst_dir = dir.path();
        tokio::fs::create_dir_all(inst_dir.join("mods")).await.unwrap();

        let old_renamed_disabled = "[机械动力] create-1.0.jar.disable";
        let removed_mod = "[植物魔法] botania-1.0.jar";
        tokio::fs::write(inst_dir.join("mods").join(old_renamed_disabled), b"old")
            .await
            .unwrap();
        tokio::fs::write(inst_dir.join("mods").join(removed_mod), b"removed")
            .await
            .unwrap();

        let mut manifest = crate::models::instance::AssetManifest::default();
        manifest.assets.insert(
            "mods/[机械动力] create-1.0.jar".to_string(),
            crate::models::instance::AssetRecord {
                category: crate::models::instance::AssetCategory::Mod,
                source_type: crate::models::instance::AssetSourceType::Modrinth,
                project_id: Some("LNytGkhc".to_string()),
                version_id: Some("v1".to_string()),
                download_url: None,
                hash_sha1: None,
                hash_sha512: None,
                size: Some(3),
                enabled: false,
                managed_by_modpack: true,
                original_filename: Some("create-1.0.jar".to_string()),
                original_rel_path: Some("mods/create-1.0.jar".to_string()),
                display_name_zh: Some("机械动力".to_string()),
            },
        );
        manifest.assets.insert(
            "mods/[植物魔法] botania-1.0.jar".to_string(),
            crate::models::instance::AssetRecord {
                category: crate::models::instance::AssetCategory::Mod,
                source_type: crate::models::instance::AssetSourceType::Modrinth,
                project_id: Some("botania".to_string()),
                version_id: Some("v1".to_string()),
                download_url: None,
                hash_sha1: None,
                hash_sha512: None,
                size: Some(7),
                enabled: true,
                managed_by_modpack: true,
                original_filename: Some("botania-1.0.jar".to_string()),
                original_rel_path: Some("mods/botania-1.0.jar".to_string()),
                display_name_zh: Some("植物魔法".to_string()),
            },
        );

        let settings = crate::core::settings::LauncherSettings {
            experimental: crate::core::settings::ExperimentalSettings {
                enable_auto_rename_resources: true,
                ..Default::default()
            },
            resource_naming: ResourceNamingSettings {
                filename_mode: FilenameFormatMode::Preset,
                filename_preset: FilenamePreset::BracketPrefix,
                ..Default::default()
            },
            ..Default::default()
        };
        let lookup = crate::core::translation::TranslationLookupResult {
            zh_name: "机械动力 (Create)".to_string(),
            zh_short_name: "机械动力".to_string(),
            zh_summary: None,
            wiki_id: Some(123),
            trust_level: crate::core::translation::TRUST_VERIFIED,
            source_tag: "consensus".to_string(),
        };

        let mut used = std::collections::HashSet::new();
        let next_name = plan_modpack_filename(
            &settings,
            &crate::models::instance::AssetCategory::Mod,
            "create-1.0.jar",
            "modrinth",
            Some("create"),
            Some("Create"),
            Some("1.21.1"),
            Some("neoforge"),
            Some(&lookup),
            &mut used,
        );
        assert_eq!(next_name, "[机械动力] create-1.0.jar");
        assert!(is_modpack_asset_disabled(
            inst_dir,
            &manifest.assets,
            "mods/create-1.0.jar",
            "create-1.0.jar",
            "mods/[机械动力] create-1.0.jar"
        ));

        let mut expected = std::collections::HashSet::new();
        expected.insert("mods/[机械动力] create-1.0.jar".to_string());
        cleanup_outdated_modpack_assets(&mut manifest, inst_dir, &expected).await;

        assert!(manifest.assets.contains_key("mods/[机械动力] create-1.0.jar"));
        assert!(!manifest.assets.contains_key("mods/[植物魔法] botania-1.0.jar"));
        assert!(!inst_dir.join("mods").join(removed_mod).exists());
        assert!(inst_dir.join("mods").join(old_renamed_disabled).exists());
    }

    #[test]
    fn test_plan_modpack_filename_rejects_unsafe_traversal_and_escapes() {
        use crate::core::settings::{FilenameFormatMode, LauncherSettings, ResourceNamingSettings};

        // 1. Slashes and traversal in metadata are sanitized and result is a safe single filename
        let settings = LauncherSettings {
            experimental: crate::core::settings::ExperimentalSettings {
                enable_auto_rename_resources: true,
                ..Default::default()
            },
            resource_naming: ResourceNamingSettings {
                filename_mode: FilenameFormatMode::Custom,
                custom_template: "{zh}-{slug}-{stem}{ext}".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };

        let lookup = crate::core::translation::TranslationLookupResult {
            zh_name: "../../../evil".to_string(),
            zh_short_name: "../evil".to_string(),
            zh_summary: None,
            wiki_id: None,
            trust_level: crate::core::translation::TRUST_VERIFIED,
            source_tag: "consensus".to_string(),
        };

        let mut used = std::collections::HashSet::new();
        let planned = plan_modpack_filename(
            &settings,
            &crate::models::instance::AssetCategory::Mod,
            "normal-mod-1.0.jar",
            "modrinth",
            Some("evil/slug"),
            Some("evil/name"),
            Some("1.21.1"),
            Some("fabric"),
            Some(&lookup),
            &mut used,
        );

        assert!(crate::core::fs_utils::is_safe_single_name(&planned));
        assert!(!planned.contains('/') && !planned.contains('\\'));

        // 2. Unsafe names that fail is_safe_single_name fall back to orig_filename
        let unsafe_settings = LauncherSettings {
            experimental: crate::core::settings::ExperimentalSettings {
                enable_auto_rename_resources: true,
                ..Default::default()
            },
            resource_naming: ResourceNamingSettings {
                filename_mode: FilenameFormatMode::Custom,
                custom_template: "CON.jar".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut used2 = std::collections::HashSet::new();
        let fallback = plan_modpack_filename(
            &unsafe_settings,
            &crate::models::instance::AssetCategory::Mod,
            "normal-mod-1.0.jar",
            "curseforge",
            None,
            None,
            None,
            None,
            None,
            &mut used2,
        );
        assert_eq!(fallback, "normal-mod-1.0.jar");
        assert!(crate::core::fs_utils::is_safe_single_name(&fallback));
    }
}
