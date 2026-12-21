use crate::core::task::TaskContext;
use crate::downloader::{DownloadProgress, DownloadTask, SpeedTracker};
use futures_util::StreamExt;
use sha1::{Digest, Sha1};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::time::Duration;

const PROGRESS_THROTTLE_MS: u64 = 500;

static ACTIVE_DOWNLOAD_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RAII counter tracking active `download_file_core` executions for cache GC barriers.
struct ActiveDownloadGuard;

impl ActiveDownloadGuard {
    fn new() -> Self {
        ACTIVE_DOWNLOAD_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        if ACTIVE_DOWNLOAD_COUNT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            crate::core::cache::notify_deferred_gc();
        }
    }
}

/// Returns true if any download is currently in flight or any pool hash mutex is held.
pub fn has_active_downloads() -> bool {
    if ACTIVE_DOWNLOAD_COUNT.load(std::sync::atomic::Ordering::Acquire) > 0 {
        return true;
    }
    if let Some(locks_mutex) = CACHE_LOCKS.get() {
        let Ok(map) = locks_mutex.try_lock() else {
            return true;
        };
        if map.values().any(|lock| lock.try_lock().is_err()) {
            return true;
        }
    }
    false
}

/// Non-blocking guard holding a pool object's download mutex while GC deletes it.
pub struct GcDownloadLockGuard {
    hash: String,
    lock: Arc<tokio::sync::Mutex<()>>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for GcDownloadLockGuard {
    fn drop(&mut self) {
        self.guard.take();
        if let Some(locks_mutex) = CACHE_LOCKS.get() {
            if let Ok(mut map) = locks_mutex.try_lock() {
                let should_remove = map
                    .get(&self.hash)
                    .is_some_and(|entry| Arc::ptr_eq(entry, &self.lock) && Arc::strong_count(entry) <= 2);
                if should_remove {
                    map.remove(&self.hash);
                }
            }
        }
    }
}

/// Tries to acquire the per-hash download mutex without blocking; returns `None` if busy.
pub fn try_lock_download_for_gc(hash: &str) -> Option<GcDownloadLockGuard> {
    let locks_mutex = CACHE_LOCKS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let mut map = locks_mutex.try_lock().ok()?;
    let lock = map
        .entry(hash.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    drop(map);
    let guard = lock.clone().try_lock_owned().ok()?;
    Some(GcDownloadLockGuard {
        hash: hash.to_string(),
        lock,
        guard: Some(guard),
    })
}

static CACHE_LOCKS: std::sync::OnceLock<tokio::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = std::sync::OnceLock::new();

pub async fn get_download_lock(hash: &str) -> Arc<tokio::sync::Mutex<()>> {
    let locks = CACHE_LOCKS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let mut map = locks.lock().await;
    
    // Prune unused locks to prevent memory leaks over time.
    // If strong_count == 1, the map is the only owner, meaning no active tasks are holding it.
    map.retain(|_, v| Arc::strong_count(v) > 1);
    
    map.entry(hash.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}
/// Compute SHA-1 hash of a file
pub fn compute_sha1_sync(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read;

    let file =
        std::fs::File::open(path).map_err(|e| format!("Failed to open file for hashing: {}", e))?;

    let mut reader = std::io::BufReader::new(file);
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 8192];

    loop {
        let bytes_read = reader
            .read(&mut buffer)
            .map_err(|e| format!("Failed to read file: {}", e))?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    // Finalize and get the hash as hex string
    let result = hasher.finalize();
    Ok(format!("{:x}", result))
}

fn emit_progress_throttled(
    app: &AppHandle,
    task_id: &str,
    file_name: &str,
    current_total: u64,
    total_size: u64,
    last_emit_time: &mut std::time::Instant,
    speed_tracker: &mut SpeedTracker,
) {
    let elapsed = last_emit_time.elapsed().as_millis() as u64;

    if elapsed >= PROGRESS_THROTTLE_MS {
        let speed = speed_tracker.update(current_total);
        let mut progress = DownloadProgress::progress(task_id.to_string(), current_total, total_size, speed);
        progress.file_name = Some(file_name.to_string());
        let _ = app.emit("download-progress", &progress);
        *last_emit_time = std::time::Instant::now();
    }
}

async fn await_cancellable<F, T, C>(
    fut: F,
    cancel_token: Option<&tokio_util::sync::CancellationToken>,
    is_cancelled: &C,
) -> Result<T, String>
where
    F: std::future::Future<Output = T>,
    C: Fn() -> bool,
{
    if is_cancelled() {
        return Err("Cancelled".to_string());
    }
    if let Some(token) = cancel_token {
        tokio::select! {
            biased;
            _ = token.cancelled() => Err("Cancelled".to_string()),
            res = fut => Ok(res),
        }
    } else {
        Ok(fut.await)
    }
}

fn is_cancel_error(err: &str) -> bool {
    err == "Cancelled" || err == "Download cancelled by user"
}

struct AbortMonitorGuard(Option<tokio::task::JoinHandle<()>>);

impl AbortMonitorGuard {
    async fn stop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            let _ = handle.await;
        }
    }

    async fn wait(&mut self) {
        if let Some(handle) = self.0.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for AbortMonitorGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

async fn drain_join_set_on_cancel(join_set: &mut tokio::task::JoinSet<Result<(), String>>) {
    // Allow active downloads a short window to remove temporary files cleanly before force-aborting.
    let _ = tokio::time::timeout(tokio::time::Duration::from_millis(200), async {
        while join_set.join_next().await.is_some() {}
    })
    .await;
    join_set.abort_all();
    while join_set.join_next().await.is_some() {}
}

fn attach_curseforge_key_if_needed(
    req: reqwest::RequestBuilder,
    url: &reqwest::Url,
) -> reqwest::RequestBuilder {
    let is_forgecdn = url
        .host_str()
        .is_some_and(|host| host == "forgecdn.net" || host.ends_with(".forgecdn.net"));
    if is_forgecdn {
        if let Some(key) = crate::core::curseforge::CURSE_API_KEY.get() {
            return req.header("x-api-key", key);
        }
    }
    req
}

fn attach_curseforge_key_for_url_str(
    req: reqwest::RequestBuilder,
    url: &str,
) -> reqwest::RequestBuilder {
    match reqwest::Url::parse(url) {
        Ok(parsed) => attach_curseforge_key_if_needed(req, &parsed),
        Err(_) => req,
    }
}

fn is_cachable_dest_path(dest_path: &std::path::Path) -> bool {
    let instances_dir = crate::core::mojang::get_minecraft_base().join("versions");
    let Ok(rel_path) = dest_path.strip_prefix(&instances_dir) else {
        return false;
    };
    let mut components = rel_path.components();
    let _instance_name = components.next();
    let Some(category_comp) = components.next() else {
        return false;
    };
    matches!(
        category_comp.as_os_str().to_string_lossy().to_lowercase().as_str(),
        "mods" | "resourcepacks" | "shaderpacks" | "datapacks"
    )
}

async fn check_existing_dest_file(
    dest_path: &std::path::Path,
    expected_hash: Option<&str>,
    expected_size: Option<u64>,
) -> Result<bool, String> {
    if !dest_path.exists() {
        return Ok(false);
    }
    if let Some(expected) = expected_hash {
        let dest_clone = dest_path.to_path_buf();
        if let Ok(actual_hash) = tokio::task::spawn_blocking(move || compute_sha1_sync(&dest_clone))
            .await
            .map_err(|e| e.to_string())?
        {
            if actual_hash.eq_ignore_ascii_case(expected) {
                return Ok(true);
            }
            let _ = tokio::fs::remove_file(dest_path).await;
        }
        return Ok(false);
    }
    if let Some(exp_size) = expected_size {
        if let Ok(metadata) = tokio::fs::metadata(dest_path).await {
            if metadata.len() == exp_size {
                return Ok(true);
            }
            let _ = tokio::fs::remove_file(dest_path).await;
        }
    }
    Ok(false)
}

async fn try_reuse_global_cache(
    c_path: &std::path::Path,
    dest_path: &std::path::Path,
    expected_hash: &str,
    expected_size: Option<u64>,
) -> bool {
    if !c_path.exists() {
        return false;
    }
    if let Some(exp_size) = expected_size {
        let size_ok = tokio::fs::metadata(c_path)
            .await
            .map(|m| m.len() == exp_size)
            .unwrap_or(false);
        if !size_ok {
            return false;
        }
    }
    let c_path_clone = c_path.to_path_buf();
    let hash_res = tokio::task::spawn_blocking(move || compute_sha1_sync(&c_path_clone))
        .await
        .unwrap_or_else(|_| Err("Panic".to_string()));
    let Ok(actual_hash) = hash_res else {
        return false;
    };
    if !actual_hash.eq_ignore_ascii_case(expected_hash) {
        tracing::warn!(
            "Global cache hash mismatch for {}. Deleting corrupted cache.",
            c_path.display()
        );
        let _ = tokio::fs::remove_file(c_path).await;
        return false;
    }

    let _ = tokio::fs::remove_file(dest_path).await;
    if let Err(e) = tokio::fs::hard_link(c_path, dest_path).await {
        tracing::warn!(
            "Global cache hard link failed (Error: {}). Falling back to copy: {} -> {}",
            e,
            c_path.display(),
            dest_path.display()
        );
        if let Err(copy_err) = tokio::fs::copy(c_path, dest_path).await {
            tracing::warn!("Global cache copy failed: {}", copy_err);
            let _ = tokio::fs::remove_file(dest_path).await;
            return false;
        }
    } else {
        tracing::trace!(
            "Global cache hit (hard link): {} -> {}",
            c_path.display(),
            dest_path.display()
        );
    }
    true
}

async fn resolve_global_cache_target(
    dest_path: &std::path::Path,
    expected_hash: Option<&str>,
    expected_size: Option<u64>,
) -> (
    Option<std::path::PathBuf>,
    Option<tokio::sync::OwnedMutexGuard<()>>,
    bool,
) {
    let settings = crate::core::settings::get_launcher_settings_sync();
    if !settings.enable_global_mod_cache || !is_cachable_dest_path(dest_path) {
        return (None, None, false);
    }
    let Some(expected) = expected_hash else {
        return (None, None, false);
    };
    if expected.len() < 2 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return (None, None, false);
    }
    let hash_lower = expected.to_lowercase();
    let lock = get_download_lock(&hash_lower).await.lock_owned().await;
    let cache_dir = crate::core::mojang::get_dawnland_dir()
        .join("pools")
        .join("objects")
        .join(&hash_lower[0..2]);
    let _ = tokio::fs::create_dir_all(&cache_dir).await;
    let c_path = cache_dir.join(&hash_lower);
    let reused = try_reuse_global_cache(&c_path, dest_path, expected, expected_size).await;
    (Some(c_path), Some(lock), reused)
}

fn determine_download_chunks(
    url: &str,
    headers: &reqwest::header::HeaderMap,
    total_size: u64,
) -> (bool, u64) {
    let accept_ranges = headers
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        == Some("bytes")
        || url.contains("forgecdn.net")
        || url.contains("modrinth.com")
        || url.contains("github.com")
        || url.contains("githubusercontent.com")
        || url.contains("bangbang93.com")
        || url.contains("mojang.com")
        || url.contains("minecraft.net");

    let chunk_count = if accept_ranges && total_size > 0 {
        let mb = total_size / (1024 * 1024);
        if mb <= 50 {
            1
        } else if mb <= 100 {
            4
        } else if mb <= 500 {
            8
        } else if mb <= 1024 {
            16
        } else {
            32
        }
    } else {
        1
    };
    (accept_ranges, chunk_count)
}

async fn send_initial_download_request<C>(
    client: &reqwest::Client,
    url: &str,
    cancel_token: Option<&tokio_util::sync::CancellationToken>,
    is_cancelled: &C,
) -> Result<reqwest::Response, String>
where
    C: Fn() -> bool + Send + Sync + 'static + Clone,
{
    let req = attach_curseforge_key_for_url_str(client.get(url), url);
    let req_clone = req
        .try_clone()
        .ok_or_else(|| "Request body cannot be cloned".to_string())?;
    let response = match await_cancellable(req_clone.send(), cancel_token, is_cancelled).await? {
        Ok(resp) => resp,
        Err(e) => {
            if is_cancelled() {
                return Err("Cancelled".to_string());
            }
            tracing::debug!("Failed to connect to {}: {}", url, e);
            return Err(format!("Request failed: {}", e));
        }
    };

    if response.status().is_success() {
        return Ok(response);
    }
    if !url.contains("bmclapi2.bangbang93.com") {
        tracing::debug!("HTTP Error for {}: {}", url, response.status());
        return Err(format!("HTTP error: {}", response.status()));
    }

    let mut fallback_resp = response;
    for fallback_url in get_bmclapi_fallbacks(url) {
        let fallback_res = await_cancellable(
            client.get(&fallback_url).send(),
            cancel_token,
            is_cancelled,
        )
        .await?;
        if let Ok(resp) = fallback_res {
            if resp.status().is_success() {
                return Ok(resp);
            }
            fallback_resp = resp;
        }
    }
    tracing::debug!(
        "HTTP Error for {}: {} (Fallbacks failed)",
        url,
        fallback_resp.status()
    );
    Err(format!(
        "HTTP error: {} (Fallbacks failed)",
        fallback_resp.status()
    ))
}

async fn try_resume_single_chunk<C>(
    client: &reqwest::Client,
    response: reqwest::Response,
    tmp_path: &std::path::Path,
    accept_ranges: bool,
    total_size: u64,
    cancel_token: Option<&tokio_util::sync::CancellationToken>,
    is_cancelled: &C,
) -> Result<(reqwest::Response, u64), String>
where
    C: Fn() -> bool + Send + Sync + 'static + Clone,
{
    let Ok(meta) = tokio::fs::metadata(tmp_path).await else {
        return Ok((response, 0));
    };
    let existing = meta.len();
    if !(existing > 0 && accept_ranges && existing < total_size) {
        let _ = tokio::fs::remove_file(tmp_path).await;
        return Ok((response, 0));
    }

    let url = response.url().clone();
    drop(response);
    let range_req = attach_curseforge_key_if_needed(
        client
            .get(url.clone())
            .header("Range", format!("bytes={}-", existing)),
        &url,
    );
    let range_resp = await_cancellable(range_req.send(), cancel_token, is_cancelled)
        .await?
        .map_err(|e| format!("Range request failed: {}", e))?;
    if range_resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        return Ok((range_resp, existing));
    }

    let _ = tokio::fs::remove_file(tmp_path).await;
    let fallback_req = attach_curseforge_key_if_needed(client.get(url.clone()), &url);
    let fallback_resp = await_cancellable(fallback_req.send(), cancel_token, is_cancelled)
        .await?
        .map_err(|e| e.to_string())?;
    Ok((fallback_resp, 0))
}

struct ChunkWorkerShared<C, G> {
    client: reqwest::Client,
    url: String,
    app: AppHandle,
    task_id: String,
    file_name: String,
    total_size: u64,
    global_dl: Arc<AtomicU64>,
    add_global_dl: G,
    last_emit_time: Arc<tokio::sync::Mutex<std::time::Instant>>,
    speed_tracker: Arc<tokio::sync::Mutex<SpeedTracker>>,
    inner_sem: Arc<Semaphore>,
    is_cancelled: C,
    cancel_token: Option<tokio_util::sync::CancellationToken>,
}

async fn prepare_chunk_resume_state(
    part_path: &std::path::Path,
    start: u64,
    expected_size: u64,
) -> Option<(u64, bool)> {
    let Ok(meta) = tokio::fs::metadata(part_path).await else {
        return Some((start, false));
    };
    let size = meta.len();
    if size == expected_size {
        None
    } else if size < expected_size {
        Some((start + size, true))
    } else {
        let _ = tokio::fs::remove_file(part_path).await;
        Some((start, false))
    }
}

async fn stream_chunk_body_to_file<C, G>(
    resp: reqwest::Response,
    part_path: &std::path::Path,
    append: bool,
    shared: &ChunkWorkerShared<C, G>,
) -> Result<(), String>
where
    C: Fn() -> bool + Send + Sync + 'static + Clone,
    G: Fn(u64) + Send + Sync + 'static + Clone,
{
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(part_path)
        .await
        .map_err(|e| e.to_string())?;

    let mut stream = resp.bytes_stream();
    loop {
        let next_chunk = match await_cancellable(
            stream.next(),
            shared.cancel_token.as_ref(),
            &shared.is_cancelled,
        )
        .await
        {
            Ok(item) => item,
            Err(cancel_err) => {
                drop(file);
                return Err(cancel_err);
            }
        };
        let Some(chunk_result) = next_chunk else {
            break;
        };
        let chunk = chunk_result.map_err(|e| {
            if (shared.is_cancelled)() {
                "Cancelled".to_string()
            } else {
                e.to_string()
            }
        })?;
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;

        let chunk_len = chunk.len() as u64;
        shared.global_dl.fetch_add(chunk_len, Ordering::Relaxed);
        (shared.add_global_dl)(chunk_len);

        let mut emit_time = shared.last_emit_time.lock().await;
        let current_total = shared.global_dl.load(Ordering::Relaxed);
        let mut tracker = shared.speed_tracker.lock().await;
        emit_progress_throttled(
            &shared.app,
            &shared.task_id,
            &shared.file_name,
            current_total,
            shared.total_size,
            &mut emit_time,
            &mut tracker,
        );
    }
    file.flush().await.map_err(|e| e.to_string())
}

async fn run_single_chunk_worker<C, G>(
    shared: Arc<ChunkWorkerShared<C, G>>,
    part_path: std::path::PathBuf,
    range: (u64, u64),
) -> Result<(), String>
where
    C: Fn() -> bool + Send + Sync + 'static + Clone,
    G: Fn(u64) + Send + Sync + 'static + Clone,
{
    let (start, end) = range;
    let _permit = shared
        .inner_sem
        .acquire()
        .await
        .map_err(|e| e.to_string())?;
    if (shared.is_cancelled)() {
        return Err("Cancelled".to_string());
    }

    let expected_size = end - start + 1;
    let Some((current_start, append)) =
        prepare_chunk_resume_state(&part_path, start, expected_size).await
    else {
        return Ok(());
    };

    let req = attach_curseforge_key_for_url_str(
        shared
            .client
            .get(&shared.url)
            .header("Range", format!("bytes={}-{}", current_start, end)),
        &shared.url,
    );
    let resp = await_cancellable(req.send(), shared.cancel_token.as_ref(), &shared.is_cancelled)
        .await?
        .map_err(|e| e.to_string())?;

    if resp.status() == reqwest::StatusCode::OK && expected_size < shared.total_size {
        return Err("Server ignored Range header and returned full file".to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("Chunk error: {}", resp.status()));
    }

    stream_chunk_body_to_file(resp, &part_path, append, &shared).await
}

async fn compute_initial_chunk_progress(parts: &[std::path::PathBuf], ranges: &[(u64, u64)]) -> u64 {
    let mut initial_dl = 0u64;
    for (part, &(start, end)) in parts.iter().zip(ranges.iter()) {
        if let Ok(meta) = tokio::fs::metadata(part).await {
            let size = meta.len();
            let expected = end - start + 1;
            initial_dl += size.min(expected);
        }
    }
    initial_dl
}

async fn wait_for_chunk_handles<C>(
    mut spawn_handles: Vec<tokio::task::JoinHandle<Result<(), String>>>,
    parts: &[std::path::PathBuf],
    is_cancelled: &C,
) -> Result<(), String>
where
    C: Fn() -> bool,
{
    let mut chunk_err: Option<String> = None;
    for h in &mut spawn_handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                chunk_err = Some(e);
                break;
            }
            Err(e) => {
                chunk_err = Some(e.to_string());
                break;
            }
        }
    }
    if let Some(err) = chunk_err {
        for h in &spawn_handles {
            h.abort();
        }
        for h in spawn_handles {
            let _ = h.await;
        }
        for part in parts {
            let _ = tokio::fs::remove_file(part).await;
        }
        if is_cancelled() {
            return Err("Cancelled".to_string());
        }
        return Err(err);
    }
    Ok(())
}

async fn merge_chunk_parts(
    parts: &[std::path::PathBuf],
    tmp_path: &std::path::Path,
) -> Result<(), String> {
    let merge_res = async {
        let mut final_file = File::create(tmp_path).await.map_err(|e| e.to_string())?;
        for part in parts {
            let mut part_file = File::open(part).await.map_err(|e| e.to_string())?;
            tokio::io::copy(&mut part_file, &mut final_file)
                .await
                .map_err(|e| e.to_string())?;
        }
        final_file.flush().await.map_err(|e| e.to_string())
    }
    .await;

    for part in parts {
        let _ = tokio::fs::remove_file(part).await;
    }
    merge_res
}

async fn verify_and_finalize_download(
    tmp_path: &std::path::Path,
    target_path: &std::path::Path,
    dest_path: &std::path::Path,
    expected_hash: Option<&str>,
    total_size: u64,
) -> Result<(), String> {
    if total_size > 0 {
        let metadata = tokio::fs::metadata(tmp_path)
            .await
            .map_err(|e| e.to_string())?;
        if metadata.len() != total_size {
            let _ = tokio::fs::remove_file(tmp_path).await;
            return Err(format!(
                "downloaded size mismatch: expected {}, got {}",
                total_size,
                metadata.len()
            ));
        }
    }

    if let Some(expected) = expected_hash {
        let tmp_clone = tmp_path.to_path_buf();
        let hash_res = tokio::task::spawn_blocking(move || compute_sha1_sync(&tmp_clone))
            .await
            .unwrap_or_else(|_| Err("Panic".to_string()));
        match hash_res {
            Ok(actual_hash) if actual_hash.eq_ignore_ascii_case(expected) => {}
            Ok(actual_hash) => {
                let _ = tokio::fs::remove_file(tmp_path).await;
                return Err(format!(
                    "downloaded hash mismatch: expected {}, got {}",
                    expected, actual_hash
                ));
            }
            Err(_) => {
                let _ = tokio::fs::remove_file(tmp_path).await;
                return Err("Failed to compute hash for downloaded file".to_string());
            }
        }
    }

    if let Err(e) = tokio::fs::rename(tmp_path, target_path).await {
        let _ = tokio::fs::remove_file(tmp_path).await;
        return Err(format!("Failed to finalize file: {}", e));
    }

    if target_path != dest_path {
        let _ = tokio::fs::remove_file(dest_path).await;
        if let Err(e) = tokio::fs::hard_link(target_path, dest_path).await {
            tracing::warn!(
                "Failed to hard link from cache (Error: {}). Falling back to copy.",
                e
            );
            if let Err(copy_err) = tokio::fs::copy(target_path, dest_path).await {
                return Err(format!("Failed to copy from cache: {}", copy_err));
            }
        }
    }
    Ok(())
}

async fn run_sequential_download<C, G>(
    response: reqwest::Response,
    tmp_path: &std::path::Path,
    initial_downloaded: u64,
    total_size: u64,
    shared: &ChunkWorkerShared<C, G>,
) -> Result<(), String>
where
    C: Fn() -> bool + Send + Sync + 'static + Clone,
    G: Fn(u64) + Send + Sync + 'static + Clone,
{
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(initial_downloaded > 0)
        .truncate(initial_downloaded == 0)
        .open(tmp_path)
        .await
        .map_err(|e| e.to_string())?;

    let mut stream = response.bytes_stream();
    let mut downloaded = initial_downloaded;
    let mut last_emit_time = std::time::Instant::now();
    let mut speed_tracker = SpeedTracker::new(initial_downloaded);

    loop {
        let next_chunk = match await_cancellable(
            stream.next(),
            shared.cancel_token.as_ref(),
            &shared.is_cancelled,
        )
        .await
        {
            Ok(item) => item,
            Err(cancel_err) => {
                drop(file);
                let _ = tokio::fs::remove_file(tmp_path).await;
                return Err(cancel_err);
            }
        };
        let Some(chunk_result) = next_chunk else {
            break;
        };

        let chunk = match chunk_result {
            Ok(c) => c,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(tmp_path).await;
                if (shared.is_cancelled)() {
                    return Err("Cancelled".to_string());
                }
                return Err(format!("Stream error: {}", e));
            }
        };
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        downloaded += chunk.len() as u64;
        (shared.add_global_dl)(chunk.len() as u64);

        emit_progress_throttled(
            &shared.app,
            &shared.task_id,
            &shared.file_name,
            downloaded,
            total_size,
            &mut last_emit_time,
            &mut speed_tracker,
        );
    }
    file.flush().await.map_err(|e| e.to_string())
}

/// Downloads a single file with progress reporting.
/// Returns Ok on success, Err with message on failure.
/// If file already exists and matches expected SHA-1 hash, skips download.
/// Core download logic shared by legacy and modern APIs.
async fn download_file_core<C, G>(
    mut task: DownloadTask,
    client: reqwest::Client,
    app_handle: AppHandle,
    is_cancelled: C,
    cancel_token: Option<tokio_util::sync::CancellationToken>,
    add_global_downloaded: G,
) -> Result<(), String>
where
    C: Fn() -> bool + Send + Sync + 'static + Clone,
    G: Fn(u64) + Send + Sync + 'static + Clone,
{
    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app_handle)).await;
    let _active_download_guard = ActiveDownloadGuard::new();
    #[cfg(feature = "e2e")]
    if let Some(rewritten) = crate::core::manager::rewrite_e2e_modrinth_cdn_url(&task.url) {
        task.url = rewritten.to_string();
    }
    tracing::trace!("Starting download: {} -> {}", task.url, task.dest_path);

    let dest_path = task.dest_path_buf();
    if let Some(parent) = dest_path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            let err_msg = format!("Failed to create directory: {}", e);
            tracing::error!("{}: {}", err_msg, parent.display());
            return Err(err_msg);
        }
    }

    if check_existing_dest_file(&dest_path, task.hash.as_deref(), task.expected_size).await? {
        return Ok(());
    }

    let (cache_path, _cache_lock, cache_reused) =
        resolve_global_cache_target(&dest_path, task.hash.as_deref(), task.expected_size).await;
    if cache_reused {
        return Ok(());
    }

    if is_cancelled() {
        return Err("Cancelled".to_string());
    }

    let response =
        send_initial_download_request(&client, &task.url, cancel_token.as_ref(), &is_cancelled)
            .await?;

    let total_size = response.content_length().unwrap_or(0);
    let (accept_ranges, chunk_count) =
        determine_download_chunks(&task.url, response.headers(), total_size);

    let file_name = dest_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let target_path = cache_path.as_ref().unwrap_or(&dest_path).clone();
    let target_file_name = target_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let tmp_path = target_path.with_file_name(format!("{}.tmp", target_file_name));

    let shared = Arc::new(ChunkWorkerShared {
        client: client.clone(),
        url: response.url().to_string(),
        app: app_handle,
        task_id: task.id.clone(),
        file_name,
        total_size,
        global_dl: Arc::new(AtomicU64::new(0)),
        add_global_dl: add_global_downloaded,
        last_emit_time: Arc::new(tokio::sync::Mutex::new(std::time::Instant::now())),
        speed_tracker: Arc::new(tokio::sync::Mutex::new(SpeedTracker::new(0))),
        inner_sem: Arc::new(Semaphore::new(4)),
        is_cancelled: is_cancelled.clone(),
        cancel_token: cancel_token.clone(),
    });

    if chunk_count > 1 {
        drop(response);
        let chunk_size = total_size / chunk_count;
        let parts: Vec<_> = (0..chunk_count)
            .map(|i| target_path.with_file_name(format!("{}.tmp.part{}", target_file_name, i)))
            .collect();
        let ranges: Vec<_> = (0..chunk_count)
            .map(|i| {
                let start = i * chunk_size;
                let end = if i == chunk_count - 1 {
                    total_size - 1
                } else {
                    (i + 1) * chunk_size - 1
                };
                (start, end)
            })
            .collect();

        let initial_dl = compute_initial_chunk_progress(&parts, &ranges).await;
        shared.global_dl.store(initial_dl, Ordering::Relaxed);
        *shared.speed_tracker.lock().await = SpeedTracker::new(initial_dl);

        let spawn_handles: Vec<_> = parts
            .iter()
            .zip(ranges.iter())
            .map(|(part, &range)| {
                tokio::spawn(run_single_chunk_worker(shared.clone(), part.clone(), range))
            })
            .collect();

        wait_for_chunk_handles(spawn_handles, &parts, &is_cancelled).await?;
        merge_chunk_parts(&parts, &tmp_path).await?;
        verify_and_finalize_download(
            &tmp_path,
            &target_path,
            &dest_path,
            task.hash.as_deref(),
            total_size,
        )
        .await?;
        tracing::trace!("Chunked download completed: {}", task.dest_path);
        return Ok(());
    }

    let (response, initial_downloaded) = try_resume_single_chunk(
        &client,
        response,
        &tmp_path,
        accept_ranges,
        total_size,
        cancel_token.as_ref(),
        &is_cancelled,
    )
    .await?;

    run_sequential_download(response, &tmp_path, initial_downloaded, total_size, &shared).await?;
    verify_and_finalize_download(
        &tmp_path,
        &target_path,
        &dest_path,
        task.hash.as_deref(),
        total_size,
    )
    .await?;
    tracing::trace!("Download completed: {}", task.dest_path);
    Ok(())
}

pub async fn download_file_task(
    task: DownloadTask,
    client: reqwest::Client,
    ctx: &TaskContext,
    global_downloaded: &Arc<AtomicU64>,
) -> Result<(), String> {
    let cancel_token = ctx.cancel_token.clone();
    let cancel_token_for_core = cancel_token.clone();
    let is_cancelled = move || cancel_token.is_cancelled();
    let global_dl = global_downloaded.clone();
    let add_global = move |bytes: u64| {
        global_dl.fetch_add(bytes, Ordering::Relaxed);
    };
    download_file_core(
        task,
        client.clone(),
        ctx.app_handle.clone(),
        is_cancelled,
        Some(cancel_token_for_core),
        add_global,
    )
    .await
}

async fn download_file(
    task: DownloadTask,
    client: reqwest::Client,
    app: &AppHandle,
    cancel_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    let cancel_flag_clone = cancel_flag.clone();
    let is_cancelled = move || cancel_flag_clone.load(Ordering::Relaxed);
    let add_global = |_| {};
    download_file_core(task, client.clone(), app.clone(), is_cancelled, None, add_global).await
}

pub async fn run_batch_download_task(
    tasks: Vec<DownloadTask>,
    ctx: TaskContext,
) -> Result<(), String> {
    if tasks.is_empty() {
        tracing::warn!("batch_download called with empty task list");
        return Ok(());
    }

    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&ctx.app_handle)).await;
    let total_tasks = tasks.len();
    tracing::info!("Starting batch download of {} files", total_tasks);

    // Create a single shared HTTP client with connection pooling.
    let client = crate::core::utils::get_http_client().clone();

    let settings = crate::core::settings::get_launcher_settings_sync();
    let max_concurrent = settings.max_concurrent_downloads as usize;
    let semaphore = Arc::new(Semaphore::new(max_concurrent.max(1)));
    let completed_files = Arc::new(AtomicUsize::new(0));

    // Global speed tracking
    let global_downloaded = Arc::new(AtomicU64::new(0));
    let global_dl_clone = global_downloaded.clone();
    let ctx_monitor = ctx.clone();
    let total_files = total_tasks as u32;
    let completed_files_clone = completed_files.clone();

    use tracing::Instrument;
    let current_span = tracing::Span::current();

    let monitor_handle = tokio::spawn(
        async move {
            let mut tracker = SpeedTracker::new(0);
            loop {
                tokio::select! {
                    biased;
                    _ = ctx_monitor.cancel_token.cancelled() => return,
                    _ = tokio::time::sleep(tokio::time::Duration::from_millis(500)) => {}
                }
                if ctx_monitor.is_cancelled() {
                    return;
                }
                let current_bytes = global_dl_clone.load(Ordering::Relaxed);
                let speed = tracker.update(current_bytes);
                let remaining =
                    total_files.saturating_sub(completed_files_clone.load(Ordering::SeqCst) as u32);
                ctx_monitor.update_download_metrics(speed, remaining).await;

                if completed_files_clone.load(Ordering::SeqCst) >= total_tasks {
                    break;
                }
            }
            if !ctx_monitor.is_cancelled() {
                // Reset speed to 0 when done
                ctx_monitor.update_download_metrics(0, 0).await;
            }
        }
        .instrument(current_span.clone()),
    );
    let mut monitor_guard = AbortMonitorGuard(Some(monitor_handle));

    // Spawn download tasks in a JoinSet so cancellation aborts/drains all tasks cleanly.
    let mut join_set: tokio::task::JoinSet<Result<(), String>> = tokio::task::JoinSet::new();
    for task in tasks {
        let task_id = task.id.clone();
        let dest_path = task.dest_path.clone();
        let client = client.clone();
        let ctx = ctx.clone();
        let semaphore = semaphore.clone();
        let completed_files = completed_files.clone();
        let global_downloaded_clone = global_downloaded.clone();

        join_set.spawn(
            async move {
            if ctx.is_cancelled() {
                return Err("Cancelled".to_string());
            }

            // Acquire semaphore slot for concurrency control without blocking on cancellation.
            let _permit = tokio::select! {
                biased;
                _ = ctx.cancel_token.cancelled() => return Err("Cancelled".to_string()),
                permit = semaphore.acquire() => permit.expect("Semaphore closed"),
            };

            if ctx.is_cancelled() {
                return Err("Cancelled".to_string());
            }

            tracing::trace!("Downloading: {}", dest_path);

            let mut attempts = 0;
            let max_attempts = 3;
            let mut last_err = String::new();

            while attempts < max_attempts {
                if ctx.is_cancelled() {
                    return Err("Cancelled".to_string());
                }

                // Execute download and handle errors gracefully.
                match download_file_task(task.clone(), client.clone(), &ctx, &global_downloaded_clone)
                    .await
                {
                    Ok(()) => {
                        if ctx.is_cancelled() {
                            return Err("Cancelled".to_string());
                        }
                        // Emit completion.
                        tracing::trace!("Emitting completed for task: {}", task_id);
                        let mut progress = DownloadProgress::completed(task_id);
                        progress.file_name = std::path::Path::new(&dest_path)
                            .file_name()
                            .map(|f| f.to_string_lossy().to_string());
                        let _ = ctx.app_handle.emit("download-progress", &progress);

                        // Update overall task progress
                        let count = completed_files.fetch_add(1, Ordering::SeqCst) + 1;
                        let file_str = std::path::Path::new(&dest_path)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy();
                        ctx.update_progress(
                            count as u64,
                            total_tasks as u64,
                            &format!("Downloaded {}", file_str),
                        )
                        .await;
                        return Ok(());
                    }
                    Err(err) => {
                        if ctx.is_cancelled() || is_cancel_error(&err) {
                            return Err("Cancelled".to_string());
                        }
                        last_err = err;
                        attempts += 1;
                        if attempts < max_attempts {
                            tracing::warn!(
                                "Download failed for {}, retrying {}/{}: {}",
                                dest_path,
                                attempts,
                                max_attempts,
                                last_err
                            );
                            tokio::select! {
                                biased;
                                _ = ctx.cancel_token.cancelled() => {
                                    return Err("Cancelled".to_string());
                                }
                                _ = tokio::time::sleep(tokio::time::Duration::from_secs(1)) => {}
                            }
                        }
                    }
                }
            }

            if ctx.is_cancelled() {
                return Err("Cancelled".to_string());
            }

            // Log error but don't propagate - single failure shouldn't crash queue.
            tracing::error!(
                "Download failed after {} attempts: {} - {}",
                max_attempts,
                dest_path,
                last_err
            );

            // Emit error progress so frontend knows.
            let progress = DownloadProgress::failed(task_id, last_err.clone());
            let _ = ctx.app_handle.emit("download-progress", &progress);

            Err(last_err)
            }
            .instrument(current_span.clone()),
        );
    }

    // Wait for all downloads to complete or abort immediately on cancellation.
    let mut error_count = 0;
    loop {
        tokio::select! {
            biased;
            _ = ctx.cancel_token.cancelled() => {
                monitor_guard.stop().await;
                drain_join_set_on_cancel(&mut join_set).await;
                return Err("Cancelled".to_string());
            }
            next = join_set.join_next() => {
                match next {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(e))) => {
                        if ctx.is_cancelled() || is_cancel_error(&e) {
                            monitor_guard.stop().await;
                            drain_join_set_on_cancel(&mut join_set).await;
                            return Err("Cancelled".to_string());
                        }
                        error_count += 1;
                        tracing::debug!("Download subtask returned error: {}", e);
                    }
                    Some(Err(e)) => {
                        if !e.is_cancelled() {
                            error_count += 1;
                            tracing::error!("Download task panicked: {}", e);
                        }
                    }
                    None => break,
                }
            }
        }
    }

    if ctx.is_cancelled() {
        monitor_guard.stop().await;
        return Err("Cancelled".to_string());
    }

    if error_count > 0 {
        monitor_guard.stop().await;
        tracing::warn!("Batch download finished with {} errors", error_count);
        return Err(format!("{} downloads failed", error_count));
    } else {
        monitor_guard.wait().await;
        tracing::info!("Batch download completed successfully");
    }

    // Emit final completion event.
    let _ = ctx.app_handle.emit(
        "download-batch-complete",
        serde_json::json!({
            "total": total_tasks,
            "errors": error_count,
        }),
    );
    Ok(())
}

/// Downloads a single file with progress reporting (Legacy).
pub async fn run_batch_download(
    tasks: Vec<DownloadTask>,
    app: AppHandle,
    cancel_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    if tasks.is_empty() {
        return Ok(());
    }

    let _op_permit = crate::core::cache::acquire_operation_permit(Some(&app)).await;
    let total_tasks = tasks.len();
    let client = crate::core::utils::get_http_client().clone();

    let settings = crate::core::settings::get_launcher_settings_sync();
    let max_concurrent = settings.max_concurrent_downloads as usize;
    let semaphore = Arc::new(Semaphore::new(max_concurrent.max(1)));
    let handles: Vec<_> = tasks
        .into_iter()
        .map(|task| {
            let task_id = task.id.clone();
            let dest_path = task.dest_path.clone();
            let client = client.clone();
            let app = app.clone();
            let semaphore = semaphore.clone();
            let cancel_flag = cancel_flag.clone();

            tokio::spawn(async move {
                let _permit = semaphore.acquire().await.expect("Semaphore closed");
                let mut attempts = 0;
                let max_attempts = 3;
                let mut last_err = String::new();

                while attempts < max_attempts {
                    if cancel_flag.load(Ordering::SeqCst) {
                        return Err("Cancelled".to_string());
                    }

                    match download_file(task.clone(), client.clone(), &app, cancel_flag.clone()).await {
                        Ok(()) => {
                            let mut progress = DownloadProgress::completed(task_id);
                            progress.file_name = std::path::Path::new(&dest_path)
                                .file_name()
                                .map(|f| f.to_string_lossy().to_string());
                            let _ = app.emit("download-progress", &progress);
                            return Ok(());
                        }
                        Err(err) => {
                            if cancel_flag.load(Ordering::SeqCst) {
                                return Err("Cancelled".to_string());
                            }
                            last_err = err;
                            attempts += 1;
                            if attempts < max_attempts {
                                tracing::warn!(
                                    "Download failed for {}, retrying {}/{}: {}",
                                    dest_path,
                                    attempts,
                                    max_attempts,
                                    last_err
                                );
                                tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
                            }
                        }
                    }
                }

                tracing::error!(
                    "Download failed after {} attempts: {} - {}",
                    max_attempts,
                    dest_path,
                    last_err
                );
                let progress = DownloadProgress::failed(task_id, last_err.clone());
                let _ = app.emit("download-progress", &progress);
                Err(last_err)
            })
        })
        .collect();

    let mut error_count = 0;
    for handle in handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                error_count += 1;
                tracing::debug!("Legacy download subtask returned error: {}", e);
            }
            Err(e) => {
                error_count += 1;
                tracing::error!("Download task panicked: {}", e);
            }
        }
    }

    if error_count > 0 {
        tracing::warn!("Batch download finished with {} errors", error_count);
        return Err(format!("{} downloads failed", error_count));
    }

    let _ = app.emit(
        "download-batch-complete",
        serde_json::json!({
            "total": total_tasks,
            "errors": error_count,
        }),
    );
    Ok(())
}

/// Generates a list of fallback URLs for a given BMCLAPI URL.
fn get_bmclapi_fallbacks(url: &str) -> Vec<String> {
    let mut fallbacks = vec![];
    if url.contains("/assets/") {
        fallbacks.push(url.replace("https://bmclapi2.bangbang93.com/assets", "https://resources.download.minecraft.net"));
    } else if url.contains("/fabric-meta/") {
        fallbacks.push(url.replace("https://bmclapi2.bangbang93.com/fabric-meta", "https://meta.fabricmc.net"));
    } else if url.contains("/maven/") {
        if url.contains("/maven/net/minecraftforge/") || url.contains("/maven/de/oceanlabs/") {
            fallbacks.push(url.replace("https://bmclapi2.bangbang93.com/maven", "https://maven.minecraftforge.net"));
        } else if url.contains("/maven/net/fabricmc/") {
            fallbacks.push(url.replace("https://bmclapi2.bangbang93.com/maven", "https://maven.fabricmc.net"));
        } else if url.contains("/maven/net/neoforged/") {
            fallbacks.push(url.replace("https://bmclapi2.bangbang93.com/maven", "https://maven.neoforged.net/releases"));
        } else {
            // Default to mojang libraries
            fallbacks.push(url.replace("https://bmclapi2.bangbang93.com/maven", "https://libraries.minecraft.net"));
        }
        
        // Add all other common maven repos as a safety net (e.g. for org.ow2.asm)
        let other_mavens = [
            "https://libraries.minecraft.net",
            "https://maven.fabricmc.net",
            "https://maven.minecraftforge.net",
            "https://maven.neoforged.net/releases"
        ];
        for repo in other_mavens.iter() {
            let fallback_url = url.replace("https://bmclapi2.bangbang93.com/maven", repo);
            if !fallbacks.contains(&fallback_url) {
                fallbacks.push(fallback_url);
            }
        }
    } else {
        fallbacks.push(url.replace("https://bmclapi2.bangbang93.com", "https://piston-meta.mojang.com"));
        fallbacks.push(url.replace("https://bmclapi2.bangbang93.com", "https://launchermeta.mojang.com"));
    }
    fallbacks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_compute_sha1_sync() {
        // Create a temporary file
        let mut temp_file = NamedTempFile::new().unwrap();

        // Write some known data
        let data = b"hello world";
        temp_file.write_all(data).unwrap();
        temp_file.flush().unwrap();

        // sha1 of "hello world" is 2aae6c35c94fcfb415dbe95f408b9ce91ee846ed
        let expected_hash = "2aae6c35c94fcfb415dbe95f408b9ce91ee846ed";
        let actual_hash = compute_sha1_sync(temp_file.path()).unwrap();

        assert_eq!(actual_hash, expected_hash);
    }

    #[test]
    fn test_is_cancel_error_recognizes_cancel_messages() {
        assert!(is_cancel_error("Cancelled"));
        assert!(is_cancel_error("Download cancelled by user"));
        assert!(!is_cancel_error("HTTP error: 500"));
        assert!(!is_cancel_error("83 downloads failed"));
    }

    #[tokio::test]
    async fn test_await_cancellable_aborts_pending_future() {
        let token = tokio_util::sync::CancellationToken::new();
        let token_trigger = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            token_trigger.cancel();
        });

        let is_cancelled = || token.is_cancelled();
        let res = tokio::time::timeout(
            Duration::from_secs(1),
            await_cancellable(
                std::future::pending::<()>(),
                Some(&token),
                &is_cancelled,
            ),
        )
        .await
        .expect("await_cancellable should return promptly after cancellation");

        assert_eq!(res, Err("Cancelled".to_string()));
    }

    #[tokio::test]
    async fn test_drain_join_set_on_cancel_stops_pending_tasks() {
        let mut join_set: tokio::task::JoinSet<Result<(), String>> = tokio::task::JoinSet::new();
        for _ in 0..5 {
            join_set.spawn(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(())
            });
        }

        tokio::time::timeout(Duration::from_secs(2), drain_join_set_on_cancel(&mut join_set))
            .await
            .expect("drain_join_set_on_cancel should abort and drain promptly");

        assert!(join_set.is_empty());
    }

    #[test]
    fn test_determine_download_chunks_and_cachable_path() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(determine_download_chunks("https://example.com/a.jar", &headers, 1024), (false, 1));
        assert_eq!(
            determine_download_chunks("https://cdn.modrinth.com/a.jar", &headers, 10 * 1024 * 1024),
            (true, 1)
        );
        headers.insert(
            reqwest::header::ACCEPT_RANGES,
            reqwest::header::HeaderValue::from_static("bytes"),
        );
        assert_eq!(
            determine_download_chunks("https://example.com/big.zip", &headers, 60 * 1024 * 1024),
            (true, 4)
        );
        assert_eq!(
            determine_download_chunks("https://example.com/bigger.zip", &headers, 200 * 1024 * 1024),
            (true, 8)
        );
        assert_eq!(
            determine_download_chunks("https://example.com/huge.zip", &headers, 700 * 1024 * 1024),
            (true, 16)
        );
        assert_eq!(
            determine_download_chunks("https://example.com/giant.zip", &headers, 1200 * 1024 * 1024),
            (true, 32)
        );
        assert!(!is_cachable_dest_path(std::path::Path::new("outside/file.jar")));
    }

    #[tokio::test]
    async fn test_check_existing_reuse_cache_and_finalize_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("mod.jar");
        let payload = b"hello world";
        let sha1 = "2aae6c35c94fcfb415dbe95f408b9ce91ee846ed";

        // Missing file -> false
        assert!(!check_existing_dest_file(&dest, Some(sha1), None).await.unwrap());

        // Matching hash -> true
        tokio::fs::write(&dest, payload).await.unwrap();
        assert!(check_existing_dest_file(&dest, Some(sha1), None).await.unwrap());
        assert!(dest.exists());

        // Mismatching hash -> false & deleted
        assert!(!check_existing_dest_file(&dest, Some("0000000000000000000000000000000000000000"), None).await.unwrap());
        assert!(!dest.exists());

        // Matching size -> true, mismatching size -> false & deleted
        tokio::fs::write(&dest, payload).await.unwrap();
        assert!(check_existing_dest_file(&dest, None, Some(payload.len() as u64)).await.unwrap());
        assert!(!check_existing_dest_file(&dest, None, Some(999)).await.unwrap());
        assert!(!dest.exists());

        // Cache reuse: missing, size mismatch, corrupt hash deleted, valid hardlink/copy
        let cache = dir.path().join("cached.obj");
        assert!(!try_reuse_global_cache(&cache, &dest, sha1, None).await);
        tokio::fs::write(&cache, b"wrong").await.unwrap();
        assert!(!try_reuse_global_cache(&cache, &dest, sha1, Some(payload.len() as u64)).await);
        assert!(!try_reuse_global_cache(&cache, &dest, sha1, None).await);
        assert!(!cache.exists());
        tokio::fs::write(&cache, payload).await.unwrap();
        assert!(try_reuse_global_cache(&cache, &dest, sha1, Some(payload.len() as u64)).await);
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), payload);

        // Merge chunk parts & verify/finalize
        let p0 = dir.path().join("part0");
        let p1 = dir.path().join("part1");
        let tmp = dir.path().join("merged.tmp");
        let out = dir.path().join("out.jar");
        tokio::fs::write(&p0, b"hello ").await.unwrap();
        tokio::fs::write(&p1, b"world").await.unwrap();
        assert_eq!(compute_initial_chunk_progress(&[p0.clone(), p1.clone()], &[(0, 5), (6, 10)]).await, 11);
        merge_chunk_parts(&[p0.clone(), p1.clone()], &tmp).await.unwrap();
        assert!(!p0.exists() && !p1.exists());
        verify_and_finalize_download(&tmp, &out, &out, Some(sha1), payload.len() as u64).await.unwrap();
        assert_eq!(tokio::fs::read(&out).await.unwrap(), payload);

        // Size mismatch removes tmp
        tokio::fs::write(&tmp, b"short").await.unwrap();
        assert!(verify_and_finalize_download(&tmp, &out, &out, None, 100).await.is_err());
        assert!(!tmp.exists());

        // Hash mismatch removes tmp
        tokio::fs::write(&tmp, b"hello world").await.unwrap();
        assert!(verify_and_finalize_download(&tmp, &out, &out, Some("deadbeef"), 11).await.is_err());
        assert!(!tmp.exists());
    }

    #[tokio::test]
    async fn test_loopback_initial_request_and_range_resume() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else { break; };
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("GET /missing ") {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else if req.to_ascii_lowercase().contains("range: bytes=5-") {
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nConnection: close\r\n\r\n world".to_string()
                } else {
                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world".to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = reqwest::Client::new();
        let never_cancel = || false;
        let ok_url = format!("http://{}/file.bin", addr);
        let missing_url = format!("http://{}/missing", addr);

        // 404 returns error
        assert!(send_initial_download_request(&client, &missing_url, None, &never_cancel).await.is_err());

        // 200 OK + 206 resume
        let resp = send_initial_download_request(&client, &ok_url, None, &never_cancel).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tmp_path = dir.path().join("file.tmp");
        tokio::fs::write(&tmp_path, b"hello").await.unwrap();
        let (resumed_resp, initial_dl) = try_resume_single_chunk(&client, resp, &tmp_path, true, 11, None, &never_cancel).await.unwrap();
        assert_eq!(initial_dl, 5);
        assert_eq!(resumed_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        let body = resumed_resp.bytes().await.unwrap();
        assert_eq!(&body[..], b" world");

        // Fresh 200 removes oversize/stale tmp
        let resp2 = send_initial_download_request(&client, &ok_url, None, &never_cancel).await.unwrap();
        tokio::fs::write(&tmp_path, vec![0u8; 50]).await.unwrap();
        let (_, init2) = try_resume_single_chunk(&client, resp2, &tmp_path, true, 11, None, &never_cancel).await.unwrap();
        assert_eq!(init2, 0);
        assert!(!tmp_path.exists());

        server.abort();
    }
}


