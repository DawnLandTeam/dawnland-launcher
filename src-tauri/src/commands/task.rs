use crate::core::task::{TaskError, TaskManager, TaskState};
use crate::error::{AppError, DawnlandError};
use tauri::{Manager, State};

#[tauri::command]
pub async fn get_task_history(
    task_manager: State<'_, TaskManager>,
) -> Result<Vec<TaskState>, AppError> {
    task_manager
        .load_history()
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()).into())
}

#[tauri::command]
pub async fn cancel_task(
    task_id: String,
    task_manager: State<'_, TaskManager>,
) -> Result<(), AppError> {
    task_manager
        .cancel_task(&task_id)
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()).into())
}

#[tauri::command]
pub async fn force_cancel_task(
    task_id: String,
    task_manager: State<'_, TaskManager>,
) -> Result<(), AppError> {
    task_manager
        .force_cancel_task(&task_id)
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()).into())
}

#[tauri::command]
pub async fn clear_task_history(task_manager: State<'_, TaskManager>) -> Result<(), AppError> {
    task_manager
        .clear_history()
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()).into())
}

struct RetryInstancePrecreate {
    dir: std::path::PathBuf,
    dir_existed: bool,
    config_existed: bool,
    is_update: bool,
    previous_status: Option<crate::models::instance::InstanceStatus>,
    _startup_guard: crate::core::task::manager::InstanceStartupGuard,
}

async fn ensure_instance_not_running(
    running_instances: Option<&crate::core::launcher::RunningInstances>,
    instance_name: &str,
) -> Result<(), AppError> {
    if let Some(running) = running_instances {
        if running.is_instance_running(instance_name).await {
            return Err(DawnlandError::Unknown("GAME_IS_RUNNING".to_string()).into());
        }
    }
    Ok(())
}

async fn ensure_asset_target_allows_modification(
    versions_dir: &std::path::Path,
    instance_id: Option<&str>,
    target_dir: Option<&str>,
) -> Result<(), AppError> {
    let status = if let Some(id) = instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        if !crate::core::fs_utils::is_safe_single_name(id) {
            return Err(DawnlandError::Unknown("Invalid instance name".to_string()).into());
        }
        crate::core::launcher::read_instance_status_if_present(&versions_dir.join(id)).await
    } else if let Some(td) = target_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let mut found = None;
        for ancestor in std::path::Path::new(td).ancestors().take(4) {
            if let Some(s) =
                crate::core::launcher::read_instance_status_if_present(ancestor).await
            {
                found = Some(s);
                break;
            }
        }
        found
    } else {
        None
    };

    if let Some(status) = status {
        if status.is_install_failed() {
            return Err(DawnlandError::Unknown(
                "Cannot modify instance because its installation failed".to_string(),
            )
            .into());
        }
        if status.is_busy() {
            return Err(DawnlandError::Unknown(
                "Instance is currently installing or updating".to_string(),
            )
            .into());
        }
    }
    Ok(())
}

async fn prepare_retry_dir_locked(
    dir: &std::path::Path,
    target_name: &str,
    is_dependency: bool,
    is_update: bool,
    running_instances: Option<&crate::core::launcher::RunningInstances>,
) -> Result<(bool, bool, Option<crate::models::instance::InstanceStatus>), AppError> {
    let instance_lock = crate::core::drop_install::get_instance_lock(target_name);
    let _guard = instance_lock.lock().await;
    if !is_dependency {
        ensure_instance_not_running(running_instances, target_name).await?;
    }
    let dir_existed = dir.exists();
    let config_existed = dir.join("dlml.json").exists();
    let previous_status = if config_existed {
        crate::core::launcher::read_instance_status_if_present(dir).await
    } else {
        None
    };
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| DawnlandError::Unknown(format!("Failed to create instance directory: {}", e)))?;
    let setup_res = if is_update {
        crate::core::launcher::InstanceConfig::ensure_updating(dir).await
    } else {
        crate::core::launcher::InstanceConfig::ensure_installing(dir, is_dependency).await
    };
    if let Err(err) = setup_res {
        if !dir_existed {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
        return Err(DawnlandError::Unknown(err).into());
    }
    Ok((dir_existed, config_existed, previous_status))
}

async fn prepare_retry_instance_dir(
    task_manager: &TaskManager,
    running_instances: Option<&crate::core::launcher::RunningInstances>,
    target_name: &str,
    is_dependency: bool,
    is_update: bool,
) -> Result<RetryInstancePrecreate, AppError> {
    if !crate::core::fs_utils::is_safe_single_name(target_name) {
        return Err(DawnlandError::Unknown("Invalid instance name".to_string()).into());
    }
    let Some(startup_guard) = task_manager.try_start_instance_install(target_name) else {
        return Err(DawnlandError::Unknown(format!("CONFLICTING_TASK:{}", target_name)).into());
    };
    if !is_dependency {
        ensure_instance_not_running(running_instances, target_name).await?;
    }
    if task_manager.is_instance_busy(target_name).await {
        return Err(DawnlandError::Unknown(format!("CONFLICTING_TASK:{}", target_name)).into());
    }
    if let Ok(all_tasks) = task_manager.load_history().await {
        for t in all_tasks {
            if t.status.is_active()
                && t.task_type
                    .instance_id()
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(target_name))
            {
                return Err(DawnlandError::Unknown(format!(
                    "CONFLICTING_TASK:{}",
                    t.task_type.name()
                ))
                .into());
            }
        }
    }
    let dir = if is_dependency {
        crate::core::mojang::get_dawnland_cache().join(target_name)
    } else {
        crate::core::mojang::get_minecraft_base()
            .join("versions")
            .join(target_name)
    };
    let (dir_existed, config_existed, previous_status) = prepare_retry_dir_locked(
        &dir,
        target_name,
        is_dependency,
        is_update,
        running_instances,
    )
    .await?;
    Ok(RetryInstancePrecreate {
        dir,
        dir_existed,
        config_existed,
        is_update,
        previous_status,
        _startup_guard: startup_guard,
    })
}

async fn spawn_retry_with_rollback<T: crate::core::task::ExecutableTask + 'static>(
    task_manager: &TaskManager,
    task_id: String,
    task_type: crate::core::task::TaskType,
    executable: T,
    prep: RetryInstancePrecreate,
) -> Result<String, AppError> {
    match task_manager
        .spawn_task_with_id(task_id, task_type, executable)
        .await
    {
        Ok(id) => Ok(id),
        Err(e) => {
            crate::core::launcher::rollback_precreated_instance_status(
                &prep.dir,
                prep.dir_existed,
                prep.config_existed,
                prep.is_update,
                prep.previous_status,
            )
            .await;
            Err(DawnlandError::Unknown(e.to_string()).into())
        }
    }
}

#[tauri::command]
pub async fn retry_task(
    task_id: String,
    task_manager: State<'_, TaskManager>,
    app: tauri::AppHandle,
) -> Result<String, AppError> {
    let task = task_manager
        .get_task(&task_id)
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()))?
        .ok_or_else(|| DawnlandError::Unknown("Task not found".to_string()))?;

    // Block retrying if the task is currently active (e.g. Cancelling or Running)
    if task.status.is_active() {
        return Err(DawnlandError::Unknown(format!(
            "Cannot retry task while it is still active (status: {:?})",
            task.status
        )).into());
    }

    use crate::core::task::TaskType;

    let running_instances_state = app.try_state::<crate::core::launcher::RunningInstances>();
    let running_instances = running_instances_state.as_deref();
    let versions_dir = crate::core::mojang::get_minecraft_base().join("versions");

    let _new_task_id = match task.task_type.clone() {
        TaskType::InstallVanilla {
            version_id,
            version_json_url,
            custom_instance_name,
            is_dependency,
        } => {
            let is_dep = is_dependency.unwrap_or(false);
            let target_name = if is_dep {
                version_id.as_str()
            } else {
                custom_instance_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&version_id)
            };
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                target_name,
                is_dep,
                false,
            )
            .await?;

            let executable = crate::core::mojang::InstallVanillaTask {
                options: crate::core::mojang::VanillaInstallOptions {
                    version_id: version_id.clone(),
                    version_json_url: version_json_url.clone(),
                    custom_instance_name: custom_instance_name.clone(),
                    is_dependency,
                },
            };
            spawn_retry_with_rollback(
                &task_manager,
                task_id.clone(),
                task.task_type,
                executable,
                prep,
            )
            .await?
        }
        TaskType::InstallForge {
            mc_version,
            loader_version,
            loader_type,
            custom_instance_name,
            is_dependency,
        } => {
            let is_dep = is_dependency.unwrap_or(false);
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &custom_instance_name,
                is_dep,
                false,
            )
            .await?;

            let executable = crate::core::forge::InstallForgeTask {
                options: crate::core::forge::InstallForgeOptions {
                    mc_version,
                    loader_version,
                    loader_type,
                    custom_instance_name,
                    is_dependency,
                    is_existing_instance: None,
                },
            };
            spawn_retry_with_rollback(
                &task_manager,
                task_id.clone(),
                task.task_type,
                executable,
                prep,
            )
            .await?
        }
        TaskType::InstallFabric {
            mc_version,
            fabric_version,
            custom_instance_name,
            is_dependency,
        } => {
            let is_dep = is_dependency.unwrap_or(false);
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &custom_instance_name,
                is_dep,
                false,
            )
            .await?;

            let executable = crate::core::fabric::InstallFabricTask {
                options: crate::core::fabric::InstallFabricOptions {
                    mc_version,
                    fabric_version,
                    custom_instance_name,
                    is_dependency,
                    is_existing_instance: None,
                },
            };
            spawn_retry_with_rollback(
                &task_manager,
                task_id.clone(),
                task.task_type,
                executable,
                prep,
            )
            .await?
        }
        TaskType::InstallModpack {
            zip_path,
            instance_name,
            is_update,
            project_id,
            server_id,
            pack_version_id,
            pack_file_name,
        } => {
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &instance_name,
                false,
                is_update,
            )
            .await?;

            let executable = crate::commands::modpack::InstallModpackTask {
                options: crate::commands::modpack::InstallModpackOptions {
                    zip_path,
                    instance_name,
                    is_update,
                    project_id,
                    server_id,
                    pack_version_id,
                    pack_file_name,
                },
            };
            spawn_retry_with_rollback(
                &task_manager,
                task_id.clone(),
                task.task_type,
                executable,
                prep,
            )
            .await?
        }
        TaskType::InstallMod {
            source,
            project_id,
            mod_name,
            instance_id,
            target_dir,
            download_url,
            file_id,
            dependencies,
            keep_both,
            fail_on_duplicate,
            slug,
            original_filename,
            version_number,
        } => {
            ensure_asset_target_allows_modification(
                &versions_dir,
                instance_id.as_deref(),
                target_dir.as_deref(),
            )
            .await?;
            let executable = crate::core::manager::InstallModTask {
                options: crate::core::manager::InstallModOptions {
                    source,
                    project_id,
                    mod_name,
                    instance_id,
                    target_dir,
                    download_url,
                    file_id,
                    dependencies,
                    keep_both,
                    fail_on_duplicate,
                    slug,
                    original_filename,
                    version_number,
                },
            };
            task_manager
                .spawn_task_with_id(task_id.clone(), task.task_type, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        TaskType::InstallResourcepack {
            source,
            project_id,
            pack_name,
            instance_id,
            target_dir,
            download_url,
            file_id,
            slug,
            original_filename,
            version_number,
        } => {
            ensure_asset_target_allows_modification(
                &versions_dir,
                instance_id.as_deref(),
                target_dir.as_deref(),
            )
            .await?;
            let executable = crate::core::manager::InstallResourcepackTask {
                options: crate::core::manager::InstallResourcepackOptions {
                    source,
                    project_id,
                    pack_name,
                    instance_id,
                    target_dir,
                    download_url,
                    file_id,
                    slug,
                    original_filename,
                    version_number,
                },
            };
            task_manager
                .spawn_task_with_id(task_id.clone(), task.task_type, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        TaskType::InstallOnlineModpack {
            url,
            instance_name,
            is_update,
            project_id,
            server_id,
            pack_version_id,
            pack_file_name,
        } => {
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &instance_name,
                false,
                is_update,
            )
            .await?;

            let executable = crate::commands::modpack::InstallOnlineModpackTask {
                options: crate::commands::modpack::InstallOnlineModpackOptions {
                    url,
                    instance_name,
                    project_id,
                    is_update,
                    server_id,
                    pack_version_id,
                    pack_file_name,
                },
            };
            spawn_retry_with_rollback(
                &task_manager,
                task_id.clone(),
                task.task_type,
                executable,
                prep,
            )
            .await?
        }
        TaskType::InstallShaderpack {
            source,
            project_id,
            pack_name,
            instance_id,
            target_dir,
            download_url,
            file_id,
            slug,
            original_filename,
            version_number,
        } => {
            ensure_asset_target_allows_modification(
                &versions_dir,
                instance_id.as_deref(),
                target_dir.as_deref(),
            )
            .await?;
            let executable = crate::core::manager::InstallShaderpackTask {
                options: crate::core::manager::InstallShaderpackOptions {
                    source,
                    project_id,
                    pack_name,
                    instance_id,
                    target_dir,
                    download_url,
                    file_id,
                    slug,
                    original_filename,
                    version_number,
                },
            };
            task_manager
                .spawn_task_with_id(task_id.clone(), task.task_type, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        TaskType::InstallWorld {
            source,
            project_id,
            pack_name,
            instance_id,
            target_dir,
            download_url,
            file_id,
        } => {
            ensure_asset_target_allows_modification(
                &versions_dir,
                instance_id.as_deref(),
                target_dir.as_deref(),
            )
            .await?;
            let executable = crate::core::manager::InstallWorldTask {
                options: crate::core::manager::InstallWorldOptions {
                    source,
                    project_id,
                    pack_name,
                    instance_id,
                    target_dir,
                    download_url,
                    file_id,
                },
            };
            task_manager
                .spawn_task_with_id(task_id.clone(), task.task_type, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        TaskType::InstallDatapack {
            source,
            project_id,
            pack_name,
            instance_id,
            target_dir,
            download_url,
            file_id,
            slug,
            original_filename,
            version_number,
        } => {
            ensure_asset_target_allows_modification(
                &versions_dir,
                instance_id.as_deref(),
                target_dir.as_deref(),
            )
            .await?;
            let executable = crate::core::manager::InstallDatapackTask {
                options: crate::core::manager::InstallDatapackOptions {
                    source,
                    project_id,
                    pack_name,
                    instance_id,
                    target_dir,
                    download_url,
                    file_id,
                    slug,
                    original_filename,
                    version_number,
                },
            };
            task_manager
                .spawn_task_with_id(task_id.clone(), task.task_type, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        TaskType::InstallLoaderToInstance {
            instance_id,
            mc_version,
            loader_type,
            loader_version,
        } => {
            let _ = crate::core::mod_loader::get_instance_dir(&instance_id)?;
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &instance_id,
                false,
                true,
            )
            .await?;
            match crate::core::mod_loader::spawn_loader_install_task(
                &task_manager,
                Some(task_id.clone()),
                instance_id,
                mc_version,
                loader_type,
                loader_version,
                task.task_type,
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    crate::core::launcher::rollback_precreated_instance_status(
                        &prep.dir,
                        prep.dir_existed,
                        prep.config_existed,
                        prep.is_update,
                        prep.previous_status,
                    )
                    .await;
                    return Err(DawnlandError::Unknown(e).into());
                }
            }
        }
        TaskType::SwitchInstanceLoaderVersion {
            instance_id,
            mc_version,
            loader_type,
            new_loader_version,
            ..
        } => {
            let _ = crate::core::mod_loader::get_instance_dir(&instance_id)?;
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &instance_id,
                false,
                true,
            )
            .await?;
            match crate::core::mod_loader::spawn_loader_install_task(
                &task_manager,
                Some(task_id.clone()),
                instance_id,
                mc_version,
                loader_type,
                new_loader_version,
                task.task_type,
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    crate::core::launcher::rollback_precreated_instance_status(
                        &prep.dir,
                        prep.dir_existed,
                        prep.config_existed,
                        prep.is_update,
                        prep.previous_status,
                    )
                    .await;
                    return Err(DawnlandError::Unknown(e).into());
                }
            }
        }
        TaskType::UninstallInstanceLoader {
            instance_id,
            mc_version,
            mod_handling_mode,
            ..
        } => {
            let _ = crate::core::mod_loader::get_instance_dir(&instance_id)?;
            let prep = prepare_retry_instance_dir(
                &task_manager,
                running_instances,
                &instance_id,
                false,
                true,
            )
            .await?;
            let executable = crate::core::mod_loader::UninstallInstanceLoaderTask {
                options: crate::core::mod_loader::UninstallInstanceLoaderOptions {
                    instance_id,
                    mod_handling_mode: mod_handling_mode.unwrap_or_else(|| "keep".to_string()),
                    mc_version: Some(mc_version),
                },
            };
            spawn_retry_with_rollback(
                &task_manager,
                task_id.clone(),
                task.task_type,
                executable,
                prep,
            )
            .await?
        }
        TaskType::InstallPreset { .. } => {
            return Err(DawnlandError::Unknown("Cannot retry preset install task".to_string()).into())
        }
        TaskType::Generic { .. } => {
            return Err(DawnlandError::Unknown("Cannot retry generic task".to_string()).into())
        }
    };

    Ok(task_id)
}

#[tauri::command]
pub async fn task_create(
    task_type: String,
    payload: serde_json::Value,
    task_manager: State<'_, TaskManager>,
    app: tauri::AppHandle,
) -> Result<String, AppError> {
    use crate::core::task::TaskType;

    tracing::info!("task_create: type={task_type}");
    let versions_dir = crate::core::mojang::get_minecraft_base().join("versions");

    let task_id = match task_type.as_str() {
        "install-mod" => {
            let options: crate::core::manager::InstallModOptions = serde_json::from_value(payload)
                .map_err(|e| DawnlandError::Unknown(format!("Invalid payload: {}", e)))?;
            ensure_asset_target_allows_modification(
                &versions_dir,
                options.instance_id.as_deref(),
                options.target_dir.as_deref(),
            )
            .await?;

            let task_type_enum = TaskType::InstallMod {
                source: options.source.clone(),
                project_id: options.project_id.clone(),
                mod_name: options.mod_name.clone(),
                instance_id: options.instance_id.clone(),
                target_dir: options.target_dir.clone(),
                download_url: options.download_url.clone(),
                file_id: options.file_id.clone(),
                dependencies: options.dependencies.clone(),
                keep_both: options.keep_both,
                fail_on_duplicate: options.fail_on_duplicate,
                slug: options.slug.clone(),
                original_filename: options.original_filename.clone(),
                version_number: options.version_number.clone(),
            };

            let executable = crate::core::manager::InstallModTask { options };
            task_manager
                .spawn_task(task_type_enum, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        "install-resourcepack" => {
            let options: crate::core::manager::InstallResourcepackOptions =
                serde_json::from_value(payload)
                    .map_err(|e| DawnlandError::Unknown(format!("Invalid payload: {}", e)))?;
            ensure_asset_target_allows_modification(
                &versions_dir,
                options.instance_id.as_deref(),
                options.target_dir.as_deref(),
            )
            .await?;

            let task_type_enum = TaskType::InstallResourcepack {
                source: options.source.clone(),
                project_id: options.project_id.clone(),
                pack_name: options.pack_name.clone(),
                instance_id: options.instance_id.clone(),
                target_dir: options.target_dir.clone(),
                download_url: options.download_url.clone(),
                file_id: options.file_id.clone(),
                slug: options.slug.clone(),
                original_filename: options.original_filename.clone(),
                version_number: options.version_number.clone(),
            };

            let executable = crate::core::manager::InstallResourcepackTask { options };
            task_manager
                .spawn_task(task_type_enum, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        "install-datapack" => {
            let options: crate::core::manager::InstallDatapackOptions =
                serde_json::from_value(payload)
                    .map_err(|e| DawnlandError::Unknown(format!("Invalid payload: {}", e)))?;
            ensure_asset_target_allows_modification(
                &versions_dir,
                options.instance_id.as_deref(),
                options.target_dir.as_deref(),
            )
            .await?;

            let task_type_enum = TaskType::InstallDatapack {
                source: options.source.clone(),
                project_id: options.project_id.clone(),
                pack_name: options.pack_name.clone(),
                instance_id: options.instance_id.clone(),
                target_dir: options.target_dir.clone(),
                download_url: options.download_url.clone(),
                file_id: options.file_id.clone(),
                slug: options.slug.clone(),
                original_filename: options.original_filename.clone(),
                version_number: options.version_number.clone(),
            };

            let executable = crate::core::manager::InstallDatapackTask { options };
            task_manager
                .spawn_task(task_type_enum, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        "install-shaderpack" => {
            let options: crate::core::manager::InstallShaderpackOptions =
                serde_json::from_value(payload)
                    .map_err(|e| DawnlandError::Unknown(format!("Invalid payload: {}", e)))?;
            ensure_asset_target_allows_modification(
                &versions_dir,
                options.instance_id.as_deref(),
                options.target_dir.as_deref(),
            )
            .await?;

            let task_type_enum = TaskType::InstallShaderpack {
                source: options.source.clone(),
                project_id: options.project_id.clone(),
                pack_name: options.pack_name.clone(),
                instance_id: options.instance_id.clone(),
                target_dir: options.target_dir.clone(),
                download_url: options.download_url.clone(),
                file_id: options.file_id.clone(),
                slug: options.slug.clone(),
                original_filename: options.original_filename.clone(),
                version_number: options.version_number.clone(),
            };

            let executable = crate::core::manager::InstallShaderpackTask { options };
            task_manager
                .spawn_task(task_type_enum, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        "install-world" => {
            let options: crate::core::manager::InstallWorldOptions =
                serde_json::from_value(payload)
                    .map_err(|e| DawnlandError::Unknown(format!("Invalid payload: {}", e)))?;
            ensure_asset_target_allows_modification(
                &versions_dir,
                options.instance_id.as_deref(),
                options.target_dir.as_deref(),
            )
            .await?;

            let task_type_enum = TaskType::InstallWorld {
                source: options.source.clone(),
                project_id: options.project_id.clone(),
                pack_name: options.pack_name.clone(),
                instance_id: options.instance_id.clone(),
                target_dir: options.target_dir.clone(),
                download_url: options.download_url.clone(),
                file_id: options.file_id.clone(),
            };

            let executable = crate::core::manager::InstallWorldTask { options };
            task_manager
                .spawn_task(task_type_enum, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        "install-preset" => {
            let options: crate::core::manager::InstallPresetOptions =
                serde_json::from_value(payload)
                    .map_err(|e| DawnlandError::Unknown(format!("Invalid payload: {}", e)))?;
            ensure_asset_target_allows_modification(
                &versions_dir,
                Some(options.instance_id.as_str()),
                None,
            )
            .await?;

            let task_type_enum = TaskType::InstallPreset {
                preset_name: options.preset_name.clone(),
                asset_type: options.asset_type.clone(),
                instance_id: options.instance_id.clone(),
            };

            let executable = crate::core::manager::InstallPresetTask { options, app };
            task_manager
                .spawn_task(task_type_enum, executable)
                .await
                .map_err(|e| e.to_string())?
        }
        _ => {
            return Err(
                DawnlandError::Unknown(format!("Unsupported task type: {}", task_type)).into(),
            );
        }
    };

    Ok(task_id)
}

#[tauri::command]
pub async fn delete_task(
    task_id: String,
    task_manager: State<'_, TaskManager>,
) -> Result<(), AppError> {
    task_manager
        .delete_task(task_id)
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()).into())
}

#[cfg(test)]
mod tests {
    use super::prepare_retry_dir_locked;
    use crate::core::launcher::{
        read_instance_status_if_present, update_instance_config, InstanceProcessHandle,
        InstanceStatus, RunningInstances,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::sync::Mutex;

    fn make_running_instances(instance_name: &str, game_dir: PathBuf) -> RunningInstances {
        let mut map = HashMap::new();
        map.insert(
            instance_name.to_string(),
            InstanceProcessHandle {
                pid: std::process::id(),
                game_dir,
                intentionally_killed: Arc::new(AtomicBool::new(false)),
                #[cfg(windows)]
                job_handle: None,
            },
        );
        RunningInstances(Arc::new(Mutex::new(map)))
    }

    #[tokio::test]
    async fn test_prepare_retry_dir_locked_rejects_running_update_without_mutating_dlml() {
        let _cache_guard = crate::core::cache::CACHE_TEST_MUTEX.lock().await;
        let temp = tempdir().expect("tempdir");
        let dir = temp.path().join("RunningPack");
        update_instance_config(&dir, |cfg| cfg.set_status(InstanceStatus::Ready))
            .await
            .expect("seed dlml.json");

        let running = make_running_instances("RunningPack", dir.clone());
        let err = prepare_retry_dir_locked(&dir, "runningpack", false, true, Some(&running))
            .await
            .expect_err("running update retry must be rejected");
        assert!(
            err.message.contains("GAME_IS_RUNNING"),
            "unexpected error message: {}",
            err.message
        );
        assert_eq!(
            read_instance_status_if_present(&dir).await,
            Some(InstanceStatus::Ready)
        );
    }

    #[tokio::test]
    async fn test_prepare_retry_dir_locked_rejects_running_fresh_install_without_mutating_dlml() {
        let _cache_guard = crate::core::cache::CACHE_TEST_MUTEX.lock().await;
        let temp = tempdir().expect("tempdir");
        let dir = temp.path().join("RunningPack");
        update_instance_config(&dir, |cfg| cfg.set_status(InstanceStatus::Ready))
            .await
            .expect("seed dlml.json");

        let running = make_running_instances("RunningPack", dir.clone());
        let err = prepare_retry_dir_locked(&dir, "RunningPack", false, false, Some(&running))
            .await
            .expect_err("running non-update retry must be rejected");
        assert!(
            err.message.contains("GAME_IS_RUNNING"),
            "unexpected error message: {}",
            err.message
        );
        assert_eq!(
            read_instance_status_if_present(&dir).await,
            Some(InstanceStatus::Ready)
        );
    }

    #[tokio::test]
    async fn test_prepare_retry_dir_locked_allows_dependency_and_idle_update() {
        let _cache_guard = crate::core::cache::CACHE_TEST_MUTEX.lock().await;
        let temp = tempdir().expect("tempdir");
        let dir = temp.path().join("RunningPack");
        let dep_dir = temp.path().join("dep_cache");
        update_instance_config(&dir, |cfg| cfg.set_status(InstanceStatus::Ready))
            .await
            .expect("seed dlml.json");

        let running = make_running_instances("RunningPack", dir.clone());
        prepare_retry_dir_locked(&dep_dir, "RunningPack", true, false, Some(&running))
            .await
            .expect("dependency retry should not be blocked by running instance");

        {
            let mut map = running.0.lock().await;
            map.remove("RunningPack");
        }
        prepare_retry_dir_locked(&dir, "RunningPack", false, true, Some(&running))
            .await
            .expect("idle update retry should succeed");
        assert_eq!(
            read_instance_status_if_present(&dir).await,
            Some(InstanceStatus::Updating)
        );
    }

    #[tokio::test]
    async fn test_ensure_asset_target_allows_modification_rejects_install_failed_and_busy() {
        use super::ensure_asset_target_allows_modification;

        let temp = tempdir().expect("tempdir");
        let versions_dir = temp.path().join("versions");

        // 1. InstallFailed instance targeted by instance_id or nested target_dir -> rejected
        let failed_dir = versions_dir.join("failed_pack");
        tokio::fs::create_dir_all(failed_dir.join("mods"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(failed_dir.join("saves").join("world1").join("datapacks"))
            .await
            .unwrap();
        update_instance_config(&failed_dir, |cfg| {
            cfg.set_status(InstanceStatus::InstallFailed)
        })
        .await
        .expect("seed failed dlml.json");

        let err = ensure_asset_target_allows_modification(&versions_dir, Some("failed_pack"), None)
            .await
            .expect_err("InstallFailed instance_id should be rejected");
        assert!(
            err.message.contains("installation failed"),
            "unexpected error: {}",
            err.message
        );

        for nested in [
            failed_dir.join("mods"),
            failed_dir.join("saves").join("world1").join("datapacks"),
        ] {
            let td = nested.to_string_lossy().to_string();
            let err = ensure_asset_target_allows_modification(&versions_dir, None, Some(&td))
                .await
                .expect_err("InstallFailed target_dir should be rejected");
            assert!(
                err.message.contains("installation failed"),
                "unexpected error for {}: {}",
                td,
                err.message
            );
        }

        // 2. Installing / Updating instance -> rejected
        for (name, busy_status) in [
            ("busy_installing", InstanceStatus::Installing),
            ("busy_updating", InstanceStatus::Updating),
        ] {
            let dir = versions_dir.join(name);
            update_instance_config(&dir, |cfg| cfg.set_status(busy_status))
                .await
                .expect("seed busy dlml.json");
            let err = ensure_asset_target_allows_modification(&versions_dir, Some(name), None)
                .await
                .expect_err("busy instance should be rejected");
            assert!(
                err.message.contains("currently installing or updating"),
                "unexpected error for {}: {}",
                name,
                err.message
            );
        }

        // 3. Ready instance -> allowed
        let ready_dir = versions_dir.join("ready_pack");
        update_instance_config(&ready_dir, |cfg| cfg.set_status(InstanceStatus::Ready))
            .await
            .expect("seed ready dlml.json");
        ensure_asset_target_allows_modification(&versions_dir, Some("ready_pack"), None)
            .await
            .expect("Ready instance should be allowed");

        // 4. External-launcher instance (no dlml.json) -> allowed without creating dlml.json
        let external_dir = versions_dir.join("external_pack");
        tokio::fs::create_dir_all(external_dir.join("mods"))
            .await
            .unwrap();
        ensure_asset_target_allows_modification(&versions_dir, Some("external_pack"), None)
            .await
            .expect("external instance should be allowed");
        assert!(!external_dir.join("dlml.json").exists());
    }
}
