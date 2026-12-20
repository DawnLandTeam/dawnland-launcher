#![allow(dead_code)]
#![allow(unused_variables)]
#![allow(unused_imports)]
#![allow(unused_mut)]
//! Minecraft Launcher Engine
//! Handles JVM process spawning, natives extraction, and classpath construction.

use crate::auth::Account;
use crate::core::mojang::{get_minecraft_base, maven_name_to_path, Library, Rule, VersionMeta};
use crate::downloader::{run_batch_download, DownloadTask};
use crate::error::{AppError, DawnlandError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use sysinfo::System;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::fs;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

#[cfg(windows)]
#[derive(Debug)]
pub struct SafeJobHandle(pub windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for SafeJobHandle {}
#[cfg(windows)]
unsafe impl Sync for SafeJobHandle {}

#[cfg(windows)]
impl Drop for SafeJobHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct InstanceProcessHandle {
    pub pid: u32,
    pub game_dir: PathBuf,
    pub intentionally_killed: Arc<AtomicBool>,
    #[cfg(windows)]
    pub job_handle: Option<Arc<SafeJobHandle>>,
}

pub struct RunningInstances(pub Arc<Mutex<HashMap<String, InstanceProcessHandle>>>);

static AUTHLIB_INJECTOR_LOCK: std::sync::LazyLock<Mutex<()>> =
    std::sync::LazyLock::new(|| Mutex::new(()));

/// Coordinates instance launch startup (shared read lock) with portable JDK deletion
/// (exclusive write lock) so a JDK cannot be removed while a launch is resolving or spawning it.
pub(crate) static LAUNCH_STARTUP_LOCK: std::sync::LazyLock<tokio::sync::RwLock<()>> =
    std::sync::LazyLock::new(|| tokio::sync::RwLock::new(()));

impl RunningInstances {
    /// Checks if an instance is running, and validates that the PID is actually still alive in the OS.
    /// If the process has already exited or crashed, it automatically purges the stale entry.
    pub async fn is_instance_running(&self, instance_name: &str) -> bool {
        let name_lower = instance_name.to_lowercase();
        let mut map = self.0.lock().await;
        let matched_key = map.keys().find(|k| k.to_lowercase() == name_lower).cloned();
        if let Some(key) = matched_key {
            let pid = map.get(&key).map(|h| h.pid).unwrap_or(0);
            if pid > 0 {
                let mut sys = sysinfo::System::new();
                let pid_obj = sysinfo::Pid::from_u32(pid);
                sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid_obj]), true);
                if sys.process(pid_obj).is_some() {
                    return true;
                }
            }
            // Process is dead; clean up zombie entry
            map.remove(&key);
        }
        false
    }

    /// Returns all currently running instance names, cleaning up any dead processes.
    pub async fn get_running_instances(&self) -> std::collections::HashSet<String> {
        let mut map = self.0.lock().await;
        let pids: Vec<(String, u32)> = map.iter().map(|(k, v)| (k.clone(), v.pid)).collect();
        let mut dead = Vec::new();
        if !pids.is_empty() {
            let pid_objs: Vec<sysinfo::Pid> = pids.iter().map(|(_, p)| sysinfo::Pid::from_u32(*p)).collect();
            let mut sys = sysinfo::System::new();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&pid_objs), true);
            for (name, pid) in pids {
                if pid == 0 || sys.process(sysinfo::Pid::from_u32(pid)).is_none() {
                    dead.push(name);
                }
            }
        }
        for name in dead {
            map.remove(&name);
        }
        map.keys().cloned().collect()
    }

    /// Returns true if at least one tracked game process is still alive.
    pub async fn has_running_instances(&self) -> bool {
        !self.get_running_instances().await.is_empty()
    }

    /// Returns canonicalized executable paths for all currently alive tracked game processes.
    pub async fn get_running_java_paths(&self) -> Vec<PathBuf> {
        let mut map = self.0.lock().await;
        let pids: Vec<(String, u32)> = map.iter().map(|(k, v)| (k.clone(), v.pid)).collect();
        let mut dead = Vec::new();
        let mut exe_paths = Vec::new();
        if !pids.is_empty() {
            let pid_objs: Vec<sysinfo::Pid> =
                pids.iter().map(|(_, p)| sysinfo::Pid::from_u32(*p)).collect();
            let mut sys = sysinfo::System::new();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&pid_objs), true);
            for (name, pid) in pids {
                match sys.process(sysinfo::Pid::from_u32(pid)) {
                    Some(proc_info) if pid > 0 => {
                        if let Some(exe) = proc_info.exe() {
                            exe_paths.push(exe.to_path_buf());
                        }
                    }
                    _ => {
                        dead.push(name);
                    }
                }
            }
        }
        for name in dead {
            map.remove(&name);
        }
        exe_paths
    }

    /// Removes the instance entry only if it still belongs to `launch_flag`.
    /// Returns `true` if a newer replacement launch now owns the entry.
    pub async fn cleanup_exited_launch(
        &self,
        instance_name: &str,
        launch_flag: &Arc<AtomicBool>,
    ) -> bool {
        let mut map = self.0.lock().await;
        match map.get(instance_name) {
            Some(h) if Arc::ptr_eq(&h.intentionally_killed, launch_flag) => {
                map.remove(instance_name);
                false
            }
            Some(_) => true,
            None => false,
        }
    }
}

#[cfg(windows)]
pub fn create_instance_job_object(
    process_handle: windows_sys::Win32::Foundation::HANDLE,
) -> Result<SafeJobHandle, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

    if process_handle.is_null() || process_handle == INVALID_HANDLE_VALUE {
        return Err("Invalid process handle for Job assignment".to_string());
    }

    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() || job == INVALID_HANDLE_VALUE {
            return Err(format!(
                "Failed to create Job Object: {}",
                std::io::Error::last_os_error()
            ));
        }

        // Deliberately do NOT set JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE:
        // closing the stored handle on normal exit, crash, launcher shutdown, or handle
        // replacement must not terminate processes that should survive those events.
        // Forced stops explicitly call TerminateJobObject instead.
        let assign_res = AssignProcessToJobObject(job, process_handle);
        if assign_res == 0 {
            let err = std::io::Error::last_os_error();
            CloseHandle(job);
            return Err(format!("Failed to assign process handle to Job Object: {}", err));
        }

        Ok(SafeJobHandle(job))
    }
}

#[cfg(windows)]
pub fn terminate_instance_job_object(job: &SafeJobHandle) -> Result<(), String> {
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;
    unsafe {
        if TerminateJobObject(job.0, 0) != 0 {
            Ok(())
        } else {
            Err(format!(
                "TerminateJobObject failed: {}",
                std::io::Error::last_os_error()
            ))
        }
    }
}

fn normalize_path_for_compare(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim_end_matches('/');
    #[cfg(windows)]
    {
        trimmed.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

fn path_is_same_or_under(candidate: &Path, base: &Path) -> bool {
    let base_norm = normalize_path_for_compare(base);
    if base_norm.is_empty() {
        return false;
    }
    let cand_norm = normalize_path_for_compare(candidate);
    cand_norm == base_norm
        || cand_norm
            .strip_prefix(&base_norm)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn arg_references_game_dir(arg_raw: &str, game_dir: &Path) -> bool {
    let trimmed = arg_raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return false;
    }

    let check_value = |val: &str| -> bool {
        let clean = val.trim().trim_matches('"').trim_matches('\'');
        if clean.is_empty() {
            return false;
        }
        if path_is_same_or_under(Path::new(clean), game_dir) {
            return true;
        }
        let sep = if cfg!(windows) { ';' } else { ':' };
        if clean.contains(sep) {
            for segment in clean.split(sep) {
                let seg = segment.trim().trim_matches('"').trim_matches('\'');
                if !seg.is_empty() && path_is_same_or_under(Path::new(seg), game_dir) {
                    return true;
                }
            }
        }
        false
    };

    if check_value(trimmed) {
        return true;
    }

    if let Some((_, rhs)) = trimmed.split_once('=') {
        if check_value(rhs) {
            return true;
        }
    }

    false
}

/// Process attributes inspected when identifying companion / watchdog processes.
pub struct CompanionCandidate<'a> {
    pub pid: u32,
    pub parent_os_pid: Option<u32>,
    pub cmd: &'a [String],
    pub cwd: Option<&'a Path>,
}

/// Target Minecraft instance identity used to match companion / watchdog processes.
pub struct CompanionTarget<'a> {
    pub target_pid: u32,
    pub game_dir: &'a Path,
    pub self_pid: u32,
    pub allow_direct_child: bool,
}

/// Pure helper to check whether a process's metadata matches the signature of a watchdog / companion process
/// for a specific Minecraft instance (e.g. Crash Assistant, watchdog monitors).
pub fn matches_companion_criteria(
    candidate: &CompanionCandidate<'_>,
    target: &CompanionTarget<'_>,
) -> bool {
    if candidate.pid == 0 || candidate.pid == target.self_pid || candidate.pid == target.target_pid {
        return false;
    }

    // 1. Direct child in OS process tree (only while target_pid is still known alive)
    if target.allow_direct_child {
        if let Some(ppid) = candidate.parent_os_pid {
            if ppid == target.target_pid {
                return true;
            }
        }
    }

    let target_pid_str = target.target_pid.to_string();

    // 2. Check command line arguments for watchdog / companion patterns
    let mut has_parent_pid_flag = false;
    let mut matches_parent_pid = false;
    let mut has_crash_assistant_cue = false;
    let mut matches_game_dir = false;

    for (idx, arg_raw) in candidate.cmd.iter().enumerate() {
        let arg = arg_raw.trim().to_lowercase();
        if arg == "-parentpid" || arg == "--parentpid" {
            has_parent_pid_flag = true;
            if let Some(next_arg) = candidate.cmd.get(idx + 1) {
                if next_arg.trim() == target_pid_str {
                    matches_parent_pid = true;
                }
            }
        } else if let Some(val) = arg
            .strip_prefix("-parentpid=")
            .or_else(|| arg.strip_prefix("--parentpid="))
            .or_else(|| arg.strip_prefix("-parentpid:"))
            .or_else(|| arg.strip_prefix("--parentpid:"))
        {
            has_parent_pid_flag = true;
            if val.trim() == target_pid_str {
                matches_parent_pid = true;
            }
        }

        if arg.contains("crash_assistant") || arg.contains("crashassistant") {
            has_crash_assistant_cue = true;
        }

        if arg_references_game_dir(arg_raw, target.game_dir) {
            matches_game_dir = true;
        }
    }

    if matches_parent_pid {
        return true;
    }

    // Do not fall back to directory heuristics if the process explicitly tracks a different -parentPID.
    if has_parent_pid_flag {
        return false;
    }

    if has_crash_assistant_cue && matches_game_dir {
        return true;
    }

    // 3. Check cwd strictly under game_dir
    if let Some(cwd_path) = candidate.cwd {
        if path_is_same_or_under(cwd_path, target.game_dir) {
            let cwd_lower = cwd_path.to_string_lossy().to_lowercase();
            if has_crash_assistant_cue || cwd_lower.contains("crash_assistant") {
                return true;
            }
        }
    }

    false
}

pub fn is_instance_companion_process(
    process: &sysinfo::Process,
    target: &CompanionTarget<'_>,
) -> bool {
    let cmd_strings: Vec<String> = process
        .cmd()
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let candidate = CompanionCandidate {
        pid: process.pid().as_u32(),
        parent_os_pid: process.parent().map(|p| p.as_u32()),
        cmd: &cmd_strings,
        cwd: process.cwd(),
    };

    matches_companion_criteria(&candidate, target)
}

/// Pre-emptively terminates all companion / watchdog processes (like Crash Assistant)
/// for a target instance.
pub async fn terminate_instance_companions(
    parent_pid: u32,
    game_dir: &Path,
    allow_direct_child: bool,
) {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let target = CompanionTarget {
        target_pid: parent_pid,
        game_dir,
        self_pid: std::process::id(),
        allow_direct_child,
    };

    let mut companion_pids = Vec::new();
    for (pid, process) in sys.processes() {
        if is_instance_companion_process(process, &target) {
            companion_pids.push(pid.as_u32());
        }
    }

    if !companion_pids.is_empty() {
        tracing::info!(
            "Terminating {} companion/watchdog processes for PID {}: {:?}",
            companion_pids.len(),
            parent_pid,
            companion_pids
        );
        for comp_pid in companion_pids {
            let killed_directly = sys
                .process(sysinfo::Pid::from_u32(comp_pid))
                .is_some_and(|p| p.kill());
            if !killed_directly {
                #[cfg(windows)]
                {
                    let _ = crate::core::utils::create_hidden_command("taskkill")
                        .args(["/F", "/PID", &comp_pid.to_string()])
                        .output()
                        .await;
                }
                #[cfg(not(windows))]
                {
                    let _ = crate::core::utils::create_hidden_command("kill")
                        .args(["-9", &comp_pid.to_string()])
                        .output()
                        .await;
                }
            }
        }
    }
}

#[tauri::command]
pub async fn kill_instance(
    version_id: String,
    state: State<'_, RunningInstances>,
) -> Result<(), AppError> {
    let handle = {
        let map = state.0.lock().await;
        map.get(&version_id).cloned()
    };

    if let Some(handle) = handle {
        let was_already_killed = handle.intentionally_killed.swap(true, Ordering::SeqCst);
        let pid = handle.pid;
        let game_dir = handle.game_dir.clone();

        tracing::info!("Initiating force stop for instance '{}' (PID: {})", version_id, pid);

        // Step 1: Pre-emptively terminate all watchdog and companion processes (e.g. Crash Assistant)
        // BEFORE terminating the main game process so watchdogs cannot detect exit and pop up GUIs.
        terminate_instance_companions(pid, &game_dir, true).await;

        // Step 2: Terminate the main game process and its full process tree/group.
        let terminate_result: Result<(), String> = {
            #[cfg(windows)]
            {
                if let Some(job) = &handle.job_handle {
                    terminate_instance_job_object(job)
                } else {
                    let output = crate::core::utils::create_hidden_command("taskkill")
                        .args(["/F", "/T", "/PID", &pid.to_string()])
                        .output()
                        .await
                        .map_err(|e| format!("Failed to execute taskkill: {}", e))?;

                    if output.status.success() {
                        Ok(())
                    } else {
                        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let pgid_output = crate::core::utils::create_hidden_command("kill")
                    .args(["-9", &format!("-{}", pid)])
                    .output()
                    .await
                    .map_err(|e| format!("Failed to execute kill: {}", e))?;

                if pgid_output.status.success() {
                    Ok(())
                } else {
                    let pid_output = crate::core::utils::create_hidden_command("kill")
                        .args(["-9", &pid.to_string()])
                        .output()
                        .await
                        .map_err(|e| format!("Failed to execute kill: {}", e))?;

                    if pid_output.status.success() {
                        Ok(())
                    } else {
                        let pgid_err = String::from_utf8_lossy(&pgid_output.stderr);
                        let pid_err = String::from_utf8_lossy(&pid_output.stderr);
                        Err(format!(
                            "Failed to kill process group -{} ({}) and PID {} ({})",
                            pid,
                            pgid_err.trim(),
                            pid,
                            pid_err.trim()
                        ))
                    }
                }
            }
        };

        if let Err(err_msg) = terminate_result {
            if !was_already_killed {
                handle.intentionally_killed.store(false, Ordering::SeqCst);
            }
            tracing::error!(
                "Failed to terminate instance '{}' (PID {}): {}",
                version_id,
                pid,
                err_msg
            );
            return Err(DawnlandError::ProcessError(err_msg).into());
        }

        // Step 3: Short post-termination sweep to catch any companion spawned in the race window
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
            terminate_instance_companions(pid, &game_dir, false).await;
        });

        Ok(())
    } else {
        Err(DawnlandError::Unknown("Instance is not running or PID not found".to_string()).into())
    }
}

async fn validate_instance_id_for_launcher(version_id: &str) -> bool {
    let base_dir = get_minecraft_base();
    let versions_dir = base_dir.join("versions");
    crate::core::fs_utils::is_safe_or_existing_instance_id(version_id, &versions_dir).await
}

#[tauri::command]
pub async fn is_instance_running(
    version_id: String,
    state: State<'_, RunningInstances>,
) -> Result<bool, AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Ok(false);
    }
    Ok(state.is_instance_running(&version_id).await)
}

// ============ Constants ============

#[cfg(target_os = "windows")]
const CLASSPATH_SEPARATOR: &str = ";";
#[cfg(not(target_os = "windows"))]
const CLASSPATH_SEPARATOR: &str = ":";

const LAUNCHER_NAME: &str = "Dawnland";
const LAUNCHER_VERSION: &str = "1.0.0";
pub const DEFAULT_WINDOW_WIDTH: u32 = 1280;
pub const DEFAULT_WINDOW_HEIGHT: u32 = 720;

// ============ Helper Functions ============

/// Get system total memory in MB.
fn get_system_memory_mb() -> u32 {
    let mut sys = System::new_all();
    sys.refresh_all();
    let total_bytes = sys.total_memory();
    // Convert bytes to MB, be conservative (floor)
    (total_bytes / (1024 * 1024)) as u32
}

/// Get recommended max memory based on system RAM.
/// Returns 1/3 of system memory, capped between 1024MB and 16384MB.
fn get_recommended_max_memory() -> u32 {
    let system_memory = get_system_memory_mb();
    let recommended = system_memory / 3;

    // Clamp to reasonable bounds
    recommended.clamp(1024, 16384)
}

/// Normalize OS name from Rust to JSON format
/// Rust: "macos" -> JSON: "osx"
fn normalize_os_name(os: &str) -> String {
    match os {
        "macos" => "osx".to_string(),
        "windows" => "windows".to_string(),
        "linux" => "linux".to_string(),
        "freebsd" => "freebsd".to_string(),
        _ => os.to_string(),
    }
}

/// Normalize architecture from Rust to JSON format
/// Rust: "x86_64" -> JSON: "x64", "aarch64" -> JSON: "arm64"
fn normalize_arch(arch: &str) -> String {
    match arch {
        "x86_64" => "x64".to_string(),
        "aarch64" => "arm64".to_string(),
        "x86" => "x86".to_string(),
        _ => arch.to_string(),
    }
}

/// Check if a rule's OS condition matches the current system
fn matches_os_condition(os_name: Option<&str>, os_arch: Option<&str>) -> bool {
    let current_os = normalize_os_name(std::env::consts::OS);
    let current_arch = normalize_arch(std::env::consts::ARCH);

    // Check OS name
    if let Some(name) = os_name {
        if name != current_os {
            return false;
        }
    }

    // Check OS arch (only if specified)
    if let Some(arch) = os_arch {
        // Handle common patterns
        let arch_matches = match arch {
            "x64" | "64" => current_arch == "x64" || current_arch == "x86_64",
            "x86" | "32" => current_arch == "x86",
            "arm64" => current_arch == "arm64" || current_arch == "aarch64",
            _ => arch == current_arch.as_str(),
        };
        if !arch_matches {
            return false;
        }
    }

    true
}

// ============ Launch Configuration ============

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchConfig {
    pub version_id: String,
    pub account: Account,
    pub game_directory: PathBuf,
    pub assets_directory: PathBuf,
    pub natives_directory: PathBuf,
    pub classpath: Vec<PathBuf>,
    pub main_class: String,
    pub jvm_args: Vec<String>,
    pub game_args: Vec<String>,
    pub server_ip: Option<String>,
    pub server_port: Option<u16>,
    #[serde(
        default = "default_window_width",
        deserialize_with = "deserialize_window_width"
    )]
    pub window_width: u32,
    #[serde(
        default = "default_window_height",
        deserialize_with = "deserialize_window_height"
    )]
    pub window_height: u32,
}

pub use crate::models::instance::InstanceStatus;

/// Instance-specific configuration stored in versions/<id>/dlml.json
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mc_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loader_type: Option<crate::models::instance::LoaderType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loader_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modpack_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modpack_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modpack_project_id: Option<String>,

    pub java_path: Option<String>,
    pub max_memory: Option<u32>,
    pub jvm_args_extra: Option<Vec<String>>,
    /// Per-instance JVM tuner override (follow_global / on / off).
    #[serde(default)]
    pub jvm_tuner_mode: crate::core::jvm_tuner::JvmTunerMode,
    #[serde(
        default = "default_window_width",
        deserialize_with = "deserialize_window_width"
    )]
    pub window_width: u32,
    #[serde(
        default = "default_window_height",
        deserialize_with = "deserialize_window_height"
    )]
    pub window_height: u32,
    #[serde(default = "default_window_behavior")]
    pub window_behavior: String,
    #[serde(default)]
    pub show_game_log: bool,
    #[serde(default = "default_enable_prelaunch_check")]
    pub enable_prelaunch_check: bool,
    #[serde(default)]
    pub hidden: bool,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_version_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_file_name: Option<String>,

    #[serde(default)]
    pub status: InstanceStatus,
    #[serde(default)]
    pub play_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_played_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,

    // Deprecated. Moved to assets.json

    #[serde(flatten)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInstanceConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub mc_version: Option<String>,
    #[serde(default)]
    pub loader_type: Option<crate::models::instance::LoaderType>,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub modpack_version: Option<String>,
    #[serde(default)]
    pub modpack_type: Option<String>,
    #[serde(default)]
    pub modpack_project_id: Option<String>,

    #[serde(default)]
    pub java_path: Option<String>,
    #[serde(default)]
    pub max_memory: Option<u32>,
    #[serde(default)]
    pub jvm_args_extra: Option<Vec<String>>,
    #[serde(default)]
    pub jvm_tuner_mode: crate::core::jvm_tuner::JvmTunerMode,
    #[serde(
        default = "default_window_width",
        deserialize_with = "deserialize_window_width"
    )]
    pub window_width: u32,
    #[serde(
        default = "default_window_height",
        deserialize_with = "deserialize_window_height"
    )]
    pub window_height: u32,
    #[serde(default = "default_window_behavior")]
    pub window_behavior: String,
    #[serde(default)]
    pub show_game_log: bool,
    #[serde(default = "default_enable_prelaunch_check")]
    pub enable_prelaunch_check: bool,
    #[serde(default)]
    pub hidden: bool,

    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub pack_version_id: Option<String>,
    #[serde(default)]
    pub pack_file_name: Option<String>,

    #[serde(default)]
    pub status: InstanceStatus,
    #[serde(default)]
    pub play_time: u64,
    #[serde(default)]
    pub last_played_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,

    #[serde(flatten)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
}

impl<'de> serde::Deserialize<'de> for InstanceConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawInstanceConfig::deserialize(deserializer)?;
        let mut config = InstanceConfig {
            name: raw.name,
            icon: raw.icon,
            group: raw.group,
            mc_version: raw.mc_version,
            loader_type: raw.loader_type,
            loader_version: raw.loader_version,
            modpack_version: raw.modpack_version,
            modpack_type: raw.modpack_type,
            modpack_project_id: raw.modpack_project_id,
            java_path: raw.java_path,
            max_memory: raw.max_memory,
            jvm_args_extra: raw.jvm_args_extra,
            jvm_tuner_mode: raw.jvm_tuner_mode,
            window_width: raw.window_width,
            window_height: raw.window_height,
            window_behavior: raw.window_behavior,
            show_game_log: raw.show_game_log,
            enable_prelaunch_check: raw.enable_prelaunch_check,
            hidden: raw.hidden,
            server_id: raw.server_id,
            pack_version_id: raw.pack_version_id,
            pack_file_name: raw.pack_file_name,
            status: raw.status,
            play_time: raw.play_time,
            last_played_at: raw.last_played_at,
            created_at: raw.created_at,
            extra: raw.extra,
        };
        config.cleanup_legacy_status_fields();
        Ok(config)
    }
}

impl InstanceConfig {
    pub fn effective_status(&self) -> InstanceStatus {
        self.status
    }

    pub fn set_status(&mut self, status: InstanceStatus) {
        self.status = status;
        self.remove_legacy_status_fields();
    }

    /// Removes all legacy boolean status keys from `extra`.
    pub fn remove_legacy_status_fields(&mut self) -> bool {
        let mut removed = false;
        for key in &[
            "isInstalling",
            "is_installing",
            "isUpdating",
            "is_updating",
            "isCancelling",
            "is_cancelling",
            "installFailed",
            "install_failed",
            "installFailedHiddenCompat",
        ] {
            if self.extra.remove(*key).is_some() {
                removed = true;
            }
        }
        removed
    }

    /// Migrates any legacy status flags or compatibility markers in `extra` to `status`,
    /// and removes them from `extra` so they are not preserved directly in memory.
    pub fn cleanup_legacy_status_fields(&mut self) -> bool {
        let persisted_install_failed = self
            .extra
            .remove("installFailed")
            .or_else(|| self.extra.remove("install_failed"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let hidden_from_install_failed_compat = self
            .extra
            .remove("installFailedHiddenCompat")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let legacy_cancelling = self
            .extra
            .remove("isCancelling")
            .or_else(|| self.extra.remove("is_cancelling"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let legacy_updating = self
            .extra
            .remove("isUpdating")
            .or_else(|| self.extra.remove("is_updating"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let legacy_installing = self
            .extra
            .remove("isInstalling")
            .or_else(|| self.extra.remove("is_installing"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let had_active_legacy_flags = legacy_cancelling || legacy_updating || legacy_installing;

        if persisted_install_failed {
            self.status = InstanceStatus::InstallFailed;
            if hidden_from_install_failed_compat {
                self.hidden = false;
            }
        } else if self.status == InstanceStatus::Ready && had_active_legacy_flags {
            if legacy_cancelling {
                if legacy_updating {
                    self.status = InstanceStatus::CancellingUpdate;
                } else {
                    self.status = InstanceStatus::CancellingInstall;
                }
            } else if legacy_updating {
                self.status = InstanceStatus::Updating;
            } else if legacy_installing {
                self.status = InstanceStatus::Installing;
            }
        }

        let removed_others = self.remove_legacy_status_fields();

        persisted_install_failed
            || hidden_from_install_failed_compat
            || had_active_legacy_flags
            || removed_others
    }

    /// Checks if a raw JSON string contains any legacy status field keys or legacy "idle" status value.
    pub fn has_legacy_status_in_json(content: &str) -> bool {
        if content.contains("\"isInstalling\"")
            || content.contains("\"isUpdating\"")
            || content.contains("\"isCancelling\"")
            || content.contains("\"is_installing\"")
            || content.contains("\"is_updating\"")
            || content.contains("\"is_cancelling\"")
        {
            return true;
        }

        if content.contains("\"idle\"") {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(content) {
                if val.get("status").and_then(|s| s.as_str()) == Some("idle") {
                    return true;
                }
            }
        }

        false
    }
}

impl Default for InstanceConfig {
    fn default() -> Self {
        Self {
            name: None,
            icon: None,
            group: None,
            mc_version: None,
            loader_type: None,
            loader_version: None,
            modpack_version: None,
            modpack_type: None,
            modpack_project_id: None,
            java_path: None,
            max_memory: None,
            jvm_args_extra: None,
            jvm_tuner_mode: crate::core::jvm_tuner::JvmTunerMode::default(),
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            window_behavior: default_window_behavior(),
            show_game_log: default_show_game_log(),
            enable_prelaunch_check: default_enable_prelaunch_check(),
            hidden: false,
            server_id: None,
            pack_version_id: None,
            pack_file_name: None,
            status: InstanceStatus::Ready,
            play_time: 0,
            last_played_at: None,
            created_at: None,
            extra: std::collections::HashMap::new(),
        }
    }
}

static INSTANCE_CONFIG_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Atomically commits instance config to disk via temporary file and atomic rename.
///
/// Persists `InstanceStatus::InstallFailed` using backward-compatible fields
/// (`"status": "installing"`, `"hidden": true`, `"installFailed": true`) so older clients
/// that map unknown status strings to `Ready` cannot show or launch an incomplete install.
pub async fn write_instance_config_atomic(
    config_path: &Path,
    config: &InstanceConfig,
) -> Result<(), String> {
    let mut persisted = config.clone();
    persisted.remove_legacy_status_fields();
    if persisted.status == InstanceStatus::InstallFailed {
        persisted.status = InstanceStatus::Installing;
        persisted
            .extra
            .insert("installFailed".to_string(), serde_json::Value::Bool(true));
        if !persisted.hidden {
            persisted.hidden = true;
            persisted.extra.insert(
                "installFailedHiddenCompat".to_string(),
                serde_json::Value::Bool(true),
            );
        }
    }

    let json = serde_json::to_string_pretty(&persisted)
        .map_err(|e| format!("Failed to serialize instance config: {}", e))?;
    crate::core::fs_utils::write_file_atomic(config_path, json.as_bytes())
        .await
        .map_err(|e| format!("Failed to commit instance config atomically: {}", e))
}

/// Atomically reads, mutates, and writes `dlml.json` in `instance_dir` under a
/// process-wide lock so concurrent settings saves and installer completion
/// steps never clobber each other.
pub async fn update_instance_config<F>(
    instance_dir: &Path,
    mutate: F,
) -> Result<InstanceConfig, String>
where
    F: FnOnce(&mut InstanceConfig),
{
    let _guard = INSTANCE_CONFIG_LOCK.lock().await;
    if !instance_dir.exists() {
        tokio::fs::create_dir_all(instance_dir)
            .await
            .map_err(|e| format!("Failed to create instance directory: {}", e))?;
    }
    let config_path = instance_dir.join(CONFIG_FILENAME);
    let mut config: InstanceConfig = if config_path.exists() {
        let content = tokio::fs::read_to_string(&config_path)
            .await
            .map_err(|e| format!("Failed to read instance config: {}", e))?;
        serde_json::from_str(&content)
            .map_err(|e| format!("Failed to parse instance config: {}", e))?
    } else {
        InstanceConfig::default()
    };
    if config.window_width == 0 {
        config.window_width = DEFAULT_WINDOW_WIDTH;
    }
    if config.window_height == 0 {
        config.window_height = DEFAULT_WINDOW_HEIGHT;
    }
    if config.window_behavior.is_empty() {
        config.window_behavior = default_window_behavior();
    }

    mutate(&mut config);

    write_instance_config_atomic(&config_path, &config).await?;

    Ok(config)
}

/// Atomically reads `dlml.json` under the process-wide lock, verifies `predicate(&config)`,
/// and only mutates + writes if the predicate holds (and `dlml.json` still exists).
pub async fn update_instance_config_if<P, F>(
    instance_dir: &Path,
    predicate: P,
    mutate: F,
) -> Result<InstanceConfig, String>
where
    P: FnOnce(&InstanceConfig) -> bool,
    F: FnOnce(&mut InstanceConfig),
{
    let _guard = INSTANCE_CONFIG_LOCK.lock().await;
    let config_path = instance_dir.join(CONFIG_FILENAME);
    if !config_path.exists() {
        return Err("Instance config no longer exists".to_string());
    }
    let content = tokio::fs::read_to_string(&config_path)
        .await
        .map_err(|e| format!("Failed to read instance config: {}", e))?;
    let mut config: InstanceConfig = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse instance config: {}", e))?;

    if !predicate(&config) {
        return Err("Instance config predicate rejected update".to_string());
    }

    mutate(&mut config);

    write_instance_config_atomic(&config_path, &config).await?;

    Ok(config)
}

impl InstanceConfig {
    pub async fn ensure_installing(
        instance_dir: &std::path::Path,
        is_dependency: bool,
    ) -> Result<(), String> {
        if !is_dependency {
            if let Some(instance_id) = instance_dir.file_name().and_then(|n| n.to_str()) {
                crate::core::instance_icon::advance_instance_icon_generation(instance_id, None, None);
            }
        }
        update_instance_config(instance_dir, |config| {
            config.set_status(InstanceStatus::Installing);
            config.hidden = is_dependency;
        })
        .await
        .map(|_| ())
    }

    pub async fn ensure_updating(
        instance_dir: &std::path::Path,
    ) -> Result<(), String> {
        let _guard = INSTANCE_CONFIG_LOCK.lock().await;
        let config_path = instance_dir.join(CONFIG_FILENAME);
        let mut config: InstanceConfig = if config_path.exists() {
            let content = tokio::fs::read_to_string(&config_path)
                .await
                .map_err(|e| format!("Failed to read instance config: {}", e))?;
            serde_json::from_str(&content)
                .map_err(|e| format!("Failed to parse instance config: {}", e))?
        } else {
            InstanceConfig::default()
        };

        match config.effective_status() {
            InstanceStatus::Ready | InstanceStatus::Updating => {}
            InstanceStatus::InstallFailed => {
                return Err("Cannot update instance because its installation failed".to_string());
            }
            InstanceStatus::Installing
            | InstanceStatus::CancellingInstall
            | InstanceStatus::CancellingUpdate => {
                return Err(
                    "Cannot update instance while another installation or cancellation is in progress"
                        .to_string(),
                );
            }
            InstanceStatus::Running => {
                return Err("GAME_IS_RUNNING".to_string());
            }
        }

        if config.window_width == 0 {
            config.window_width = DEFAULT_WINDOW_WIDTH;
        }
        if config.window_height == 0 {
            config.window_height = DEFAULT_WINDOW_HEIGHT;
        }
        if config.window_behavior.is_empty() {
            config.window_behavior = default_window_behavior();
        }
        config.set_status(InstanceStatus::Updating);

        if !instance_dir.exists() {
            tokio::fs::create_dir_all(instance_dir)
                .await
                .map_err(|e| format!("Failed to create instance directory: {}", e))?;
        }

        write_instance_config_atomic(&config_path, &config).await
    }
}

/// Reads `status` from `dlml.json` under `INSTANCE_CONFIG_LOCK` if `dlml.json` exists and parses cleanly.
/// Returns `None` when `dlml.json` does not exist (e.g. external-launcher instances) or cannot be parsed.
pub async fn read_instance_status_if_present(instance_dir: &Path) -> Option<InstanceStatus> {
    let _guard = INSTANCE_CONFIG_LOCK.lock().await;
    let config_path = instance_dir.join(CONFIG_FILENAME);
    if !tokio::fs::try_exists(&config_path).await.unwrap_or(false) {
        return None;
    }
    let content = tokio::fs::read_to_string(&config_path).await.ok()?;
    let config: InstanceConfig = serde_json::from_str(&content).ok()?;
    Some(config.effective_status())
}

/// Marks an existing `dlml.json` in `instance_dir` as `InstanceStatus::InstallFailed`.
/// Never creates `dlml.json` in directories that do not already have one.
pub async fn mark_instance_install_failed(instance_dir: &Path) {
    let _ = update_instance_config_if(
        instance_dir,
        |_| true,
        |config| {
            config.set_status(InstanceStatus::InstallFailed);
        },
    )
    .await;
}

/// Validates and prepares `instance_dir` for a fresh installation.
///
/// Only removes an existing non-dependency directory when it is explicitly owned by
/// Dawnland and marked `InstanceStatus::InstallFailed` in `dlml.json`. External-launcher
/// directories (missing `dlml.json`) and valid/busy Dawnland instances are strictly rejected.
pub async fn prepare_fresh_install_dir(
    instance_dir: &Path,
    instance_name: &str,
    is_dependency: bool,
) -> Result<(bool, bool, Option<InstanceStatus>), String> {
    prepare_fresh_install_dir_with_setup(instance_dir, instance_name, is_dependency, || {
        InstanceConfig::ensure_installing(instance_dir, is_dependency)
    })
    .await
}

async fn prepare_fresh_install_dir_with_setup<F, Fut>(
    instance_dir: &Path,
    instance_name: &str,
    is_dependency: bool,
    init_config: F,
) -> Result<(bool, bool, Option<InstanceStatus>), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let instance_lock = crate::core::drop_install::get_instance_lock(instance_name);
    let _guard = instance_lock.lock().await;

    if !is_dependency && tokio::fs::try_exists(instance_dir).await.unwrap_or(false) {
        let existing_status = read_instance_status_if_present(instance_dir).await;
        if existing_status == Some(InstanceStatus::InstallFailed) {
            tracing::info!(
                "Removing previous failed installation directory for '{}' before fresh install",
                instance_name
            );
            tokio::fs::remove_dir_all(instance_dir).await.map_err(|e| {
                format!(
                    "Failed to clean up previous failed installation '{}': {}",
                    instance_name, e
                )
            })?;
        } else {
            return Err(format!("Instance with name '{}' already exists", instance_name));
        }
    }

    let dir_existed = tokio::fs::try_exists(instance_dir).await.unwrap_or(false);
    let config_path = instance_dir.join(CONFIG_FILENAME);
    let config_existed = tokio::fs::try_exists(&config_path).await.unwrap_or(false);
    let previous_status = if config_existed {
        read_instance_status_if_present(instance_dir).await
    } else {
        None
    };

    tokio::fs::create_dir_all(instance_dir)
        .await
        .map_err(|e| format!("Failed to create instance directory: {}", e))?;
    if let Err(err) = init_config().await {
        rollback_precreated_instance_status(
            instance_dir,
            dir_existed,
            config_existed,
            false,
            previous_status,
        )
        .await;
        return Err(err);
    }

    Ok((dir_existed, config_existed, previous_status))
}

/// Roll back pre-created or status-flagged instance metadata if spawning the backing task fails.
pub async fn rollback_precreated_instance_status(
    instance_dir: &Path,
    dir_existed: bool,
    config_existed: bool,
    is_update: bool,
    previous_status: Option<InstanceStatus>,
) {
    if !is_update && !dir_existed {
        match tokio::fs::remove_dir_all(instance_dir).await {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                tracing::warn!(
                    "Failed to remove pre-created instance directory {} after spawn error: {}",
                    crate::logger::redact::redact_user_paths(&instance_dir.display().to_string()),
                    err
                );
                mark_instance_install_failed(instance_dir).await;
                return;
            }
        }
    }

    let config_path = instance_dir.join(CONFIG_FILENAME);
    if !is_update && !config_existed {
        if let Err(err) = tokio::fs::remove_file(&config_path).await {
            if err.kind() != std::io::ErrorKind::NotFound {
                mark_instance_install_failed(instance_dir).await;
            }
        }
        return;
    }

    let restore_status = match previous_status {
        Some(s) if !s.is_busy() => s,
        _ if is_update => InstanceStatus::Ready,
        _ => InstanceStatus::InstallFailed,
    };

    let _ = update_instance_config_if(
        instance_dir,
        |_| true,
        |config| {
            config.set_status(restore_status);
        },
    )
    .await;
}

fn default_window_width() -> u32 {
    DEFAULT_WINDOW_WIDTH
}

fn default_window_height() -> u32 {
    DEFAULT_WINDOW_HEIGHT
}

fn deserialize_window_dimension<'de, D>(deserializer: D, default_val: u32) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer).unwrap_or(serde_json::Value::Null);
    let parsed = match val {
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                if u > 0 {
                    Some(u.min(u32::MAX as u64) as u32)
                } else {
                    None
                }
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f >= 1.0 {
                    Some(f.round().min(u32::MAX as f64) as u32)
                } else {
                    None
                }
            } else {
                None
            }
        }
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if let Ok(u) = trimmed.parse::<u64>() {
                if u > 0 {
                    Some(u.min(u32::MAX as u64) as u32)
                } else {
                    None
                }
            } else if let Ok(f) = trimmed.parse::<f64>() {
                if f.is_finite() && f >= 1.0 {
                    Some(f.round().min(u32::MAX as f64) as u32)
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    };
    Ok(parsed.unwrap_or(default_val))
}

fn deserialize_window_width<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_window_dimension(deserializer, DEFAULT_WINDOW_WIDTH)
}

fn deserialize_window_height<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_window_dimension(deserializer, DEFAULT_WINDOW_HEIGHT)
}

fn default_window_behavior() -> String {
    "keep".to_string()
}

fn default_show_game_log() -> bool {
    false
}

fn default_enable_prelaunch_check() -> bool {
    true
}

// ============ Instance Config Commands ============

const CONFIG_FILENAME: &str = "dlml.json";

/// Read instance configuration from a specific instance directory.
pub async fn get_instance_config_at(instance_dir: &Path) -> Result<InstanceConfig, AppError> {
    let _guard = INSTANCE_CONFIG_LOCK.lock().await;
    let config_path = instance_dir.join(CONFIG_FILENAME);
    let instance_label = instance_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("<unknown>");

    if !config_path.exists() {
        tracing::debug!("No config found for {}, using defaults", instance_label);
        return Ok(InstanceConfig {
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            window_behavior: default_window_behavior(),
            ..InstanceConfig::default()
        });
    }

    let content = tokio::fs::read_to_string(&config_path)
        .await
        .map_err(|e| format!("Failed to read config: {}", e))?;

    let has_legacy_fields = InstanceConfig::has_legacy_status_in_json(&content);
    let mut config: InstanceConfig =
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse config: {}", e))?;
    if config.window_width == 0 {
        config.window_width = DEFAULT_WINDOW_WIDTH;
    }
    if config.window_height == 0 {
        config.window_height = DEFAULT_WINDOW_HEIGHT;
    }

    if has_legacy_fields {
        let _ = write_instance_config_atomic(&config_path, &config).await;
    }

    tracing::debug!("Loaded config for {}: {:?}", instance_label, config);
    Ok(config)
}

/// Get instance configuration
#[tauri::command]
pub async fn get_instance_config(version_id: String) -> Result<InstanceConfig, AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Err(DawnlandError::Unknown("Invalid version ID".to_string()).into());
    }
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&version_id);
    get_instance_config_at(&instance_dir).await
}

/// Save instance configuration fields into a specific instance directory.
pub async fn save_instance_config_at(
    instance_dir: &Path,
    config: InstanceConfig,
) -> Result<(), AppError> {
    let final_config = update_instance_config(instance_dir, |final_config| {
        // Update only the fields that are configurable via the settings UI
        final_config.java_path = config.java_path;
        final_config.max_memory = config.max_memory;
        final_config.jvm_args_extra = config.jvm_args_extra;
        final_config.jvm_tuner_mode = config.jvm_tuner_mode;
        final_config.window_width = if config.window_width > 0 {
            config.window_width
        } else {
            DEFAULT_WINDOW_WIDTH
        };
        final_config.window_height = if config.window_height > 0 {
            config.window_height
        } else {
            DEFAULT_WINDOW_HEIGHT
        };
        final_config.window_behavior = config.window_behavior;
        final_config.show_game_log = config.show_game_log;
        final_config.enable_prelaunch_check = config.enable_prelaunch_check;
        // We intentionally do NOT copy hidden, server_id, pack_version_id, pack_file_name, or status here!
    })
    .await?;

    let instance_label = instance_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("<unknown>");
    tracing::debug!("Saved config for {}: {:?}", instance_label, final_config);
    Ok(())
}

/// Save instance configuration
#[tauri::command]
pub async fn save_instance_config(
    version_id: String,
    config: InstanceConfig,
) -> Result<(), AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Err(DawnlandError::Unknown("Invalid version ID".to_string()).into());
    }
    let base_dir = get_minecraft_base();
    let version_dir = base_dir.join("versions").join(&version_id);
    save_instance_config_at(&version_dir, config).await
}

/// Atomically toggle prelaunch mod dependency check inside a specific instance directory.
pub async fn set_instance_prelaunch_check_at(
    instance_dir: &Path,
    enabled: bool,
) -> Result<(), AppError> {
    if !instance_dir.exists() {
        return Err(DawnlandError::Unknown("Instance directory does not exist".to_string()).into());
    }
    update_instance_config(instance_dir, |final_config| {
        final_config.enable_prelaunch_check = enabled;
    })
    .await?;
    Ok(())
}

/// Atomically enable or disable prelaunch mod dependency check for an instance.
#[tauri::command]
pub async fn set_instance_prelaunch_check(
    version_id: String,
    enabled: bool,
) -> Result<(), AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Err(DawnlandError::Unknown("Invalid version ID".to_string()).into());
    }
    let base_dir = get_minecraft_base();
    let instance_dir = base_dir.join("versions").join(&version_id);
    set_instance_prelaunch_check_at(&instance_dir, enabled).await?;
    tracing::info!(
        "Updated prelaunch check for instance {} to {}",
        version_id,
        enabled
    );
    Ok(())
}

/// Preview payload consumed by the JVM tuner UI.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JvmTuningPreview {
    pub mode: crate::core::jvm_tuner::JvmTunerMode,
    pub enabled: bool,
    pub global_enabled: bool,
    pub profile: crate::core::jvm_tuner::GcProfile,
    /// GC flags the tuner would inject for this instance (empty when skipped).
    pub args: Vec<String>,
    /// Resolved Java major version; `0` means "unknown / not scanned yet".
    pub java_major: u32,
}

async fn resolve_instance_recommended_java(
    base_dir: &Path,
    version_id: &str,
    instance_config: &InstanceConfig,
) -> u32 {
    let version_json_path = base_dir
        .join("versions")
        .join(version_id)
        .join(format!("{}.json", version_id));
    if let Ok(content) = tokio::fs::read_to_string(&version_json_path).await {
        if let Ok(meta) = serde_json::from_str::<VersionMeta>(&content) {
            if let Some(jv) = &meta.java_version {
                return jv.major_version;
            }
            let mut current_inherits = meta.inherits_from.clone();
            let mut last_mc_version = current_inherits
                .clone()
                .or_else(|| instance_config.mc_version.clone())
                .unwrap_or_else(|| meta.id.clone());
            let mut visited_parents = std::collections::HashSet::new();
            while let Some(parent_id) = current_inherits {
                if !visited_parents.insert(parent_id.clone()) || visited_parents.len() > 8 {
                    tracing::warn!("Breaking circular or deep inheritsFrom chain at {}", parent_id);
                    break;
                }
                last_mc_version = parent_id.clone();
                let p1 = base_dir
                    .join("versions")
                    .join(&parent_id)
                    .join(format!("{}.json", parent_id));
                let p2 = crate::core::mojang::get_dawnland_cache()
                    .join(&parent_id)
                    .join(format!("{}.json", parent_id));
                let parent_path = if parent_id != version_id && p1.exists() { p1 } else { p2 };
                if let Ok(p_content) = tokio::fs::read_to_string(&parent_path).await {
                    if let Ok(p_meta) = serde_json::from_str::<VersionMeta>(&p_content) {
                        if let Some(jv) = &p_meta.java_version {
                            return jv.major_version;
                        }
                        current_inherits = p_meta.inherits_from;
                        continue;
                    }
                }
                break;
            }
            return crate::core::java::get_recommended_java(&last_mc_version);
        }
    }
    let fallback_mc = instance_config
        .mc_version
        .as_deref()
        .unwrap_or(version_id);
    crate::core::java::get_recommended_java(fallback_mc)
}

async fn probe_java_binary(java_executable: &str) -> Option<(u32, bool)> {
    let output = crate::core::utils::create_hidden_command(java_executable)
        .arg("-version")
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stderr_output = String::from_utf8_lossy(&output.stderr);
    let major = crate::core::java::extract_major_version(&stderr_output);
    if major == 0 {
        return None;
    }
    let openj9 = crate::core::java::is_openj9(&stderr_output);
    Some((major, openj9))
}

/// Preview the JVM tuning decision for an instance without launching the game.
#[tauri::command]
pub async fn get_jvm_tuning_preview(
    version_id: String,
    java_path: Option<String>,
    max_memory: Option<u32>,
    use_global_memory: Option<bool>,
    jvm_tuner_mode: Option<crate::core::jvm_tuner::JvmTunerMode>,
    jvm_args_extra: Option<Vec<String>>,
) -> Result<JvmTuningPreview, AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Err(DawnlandError::Unknown("Invalid version ID".to_string()).into());
    }
    let base_dir = get_minecraft_base();
    let config_path = base_dir
        .join("versions")
        .join(&version_id)
        .join(CONFIG_FILENAME);

    let instance_config: InstanceConfig = if config_path.exists() {
        let content = tokio::fs::read_to_string(&config_path)
            .await
            .map_err(|e| format!("Failed to read config: {}", e))?;
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse config: {}", e))?
    } else {
        InstanceConfig::default()
    };

    let launcher_settings = crate::core::settings::get_launcher_settings().await;
    let global_enabled = launcher_settings.enable_jvm_tuner;
    let mode = jvm_tuner_mode.unwrap_or(instance_config.jvm_tuner_mode);
    let enabled = mode.resolves_to(global_enabled);

    let effective_java_path = match java_path {
        Some(p) if !p.is_empty() => Some(p),
        Some(_) => None,
        None => instance_config.java_path.clone().filter(|p| !p.is_empty()),
    };

    let local_javas = match crate::core::java::get_cached_javas().await {
        Some(javas) => javas,
        None => crate::core::java::scan_local_javas()
            .await
            .unwrap_or_default(),
    };

    let mut java_major: u32 = 0;
    let mut is_openj9 = false;
    if let Some(path) = &effective_java_path {
        let wanted = path.to_lowercase();
        if let Some(info) = local_javas.iter().find(|j| j.path.to_lowercase() == wanted) {
            java_major = info.major_version;
            is_openj9 = info.is_openj9;
        } else if let Some((probed_major, probed_openj9)) = probe_java_binary(path).await {
            java_major = probed_major;
            is_openj9 = probed_openj9;
        }
    } else {
        let recommended_major =
            resolve_instance_recommended_java(base_dir, &version_id, &instance_config).await;
        let matched_java = local_javas
            .iter()
            .find(|j| j.major_version == recommended_major)
            .or_else(|| {
                local_javas
                    .iter()
                    .find(|j| j.major_version > recommended_major)
            });
        if let Some(info) = matched_java {
            java_major = info.major_version;
            is_openj9 = info.is_openj9;
        }
    }

    let resolved_instance_memory = match use_global_memory {
        Some(true) => None,
        Some(false) => max_memory.or(instance_config.max_memory),
        None => max_memory.or(instance_config.max_memory),
    };

    let configured_max_mem = resolved_instance_memory
        .or(launcher_settings.global_max_memory)
        .map(|m| m.max(512))
        .unwrap_or_else(get_recommended_max_memory);

    let effective_extra = jvm_args_extra
        .as_deref()
        .or(instance_config.jvm_args_extra.as_deref())
        .unwrap_or(&[]);
    let effective_max_mem =
        crate::core::jvm_tuner::resolve_effective_max_memory_mb(configured_max_mem, effective_extra);

    let tuning_input = crate::core::jvm_tuner::TuningInput {
        max_memory_mb: effective_max_mem,
        java_major,
        is_openj9,
        cpu_cores: std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(4),
    };

    let result = if enabled {
        let mut r = crate::core::jvm_tuner::generate_tuned_args(&tuning_input);
        r.args = crate::core::jvm_tuner::merge_args(Vec::new(), &r.args, effective_extra)
            .into_iter()
            .filter(|a| !effective_extra.contains(a))
            .collect();
        r
    } else {
        crate::core::jvm_tuner::TuningResult {
            profile: crate::core::jvm_tuner::GcProfile::Skipped,
            args: Vec::new(),
        }
    };

    Ok(JvmTuningPreview {
        mode,
        enabled,
        global_enabled,
        profile: result.profile,
        args: result.args,
        java_major,
    })
}

// ============ Natives Extraction ============

/// Extract native libraries for the current platform.
/// Returns the path to the natives directory.
pub async fn extract_natives(version_id: &str, libraries: &[Library]) -> Result<PathBuf, String> {
    let base_dir = get_minecraft_base();
    let natives_dir = base_dir.join("versions").join(version_id).join("natives");

    // Create natives directory
    fs::create_dir_all(&natives_dir)
        .await
        .map_err(|e| format!("Failed to create natives directory: {e}"))?;

    // Get current platform info
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    // Find libraries with natives for current platform
    for lib in libraries {
        // Check if library applies to current platform
        if !should_use_library(lib, os, arch) {
            continue;
        }

        // Check if this library has natives
        let Some(natives) = &lib.natives else {
            continue;
        };

        // Get the native classifier for current platform
        let classifier = match (os, arch) {
            ("windows", "x86_64") => natives.get("windows").or(natives.get("natives-windows")),
            ("windows", "x86") => natives
                .get("windows-x86")
                .or(natives.get("natives-windows")),
            ("macos", "x86_64") => natives.get("osx").or(natives.get("natives-osx")),
            ("macos", "aarch64") => natives.get("osx-arm64").or(natives.get("natives-osx")),
            ("linux", "x86_64") => natives.get("linux").or(natives.get("natives-linux")),
            ("linux", "x86") => natives.get("linux-x86").or(natives.get("natives-linux")),
            _ => None,
        };

        let Some(_classifier) = classifier else {
            continue;
        };

        // Get the library JAR path from classifiers
        let classifiers = match lib.downloads.as_ref().and_then(|d| d.classifiers.as_ref()) {
            Some(c) => c,
            None => continue,
        };

        // Find the classifier key (e.g., "natives-windows")
        let classifier_key = match (os, arch) {
            ("windows", "x86_64") => "natives-windows",
            ("windows", "x86") => "natives-windows-x86",
            ("macos", "x86_64") => "natives-osx",
            ("macos", "aarch64") => "natives-osx-arm64",
            ("linux", "x86_64") => "natives-linux",
            ("linux", "x86") => "natives-linux-x86",
            _ => continue,
        };

        let artifact = match classifiers.get(classifier_key) {
            Some(a) => a,
            None => continue,
        };

        let Some(path) = &artifact.path else {
            continue;
        };

        let jar_path = base_dir.join("libraries").join(path);

        // Skip if file doesn't exist (might not have been downloaded)
        if !jar_path.exists() {
            tracing::warn!("Native library not found: {:?}", jar_path);
            continue;
        }

        // Extract the JAR
        tracing::info!("Extracting natives from: {:?}", jar_path);
        if let Err(e) = extract_jar(&jar_path, &natives_dir, lib).await {
            tracing::error!("Failed to extract natives from {:?}: {}", jar_path, e);
            // Continue with other libraries - don't fail the whole process
        }
    }

    tracing::info!("Natives extracted to: {:?}", natives_dir);
    Ok(natives_dir)
}

/// Check if a library should be used on the current platform.
pub(crate) fn should_use_library(lib: &Library, os: &str, arch: &str) -> bool {
    let Some(rules) = &lib.rules else {
        return true; // No rules = apply to all
    };

    if rules.is_empty() {
        return true;
    }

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
        let applies = rule_applies_to_platform(rule, os, arch);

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

/// Check if a rule applies to the current platform.
fn rule_applies_to_platform(rule: &Rule, os: &str, arch: &str) -> bool {
    // If no OS or features specified, rule applies unconditionally
    if rule.os.is_none() && rule.features.is_none() {
        return true;
    }

    // Check OS condition
    if let Some(rule_os) = &rule.os {
        let os_match = rule_os
            .name
            .as_ref()
            .is_none_or(|name| match name.as_str() {
                "windows" => os == "windows",
                "osx" => os == "macos",
                "linux" => os == "linux",
                "freebsd" => os == "freebsd",
                _ => false,
            });

        let arch_match = rule_os.arch.as_ref().is_none_or(|arch_rule| {
            // arch can be "x86", "x64", "arm64", etc.
            if arch_rule.contains("64") || arch_rule == "x64" {
                arch == "x86_64" || arch == "aarch64"
            } else if arch_rule == "x86" {
                arch == "x86"
            } else if arch_rule == "arm64" {
                arch == "aarch64"
            } else {
                true
            }
        });

        // If OS is specified but doesn't match, rule doesn't apply
        if rule_os.name.is_some() && !os_match {
            return false;
        }
        if rule_os.arch.is_some() && !arch_match {
            return false;
        }
    }

    true
}

/// Extract a JAR file, excluding META-INF and specified patterns.
async fn extract_jar(jar_path: &Path, dest_dir: &Path, lib: &Library) -> Result<(), String> {
    let jar_path_owned = jar_path.to_path_buf();
    let dest_dir_owned = dest_dir.to_path_buf();
    let exclude_clone = lib
        .extract
        .as_ref()
        .and_then(|e| e.exclude.clone())
        .unwrap_or_default();

    // Use blocking file operations since zip crate needs std::io::Read
    tokio::task::spawn_blocking(move || {
        use std::fs::File;

        let file = File::open(&jar_path_owned).map_err(|e| format!("Failed to open JAR: {e}"))?;

        let mut archive =
            zip::ZipArchive::new(file).map_err(|e| format!("Failed to read ZIP: {e}"))?;

        // Get exclude patterns
        let mut exclude_patterns = vec!["META-INF/".to_string()];
        for pat in &exclude_clone {
            if !pat.ends_with('/') && !pat.ends_with('*') {
                exclude_patterns.push(format!("{}/", pat));
                exclude_patterns.push(format!("{}/*", pat));
            } else {
                exclude_patterns.push(pat.clone());
            }
        }

        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| format!("Failed to read ZIP entry: {e}"))?;

            let Some(enclosed) = file.enclosed_name() else {
                tracing::warn!("Skipping unsafe ZIP entry in native JAR: {}", file.name());
                continue;
            };
            let outpath = dest_dir_owned.join(enclosed);

            let should_exclude = exclude_patterns.iter().any(|pat| {
                if pat.ends_with("/*") {
                    let dir = pat.trim_end_matches("/*");
                    file.name().starts_with(dir)
                } else {
                    file.name() == pat || file.name().starts_with(pat)
                }
            });

            if should_exclude {
                continue;
            }

            if let Some(parent) = outpath.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create directory: {e}"))?;
            }

            if file.is_dir() {
                std::fs::create_dir_all(&outpath)
                    .map_err(|e| format!("Failed to create directory: {e}"))?;
            } else {
                let mut outfile = std::fs::File::create(&outpath)
                    .map_err(|e| format!("Failed to create file: {e}"))?;
                std::io::copy(&mut file, &mut outfile)
                    .map_err(|e| format!("Failed to write file: {e}"))?;
            }
        }

        Ok(())
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))?
}

// ============ Classpath Builder ============

/// Build the classpath from libraries and client.jar.
/// For Fabric/Forge with inheritsFrom, uses the parent version's jar.
pub fn build_classpath(
    version_id: &str,
    version_meta: &VersionMeta,
    libraries: &[Library],
) -> Result<Vec<PathBuf>, String> {
    use crate::core::mojang::maven_name_to_path;

    let base_dir = get_minecraft_base();
    let mut classpath = Vec::new();

    // Track if we found the patched client JAR
    let mut found_patched = false;

    // Add all applicable libraries
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    for lib in libraries {
        // Skip libraries not applicable to current platform
        if !should_use_library(lib, os, arch) {
            continue;
        }

        // Try standard Mojang format first
        if let Some(downloads) = &lib.downloads {
            if let Some(artifact) = &downloads.artifact {
                if let Some(path) = &artifact.path {
                    let lib_path = base_dir.join("libraries").join(path);
                    if lib_path.exists() {
                        classpath.push(lib_path.clone());

                        // Check if this is the patched client JAR
                        let path_str = path.to_string();
                        if path_str.contains("client") && path_str.contains("patched") {
                            tracing::debug!("Found patched client JAR: {:?}", lib_path);
                            found_patched = true;
                        }
                    } else {
                        tracing::warn!("Library not found: {:?}", lib_path);
                    }
                }
            }
            continue; // Done with this library
        }

        // Fallback: use Maven coordinates (Fabric/Forge style)
        if let Some(name) = &lib.name {
            // Check for patched client JAR via Maven coordinates
            // Format: "net.minecraft:client:1.20.1:patched"
            if name.contains("net.minecraft") && name.contains("client") && name.contains("patched")
            {
                if let Some(maven_path) = maven_name_to_path(name) {
                    let lib_path = base_dir.join("libraries").join(&maven_path);
                    if lib_path.exists() {
                        classpath.push(lib_path.clone());
                        tracing::debug!("Found patched client JAR via Maven: {:?}", lib_path);
                        found_patched = true;
                        continue;
                    } else {
                        tracing::warn!("Patched client JAR not found via Maven: {:?}", lib_path);
                    }
                }
            }

            // Regular library fallback
            if let Some(maven_path) = maven_name_to_path(name) {
                let lib_path = base_dir.join("libraries").join(&maven_path);
                if lib_path.exists() {
                    classpath.push(lib_path);
                    tracing::debug!("Added library via Maven coords: {}", name);
                } else {
                    tracing::warn!("Library not found (Maven): {:?}", lib_path);
                }
            }
        }
    }

    // Add client.jar
    // For Fabric/Forge with inheritsFrom, use the parent version's jar
    let jar_version = version_meta.inherits_from.as_deref().unwrap_or(version_id);
    let client_jar = base_dir
        .join("versions")
        .join(jar_version)
        .join(format!("{}.jar", jar_version));
    if client_jar.exists() {
        classpath.push(client_jar);
    } else {
        // Try to find patched client JAR in libraries directory as fallback
        let mc_version = jar_version;
        let possible_patched_paths = [
            base_dir
                .join("libraries")
                .join("net/minecraft/client")
                .join(mc_version)
                .join(format!("client-{}-patched.jar", mc_version)),
            base_dir
                .join("libraries")
                .join("net/minecraft/client")
                .join(mc_version)
                .join(format!("client-{}-20230612.114412-patched.jar", mc_version)),
        ];

        let mut found_alternative = false;
        for patched_path in &possible_patched_paths {
            if patched_path.exists() {
                classpath.push(patched_path.clone());
                tracing::info!(
                    "Using patched client JAR from libraries: {:?}",
                    patched_path
                );
                found_alternative = true;
                break;
            }
        }

        if !found_alternative {
            return Err(format!(
                "client.jar not found at {:?} (version: {})",
                client_jar, jar_version
            ));
        }
    }

    if !found_patched {
        // Log warning if patched JAR wasn't found - this could cause Forge to fail
        tracing::warn!("Patched client JAR not found in classpath! Forge may fail to launch.");
    }

    tracing::debug!("Built classpath with {} entries", classpath.len());

    // Log classpath entries for debugging
    for (i, entry) in classpath.iter().enumerate() {
        let name = entry
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        if name.contains("patched") || name.contains("client") {
            tracing::debug!("Classpath[{}]: {:?}", i, entry);
        }
    }

    // Deduplicate classpath while preserving order to prevent Forge duplicate key errors
    let mut unique_classpath = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for p in classpath {
        // Resolve absolute path to ensure accurate deduplication
        let normalized = p.canonicalize().unwrap_or(p.clone());
        if seen.insert(normalized) {
            unique_classpath.push(p);
        }
    }
    classpath = unique_classpath;

    Ok(classpath)
}

/// Pre-flight check: verify merged libraries and client.jar exist.
/// Returns a vector of (local_path, download_url) for missing files.
pub async fn verify_and_collect_missing_files(
    version_meta: &crate::core::mojang::VersionMeta,
    client_jar_version: &str,
) -> Result<Vec<DownloadTask>, String> {
    use crate::core::mojang::get_library_download_info_from_json;

    let base_dir = get_minecraft_base();
    let mut missing_tasks: Vec<DownloadTask> = Vec::new();

    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    let libraries = version_meta.libraries.as_deref().unwrap_or(&[]);

    for lib in libraries {
        // Skip libraries not applicable to current platform
        if !should_use_library(lib, os, arch) {
            continue;
        }

        // Try standard Mojang format first
        if let Some(downloads) = &lib.downloads {
            if let Some(artifact) = &downloads.artifact {
                if let Some(path) = &artifact.path {
                    let lib_path = base_dir.join("libraries").join(path);
                    if !lib_path.exists() {
                        let url = artifact.url.clone().unwrap_or_default();
                        if !url.is_empty() {
                            tracing::debug!(
                                "Missing library (Mojang): {:?} - will download from {}",
                                lib_path,
                                url
                            );
                            missing_tasks.push(DownloadTask::new(
                                url,
                                lib_path.to_string_lossy().to_string(),
                                artifact.sha1.clone(),
                                artifact.size,
                            ));
                        }
                    }
                }
            }

            // Also verify classifiers (natives)
            if let Some(classifiers) = &downloads.classifiers {
                let default_os_key = match std::env::consts::OS {
                    "windows" => "natives-windows",
                    "macos" => "natives-macos",
                    "linux" => "natives-linux",
                    _ => "",
                };

                let os_name_for_json = match std::env::consts::OS {
                    "windows" => "windows",
                    "macos" => "osx",
                    "linux" => "linux",
                    _ => "",
                };

                let classifier_name = if let Some(natives) = &lib.natives {
                    natives
                        .get(os_name_for_json)
                        .map(|s| s.as_str())
                        .unwrap_or(default_os_key)
                } else {
                    default_os_key
                };

                if let Some(classifier) = classifiers.get(classifier_name) {
                    if let Some(path) = &classifier.path {
                        let lib_path = base_dir.join("libraries").join(path);
                        if !lib_path.exists() {
                            let url = classifier.url.clone().unwrap_or_default();
                            if !url.is_empty() {
                                tracing::debug!(
                                    "Missing native library (Mojang): {:?} - will download from {}",
                                    lib_path,
                                    url
                                );
                                missing_tasks.push(DownloadTask::new(
                                    url,
                                    lib_path.to_string_lossy().to_string(),
                                    classifier.sha1.clone(),
                                    classifier.size,
                                ));
                            }
                        }
                    }
                }
            }

            continue;
        }

        // Fallback: use Maven coordinates (Fabric/Forge style)
        if let Some(name) = &lib.name {
            if let Some(maven_path) = maven_name_to_path(name) {
                let lib_path = base_dir.join("libraries").join(&maven_path);
                if !lib_path.exists() {
                    // Get download URL from lib.url or default
                    let base_url = lib
                        .url
                        .as_deref()
                        .unwrap_or("https://libraries.minecraft.net/");
                    let download_url = format!("{}{}", base_url, maven_path);
                    tracing::debug!(
                        "Missing library (Maven): {:?} - will download from {}",
                        lib_path,
                        download_url
                    );
                    missing_tasks.push(DownloadTask::new(
                        download_url,
                        lib_path.to_string_lossy().to_string(),
                        None, // SHA1 not available for Maven coords
                        None,
                    ));
                }
            }
        }
    }

    // Check client.jar
    let client_jar = base_dir
        .join("versions")
        .join(client_jar_version)
        .join(format!("{}.jar", client_jar_version));

    if !client_jar.exists() {
        // Need to download client.jar - fetch from version JSON or use known URL pattern
        let version_json_path = base_dir
            .join("versions")
            .join(client_jar_version)
            .join(format!("{}.json", client_jar_version));

        if version_json_path.exists() {
            let content = tokio::fs::read_to_string(&version_json_path)
                .await
                .map_err(|e| format!("Failed to read version JSON: {}", e))?;
            let version_meta: serde_json::Value = serde_json::from_str(&content)
                .map_err(|e| format!("Failed to parse version JSON: {}", e))?;

            if let Some(downloads) = version_meta.get("downloads") {
                if let Some(client) = downloads.get("client") {
                    if let Some(url) = client.get("url").and_then(|u| u.as_str()) {
                        tracing::debug!(
                            "Missing client.jar: {:?} - will download from {}",
                            client_jar,
                            url
                        );
                        missing_tasks.push(DownloadTask::new(
                            url.to_string(),
                            client_jar.to_string_lossy().to_string(),
                            client
                                .get("sha1")
                                .and_then(|s| s.as_str())
                                .map(String::from),
                            client.get("size").and_then(|s| s.as_u64()),
                        ));
                    }
                }
            }
        }
    }

    // ========== Verify Assets ==========
    if let Some(asset_index) = &version_meta.asset_index {
        let asset_index_id = &asset_index.id;
        let asset_index_path = base_dir
            .join("assets")
            .join("indexes")
            .join(format!("{}.json", asset_index_id));

        let mut asset_index_content = None;
        if asset_index_path.exists() {
            if let Ok(content) = tokio::fs::read_to_string(&asset_index_path).await {
                asset_index_content = Some(content);
            }
        }

        if asset_index_content.is_none() {
            // Need to download asset index first
            if let Some(url) = &asset_index.url {
                tracing::info!("Downloading missing asset index: {}", url);
                if let Ok(resp) = crate::core::utils::get_http_client().get(url).send().await {
                    if let Ok(text) = resp.text().await {
                        if let Some(parent) = asset_index_path.parent() {
                            let _ = tokio::fs::create_dir_all(parent).await;
                        }
                        let _ = tokio::fs::write(&asset_index_path, &text).await;
                        asset_index_content = Some(text);
                    }
                }
            }
        }

        if let Some(content) = asset_index_content {
            if let Ok(meta) = serde_json::from_str::<crate::core::mojang::AssetIndexMeta>(&content)
            {
                if let Some(objects) = meta.objects {
                    for (_path, obj) in objects {
                        if let Some(hash) = obj.hash {
                            if hash.len() < 2 || !hash.is_ascii() {
                                continue;
                            }
                            let hash_prefix = &hash[..2];
                            let dest_path = format!("assets/objects/{}/{}", hash_prefix, hash);
                            let dest = base_dir.join(&dest_path);

                            if !dest.exists() {
                                let url = format!(
                                    "https://resources.download.minecraft.net/{}/{}",
                                    hash_prefix, hash
                                );
                                missing_tasks.push(DownloadTask::new(
                                    url,
                                    dest.to_string_lossy().to_string(),
                                    Some(hash),
                                    obj.size,
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    if missing_tasks.is_empty() {
        tracing::debug!("Pre-flight check: all files present");
    } else {
        tracing::info!(
            "Pre-flight check: {} missing files to download",
            missing_tasks.len()
        );
    }
    Ok(missing_tasks)
}

// ============ Argument Parsing ============

/// Parse JVM arguments from version metadata, applying rules and substitutions.
pub fn parse_jvm_arguments(
    version_meta: &VersionMeta,
    config: &LaunchConfig,
) -> Result<Vec<String>, String> {
    let mut args = Vec::new();

    // Handle new format (arguments.jvm)
    if let Some(arguments) = &version_meta.arguments {
        if let Some(jvm) = &arguments.jvm {
            parse_argument_list(jvm, &mut args)?;
        }
    } else {
        // Fallback for older versions (like 1.12.2)
        args.push("-Djava.library.path=${natives_directory}".to_string());
        args.push("-cp".to_string());
        args.push("${classpath}".to_string());
    }

    // Apply template substitutions
    let game_dir = config.game_directory.to_string_lossy().to_string();
    let natives_dir = config.natives_directory.to_string_lossy().to_string();
    let assets_dir = config.assets_directory.to_string_lossy().to_string();

    // Build classpath string
    let classpath_str = config
        .classpath
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(CLASSPATH_SEPARATOR);

    let libraries_dir = get_minecraft_base()
        .join("libraries")
        .to_string_lossy()
        .to_string();

    for arg in &mut args {
        *arg = arg
            .replace("${auth_player_name}", &config.account.username)
            .replace("${version_name}", &config.version_id)
            .replace("${game_directory}", &game_dir)
            .replace("${assets_root}", &assets_dir)
            .replace(
                "${assets_index_name}",
                version_meta.assets.as_deref().unwrap_or("1.0"),
            )
            .replace("${auth_uuid}", &config.account.id.replace("-", "").to_lowercase())
            .replace(
                "${auth_access_token}",
                config.account.access_token.as_deref().unwrap_or("0"),
            )
            .replace("${user_properties}", "{}")
            .replace("${clientid}", "")
            .replace("${auth_xuid}", "")
            .replace(
                "${user_type}",
                if config.account.account_type == crate::auth::AccountType::Microsoft {
                    "msa"
                } else {
                    "mojang"
                },
            )
            .replace(
                "${version_type}",
                version_meta.version_type.as_deref().unwrap_or("release"),
            )
            .replace("${natives_directory}", &natives_dir)
            .replace("${launcher_name}", LAUNCHER_NAME)
            .replace("${launcher_version}", LAUNCHER_VERSION)
            .replace("${classpath}", &classpath_str)
            .replace("${library_directory}", &libraries_dir)
            .replace("${classpath_separator}", CLASSPATH_SEPARATOR)
            .replace("${ignore_list}", "")
            .replace("${ignoreList}", "");

        // Inject the base vanilla jar into ignoreList for FML (e.g. NeoForge 1.20.6+)
        if arg.starts_with("-DignoreList=") {
            let jar_version = version_meta
                .inherits_from
                .as_deref()
                .unwrap_or(&config.version_id);
            let jar_name = format!("{}.jar", jar_version);
            if !arg.contains(&jar_name) {
                *arg = format!("{},{}", arg, jar_name);
            }
        }
    }

    // Add default JVM args if not present
    if !args.iter().any(|a| a.contains("-Xmx")) {
        args.push("-Xmx2G".to_string()); // Default 2GB heap
    }
    if !args.iter().any(|a| a.contains("-Xms")) {
        args.push("-Xms512M".to_string()); // Default 512MB initial
    }

    tracing::debug!("Parsed JVM args: {:?}", args);
    Ok(args)
}

/// Parse game arguments from version metadata.
pub fn parse_game_arguments(
    version_meta: &VersionMeta,
    config: &LaunchConfig,
) -> Result<Vec<String>, String> {
    let mut args = Vec::new();

    // Handle old format (minecraftArguments)
    if let Some(mc_args) = &version_meta.minecraft_arguments {
        args.extend(mc_args.split_whitespace().map(String::from));
    }

    // Handle new format (arguments.game)
    if let Some(arguments) = &version_meta.arguments {
        if let Some(game) = &arguments.game {
            parse_argument_list(game, &mut args)?;
        }
    }

    // Apply template substitutions
    let game_dir = config.game_directory.to_string_lossy().to_string();
    let assets_dir = config.assets_directory.to_string_lossy().to_string();
    let libraries_dir = get_minecraft_base()
        .join("libraries")
        .to_string_lossy()
        .to_string();
    let width = if config.window_width > 0 {
        config.window_width
    } else {
        DEFAULT_WINDOW_WIDTH
    };
    let height = if config.window_height > 0 {
        config.window_height
    } else {
        DEFAULT_WINDOW_HEIGHT
    };
    let width_str = width.to_string();
    let height_str = height.to_string();

    for arg in &mut args {
        *arg = arg
            .replace("${auth_player_name}", &config.account.username)
            .replace("${version_name}", &config.version_id)
            .replace("${game_directory}", &game_dir)
            .replace("${assets_root}", &assets_dir)
            .replace(
                "${assets_index_name}",
                version_meta.assets.as_deref().unwrap_or("1.0"),
            )
            .replace("${auth_uuid}", &config.account.id.replace("-", "").to_lowercase())
            .replace(
                "${auth_access_token}",
                config.account.access_token.as_deref().unwrap_or("0"),
            )
            .replace("${user_properties}", "{}")
            .replace("${clientid}", "")
            .replace("${auth_xuid}", "")
            .replace(
                "${user_type}",
                if config.account.account_type == crate::auth::AccountType::Microsoft {
                    "msa"
                } else {
                    "mojang"
                },
            )
            .replace(
                "${version_type}",
                version_meta.version_type.as_deref().unwrap_or("release"),
            )
            .replace("${launcher_name}", LAUNCHER_NAME)
            .replace("${launcher_version}", LAUNCHER_VERSION)
            .replace("${library_directory}", &libraries_dir)
            .replace("${classpath_separator}", CLASSPATH_SEPARATOR)
            .replace("${ignore_list}", "")
            .replace("${ignoreList}", "")
            .replace("${resolution_width}", &width_str)
            .replace("${resolution_height}", &height_str);
    }

    let mut has_width = false;
    let mut has_height = false;
    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "--width" {
            has_width = true;
            if idx + 1 < args.len() && !args[idx + 1].starts_with("--") {
                args[idx + 1] = width_str.clone();
                idx += 2;
                continue;
            } else {
                args.insert(idx + 1, width_str.clone());
                idx += 2;
                continue;
            }
        } else if args[idx].starts_with("--width=") {
            has_width = true;
            args[idx] = format!("--width={}", width_str);
        } else if args[idx] == "--height" {
            has_height = true;
            if idx + 1 < args.len() && !args[idx + 1].starts_with("--") {
                args[idx + 1] = height_str.clone();
                idx += 2;
                continue;
            } else {
                args.insert(idx + 1, height_str.clone());
                idx += 2;
                continue;
            }
        } else if args[idx].starts_with("--height=") {
            has_height = true;
            args[idx] = format!("--height={}", height_str);
        }
        idx += 1;
    }

    if !has_width {
        args.push("--width".to_string());
        args.push(width_str);
    }
    if !has_height {
        args.push("--height".to_string());
        args.push(height_str);
    }

    // Inject direct connection arguments if provided
    if let (Some(ip), Some(port)) = (&config.server_ip, config.server_port) {
        let formatted_host = if ip.contains(':') && !ip.starts_with('[') {
            format!("[{}]", ip)
        } else {
            ip.clone()
        };
        let supports_quick_play =
            supports_quick_play_multiplayer(version_meta, &config.version_id);

        tracing::info!(
            "Injecting direct connection arguments for {}:{} (quickPlay={})",
            formatted_host,
            port,
            supports_quick_play
        );

        if supports_quick_play {
            // Newer versions (1.20+) use --quickPlayMultiplayer
            args.push("--quickPlayMultiplayer".to_string());
            args.push(format!("{}:{}", formatted_host, port));
        } else {
            // Older versions (pre-1.20) use --server and --port
            args.push("--server".to_string());
            args.push(ip.clone());
            args.push("--port".to_string());
            args.push(port.to_string());
        }
    }

    tracing::debug!("Parsed game args (count={})", args.len());
    Ok(args)
}

fn parse_mc_version_quick_play(ver: &str) -> Option<bool> {
    for token in ver.split(|c: char| c == '-' || c.is_whitespace()) {
        if let Some(rest) = token.strip_prefix("1.") {
            let minor_str = rest
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or("");
            if let Ok(minor) = minor_str.parse::<u32>() {
                return Some(minor >= 20);
            }
        }
        // Snapshot format e.g. 23w14a (Quick Play was added in 23w14a)
        if token.len() >= 5 && token.is_ascii() && token.as_bytes().get(2) == Some(&b'w') {
            if let (Ok(yy), Ok(ww)) = (token[..2].parse::<u32>(), token[3..5].parse::<u32>()) {
                return Some(yy > 23 || (yy == 23 && ww >= 14));
            }
        }
        // Year-based versioning e.g. 26.1
        if let Some((major_s, minor_s)) = token.split_once('.') {
            if minor_s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                if let Ok(major) = major_s.parse::<u32>() {
                    if major >= 25 {
                        return Some(true);
                    }
                }
            }
        }
    }
    None
}

fn supports_quick_play_multiplayer(version_meta: &VersionMeta, version_id: &str) -> bool {
    if version_meta
        .arguments
        .as_ref()
        .and_then(|a| a.game.as_ref())
        .is_some_and(|g| g.to_string().contains("quickPlayMultiplayer"))
    {
        return true;
    }
    if version_meta.minecraft_arguments.is_some() && version_meta.arguments.is_none() {
        return false;
    }
    if version_meta
        .java_version
        .as_ref()
        .is_some_and(|j| j.major_version >= 21)
    {
        return true;
    }
    for candidate in [
        version_meta.inherits_from.as_deref(),
        version_meta.asset_index.as_ref().map(|a| a.id.as_str()),
        Some(version_meta.id.as_str()),
        Some(version_id),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(supported) = parse_mc_version_quick_play(candidate) {
            return supported;
        }
    }
    if let Some(ts) = version_meta
        .release_time
        .as_deref()
        .or(version_meta.time.as_deref())
    {
        if ts.len() >= 10 && ts.is_char_boundary(10) && &ts[..10] >= "2023-04-05" {
            return true;
        }
    }
    false
}

/// Parse the argument list which can contain strings or objects with rules.
fn parse_argument_list(value: &serde_json::Value, args: &mut Vec<String>) -> Result<(), String> {
    match value {
        serde_json::Value::Array(arr) => {
            for item in arr {
                parse_argument_value(item, args)?;
            }
        }
        serde_json::Value::Object(obj) => {
            // This is a rule object: { "rules": [...], "value": [...] }
            if obj.contains_key("rules") {
                if !apply_rules(obj)? {
                    return Ok(()); // Rules don't apply, skip this
                }
                // Rules apply, get the value
                if let Some(value) = obj.get("value") {
                    parse_argument_value(value, args)?;
                }
            } else {
                // Object as string value
                if let Some(s) = obj.get("value") {
                    if let Some(s) = s.as_str() {
                        args.push(s.to_string());
                    }
                }
            }
        }
        serde_json::Value::String(s) => {
            args.push(s.clone());
        }
        _ => {}
    }
    Ok(())
}

/// Parse a single argument value (can be string or array).
fn parse_argument_value(value: &serde_json::Value, args: &mut Vec<String>) -> Result<(), String> {
    match value {
        serde_json::Value::String(s) => {
            args.push(s.clone());
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let serde_json::Value::String(s) = item {
                    args.push(s.clone());
                }
            }
        }
        serde_json::Value::Object(obj)
            // Object with rules
            if obj.contains_key("rules") => {
                if !apply_rules(obj)? {
                    return Ok(());
                }
                if let Some(value) = obj.get("value") {
                    parse_argument_value(value, args)?;
                }
            }
        _ => {}
    }
    Ok(())
}

/// Apply rules from a rule object.
/// Returns true if the argument should be included (allowed).
///
/// Algorithm:
/// 1. If no rules array, default is ALLOW (for backward compatibility)
/// 2. If rules exist, default is DISALLOW
/// 3. For each rule, check if it applies to current OS:
///    - If OS matches, use its action to set the final result
///    - If OS doesn't match, skip that rule
fn apply_rules(rule_obj: &serde_json::Map<String, serde_json::Value>) -> Result<bool, String> {
    let rules = match rule_obj.get("rules").and_then(|v| v.as_array()) {
        Some(r) if !r.is_empty() => r,
        _ => return Ok(true), // No rules = allow everything
    };

    // When rules exist, default is to DISALLOW
    let mut allowed = false;
    let mut has_applied_rule = false;

    for rule in rules {
        let action = rule
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("allow");

        let os_rule = rule.get("os").and_then(|v| v.as_object());
        let features = rule.get("features").and_then(|v| v.as_object());

        // Check if this rule applies to current OS
        let os_name = os_rule.and_then(|o| o.get("name").and_then(|v| v.as_str()));
        let os_arch = os_rule.and_then(|o| o.get("arch").and_then(|v| v.as_str()));
        let os_matches = matches_os_condition(os_name, os_arch);

        // Check feature conditions
        // By default, all special features are disabled (normal launch, not quick play, not demo)
        let features_ok = if let Some(feats) = features {
            // Our launcher default states
            let is_demo = false;
            let is_applet = false;
            let is_quick_play_singleplayer = false;
            let is_quick_play_multiplayer = false;
            let is_quick_play_realms = false;
            let has_custom_resolution = false;

            // Check each feature requirement
            for (feature_name, required_state) in feats {
                let actual_state = match feature_name.as_str() {
                    "demo" => is_demo,
                    "applet" => is_applet,
                    "is_quick_play_singleplayer" => is_quick_play_singleplayer,
                    "is_quick_play_multiplayer" => is_quick_play_multiplayer,
                    "is_quick_play_realms" => is_quick_play_realms,
                    "has_custom_resolution" => has_custom_resolution,
                    _ => false, // Unknown features default to false (disabled)
                };

                // If the required state doesn't match our actual state, this rule doesn't apply
                if actual_state != *required_state {
                    break; // Will set features_ok = false
                }
            }

            // Verify all feature requirements are satisfied
            let mut all_satisfied = true;
            for (feature_name, required_state) in feats {
                let actual_state = match feature_name.as_str() {
                    "demo" => is_demo,
                    "applet" => is_applet,
                    "is_quick_play_singleplayer" => is_quick_play_singleplayer,
                    "is_quick_play_multiplayer" => is_quick_play_multiplayer,
                    "is_quick_play_realms" => is_quick_play_realms,
                    "has_custom_resolution" => has_custom_resolution,
                    _ => false,
                };
                if actual_state != *required_state {
                    all_satisfied = false;
                    break;
                }
            }
            all_satisfied
        } else {
            true // No feature requirements = always applies
        };

        // Only update allowed if the rule actually applies to current platform
        if os_matches && features_ok {
            has_applied_rule = true;
            allowed = action == "allow";
        }
    }

    // If no rule matched current OS, default to allowing (for backward compatibility)
    if !has_applied_rule {
        allowed = false;
    }

    Ok(allowed)
}

/// Auto-repair a missing instance by inferring its type and reinstalling it
async fn auto_repair_missing_instance(app: &AppHandle, version_id: &str) -> Result<(), AppError> {
    tracing::info!(
        "Attempting to auto-repair missing instance JSON for: {}",
        version_id
    );

    // Notify frontend
    let _ = app.emit(
        "launch-status",
        serde_json::json!({
            "status": "repairing_dependency",
            "version": version_id
        }),
    );

    // Try to parse the existing JSON if available to get the mc_version
    let base_dir = crate::core::mojang::get_minecraft_base();
    let json_path = base_dir
        .join("versions")
        .join(version_id)
        .join(format!("{}.json", version_id));
    let mut mc_version_from_json = None;
    if let Ok(content) = tokio::fs::read_to_string(&json_path).await {
        if let Ok(meta) = serde_json::from_str::<crate::core::mojang::VersionMeta>(&content) {
            mc_version_from_json = meta.inherits_from.clone();
        }
    }

    // Parse the version ID to determine the type
    if version_id.starts_with("fabric-loader-") {
        // Format: fabric-loader-{loader_version}-{mc_version}
        let parts: Vec<&str> = version_id.split('-').collect();
        let (loader_version, mc_version) = if parts.len() >= 4 {
            (parts[2].to_string(), parts[3..].join("-"))
        } else {
            let l_version = parts[2..].join("-");
            let m_version = mc_version_from_json
                .clone()
                .unwrap_or_else(|| "unknown".to_string());
            (l_version, m_version)
        };

        crate::core::fabric::install_fabric_instance(
            mc_version,
            loader_version,
            version_id.to_string(), // use the same ID as the folder name
            Some(true),
            app.clone(),
        )
        .await?;
        return Ok(());
    } else if version_id.starts_with("forge-") || version_id.starts_with("neoforge-") {
        let parts: Vec<&str> = version_id.split('-').collect();
        let loader_type = parts[0].to_string();

        let (mc_version, loader_version) = if parts.len() >= 3 {
            // Format: {loader_type}-{mc_version}-{loader_version}
            (parts[1].to_string(), parts[2..].join("-"))
        } else {
            // Format: {loader_type}-{loader_version} (like neoforge-21.1.227)
            let l_version = parts[1..].join("-");
            let m_version = mc_version_from_json.clone().unwrap_or_else(|| {
                // Heuristic fallback for NeoForge 20.5+ if JSON is missing
                let v_parts: Vec<&str> = l_version.split('.').collect();
                if v_parts.len() >= 2 {
                    format!("1.{}.{}", v_parts[0], v_parts[1])
                } else {
                    "unknown".to_string()
                }
            });
            (m_version, l_version)
        };

        crate::core::forge::install_forge_instance(
            mc_version,
            loader_version,
            loader_type,
            version_id.to_string(), // use the same ID
            Some(true),
            app.clone(),
        )
        .await?;
        return Ok(());
    } else {
        // Assume Vanilla
        let vanilla_versions = crate::core::mojang::get_vanilla_versions().await?;
        if let Some(version) = vanilla_versions.iter().find(|v| v.id == version_id) {
            crate::core::mojang::install_vanilla_version(
                version_id.to_string(),
                version.url.clone(),
                None,
                Some(true),
                app.clone(),
            )
            .await?;
            return Ok(());
        }
    }

    Err(DawnlandError::Unknown(format!(
        "Could not determine how to auto-repair missing instance JSON: {}",
        version_id
    ))
    .into())
}

// ============ Process Launching ============

/// Verify instance integrity (check modpack tasks) and auto-repair if necessary
async fn verify_instance_integrity(
    app: &AppHandle,
    instance_dir: &std::path::Path,
) -> Result<(), AppError> {
    let modpack_tasks_path = instance_dir.join("modpack_tasks.json");
    if !modpack_tasks_path.exists() {
        return Ok(());
    }

    let _ = app.emit(
        "launch-status",
        serde_json::json!({
            "status": "verifying_integrity"
        }),
    );

    let content = tokio::fs::read_to_string(&modpack_tasks_path)
        .await
        .map_err(|e| DawnlandError::Unknown(format!("Failed to read modpack_tasks.json: {}", e)))?;

    let tasks: Vec<DownloadTask> = serde_json::from_str(&content).map_err(|e| {
        DawnlandError::Unknown(format!("Failed to parse modpack_tasks.json: {}", e))
    })?;

    let mut repair_tasks = Vec::new();

    for task in tasks {
        let path = std::path::PathBuf::from(&task.dest_path);

        // Ensure parent directories exist
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }

        if !path.exists() {
            tracing::warn!("Mod file missing: {:?}", path);
            repair_tasks.push(task);
            continue;
        }

        // Check hash or size
        if let Some(expected_hash) = &task.hash {
            if expected_hash.len() == 40 || expected_hash.len() == 64 {
                // SHA1 or SHA256 length check, we only support SHA1 locally for now
                if expected_hash.len() == 40 {
                    let path_clone = path.clone();
                    let computed_hash = tokio::task::spawn_blocking(move || {
                        crate::downloader::download::compute_sha1_sync(&path_clone)
                    })
                    .await
                    .map_err(|e| DawnlandError::ProcessError(format!("Task panicked: {}", e)))
                    .and_then(|res| res.map_err(DawnlandError::from));

                    match computed_hash {
                        Ok(computed_hash) => {
                            if computed_hash.to_lowercase() != expected_hash.to_lowercase() {
                                tracing::warn!(
                                    "Hash mismatch for {:?}: expected {}, got {}",
                                    path,
                                    expected_hash,
                                    computed_hash
                                );
                                let _ = tokio::fs::remove_file(&path).await;
                                repair_tasks.push(task);
                            }
                        }
                        Err(e) => {
                            tracing::warn!("Failed to compute hash for {:?}: {}", path, e);
                            let _ = tokio::fs::remove_file(&path).await;
                            repair_tasks.push(task);
                        }
                    }
                }
            } else if let Some(expected_size) = task.expected_size {
                if let Ok(metadata) = tokio::fs::metadata(&path).await {
                    if metadata.len() != expected_size {
                        tracing::warn!(
                            "Size mismatch for {:?}: expected {}, got {}",
                            path,
                            expected_size,
                            metadata.len()
                        );
                        let _ = tokio::fs::remove_file(&path).await;
                        repair_tasks.push(task);
                    }
                }
            }
        } else if let Some(expected_size) = task.expected_size {
            if let Ok(metadata) = tokio::fs::metadata(&path).await {
                if metadata.len() != expected_size {
                    tracing::warn!(
                        "Size mismatch for {:?}: expected {}, got {}",
                        path,
                        expected_size,
                        metadata.len()
                    );
                    let _ = tokio::fs::remove_file(&path).await;
                    repair_tasks.push(task);
                }
            }
        }
    }

    if !repair_tasks.is_empty() {
        tracing::info!(
            "Found {} corrupted or missing mods. Starting auto-repair...",
            repair_tasks.len()
        );

        let _ = app.emit(
            "launch-status",
            serde_json::json!({
                "status": "repairing_mods",
                "count": repair_tasks.len()
            }),
        );

        if let Err(e) = crate::downloader::run_batch_download(
            repair_tasks,
            app.clone(),
            crate::core::mojang::get_cancel_flag(),
        )
        .await
        {
            return Err(DawnlandError::Unknown(format!("Auto-repair failed: {}", e)).into());
        }

        let _ = app.emit(
            "launch-status",
            serde_json::json!({
                "status": "repairing_complete"
            }),
        );

        tracing::info!("Auto-repair completed");
    }

    Ok(())
}

#[derive(Debug, serde::Serialize)]
#[serde(tag = "type", content = "data")]
pub enum LaunchError {
    NoCompatibleJava { required_version: u32 },
    Other(String),
}

impl From<String> for LaunchError {
    fn from(error: String) -> Self {
        LaunchError::Other(error)
    }
}

impl From<&str> for LaunchError {
    fn from(error: &str) -> Self {
        LaunchError::Other(error.to_string())
    }
}

impl From<LaunchError> for AppError {
    fn from(err: LaunchError) -> Self {
        match err {
            LaunchError::NoCompatibleJava { required_version } => {
                DawnlandError::NoCompatibleJava { required_version }.into()
            }
            LaunchError::Other(msg) => DawnlandError::Unknown(msg).into(),
        }
    }
}
#[tauri::command]
pub async fn launch_instance(
    app: AppHandle,
    version_id: String,
    account_uuid: String,
    mut server_ip: Option<String>,
    mut server_port: Option<u16>,
) -> Result<(), AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Err(DawnlandError::Unknown("Invalid version ID".to_string()).into());
    }
    tracing::info!(
        "Launching instance {} with account {}",
        version_id,
        account_uuid
    );

    // Coordinate with active cache GC sweeps and protect shared assets/libraries until process exit.
    let launch_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;

    // Reject launching while an install, update, or other mutating task is active for this instance
    if let Some(task_manager) = app.try_state::<crate::core::task::TaskManager>() {
        if task_manager.is_instance_busy(&version_id).await || task_manager.is_instance_starting(&version_id) {
            return Err(DawnlandError::Unknown("INSTANCE_BUSY".to_string()).into());
        }
    }

    // Acquire per-instance lock shared with modpack install/update tasks
    let instance_lock = crate::core::drop_install::get_instance_lock(&version_id);
    let _instance_guard = instance_lock.lock().await;
    // Hold shared startup lock until the spawned process PID is registered in RunningInstances.
    let _launch_startup_guard = LAUNCH_STARTUP_LOCK.read().await;

    // Re-verify that no install task began while waiting for the lock
    if let Some(task_manager) = app.try_state::<crate::core::task::TaskManager>() {
        if task_manager.is_instance_busy(&version_id).await || task_manager.is_instance_starting(&version_id) {
            return Err(DawnlandError::Unknown("INSTANCE_BUSY".to_string()).into());
        }
    }

    let base_dir = get_minecraft_base();

    // Version isolation: Use instance-specific directory for game data
    let instance_dir = base_dir.join("versions").join(&version_id);

    if let Some(disk_status) = read_instance_status_if_present(&instance_dir).await {
        if disk_status.is_busy() {
            return Err(DawnlandError::Unknown("INSTANCE_BUSY".to_string()).into());
        }
        if disk_status.is_install_failed() {
            return Err(DawnlandError::Unknown("INSTANCE_INSTALL_FAILED".to_string()).into());
        }
    }

    // Apply global game settings before launch
    apply_global_game_settings(&instance_dir).await;

    // Verify and repair instance integrity before proceeding
    verify_instance_integrity(&app, &instance_dir).await?;
    let game_dir = instance_dir.clone();
    let assets_dir = base_dir.join("assets");

    // Load instance configuration early to get server_id if needed
    let instance_config = get_instance_config(version_id.clone()).await?;

    // If this instance is bound to a server, fetch it to get IP (if missing) and Name
    let mut actual_server_name = "Dawnland Server".to_string();
    if let Some(sid) = &instance_config.server_id {
        if let Ok(server) = crate::core::server::get_server(sid.clone()).await {
            actual_server_name = server.name;
            if server_ip.is_none() {
                tracing::info!(
                    "Server IP not provided, fetched from backend for server ID: {}",
                    sid
                );
                server_ip = Some(server.ip);
                server_port = Some(server.port as u16);
            }
        } else {
            tracing::warn!("Failed to fetch server info for ID: {}", sid);
        }
    }

    // If this is a server modpack (server_ip provided/resolved), ensure servers.dat exists
    if let Some(ip) = &server_ip {
        let port = server_port.unwrap_or(25565);
        let servers_dat_path = game_dir.join("servers.dat");
        let default_options_path = game_dir
            .join("config")
            .join("defaultoptions")
            .join("servers.dat");

        // Inject into main servers.dat
        if let Err(e) = inject_server_to_dat(&servers_dat_path, &actual_server_name, ip, port).await
        {
            tracing::warn!("Failed to write servers.dat: {}", e);
        } else {
            tracing::info!("Injected server to servers.dat at {:?}", servers_dat_path);
        }

        // Also inject into defaultoptions if the folder exists
        if default_options_path
            .parent()
            .map(|p| p.exists())
            .unwrap_or(false)
        {
            if let Err(e) =
                inject_server_to_dat(&default_options_path, &actual_server_name, ip, port).await
            {
                tracing::warn!("Failed to write defaultoptions/servers.dat: {}", e);
            } else {
                tracing::info!("Injected server to defaultoptions/servers.dat");
            }
        }
    }

    // Load account
    let accounts = crate::auth::get_accounts().await?;
    let mut account = accounts
        .iter()
        .find(|a| a.id == account_uuid)
        .ok_or_else(|| "Account not found".to_string())?
        .clone();

    // Ensure Microsoft token is valid before launch (reusing unexpired tokens across instances)
    if account.account_type == crate::auth::AccountType::Microsoft {
        tracing::debug!("Validating/refreshing Microsoft token before launch...");
        match crate::auth::ensure_microsoft_token_valid(&account.id).await {
            Ok(updated_account) => {
                account = updated_account;
                tracing::debug!("Microsoft token ready for launch");
            }
            Err(e) => {
                if e.code == "MICROSOFT_REAUTH_REQUIRED" {
                    return Err(e); // Let UI handle this specific error variant
                }
                tracing::warn!("Failed to validate/refresh Microsoft token: {}. Will try launching with existing token.", e.message);
            }
        }
    }

    // Auto-refresh Authlib token before launch
    if account.account_type == crate::auth::AccountType::Authlib {
        tracing::debug!("Verifying Authlib token before launch...");
        match crate::auth::ensure_authlib_token_valid(&account.id).await {
            Ok(updated_account) => {
                account = updated_account;
                tracing::debug!("Authlib token verified/refreshed successfully");
            }
            Err(e) => {
                tracing::warn!("Failed to verify/refresh Authlib token: {}", e.message);
                return Err(DawnlandError::AuthlibReauthRequired.into());
            }
        }
    }

    // Load version metadata
    let version_json_path = base_dir
        .join("versions")
        .join(&version_id)
        .join(format!("{}.json", version_id));

    let mut version_json_content = match tokio::fs::read_to_string(&version_json_path).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(
                "Failed to read version JSON for {}, attempting auto-repair... ({})",
                version_id,
                e
            );
            auto_repair_missing_instance(&app, &version_id).await?;
            tokio::fs::read_to_string(&version_json_path)
                .await
                .map_err(|e| {
                    format!("Auto-repair succeeded but failed to read JSON again: {}", e)
                })?
        }
    };

    let mut version_meta: VersionMeta = serde_json::from_str(&version_json_content)
        .map_err(|e| format!("Failed to parse version JSON: {e}"))?;

    // Self-healing check: If this instance is explicitly configured as Vanilla in dlml.json,
    // but the version JSON on disk still has loader mainClass or loader inheritsFrom, auto-repair it!
    if instance_config.loader_type == Some(crate::models::instance::LoaderType::Vanilla) {
        let is_loader_main = version_meta
            .main_class
            .as_deref()
            .map(|m| {
                let lower = m.to_lowercase();
                lower.contains("fabric") || lower.contains("knot") || lower.contains("bootstraplauncher")
            })
            .unwrap_or(false);

        let has_loader_inherits = version_meta
            .inherits_from
            .as_deref()
            .map(|i| {
                let lower = i.to_lowercase();
                lower.contains("fabric") || lower.contains("forge") || lower.contains("neoforge")
            })
            .unwrap_or(false);

        if is_loader_main || has_loader_inherits {
            tracing::warn!(
                "Instance {} is configured as Vanilla in dlml.json, but version JSON still contains loader components! Auto-repairing to pure vanilla...",
                version_id
            );
            let mc_ver = instance_config.mc_version.clone().unwrap_or_else(|| version_id.clone());
            if let Ok(pure_json) = crate::core::mod_loader::acquire_pure_vanilla_json(&mc_ver, &version_id).await {
                if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&pure_json) {
                    if let Some(obj) = parsed.as_object_mut() {
                        obj.insert("id".to_string(), serde_json::json!(version_id));
                        obj.remove("inheritsFrom");
                    }
                    if let Ok(serialized) = serde_json::to_string_pretty(&parsed) {
                        let write_res = crate::core::fs_utils::write_file_atomic(&version_json_path, serialized.as_bytes()).await;
                        if let Err(ref e) = write_res {
                            tracing::warn!("Failed to atomically save repaired version JSON for {}: {}", version_id, e);
                        } else if let Ok(reloaded) = serde_json::from_str::<VersionMeta>(&serialized) {
                            version_meta = reloaded;
                            tracing::info!("Auto-repaired version JSON for {} to pure vanilla successfully", version_id);
                        }
                    }
                }
            }
        }
    }

    // Merge libraries from inheritsFrom
    let mut merged_libraries = version_meta.libraries.clone().unwrap_or_default();

    let mut current_inherits = version_meta.inherits_from.clone();
    let mut final_base_version = version_id.clone();
    let mut forge_version_id = None;

    if version_meta.main_class.as_deref() == Some("cpw.mods.bootstraplauncher.BootstrapLauncher")
        || version_meta
            .main_class
            .as_deref()
            .unwrap_or("")
            .contains("forge")
    {
        forge_version_id = Some(version_id.clone());
    }

    // Handle inheritsFrom recursively (used by Modpacks, Fabric, Forge, etc.)
    let mut visited_parents = std::collections::HashSet::new();
    while let Some(parent_version) = current_inherits.take() {
        if !visited_parents.insert(parent_version.clone()) || visited_parents.len() > 8 {
            tracing::warn!(
                "Detected circular or overly deep inheritsFrom chain at {}, breaking loop",
                parent_version
            );
            break;
        }
        tracing::debug!(
            "Version inherits from {}, loading parent...",
            parent_version
        );

        let parent_dir = base_dir.join("versions").join(&parent_version);
        let cache_json_path = crate::core::mojang::get_dawnland_cache()
            .join(&parent_version)
            .join(format!("{}.json", parent_version));

        let parent_json_path = if parent_version == version_id && cache_json_path.exists() {
            cache_json_path
        } else {
            verify_instance_integrity(&app, &parent_dir).await?;
            parent_dir.join(format!("{}.json", parent_version))
        };

        let parent_content = match tokio::fs::read_to_string(&parent_json_path).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    "Failed to read parent JSON for {}, attempting auto-repair... ({})",
                    parent_version,
                    e
                );
                auto_repair_missing_instance(&app, &parent_version).await?;
                tokio::fs::read_to_string(&parent_json_path)
                    .await
                    .map_err(|e| {
                        format!("Auto-repair succeeded but failed to read JSON again: {}", e)
                    })?
            }
        };

        let mut parent_meta: VersionMeta = serde_json::from_str(&parent_content)
            .map_err(|e| format!("Failed to parse parent version JSON: {e}"))?;

        if parent_meta.main_class.as_deref() == Some("cpw.mods.bootstraplauncher.BootstrapLauncher")
            || parent_meta
                .main_class
                .as_deref()
                .unwrap_or("")
                .contains("forge")
        {
            forge_version_id = Some(parent_version.clone());
        }

        merged_libraries.extend(parent_meta.libraries.clone().unwrap_or_default());

        // Merge parent data into version_meta
        // Use parent's data if current version doesn't have it
        if version_meta.main_class.is_none() {
            version_meta.main_class = parent_meta.main_class;
        }
        if version_meta.minecraft_arguments.is_none() {
            version_meta.minecraft_arguments = parent_meta.minecraft_arguments;
        }

        // Deep merge arguments: parent first, then child appends
        if let Some(parent_args) = parent_meta.arguments.take() {
            if let Some(child_args) = version_meta.arguments.take() {
                // Both have arguments - deep merge
                let mut merged = parent_args;

                // Merge game args: parent first, then child
                // Use merged.game since merged now holds parent_args
                if let Some(parent_game) = merged.game.take() {
                    let mut game_list = parent_game.clone();
                    if let Some(child_game) = child_args.game {
                        // Extend game args - child appends after parent
                        match (game_list.clone(), child_game) {
                            (
                                serde_json::Value::Array(mut parent_arr),
                                serde_json::Value::Array(child_arr),
                            ) => {
                                parent_arr.extend(child_arr);
                                game_list = serde_json::Value::Array(parent_arr);
                            }
                            (serde_json::Value::Array(mut parent_arr), other) => {
                                parent_arr.push(other);
                                game_list = serde_json::Value::Array(parent_arr);
                            }
                            (other, serde_json::Value::Array(child_arr)) => {
                                let mut combined = vec![other];
                                combined.extend(child_arr);
                                game_list = serde_json::Value::Array(combined);
                            }
                            _ => {}
                        }
                    }
                    merged.game = Some(game_list);
                } else if let Some(child_game) = child_args.game {
                    merged.game = Some(child_game);
                }

                // Merge JVM args: parent first, then child
                // Use merged.jvm since merged now holds parent_args
                if let Some(parent_jvm) = merged.jvm.take() {
                    let mut jvm_list = parent_jvm.clone();
                    if let Some(child_jvm) = child_args.jvm {
                        match (jvm_list.clone(), child_jvm) {
                            (
                                serde_json::Value::Array(mut parent_arr),
                                serde_json::Value::Array(child_arr),
                            ) => {
                                parent_arr.extend(child_arr);
                                jvm_list = serde_json::Value::Array(parent_arr);
                            }
                            (serde_json::Value::Array(mut parent_arr), other) => {
                                parent_arr.push(other);
                                jvm_list = serde_json::Value::Array(parent_arr);
                            }
                            (other, serde_json::Value::Array(child_arr)) => {
                                let mut combined = vec![other];
                                combined.extend(child_arr);
                                jvm_list = serde_json::Value::Array(combined);
                            }
                            _ => {}
                        }
                    }
                    merged.jvm = Some(jvm_list);
                } else if let Some(child_jvm) = child_args.jvm {
                    merged.jvm = Some(child_jvm);
                }

                version_meta.arguments = Some(merged);
            } else {
                // Child has no arguments, use parent's
                version_meta.arguments = Some(parent_args);
            }
            version_meta.assets = parent_meta.assets;
        }
        if version_meta.asset_index.is_none() {
            version_meta.asset_index = parent_meta.asset_index;
        }
        if version_meta.downloads.is_none() {
            version_meta.downloads = parent_meta.downloads;
        }
        if version_meta.java_version.is_none() {
            version_meta.java_version = parent_meta.java_version;
        }
        if version_meta.release_time.is_none() {
            version_meta.release_time = parent_meta.release_time;
        }
        if version_meta.time.is_none() {
            version_meta.time = parent_meta.time;
        }

        // Merge libraries: parent libraries + current libraries
        let mut merged_libs = parent_meta.libraries.clone().unwrap_or_default();
        if let Some(current_libs) = version_meta.libraries.take() {
            merged_libs.extend(current_libs);
        }
        version_meta.libraries = Some(merged_libs);

        final_base_version = parent_version;
        current_inherits = parent_meta.inherits_from;

        tracing::debug!("Successfully merged parent version into {}", version_id);
    }

    if final_base_version != version_id {
        version_meta.inherits_from = Some(final_base_version);
    }

    // Get main class
    let main_class = version_meta
        .main_class
        .clone()
        .unwrap_or_else(|| "net.minecraft.client.main.Main".to_string());

    // Get libraries
    let libraries = version_meta.libraries.as_deref().unwrap_or(&[]);

    // ========== Pre-flight Check: Verify and Auto-repair Missing Files ==========
    let jar_version = version_meta.inherits_from.as_deref().unwrap_or(&version_id);

    let missing_files = verify_and_collect_missing_files(&version_meta, jar_version).await?;

    let mut requires_forge_repair = false;
    if forge_version_id.is_some() {
        if let Some(args) = &version_meta.arguments {
            if let Some(game_args) = &args.game {
                if let Some(arr) = game_args.as_array() {
                    let mut is_forge_arg = false;
                    for arg in arr {
                        if let Some(s) = arg.as_str() {
                            if s == "--fml.neoForgeVersion" || s == "--fml.forgeVersion" {
                                is_forge_arg = true;
                                continue;
                            }
                            if is_forge_arg {
                                let neoforge_dir = base_dir
                                    .join("libraries")
                                    .join("net")
                                    .join("neoforged")
                                    .join("neoforge")
                                    .join(s);
                                let mut forge_found = false;

                                let forge_base = base_dir
                                    .join("libraries")
                                    .join("net")
                                    .join("minecraftforge")
                                    .join("forge");
                                if forge_base.exists() {
                                    if let Ok(mut entries) = tokio::fs::read_dir(&forge_base).await
                                    {
                                        while let Ok(Some(entry)) = entries.next_entry().await {
                                            if entry.file_name().to_string_lossy().contains(s) {
                                                forge_found = true;
                                                break;
                                            }
                                        }
                                    }
                                }

                                if !neoforge_dir.exists() && !forge_found {
                                    tracing::warn!(
                                        "Forge/NeoForge core directory for version {} is missing!",
                                        s
                                    );
                                    requires_forge_repair = true;
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    if !missing_files.is_empty() || requires_forge_repair {
        tracing::info!(
            "Detected {} missing libraries and forge_repair={}. Starting auto-repair...",
            missing_files.len(),
            requires_forge_repair
        );

        // Notify frontend: entering repairing state
        let _ = app.emit(
            "instance-state-changed",
            serde_json::json!({
                "versionId": version_id,
                "status": "repairing",
                "missingCount": missing_files.len()
            }),
        );

        if !missing_files.is_empty() {
            // Download missing files
            let app_for_download = app.clone();
            if let Err(e) = run_batch_download(
                missing_files,
                app_for_download,
                crate::core::mojang::get_cancel_flag(),
            )
            .await
            {
                return Err(DawnlandError::Unknown(format!(
                    "Failed to auto-repair missing files: {}",
                    e
                ))
                .into());
            }
        }

        if requires_forge_repair {
            if let Some(forge_id) = forge_version_id {
                tracing::warn!("Forge/NeoForge core files were missing. Re-running FML installer for safety...");
                auto_repair_missing_instance(&app, &forge_id).await?;
            }
        }

        // Notify frontend: repairing complete
        let _ = app.emit(
            "instance-state-changed",
            serde_json::json!({
                "versionId": version_id,
                "status": "repairing_complete"
            }),
        );

        tracing::info!("Auto-repair complete. Proceeding with launch...");
    }

    // Extract natives
    let natives_dir = extract_natives(&version_id, libraries).await?;
    tracing::debug!("Natives extracted to: {:?}", natives_dir);

    // Build classpath
    tracing::debug!("Building classpath for version: {}", version_id);
    let classpath = build_classpath(&version_id, &version_meta, libraries)?;
    tracing::debug!("Classpath built with {} entries", classpath.len());

    // Create launch config
    let window_width = if instance_config.window_width > 0 {
        instance_config.window_width
    } else {
        DEFAULT_WINDOW_WIDTH
    };
    let window_height = if instance_config.window_height > 0 {
        instance_config.window_height
    } else {
        DEFAULT_WINDOW_HEIGHT
    };
    let config = LaunchConfig {
        version_id: version_id.clone(),
        account: account.clone(),
        game_directory: game_dir.clone(),
        assets_directory: assets_dir.clone(),
        natives_directory: natives_dir.clone(),
        classpath: classpath.clone(),
        main_class: main_class.clone(),
        jvm_args: Vec::new(),
        game_args: Vec::new(),
        server_ip: server_ip.clone(), // use the resolved mutable server_ip
        server_port,
        window_width,
        window_height,
    };

    // Determine Java executable path: instance config > recommended matching java > system default
    let java_executable = match &instance_config.java_path {
        Some(path) if !path.is_empty() => path.clone(),
        _ => {
            let recommended_major = version_meta
                .java_version
                .as_ref()
                .map(|v| v.major_version)
                .unwrap_or_else(|| {
                    let mc_version = version_meta
                        .inherits_from
                        .as_ref()
                        .unwrap_or(&version_meta.id);
                    let major = crate::core::java::get_recommended_java(mc_version);
                    tracing::debug!(
                        "Recommended Java major version for MC {}: {}",
                        mc_version,
                        major
                    );
                    major
                });

            if version_meta.java_version.is_some() {
                tracing::debug!("Using Java major version from JSON: {}", recommended_major);
            }

            // Try to find a scanned Java that matches the recommended version, or a newer one
            let local_javas = crate::core::java::scan_local_javas()
                .await
                .unwrap_or_default();

            let matched_java = local_javas
                .iter()
                .find(|j| j.major_version == recommended_major)
                .or_else(|| {
                    local_javas
                        .iter()
                        .find(|j| j.major_version > recommended_major)
                });

            if let Some(j) = matched_java {
                tracing::debug!(
                    "Found compatible Java: {} (Version {})",
                    j.path,
                    j.major_version
                );
                j.path.clone()
            } else {
                tracing::error!("Could not find compatible Java >= {}", recommended_major);
                return Err(AppError::from(LaunchError::NoCompatibleJava {
                    required_version: recommended_major,
                }));
            }
        }
    };

    tracing::debug!("Using Java executable: {}", java_executable);

    // ========== Pre-flight Check: Validate Java & Detect Version ==========
    let java_check = crate::core::utils::create_hidden_command(&java_executable)
        .arg("-version")
        .output()
        .await;

    let mut java_major_version: u32 = 8; // Default to Java 8 for safety
    let mut is_openj9 = false;

    match java_check {
        Ok(output) if output.status.success() => {
            // Parse Java version from stderr (Java prints version to stderr)
            let stderr_output = String::from_utf8_lossy(&output.stderr);
            tracing::debug!(
                "Java version check output: {}",
                stderr_output.lines().next().unwrap_or("unknown")
            );

            // Try to extract major version from output like "openjdk version \"21.0.8\""
            let major_version = crate::core::java::extract_major_version(&stderr_output);
            if major_version > 0 {
                java_major_version = major_version;
                tracing::debug!("Detected Java Major Version: {}", java_major_version);
            }

            if crate::core::java::is_openj9(&stderr_output) {
                is_openj9 = true;
                tracing::debug!("Detected OpenJ9 JVM");
            }
        }
        Ok(output) => {
            let stderr_output = String::from_utf8_lossy(&output.stderr);
            return Err(DawnlandError::ProcessError(format!(
                "Java executable '{}' failed to run.\nError: {}",
                java_executable, stderr_output
            ))
            .into());
        }
        Err(e) => {
            return Err(DawnlandError::ProcessError(format!(
                "Failed to execute Java at '{}': {}\nPlease ensure Java is installed and the path is valid.",
                java_executable, e
            )).into());
        }
    }

    // Validate Java version compatibility
    // Use asset_index.id if available (e.g. "1.20", "1.16") to better guess MC version for custom pack names
    let mc_version_for_check = if let Some(asset_index) = &version_meta.asset_index {
        &asset_index.id
    } else {
        version_meta
            .inherits_from
            .as_ref()
            .unwrap_or(&version_meta.id)
    };

    let required_java = crate::core::java::get_recommended_java(mc_version_for_check);
    if java_major_version < required_java {
        return Err(AppError::from(format!(
            "Minecraft {} requires Java {} or newer, but the selected Java version is Java {}.\n\nPlease install the correct Java version or select a compatible one in the instance settings.",
            mc_version_for_check, required_java, java_major_version
        )));
    }

    // ========== Authlib Injector Setup ==========
    if account.account_type == crate::auth::AccountType::Authlib {
        let injector_path = base_dir.join("authlib-injector.jar");
        if !injector_path.exists() {
            let _injector_guard = AUTHLIB_INJECTOR_LOCK.lock().await;
            if !injector_path.exists() {
                tracing::info!("Fetching latest authlib-injector...");
                if let Ok(res) = crate::core::utils::get_http_client()
                    .get("https://authlib-injector.yushi.moe/artifact/latest.json")
                    .send()
                    .await
                {
                    if let Ok(json) = res.json::<serde_json::Value>().await {
                        if let Some(download_url) = json.get("download_url").and_then(|v| v.as_str()) {
                            let expected_sha256 = json
                                .get("checksums")
                                .and_then(|c| c.get("sha256"))
                                .and_then(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            tracing::info!("Downloading authlib-injector from {}", download_url);
                            let _ = app.emit(
                                "instance-state-changed",
                                serde_json::json!({
                                    "versionId": version_id,
                                    "status": "downloading_authlib_injector"
                                }),
                            );
                            let missing = vec![crate::downloader::DownloadTask::new(
                                download_url.to_string(),
                                injector_path.to_string_lossy().to_string(),
                                None,
                                None,
                            )];
                            if let Err(e) = crate::downloader::run_batch_download(
                                missing,
                                app.clone(),
                                crate::core::mojang::get_cancel_flag(),
                            )
                            .await
                            {
                                tracing::warn!("Failed to download authlib-injector: {}", e);
                            } else if let Some(ref exp_sha256) = expected_sha256 {
                                match crate::core::fs_utils::compute_sha256(&injector_path).await {
                                    Ok(actual) if actual.eq_ignore_ascii_case(exp_sha256) => {
                                        tracing::info!("Verified authlib-injector SHA-256 successfully");
                                    }
                                    Ok(actual) => {
                                        let _ = tokio::fs::remove_file(&injector_path).await;
                                        return Err(DawnlandError::Unknown(format!(
                                            "authlib-injector SHA-256 mismatch: expected {}, got {}",
                                            exp_sha256, actual
                                        ))
                                        .into());
                                    }
                                    Err(e) => {
                                        let _ = tokio::fs::remove_file(&injector_path).await;
                                        return Err(DawnlandError::Unknown(format!(
                                            "Failed to verify authlib-injector SHA-256: {}",
                                            e
                                        ))
                                        .into());
                                    }
                                }
                            } else {
                                let _ = tokio::fs::remove_file(&injector_path).await;
                                return Err(DawnlandError::Unknown(
                                    "Missing checksums.sha256 for authlib-injector".to_string(),
                                )
                                .into());
                            }
                        }
                    }
                }
            }
        }
    }

    // Parse JVM args
    let mut jvm_args = parse_jvm_arguments(&version_meta, &config)?;

    // Add authlib-injector javaagent
    if account.account_type == crate::auth::AccountType::Authlib {
        let injector_path = base_dir.join("authlib-injector.jar");
        if injector_path.exists() {
            if let Some(authlib_url) = &account.authlib_url {
                jvm_args.insert(
                    0,
                    format!(
                        "-javaagent:{}={}",
                        injector_path.to_string_lossy(),
                        authlib_url
                    ),
                );
                tracing::info!("Injected authlib-injector for URL: {}", authlib_url);
            }
        } else {
            tracing::warn!("Authlib injector not found at {:?}, game may fail to connect to custom skin server.", injector_path);
        }
    }

    // ========== Dynamic JVM Args Filtering ==========
    // For Java < 23, filter out unsupported parameters (Java 23+ only)
    if java_major_version < 23 {
        let original_count = jvm_args.len();
        jvm_args.retain(|arg| {
            // Filter out --sun-misc-unsafe-memory-access and related parameters
            if arg.starts_with("--sun-misc-unsafe-memory-access") {
                tracing::warn!(
                    "Filtering unsupported JVM arg for Java {}: {}",
                    java_major_version,
                    arg
                );
                return false;
            }
            true
        });

        if jvm_args.len() < original_count {
            tracing::info!(
                "Filtered {} JVM args not supported by Java {}",
                original_count - jvm_args.len(),
                java_major_version
            );
        }
    }

    // Apply custom max memory if configured, otherwise use global setting or recommended default
    let launcher_settings = crate::core::settings::get_launcher_settings().await;
    let configured_max_mem = instance_config
        .max_memory
        .or(launcher_settings.global_max_memory)
        .map(|m| m.max(512)) // At least 512MB
        .unwrap_or_else(get_recommended_max_memory);
    let user_extra_args = instance_config.jvm_args_extra.as_deref().unwrap_or(&[]);
    let max_mem = crate::core::jvm_tuner::resolve_effective_max_memory_mb(
        configured_max_mem,
        user_extra_args,
    );
    let min_mem = (max_mem / 4).clamp(512, 2048).min(max_mem);

    // Remove any existing -Xmx/-Xms flags and insert our custom ones at the front
    jvm_args.retain(|arg| !arg.starts_with("-Xmx") && !arg.starts_with("-Xms"));
    jvm_args.insert(0, format!("-Xmx{}M", max_mem));
    jvm_args.insert(0, format!("-Xms{}M", min_mem));

    tracing::debug!(
        "Memory allocation: -Xms{}M -Xmx{}M (system recommended: {}MB)",
        min_mem,
        max_mem,
        get_recommended_max_memory()
    );

    // ========== Smart JVM Tuning ==========
    // The strategy (see core::jvm_tuner) only depends on the resolved heap
    // size, the runtime-detected Java major version, the CPU core count and
    // the JVM vendor - all of which are already available here.
    let global_tuner_enabled = launcher_settings.enable_jvm_tuner;
    let tuner_enabled = instance_config
        .jvm_tuner_mode
        .resolves_to(global_tuner_enabled);

    let tuned_args = if tuner_enabled {
        let tuning_input = crate::core::jvm_tuner::TuningInput {
            max_memory_mb: max_mem,
            java_major: java_major_version,
            is_openj9,
            cpu_cores: std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(4),
        };
        let result = crate::core::jvm_tuner::generate_tuned_args(&tuning_input);
        tracing::debug!(
            "JVM tuner active: profile={:?}, generated {} flags",
            result.profile,
            result.args.len()
        );
        result.args
    } else {
        Vec::new()
    };

    // merge_args keeps the legacy ordering / dedup semantics while giving
    // user extras the highest precedence: a user -XX flag shadows every
    // engine flag with the same key so the JVM never sees conflicting flags.
    jvm_args = crate::core::jvm_tuner::merge_args(
        jvm_args,
        &tuned_args,
        user_extra_args,
    );

    // Parse game args
    let game_args = parse_game_arguments(&version_meta, &config)?;

    let redacted_jvm_args = crate::logger::redact::redact_cli_args(&jvm_args);
    let redacted_game_args = crate::logger::redact::redact_cli_args(&game_args);
    tracing::debug!("Full JVM args: {:?}", redacted_jvm_args);
    tracing::debug!("Game args: {:?}", redacted_game_args);

    // Get the main window for behavior control
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| DawnlandError::Unknown("Failed to get main window".to_string()))?;

    // Determine window behavior after game starts
    let window_behavior = instance_config.window_behavior.clone();
    let should_hide = window_behavior == "hide";
    let should_minimize = window_behavior == "minimize";

    // Spawn the process using the resolved Java executable
    tracing::info!(
        "Spawning Minecraft (java={}, java_major={}, mem=-Xms{}M/-Xmx{}M, main_class={}, game_dir={:?}, jvm_args={}, game_args={}, classpath={})",
        java_executable,
        java_major_version,
        min_mem,
        max_mem,
        main_class,
        game_dir,
        jvm_args.len(),
        game_args.len(),
        classpath.len()
    );

    let mut cmd = crate::core::utils::create_hidden_command(&java_executable);
    cmd.current_dir(&game_dir)
        .args(&jvm_args)
        .arg(&main_class)
        .args(&game_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            return Err(format!("Failed to start JVM: {e}").into());
        }
    };

    let pid = child.id().unwrap_or(0);
    tracing::info!("Minecraft process spawned with PID: {}", pid);

    #[cfg(windows)]
    let job_handle = if let Some(raw_handle) = child.raw_handle() {
        match create_instance_job_object(raw_handle as windows_sys::Win32::Foundation::HANDLE) {
            Ok(job) => {
                tracing::info!("Assigned Minecraft PID {} to Job Object via spawned handle", pid);
                Some(Arc::new(job))
            }
            Err(e) => {
                tracing::warn!("Failed to assign Job Object to PID {}: {}", pid, e);
                None
            }
        }
    } else {
        None
    };

    let intentionally_killed = Arc::new(AtomicBool::new(false));
    let intentionally_killed_for_waiter = intentionally_killed.clone();

    if let Some(state) = app.try_state::<RunningInstances>() {
        let mut map = state.0.lock().await;
        map.insert(
            version_id.clone(),
            InstanceProcessHandle {
                pid,
                game_dir: game_dir.clone(),
                intentionally_killed,
                #[cfg(windows)]
                job_handle,
            },
        );
    }
    drop(_launch_startup_guard);
    drop(_instance_guard);

    // Apply window behavior AFTER process is successfully spawned
    if should_hide {
        let _ = window.hide();
    } else if should_minimize {
        let _ = window.minimize();
    }

    // Record launch count and time
    if let Some(stats_db) = app.try_state::<crate::core::statistics::StatisticsDb>() {
        if let Err(e) = stats_db.record_launch(version_id.clone()).await {
            tracing::warn!("Failed to record instance launch statistics: {}", e);
        }
    }

    // Emit "running" state to frontend
    let _ = app.emit(
        "instance-state-changed",
        serde_json::json!({
            "versionId": version_id,
            "status": "running"
        }),
    );

    // Get stdout and stderr
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| DawnlandError::ProcessError("Failed to capture stdout".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| DawnlandError::ProcessError("Failed to capture stderr".to_string()))?;

    // Spawn tasks to read output and forward via micro-batched IPC to prevent WebView flooding
    #[derive(Clone, serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct GameLogPayload {
        version_id: String,
        #[serde(rename = "type")]
        stream_type: &'static str,
        line: String,
    }

    let (gl_tx, mut gl_rx) = tokio::sync::mpsc::channel::<GameLogPayload>(1024);
    let app_for_logs = app.clone();
    tokio::spawn(async move {
        let mut batch = Vec::with_capacity(64);
        while let Some(item) = gl_rx.recv().await {
            batch.push(item);
            while let Ok(next) = gl_rx.try_recv() {
                batch.push(next);
                if batch.len() >= 100 {
                    break;
                }
            }
            let hit_cap = batch.len() >= 100;
            if batch.len() == 1 {
                let _ = app_for_logs.emit("game-log", &batch[0]);
            } else {
                let _ = app_for_logs.emit("game-logs-batch", &batch);
            }
            batch.clear();
            // Only pace when the channel has been drained; keep draining immediately under heavy log bursts
            // so stdout/stderr reader tasks do not back up and stall the JVM.
            if !hit_cap {
                tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
            }
        }
    });

    let gl_tx_stdout = gl_tx.clone();
    let version_id_log1 = version_id.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            if gl_tx_stdout
                .send(GameLogPayload {
                    version_id: version_id_log1.clone(),
                    stream_type: "stdout",
                    line,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let gl_tx_stderr = gl_tx;
    let version_id_log2 = version_id.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            if gl_tx_stderr
                .send(GameLogPayload {
                    version_id: version_id_log2.clone(),
                    stream_type: "stderr",
                    line,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // Lifecycle Guardian: Async wait for process exit
    let app_handle_clone = app.clone();
    let version_id_clone = version_id.clone();
    let window_clone = window.clone();
    let game_dir_clone = game_dir.clone();
    let start_time = std::time::SystemTime::now();

    tokio::spawn(async move {
        let _launch_permit = launch_permit;
        // Wait for process to exit
        let (exit_code, wait_succeeded) = match child.wait().await {
            Ok(status) => {
                let code = status.code().unwrap_or(-1);
                tracing::info!("Game exited with code: {}", code);
                (code, true)
            }
            Err(e) => {
                tracing::error!("Failed to wait for game process: {}", e);
                (-1, false)
            }
        };

        if wait_succeeded {
            let elapsed = start_time.elapsed().unwrap_or_default().as_secs();
            if let Some(stats_db) = app_handle_clone.try_state::<crate::core::statistics::StatisticsDb>() {
                if let Err(e) = stats_db.add_playtime(version_id_clone.clone(), elapsed as i64).await {
                    tracing::warn!("Failed to add playtime statistics: {}", e);
                }
            }
        }

        // Only remove state and emit exit if this waiter still owns the current entry
        // (i.e. it has not been replaced by a newer launch of the same instance).
        let is_replaced = if let Some(state) = app_handle_clone.try_state::<RunningInstances>() {
            state
                .cleanup_exited_launch(&version_id_clone, &intentionally_killed_for_waiter)
                .await
        } else {
            false
        };

        if !is_replaced {
            // Restore window visibility when game exits
            let _ = window_clone.show();
            let _ = window_clone.unminimize();
            let _ = window_clone.set_focus();

            // Read the retained flag directly so map purges cannot turn a forced stop into a crash
            let was_intentionally_killed = intentionally_killed_for_waiter.load(Ordering::SeqCst);

            let mut crash_report_content: Option<String> = None;
            if wait_succeeded && !was_intentionally_killed {
                let (report_content, is_real_crash) =
                    crate::core::ai::get_latest_crash_report(&game_dir_clone, start_time).await;
                if exit_code != 0 || is_real_crash {
                    crash_report_content = report_content;
                }
            }

            let mut payload = serde_json::json!({
                "versionId": version_id_clone,
                "status": "exited",
                "exitCode": exit_code,
                "isOpenJ9": is_openj9,
                "intentionallyKilled": was_intentionally_killed
            });
            if wait_succeeded {
                payload["crashReport"] = match crash_report_content {
                    Some(report) => serde_json::Value::String(report),
                    None => serde_json::Value::Null,
                };
            }

            let _ = app_handle_clone.emit("instance-state-changed", payload);
        } else {
            tracing::info!(
                "Skipping exit cleanup for instance '{}' (replaced by a newer launch)",
                version_id_clone
            );
        }

        drop(_launch_permit);
        crate::core::cache::on_active_task_finished(app_handle_clone);
    });

    Ok(())
}

/// Find Java executable in PATH or common locations.
fn find_java() -> Option<String> {
    // First try java from PATH
    if which::which("java").is_ok() {
        return Some("java".to_string());
    }

    // On Windows, check common Java installation paths
    #[cfg(target_os = "windows")]
    {
        let program_files = std::env::var("ProgramFiles").ok();
        if let Some(pf) = program_files {
            // Check Java 17+ locations
            for ver in &["21", "17", "11"] {
                let java_exe = format!("{}\\Java\\jdk-{}\\bin\\java.exe", pf, ver);
                if std::path::Path::new(&java_exe).exists() {
                    return Some(java_exe);
                }
            }
        }
    }

    None
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct ServersDat {
    #[serde(default)]
    servers: Vec<ServerEntry>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct ServerEntry {
    name: String,
    ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hidden: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    #[serde(
        rename = "acceptTextures",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    accept_textures: Option<u8>,
}

/// Helper to safely inject a server into an uncompressed servers.dat NBT file
async fn inject_server_to_dat(
    path: &std::path::Path,
    server_name: &str,
    ip: &str,
    port: u16,
) -> Result<(), String> {
    let path_buf = path.to_path_buf();
    let server_name = server_name.to_string();
    let ip = ip.to_string();

    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut dat = ServersDat {
            servers: Vec::new(),
        };

        if path_buf.exists() {
            if let Ok(bytes) = std::fs::read(&path_buf) {
                if let Ok(parsed) = fastnbt::from_bytes::<ServersDat>(&bytes) {
                    dat = parsed;
                }
            }
        }

        let address_str = if port == 25565 {
            ip
        } else {
            format!("{}:{}", ip, port)
        };

        // Prevent duplicates
        if !dat.servers.iter().any(|s| s.ip == address_str) {
            dat.servers.push(ServerEntry {
                name: server_name,
                ip: address_str,
                hidden: Some(0),
                icon: None,
                accept_textures: None,
            });

            let new_bytes = fastnbt::to_bytes(&dat).map_err(|e| e.to_string())?;
            if let Some(parent) = path_buf.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path_buf, new_bytes).map_err(|e| e.to_string())?;
        }

        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

// ============ Global Game Settings ============

pub async fn apply_global_game_settings(instance_dir: &std::path::Path) {
    let settings = crate::core::settings::get_launcher_settings_sync();
    if !settings.enable_global_game_settings {
        return;
    }

    let global_options_path = get_minecraft_base().join("global_options.txt");
    if tokio::fs::metadata(&global_options_path).await.is_err() {
        return;
    }

    let instance_options_path = instance_dir.join("options.txt");
    if tokio::fs::metadata(&instance_options_path).await.is_err() {
        match tokio::fs::copy(&global_options_path, &instance_options_path).await {
            Ok(_) => tracing::info!("Copied global options.txt to {:?}", instance_dir),
            Err(e) => tracing::error!("Failed to copy global options.txt to {:?}: {}", instance_dir, e),
        }
        return;
    }

    let global_content = match tokio::fs::read_to_string(&global_options_path).await {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("Failed to read global options.txt: {}", e);
            return;
        }
    };

    let mut global_map = std::collections::HashMap::new();
    for line in global_content.lines() {
        if let Some((k, v)) = line.split_once(':') {
            global_map.insert(k.to_string(), v.to_string());
        }
    }

    let instance_content = match tokio::fs::read_to_string(&instance_options_path).await {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("Failed to read instance options.txt: {}", e);
            return;
        }
    };

    let mut new_lines = Vec::new();
    for line in instance_content.lines() {
        if let Some((k, _)) = line.split_once(':') {
            if let Some(global_v) = global_map.remove(k) {
                new_lines.push(format!("{}:{}", k, global_v));
                continue;
            }
        }
        new_lines.push(line.to_string());
    }

    // Append remaining global settings in their original order
    for line in global_content.lines() {
        if let Some((k, _)) = line.split_once(':') {
            if global_map.contains_key(k) {
                new_lines.push(line.to_string());
            }
        }
    }

    let new_content = new_lines.join("\n") + "\n";
    match tokio::fs::write(&instance_options_path, new_content).await {
        Ok(_) => tracing::info!("Merged global options.txt into {:?}", instance_dir),
        Err(e) => tracing::error!("Failed to merge global options.txt into {:?}: {}", instance_dir, e),
    }
}

#[tauri::command]
pub async fn get_global_game_settings() -> Result<String, crate::error::AppError> {
    let global_options_path = get_minecraft_base().join("global_options.txt");
    if !global_options_path.exists() {
        return Ok(String::new());
    }

    tokio::fs::read_to_string(&global_options_path)
        .await
        .map_err(|e| crate::error::AppError::from(format!("Failed to read global game settings: {}", e)))
}

#[tauri::command]
pub async fn save_global_game_settings(content: String) -> Result<(), crate::error::AppError> {
    let global_options_path = get_minecraft_base().join("global_options.txt");
    
    if let Some(parent) = global_options_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| crate::error::AppError::from(format!("Failed to create directory for global settings: {}", e)))?;
    }

    tokio::fs::write(&global_options_path, content)
        .await
        .map_err(|e| crate::error::AppError::from(format!("Failed to save global game settings: {}", e)))
}

#[tauri::command]
pub async fn set_instance_options_as_global(version_id: String) -> Result<(), crate::error::AppError> {
    if !validate_instance_id_for_launcher(&version_id).await {
        return Err(crate::error::DawnlandError::Unknown("Invalid version ID".to_string()).into());
    }
    let instance_dir = get_minecraft_base().join("versions").join(&version_id);
    let options_path = instance_dir.join("options.txt");

    if !options_path.exists() {
        return Err(crate::error::AppError::from(format!("options.txt not found in instance: {}", version_id)));
    }

    let content = tokio::fs::read_to_string(&options_path)
        .await
        .map_err(|e| crate::error::AppError::from(format!("Failed to read instance options.txt: {}", e)))?;

    save_global_game_settings(content).await?;

    let mut settings = crate::core::settings::get_launcher_settings_sync();
    if !settings.enable_global_game_settings {
        settings.enable_global_game_settings = true;
        crate::core::settings::save_launcher_settings(settings)
            .await
            .map_err(|e| crate::error::AppError::from(format!("Failed to update launcher settings: {}", e)))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_os_name() {
        assert_eq!(normalize_os_name("macos"), "osx");
        assert_eq!(normalize_os_name("windows"), "windows");
        assert_eq!(normalize_os_name("linux"), "linux");
        assert_eq!(normalize_os_name("freebsd"), "freebsd");
        assert_eq!(normalize_os_name("unknown"), "unknown");
    }

    #[test]
    fn test_normalize_arch() {
        assert_eq!(normalize_arch("x86_64"), "x64");
        assert_eq!(normalize_arch("aarch64"), "arm64");
        assert_eq!(normalize_arch("x86"), "x86");
        assert_eq!(normalize_arch("unknown"), "unknown");
    }

    #[test]
    fn test_matches_os_condition() {
        // Test with exact match
        let current_os = normalize_os_name(std::env::consts::OS);
        assert!(matches_os_condition(Some(&current_os), None));

        // Test with wrong match
        let wrong_os = if current_os == "windows" {
            "osx"
        } else {
            "windows"
        };
        assert!(!matches_os_condition(Some(wrong_os), None));

        // Test with no condition
        assert!(matches_os_condition(None, None));
    }

    #[test]
    fn test_instance_config_default_and_deserialization_resolution() {
        let default_cfg = InstanceConfig::default();
        assert_eq!(default_cfg.window_width, DEFAULT_WINDOW_WIDTH);
        assert_eq!(default_cfg.window_height, DEFAULT_WINDOW_HEIGHT);
        assert_eq!(default_cfg.window_behavior, "keep");

        let negative_cfg: InstanceConfig = serde_json::from_str(
            r#"{"windowWidth": -800, "windowHeight": 0}"#,
        )
        .expect("should deserialize negative/zero dimensions using fallback");
        assert_eq!(negative_cfg.window_width, DEFAULT_WINDOW_WIDTH);
        assert_eq!(negative_cfg.window_height, DEFAULT_WINDOW_HEIGHT);

        let oversized_cfg: InstanceConfig = serde_json::from_str(
            r#"{"windowWidth": 9999999999999, "windowHeight": 1080}"#,
        )
        .expect("should clamp oversized dimensions");
        assert_eq!(oversized_cfg.window_width, u32::MAX);
        assert_eq!(oversized_cfg.window_height, 1080);
    }

    #[test]
    fn test_instance_config_cleans_legacy_status_fields_on_deserialization() {
        let json = r#"{
            "mcVersion": "26.1.2",
            "loaderType": "NeoForge",
            "modpackVersion": "0.13.0-beta",
            "modpackType": "CurseForge",
            "modpackProjectId": "1148445",
            "isInstalling": false,
            "isUpdating": true
        }"#;

        let cfg: InstanceConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.status, InstanceStatus::Updating);
        assert!(!cfg.extra.contains_key("isUpdating"));
        assert!(!cfg.extra.contains_key("isInstalling"));

        let serialized = serde_json::to_string_pretty(&cfg).unwrap();
        assert!(serialized.contains("\"status\": \"updating\""));
        assert!(!serialized.contains("isUpdating"));
        assert!(!serialized.contains("isInstalling"));
    }

    #[test]
    fn test_instance_config_migrates_cancelling_update_legacy_fields() {
        let json = r#"{
            "isUpdating": true,
            "isCancelling": true
        }"#;

        let cfg: InstanceConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.status, InstanceStatus::CancellingUpdate);
        assert!(!cfg.extra.contains_key("isUpdating"));
        assert!(!cfg.extra.contains_key("isCancelling"));
    }

    #[test]
    fn test_instance_config_migrates_cancelling_install_legacy_fields() {
        let json = r#"{
            "isInstalling": true,
            "isCancelling": true
        }"#;

        let cfg: InstanceConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.status, InstanceStatus::CancellingInstall);
        assert!(!cfg.extra.contains_key("isInstalling"));
        assert!(!cfg.extra.contains_key("isCancelling"));
    }

    #[test]
    fn test_instance_config_preserves_unrelated_extra_fields() {
        let json = r#"{
            "status": "ready",
            "isUpdating": false,
            "customPluginKey": "plugin_value"
        }"#;

        let cfg: InstanceConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.status, InstanceStatus::Ready);
        assert!(!cfg.extra.contains_key("isUpdating"));
        assert_eq!(
            cfg.extra.get("customPluginKey").and_then(|v| v.as_str()),
            Some("plugin_value")
        );
    }

    #[test]
    fn test_instance_config_deserializes_legacy_idle_as_ready() {
        let json = r#"{
            "status": "idle"
        }"#;

        let cfg: InstanceConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.status, InstanceStatus::Ready);
    }

    #[test]
    fn test_has_legacy_status_in_json_detects_legacy_idle() {
        let json_with_idle = r#"{ "status": "idle" }"#;
        assert!(InstanceConfig::has_legacy_status_in_json(json_with_idle));

        let json_with_ready = r#"{ "status": "ready" }"#;
        assert!(!InstanceConfig::has_legacy_status_in_json(json_with_ready));

        // Substring "idle" in unrelated field must not trigger
        let json_with_unrelated_idle = r#"{ "status": "ready", "name": "my-idle-server" }"#;
        assert!(!InstanceConfig::has_legacy_status_in_json(json_with_unrelated_idle));
    }

    #[tokio::test]
    async fn test_write_instance_config_atomic() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let inst_dir = temp.path().join("atomic_test");
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let config_path = inst_dir.join("dlml.json");
        let mut config = InstanceConfig::default();
        config.set_status(InstanceStatus::Ready);
        write_instance_config_atomic(&config_path, &config).await.expect("atomic write");

        assert!(config_path.exists());
        let content = tokio::fs::read_to_string(&config_path).await.unwrap();
        let loaded: InstanceConfig = serde_json::from_str(&content).unwrap();
        assert_eq!(loaded.status, InstanceStatus::Ready);
    }

    #[tokio::test]
    async fn test_update_instance_config_preserves_config_on_unknown_status() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let inst_dir = temp.path().join("unknown_status_test");
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let raw_json = r#"{
            "status": "someWeirdState",
            "javaPath": "C:\\custom\\java.exe",
            "maxMemory": 8192
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), raw_json).await.unwrap();

        // Mutating a field under update_instance_config must succeed, preserving existing fields
        let updated = update_instance_config(&inst_dir, |cfg| {
            cfg.window_width = 1280;
        })
        .await
        .expect("update config should succeed");

        assert_eq!(updated.status, InstanceStatus::Ready);
        assert_eq!(updated.java_path.as_deref(), Some("C:\\custom\\java.exe"));
        assert_eq!(updated.max_memory, Some(8192));
        assert_eq!(updated.window_width, 1280);
    }

    #[tokio::test]
    async fn test_update_instance_config_fails_and_does_not_overwrite_corrupt_json() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let inst_dir = temp.path().join("corrupt_json_test");
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let corrupt_json = "{ corrupt json without closing brace";
        tokio::fs::write(inst_dir.join("dlml.json"), corrupt_json).await.unwrap();

        let result = update_instance_config(&inst_dir, |cfg| {
            cfg.window_width = 1280;
        })
        .await;

        assert!(result.is_err());

        // Verify the corrupt file was NOT overwritten with default values
        let content_on_disk = tokio::fs::read_to_string(inst_dir.join("dlml.json")).await.unwrap();
        assert_eq!(content_on_disk, corrupt_json);
    }

    #[test]
    fn test_instance_config_enable_prelaunch_check_default_and_roundtrip() {
        assert!(InstanceConfig::default().enable_prelaunch_check);

        let omitted: InstanceConfig = serde_json::from_str("{}").unwrap();
        assert!(omitted.enable_prelaunch_check);

        let disabled: InstanceConfig =
            serde_json::from_str(r#"{"enablePrelaunchCheck": false}"#).unwrap();
        assert!(!disabled.enable_prelaunch_check);

        let serialized = serde_json::to_string(&disabled).unwrap();
        assert!(serialized.contains("\"enablePrelaunchCheck\":false"));
    }

    #[tokio::test]
    async fn test_set_and_save_instance_prelaunch_check_at_preserves_other_fields() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let inst_dir = temp.path().join("modded_instance");
        tokio::fs::create_dir_all(&inst_dir).await.expect("create dir");

        let initial_json = r#"{
            "javaPath": "C:\\Java\\bin\\java.exe",
            "maxMemory": 6144,
            "showGameLog": true,
            "status": "ready"
        }"#;
        tokio::fs::write(inst_dir.join("dlml.json"), initial_json)
            .await
            .unwrap();

        let initial_cfg = get_instance_config_at(&inst_dir).await.unwrap();
        assert!(initial_cfg.enable_prelaunch_check);

        // Toggle off atomically via set_instance_prelaunch_check_at
        set_instance_prelaunch_check_at(&inst_dir, false)
            .await
            .unwrap();
        let after_disable = get_instance_config_at(&inst_dir).await.unwrap();
        assert!(!after_disable.enable_prelaunch_check);
        assert_eq!(
            after_disable.java_path.as_deref(),
            Some("C:\\Java\\bin\\java.exe")
        );
        assert_eq!(after_disable.max_memory, Some(6144));
        assert!(after_disable.show_game_log);

        // Re-enable via save_instance_config_at
        let mut updated_payload = after_disable.clone();
        updated_payload.enable_prelaunch_check = true;
        save_instance_config_at(&inst_dir, updated_payload)
            .await
            .unwrap();
        let after_enable = get_instance_config_at(&inst_dir).await.unwrap();
        assert!(after_enable.enable_prelaunch_check);

        // Missing instance directory should return an error without creating stray folders
        let missing_dir = temp.path().join("nonexistent");
        assert!(set_instance_prelaunch_check_at(&missing_dir, false)
            .await
            .is_err());
        assert!(!missing_dir.exists());
    }

    #[test]
    fn test_parse_game_arguments_replaces_existing_width_height() {
        let version_meta: VersionMeta = serde_json::from_str(
            r#"{
                "id": "1.20.1",
                "minecraftArguments": "--username ${auth_player_name} --width 854 --height 480"
            }"#,
        )
        .unwrap();
        let launch_cfg = LaunchConfig {
            version_id: "1.20.1".to_string(),
            account: Account {
                id: "12345678-1234-1234-1234-1234567890ab".to_string(),
                username: "Player".to_string(),
                account_type: crate::auth::AccountType::Offline,
                access_token: None,
                refresh_token: None,
                textures: None,
                client_token: None,
                authlib_email: None,
                authlib_url: None,
                authlib_server_name: None,
                expires_at: None,
                ms_auth_flow: None,
                authlib_profile_bound: None,
            },
            game_directory: PathBuf::from("."),
            assets_directory: PathBuf::from("."),
            natives_directory: PathBuf::from("."),
            classpath: Vec::new(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            jvm_args: Vec::new(),
            game_args: Vec::new(),
            server_ip: None,
            server_port: None,
            window_width: 1920,
            window_height: 1080,
        };

        let args = parse_game_arguments(&version_meta, &launch_cfg).unwrap();
        let width_positions: Vec<_> = args
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--width")
            .map(|(i, _)| i)
            .collect();
        let height_positions: Vec<_> = args
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--height")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(width_positions.len(), 1);
        assert_eq!(height_positions.len(), 1);
        assert_eq!(args[width_positions[0] + 1], "1920");
        assert_eq!(args[height_positions[0] + 1], "1080");
    }

    #[test]
    fn test_matches_companion_criteria() {
        let game_dir = Path::new("C:/mc/versions/CursedWalking");
        let target_pid = 1234;
        let self_pid = 9999;

        let target_with_direct = CompanionTarget {
            target_pid,
            game_dir,
            self_pid,
            allow_direct_child: true,
        };
        let target_no_direct = CompanionTarget {
            target_pid,
            game_dir,
            self_pid,
            allow_direct_child: false,
        };

        // 1. Direct child process in OS process tree (only when allow_direct_child is true)
        let direct_child_cmd = ["java.exe".to_string()];
        let direct_child = CompanionCandidate {
            pid: 5555,
            parent_os_pid: Some(target_pid),
            cmd: &direct_child_cmd,
            cwd: None,
        };
        assert!(matches_companion_criteria(&direct_child, &target_with_direct));
        assert!(!matches_companion_criteria(&direct_child, &target_no_direct));

        // 2. Separate process with -parentPID flag matching target PID
        let parent_pid_cmd = [
            "java.exe".to_string(),
            "-jar".to_string(),
            "local/crash_assistant/app.jar".to_string(),
            "-parentPID".to_string(),
            "1234".to_string(),
        ];
        assert!(matches_companion_criteria(
            &CompanionCandidate {
                pid: 5556,
                parent_os_pid: Some(1),
                cmd: &parent_pid_cmd,
                cwd: None,
            },
            &target_no_direct,
        ));

        // 3. Process with -parentPID=1234
        let parent_pid_eq_cmd = [
            "java.exe".to_string(),
            "-parentPID=1234".to_string(),
        ];
        assert!(matches_companion_criteria(
            &CompanionCandidate {
                pid: 5557,
                parent_os_pid: None,
                cmd: &parent_pid_eq_cmd,
                cwd: None,
            },
            &target_no_direct,
        ));

        // 4. Crash Assistant located inside instance game_dir (without conflicting -parentPID)
        let in_game_dir_cmd = [
            "javaw.exe".to_string(),
            "-jar".to_string(),
            "C:/mc/versions/CursedWalking/local/crash_assistant/app.jar".to_string(),
        ];
        assert!(matches_companion_criteria(
            &CompanionCandidate {
                pid: 5558,
                parent_os_pid: None,
                cmd: &in_game_dir_cmd,
                cwd: None,
            },
            &target_no_direct,
        ));

        // 5. Prefix-sharing PID (-parentPID=12345 or -parentPID 12345) must NOT match 1234
        let prefix_eq_cmd = [
            "java.exe".to_string(),
            "-jar".to_string(),
            "local/crash_assistant/app.jar".to_string(),
            "-parentPID=12345".to_string(),
        ];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: 5559,
                parent_os_pid: None,
                cmd: &prefix_eq_cmd,
                cwd: None,
            },
            &target_no_direct,
        ));
        let prefix_split_cmd = [
            "java.exe".to_string(),
            "-jar".to_string(),
            "local/crash_assistant/app.jar".to_string(),
            "-parentPID".to_string(),
            "12345".to_string(),
        ];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: 5560,
                parent_os_pid: None,
                cmd: &prefix_split_cmd,
                cwd: None,
            },
            &target_no_direct,
        ));

        // 6. Another instance's Crash Assistant with a different -parentPID must NOT match even in same game_dir
        let other_instance_pid_cmd = [
            "java.exe".to_string(),
            "-jar".to_string(),
            "C:/mc/versions/CursedWalking/local/crash_assistant/app.jar".to_string(),
            "-parentPID".to_string(),
            "8888".to_string(),
        ];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: 5561,
                parent_os_pid: None,
                cmd: &other_instance_pid_cmd,
                cwd: Some(Path::new("C:/mc/versions/CursedWalking/local/crash_assistant")),
            },
            &target_no_direct,
        ));

        // 7. Prefix-sharing game_dir (CursedWalking2 vs CursedWalking) must NOT match via args or cwd
        let prefix_dir_cmd = [
            "javaw.exe".to_string(),
            "-jar".to_string(),
            "C:/mc/versions/CursedWalking2/local/crash_assistant/app.jar".to_string(),
        ];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: 5562,
                parent_os_pid: None,
                cmd: &prefix_dir_cmd,
                cwd: Some(Path::new("C:/mc/versions/CursedWalking2/local/crash_assistant")),
            },
            &target_no_direct,
        ));

        // 8. Unrelated process should NOT match
        let unrelated_cmd = ["chrome.exe".to_string(), "--type=renderer".to_string()];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: 7777,
                parent_os_pid: Some(8888),
                cmd: &unrelated_cmd,
                cwd: Some(Path::new("C:/Program Files/Google/Chrome")),
            },
            &target_with_direct,
        ));

        // 9. Self PID or target PID should never be considered a companion
        let launcher_cmd = ["launcher.exe".to_string()];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: self_pid,
                parent_os_pid: None,
                cmd: &launcher_cmd,
                cwd: None,
            },
            &target_with_direct,
        ));
        let target_cmd = ["java.exe".to_string()];
        assert!(!matches_companion_criteria(
            &CompanionCandidate {
                pid: target_pid,
                parent_os_pid: None,
                cmd: &target_cmd,
                cwd: None,
            },
            &target_with_direct,
        ));
    }

    #[tokio::test]
    async fn test_cleanup_exited_launch_preserves_replacement_and_retains_kill_flag() {
        let running = RunningInstances(Arc::new(Mutex::new(HashMap::new())));
        let flag1 = Arc::new(AtomicBool::new(false));
        let flag2 = Arc::new(AtomicBool::new(false));

        {
            let mut map = running.0.lock().await;
            map.insert(
                "inst-a".to_string(),
                InstanceProcessHandle {
                    pid: 1001,
                    game_dir: PathBuf::from("C:/mc/versions/inst-a"),
                    intentionally_killed: flag1.clone(),
                    #[cfg(windows)]
                    job_handle: None,
                },
            );
        }

        // Simulate forced stop flipping flag1, followed by stale map purge before waiter runs
        flag1.store(true, Ordering::SeqCst);
        {
            let mut map = running.0.lock().await;
            map.remove("inst-a");
        }
        assert!(!running.cleanup_exited_launch("inst-a", &flag1).await);
        assert!(flag1.load(Ordering::SeqCst));

        // Simulate launch 1 replaced by launch 2 before launch 1's waiter cleans up
        {
            let mut map = running.0.lock().await;
            map.insert(
                "inst-a".to_string(),
                InstanceProcessHandle {
                    pid: 2002,
                    game_dir: PathBuf::from("C:/mc/versions/inst-a"),
                    intentionally_killed: flag2.clone(),
                    #[cfg(windows)]
                    job_handle: None,
                },
            );
        }
        assert!(running.cleanup_exited_launch("inst-a", &flag1).await);
        {
            let map = running.0.lock().await;
            assert_eq!(map.get("inst-a").map(|h| h.pid), Some(2002));
        }

        // Launch 2's own waiter removes it cleanly
        assert!(!running.cleanup_exited_launch("inst-a", &flag2).await);
        assert!(running.0.lock().await.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn test_job_object_close_does_not_kill_but_explicit_terminate_does() {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;

        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "set /p _="])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x08000000);

        let mut child = cmd.spawn().expect("should spawn dummy cmd process");
        let _stdin = child.stdin.take();

        // Assign job using the spawned process handle and drop the job handle
        let job = create_instance_job_object(
            child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE
        )
        .expect("should assign process to job object");
        drop(job);

        // Dropping the job handle must NOT terminate the running process
        assert!(
            child.try_wait().expect("try_wait failed").is_none(),
            "closing SafeJobHandle must not terminate processes in the job"
        );

        // Assign to a new job and explicitly terminate it via TerminateJobObject
        let job2 = create_instance_job_object(
            child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE
        )
        .expect("should assign process to second job object");
        terminate_instance_job_object(&job2).expect("TerminateJobObject should succeed");

        let status = child.wait().expect("wait after TerminateJobObject should succeed");
        assert_eq!(status.code(), Some(0));
    }

    #[tokio::test]
    async fn test_rollback_precreated_instance_status() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");

        // Case 1: Fresh install created a brand new directory -> removed completely.
        let fresh_dir = temp.path().join("fresh_inst");
        tokio::fs::create_dir_all(&fresh_dir).await.unwrap();
        let fresh_cfg = InstanceConfig {
            status: InstanceStatus::Installing,
            ..Default::default()
        };
        write_instance_config_atomic(&fresh_dir.join("dlml.json"), &fresh_cfg)
            .await
            .unwrap();
        rollback_precreated_instance_status(&fresh_dir, false, false, false, None).await;
        assert!(!fresh_dir.exists());

        // Case 2: Update on an existing instance -> preserves directory and resets status to Ready.
        let existing_dir = temp.path().join("existing_inst");
        tokio::fs::create_dir_all(&existing_dir).await.unwrap();
        let updating_cfg = InstanceConfig {
            status: InstanceStatus::Updating,
            ..Default::default()
        };
        write_instance_config_atomic(&existing_dir.join("dlml.json"), &updating_cfg)
            .await
            .unwrap();
        rollback_precreated_instance_status(
            &existing_dir,
            true,
            true,
            true,
            Some(InstanceStatus::Ready),
        )
        .await;
        assert!(existing_dir.exists());
        let loaded = get_instance_config_at(&existing_dir).await.unwrap();
        assert_eq!(loaded.status, InstanceStatus::Ready);

        // Case 3: Retry on an InstallFailed instance -> preserves directory and restores InstallFailed.
        let failed_dir = temp.path().join("failed_retry_inst");
        tokio::fs::create_dir_all(&failed_dir).await.unwrap();
        let retrying_cfg = InstanceConfig {
            status: InstanceStatus::Installing,
            ..Default::default()
        };
        write_instance_config_atomic(&failed_dir.join("dlml.json"), &retrying_cfg)
            .await
            .unwrap();
        rollback_precreated_instance_status(
            &failed_dir,
            true,
            true,
            false,
            Some(InstanceStatus::InstallFailed),
        )
        .await;
        assert!(failed_dir.exists());
        let loaded_failed = get_instance_config_at(&failed_dir).await.unwrap();
        assert_eq!(loaded_failed.status, InstanceStatus::InstallFailed);
    }

    #[tokio::test]
    async fn test_prepare_fresh_install_dir_respects_external_and_replaces_failed() {
        use tempfile::tempdir;

        let _cache_guard = crate::core::cache::CACHE_TEST_MUTEX.lock().await;
        let temp = tempdir().expect("tempdir");

        // 1. External-launcher directory (no dlml.json) must NEVER be overwritten or deleted
        let external_dir = temp.path().join("external_inst");
        tokio::fs::create_dir_all(&external_dir).await.unwrap();
        tokio::fs::write(external_dir.join("external_inst.json"), r#"{"id":"external_inst"}"#)
            .await
            .unwrap();
        let res = prepare_fresh_install_dir(&external_dir, "external_inst", false).await;
        assert!(res.is_err());
        assert!(external_dir.join("external_inst.json").exists());
        assert!(!external_dir.join("dlml.json").exists());

        // 2. Ready Dawnland instance must be rejected
        let ready_dir = temp.path().join("ready_inst");
        tokio::fs::create_dir_all(&ready_dir).await.unwrap();
        write_instance_config_atomic(
            &ready_dir.join("dlml.json"),
            &InstanceConfig {
                status: InstanceStatus::Ready,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(prepare_fresh_install_dir(&ready_dir, "ready_inst", false)
            .await
            .is_err());

        // 3. InstallFailed Dawnland directory is safely replaced and marked Installing
        let failed_dir = temp.path().join("failed_inst");
        tokio::fs::create_dir_all(&failed_dir).await.unwrap();
        tokio::fs::write(failed_dir.join("leftover.txt"), b"partial")
            .await
            .unwrap();
        write_instance_config_atomic(
            &failed_dir.join("dlml.json"),
            &InstanceConfig {
                status: InstanceStatus::InstallFailed,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (dir_existed, config_existed, prev) =
            prepare_fresh_install_dir(&failed_dir, "failed_inst", false)
                .await
                .expect("should replace InstallFailed dir");
        assert!(!dir_existed);
        assert!(!config_existed);
        assert_eq!(prev, None);
        assert!(!failed_dir.join("leftover.txt").exists());
        assert_eq!(
            read_instance_status_if_present(&failed_dir).await,
            Some(InstanceStatus::Installing)
        );
    }

    #[tokio::test]
    async fn test_prepare_fresh_install_dir_serializes_concurrent_absent_calls() {
        use tempfile::tempdir;

        let _cache_guard = crate::core::cache::CACHE_TEST_MUTEX.lock().await;
        let temp = tempdir().expect("tempdir");
        let target_dir = temp.path().join("concurrent_absent_inst");
        assert!(!target_dir.exists());

        let (res1, res2) = tokio::join!(
            prepare_fresh_install_dir(&target_dir, "concurrent_absent_inst", false),
            prepare_fresh_install_dir(&target_dir, "concurrent_absent_inst", false),
        );

        let successes = [&res1, &res2].iter().filter(|r| r.is_ok()).count();
        let failures: Vec<_> = [&res1, &res2]
            .into_iter()
            .filter_map(|r| r.as_ref().err())
            .collect();

        assert_eq!(successes, 1, "exactly one concurrent call may succeed");
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("already exists"), "unexpected err: {}", failures[0]);
        assert_eq!(
            read_instance_status_if_present(&target_dir).await,
            Some(InstanceStatus::Installing)
        );
    }

    #[tokio::test]
    async fn test_prepare_fresh_install_dir_rolls_back_replacement_on_config_write_failure() {
        use tempfile::tempdir;

        let _cache_guard = crate::core::cache::CACHE_TEST_MUTEX.lock().await;
        let temp = tempdir().expect("tempdir");

        // 1. Replacing an InstallFailed directory must remove the incomplete replacement dir on error
        let failed_dir = temp.path().join("failed_rollback_inst");
        tokio::fs::create_dir_all(&failed_dir).await.unwrap();
        tokio::fs::write(failed_dir.join("leftover.txt"), b"partial")
            .await
            .unwrap();
        write_instance_config_atomic(
            &failed_dir.join("dlml.json"),
            &InstanceConfig {
                status: InstanceStatus::InstallFailed,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let err = prepare_fresh_install_dir_with_setup(
            &failed_dir,
            "failed_rollback_inst",
            false,
            || async { Err("simulated dlml.json write failure".to_string()) },
        )
        .await
        .expect_err("config setup failure should propagate");
        assert!(
            err.contains("simulated dlml.json write failure"),
            "unexpected error: {}",
            err
        );
        assert!(
            !failed_dir.exists(),
            "incomplete replacement directory without dlml.json must be removed"
        );

        // Subsequent fresh install must succeed rather than failing with "already exists"
        prepare_fresh_install_dir(&failed_dir, "failed_rollback_inst", false)
            .await
            .expect("subsequent fresh install should succeed");
        assert_eq!(
            read_instance_status_if_present(&failed_dir).await,
            Some(InstanceStatus::Installing)
        );

        // 2. Previously absent directory must also be removed if config setup fails
        let absent_dir = temp.path().join("absent_rollback_inst");
        let err = prepare_fresh_install_dir_with_setup(
            &absent_dir,
            "absent_rollback_inst",
            false,
            || async { Err("simulated write failure".to_string()) },
        )
        .await
        .expect_err("absent config setup failure should propagate");
        assert!(
            err.contains("simulated write failure"),
            "unexpected error: {}",
            err
        );
        assert!(
            !absent_dir.exists(),
            "newly created empty directory must be removed on setup failure"
        );
    }

    #[tokio::test]
    async fn test_ensure_updating_rejects_install_failed_and_preserves_status() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");

        // 1. InstallFailed -> rejected and status preserved
        let failed_dir = temp.path().join("failed_inst");
        tokio::fs::create_dir_all(&failed_dir).await.unwrap();
        write_instance_config_atomic(
            &failed_dir.join("dlml.json"),
            &InstanceConfig {
                status: InstanceStatus::InstallFailed,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let err = InstanceConfig::ensure_updating(&failed_dir)
            .await
            .expect_err("InstallFailed must reject ensure_updating");
        assert!(err.contains("installation failed"), "unexpected error: {}", err);
        assert_eq!(
            read_instance_status_if_present(&failed_dir).await,
            Some(InstanceStatus::InstallFailed)
        );

        // 2. Installing, CancellingInstall, CancellingUpdate, Running -> rejected and unchanged
        for blocked_status in [
            InstanceStatus::Installing,
            InstanceStatus::CancellingInstall,
            InstanceStatus::CancellingUpdate,
            InstanceStatus::Running,
        ] {
            let dir = temp.path().join(format!("blocked_{:?}", blocked_status));
            tokio::fs::create_dir_all(&dir).await.unwrap();
            write_instance_config_atomic(
                &dir.join("dlml.json"),
                &InstanceConfig {
                    status: blocked_status,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(
                InstanceConfig::ensure_updating(&dir).await.is_err(),
                "{:?} must reject ensure_updating",
                blocked_status
            );
            assert_eq!(
                read_instance_status_if_present(&dir).await,
                Some(blocked_status)
            );
        }

        // 3. Ready -> transitions to Updating; Updating -> idempotent Ok(())
        let ready_dir = temp.path().join("ready_inst");
        tokio::fs::create_dir_all(&ready_dir).await.unwrap();
        write_instance_config_atomic(
            &ready_dir.join("dlml.json"),
            &InstanceConfig {
                status: InstanceStatus::Ready,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        InstanceConfig::ensure_updating(&ready_dir)
            .await
            .expect("Ready should transition to Updating");
        assert_eq!(
            read_instance_status_if_present(&ready_dir).await,
            Some(InstanceStatus::Updating)
        );
        InstanceConfig::ensure_updating(&ready_dir)
            .await
            .expect("Updating should be idempotent");
        assert_eq!(
            read_instance_status_if_present(&ready_dir).await,
            Some(InstanceStatus::Updating)
        );

        // 4. External-launcher directory (no dlml.json) -> transitions to Updating
        let external_dir = temp.path().join("external_inst");
        tokio::fs::create_dir_all(&external_dir).await.unwrap();
        InstanceConfig::ensure_updating(&external_dir)
            .await
            .expect("external instance without dlml.json should allow update");
        assert_eq!(
            read_instance_status_if_present(&external_dir).await,
            Some(InstanceStatus::Updating)
        );
    }

    #[tokio::test]
    async fn test_install_failed_persists_backward_compatible_dlml_json() {
        use tempfile::tempdir;

        let temp = tempdir().expect("tempdir");
        let dir = temp.path().join("compat_failed_inst");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let config_path = dir.join(CONFIG_FILENAME);

        // 1. Write InstallFailed config; raw JSON must use backward-compatible Installing + hidden + marker
        write_instance_config_atomic(
            &config_path,
            &InstanceConfig {
                status: InstanceStatus::InstallFailed,
                hidden: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let raw_content = tokio::fs::read_to_string(&config_path).await.unwrap();
        let raw_json: serde_json::Value = serde_json::from_str(&raw_content).unwrap();
        assert_eq!(raw_json["status"], serde_json::json!("installing"));
        assert_eq!(raw_json["hidden"], serde_json::json!(true));
        assert_eq!(raw_json["installFailed"], serde_json::json!(true));
        assert_eq!(
            raw_json["installFailedHiddenCompat"],
            serde_json::json!(true)
        );

        // 2. Deserializes back to InstallFailed with hidden=false and without leaving marker keys in extra
        let parsed: InstanceConfig = serde_json::from_str(&raw_content).unwrap();
        assert_eq!(parsed.effective_status(), InstanceStatus::InstallFailed);
        assert!(!parsed.hidden);
        assert!(!parsed.extra.contains_key("installFailed"));
        assert!(!parsed.extra.contains_key("installFailedHiddenCompat"));

        // 2b. Dependency InstallFailed (hidden=true) omits installFailedHiddenCompat and preserves hidden=true
        let dep_dir = temp.path().join("compat_failed_dep");
        tokio::fs::create_dir_all(&dep_dir).await.unwrap();
        let dep_config_path = dep_dir.join(CONFIG_FILENAME);
        write_instance_config_atomic(
            &dep_config_path,
            &InstanceConfig {
                status: InstanceStatus::InstallFailed,
                hidden: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let dep_raw_content = tokio::fs::read_to_string(&dep_config_path).await.unwrap();
        let dep_raw_json: serde_json::Value = serde_json::from_str(&dep_raw_content).unwrap();
        assert_eq!(dep_raw_json["status"], serde_json::json!("installing"));
        assert_eq!(dep_raw_json["hidden"], serde_json::json!(true));
        assert_eq!(dep_raw_json["installFailed"], serde_json::json!(true));
        assert!(dep_raw_json.get("installFailedHiddenCompat").is_none());
        let dep_parsed: InstanceConfig = serde_json::from_str(&dep_raw_content).unwrap();
        assert_eq!(dep_parsed.effective_status(), InstanceStatus::InstallFailed);
        assert!(dep_parsed.hidden);

        // 3. Even if an older client resets "status" to "ready" while preserving unknown fields,
        // current client still recovers InstallFailed from the marker.
        let mut legacy_reset = raw_json.clone();
        legacy_reset["status"] = serde_json::json!("ready");
        let parsed_after_legacy_reset: InstanceConfig =
            serde_json::from_value(legacy_reset).unwrap();
        assert_eq!(
            parsed_after_legacy_reset.effective_status(),
            InstanceStatus::InstallFailed
        );
        assert!(!parsed_after_legacy_reset.hidden);

        // 4. Retrying clears both markers and compatibility hidden flag
        InstanceConfig::ensure_installing(&dir, false)
            .await
            .expect("retry ensure_installing should succeed");
        let retried_content = tokio::fs::read_to_string(&config_path).await.unwrap();
        let retried_raw: serde_json::Value = serde_json::from_str(&retried_content).unwrap();
        assert_eq!(retried_raw["status"], serde_json::json!("installing"));
        assert_eq!(retried_raw["hidden"], serde_json::json!(false));
        assert!(retried_raw.get("installFailed").is_none());
        assert!(retried_raw.get("installFailedHiddenCompat").is_none());

        let retried_cfg: InstanceConfig = serde_json::from_str(&retried_content).unwrap();
        assert_eq!(retried_cfg.effective_status(), InstanceStatus::Installing);
        assert!(!retried_cfg.hidden);

        // 5. Direct "status": "installFailed" still deserializes to InstallFailed
        let direct_failed: InstanceConfig =
            serde_json::from_str(r#"{"status":"installFailed"}"#).unwrap();
        assert_eq!(direct_failed.effective_status(), InstanceStatus::InstallFailed);
    }
}
