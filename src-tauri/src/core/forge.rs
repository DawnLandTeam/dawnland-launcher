#![allow(dead_code)]
#![allow(unused_variables)]
#![allow(unused_imports)]
#![allow(unused_mut)]
//! Forge & NeoForge Mod Loader Integration
//! Provides commands for fetching available Forge/NeoForge versions and installing them.
//!
//! Uses the "silent installer" approach: downloads the official installer JAR,
//! extracts the necessary files, and uses them to create a launchable instance.

use crate::core::mojang::{get_minecraft_base, InstallVanillaTask, VanillaInstallOptions};
use crate::core::task::{ExecutableTask, TaskContext, TaskError, TaskManager, TaskType};
use crate::core::utils::compare_versions;
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};
use tokio::fs;
use tokio::task;

// ============ Data Types ============

/// Response to frontend: list of available Forge/NeoForge versions
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoaderVersionList {
    pub versions: Vec<LoaderVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoaderVersion {
    pub version: String,
    pub mc_version: String,
    pub installer_url: String,
}

/// Forge install profile extracted from installer JAR
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeInstallProfile {
    #[serde(default)]
    pub version: String,
    pub path: Option<String>,
    #[serde(default)]
    pub minecraft: String,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(default)]
    pub data: HashMap<String, DataEntry>,
    #[serde(default)]
    pub processors: Vec<Processor>,
    #[serde(default)]
    pub install: Option<LegacyInstallInfo>,
}

#[derive(Debug, Deserialize, Serialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LegacyInstallInfo {
    pub path: String,
    pub file_path: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    pub name: Option<String>,
    pub url: Option<String>,
    pub downloads: Option<LibraryDownloads>,
    pub rules: Option<Vec<Rule>>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDownloads {
    pub artifact: Option<Artifact>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub path: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub action: Option<String>,
    pub os: Option<RuleOs>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleOs {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataEntry {
    #[serde(default)]
    pub client: Option<String>,
    #[serde(default)]
    pub server: Option<String>,
}

/// Processor configuration from Forge installer
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Processor {
    #[serde(default)]
    pub jar: Option<String>,
    #[serde(default)]
    pub classpath: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub outputs: Option<HashMap<String, String>>,
    #[serde(default)]
    pub min_java_version: Option<i32>,
}

// ============ Constants ============

const FORGE_MAVEN: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge";
const NEOFORGE_MAVEN: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge";
const BMCLAPI_FORGE_BASE: &str = "https://bmclapi2.bangbang93.com/forge";

/// BMCLAPI response structure for Forge versions
#[derive(Debug, serde::Deserialize)]
pub struct BmclForgeVersion {
    pub version: String,
    pub build: Option<u32>,
}

/// Maven XML metadata structure for parsing version lists
#[derive(Debug, Deserialize)]
struct MavenMetadata {
    #[serde(rename = "versioning")]
    versioning: Option<MavenVersioning>,
}

#[derive(Debug, Deserialize)]
struct MavenVersioning {
    #[serde(rename = "version", default)]
    versions: Option<Vec<String>>,
    #[serde(rename = "latest", default)]
    latest: Option<String>,
    #[serde(rename = "release", default)]
    release: Option<String>,
}

// ============ Version Parsing Helpers ============

/// Parse a version string to extract MC version
/// Example: "1.20.1-47.1.0" -> mc_version = "1.20.1", loader = "47.1.0"
fn parse_forge_version(version: &str) -> Option<(String, String)> {
    // Pattern: MC_VERSION-FORGE_VERSION
    if let Some(dash_idx) = version.rfind('-') {
        let mc_version = version[..dash_idx].to_string();
        let forge_version = version[dash_idx + 1..].to_string();

        // Validate MC version format (should start with a number)
        if mc_version.starts_with('1') || mc_version.starts_with('0') {
            return Some((mc_version, forge_version));
        }
    }
    None
}

/// Get all available Forge versions from Maven metadata
async fn fetch_forge_versions(maven_base: &str) -> Result<Vec<String>, String> {
    let client = crate::core::utils::get_http_client().clone();

    // Try XML metadata first (more reliable for Maven)
    let url = format!("{}/maven-metadata.xml", maven_base);

    let response = match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => resp,
        _ => {
            // Try alternative URL format
            let alt_url = format!("{}/maven-metadata.xml", maven_base.trim_end_matches("/"));
            client
                .get(&alt_url)
                .send()
                .await
                .map_err(|e| format!("Failed to fetch version list: {}", e))?
        }
    };

    if !response.status().is_success() {
        return Err(format!("Failed to fetch versions: {}", response.status()));
    }

    let body = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response: {}", e))?;

    // Parse XML metadata using serde-xml-rs
    let xml_meta: MavenMetadata = serde_xml_rs::from_str(&body)
        .map_err(|e| format!("Failed to parse XML metadata: {}", e))?;

    // Extract versions from the structure
    let versions: Vec<String> = xml_meta
        .versioning
        .and_then(|v| v.versions)
        .unwrap_or_default();

    Ok(versions)
}

/// Fetch available Forge versions, filtered by Minecraft version
/// Uses BMCLAPI for stable and fast access in China
#[tauri::command]
pub async fn get_forge_loaders(mc_version: String) -> Result<LoaderVersionList, AppError> {
    let settings = crate::core::settings::get_launcher_settings_sync();

    if settings.download_source == crate::core::settings::DownloadSource::Official {
        tracing::debug!(
            "Fetching Forge loaders for Minecraft {} via Official Maven",
            mc_version
        );
        let versions = fetch_forge_versions(FORGE_MAVEN).await.unwrap_or_default();

        // Filter by MC version prefix and sort
        let mut filtered: Vec<String> = versions
            .into_iter()
            .filter(|v| v.starts_with(&format!("{}-", mc_version)))
            .collect();
        filtered.sort_by(|a, b| compare_versions(b, a));

        let loader_versions: Vec<LoaderVersion> = filtered
            .into_iter()
            .map(|v| LoaderVersion {
                version: v.clone(),
                mc_version: mc_version.clone(),
                installer_url: format!("{}/{}/forge-{}-installer.jar", FORGE_MAVEN, v, v),
            })
            .collect();

        return Ok(LoaderVersionList {
            versions: loader_versions,
        });
    }

    tracing::debug!(
        "Fetching Forge loaders for Minecraft {} via BMCLAPI",
        mc_version
    );

    let url = format!("{}/minecraft/{}", BMCLAPI_FORGE_BASE, mc_version);
    let client = crate::core::utils::get_http_client().clone();

    let response = match client.get(&url).send().await {
        Ok(resp) => resp,
        Err(e) => {
            tracing::warn!("BMCLAPI request failed: {}", e);
            return Ok(LoaderVersionList { versions: vec![] });
        }
    };

    if !response.status().is_success() {
        tracing::warn!(
            "BMCLAPI returned error status for Forge: {}",
            response.status()
        );
        return Ok(LoaderVersionList { versions: vec![] });
    }

    let mut versions: Vec<BmclForgeVersion> = match response.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Failed to parse Forge response: {}", e);
            return Ok(LoaderVersionList { versions: vec![] });
        }
    };

    versions.sort_by(|a, b| compare_versions(&b.version, &a.version));

    let loader_versions: Vec<LoaderVersion> = versions
        .into_iter()
        .map(|v| {
            let full_version = format!("{}-{}", mc_version, v.version);
            let replaced_maven =
                crate::core::settings::replace_download_url(FORGE_MAVEN, &settings.download_source);
            LoaderVersion {
                version: full_version.clone(),
                mc_version: mc_version.clone(),
                installer_url: format!(
                    "{}/{}/forge-{}-installer.jar",
                    replaced_maven, full_version, full_version
                ),
            }
        })
        .collect();

    Ok(LoaderVersionList {
        versions: loader_versions,
    })
}

/// Fetch available NeoForge versions, filtered by Minecraft version
/// Uses BMCLAPI for stable access - correct endpoint: /neoforge/list/{mc_version}
#[tauri::command]
pub async fn get_neoforge_loaders(mc_version: String) -> Result<LoaderVersionList, AppError> {
    let settings = crate::core::settings::get_launcher_settings_sync();

    if settings.download_source == crate::core::settings::DownloadSource::Official {
        tracing::debug!(
            "Fetching NeoForge loaders for Minecraft {} via Official Maven",
            mc_version
        );
        let versions = fetch_forge_versions(NEOFORGE_MAVEN)
            .await
            .unwrap_or_default();

        let mc_parts: Vec<&str> = mc_version.split('.').collect();
        let prefix = if mc_parts.len() >= 2 {
            let minor = mc_parts[1];
            if mc_parts.len() >= 3 {
                format!("{}.{}.", minor, mc_parts[2])
            } else {
                format!("{}.0.", minor)
            }
        } else {
            "".to_string()
        };
        let mut filtered: Vec<String> = versions
            .into_iter()
            .filter(|v| v.starts_with(&prefix))
            .collect();
        filtered.sort_by(|a, b| compare_versions(b, a));

        let loader_versions: Vec<LoaderVersion> = filtered
            .into_iter()
            .map(|v| LoaderVersion {
                version: v.clone(),
                mc_version: mc_version.clone(),
                installer_url: format!("{}/{}/neoforge-{}-installer.jar", NEOFORGE_MAVEN, v, v),
            })
            .collect();

        return Ok(LoaderVersionList {
            versions: loader_versions,
        });
    }

    tracing::debug!(
        "Fetching NeoForge loaders for Minecraft {} via BMCLAPI",
        mc_version
    );

    let client = crate::core::utils::get_http_client().clone();

    let url = format!(
        "https://bmclapi2.bangbang93.com/neoforge/list/{}",
        mc_version
    );

    let response = match client.get(&url).send().await {
        Ok(resp) => resp,
        Err(e) => {
            tracing::warn!("BMCLAPI NeoForge request failed: {}", e);
            return Ok(LoaderVersionList { versions: vec![] });
        }
    };

    if !response.status().is_success() {
        tracing::warn!("BMCLAPI NeoForge returned status: {}", response.status());
        return Ok(LoaderVersionList { versions: vec![] });
    }

    let json_data: serde_json::Value = match response.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Failed to parse NeoForge response: {}", e);
            return Ok(LoaderVersionList { versions: vec![] });
        }
    };

    let mut versions: Vec<String> = Vec::new();

    if let Some(array) = json_data.as_array() {
        for item in array {
            if let Some(obj) = item.as_object() {
                if let Some(v) = obj.get("version").and_then(|v| v.as_str()) {
                    versions.push(v.to_string());
                }
            }
        }
    }
    versions.sort_by(|a, b| compare_versions(b, a));

    let replaced_maven =
        crate::core::settings::replace_download_url(NEOFORGE_MAVEN, &settings.download_source);
    let loader_versions: Vec<LoaderVersion> = versions
        .into_iter()
        .map(|v| LoaderVersion {
            version: v.clone(),
            mc_version: mc_version.clone(),
            installer_url: format!("{}/{}/neoforge-{}-installer.jar", replaced_maven, v, v),
        })
        .collect();

    Ok(LoaderVersionList {
        versions: loader_versions,
    })
}

/// Extract files from a ZIP (JAR) archive - synchronous version to avoid Send issues
fn extract_zip_entry_sync(
    zip_path: &PathBuf,
    entry_name: &str,
    dest_path: &PathBuf,
) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| format!("Failed to open ZIP: {}", e))?;

    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Failed to read ZIP archive: {}", e))?;

    let mut entry = archive
        .by_name(entry_name)
        .map_err(|e| format!("Entry {} not found in ZIP: {}", entry_name, e))?;

    let mut buffer = Vec::new();
    entry
        .read_to_end(&mut buffer)
        .map_err(|e| format!("Failed to read entry: {}", e))?;

    // Create parent directories (this part is fine to do outside the blocking call)
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory: {}", e))?;
    }

    std::fs::write(dest_path, &buffer)
        .map_err(|e| format!("Failed to write extracted file: {}", e))?;

    Ok(())
}

/// Extract files from a ZIP (JAR) archive - async wrapper
async fn extract_zip_entry(
    zip_path: &std::path::Path,
    entry_name: &str,
    dest_path: &std::path::Path,
) -> Result<(), String> {
    // Use spawn_blocking to run the synchronous ZIP operations
    let zip_path = zip_path.to_path_buf();
    let entry_name = entry_name.to_string();
    let dest_path = dest_path.to_path_buf();

    tokio::task::spawn_blocking(move || extract_zip_entry_sync(&zip_path, &entry_name, &dest_path))
        .await
        .map_err(|e| format!("Task join error: {}", e))?
}

fn should_download_library_json(lib: &serde_json::Value) -> bool {
    should_download_library_json_for_target(lib, std::env::consts::OS, std::env::consts::ARCH)
}

fn should_download_library_json_for_target(
    lib: &serde_json::Value,
    target_os: &str,
    target_arch: &str,
) -> bool {
    // Skip server-only libraries
    if lib.get("clientreq").and_then(|c| c.as_bool()) == Some(false) {
        return false;
    }

    // If no rules, always download.
    let Some(rules) = lib.get("rules").and_then(|r| r.as_array()) else {
        return true;
    };
    if rules.is_empty() {
        return true;
    }

    // Start allowed only when the first rule is a disallow rule; otherwise default-deny
    // so allow-lists for specific OS/arch combinations exclude non-matching platforms.
    let mut should_allow = rules
        .first()
        .and_then(|first| first.get("action"))
        .and_then(|a| a.as_str())
        == Some("disallow");

    for rule in rules {
        if !rule_applies_to_target(rule, target_os, target_arch) {
            continue;
        }
        match rule.get("action").and_then(|a| a.as_str()) {
            Some("allow") => should_allow = true,
            Some("disallow") => should_allow = false,
            _ => {}
        }
    }

    should_allow
}

fn rule_applies_to_target(rule: &serde_json::Value, target_os: &str, target_arch: &str) -> bool {
    let Some(os) = rule.get("os") else {
        return true;
    };
    let os_matches = os
        .get("name")
        .and_then(|n| n.as_str())
        .is_none_or(|name| matches_target_os(name, target_os));
    let arch_matches = os
        .get("arch")
        .and_then(|a| a.as_str())
        .is_none_or(|arch| matches_target_arch(arch, target_arch));
    os_matches && arch_matches
}

fn collect_install_profile_libraries(
    install_profile_value: &serde_json::Value,
    install_profile: &ForgeInstallProfile,
) -> Vec<serde_json::Value> {
    if let Some(profile_libs) = install_profile_value
        .get("libraries")
        .and_then(|l| l.as_array())
    {
        return profile_libs.clone();
    }

    serde_json::to_value(&install_profile.libraries)
        .ok()
        .and_then(|val| val.as_array().cloned())
        .unwrap_or_default()
}

fn matches_target_os(rule_os: &str, target_os: &str) -> bool {
    match rule_os {
        "windows" => target_os == "windows",
        "osx" | "macos" => target_os == "macos",
        "linux" => target_os == "linux",
        _ => false,
    }
}

fn matches_target_arch(rule_arch: &str, target_arch: &str) -> bool {
    match rule_arch.to_ascii_lowercase().as_str() {
        "x86" => target_arch == "x86",
        "32" => matches!(target_arch, "x86" | "arm"),
        "x64" | "amd64" | "x86_64" => target_arch == "x86_64",
        "64" => matches!(target_arch, "x86_64" | "aarch64"),
        "arm64" | "aarch64" => target_arch == "aarch64",
        "arm" => target_arch == "arm",
        _ => false,
    }
}

/// Convert Maven coordinate to local file path
/// Example: "net.minecraft:client:1.20.1-patched" -> "net/minecraft/client/1.20.1/client-1.20.1-patched.jar"
fn maven_name_to_path(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() >= 3 {
        let group = parts[0].replace('.', "/");
        let artifact = parts[1];
        let version = parts[2];
        // Handle classifier (e.g., "patched")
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

/// Get download URL for a library from its JSON definition
fn get_library_download_info_json(
    lib: &serde_json::Value,
    source: &crate::core::settings::DownloadSource,
) -> Option<(String, String)> {
    // Try downloads.artifact first (this is the standard Mojang/Forge format)
    if let Some(downloads) = lib.get("downloads") {
        if let Some(artifact) = downloads.get("artifact") {
            if let Some(url) = artifact.get("url").and_then(|u| u.as_str()) {
                if !url.is_empty() {
                    if let Some(path) = artifact.get("path").and_then(|p| p.as_str()) {
                        let lib_path = if path.starts_with("libraries/") {
                            path.to_string()
                        } else {
                            format!("libraries/{}", path)
                        };
                        let replaced_url = crate::core::settings::replace_download_url(url, source);
                        return Some((replaced_url, lib_path));
                    }
                }
            }
        }

        // If it has a downloads block, we should trust it. If artifact is missing, it's likely a native-only lib.
        // DO NOT fallback to Maven coordinates.
        return None;
    }

    // Fallback to Maven coordinate format
    let name = lib.get("name")?.as_str()?;
    let path = maven_name_to_path(name)?;

    let group = name.split(':').next().unwrap_or("");
    let base_url = if group == "net.minecraft" {
        "https://libraries.minecraft.net/"
    } else if group == "net.minecraftforge" {
        "https://maven.minecraftforge.net/"
    } else if group.starts_with("net.neoforged") {
        "https://maven.neoforged.net/releases/"
    } else {
        lib.get("url")
            .and_then(|u| u.as_str())
            .unwrap_or("https://libraries.minecraft.net/")
    };

    let download_url = format!("{}{}", base_url, path);
    let replaced_url = crate::core::settings::replace_download_url(&download_url, source);

    Some((replaced_url, format!("libraries/{}", path)))
}

pub struct InstallForgeOptions {
    pub mc_version: String,
    pub loader_version: String,
    pub loader_type: String, // "forge" or "neoforge"
    pub custom_instance_name: String,
    pub is_dependency: Option<bool>,
    pub is_existing_instance: Option<bool>,
}

pub struct InstallForgeTask {
    pub options: InstallForgeOptions,
}

impl InstallForgeTask {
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
                weight: 20,
            },
            crate::core::task::state::SubTaskState {
                key: "install_loader".to_string(),
                name: "Run installer".to_string(),
                status: crate::core::task::state::SubTaskStatus::Pending,
                current: 0,
                total: 100,
                weight: 25,
            },
        ]);
        tasks
    }
}

#[async_trait::async_trait]
impl ExecutableTask for InstallForgeTask {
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
                loader_label: "Forge/NeoForge",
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

impl InstallForgeTask {
    async fn execute_inner(
        &self,
        ctx: &TaskContext,
        instance_dir: &std::path::Path,
        json_bak: &std::path::Path,
        config_bak: &std::path::Path,
    ) -> Result<(), TaskError> {
        let mc_version = &self.options.mc_version;
        let loader_version = &self.options.loader_version;
        let loader_type = &self.options.loader_type;
        let custom_instance_name = &self.options.custom_instance_name;
        let is_dependency = self.options.is_dependency;
        tracing::info!(
            "Installing {} instance: {} (MC {} + Loader {})",
            loader_type,
            custom_instance_name,
            mc_version,
            loader_version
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

        let mc_version_parsed = mc_version
            .split('.')
            .map(|s| s.parse::<u32>().unwrap_or(0))
            .collect::<Vec<u32>>();
        let is_legacy_neoforge = mc_version_parsed.len() >= 2
            && mc_version_parsed[0] == 1
            && (mc_version_parsed[1] < 20
                || (mc_version_parsed[1] == 20
                    && mc_version_parsed.get(2).copied().unwrap_or(0) < 4));

        let maven_base = if loader_type == "neoforge" {
            if is_legacy_neoforge {
                "https://maven.neoforged.net/releases/net/neoforged/forge"
            } else {
                NEOFORGE_MAVEN
            }
        } else {
            FORGE_MAVEN
        };

        let client = crate::core::utils::get_http_client().clone();

        // ========== Step 1: Ensure base vanilla version is installed ==========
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
            tracing::info!(
                "Base Minecraft {} not installed, installing first...",
                mc_version
            );

            ctx.update_progress(0, 0, "Installing base Minecraft...")
                .await;

            // Get version JSON URL from Mojang
            let manifest_url = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
            let manifest_url = crate::core::settings::replace_download_url(
                manifest_url,
                &settings.download_source,
            );
            let manifest: serde_json::Value = client
                .get(&manifest_url)
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
                .map_err(|e| {
                    TaskError::ExecutionError(format!("Failed to fetch version manifest: {}", e))
                })?
                .json()
                .await
                .map_err(|e| {
                    TaskError::ExecutionError(format!("Failed to parse version manifest: {}", e))
                })?;

            // Find the version URL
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
            ctx.set_total_steps(3).await;
            // ========== Step 2: Download and extract Forge installer ==========
            ctx_resolve
                .update_progress(0, 100, "Downloading Forge installer...")
                .await;
        } else {
            ctx_resolve
                .update_progress(0, 100, "Downloading Forge installer...")
                .await;
        }

        let prefix = if loader_type == "neoforge" {
            if is_legacy_neoforge {
                "forge"
            } else {
                "neoforge"
            }
        } else {
            "forge"
        };

        let full_loader_version = if loader_type == "neoforge" {
            loader_version.to_string()
        } else {
            if loader_version.starts_with(&format!("{}-", mc_version)) {
                loader_version.to_string()
            } else {
                format!("{}-{}", mc_version, loader_version)
            }
        };

        let maven_base_replaced =
            crate::core::settings::replace_download_url(maven_base, &settings.download_source);

        let mut urls_to_try = vec![format!(
            "{}/{}/{}-{}-installer.jar",
            maven_base_replaced, full_loader_version, prefix, full_loader_version
        )];

        if maven_base_replaced != maven_base {
            urls_to_try.push(format!(
                "{}/{}/{}-{}-installer.jar",
                maven_base, full_loader_version, prefix, full_loader_version
            ));
        }

        // Create temp directory for installer
        let temp_dir =
            std::env::temp_dir().join(format!("dawnland-forge-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).await.map_err(|e| {
            TaskError::ExecutionError(format!("Failed to create temp directory: {}", e))
        })?;

        let installer_path =
            temp_dir.join(format!("{}-{}-installer.jar", prefix, full_loader_version));

        let mut installer_bytes = None;
        let mut last_error = String::new();

        for url in urls_to_try {
            tracing::info!("Downloading Forge installer from: {}", url);
            match client.get(&url).send().await {
                Ok(response) => {
                    if response.status().is_success() {
                        match response.bytes().await {
                            Ok(bytes) => {
                                installer_bytes = Some(bytes);
                                break;
                            }
                            Err(e) => {
                                last_error =
                                    format!("Failed to read installer bytes from {}: {}", url, e);
                                tracing::warn!("{}", last_error);
                            }
                        }
                    } else {
                        last_error = format!(
                            "Installer download failed with status: {}. URL: {}",
                            response.status(),
                            url
                        );
                        tracing::warn!("{}", last_error);
                    }
                }
                Err(e) => {
                    last_error = format!("Failed to request installer from {}: {}", url, e);
                    tracing::warn!("{}", last_error);
                }
            }
        }

        let installer_bytes = installer_bytes.ok_or_else(|| {
            TaskError::ExecutionError(format!(
                "All download attempts failed. Last error: {}",
                last_error
            ))
        })?;

        fs::write(&installer_path, &installer_bytes)
            .await
            .map_err(|e| TaskError::ExecutionError(format!("Failed to save installer: {}", e)))?;

        tracing::debug!("Installer saved to: {:?}", installer_path);

        // Extract install_profile.json and version.json from installer
        let extract_dir = temp_dir.join("extracted");
        fs::create_dir_all(&extract_dir).await.map_err(|e| {
            TaskError::ExecutionError(format!("Failed to create extract directory: {}", e))
        })?;

        let profile_path = extract_dir.join("install_profile.json");
        let version_json_path = extract_dir.join("version.json");

        // Extract files from JAR (which is a ZIP)
        extract_zip_entry(&installer_path, "install_profile.json", &profile_path)
            .await
            .map_err(TaskError::ExecutionError)?;

        // Read and parse the install profile
        let profile_content = fs::read_to_string(&profile_path).await.map_err(|e| {
            TaskError::ExecutionError(format!("Failed to read install profile: {}", e))
        })?;

        let install_profile_value: serde_json::Value = serde_json::from_str(&profile_content)
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to parse install profile: {}", e))
            })?;

        let install_profile: ForgeInstallProfile =
            serde_json::from_value(install_profile_value.clone()).map_err(|e| {
                TaskError::ExecutionError(format!("Failed to deserialize install profile: {}", e))
            })?;

        let mut version_json: serde_json::Value = match extract_zip_entry(
            &installer_path,
            "version.json",
            &version_json_path,
        )
        .await
        {
            Ok(_) => {
                let version_json_content =
                    fs::read_to_string(&version_json_path).await.map_err(|e| {
                        TaskError::ExecutionError(format!("Failed to read version JSON: {}", e))
                    })?;
                serde_json::from_str(&version_json_content).map_err(|e| {
                    TaskError::ExecutionError(format!("Failed to parse version JSON: {}", e))
                })?
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to extract version.json (might be legacy Forge): {}",
                    e
                );
                if let Some(version_info) = install_profile_value.get("versionInfo") {
                    version_info.clone()
                } else {
                    return Err(TaskError::ExecutionError(
                        "version.json not found and no versionInfo found in install_profile.json"
                            .to_string(),
                    ));
                }
            }
        };

        let original_id = version_json
            .get("id")
            .and_then(|id| id.as_str())
            .unwrap_or("")
            .to_string();
        let original_dir_existed_before = !original_id.is_empty()
            && crate::core::fs_utils::is_safe_single_name(&original_id)
            && base_dir.join("versions").join(&original_id).exists();
        tracing::debug!("Parsed Forge version JSON, original id: {:?}", original_id);

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        ctx_resolve
            .update_progress(100, 100, "Installer resolved")
            .await;
        // ========== Step 3: Download Forge libraries ==========
        let ctx_libs = ctx.with_sub_task("download_loader_libs");
        ctx_libs
            .update_progress(0, 0, "Resolving Forge libraries")
            .await;

        let mut tasks: Vec<crate::downloader::DownloadTask> = Vec::new();

        let mut all_libraries = Vec::new();

        // Add libraries from the version JSON
        if let Some(libraries) = version_json.get("libraries").and_then(|l| l.as_array()) {
            all_libraries.extend(libraries.clone());
        }

        // Add libraries from install_profile.json (required by installer processors like neoform),
        // preferring the original JSON array so rule fields such as os.arch are preserved verbatim.
        all_libraries.extend(collect_install_profile_libraries(
            &install_profile_value,
            &install_profile,
        ));

        tracing::debug!(
            "Processing {} libraries from Forge version and install profile",
            all_libraries.len()
        );

        for lib in all_libraries.iter() {
            // Debug: log library name
            if let Some(name) = lib.get("name").and_then(|n| n.as_str()) {
                if name.contains("patched") || name.contains("client") {
                    tracing::trace!("Processing client/patched library: {}", name);
                }
            }

            if !should_download_library_json(lib) {
                continue;
            }

            if let Some((url, path)) =
                get_library_download_info_json(lib, &settings.download_source)
            {
                let dest = base_dir.join(&path);

                // Exclude empty URLs, we only download if there's a valid URL
                if !url.is_empty() {
                    tracing::trace!("Added Forge library: {} -> {}", path, url);
                    let hash = lib
                        .get("downloads")
                        .and_then(|d| d.get("artifact"))
                        .and_then(|a| a.get("sha1"))
                        .and_then(|s| s.as_str())
                        .map(String::from);

                    tasks.push(crate::downloader::DownloadTask::new(
                        url,
                        dest.to_string_lossy().to_string(),
                        hash,
                        None,
                    ));
                }
            }
        }

        let total_tasks = tasks.len();
        tracing::info!("Resolved {} Forge library files", total_tasks);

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

        let ctx_install = ctx.with_sub_task("install_loader");
        // ========== Step 3.5: Run Forge Installer Processors ==========
        ctx_install
            .update_progress(
                0,
                100,
                "Running Forge processors (this may take a while)...",
            )
            .await;

        if !install_profile.processors.is_empty() {
            tracing::info!("Running Forge installer processors...");

            let mut java_exec = "java".to_string();
            if let Ok(javas) = crate::core::java::scan_local_javas().await {
                if !javas.is_empty() {
                    java_exec = javas[0].path.clone();
                }
            }

            // Forge/NeoForge installer requires launcher_profiles.json to exist, otherwise it aborts
            let launcher_profiles_path = base_dir.join("launcher_profiles.json");
            if !launcher_profiles_path.exists() {
                if let Err(e) = fs::write(&launcher_profiles_path, "{ \"profiles\": {} }").await {
                    tracing::warn!("Failed to create dummy launcher_profiles.json: {}", e);
                } else {
                    tracing::info!("Created dummy launcher_profiles.json for the installer");
                }
            }

            let temp_vanilla_dir = base_dir.join("versions").join(mc_version);
            let mut created_temp_vanilla = false;
            if effective_is_dep && !temp_vanilla_dir.exists() {
                let _ =
                    crate::core::utils::copy_dir_all(&base_version_dir, &temp_vanilla_dir).await;
                created_temp_vanilla = true;
            }

            let stderr_tail = std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::VecDeque::<String>::with_capacity(30),
            ));

            let run_result: Result<std::process::ExitStatus, TaskError> = async {
                let mut child = match crate::core::utils::create_hidden_command(&java_exec)
                    .arg("-jar")
                    .arg(&installer_path)
                    .arg("--installClient")
                    .arg(base_dir.to_string_lossy().to_string())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(e) => {
                        let err_msg = format!(
                            "Failed to execute Forge installer: {}. Make sure Java is installed.",
                            e
                        );
                        tracing::warn!("{}", err_msg);
                        return Err(TaskError::ExecutionError(err_msg));
                    }
                };

                let stdout = child.stdout.take().expect("Failed to get stdout");
                let stderr = child.stderr.take().expect("Failed to get stderr");

                use tokio::io::AsyncBufReadExt;
                use tracing::Instrument;
                let mut stdout_reader = tokio::io::BufReader::new(stdout).lines();
                let mut stderr_reader = tokio::io::BufReader::new(stderr).lines();
                let current_span = tracing::Span::current();

                let ctx_clone1 = ctx_install.clone();
                let stdout_task = tokio::spawn(
                    async move {
                        while let Ok(Some(line)) = stdout_reader.next_line().await {
                            tracing::trace!("Forge stdout: {}", line);
                            let display_line = if line.len() > 120 {
                                format!("{}...", crate::core::utils::truncate_utf8(&line, 120))
                            } else {
                                line
                            };
                            ctx_clone1.update_progress(0, 100, &display_line).await;
                        }
                    }
                    .instrument(current_span.clone()),
                );

                let ctx_clone2 = ctx_install.clone();
                let stderr_tail_clone = stderr_tail.clone();
                let stderr_task = tokio::spawn(
                    async move {
                        while let Ok(Some(line)) = stderr_reader.next_line().await {
                            tracing::debug!("Forge stderr: {}", line);
                            {
                                let mut buf = stderr_tail_clone.lock().await;
                                if buf.len() >= 30 {
                                    buf.pop_front();
                                }
                                buf.push_back(line.clone());
                            }
                            let display_line = if line.len() > 120 {
                                format!("{}...", crate::core::utils::truncate_utf8(&line, 120))
                            } else {
                                line
                            };
                            ctx_clone2.update_progress(0, 100, &display_line).await;
                        }
                    }
                    .instrument(current_span),
                );
                let status = tokio::select! {
                    res = child.wait() => {
                        res.map_err(|e| TaskError::ExecutionError(format!("Failed to wait on Forge installer: {}", e)))?
                    }
                    _ = ctx_install.wait_cancelled() => {
                        crate::core::utils::kill_process_tree(&mut child).await;
                        return Err(TaskError::ExecutionError("Installation cancelled by user".to_string()));
                    }
                };

                let _ = stdout_task.await;
                let _ = stderr_task.await;
                Ok(status)
            }
            .await;

            if created_temp_vanilla {
                let _ = fs::remove_dir_all(&temp_vanilla_dir).await;
                tracing::debug!("Cleaned up temporary vanilla base directory");
            }

            let status = run_result?;

            if !status.success() {
                let err_msg = format!(
                    "Forge installer failed to run processors with exit code: {:?}",
                    status.code()
                );
                let tail_lines: Vec<String> = stderr_tail.lock().await.iter().cloned().collect();
                if tail_lines.is_empty() {
                    tracing::error!("{}", err_msg);
                } else {
                    tracing::error!("{} (stderr tail: {})", err_msg, tail_lines.join(" | "));
                }
                return Err(TaskError::ExecutionError(err_msg));
            } else {
                tracing::info!("Forge installer processors completed successfully");
                ctx_install
                    .update_progress(100, 100, "Forge installer processors completed")
                    .await;
            }
        } else {
            tracing::info!("Legacy Forge installer detected, skipping processors. Manually extracting forge universal jar...");
            if let Some(install_info) = &install_profile.install {
                if let Some(maven_path) =
                    crate::core::mojang::maven_name_to_path(&install_info.path)
                {
                    let dest_jar = base_dir.join("libraries").join(&maven_path);
                    if let Some(parent) = dest_jar.parent() {
                        let _ = fs::create_dir_all(parent).await;
                    }
                    if let Err(e) =
                        extract_zip_entry(&installer_path, &install_info.file_path, &dest_jar).await
                    {
                        tracing::warn!("Failed to extract legacy forge universal jar: {}", e);
                    } else {
                        tracing::info!("Extracted legacy forge universal jar to {:?}", dest_jar);
                    }
                }
            }
            ctx_install
                .update_progress(100, 100, "Legacy Forge extraction completed")
                .await;
        }

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }
        // ========== Step 4: Create the final version JSON ==========
        if !is_dep {
            ctx.next_step("Setting up Forge instance...").await;
        } else {
            ctx.update_progress(0, 0, "Setting up Forge instance...")
                .await;
        }
        let version_dir = instance_dir;

        fs::create_dir_all(version_dir).await.map_err(|e| {
            TaskError::ExecutionError(format!("Failed to create version directory: {}", e))
        })?;

        // Modify the version JSON to use our custom instance name
        if let Some(obj) = version_json.as_object_mut() {
            obj.insert("id".to_string(), serde_json::json!(custom_instance_name));
            // Point to base version for inheritsFrom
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

            // Fix logging file reference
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

        let final_version_json_path = version_dir.join(format!("{}.json", custom_instance_name));
        let final_json = serde_json::to_string_pretty(&version_json).map_err(|e| {
            TaskError::ExecutionError(format!("Failed to serialize version JSON: {}", e))
        })?;

        crate::core::fs_utils::write_file_atomic(&final_version_json_path, final_json.as_bytes())
            .await
            .map_err(|e| {
                TaskError::ExecutionError(format!("Failed to write version JSON: {}", e))
            })?;

        tracing::debug!(
            "Saved Forge version profile to: {:?}",
            final_version_json_path
        );

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        // ========== Step 5: Cleanup temp files and installer artifacts ==========
        // Note: In production, we might want to keep the installer for potential re-installs
        let _ = fs::remove_dir_all(&temp_dir).await;

        // The Forge/NeoForge installer automatically creates a profile in `versions/<original_id>`.
        // Since we created our own custom version directory, we should delete the one generated by the installer.
        if !original_id.is_empty()
            && crate::core::fs_utils::is_safe_single_name(&original_id)
            && original_id != *custom_instance_name
            && !original_dir_existed_before
        {
            let installer_generated_dir = base_dir.join("versions").join(&original_id);
            if installer_generated_dir.exists() {
                let _ = fs::remove_dir_all(&installer_generated_dir).await;
                tracing::debug!(
                    "Cleaned up installer-generated directory: {:?}",
                    installer_generated_dir
                );
            }
        }

        if !is_dep {
            crate::core::launcher::apply_global_game_settings(version_dir).await;
        }

        if ctx.is_cancelled() {
            return Err(TaskError::ExecutionError(
                "Installation cancelled by user".to_string(),
            ));
        }

        // ========== Step 6: Update dlml.json config atomically ==========
        crate::core::launcher::update_instance_config(version_dir, |config| {
            config.hidden = is_dependency.unwrap_or(false);
            config.loader_type = Some(if loader_type == "neoforge" {
                crate::models::instance::LoaderType::NeoForge
            } else {
                crate::models::instance::LoaderType::Forge
            });
            config.loader_version = Some(loader_version.clone());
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
        ctx.update_progress(0, 0, "Complete").await;

        tracing::info!(
            "{} instance '{}' installed successfully!",
            if loader_type == "neoforge" {
                "NeoForge"
            } else {
                "Forge"
            },
            custom_instance_name
        );

        Ok(())
    }
}

/// Install a Forge/NeoForge instance
#[tauri::command]
pub async fn install_forge_instance(
    mc_version: String,
    loader_version: String,
    loader_type: String, // "forge" or "neoforge"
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

    let task = InstallForgeTask {
        options: InstallForgeOptions {
            mc_version: mc_version.clone(),
            loader_version: loader_version.clone(),
            loader_type: loader_type.clone(),
            custom_instance_name: custom_instance_name.clone(),
            is_dependency,
            is_existing_instance: None,
        },
    };

    let task_id = match task_manager
        .spawn_task(
            TaskType::InstallForge {
                mc_version: mc_version.clone(),
                loader_version: loader_version.clone(),
                loader_type: loader_type.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_forge_version() {
        assert_eq!(
            parse_forge_version("1.20.1-47.1.0"),
            Some(("1.20.1".to_string(), "47.1.0".to_string()))
        );
        assert_eq!(
            parse_forge_version("1.16.5-36.2.39"),
            Some(("1.16.5".to_string(), "36.2.39".to_string()))
        );
        assert_eq!(
            parse_forge_version("1.8.9-11.15.1.2318-1.8.9"),
            Some(("1.8.9-11.15.1.2318".to_string(), "1.8.9".to_string()))
        );
        assert_eq!(parse_forge_version("invalid_version"), None);
    }

    #[test]
    fn test_maven_name_to_path() {
        assert_eq!(
            maven_name_to_path("net.minecraft:client:1.20.1-patched"),
            Some("net/minecraft/client/1.20.1-patched/client-1.20.1-patched.jar".to_string())
        );
        assert_eq!(
            maven_name_to_path("net.minecraftforge:forge:1.16.5"),
            Some("net/minecraftforge/forge/1.16.5/forge-1.16.5-universal.jar".to_string())
        );
        assert_eq!(maven_name_to_path("invalid:format"), None);
    }

    #[test]
    fn test_should_download_library_json() {
        let json_allow_windows = r#"{
            "name": "test:lib:1.0",
            "rules": [
                {
                    "action": "allow",
                    "os": { "name": "windows" }
                }
            ]
        }"#;

        let lib_allow_win: serde_json::Value = serde_json::from_str(json_allow_windows).unwrap();
        let is_windows = std::env::consts::OS == "windows";
        assert_eq!(should_download_library_json(&lib_allow_win), is_windows);
        assert!(should_download_library_json_for_target(
            &lib_allow_win,
            "windows",
            "x86_64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_allow_win,
            "linux",
            "x86_64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_allow_win,
            "macos",
            "aarch64"
        ));

        let json_disallow_osx = r#"{
            "name": "test:lib:2.0",
            "rules": [
                {
                    "action": "allow"
                },
                {
                    "action": "disallow",
                    "os": { "name": "osx" }
                }
            ]
        }"#;

        let lib_disallow_osx: serde_json::Value = serde_json::from_str(json_disallow_osx).unwrap();
        let is_macos = std::env::consts::OS == "macos";
        assert_eq!(should_download_library_json(&lib_disallow_osx), !is_macos);
        assert!(should_download_library_json_for_target(
            &lib_disallow_osx,
            "windows",
            "x86_64"
        ));
        assert!(should_download_library_json_for_target(
            &lib_disallow_osx,
            "linux",
            "x86_64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_disallow_osx,
            "macos",
            "aarch64"
        ));

        let json_no_rules = r#"{
            "name": "test:lib:3.0"
        }"#;
        let lib_no_rules: serde_json::Value = serde_json::from_str(json_no_rules).unwrap();
        assert!(should_download_library_json(&lib_no_rules));

        let json_clientreq_false = r#"{
            "name": "test:lib:4.0",
            "clientreq": false
        }"#;
        let lib_clientreq_false: serde_json::Value =
            serde_json::from_str(json_clientreq_false).unwrap();
        assert!(!should_download_library_json_for_target(
            &lib_clientreq_false,
            "linux",
            "x86_64"
        ));

        let json_allow_linux_arm64 = r#"{
            "name": "test:lib:5.0",
            "rules": [
                {
                    "action": "allow",
                    "os": { "name": "linux", "arch": "arm64" }
                }
            ]
        }"#;
        let lib_allow_linux_arm64: serde_json::Value =
            serde_json::from_str(json_allow_linux_arm64).unwrap();
        assert!(should_download_library_json_for_target(
            &lib_allow_linux_arm64,
            "linux",
            "aarch64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_allow_linux_arm64,
            "linux",
            "x86_64"
        ));

        let json_unconditional_disallow = r#"{
            "name": "test:lib:6.0",
            "rules": [
                { "action": "allow" },
                { "action": "disallow" }
            ]
        }"#;
        let lib_unconditional_disallow: serde_json::Value =
            serde_json::from_str(json_unconditional_disallow).unwrap();
        assert!(!should_download_library_json_for_target(
            &lib_unconditional_disallow,
            "windows",
            "x86_64"
        ));

        let json_arch_aliases = r#"{
            "name": "test:lib:7.0",
            "rules": [
                {
                    "action": "allow",
                    "os": { "name": "linux", "arch": "x86_64" }
                }
            ]
        }"#;
        let lib_arch_x86_64: serde_json::Value = serde_json::from_str(json_arch_aliases).unwrap();
        assert!(should_download_library_json_for_target(
            &lib_arch_x86_64,
            "linux",
            "x86_64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_arch_x86_64,
            "linux",
            "aarch64"
        ));

        let json_arch_64 = r#"{
            "name": "test:lib:8.0",
            "rules": [
                {
                    "action": "allow",
                    "os": { "arch": "64" }
                }
            ]
        }"#;
        let lib_arch_64: serde_json::Value = serde_json::from_str(json_arch_64).unwrap();
        assert!(should_download_library_json_for_target(
            &lib_arch_64,
            "windows",
            "x86_64"
        ));
        assert!(should_download_library_json_for_target(
            &lib_arch_64,
            "linux",
            "aarch64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_arch_64,
            "windows",
            "x86"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_arch_64,
            "linux",
            "arm"
        ));

        let json_arch_32 = r#"{
            "name": "test:lib:9.0",
            "rules": [
                {
                    "action": "allow",
                    "os": { "arch": "32" }
                }
            ]
        }"#;
        let lib_arch_32: serde_json::Value = serde_json::from_str(json_arch_32).unwrap();
        assert!(should_download_library_json_for_target(
            &lib_arch_32,
            "windows",
            "x86"
        ));
        assert!(should_download_library_json_for_target(
            &lib_arch_32,
            "linux",
            "arm"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_arch_32,
            "windows",
            "x86_64"
        ));
        assert!(!should_download_library_json_for_target(
            &lib_arch_32,
            "linux",
            "aarch64"
        ));
    }

    #[test]
    fn test_install_profile_deserialization_preserves_rule_arch() {
        let profile_json = r#"{
            "libraries": [
                {
                    "name": "test:native-linux:1.0",
                    "rules": [
                        {
                            "action": "allow",
                            "os": { "name": "linux", "arch": "x86_64" }
                        }
                    ]
                }
            ]
        }"#;

        let profile: ForgeInstallProfile = serde_json::from_str(profile_json).unwrap();
        let serialized = serde_json::to_value(&profile.libraries[0]).unwrap();
        assert!(should_download_library_json_for_target(
            &serialized,
            "linux",
            "x86_64"
        ));
        assert!(!should_download_library_json_for_target(
            &serialized,
            "linux",
            "aarch64"
        ));

        let raw_libs = collect_install_profile_libraries(
            &serde_json::from_str::<serde_json::Value>(profile_json).unwrap(),
            &profile,
        );
        assert_eq!(raw_libs.len(), 1);
        assert_eq!(
            raw_libs[0]["rules"][0]["os"]["arch"].as_str(),
            Some("x86_64")
        );

        let fallback_libs =
            collect_install_profile_libraries(&serde_json::json!({}), &profile);
        assert_eq!(fallback_libs.len(), 1);
        assert_eq!(
            fallback_libs[0]["rules"][0]["os"]["arch"].as_str(),
            Some("x86_64")
        );
    }

    #[test]
    fn test_get_library_download_info_json() {
        // Standard Forge artifact
        let json1 = r#"{
            "name": "org.ow2.asm:asm:9.5",
            "downloads": {
                "artifact": {
                    "path": "org/ow2/asm/asm/9.5/asm-9.5.jar",
                    "url": "https://maven.minecraftforge.net/org/ow2/asm/asm/9.5/asm-9.5.jar",
                    "sha1": "123",
                    "size": 123
                }
            }
        }"#;
        let lib1: serde_json::Value = serde_json::from_str(json1).unwrap();
        let info1 =
            get_library_download_info_json(&lib1, &crate::core::settings::DownloadSource::Official)
                .unwrap();
        assert_eq!(
            info1.0,
            "https://maven.minecraftforge.net/org/ow2/asm/asm/9.5/asm-9.5.jar"
        );
        assert_eq!(info1.1, "libraries/org/ow2/asm/asm/9.5/asm-9.5.jar");

        // Maven fallback format
        let json2 = r#"{
            "name": "net.minecraftforge:forge:1.20.1"
        }"#;
        let lib2: serde_json::Value = serde_json::from_str(json2).unwrap();
        let info2 =
            get_library_download_info_json(&lib2, &crate::core::settings::DownloadSource::Official)
                .unwrap();
        assert_eq!(info2.0, "https://maven.minecraftforge.net/net/minecraftforge/forge/1.20.1/forge-1.20.1-universal.jar");
        assert_eq!(
            info2.1,
            "libraries/net/minecraftforge/forge/1.20.1/forge-1.20.1-universal.jar"
        );
    }

    #[tokio::test]
    async fn test_forge_dependency_failure_triggers_cleanup_or_preservation() {
        let dir = tempfile::tempdir().unwrap();
        let versions_dir = dir.path().join("versions");
        let cache_root = dir.path().join("cache");
        let mut installing_cfg = crate::core::launcher::InstanceConfig {
            hidden: true,
            ..Default::default()
        };
        installing_cfg.set_status(crate::core::launcher::InstanceStatus::Installing);

        // 1. Processor error on incomplete Forge dependency cache -> removed cleanly
        let incomplete_id = "1.20.1-forge-47.2.0";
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
                loader_label: "Forge/NeoForge",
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
                    "Forge installer failed to run processors with exit code: Some(1)".to_string(),
                ))
            },
        )
        .await;
        assert!(err_res.is_err());
        assert!(!incomplete_dir.exists());

        // 2. Mid-processor cancellation on complete referenced Forge dependency cache -> preserved & reset to Ready
        let complete_id = "1.20.1-forge-47.3.0";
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

        let modpack_dir = versions_dir.join("modpack-forge");
        tokio::fs::create_dir_all(&modpack_dir).await.unwrap();
        tokio::fs::write(
            modpack_dir.join("modpack-forge.json"),
            format!(r#"{{"id":"modpack-forge","inheritsFrom":"{}"}}"#, complete_id),
        )
        .await
        .unwrap();

        let json_bak_2 = complete_dir.join(format!("{}.json.bak", complete_id));
        let config_bak_2 = complete_dir.join("dlml.json.bak");
        let cancel_res = crate::core::mod_loader::execute_loader_install_with_rollback(
            crate::core::mod_loader::LoaderRollbackContext {
                loader_label: "Forge/NeoForge",
                versions_dir: versions_dir.clone(),
                cache_root: cache_root.clone(),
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
        let recovered_2: crate::core::launcher::InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(complete_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            recovered_2.status,
            crate::core::launcher::InstanceStatus::Ready
        );

        // 3. Retry over pre-created incomplete referenced Forge cache where JSON is written before Err -> preserved & reset to Ready
        let retry_id = "1.20.1-forge-47.4.0";
        let retry_dir = cache_root.join(retry_id);
        tokio::fs::create_dir_all(&retry_dir).await.unwrap();
        crate::core::launcher::write_instance_config_atomic(
            &retry_dir.join("dlml.json"),
            &installing_cfg,
        )
        .await
        .unwrap();
        let modpack_retry_dir = versions_dir.join("modpack-forge-retry");
        tokio::fs::create_dir_all(&modpack_retry_dir).await.unwrap();
        tokio::fs::write(
            modpack_retry_dir.join("modpack-forge-retry.json"),
            format!(
                r#"{{"id":"modpack-forge-retry","inheritsFrom":"{}"}}"#,
                retry_id
            ),
        )
        .await
        .unwrap();

        let json_bak_3 = retry_dir.join(format!("{}.json.bak", retry_id));
        let config_bak_3 = retry_dir.join("dlml.json.bak");
        let retry_res = crate::core::mod_loader::execute_loader_install_with_rollback(
            crate::core::mod_loader::LoaderRollbackContext {
                loader_label: "Forge/NeoForge",
                versions_dir,
                cache_root,
                instance_dir: &retry_dir,
                instance_id: retry_id,
                is_existing: false,
                is_dep: true,
                json_bak: &json_bak_3,
                config_bak: &config_bak_3,
            },
            || false,
            || async {
                tokio::fs::write(
                    retry_dir.join(format!("{}.json", retry_id)),
                    format!(r#"{{"id":"{}","inheritsFrom":"1.20.1"}}"#, retry_id),
                )
                .await
                .unwrap();
                Err(TaskError::ExecutionError("Simulated post-write failure".to_string()))
            },
        )
        .await;
        assert!(retry_res.is_err());
        assert!(retry_dir.exists());
        let recovered_3: crate::core::launcher::InstanceConfig = serde_json::from_str(
            &tokio::fs::read_to_string(retry_dir.join("dlml.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            recovered_3.status,
            crate::core::launcher::InstanceStatus::Ready
        );
    }
}
