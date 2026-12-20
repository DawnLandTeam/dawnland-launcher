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
    if let Ok(cdn_base) = std::env::var("DAWNLAND_E2E_MODRINTH_CDN_BASE") {
        let cdn_base = cdn_base.trim().trim_end_matches('/');
        if !cdn_base.is_empty() && task.url.starts_with("https://cdn.modrinth.com/") {
            let suffix = task.url.trim_start_matches("https://cdn.modrinth.com");
            task.url = format!("{}{}", cdn_base, suffix);
            task.hash = None;
        }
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

    // Hash or size check for existing file
    if dest_path.exists() {
        if let Some(expected_hash) = &task.hash {
            let dest_path_clone = dest_path.clone();
            if let Ok(actual_hash) = tokio::task::spawn_blocking(move || compute_sha1_sync(&dest_path_clone))
                .await
                .map_err(|e| e.to_string())?
            {
                if actual_hash.eq_ignore_ascii_case(expected_hash) {
                    return Ok(());
                } else {
                    let _ = tokio::fs::remove_file(&dest_path).await;
                }
            }
        } else if let Some(expected_size) = task.expected_size {
            if let Ok(metadata) = tokio::fs::metadata(&dest_path).await {
                if metadata.len() == expected_size {
                    return Ok(());
                } else {
                    let _ = tokio::fs::remove_file(&dest_path).await;
                }
            }
        }
    }

    let settings = crate::core::settings::get_launcher_settings_sync();
    let mut cache_path = None;
    let mut _cache_lock = None;
    
    let instances_dir = crate::core::mojang::get_minecraft_base().join("versions");
    let is_cachable = if let Ok(rel_path) = dest_path.strip_prefix(&instances_dir) {
        let mut components = rel_path.components();
        let _instance_name = components.next();
        if let Some(category_comp) = components.next() {
            let name = category_comp.as_os_str().to_string_lossy().to_lowercase();
            name == "mods" || name == "resourcepacks" || name == "shaderpacks" || name == "datapacks"
        } else {
            false
        }
    } else {
        false
    };

    if settings.enable_global_mod_cache && is_cachable {
        if let Some(expected_hash) = &task.hash {
            if expected_hash.len() >= 2 && expected_hash.chars().all(|c| c.is_ascii_hexdigit()) {
                let hash_lower = expected_hash.to_lowercase();
                _cache_lock = Some(get_download_lock(&hash_lower).await.lock_owned().await);

                let prefix = &hash_lower[0..2];
                let cache_dir = crate::core::mojang::get_dawnland_dir().join("pools").join("objects").join(prefix);
                let _ = tokio::fs::create_dir_all(&cache_dir).await;
                cache_path = Some(cache_dir.join(&hash_lower));
            }
            if let Some(c_path) = cache_path.as_ref() {
            
            if c_path.exists() {
                let mut size_ok = true;
                if let Some(expected_size) = task.expected_size {
                    size_ok = tokio::fs::metadata(&c_path)
                        .await
                        .map(|m| m.len() == expected_size)
                        .unwrap_or(false);
                }
                
                let mut hash_ok = true;
                if size_ok {
                    let c_path_clone = c_path.clone();
                    if let Ok(actual_hash) = tokio::task::spawn_blocking(move || compute_sha1_sync(&c_path_clone))
                        .await
                        .unwrap_or_else(|_| Err("Panic".to_string()))
                    {
                        if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                            tracing::warn!("Global cache hash mismatch for {}. Deleting corrupted cache.", c_path.display());
                            let _ = tokio::fs::remove_file(&c_path).await;
                            hash_ok = false;
                        }
                    } else {
                        hash_ok = false;
                    }
                }

                if size_ok && hash_ok {
                    let _ = tokio::fs::remove_file(&dest_path).await;
                    if let Err(e) = tokio::fs::hard_link(&c_path, &dest_path).await {
                        tracing::warn!("Global cache hard link failed (Error: {}). Falling back to copy: {} -> {}", e, c_path.display(), dest_path.display());
                        if let Err(copy_err) = tokio::fs::copy(&c_path, &dest_path).await {
                            tracing::warn!("Global cache copy failed: {}", copy_err);
                            let _ = tokio::fs::remove_file(&dest_path).await;
                            size_ok = false; // Fallthrough to download
                        }
                    } else {
                        tracing::trace!("Global cache hit (hard link): {} -> {}", c_path.display(), dest_path.display());
                    }
                    
                    if size_ok {
                        return Ok(());
                    }
                }
            }
            }
        }
    }

    if is_cancelled() {
        return Err("Cancelled".to_string());
    }

    let mut req = client.get(&task.url);
    if let Ok(parsed_url) = reqwest::Url::parse(&task.url) {
        if let Some(host) = parsed_url.host_str() {
            if host == "forgecdn.net" || host.ends_with(".forgecdn.net") {
                if let Some(key) = crate::core::curseforge::CURSE_API_KEY.get() {
                    req = req.header("x-api-key", key);
                }
            }
        }
    }

    // Step 1: Initial request to get headers
    let req_clone = match req.try_clone() {
        Some(r) => r,
        None => return Err("Request body cannot be cloned".to_string()),
    };
    let response = match await_cancellable(req_clone.send(), cancel_token.as_ref(), &is_cancelled).await? {
        Ok(resp) => resp,
        Err(e) => {
            if is_cancelled() {
                return Err("Cancelled".to_string());
            }
            tracing::debug!("Failed to connect to {}: {}", task.url, e);
            return Err(format!("Request failed: {}", e));
        }
    };

    let mut response = if !response.status().is_success() {
        if task.url.contains("bmclapi2.bangbang93.com") {
            let fallbacks = get_bmclapi_fallbacks(&task.url);
            let mut fallback_success = false;
            let mut fallback_resp = response;
            for fallback_url in fallbacks {
                let fallback_res = await_cancellable(
                    client.get(&fallback_url).send(),
                    cancel_token.as_ref(),
                    &is_cancelled,
                )
                .await?;
                if let Ok(resp) = fallback_res {
                    if resp.status().is_success() {
                        fallback_resp = resp;
                        fallback_success = true;
                        break;
                    }
                }
            }
            if !fallback_success {
                tracing::debug!("HTTP Error for {}: {} (Fallbacks failed)", task.url, fallback_resp.status());
                return Err(format!("HTTP error: {} (Fallbacks failed)", fallback_resp.status()));
            }
            fallback_resp
        } else {
            tracing::debug!("HTTP Error for {}: {}", task.url, response.status());
            return Err(format!("HTTP error: {}", response.status()));
        }
    } else {
        response
    };

    let total_size = response.content_length().unwrap_or(0);
    let accept_ranges = response.headers().get(reqwest::header::ACCEPT_RANGES).map(|v| v.to_str().unwrap_or("")) == Some("bytes")
        || task.url.contains("forgecdn.net")
        || task.url.contains("modrinth.com")
        || task.url.contains("github.com")
        || task.url.contains("githubusercontent.com")
        || task.url.contains("bangbang93.com")
        || task.url.contains("mojang.com")
        || task.url.contains("minecraft.net");

    let chunk_count = if accept_ranges && total_size > 0 {
        let mb = total_size / (1024 * 1024);
        if mb <= 50 { 1 }
        else if mb <= 100 { 4 }
        else if mb <= 500 { 8 }
        else if mb <= 1024 { 16 }
        else { 32 }
    } else {
        1
    };

    let file_name = dest_path.file_name().unwrap_or_default().to_string_lossy();
    let target_path = if let Some(c_path) = cache_path.as_ref() { c_path.clone() } else { dest_path.clone() };
    let target_file_name = target_path.file_name().unwrap_or_default().to_string_lossy();
    let tmp_path = target_path.with_file_name(format!("{}.tmp", target_file_name));

    // Support small file resume
    let mut initial_downloaded = 0;
    if chunk_count == 1 {
        if let Ok(meta) = tokio::fs::metadata(&tmp_path).await {
            initial_downloaded = meta.len();
            if initial_downloaded > 0 && accept_ranges && initial_downloaded < total_size {
                // We drop the initial response and create a new range request
                let url = response.url().clone();
                drop(response);
                let mut range_req = client.get(url.clone()).header("Range", format!("bytes={}-", initial_downloaded));
                if let Some(host) = url.host_str() {
                    if host == "forgecdn.net" || host.ends_with(".forgecdn.net") {
                        if let Some(key) = crate::core::curseforge::CURSE_API_KEY.get() {
                            range_req = range_req.header("x-api-key", key);
                        }
                    }
                }
                let range_resp = await_cancellable(range_req.send(), cancel_token.as_ref(), &is_cancelled)
                    .await?
                    .map_err(|e| format!("Range request failed: {}", e))?;
                if range_resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                    response = range_resp;
                } else {
                    initial_downloaded = 0;
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    let mut fallback_req = client.get(url.clone());
                    if let Some(host) = url.host_str() {
                        if host == "forgecdn.net" || host.ends_with(".forgecdn.net") {
                            if let Some(key) = crate::core::curseforge::CURSE_API_KEY.get() {
                                fallback_req = fallback_req.header("x-api-key", key);
                            }
                        }
                    }
                    response = await_cancellable(fallback_req.send(), cancel_token.as_ref(), &is_cancelled)
                        .await?
                        .map_err(|e| e.to_string())?;
                }
            } else {
                initial_downloaded = 0;
                let _ = tokio::fs::remove_file(&tmp_path).await;
            }
        }
    }

    if chunk_count > 1 {
        let final_url = response.url().to_string();
        drop(response); // Cancel the sequential download body stream
        let chunk_size = total_size / chunk_count;
        let mut parts = vec![];
        let mut ranges = vec![];

        for i in 0..chunk_count {
            let start = i * chunk_size;
            let end = if i == chunk_count - 1 { total_size - 1 } else { (i + 1) * chunk_size - 1 };
            parts.push(target_path.with_file_name(format!("{}.tmp.part{}", target_file_name, i)));
            ranges.push((start, end));
        }

        let task_downloaded = Arc::new(AtomicU64::new(0));
        let mut spawn_handles = vec![];

        // Ensure not too many simultaneous connections globally by limiting inside chunk logic.
        // Actually, we can use an inner semaphore to avoid overwhelming the network with 32 connections per file.
        let inner_sem = Arc::new(Semaphore::new(4));

        // Pre-check parts and calculate already downloaded
        let mut initial_dl = 0;
        for i in 0..chunk_count as usize {
            if let Ok(meta) = tokio::fs::metadata(&parts[i]).await {
                let size = meta.len();
                let expected = ranges[i].1 - ranges[i].0 + 1;
                if size == expected {
                    initial_dl += expected;
                } else if size < expected {
                    initial_dl += size;
                }
            }
        }
        task_downloaded.store(initial_dl, Ordering::Relaxed);

        let last_emit_time_global = Arc::new(tokio::sync::Mutex::new(std::time::Instant::now()));
        let speed_tracker_global = Arc::new(tokio::sync::Mutex::new(SpeedTracker::new(initial_dl)));
        
        let client_clone = client.clone();
        let target_url = final_url;

        for i in 0..chunk_count as usize {
            let part_path = parts[i].clone();
            let (start, end) = ranges[i];
            let client = client_clone.clone();
            let url = target_url.clone();
            let app = app_handle.clone();
            let task_id = task.id.clone();
            let file_name_clone = file_name.to_string();
            let global_dl = task_downloaded.clone();
            let add_global_dl = add_global_downloaded.clone();
            let last_emit_time_global = last_emit_time_global.clone();
            let speed_tracker_global = speed_tracker_global.clone();
            let inner_sem = inner_sem.clone();

            let is_cancelled_clone = is_cancelled.clone();
            let cancel_token_chunk = cancel_token.clone();

            
            let h = tokio::spawn(async move {
                let _permit = inner_sem.acquire().await.unwrap();
                if is_cancelled_clone() { return Err("Cancelled".to_string()); }

                let expected_size = end - start + 1;
                let mut current_start = start;
                let mut append = false;

                if let Ok(meta) = tokio::fs::metadata(&part_path).await {
                    let size = meta.len();
                    if size == expected_size {
                        return Ok(()); // Already done
                    } else if size < expected_size {
                        current_start = start + size;
                        append = true;
                    } else {
                        let _ = tokio::fs::remove_file(&part_path).await;
                    }
                }

                let mut req = client.get(&url).header("Range", format!("bytes={}-{}", current_start, end));
                if let Ok(parsed_url) = reqwest::Url::parse(&url) {
                    if let Some(host) = parsed_url.host_str() {
                        if host == "forgecdn.net" || host.ends_with(".forgecdn.net") {
                            if let Some(key) = crate::core::curseforge::CURSE_API_KEY.get() {
                                req = req.header("x-api-key", key);
                            }
                        }
                    }
                }
                let mut resp = await_cancellable(req.send(), cancel_token_chunk.as_ref(), &is_cancelled_clone)
                    .await?
                    .map_err(|e| e.to_string())?;
                
                // Safety check: if server ignores Range and returns 200 OK with the full file,
                // we should abort to prevent downloading the whole file N times.
                if resp.status() == reqwest::StatusCode::OK && expected_size < total_size {
                    return Err("Server ignored Range header and returned full file".to_string());
                }
                
                if !resp.status().is_success() {
                    return Err(format!("Chunk error: {}", resp.status()));
                }

                let mut file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(append)
                    .truncate(!append)
                    .open(&part_path)
                    .await
                    .map_err(|e| e.to_string())?;

                let mut stream = resp.bytes_stream();
                loop {
                    let next_chunk = match await_cancellable(
                        stream.next(),
                        cancel_token_chunk.as_ref(),
                        &is_cancelled_clone,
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
                        if is_cancelled_clone() {
                            "Cancelled".to_string()
                        } else {
                            e.to_string()
                        }
                    })?;
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                    
                    let chunk_len = chunk.len() as u64;
                    global_dl.fetch_add(chunk_len, Ordering::Relaxed);
                    add_global_dl(chunk_len);

                    // Throttle emit
                    let mut emit_time = last_emit_time_global.lock().await;
                    let current_total = global_dl.load(Ordering::Relaxed);
                    let mut tracker = speed_tracker_global.lock().await;
                    emit_progress_throttled(
                        &app,
                        &task_id,
                        &file_name_clone,
                        current_total,
                        total_size,
                        &mut emit_time,
                        &mut tracker,
                    );
                }
                file.flush().await.map_err(|e| e.to_string())?;
                Ok(())
            });
            spawn_handles.push(h);
        }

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
            for part in &parts {
                let _ = tokio::fs::remove_file(part).await;
            }
            if is_cancelled() {
                return Err("Cancelled".to_string());
            }
            return Err(err);
        }

        // Merge parts
        let merge_res = async {
            let mut final_file = File::create(&tmp_path).await.map_err(|e| e.to_string())?;
            for part in &parts {
                let mut part_file = File::open(part).await.map_err(|e| e.to_string())?;
                tokio::io::copy(&mut part_file, &mut final_file).await.map_err(|e| e.to_string())?;
            }
            final_file.flush().await.map_err(|e| e.to_string())?;
            drop(final_file);

            if total_size > 0 {
                let metadata = tokio::fs::metadata(&tmp_path)
                    .await
                    .map_err(|e| e.to_string())?;

                if metadata.len() != total_size {
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    return Err(format!(
                        "downloaded size mismatch: expected {}, got {}",
                        total_size,
                        metadata.len()
                    ));
                }
            }
            Ok::<(), String>(())
        }.await;

        for part in &parts {
            let _ = tokio::fs::remove_file(part).await;
        }

        merge_res?;

        if let Some(expected_hash) = &task.hash {
            let tmp_path_clone = tmp_path.clone();
            if let Ok(actual_hash) = tokio::task::spawn_blocking(move || compute_sha1_sync(&tmp_path_clone))
                .await
                .unwrap_or_else(|_| Err("Panic".to_string()))
            {
                if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    return Err(format!(
                        "downloaded hash mismatch: expected {}, got {}",
                        expected_hash, actual_hash
                    ));
                }
            } else {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err("Failed to compute hash for downloaded file".to_string());
            }
        }

        if let Err(e) = tokio::fs::rename(&tmp_path, &target_path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(format!("Failed to finalize file: {}", e));
        }

        if target_path != dest_path {
            let _ = tokio::fs::remove_file(&dest_path).await;
            if let Err(e) = tokio::fs::hard_link(&target_path, &dest_path).await {
                tracing::warn!("Failed to hard link from cache (Error: {}). Falling back to copy.", e);
                if let Err(copy_err) = tokio::fs::copy(&target_path, &dest_path).await {
                    return Err(format!("Failed to copy from cache: {}", copy_err));
                }
            }
        }

        tracing::trace!("Chunked download completed: {}", task.dest_path);
        return Ok(());
    }

    // Sequential fallback
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(initial_downloaded > 0)
        .truncate(initial_downloaded == 0)
        .open(&tmp_path)
        .await
        .map_err(|e| e.to_string())?;

    let mut stream = response.bytes_stream();
    let mut downloaded: u64 = initial_downloaded;
    let mut last_emit_time = std::time::Instant::now();
    let mut speed_tracker = SpeedTracker::new(initial_downloaded);

    loop {
        let next_chunk = match await_cancellable(stream.next(), cancel_token.as_ref(), &is_cancelled).await {
            Ok(item) => item,
            Err(cancel_err) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(cancel_err);
            }
        };
        let Some(chunk_result) = next_chunk else {
            break;
        };

        match chunk_result {
            Ok(chunk) => {
                file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                downloaded += chunk.len() as u64;
                add_global_downloaded(chunk.len() as u64);

                emit_progress_throttled(
                    &app_handle,
                    &task.id,
                    &file_name,
                    downloaded,
                    total_size,
                    &mut last_emit_time,
                    &mut speed_tracker,
                );
            }
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                if is_cancelled() {
                    return Err("Cancelled".to_string());
                }
                return Err(format!("Stream error: {}", e));
            }
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    if total_size > 0 {
        let metadata = tokio::fs::metadata(&tmp_path)
            .await
            .map_err(|e| e.to_string())?;

        if metadata.len() != total_size {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(format!(
                "downloaded size mismatch: expected {}, got {}",
                total_size,
                metadata.len()
            ));
        }
    }

    if let Some(expected_hash) = &task.hash {
        let tmp_path_clone = tmp_path.clone();
        if let Ok(actual_hash) = tokio::task::spawn_blocking(move || compute_sha1_sync(&tmp_path_clone))
            .await
            .unwrap_or_else(|_| Err("Panic".to_string()))
        {
            if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(format!(
                    "downloaded hash mismatch: expected {}, got {}",
                    expected_hash, actual_hash
                ));
            }
        } else {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err("Failed to compute hash for downloaded file".to_string());
        }
    }

    if let Err(e) = tokio::fs::rename(&tmp_path, &target_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(format!("Failed to finalize file: {}", e));
    }

    if target_path != dest_path {
        let _ = tokio::fs::remove_file(&dest_path).await;
        if let Err(e) = tokio::fs::hard_link(&target_path, &dest_path).await {
            tracing::warn!("Failed to hard link from cache (Error: {}). Falling back to copy.", e);
            if let Err(copy_err) = tokio::fs::copy(&target_path, &dest_path).await {
                return Err(format!("Failed to copy from cache: {}", copy_err));
            }
        }
    }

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
}


