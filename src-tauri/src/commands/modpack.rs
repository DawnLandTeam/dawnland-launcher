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

struct ModpackTaskBuildCtx<'a> {
    instance_name: &'a str,
    instance_dir: &'a std::path::Path,
    project_id: &'a Option<String>,
    existing_assets_map: &'a std::collections::HashMap<String, crate::models::instance::AssetRecord>,
    naming_settings: &'a crate::core::settings::LauncherSettings,
    mc_version: &'a str,
    loader: &'a str,
}

async fn ensure_modpack_not_running(
    ctx: &TaskContext,
    instance_name: &str,
    temp_dir: &std::path::Path,
) -> Result<(), TaskError> {
    if let Some(running_state) = ctx
        .app_handle
        .try_state::<crate::core::launcher::RunningInstances>()
    {
        if running_state.is_instance_running(instance_name).await {
            let _ = tokio::fs::remove_dir_all(temp_dir).await;
            return Err(TaskError::ExecutionError("GAME_IS_RUNNING".to_string()));
        }
    }
    Ok(())
}

async fn ensure_modpack_not_cancelled(
    ctx: &TaskContext,
    temp_dir: &std::path::Path,
) -> Result<(), TaskError> {
    if ctx.is_cancelled() {
        tracing::warn!("Modpack installation cancelled, cleaning up...");
        let _ = tokio::fs::remove_dir_all(temp_dir).await;
        return Err(TaskError::ExecutionError(
            "Installation cancelled by user".to_string(),
        ));
    }
    Ok(())
}

fn resolve_modpack_loader_enum(loader: &str) -> Option<crate::models::instance::LoaderType> {
    let lower = loader.to_lowercase();
    if lower.contains("neoforge") {
        Some(crate::models::instance::LoaderType::NeoForge)
    } else if lower.contains("forge") {
        Some(crate::models::instance::LoaderType::Forge)
    } else if lower.contains("fabric") {
        Some(crate::models::instance::LoaderType::Fabric)
    } else if lower.contains("quilt") {
        Some(crate::models::instance::LoaderType::Quilt)
    } else {
        Some(crate::models::instance::LoaderType::Vanilla)
    }
}

async fn load_existing_assets_map(
    instance_dir: &std::path::Path,
) -> std::collections::HashMap<String, crate::models::instance::AssetRecord> {
    let assets_json_path = instance_dir.join("assets.json");
    if !assets_json_path.exists() {
        return std::collections::HashMap::new();
    }
    tokio::fs::read_to_string(&assets_json_path)
        .await
        .ok()
        .and_then(|c| serde_json::from_str::<crate::models::instance::AssetManifest>(&c).ok())
        .map(|m| m.assets)
        .unwrap_or_default()
}

async fn load_existing_manifest(
    assets_path: &std::path::Path,
) -> crate::models::instance::AssetManifest {
    if !assets_path.exists() {
        return crate::models::instance::AssetManifest::default();
    }
    tokio::fs::read_to_string(assets_path)
        .await
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

type ModpackTranslationSpec = (
    crate::models::instance::AssetCategory,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn lookup_modpack_translations(
    source: &'static str,
    specs: Vec<ModpackTranslationSpec>,
) -> Vec<Option<crate::core::translation::TranslationLookupResult>> {
    let fallback_len = specs.len();
    tokio::task::spawn_blocking(move || {
        let session = crate::core::translation::TranslationDb::open_default()
            .and_then(|d| d.open_lookup_session())
            .ok();
        specs
            .into_iter()
            .map(|(cat, pid, slug, title)| {
                session.as_ref().and_then(|s| {
                    s.lookup(
                        &cat,
                        Some(source),
                        pid.as_deref().filter(|p| !p.is_empty()),
                        slug.as_deref(),
                        None,
                        title.as_deref(),
                    )
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_else(|_| vec![None; fallback_len])
}

fn plan_safe_modpack_filename(
    build_ctx: &ModpackTaskBuildCtx<'_>,
    category: &crate::models::instance::AssetCategory,
    orig_filename: &str,
    source: &str,
    meta: (Option<&str>, Option<&str>),
    zh_opt: Option<&crate::core::translation::TranslationLookupResult>,
    used_names: &mut std::collections::HashSet<String>,
) -> String {
    let (slug_opt, title_opt) = meta;
    let planned = plan_modpack_filename(
        build_ctx.naming_settings,
        category,
        orig_filename,
        source,
        slug_opt,
        title_opt,
        Some(build_ctx.mc_version),
        Some(build_ctx.loader),
        zh_opt,
        used_names,
    );
    if !crate::core::fs_utils::is_safe_single_name(&planned) {
        tracing::warn!(
            "Unsafe planned modpack filename '{}', falling back to original: {}",
            planned,
            orig_filename
        );
        return orig_filename.to_string();
    }
    planned
}

fn build_curseforge_single_task(
    build_ctx: &ModpackTaskBuildCtx<'_>,
    file: crate::core::modrinth::UnifiedModFile,
    lookup: (String, Option<String>, Option<String>),
    zh_opt: Option<crate::core::translation::TranslationLookupResult>,
    used_filenames: &mut std::collections::HashSet<String>,
) -> Option<DownloadTask> {
    let (cf_pid, slug_opt, title_opt) = lookup;
    if !crate::core::fs_utils::is_safe_single_name(&file.filename) {
        tracing::warn!(
            "Skipping unsafe CurseForge mod filename in modpack: {}",
            file.filename
        );
        return None;
    }

    let orig_filename = file.filename.clone();
    let orig_rel_path = format!("mods/{}", orig_filename);
    let category = determine_asset_category(&orig_rel_path);
    let final_enabled_name = plan_safe_modpack_filename(
        build_ctx,
        &category,
        &orig_filename,
        "curseforge",
        (slug_opt.as_deref(), title_opt.as_deref()),
        zh_opt.as_ref(),
        used_filenames,
    );
    let final_rel_enabled = format!("mods/{}", final_enabled_name);
    let is_disabled = is_modpack_asset_disabled(
        build_ctx.instance_dir,
        build_ctx.existing_assets_map,
        &orig_rel_path,
        &orig_filename,
        &final_rel_enabled,
    );

    let disk_filename = if is_disabled {
        format!("{}.disable", final_enabled_name)
    } else {
        final_enabled_name
    };
    let dest = build_ctx.instance_dir.join("mods").join(&disk_filename);
    if !dest.starts_with(build_ctx.instance_dir) {
        tracing::warn!(
            "Modpack destination path escapes instance directory: {:?}",
            dest
        );
        return None;
    }

    let download_url_clone = file.download_url.clone();
    let hash_clone = file.hash.clone();
    let file_id_str = file.id.to_string();
    let record_pid = if !cf_pid.is_empty() {
        Some(cf_pid)
    } else {
        build_ctx.project_id.clone()
    };

    Some(
        DownloadTask::new(
            file.download_url,
            dest.to_string_lossy().to_string(),
            file.hash,
            file.file_size,
        )
        .with_asset_record(
            build_ctx.instance_name.to_string(),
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
            },
        ),
    )
}

async fn resolve_curseforge_modpack_context(
    ctx_resolve: &TaskContext,
    ctx: &TaskContext,
    temp_dir: &std::path::Path,
    manifest: crate::core::modpack::CfManifest,
    base_ctx: &ModpackTaskBuildCtx<'_>,
) -> Result<ModpackResumeContext, TaskError> {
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
    let mut unique_cf_pids: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for mf in &manifest.files {
        file_id_to_cf_pid.insert(mf.file_id, mf.project_id);
        unique_cf_pids.insert(mf.project_id as i64);
    }

    let file_ids: Vec<u32> = manifest.files.iter().map(|f| f.file_id).collect();
    let resolved_files = get_cf_files_batch(file_ids)
        .await
        .map_err(TaskError::ExecutionError)?;

    ensure_modpack_not_cancelled(ctx, temp_dir).await?;

    let cf_projects = crate::core::curseforge::get_cf_projects_batch(
        unique_cf_pids.into_iter().collect(),
    )
    .await
    .unwrap_or_default();
    let cf_proj_map: std::collections::HashMap<String, crate::core::modrinth::UnifiedModProject> =
        cf_projects
            .into_iter()
            .map(|p| (p.project_id.clone(), p))
            .collect();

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

    let trans_specs: Vec<ModpackTranslationSpec> = lookup_specs
        .iter()
        .map(|(pid, slug, title)| {
            (
                crate::models::instance::AssetCategory::Mod,
                Some(pid.clone()),
                slug.clone(),
                title.clone(),
            )
        })
        .collect();
    let zh_lookups = lookup_modpack_translations("curseforge", trans_specs).await;

    let build_ctx = ModpackTaskBuildCtx {
        mc_version: &mc_version,
        loader: &loader,
        ..*base_ctx
    };
    let mut used_filenames = std::collections::HashSet::new();
    let tasks = resolved_files
        .into_iter()
        .zip(lookup_specs)
        .zip(zh_lookups)
        .filter_map(|((file, lookup), zh_opt)| {
            build_curseforge_single_task(&build_ctx, file, lookup, zh_opt, &mut used_filenames)
        })
        .collect();

    Ok(ModpackResumeContext {
        mc_version,
        loader,
        tasks,
        overrides_folder: manifest.overrides,
        modpack_version: mp_version,
        modpack_type: "CurseForge".to_string(),
    })
}

fn resolve_modrinth_loader_string(deps: &crate::core::modpack::ModrinthDependencies) -> String {
    if let Some(forge) = &deps.forge {
        format!("forge-{}", forge)
    } else if let Some(fabric) = &deps.fabric_loader {
        format!("fabric-{}", fabric)
    } else if let Some(neoforge) = &deps.neoforge {
        format!("neoforge-{}", neoforge)
    } else {
        String::new()
    }
}

type ModrinthFileMeta = (
    crate::models::instance::AssetCategory,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

fn build_modrinth_single_task(
    build_ctx: &ModpackTaskBuildCtx<'_>,
    file: crate::core::modpack::ModrinthModFile,
    meta: ModrinthFileMeta,
    zh_opt: Option<crate::core::translation::TranslationLookupResult>,
    hash_map: &mut std::collections::HashMap<String, crate::core::translation::HashMappingEntry>,
    used_by_dir: &mut std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> Option<DownloadTask> {
    let (cat, pid_opt, slug_opt, title_opt, orig_filename) = meta;
    if !crate::core::fs_utils::is_safe_relative_path(&file.path) {
        tracing::warn!(
            "Skipping unsafe Modrinth file path in modpack: {}",
            file.path
        );
        return None;
    }
    let url = file.downloads.first()?;

    let orig_rel_path = file.path.replace("\\", "/");
    let (parent_rel, _) = orig_rel_path
        .rsplit_once('/')
        .unwrap_or(("", orig_filename.as_str()));
    let dir_used = used_by_dir.entry(parent_rel.to_string()).or_default();

    let final_enabled_name = plan_safe_modpack_filename(
        build_ctx,
        &cat,
        &orig_filename,
        "modrinth",
        (slug_opt.as_deref(), title_opt.as_deref()),
        zh_opt.as_ref(),
        dir_used,
    );
    let final_rel_enabled = if parent_rel.is_empty() {
        final_enabled_name
    } else {
        format!("{}/{}", parent_rel, final_enabled_name)
    };

    let is_disabled = is_modpack_asset_disabled(
        build_ctx.instance_dir,
        build_ctx.existing_assets_map,
        &orig_rel_path,
        &orig_filename,
        &final_rel_enabled,
    );
    let disk_rel = if is_disabled {
        format!("{}.disable", final_rel_enabled)
    } else {
        final_rel_enabled.clone()
    };
    let dest = build_ctx.instance_dir.join(&disk_rel);
    if !dest.starts_with(build_ctx.instance_dir) {
        tracing::warn!(
            "Modpack destination path escapes instance directory: {:?}",
            dest
        );
        return None;
    }

    let hash = file.hashes.get("sha1").cloned();
    let version_id_opt = hash
        .as_deref()
        .and_then(|s| hash_map.remove(&s.to_ascii_lowercase()))
        .and_then(|h| h.version_id);
    let hash_clone = hash.clone();
    let url_clone = url.clone();

    Some(
        DownloadTask::new(
            url.clone(),
            dest.to_string_lossy().to_string(),
            hash,
            Some(file.file_size),
        )
        .with_asset_record(
            build_ctx.instance_name.to_string(),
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
            },
        ),
    )
}

async fn resolve_modrinth_modpack_context(
    manifest: crate::core::modpack::ModrinthManifest,
    base_ctx: &ModpackTaskBuildCtx<'_>,
) -> Result<ModpackResumeContext, TaskError> {
    let mc_version = manifest.dependencies.minecraft.clone();
    let loader = resolve_modrinth_loader_string(&manifest.dependencies);
    let mp_version = manifest.version_id.clone();

    let all_sha1s: Vec<String> = manifest
        .files
        .iter()
        .filter_map(|f| f.hashes.get("sha1").map(|s| s.to_ascii_lowercase()))
        .collect();
    let mut hash_map = resolve_modrinth_pack_hashes(&all_sha1s).await;

    let lookup_inputs: Vec<ModrinthFileMeta> = manifest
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

    let trans_specs: Vec<ModpackTranslationSpec> = lookup_inputs
        .iter()
        .map(|(cat, pid, slug, title, _)| (cat.clone(), pid.clone(), slug.clone(), title.clone()))
        .collect();
    let zh_lookups = lookup_modpack_translations("modrinth", trans_specs).await;

    let build_ctx = ModpackTaskBuildCtx {
        mc_version: &mc_version,
        loader: &loader,
        ..*base_ctx
    };
    let mut used_by_dir = std::collections::HashMap::new();
    let tasks = manifest
        .files
        .into_iter()
        .zip(lookup_inputs)
        .zip(zh_lookups)
        .filter_map(|((file, meta), zh_opt)| {
            build_modrinth_single_task(
                &build_ctx,
                file,
                meta,
                zh_opt,
                &mut hash_map,
                &mut used_by_dir,
            )
        })
        .collect();

    Ok(ModpackResumeContext {
        mc_version,
        loader,
        tasks,
        overrides_folder: "overrides".to_string(),
        modpack_version: mp_version,
        modpack_type: "Modrinth".to_string(),
    })
}

async fn extract_and_resolve_modpack_context(
    ctx: &TaskContext,
    options: &InstallModpackOptions,
    instance_dir: &std::path::Path,
    temp_dir: &std::path::Path,
) -> Result<ModpackResumeContext, TaskError> {
    let ctx_extract = ctx.with_sub_task("extract_modpack");
    ctx_extract
        .update_progress(0, 100, "Extracting modpack archive...")
        .await;
    ensure_modpack_not_running(ctx, &options.instance_name, temp_dir).await?;

    extract_zip(PathBuf::from(&options.zip_path), temp_dir.to_path_buf())
        .await
        .map_err(|e| {
            tracing::error!(target: "frontend", "Failed to extract modpack zip: {}", e);
            TaskError::ExecutionError(e.to_string())
        })?;

    ctx_extract
        .update_progress(100, 100, "Extract complete")
        .await;
    ensure_modpack_not_cancelled(ctx, temp_dir).await?;

    let ctx_resolve = ctx.with_sub_task("resolve_mods");
    ctx_resolve
        .update_progress(0, 100, "Reading modpack manifest...")
        .await;

    let modpack = parse_modpack_manifest(temp_dir).await.map_err(|e| {
        tracing::error!(target: "frontend", "Failed to parse modpack manifest: {}", e);
        TaskError::ExecutionError(e.to_string())
    })?;

    let existing_assets_map = load_existing_assets_map(instance_dir).await;
    let naming_settings = crate::core::settings::get_launcher_settings().await;
    let base_ctx = ModpackTaskBuildCtx {
        instance_name: &options.instance_name,
        instance_dir,
        project_id: &options.project_id,
        existing_assets_map: &existing_assets_map,
        naming_settings: &naming_settings,
        mc_version: "",
        loader: "",
    };

    let context = match modpack {
        ModpackType::CurseForge(manifest) => {
            resolve_curseforge_modpack_context(&ctx_resolve, ctx, temp_dir, manifest, &base_ctx)
                .await?
        }
        ModpackType::Modrinth(manifest) => {
            resolve_modrinth_modpack_context(manifest, &base_ctx).await?
        }
    };

    ctx.set_context_data(&context).await;
    ctx_resolve
        .update_progress(100, 100, "Manifest resolved")
        .await;
    Ok(context)
}

async fn save_early_modpack_config(
    instance_dir: &std::path::Path,
    project_id: &Option<String>,
    resume: &ModpackResumeContext,
) {
    if !instance_dir.join("dlml.json").exists() {
        return;
    }
    let loader_enum = resolve_modpack_loader_enum(&resume.loader);
    let _ = crate::core::launcher::update_instance_config(instance_dir, |config| {
        config.mc_version = Some(resume.mc_version.clone());
        config.loader_type = loader_enum;
        config.modpack_project_id = project_id.clone();
        config.modpack_type = Some(resume.modpack_type.clone());
        config.modpack_version = Some(resume.modpack_version.clone());
    })
    .await;
}

fn spawn_modpack_icon_cache(
    ctx: &TaskContext,
    instance_name: &str,
    instance_dir: &std::path::Path,
    modpack_type: &str,
    project_id: &Option<String>,
) {
    let clean_pid = project_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let icon_generation = crate::core::instance_icon::advance_instance_icon_generation(
        instance_name,
        Some(modpack_type),
        clean_pid,
    );
    if let Some(pid) = clean_pid {
        crate::core::instance_icon::spawn_cache_modpack_icon(
            ctx.app_handle.clone(),
            crate::core::instance_icon::IconBackfillCandidate {
                instance_id: instance_name.to_string(),
                instance_dir: instance_dir.to_path_buf(),
                modpack_type: modpack_type.to_string(),
                project_id: pid.to_string(),
            },
            icon_generation,
        );
    }
}

async fn run_modpack_batch_download(
    tasks: Vec<DownloadTask>,
    ctx_download_mods: TaskContext,
) -> Result<(), TaskError> {
    if tasks.is_empty() {
        return Ok(());
    }
    if let Err(e) = run_batch_download_task(tasks, ctx_download_mods.clone()).await {
        if ctx_download_mods.is_cancelled() {
            tracing::warn!("Modpack installation cancelled during batch download, cleaning up...");
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }
        tracing::warn!("Installation failed during batch download. Temp dir preserved for resume.");
        return Err(TaskError::ExecutionError(e));
    }
    Ok(())
}

async fn write_modpack_version_json(
    base_dir: &std::path::Path,
    instance_dir: &std::path::Path,
    instance_name: &str,
    mc_version: &str,
    inherits_from: &str,
) -> Result<(), TaskError> {
    let mut version_json_map = serde_json::Map::new();
    version_json_map.insert("id".to_string(), serde_json::json!(instance_name));
    version_json_map.insert("type".to_string(), serde_json::json!("release"));

    let settings = crate::core::settings::get_launcher_settings_sync();
    let dawnland_cache = crate::core::mojang::get_dawnland_cache();
    if !settings.enable_instance_inheritance {
        crate::core::utils::flatten_instance_json_recursive(inherits_from, &mut version_json_map)
            .await
            .map_err(TaskError::ExecutionError)?;
        version_json_map.insert("clientVersion".to_string(), serde_json::json!(mc_version));
        let source_jar = dawnland_cache
            .join(mc_version)
            .join(format!("{}.jar", mc_version));
        if source_jar.exists() {
            let target_jar = instance_dir.join(format!("{}.jar", instance_name));
            let _ = tokio::fs::copy(&source_jar, &target_jar).await;
        }
    } else {
        version_json_map.insert("inheritsFrom".to_string(), serde_json::json!(inherits_from));
        let versions_dir = base_dir.join("versions");
        copy_cached_version_dir(&dawnland_cache, &versions_dir, mc_version).await;
        if inherits_from != mc_version {
            copy_cached_version_dir(&dawnland_cache, &versions_dir, inherits_from).await;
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
    Ok(())
}

async fn copy_cached_version_dir(
    dawnland_cache: &std::path::Path,
    versions_dir: &std::path::Path,
    version_id: &str,
) {
    let src = dawnland_cache.join(version_id);
    let dest = versions_dir.join(version_id);
    if src.exists() && !dest.exists() {
        let _ = crate::core::utils::copy_dir_all(&src, &dest).await;
    }
}

async fn apply_modpack_overrides(
    ctx: &TaskContext,
    temp_dir: &std::path::Path,
    instance_dir: &std::path::Path,
    overrides_folder: &str,
) -> Result<(), TaskError> {
    let ctx_overrides = ctx.with_sub_task("apply_overrides");
    ctx_overrides
        .update_progress(0, 100, "Applying overrides...")
        .await;

    let overrides_dir = temp_dir.join(overrides_folder);
    if overrides_dir.exists() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(u64, u64, String)>(64);
        let ctx_overrides_clone = ctx_overrides.clone();
        let progress_task = tokio::spawn(async move {
            while let Some((current, total, detail)) = rx.recv().await {
                let msg = format!("Applying overrides ({}/{}) - {}", current, total, detail);
                ctx_overrides_clone.update_progress(current, total, &msg).await;
            }
        });

        let copied = copy_overrides_with_progress(
            temp_dir,
            instance_dir,
            overrides_folder,
            Some(ctx.cancel_token.clone()),
            Some(tx),
        )
        .await
        .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        let _ = progress_task.await;
        tracing::info!("Applied {} override files to {:?}", copied, instance_dir);
    }

    ctx_overrides
        .update_progress(100, 100, "Overrides applied")
        .await;
    Ok(())
}

async fn cleanup_legacy_modpack_files(
    instance_dir: &std::path::Path,
    expected_mod_paths: &std::collections::HashSet<String>,
) {
    let legacy_path = instance_dir.join("modpack_files.json");
    if !legacy_path.exists() {
        return;
    }
    let old_files = tokio::fs::read_to_string(&legacy_path)
        .await
        .ok()
        .and_then(|c| serde_json::from_str::<Vec<String>>(&c).ok())
        .unwrap_or_default();

    for old_file in old_files {
        cleanup_single_legacy_modpack_file(instance_dir, &old_file, expected_mod_paths).await;
    }
    let _ = tokio::fs::remove_file(&legacy_path).await;
}

async fn cleanup_single_legacy_modpack_file(
    instance_dir: &std::path::Path,
    old_file: &str,
    expected_mod_paths: &std::collections::HashSet<String>,
) {
    if !crate::core::fs_utils::is_safe_relative_path(old_file) {
        tracing::warn!(
            "Skipping unsafe legacy modpack file path during cleanup: {}",
            old_file
        );
        return;
    }
    let file_path = instance_dir.join(old_file);
    let Some(filename) = file_path.file_name() else {
        return;
    };
    let name_str = filename.to_string_lossy().to_string();
    let base_name = name_str.trim_end_matches(".disable");

    let is_expected = expected_mod_paths.iter().any(|expected| {
        let expected_name = std::path::Path::new(expected)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        expected_name.trim_end_matches(".disable") == base_name
    });
    if is_expected {
        return;
    }

    tracing::info!(
        "Update legacy cleanup: Deleting outdated modpack mod {}",
        old_file
    );
    let _ = tokio::fs::remove_file(&file_path).await;
    let _ = tokio::fs::remove_file(file_path.with_file_name(format!("{}.disable", base_name))).await;
    let _ = tokio::fs::remove_file(file_path.with_file_name(base_name)).await;
}

async fn write_modpack_assets_manifest(
    instance_dir: &std::path::Path,
    assets_path: &std::path::Path,
    manifest: &crate::models::instance::AssetManifest,
) {
    tracing::info!("Writing updated assets manifest to {:?}", assets_path);
    let _lock = crate::core::manager::MANIFEST_LOCK.lock().await;
    if let Ok(json_str) = serde_json::to_string_pretty(manifest) {
        let temp_assets_path = instance_dir.join(format!(
            ".assets_{}.json.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        if tokio::fs::write(&temp_assets_path, json_str).await.is_ok() {
            let _ = tokio::fs::rename(&temp_assets_path, assets_path).await;
        }
    }
}

async fn maybe_apply_override_renames(instance_dir: &std::path::Path, instance_name: &str) {
    let post_settings = crate::core::settings::get_launcher_settings().await;
    if !post_settings.experimental.enable_auto_rename_resources
        || crate::core::settings::resolve_active_template(&post_settings) == "{stem}{ext}"
    {
        return;
    }
    let Ok(Ok(db)) =
        tokio::task::spawn_blocking(crate::core::translation::TranslationDb::open_default).await
    else {
        return;
    };
    let Ok(plan) = crate::core::resource_rename_ops::build_rename_plan_for_instance(
        instance_dir,
        instance_name,
        &post_settings,
        &db,
        false,
        None,
    )
    .await
    else {
        return;
    };
    let _ = crate::core::resource_rename_ops::execute_rename_plan_in_instance(
        instance_dir,
        &plan,
        None,
    )
    .await;
}

async fn finalize_modpack_config(
    instance_dir: &std::path::Path,
    options: &InstallModpackOptions,
    resume: &ModpackResumeContext,
) {
    tracing::info!(
        "Updating instance configuration to Ready for: {}",
        options.instance_name
    );
    let loader_enum = resolve_modpack_loader_enum(&resume.loader);
    let server_id = options.server_id.clone();
    let pack_version_id = options.pack_version_id.clone();
    let pack_file_name = options.pack_file_name.clone();

    let _ = crate::core::launcher::update_instance_config(instance_dir, |config| {
        config.set_status(crate::core::launcher::InstanceStatus::Ready);
        config.mc_version = Some(resume.mc_version.clone());
        config.loader_type = loader_enum;
        config.modpack_project_id = options.project_id.clone();
        config.modpack_type = Some(resume.modpack_type.clone());
        config.modpack_version = Some(resume.modpack_version.clone());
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
}

#[async_trait::async_trait]
impl ExecutableTask for InstallModpackTask {
    async fn execute(&self, ctx: TaskContext) -> Result<(), TaskError> {
        let instance_name = &self.options.instance_name;
        if !crate::core::fs_utils::is_safe_single_name(instance_name) {
            return Err(TaskError::ExecutionError(format!(
                "Invalid instance name: {}",
                instance_name
            )));
        }
        let is_update = self.options.is_update;
        let instance_lock = crate::core::drop_install::get_instance_lock(instance_name);
        let _instance_guard = instance_lock.lock().await;

        tracing::info!(
            "Starting modpack installation: {} -> {}",
            self.options.zip_path,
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
        let _ = tokio::fs::create_dir_all(&instance_dir).await;

        ensure_modpack_not_running(&ctx, instance_name, &temp_dir).await?;
        if is_update {
            protect_existing_instance(&instance_dir)
                .await
                .map_err(TaskError::ExecutionError)?;
        } else {
            crate::core::launcher::InstanceConfig::ensure_installing(&instance_dir, false)
                .await
                .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
        }

        if ctx
            .get_context_data::<SubTasksInitialized>()
            .await
            .is_none()
        {
            ctx.init_sub_tasks(Self::get_sub_tasks()).await;
            ctx.set_context_data(&SubTasksInitialized).await;
        }

        let resume = if let Some(context) = ctx.get_context_data::<ModpackResumeContext>().await {
            tracing::info!(
                "Found resume context for task {}, skipping extraction and resolution",
                ctx.id
            );
            context
        } else {
            extract_and_resolve_modpack_context(&ctx, &self.options, &instance_dir, &temp_dir)
                .await?
        };

        if !is_update {
            save_early_modpack_config(&instance_dir, &self.options.project_id, &resume).await;
        }
        spawn_modpack_icon_cache(
            &ctx,
            instance_name,
            &instance_dir,
            &resume.modpack_type,
            &self.options.project_id,
        );

        let ctx_vanilla_forge = ctx.clone();
        let mc_version_clone = resume.mc_version.clone();
        let loader_clone = resume.loader.clone();
        let actual_loader_task = tokio::spawn(async move {
            ensure_dependencies(&mc_version_clone, &loader_clone, ctx_vanilla_forge).await
        });

        ensure_modpack_not_cancelled(&ctx, &temp_dir).await?;
        tokio::fs::create_dir_all(&instance_dir)
            .await
            .map_err(|e| TaskError::ExecutionError(e.to_string()))?;

        let assets_path = instance_dir.join("assets.json");
        let mut manifest = load_existing_manifest(&assets_path).await;
        let mut expected_mod_paths = std::collections::HashSet::new();
        for task in &resume.tasks {
            if let Some((path_key, record)) = &task.asset_record {
                expected_mod_paths.insert(path_key.trim_end_matches(".disable").to_string());
                manifest.assets.insert(path_key.clone(), record.clone());
            }
        }

        ensure_modpack_not_cancelled(&ctx, &temp_dir).await?;
        ensure_modpack_not_running(&ctx, instance_name, &temp_dir).await?;

        let tasks_to_download = resume.tasks.clone();
        let ctx_download_mods = ctx.with_sub_task("download_mods");
        let download_task = tokio::spawn(async move {
            run_modpack_batch_download(tasks_to_download, ctx_download_mods).await
        });

        let (actual_loader_res, download_res) = tokio::join!(actual_loader_task, download_task);
        ensure_modpack_not_cancelled(&ctx, &temp_dir).await?;
        let actual_loader =
            actual_loader_res.map_err(|e| TaskError::ExecutionError(e.to_string()))??;
        download_res.map_err(|e| TaskError::ExecutionError(e.to_string()))??;

        write_modpack_version_json(
            base_dir,
            &instance_dir,
            instance_name,
            &resume.mc_version,
            &actual_loader,
        )
        .await?;

        ensure_modpack_not_cancelled(&ctx, &temp_dir).await?;
        ensure_modpack_not_running(&ctx, instance_name, &temp_dir).await?;
        apply_modpack_overrides(&ctx, &temp_dir, &instance_dir, &resume.overrides_folder).await?;
        ensure_modpack_not_cancelled(&ctx, &temp_dir).await?;
        ensure_modpack_not_running(&ctx, instance_name, &temp_dir).await?;

        if is_update {
            cleanup_legacy_modpack_files(&instance_dir, &expected_mod_paths).await;
            cleanup_outdated_modpack_assets(&mut manifest, &instance_dir, &expected_mod_paths).await;
        }

        write_modpack_assets_manifest(&instance_dir, &assets_path, &manifest).await;
        maybe_apply_override_renames(&instance_dir, instance_name).await;

        tracing::info!("Cleaning up temporary directory {:?}", temp_dir);
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        ensure_modpack_not_cancelled(&ctx, &temp_dir).await?;

        finalize_modpack_config(&instance_dir, &self.options, &resume).await;
        crate::core::launcher::apply_global_game_settings(&instance_dir).await;
        if is_update {
            crate::core::cache::trigger_auto_gc(ctx.app_handle.clone());
        }

        tracing::info!(
            "Modpack installation completed successfully for: {}",
            instance_name
        );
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

async fn ensure_online_pack_not_running(
    ctx: &TaskContext,
    instance_name: &str,
    temp_zip_path: &std::path::Path,
) -> Result<(), TaskError> {
    if let Some(running_state) = ctx
        .app_handle
        .try_state::<crate::core::launcher::RunningInstances>()
    {
        if running_state.is_instance_running(instance_name).await {
            let _ = tokio::fs::remove_file(temp_zip_path).await;
            return Err(TaskError::ExecutionError("GAME_IS_RUNNING".to_string()));
        }
    }
    Ok(())
}

async fn download_online_pack_via_backend(
    ctx_zip: &TaskContext,
    client: &reqwest::Client,
    backend_path: &str,
    temp_zip_path: &std::path::Path,
) -> Result<(), TaskError> {
    let total_size_atomic = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let global_downloaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let monitor = spawn_online_pack_monitor(
        ctx_zip.clone(),
        global_downloaded.clone(),
        total_size_atomic.clone(),
    );

    let dl_res = crate::core::backend::global()
        .download_to_file(
            client,
            backend_path,
            temp_zip_path,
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
        let _ = tokio::fs::remove_file(temp_zip_path).await;
        return Err(TaskError::ExecutionError(e.to_string()));
    }
    Ok(())
}

async fn download_online_pack_direct(
    ctx_zip: &TaskContext,
    client: reqwest::Client,
    url: &str,
    instance_name: &str,
    temp_zip_path: &std::path::Path,
) -> Result<(), TaskError> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| TaskError::ExecutionError(format!("Failed to start download: {}", e)))?;

    if !response.status().is_success() {
        return Err(TaskError::ExecutionError(format!(
            "Download failed: {}",
            response.status()
        )));
    }

    let total_size = response.content_length().unwrap_or(0);
    drop(response);

    let existing_matches = if total_size > 0 && temp_zip_path.exists() {
        tokio::fs::metadata(temp_zip_path)
            .await
            .is_ok_and(|metadata| metadata.len() == total_size)
    } else {
        false
    };
    if existing_matches {
        tracing::info!(
            "Found existing online modpack zip for task {}, skipping download",
            ctx_zip.id
        );
        return Ok(());
    }

    ensure_online_pack_not_running(ctx_zip, instance_name, temp_zip_path).await?;
    let mut task = crate::downloader::DownloadTask::new(
        url.to_string(),
        temp_zip_path.to_string_lossy().to_string(),
        None,
        None,
    );
    task.expected_size = (total_size > 0).then_some(total_size);

    let total_size_atomic = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(total_size));
    let global_downloaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let monitor = spawn_online_pack_monitor(
        ctx_zip.clone(),
        global_downloaded.clone(),
        total_size_atomic,
    );

    let dl_res =
        crate::downloader::download::download_file_task(task, client, ctx_zip, &global_downloaded)
            .await;
    monitor.abort();
    if let Err(e) = dl_res {
        let _ = tokio::fs::remove_file(temp_zip_path).await;
        return Err(TaskError::ExecutionError(e));
    }
    Ok(())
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

        ensure_online_pack_not_running(&ctx, instance_name, &temp_zip_path).await?;
        if is_update {
            protect_existing_instance(&instance_dir)
                .await
                .map_err(TaskError::ExecutionError)?;
        } else {
            crate::core::launcher::InstanceConfig::ensure_installing(&instance_dir, false)
                .await
                .map_err(|e| TaskError::ExecutionError(e.to_string()))?;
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
            ensure_online_pack_not_running(&ctx_zip, instance_name, &temp_zip_path).await?;
            download_online_pack_via_backend(&ctx_zip, &client, &backend_path, &temp_zip_path)
                .await?;
        } else {
            download_online_pack_direct(&ctx_zip, client, url, instance_name, &temp_zip_path)
                .await?;
        }

        ctx_zip
            .update_progress(100, 100, "Download complete. Starting installation...")
            .await;

        if ctx.is_cancelled() {
            let _ = tokio::fs::remove_file(&temp_zip_path).await;
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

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

        ensure_online_pack_not_running(&ctx, instance_name, &temp_zip_path).await?;

        // Release outer instance mutex before calling inner task to prevent non-reentrant deadlock
        drop(_instance_guard);

        let result = modpack_task.execute(ctx).await;

        if result.is_ok() {
            let _ = tokio::fs::remove_file(&temp_zip_path).await;
        }
        // Note: retain the zip on failure so retries can skip re-downloading.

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

async fn prepare_modpack_instance_dir(
    app: &AppHandle,
    instance_name: &str,
    instance_dir: &std::path::Path,
    is_update: bool,
) -> Result<(bool, bool, Option<crate::core::launcher::InstanceStatus>), DawnlandError> {
    if !is_update {
        return crate::core::launcher::prepare_fresh_install_dir(
            instance_dir,
            instance_name,
            false,
        )
        .await
        .map_err(DawnlandError::Unknown);
    }

    let instance_lock = crate::core::drop_install::get_instance_lock(instance_name);
    let _guard = instance_lock.lock().await;
    if let Some(running_state) = app.try_state::<crate::core::launcher::RunningInstances>() {
        if running_state.is_instance_running(instance_name).await {
            return Err(DawnlandError::Unknown("GAME_IS_RUNNING".to_string()));
        }
    }
    let dir_existed = instance_dir.exists();
    let config_existed = instance_dir.join("dlml.json").exists();
    let prev = crate::core::launcher::read_instance_status_if_present(instance_dir).await;
    protect_existing_instance(instance_dir)
        .await
        .map_err(DawnlandError::Unknown)?;
    Ok((dir_existed, config_existed, prev))
}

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

    crate::core::mod_loader::ensure_instance_install_allowed(
        &app,
        &task_manager,
        &instance_name,
        true,
    )
    .await
    .map_err(DawnlandError::Unknown)?;

    let instance_dir = crate::core::mojang::get_minecraft_base()
        .join("versions")
        .join(&instance_name);
    let (dir_existed, config_existed, previous_status) =
        prepare_modpack_instance_dir(&app, &instance_name, &instance_dir, is_update).await?;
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
                zip_path,
                instance_name,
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

    crate::core::mod_loader::ensure_instance_install_allowed(
        &app,
        &task_manager,
        &instance_name,
        true,
    )
    .await
    .map_err(DawnlandError::Unknown)?;

    let instance_dir = crate::core::mojang::get_minecraft_base()
        .join("versions")
        .join(&instance_name);
    let (dir_existed, config_existed, previous_status) =
        prepare_modpack_instance_dir(&app, &instance_name, &instance_dir, is_update).await?;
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
                url,
                instance_name,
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

async fn load_cached_hash_mappings(
    sha1s: Vec<String>,
) -> std::collections::HashMap<String, crate::core::translation::HashMappingEntry> {
    tokio::task::spawn_blocking(move || {
        let mut out = std::collections::HashMap::new();
        let Ok(session) = crate::core::translation::TranslationDb::open_default()
            .and_then(|db| db.open_lookup_session())
        else {
            return out;
        };
        for s in sha1s {
            if let Some(m) = session.get_hash_mapping(&s) {
                out.insert(s, m);
            }
        }
        out
    })
    .await
    .unwrap_or_default()
}

async fn fetch_and_cache_modrinth_hashes(
    missing: Vec<String>,
    map: &mut std::collections::HashMap<String, crate::core::translation::HashMappingEntry>,
) {
    let Ok(matches) = crate::core::modrinth::get_modrinth_version_files_by_hashes(missing).await
    else {
        return;
    };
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
        projects
            .into_iter()
            .map(|p| (p.project_id.clone(), p))
            .collect();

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

    let mut map = load_cached_hash_mappings(unique_sha1s.clone()).await;
    let missing: Vec<String> = unique_sha1s
        .into_iter()
        .filter(|s| !map.contains_key(s))
        .collect();

    if !missing.is_empty() {
        fetch_and_cache_modrinth_hashes(missing, &mut map).await;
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

    #[test]
    fn test_modpack_category_and_loader_helpers() {
        assert_eq!(
            determine_asset_category("resourcepacks/pack.zip"),
            crate::models::instance::AssetCategory::ResourcePack
        );
        assert_eq!(
            determine_asset_category("shaderpacks/s.zip"),
            crate::models::instance::AssetCategory::ShaderPack
        );
        assert_eq!(
            determine_asset_category("saves/world.zip"),
            crate::models::instance::AssetCategory::Save
        );
        assert_eq!(
            determine_asset_category("datapacks/d.zip"),
            crate::models::instance::AssetCategory::Datapack
        );
        assert_eq!(
            determine_asset_category("mods/m.jar"),
            crate::models::instance::AssetCategory::Mod
        );

        assert_eq!(
            resolve_modpack_loader_enum("neoforge-21.1.0"),
            Some(crate::models::instance::LoaderType::NeoForge)
        );
        assert_eq!(
            resolve_modpack_loader_enum("forge-47.2.0"),
            Some(crate::models::instance::LoaderType::Forge)
        );
        assert_eq!(
            resolve_modpack_loader_enum("fabric-0.16.0"),
            Some(crate::models::instance::LoaderType::Fabric)
        );
        assert_eq!(
            resolve_modpack_loader_enum("quilt-0.25.0"),
            Some(crate::models::instance::LoaderType::Quilt)
        );
        assert_eq!(
            resolve_modpack_loader_enum(""),
            Some(crate::models::instance::LoaderType::Vanilla)
        );

        let deps_forge = crate::core::modpack::ModrinthDependencies {
            minecraft: "1.20.1".to_string(),
            forge: Some("47.2.0".to_string()),
            fabric_loader: None,
            quilt_loader: None,
            neoforge: None,
        };
        assert_eq!(resolve_modrinth_loader_string(&deps_forge), "forge-47.2.0");
        let deps_fabric = crate::core::modpack::ModrinthDependencies {
            minecraft: "1.21.1".to_string(),
            forge: None,
            fabric_loader: Some("0.16.9".to_string()),
            quilt_loader: None,
            neoforge: None,
        };
        assert_eq!(resolve_modrinth_loader_string(&deps_fabric), "fabric-0.16.9");
        let deps_neo = crate::core::modpack::ModrinthDependencies {
            minecraft: "1.21.1".to_string(),
            forge: None,
            fabric_loader: None,
            quilt_loader: None,
            neoforge: Some("21.1.50".to_string()),
        };
        assert_eq!(resolve_modrinth_loader_string(&deps_neo), "neoforge-21.1.50");
        let deps_none = crate::core::modpack::ModrinthDependencies {
            minecraft: "1.21.1".to_string(),
            forge: None,
            fabric_loader: None,
            quilt_loader: None,
            neoforge: None,
        };
        assert_eq!(resolve_modrinth_loader_string(&deps_none), "");
    }

    #[tokio::test]
    async fn test_modpack_manifest_cleanup_and_task_builders() {
        let tmp = tempfile::tempdir().unwrap();
        let inst_dir = tmp.path().join("PackInst");
        let mods_dir = inst_dir.join("mods");
        tokio::fs::create_dir_all(&mods_dir).await.unwrap();

        // Missing assets.json returns empty
        assert!(load_existing_assets_map(&inst_dir).await.is_empty());
        assert!(load_existing_manifest(&inst_dir.join("assets.json")).await.assets.is_empty());

        // Write manifest atomically and reload
        let mut manifest = crate::models::instance::AssetManifest::default();
        manifest.assets.insert(
            "mods/kept.jar".to_string(),
            crate::models::instance::AssetRecord {
                category: crate::models::instance::AssetCategory::Mod,
                source_type: crate::models::instance::AssetSourceType::Modrinth,
                project_id: Some("p1".to_string()),
                version_id: Some("v1".to_string()),
                download_url: None,
                hash_sha1: None,
                hash_sha512: None,
                size: Some(12),
                enabled: true,
                managed_by_modpack: true,
                original_filename: Some("kept.jar".to_string()),
                original_rel_path: Some("mods/kept.jar".to_string()),
                display_name_zh: None,
            },
        );
        let assets_path = inst_dir.join("assets.json");
        write_modpack_assets_manifest(&inst_dir, &assets_path, &manifest).await;
        assert_eq!(load_existing_assets_map(&inst_dir).await.len(), 1);

        // Legacy modpack_files.json cleanup keeps expected, removes outdated, skips traversal
        tokio::fs::write(mods_dir.join("kept.jar"), b"keep").await.unwrap();
        tokio::fs::write(mods_dir.join("old.jar.disable"), b"drop").await.unwrap();
        tokio::fs::write(
            inst_dir.join("modpack_files.json"),
            r#"["mods/kept.jar","mods/old.jar","../escape.jar"]"#,
        )
        .await
        .unwrap();
        let expected = std::collections::HashSet::from(["mods/kept.jar".to_string()]);
        cleanup_legacy_modpack_files(&inst_dir, &expected).await;
        assert!(mods_dir.join("kept.jar").exists());
        assert!(!mods_dir.join("old.jar.disable").exists());
        assert!(!inst_dir.join("modpack_files.json").exists());

        // copy_cached_version_dir copies only when dst doesn't exist
        let cache = tmp.path().join("cache");
        let versions = tmp.path().join("versions");
        tokio::fs::create_dir_all(cache.join("1.21.1")).await.unwrap();
        tokio::fs::write(cache.join("1.21.1/1.21.1.json"), b"{}").await.unwrap();
        copy_cached_version_dir(&cache, &versions, "1.21.1").await;
        assert!(versions.join("1.21.1/1.21.1.json").exists());

        // Task builders skip unsafe filenames and produce DownloadTask for safe ones
        let existing_assets_map = std::collections::HashMap::new();
        let naming_settings = crate::core::settings::LauncherSettings::default();
        let project_id = Some("pack-pid".to_string());
        let build_ctx = ModpackTaskBuildCtx {
            instance_name: "PackInst",
            instance_dir: &inst_dir,
            project_id: &project_id,
            existing_assets_map: &existing_assets_map,
            naming_settings: &naming_settings,
            mc_version: "1.21.1",
            loader: "fabric-0.16.9",
        };
        let mut used_cf = std::collections::HashSet::new();
        let unsafe_cf = crate::core::modrinth::UnifiedModFile {
            id: "1".to_string(),
            filename: "../bad.jar".to_string(),
            version_number: "1.0".to_string(),
            download_url: "https://example.com/bad.jar".to_string(),
            release_type: "release".to_string(),
            date: String::new(),
            file_size: Some(10),
            hash: None,
            dependencies: vec![],
            mc_versions: vec![],
        };
        assert!(build_curseforge_single_task(&build_ctx, unsafe_cf, (String::new(), None, None), None, &mut used_cf).is_none());

        let safe_cf = crate::core::modrinth::UnifiedModFile {
            id: "2".to_string(),
            filename: "safe-mod.jar".to_string(),
            version_number: "1.0".to_string(),
            download_url: "https://example.com/safe.jar".to_string(),
            release_type: "release".to_string(),
            date: String::new(),
            file_size: Some(20),
            hash: Some("abcdef".to_string()),
            dependencies: vec![],
            mc_versions: vec![],
        };
        let cf_task = build_curseforge_single_task(&build_ctx, safe_cf, ("20".to_string(), Some("safe".to_string()), Some("Safe".to_string())), None, &mut used_cf).unwrap();
        assert!(cf_task.dest_path.ends_with("safe-mod.jar"));

        let mut hash_map = std::collections::HashMap::new();
        let mut used_mr = std::collections::HashMap::new();
        let safe_mr = crate::core::modpack::ModrinthModFile {
            path: "mods/sodium.jar".to_string(),
            hashes: std::collections::HashMap::new(),
            env: None,
            downloads: vec!["https://cdn.modrinth.com/sodium.jar".to_string()],
            file_size: 123,
        };
        let mr_task = build_modrinth_single_task(
            &build_ctx,
            safe_mr,
            (crate::models::instance::AssetCategory::Mod, Some("mr1".to_string()), Some("sodium".to_string()), Some("Sodium".to_string()), "sodium.jar".to_string()),
            None,
            &mut hash_map,
            &mut used_mr,
        ).unwrap();
        assert!(mr_task.dest_path.ends_with("sodium.jar"));
    }
}
