use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Local, NaiveDateTime, TimeZone};
use image::codecs::jpeg::JpegEncoder;
use image::{ImageDecoder, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;
use tokio::sync::Semaphore;
use tokio_rusqlite::Connection;

use crate::core::background::{apply_trusted_background_file, LauncherBackgroundState};
use crate::core::fs_utils::{
    copy_file_atomic, is_safe_or_existing_instance_id, is_safe_single_name, write_file_atomic,
    FsError,
};
use crate::core::mojang::get_minecraft_base;
use crate::error::{AppError, DawnlandError};
use crate::logger::redact::redact_user_paths;

const SUPPORTED_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const THUMB_MAX_DIMENSION: u32 = 480;
const THUMB_JPEG_QUALITY: u8 = 82;
const MAX_DECODE_DIMENSION: u32 = 16_384;
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const ORPHAN_THUMB_GRACE_SECS: u64 = 60;

static THUMB_SEMAPHORE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));
static EXPORT_PICKER_OPEN: AtomicBool = AtomicBool::new(false);

struct ExportPickerGuard;

impl Drop for ExportPickerGuard {
    fn drop(&mut self) {
        EXPORT_PICKER_OPEN.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotItem {
    pub id: String,
    pub instance_id: String,
    pub filename: String,
    pub file_path: String,
    pub thumbnail_path: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub size: u64,
    pub modified_at: u64,
    pub taken_at: u64,
    pub is_favorite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotRef {
    pub instance_id: String,
    pub filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotOpError {
    pub instance_id: String,
    pub filename: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteScreenshotsResult {
    pub deleted: Vec<ScreenshotRef>,
    pub failed: Vec<ScreenshotOpError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExportScreenshotsResult {
    pub cancelled: bool,
    pub exported_count: usize,
    pub failed: Vec<ScreenshotOpError>,
    pub target_dir: Option<String>,
}

#[derive(Clone)]
pub struct ScreenshotsDb {
    conn: Connection,
}

impl ScreenshotsDb {
    pub async fn new(db_path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create screenshots DB parent directory: {e}"))?;
        }

        let conn = Connection::open(db_path)
            .await
            .map_err(|e| e.to_string())?;

        conn.call(|conn| -> rusqlite::Result<()> {
            conn.execute_batch(
                "PRAGMA busy_timeout = 5000;
                 CREATE TABLE IF NOT EXISTS screenshot_favorites (
                    instance_id TEXT NOT NULL,
                    filename TEXT NOT NULL,
                    favorited_at INTEGER NOT NULL,
                    PRIMARY KEY (instance_id, filename)
                 );
                 CREATE INDEX IF NOT EXISTS idx_screenshot_favorites_instance
                    ON screenshot_favorites (instance_id);",
            )?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;

        Ok(Self { conn })
    }

    pub async fn list_favorites(
        &self,
        instance_id: Option<String>,
    ) -> Result<HashSet<(String, String)>, String> {
        self.conn
            .call(move |conn| -> rusqlite::Result<HashSet<(String, String)>> {
                let mut out = HashSet::new();
                if let Some(inst) = instance_id {
                    let mut stmt = conn.prepare(
                        "SELECT instance_id, filename FROM screenshot_favorites WHERE instance_id = ?1",
                    )?;
                    let mut rows = stmt.query(rusqlite::params![inst])?;
                    while let Some(row) = rows.next()? {
                        out.insert((row.get(0)?, row.get(1)?));
                    }
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT instance_id, filename FROM screenshot_favorites",
                    )?;
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        out.insert((row.get(0)?, row.get(1)?));
                    }
                }
                Ok(out)
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn set_favorite(
        &self,
        instance_id: String,
        filename: String,
        favorite: bool,
    ) -> Result<bool, String> {
        let now = now_epoch_millis() as i64;
        self.conn
            .call(move |conn| -> rusqlite::Result<bool> {
                if favorite {
                    conn.execute(
                        "INSERT INTO screenshot_favorites (instance_id, filename, favorited_at)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(instance_id, filename) DO UPDATE SET
                            favorited_at = excluded.favorited_at",
                        rusqlite::params![instance_id, filename, now],
                    )?;
                    Ok(true)
                } else {
                    conn.execute(
                        "DELETE FROM screenshot_favorites WHERE instance_id = ?1 AND filename = ?2",
                        rusqlite::params![instance_id, filename],
                    )?;
                    Ok(false)
                }
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn rename_screenshot(
        &self,
        instance_id: String,
        old_filename: String,
        new_filename: String,
    ) -> Result<(), String> {
        if old_filename == new_filename {
            return Ok(());
        }
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                let tx = conn.transaction()?;
                let existing: Option<i64> = tx
                    .query_row(
                        "SELECT favorited_at FROM screenshot_favorites WHERE instance_id = ?1 AND filename = ?2",
                        rusqlite::params![&instance_id, &old_filename],
                        |row| row.get(0),
                    )
                    .ok();

                if let Some(favorited_at) = existing {
                    tx.execute(
                        "DELETE FROM screenshot_favorites WHERE instance_id = ?1 AND filename = ?2",
                        rusqlite::params![&instance_id, &old_filename],
                    )?;
                    tx.execute(
                        "INSERT INTO screenshot_favorites (instance_id, filename, favorited_at)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(instance_id, filename) DO UPDATE SET
                            favorited_at = excluded.favorited_at",
                        rusqlite::params![&instance_id, &new_filename, favorited_at],
                    )?;
                }

                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn delete_screenshots(&self, items: Vec<(String, String)>) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                let tx = conn.transaction()?;
                {
                    let mut stmt = tx.prepare(
                        "DELETE FROM screenshot_favorites WHERE instance_id = ?1 AND filename = ?2",
                    )?;
                    for (instance_id, filename) in items {
                        stmt.execute(rusqlite::params![instance_id, filename])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn rename_instance(&self, old_id: String, new_id: String) -> Result<(), String> {
        if old_id == new_id {
            return Ok(());
        }
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO screenshot_favorites (instance_id, filename, favorited_at)
                     SELECT ?2, filename, favorited_at FROM screenshot_favorites WHERE instance_id = ?1
                     ON CONFLICT(instance_id, filename) DO UPDATE SET
                        favorited_at = MAX(screenshot_favorites.favorited_at, excluded.favorited_at)",
                    rusqlite::params![&old_id, &new_id],
                )?;
                tx.execute(
                    "DELETE FROM screenshot_favorites WHERE instance_id = ?1",
                    rusqlite::params![&old_id],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn delete_instance(&self, instance_id: String) -> Result<(), String> {
        self.conn
            .call(move |conn| -> rusqlite::Result<()> {
                conn.execute(
                    "DELETE FROM screenshot_favorites WHERE instance_id = ?1",
                    rusqlite::params![instance_id],
                )?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }

    /// Checkpoint WAL and compact the database file on disk.
    pub async fn vacuum(&self) -> Result<(), String> {
        self.conn
            .call(|conn| -> rusqlite::Result<()> {
                conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }
}

fn now_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn system_time_to_millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn is_supported_screenshot_extension(filename: &str) -> bool {
    Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| SUPPORTED_EXTENSIONS.contains(&ext.as_str()))
}

pub fn get_thumbnail_cache_dir(base_dir: &Path) -> PathBuf {
    base_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".dawnland")
        .join("cache")
        .join("screenshot_thumbs")
}

pub fn compute_thumbnail_filename(
    instance_id: &str,
    filename: &str,
    modified_at: u64,
    size: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(instance_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(filename.as_bytes());
    hasher.update(b"\0");
    hasher.update(modified_at.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(size.to_string().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{}.jpg", &digest[..32])
}

/// Parses Minecraft's default screenshot timestamp prefix `YYYY-MM-DD_HH.MM.SS`
/// (with optional `_<n>` suffix) as local wall-clock time in epoch milliseconds.
pub fn parse_minecraft_screenshot_timestamp(filename: &str) -> Option<u64> {
    let stem = Path::new(filename).file_stem()?.to_str()?;
    let prefix = stem.get(0..19)?;
    if stem.len() > 19 {
        let rest = &stem[19..];
        let suffix = rest.strip_prefix('_')?;
        if suffix.is_empty() || !suffix.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }

    let naive = NaiveDateTime::parse_from_str(prefix, "%Y-%m-%d_%H.%M.%S").ok()?;
    let local_dt = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())?;
    u64::try_from(local_dt.timestamp_millis()).ok()
}

fn screenshot_decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

fn read_image_dimensions_sync(path: &Path) -> Option<(u32, u32)> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let _ = decoder.set_limits(screenshot_decode_limits());
    let (w, h) = decoder.dimensions();
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

async fn resolve_screenshot_path_in_base(
    base_dir: &Path,
    instance_id: &str,
    filename: &str,
) -> Result<(PathBuf, PathBuf), DawnlandError> {
    let versions_dir = base_dir.join("versions");
    if !is_safe_or_existing_instance_id(instance_id, &versions_dir).await {
        return Err(DawnlandError::InstanceNotFound(format!(
            "Invalid instance ID: {instance_id}"
        )));
    }
    if !is_safe_single_name(filename) || !is_supported_screenshot_extension(filename) {
        return Err(DawnlandError::InvalidImageFormat(format!(
            "Invalid or unsupported screenshot filename: {filename}"
        )));
    }

    let screenshots_dir = versions_dir.join(instance_id).join("screenshots");
    let file_path = screenshots_dir.join(filename);

    let meta = tokio::fs::metadata(&file_path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            DawnlandError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("Screenshot not found: {filename}"),
            ))
        } else {
            DawnlandError::Io(e)
        }
    })?;

    if !meta.is_file() {
        return Err(DawnlandError::InvalidImageFormat(format!(
            "Screenshot path is not a regular file: {filename}"
        )));
    }

    if let (Ok(canon_dir), Ok(canon_file)) = (
        tokio::fs::canonicalize(&screenshots_dir).await,
        tokio::fs::canonicalize(&file_path).await,
    ) {
        if canon_file.parent() != Some(canon_dir.as_path()) {
            return Err(DawnlandError::InvalidImageFormat(
                "Screenshot symlink points outside instance screenshots directory".to_string(),
            ));
        }
    }

    Ok((screenshots_dir, file_path))
}

async fn build_screenshot_item(
    instance_id: &str,
    filename: &str,
    file_path: &Path,
    thumbs_dir: &Path,
    is_favorite: bool,
) -> Result<ScreenshotItem, DawnlandError> {
    let meta = tokio::fs::metadata(file_path).await?;
    let size = meta.len();
    let modified_at = meta
        .modified()
        .map(system_time_to_millis)
        .unwrap_or_else(|_| now_epoch_millis());
    let taken_at = parse_minecraft_screenshot_timestamp(filename).unwrap_or(modified_at);

    let thumb_name = compute_thumbnail_filename(instance_id, filename, modified_at, size);
    let thumb_path = thumbs_dir.join(&thumb_name);
    let thumbnail_path = if tokio::fs::try_exists(&thumb_path).await.unwrap_or(false) {
        Some(thumb_path.to_string_lossy().to_string())
    } else {
        None
    };

    let path_for_dims = file_path.to_path_buf();
    let dims = tokio::task::spawn_blocking(move || read_image_dimensions_sync(&path_for_dims))
        .await
        .ok()
        .flatten();

    Ok(ScreenshotItem {
        id: format!("{instance_id}/{filename}"),
        instance_id: instance_id.to_string(),
        filename: filename.to_string(),
        file_path: file_path.to_string_lossy().to_string(),
        thumbnail_path,
        width: dims.map(|(w, _)| w),
        height: dims.map(|(_, h)| h),
        size,
        modified_at,
        taken_at,
        is_favorite,
    })
}

type ScreenshotCandidate = (String, PathBuf, u64, u64, bool);

async fn is_screenshot_inside_dir(screenshots_dir: &Path, path: &Path) -> bool {
    if let (Ok(canon_dir), Ok(canon_file)) = (
        tokio::fs::canonicalize(screenshots_dir).await,
        tokio::fs::canonicalize(path).await,
    ) {
        return canon_file.parent() == Some(canon_dir.as_path());
    }
    true
}

async fn collect_screenshot_candidates(
    screenshots_dir: &Path,
    instance_id: &str,
    favorites: &HashSet<(String, String)>,
) -> Result<Vec<ScreenshotCandidate>, DawnlandError> {
    let mut entries = tokio::fs::read_dir(screenshots_dir).await?;
    let mut candidates = Vec::new();

    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_safe_single_name(&name) || !is_supported_screenshot_extension(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let path = entry.path();
        if !is_screenshot_inside_dir(screenshots_dir, &path).await {
            continue;
        }
        let size = meta.len();
        let modified_at = meta
            .modified()
            .map(system_time_to_millis)
            .unwrap_or_else(|_| now_epoch_millis());
        let is_fav = favorites.contains(&(instance_id.to_string(), name.clone()));
        candidates.push((name, path, size, modified_at, is_fav));
    }

    Ok(candidates)
}

async fn assemble_screenshot_items(
    thumbs_dir: &Path,
    instance_id: &str,
    candidates: Vec<ScreenshotCandidate>,
) -> Vec<ScreenshotItem> {
    // Batch header-only dimension reads in a single blocking worker per instance
    // to minimize spawn_blocking overhead when scanning hundreds of screenshots.
    let paths_for_dims: Vec<PathBuf> = candidates.iter().map(|(_, p, _, _, _)| p.clone()).collect();
    let dims_list = tokio::task::spawn_blocking(move || {
        paths_for_dims
            .into_iter()
            .map(|p| read_image_dimensions_sync(&p))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_else(|_| vec![None; candidates.len()]);

    let mut items = Vec::with_capacity(candidates.len());
    for ((filename, file_path, size, modified_at, is_favorite), dims) in
        candidates.into_iter().zip(dims_list)
    {
        let taken_at = parse_minecraft_screenshot_timestamp(&filename).unwrap_or(modified_at);
        let thumb_name = compute_thumbnail_filename(instance_id, &filename, modified_at, size);
        let thumb_path = thumbs_dir.join(&thumb_name);
        let thumbnail_path = tokio::fs::try_exists(&thumb_path)
            .await
            .unwrap_or(false)
            .then(|| thumb_path.to_string_lossy().to_string());

        items.push(ScreenshotItem {
            id: format!("{instance_id}/{filename}"),
            instance_id: instance_id.to_string(),
            filename,
            file_path: file_path.to_string_lossy().to_string(),
            thumbnail_path,
            width: dims.map(|(w, _)| w),
            height: dims.map(|(_, h)| h),
            size,
            modified_at,
            taken_at,
            is_favorite,
        });
    }
    items
}

async fn scan_instance_screenshots_in_base(
    base_dir: &Path,
    thumbs_dir: &Path,
    instance_id: &str,
    favorites: &HashSet<(String, String)>,
) -> Result<(Option<PathBuf>, Vec<ScreenshotItem>), DawnlandError> {
    let screenshots_dir = base_dir
        .join("versions")
        .join(instance_id)
        .join("screenshots");

    if !tokio::fs::try_exists(&screenshots_dir).await.unwrap_or(false) {
        return Ok((None, Vec::new()));
    }
    let Ok(dir_meta) = tokio::fs::metadata(&screenshots_dir).await else {
        return Ok((None, Vec::new()));
    };
    if !dir_meta.is_dir() {
        return Ok((None, Vec::new()));
    }

    let candidates = collect_screenshot_candidates(&screenshots_dir, instance_id, favorites).await?;
    if candidates.is_empty() {
        return Ok((Some(screenshots_dir), Vec::new()));
    }
    let items = assemble_screenshot_items(thumbs_dir, instance_id, candidates).await;
    Ok((Some(screenshots_dir), items))
}

async fn cleanup_orphan_thumbnails(thumbs_dir: &Path, active_thumb_names: HashSet<String>) {
    let Ok(mut entries) = tokio::fs::read_dir(thumbs_dir).await else {
        return;
    };
    let now = SystemTime::now();
    let grace = Duration::from_secs(ORPHAN_THUMB_GRACE_SECS);

    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".jpg") || active_thumb_names.contains(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if let Ok(modified) = meta.modified() {
            if let Ok(elapsed) = now.duration_since(modified) {
                if elapsed < grace {
                    continue;
                }
            }
        }
        let _ = tokio::fs::remove_file(entry.path()).await;
    }
}

async fn generate_or_get_thumbnail_in_base(
    base_dir: &Path,
    instance_id: &str,
    filename: &str,
) -> Result<PathBuf, DawnlandError> {
    let (_, file_path) = resolve_screenshot_path_in_base(base_dir, instance_id, filename).await?;
    let meta = tokio::fs::metadata(&file_path).await?;
    let size = meta.len();
    let modified_at = meta
        .modified()
        .map(system_time_to_millis)
        .unwrap_or_else(|_| now_epoch_millis());

    let thumbs_dir = get_thumbnail_cache_dir(base_dir);
    tokio::fs::create_dir_all(&thumbs_dir).await?;
    let thumb_name = compute_thumbnail_filename(instance_id, filename, modified_at, size);
    let thumb_path = thumbs_dir.join(&thumb_name);

    if tokio::fs::try_exists(&thumb_path).await.unwrap_or(false) {
        return Ok(thumb_path);
    }

    let _permit = THUMB_SEMAPHORE
        .acquire()
        .await
        .map_err(|e| DawnlandError::Unknown(format!("Thumbnail semaphore closed: {e}")))?;

    if tokio::fs::try_exists(&thumb_path).await.unwrap_or(false) {
        return Ok(thumb_path);
    }

    let src_for_decode = file_path.clone();
    let encoded_bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, DawnlandError> {
        let mut reader = ImageReader::open(&src_for_decode)?
            .with_guessed_format()
            .map_err(|e| DawnlandError::InvalidImageFormat(format!("Invalid screenshot: {e}")))?;
        reader.limits(screenshot_decode_limits());
        let img = reader.decode().map_err(|e| {
            DawnlandError::InvalidImageFormat(format!("Failed to decode screenshot: {e}"))
        })?;

        let thumb = img.thumbnail(THUMB_MAX_DIMENSION, THUMB_MAX_DIMENSION);
        let rgb = thumb.to_rgb8();
        let mut out = Cursor::new(Vec::new());
        let encoder = JpegEncoder::new_with_quality(&mut out, THUMB_JPEG_QUALITY);
        rgb.write_with_encoder(encoder).map_err(|e| {
            DawnlandError::Unknown(format!("Failed to encode screenshot thumbnail: {e}"))
        })?;
        Ok(out.into_inner())
    })
    .await
    .map_err(|e| DawnlandError::Unknown(format!("Thumbnail task failed: {e}")))??;

    write_file_atomic(&thumb_path, &encoded_bytes)
        .await
        .map_err(|e| match e {
            FsError::Io(io_err) => DawnlandError::Io(io_err),
            other => DawnlandError::Unknown(other.to_string()),
        })?;

    Ok(thumb_path)
}

fn normalize_rename_target(old_filename: &str, new_stem_input: &str) -> Result<String, DawnlandError> {
    let ext = Path::new(old_filename)
        .extension()
        .and_then(|e| e.to_str())
        .ok_or_else(|| DawnlandError::InvalidImageFormat("Missing screenshot extension".to_string()))?;

    let trimmed = new_stem_input.trim();
    if trimmed.is_empty() {
        return Err(DawnlandError::InvalidImageFormat(
            "Screenshot filename cannot be empty".to_string(),
        ));
    }

    let ext_suffix = format!(".{}", ext);
    let stem = trimmed
        .len()
        .checked_sub(ext_suffix.len())
        .filter(|&split_idx| split_idx > 0)
        .and_then(|split_idx| {
            let tail = trimmed.get(split_idx..)?;
            if tail.eq_ignore_ascii_case(&ext_suffix) {
                trimmed.get(..split_idx).map(str::trim_end)
            } else {
                None
            }
        })
        .unwrap_or(trimmed);

    if stem.is_empty() {
        return Err(DawnlandError::InvalidImageFormat(
            "Screenshot filename cannot be empty".to_string(),
        ));
    }

    let candidate = format!("{stem}.{ext}");
    if !is_safe_single_name(&candidate) {
        return Err(DawnlandError::InvalidImageFormat(
            "Screenshot filename contains invalid characters or reserved names".to_string(),
        ));
    }

    Ok(candidate)
}

async fn find_filename_collision(
    screenshots_dir: &Path,
    old_filename: &str,
    new_filename: &str,
) -> Result<bool, DawnlandError> {
    let target_path = screenshots_dir.join(new_filename);
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        if new_filename.eq_ignore_ascii_case(old_filename) {
            return Ok(false);
        }
        let mut entries = tokio::fs::read_dir(screenshots_dir).await?;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let existing = entry.file_name().to_string_lossy().to_string();
            if existing.eq_ignore_ascii_case(new_filename)
                && !existing.eq_ignore_ascii_case(old_filename)
            {
                return Ok(true);
            }
        }
        Ok(false)
    } else {
        if new_filename == old_filename {
            return Ok(false);
        }
        Ok(tokio::fs::try_exists(&target_path).await.unwrap_or(false))
    }
}

async fn rename_screenshot_in_base(
    base_dir: &Path,
    db: &ScreenshotsDb,
    instance_id: &str,
    old_filename: &str,
    new_stem: &str,
) -> Result<ScreenshotItem, DawnlandError> {
    let (screenshots_dir, old_path) =
        resolve_screenshot_path_in_base(base_dir, instance_id, old_filename).await?;
    let thumbs_dir = get_thumbnail_cache_dir(base_dir);
    let new_filename = normalize_rename_target(old_filename, new_stem)?;

    if new_filename == old_filename {
        let favs = db
            .list_favorites(Some(instance_id.to_string()))
            .await
            .unwrap_or_default();
        let is_fav = favs.contains(&(instance_id.to_string(), old_filename.to_string()));
        return build_screenshot_item(instance_id, old_filename, &old_path, &thumbs_dir, is_fav)
            .await;
    }

    if find_filename_collision(&screenshots_dir, old_filename, &new_filename).await? {
        return Err(DawnlandError::InvalidImageFormat(format!(
            "A screenshot named \"{new_filename}\" already exists"
        )));
    }

    let old_meta = tokio::fs::metadata(&old_path).await?;
    let old_size = old_meta.len();
    let old_mtime = old_meta
        .modified()
        .map(system_time_to_millis)
        .unwrap_or_else(|_| now_epoch_millis());
    let old_thumb_path = thumbs_dir.join(compute_thumbnail_filename(
        instance_id,
        old_filename,
        old_mtime,
        old_size,
    ));

    let new_path = screenshots_dir.join(&new_filename);
    let is_case_only = old_filename.eq_ignore_ascii_case(&new_filename);
    if is_case_only {
        let tmp_path = screenshots_dir.join(format!(
            ".dlml_ss_rename_{}",
            uuid::Uuid::new_v4().simple()
        ));
        tokio::fs::rename(&old_path, &tmp_path).await?;
        if let Err(e) = tokio::fs::rename(&tmp_path, &new_path).await {
            let _ = tokio::fs::rename(&tmp_path, &old_path).await;
            return Err(DawnlandError::Io(e));
        }
    } else {
        tokio::fs::rename(&old_path, &new_path).await?;
    }

    if let Err(e) = db
        .rename_screenshot(
            instance_id.to_string(),
            old_filename.to_string(),
            new_filename.clone(),
        )
        .await
    {
        tracing::warn!(
            target: "dawnland_launcher_lib::screenshots",
            "Failed to migrate favorite during screenshot rename ({}/{} -> {}): {}",
            instance_id,
            old_filename,
            new_filename,
            e
        );
    }

    let _ = tokio::fs::remove_file(&old_thumb_path).await;

    let favs = db
        .list_favorites(Some(instance_id.to_string()))
        .await
        .unwrap_or_default();
    let is_fav = favs.contains(&(instance_id.to_string(), new_filename.clone()));
    build_screenshot_item(instance_id, &new_filename, &new_path, &thumbs_dir, is_fav).await
}

async fn delete_screenshots_in_base(
    base_dir: &Path,
    db: &ScreenshotsDb,
    items: Vec<ScreenshotRef>,
) -> DeleteScreenshotsResult {
    let thumbs_dir = get_thumbnail_cache_dir(base_dir);
    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    let mut db_deletes = Vec::new();

    for item in items {
        let resolved =
            resolve_screenshot_path_in_base(base_dir, &item.instance_id, &item.filename).await;
        let path = match resolved {
            Ok((_, p)) => p,
            Err(err) => {
                failed.push(ScreenshotOpError {
                    instance_id: item.instance_id,
                    filename: item.filename,
                    error: err.to_string(),
                });
                continue;
            }
        };

        let thumb_to_remove = match tokio::fs::metadata(&path).await {
            Ok(meta) => {
                let size = meta.len();
                let mtime = meta
                    .modified()
                    .map(system_time_to_millis)
                    .unwrap_or_else(|_| now_epoch_millis());
                Some(thumbs_dir.join(compute_thumbnail_filename(
                    &item.instance_id,
                    &item.filename,
                    mtime,
                    size,
                )))
            }
            Err(_) => None,
        };

        let path_for_trash = path.clone();
        let trash_res = tokio::task::spawn_blocking(move || trash::delete(&path_for_trash)).await;

        match trash_res {
            Ok(Ok(())) => {
                if let Some(tp) = thumb_to_remove {
                    let _ = tokio::fs::remove_file(tp).await;
                }
                db_deletes.push((item.instance_id.clone(), item.filename.clone()));
                deleted.push(item);
            }
            Ok(Err(err)) => {
                failed.push(ScreenshotOpError {
                    instance_id: item.instance_id,
                    filename: item.filename,
                    error: format!("Failed to move screenshot to trash: {err}"),
                });
            }
            Err(err) => {
                failed.push(ScreenshotOpError {
                    instance_id: item.instance_id,
                    filename: item.filename,
                    error: format!("Trash task error: {err}"),
                });
            }
        }
    }

    if !db_deletes.is_empty() {
        if let Err(e) = db.delete_screenshots(db_deletes).await {
            tracing::warn!(
                target: "dawnland_launcher_lib::screenshots",
                "Failed to clean up deleted screenshot favorites: {}",
                e
            );
        }
    }

    DeleteScreenshotsResult { deleted, failed }
}

fn sanitize_filename_prefix(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ', '_']);
    if trimmed.is_empty() {
        "instance".to_string()
    } else {
        trimmed.to_string()
    }
}

fn export_name_key(name: &str) -> String {
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

fn allocate_numbered_export_name(
    base_stem: &str,
    ext: &str,
    used_names: &mut HashSet<String>,
) -> String {
    let mut idx = 1usize;
    loop {
        let candidate = format!("{base_stem} ({idx}).{ext}");
        let key = export_name_key(&candidate);
        if used_names.insert(key) {
            return candidate;
        }
        idx += 1;
    }
}

pub fn resolve_export_filename(
    target_dir: &Path,
    instance_id: &str,
    filename: &str,
    multi_instance: bool,
    used_names: &mut HashSet<String>,
) -> PathBuf {
    if used_names.insert(export_name_key(filename)) {
        return target_dir.join(filename);
    }

    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("screenshot");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");

    let base_stem = if multi_instance {
        let inst_prefix = sanitize_filename_prefix(instance_id);
        let prefixed = format!("{inst_prefix}_{stem}.{ext}");
        if used_names.insert(export_name_key(&prefixed)) {
            return target_dir.join(prefixed);
        }
        format!("{inst_prefix}_{stem}")
    } else {
        stem.to_string()
    };

    target_dir.join(allocate_numbered_export_name(&base_stem, ext, used_names))
}

async fn scan_all_instance_screenshots(
    base_dir: &Path,
    thumbs_dir: &Path,
    versions_dir: &Path,
    favorites: &HashSet<(String, String)>,
    authorized_dirs: &mut Vec<PathBuf>,
    items: &mut Vec<ScreenshotItem>,
) -> Result<(), DawnlandError> {
    if !tokio::fs::try_exists(versions_dir).await.unwrap_or(false) {
        return Ok(());
    }
    let mut entries = tokio::fs::read_dir(versions_dir).await?;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let inst_name = entry.file_name().to_string_lossy().to_string();
        let is_dir = entry.metadata().await.is_ok_and(|meta| meta.is_dir());
        if !is_dir || !is_safe_or_existing_instance_id(&inst_name, versions_dir).await {
            continue;
        }
        match scan_instance_screenshots_in_base(base_dir, thumbs_dir, &inst_name, favorites).await {
            Ok((maybe_dir, mut inst_items)) => {
                if let Some(d) = maybe_dir {
                    authorized_dirs.push(d);
                }
                items.append(&mut inst_items);
            }
            Err(err) => {
                tracing::warn!(
                    target: "dawnland_launcher_lib::screenshots",
                    "Failed to scan screenshots for instance {}: {}",
                    inst_name,
                    err
                );
            }
        }
    }
    Ok(())
}

async fn list_screenshots_in_base(
    base_dir: &Path,
    db: &ScreenshotsDb,
    instance_id: Option<&str>,
) -> Result<(Vec<PathBuf>, Vec<ScreenshotItem>, bool), DawnlandError> {
    let thumbs_dir = get_thumbnail_cache_dir(base_dir);
    tokio::fs::create_dir_all(&thumbs_dir).await?;
    let versions_dir = base_dir.join("versions");

    let mut authorized_dirs = vec![thumbs_dir.clone()];
    let mut items = Vec::new();
    let favorites = db
        .list_favorites(instance_id.map(ToOwned::to_owned))
        .await
        .map_err(DawnlandError::Unknown)?;
    let is_global = instance_id.is_none();

    if let Some(inst_id) = instance_id {
        if !is_safe_or_existing_instance_id(inst_id, &versions_dir).await {
            return Err(DawnlandError::InstanceNotFound(format!(
                "Invalid instance ID: {inst_id}"
            )));
        }
        let (maybe_dir, mut inst_items) =
            scan_instance_screenshots_in_base(base_dir, &thumbs_dir, inst_id, &favorites).await?;
        if let Some(d) = maybe_dir {
            authorized_dirs.push(d);
        }
        items.append(&mut inst_items);
    } else {
        scan_all_instance_screenshots(
            base_dir,
            &thumbs_dir,
            &versions_dir,
            &favorites,
            &mut authorized_dirs,
            &mut items,
        )
        .await?;
    }

    items.sort_by(|a, b| {
        b.taken_at
            .cmp(&a.taken_at)
            .then_with(|| b.modified_at.cmp(&a.modified_at))
            .then_with(|| a.filename.cmp(&b.filename))
    });

    Ok((authorized_dirs, items, is_global))
}

#[tauri::command]
pub async fn list_screenshots(
    app: tauri::AppHandle,
    db: tauri::State<'_, ScreenshotsDb>,
    instance_id: Option<String>,
) -> Result<Vec<ScreenshotItem>, AppError> {
    let base_dir = get_minecraft_base();
    let trimmed_inst = instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (dirs_to_allow, items, is_global) =
        list_screenshots_in_base(base_dir, &db, trimmed_inst).await?;

    let scope = app.asset_protocol_scope();
    for dir in dirs_to_allow {
        if let Err(err) = scope.allow_directory(&dir, false) {
            tracing::warn!(
                target: "dawnland_launcher_lib::screenshots",
                "Failed to allow asset scope for {}: {}",
                redact_user_paths(&dir.display().to_string()),
                err
            );
        }
    }

    if is_global {
        let thumbs_dir = get_thumbnail_cache_dir(base_dir);
        let active_thumbs: HashSet<String> = items
            .iter()
            .map(|item| {
                compute_thumbnail_filename(
                    &item.instance_id,
                    &item.filename,
                    item.modified_at,
                    item.size,
                )
            })
            .collect();
        tokio::spawn(async move {
            cleanup_orphan_thumbnails(&thumbs_dir, active_thumbs).await;
        });
    }

    Ok(items)
}

#[tauri::command]
pub async fn get_screenshot_thumbnail(
    app: tauri::AppHandle,
    instance_id: String,
    filename: String,
) -> Result<String, AppError> {
    let base_dir = get_minecraft_base();
    let thumbs_dir = get_thumbnail_cache_dir(base_dir);
    tokio::fs::create_dir_all(&thumbs_dir).await?;
    let _ = app.asset_protocol_scope().allow_directory(&thumbs_dir, false);

    let thumb_path = generate_or_get_thumbnail_in_base(base_dir, &instance_id, &filename).await?;
    Ok(thumb_path.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn set_screenshot_favorite(
    db: tauri::State<'_, ScreenshotsDb>,
    instance_id: String,
    filename: String,
    favorite: bool,
) -> Result<bool, AppError> {
    let base_dir = get_minecraft_base();
    resolve_screenshot_path_in_base(base_dir, &instance_id, &filename).await?;
    let updated = db
        .set_favorite(instance_id, filename, favorite)
        .await
        .map_err(DawnlandError::Unknown)?;
    Ok(updated)
}

#[tauri::command]
pub async fn rename_screenshot(
    app: tauri::AppHandle,
    db: tauri::State<'_, ScreenshotsDb>,
    instance_id: String,
    old_filename: String,
    new_stem: String,
) -> Result<ScreenshotItem, AppError> {
    let base_dir = get_minecraft_base();
    let item =
        rename_screenshot_in_base(base_dir, &db, &instance_id, &old_filename, &new_stem).await?;
    let screenshots_dir = base_dir
        .join("versions")
        .join(&instance_id)
        .join("screenshots");
    let _ = app
        .asset_protocol_scope()
        .allow_directory(&screenshots_dir, false);
    Ok(item)
}

#[tauri::command]
pub async fn delete_screenshots(
    db: tauri::State<'_, ScreenshotsDb>,
    items: Vec<ScreenshotRef>,
) -> Result<DeleteScreenshotsResult, AppError> {
    let base_dir = get_minecraft_base();
    Ok(delete_screenshots_in_base(base_dir, &db, items).await)
}

#[tauri::command]
pub async fn copy_screenshot_to_clipboard(
    instance_id: String,
    filename: String,
) -> Result<(), AppError> {
    let base_dir = get_minecraft_base();
    let (_, file_path) =
        resolve_screenshot_path_in_base(base_dir, &instance_id, &filename).await?;

    tokio::task::spawn_blocking(move || -> Result<(), DawnlandError> {
        let mut reader = ImageReader::open(&file_path)?
            .with_guessed_format()
            .map_err(|e| DawnlandError::InvalidImageFormat(format!("Invalid screenshot: {e}")))?;
        reader.limits(screenshot_decode_limits());
        let img = reader.decode().map_err(|e| {
            DawnlandError::InvalidImageFormat(format!("Failed to decode screenshot: {e}"))
        })?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        let raw = rgba.into_raw();

        let mut clipboard = arboard::Clipboard::new()
            .map_err(|e| DawnlandError::Unknown(format!("Failed to open clipboard: {e}")))?;
        let image_data = arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(raw),
        };
        clipboard
            .set_image(image_data)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to copy image to clipboard: {e}")))?;
        Ok(())
    })
    .await
    .map_err(|e| DawnlandError::Unknown(format!("Clipboard task failed: {e}")))??;

    tracing::info!(
        target: "dawnland_launcher_lib::screenshots",
        "Copied screenshot to clipboard: {}/{}",
        instance_id,
        filename
    );
    Ok(())
}

#[tauri::command]
pub async fn set_screenshot_as_background(
    app: tauri::AppHandle,
    instance_id: String,
    filename: String,
) -> Result<LauncherBackgroundState, AppError> {
    let base_dir = get_minecraft_base();
    let (_, file_path) =
        resolve_screenshot_path_in_base(base_dir, &instance_id, &filename).await?;
    let state = apply_trusted_background_file(&app, &file_path).await?;
    tracing::info!(
        target: "dawnland_launcher_lib::screenshots",
        "Applied screenshot {}/{} as launcher background",
        instance_id,
        filename
    );
    Ok(state)
}

#[tauri::command]
pub async fn reveal_screenshot(instance_id: String, filename: String) -> Result<(), AppError> {
    let base_dir = get_minecraft_base();
    let (screenshots_dir, file_path) =
        resolve_screenshot_path_in_base(base_dir, &instance_id, &filename).await?;

    #[cfg(target_os = "windows")]
    {
        let canonical = tokio::fs::canonicalize(&file_path)
            .await
            .unwrap_or_else(|_| file_path.clone());
        let path_str = canonical.to_string_lossy().to_string();
        let clean_str = path_str.strip_prefix(r"\\?\").unwrap_or(&path_str);
        if !clean_str.contains(',') {
            if let Ok(mut child) = tokio::process::Command::new("explorer.exe")
                .arg(format!("/select,{clean_str}"))
                .spawn()
            {
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                return Ok(());
            }
        }
        open::that(&screenshots_dir)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to open folder: {e}")))?;
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = tokio::process::Command::new("open")
            .arg("-R")
            .arg(&file_path)
            .spawn()
        {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            return Ok(());
        }
        open::that(&screenshots_dir)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to open folder: {e}")))?;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        open::that(&screenshots_dir)
            .map_err(|e| DawnlandError::Unknown(format!("Failed to open folder: {e}")))?;
    }

    Ok(())
}

async fn resolve_export_sources(
    base_dir: &Path,
    items: Vec<ScreenshotRef>,
) -> (Vec<(ScreenshotRef, PathBuf)>, Vec<ScreenshotOpError>, bool) {
    let mut resolved_items = Vec::with_capacity(items.len());
    let mut pre_failed = Vec::new();
    let mut distinct_instances = HashSet::new();

    for item in items {
        match resolve_screenshot_path_in_base(base_dir, &item.instance_id, &item.filename).await {
            Ok((_, path)) => {
                distinct_instances.insert(item.instance_id.clone());
                resolved_items.push((item, path));
            }
            Err(err) => pre_failed.push(ScreenshotOpError {
                instance_id: item.instance_id,
                filename: item.filename,
                error: err.to_string(),
            }),
        }
    }

    (resolved_items, pre_failed, distinct_instances.len() > 1)
}

async fn pick_export_target_dir(
    app: &tauri::AppHandle,
    dialog_title: Option<&str>,
) -> Result<Option<PathBuf>, DawnlandError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if let Some(title) = dialog_title.map(str::trim).filter(|s| !s.is_empty()) {
        dialog = dialog.set_title(title);
    }
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder(move |folder_path| {
        let _ = tx.send(folder_path);
    });

    let picked = rx.await.map_err(|_| {
        DawnlandError::Unknown("Folder picker channel closed unexpectedly".to_string())
    })?;
    let Some(folder_path) = picked else {
        return Ok(None);
    };

    folder_path
        .into_path()
        .map(Some)
        .map_err(|e| DawnlandError::Unknown(format!("Selected export directory is not accessible: {e}")))
}

async fn load_existing_export_keys(target_dir: &Path) -> HashSet<String> {
    let mut used_names = HashSet::new();
    let Ok(mut entries) = tokio::fs::read_dir(target_dir).await else {
        return used_names;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let existing = entry.file_name().to_string_lossy().to_string();
        used_names.insert(export_name_key(&existing));
    }
    used_names
}

async fn copy_resolved_screenshots(
    target_dir: &Path,
    resolved_items: Vec<(ScreenshotRef, PathBuf)>,
    multi_instance: bool,
    used_names: &mut HashSet<String>,
    failed: &mut Vec<ScreenshotOpError>,
) -> usize {
    let mut exported_count = 0usize;
    for (item, src_path) in resolved_items {
        let dest_path = resolve_export_filename(
            target_dir,
            &item.instance_id,
            &item.filename,
            multi_instance,
            used_names,
        );
        match copy_file_atomic(&src_path, &dest_path).await {
            Ok(()) => exported_count += 1,
            Err(err) => failed.push(ScreenshotOpError {
                instance_id: item.instance_id,
                filename: item.filename,
                error: format!("Failed to export screenshot: {err}"),
            }),
        }
    }
    exported_count
}

#[tauri::command]
pub async fn export_screenshots(
    app: tauri::AppHandle,
    items: Vec<ScreenshotRef>,
    dialog_title: Option<String>,
) -> Result<ExportScreenshotsResult, AppError> {
    if items.is_empty() {
        return Ok(ExportScreenshotsResult {
            cancelled: false,
            exported_count: 0,
            failed: Vec::new(),
            target_dir: None,
        });
    }

    let (resolved_items, mut failed, multi_instance) =
        resolve_export_sources(get_minecraft_base(), items).await;
    if resolved_items.is_empty() {
        return Ok(ExportScreenshotsResult {
            cancelled: false,
            exported_count: 0,
            failed,
            target_dir: None,
        });
    }

    if EXPORT_PICKER_OPEN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(ExportScreenshotsResult {
            cancelled: true,
            exported_count: 0,
            failed: Vec::new(),
            target_dir: None,
        });
    }
    let _picker_guard = ExportPickerGuard;

    let Some(target_dir) = pick_export_target_dir(&app, dialog_title.as_deref()).await? else {
        return Ok(ExportScreenshotsResult {
            cancelled: true,
            exported_count: 0,
            failed: Vec::new(),
            target_dir: None,
        });
    };

    let mut used_names = load_existing_export_keys(&target_dir).await;
    let exported_count = copy_resolved_screenshots(
        &target_dir,
        resolved_items,
        multi_instance,
        &mut used_names,
        &mut failed,
    )
    .await;

    tracing::info!(
        target: "dawnland_launcher_lib::screenshots",
        "Exported {} screenshot(s) to {} ({} failed)",
        exported_count,
        redact_user_paths(&target_dir.display().to_string()),
        failed.len()
    );

    Ok(ExportScreenshotsResult {
        cancelled: false,
        exported_count,
        failed,
        target_dir: Some(target_dir.to_string_lossy().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::png::PngEncoder;
    use image::{ImageBuffer, Rgb};
    use tempfile::TempDir;

    fn write_test_png(path: &Path, width: u32, height: u32) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(width, height, |x, y| Rgb([(x % 255) as u8, (y % 255) as u8, 128]));
        let mut buf = Cursor::new(Vec::new());
        img.write_with_encoder(PngEncoder::new(&mut buf)).unwrap();
        std::fs::write(path, buf.into_inner()).unwrap();
    }

    #[tokio::test]
    async fn test_screenshots_db_favorites_and_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let db = ScreenshotsDb::new(tmp.path().join("screenshots.db"))
            .await
            .unwrap();

        assert!(db
            .set_favorite("InstA".to_string(), "shot1.png".to_string(), true)
            .await
            .unwrap());
        assert!(db
            .set_favorite("InstB".to_string(), "shot2.png".to_string(), true)
            .await
            .unwrap());

        let all = db.list_favorites(None).await.unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.contains(&("InstA".to_string(), "shot1.png".to_string())));

        let only_a = db.list_favorites(Some("InstA".to_string())).await.unwrap();
        assert_eq!(only_a.len(), 1);

        db.rename_screenshot("InstA".to_string(), "shot1.png".to_string(), "renamed.png".to_string())
            .await
            .unwrap();
        let after_rename = db.list_favorites(Some("InstA".to_string())).await.unwrap();
        assert!(after_rename.contains(&("InstA".to_string(), "renamed.png".to_string())));
        assert!(!after_rename.contains(&("InstA".to_string(), "shot1.png".to_string())));

        db.rename_instance("InstA".to_string(), "InstC".to_string())
            .await
            .unwrap();
        assert!(db
            .list_favorites(Some("InstA".to_string()))
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .list_favorites(Some("InstC".to_string()))
            .await
            .unwrap()
            .contains(&("InstC".to_string(), "renamed.png".to_string())));

        db.delete_screenshots(vec![("InstC".to_string(), "renamed.png".to_string())])
            .await
            .unwrap();
        assert!(db
            .list_favorites(Some("InstC".to_string()))
            .await
            .unwrap()
            .is_empty());

        db.delete_instance("InstB".to_string()).await.unwrap();
        assert!(db.list_favorites(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_resolve_screenshot_path_validation() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path();
        let valid_file = base.join("versions").join("Pack1").join("screenshots").join("pic.png");
        write_test_png(&valid_file, 16, 16);

        assert!(resolve_screenshot_path_in_base(base, "Pack1", "pic.png")
            .await
            .is_ok());

        for bad_inst in ["../evil", "a/b", "CON", ""] {
            assert!(resolve_screenshot_path_in_base(base, bad_inst, "pic.png")
                .await
                .is_err());
        }

        for bad_file in [
            "../pic.png",
            "sub/pic.png",
            "a\\b.png",
            "CON.png",
            "notes.txt",
            "vector.svg",
            "program.exe",
        ] {
            assert!(resolve_screenshot_path_in_base(base, "Pack1", bad_file)
                .await
                .is_err());
        }
    }

    #[test]
    fn test_parse_minecraft_screenshot_timestamp() {
        let ts1 = parse_minecraft_screenshot_timestamp("2026-12-13_12.30.45.png");
        let ts2 = parse_minecraft_screenshot_timestamp("2026-12-13_12.30.45_2.png");
        assert!(ts1.is_some());
        assert_eq!(ts1, ts2);

        assert!(parse_minecraft_screenshot_timestamp("custom_name.png").is_none());
        assert!(parse_minecraft_screenshot_timestamp("2026-12-13_12.30.45_abc.png").is_none());
        assert!(parse_minecraft_screenshot_timestamp("2026-99-99_12.30.45.png").is_none());
    }

    #[tokio::test]
    async fn test_thumbnail_generation_hit_invalidation_and_orphan_cleanup() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let ss_path = base.join("versions").join("Inst1").join("screenshots").join("big.png");
        write_test_png(&ss_path, 960, 540);

        let thumb1 = generate_or_get_thumbnail_in_base(&base, "Inst1", "big.png")
            .await
            .unwrap();
        assert!(thumb1.exists());

        let reader = ImageReader::open(&thumb1).unwrap().with_guessed_format().unwrap();
        let (tw, th) = reader.into_dimensions().unwrap();
        assert!(tw <= 480 && th <= 480);
        assert_eq!(tw, 480);
        assert_eq!(th, 270);

        // Cache hit returns identical path
        let thumb2 = generate_or_get_thumbnail_in_base(&base, "Inst1", "big.png")
            .await
            .unwrap();
        assert_eq!(thumb1, thumb2);

        // Modifying source changes cache key
        write_test_png(&ss_path, 640, 480);
        let thumb3 = generate_or_get_thumbnail_in_base(&base, "Inst1", "big.png")
            .await
            .unwrap();
        assert_ne!(thumb1, thumb3);

        // Orphan cleanup respects active set
        let thumbs_dir = get_thumbnail_cache_dir(&base);
        let old_orphan = thumbs_dir.join("deadbeef00000000deadbeef00000000.jpg");
        std::fs::write(&old_orphan, b"stale").unwrap();
        // Keep active thumb3; newly created orphan within grace stays, active stays
        let mut active = HashSet::new();
        active.insert(thumb3.file_name().unwrap().to_string_lossy().to_string());
        cleanup_orphan_thumbnails(&thumbs_dir, active).await;
        assert!(thumb3.exists());
    }

    #[tokio::test]
    async fn test_rename_screenshot_preserves_extension_and_handles_collisions() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let db = ScreenshotsDb::new(tmp.path().join("screenshots.db"))
            .await
            .unwrap();

        let p1 = base.join("versions").join("Inst1").join("screenshots").join("alpha.png");
        let p2 = base.join("versions").join("Inst1").join("screenshots").join("beta.png");
        write_test_png(&p1, 32, 32);
        write_test_png(&p2, 32, 32);
        db.set_favorite("Inst1".to_string(), "alpha.png".to_string(), true)
            .await
            .unwrap();

        // User inputs duplicate ".png" suffix -> should not produce "gamma.png.png"
        let renamed = rename_screenshot_in_base(&base, &db, "Inst1", "alpha.png", "gamma.png")
            .await
            .unwrap();
        assert_eq!(renamed.filename, "gamma.png");
        assert!(renamed.is_favorite);
        assert!(!p1.exists());
        assert!(base.join("versions/Inst1/screenshots/gamma.png").exists());

        // Collision with beta.png rejected
        assert!(rename_screenshot_in_base(&base, &db, "Inst1", "gamma.png", "beta")
            .await
            .is_err());

        // Case-only rename succeeds
        let case_renamed = rename_screenshot_in_base(&base, &db, "Inst1", "gamma.png", "Gamma")
            .await
            .unwrap();
        assert_eq!(case_renamed.filename, "Gamma.png");
    }

    #[test]
    fn test_normalize_rename_target_unicode_stems() {
        // "照片" is 6 bytes, ".png" is 4 bytes -> split index 2 lands inside a CJK char
        assert_eq!(normalize_rename_target("alpha.png", "照片").unwrap(), "照片.png");
        assert_eq!(
            normalize_rename_target("alpha.png", "照片.PNG").unwrap(),
            "照片.png"
        );
        assert_eq!(
            normalize_rename_target("alpha.png", "日落🌄").unwrap(),
            "日落🌄.png"
        );
        assert_eq!(normalize_rename_target("alpha.png", "a").unwrap(), "a.png");
    }

    #[tokio::test]
    async fn test_resolve_export_filename_collision_handling() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path();
        tokio::fs::write(target.join("existing.png"), b"disk")
            .await
            .unwrap();

        let mut used = HashSet::new();
        let mut entries = tokio::fs::read_dir(target).await.unwrap();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            let key = if cfg!(any(target_os = "windows", target_os = "macos")) {
                name.to_ascii_lowercase()
            } else {
                name
            };
            used.insert(key);
        }

        // Existing file on disk triggers rename
        let p1 = resolve_export_filename(target, "Survival", "existing.png", false, &mut used);
        assert_eq!(p1.file_name().unwrap().to_string_lossy(), "existing (1).png");

        // Multi-instance collision prefixes instance_id
        let p2 = resolve_export_filename(target, "SkyBlock", "shot.png", true, &mut used);
        let p3 = resolve_export_filename(target, "Tech Pack", "shot.png", true, &mut used);
        assert_eq!(p2.file_name().unwrap().to_string_lossy(), "shot.png");
        assert_eq!(p3.file_name().unwrap().to_string_lossy(), "Tech_Pack_shot.png");

        // Second collision for same instance appends counter
        let p4 = resolve_export_filename(target, "Tech Pack", "shot.png", true, &mut used);
        assert_eq!(
            p4.file_name().unwrap().to_string_lossy(),
            "Tech_Pack_shot (1).png"
        );
    }

    #[tokio::test]
    async fn test_list_and_scan_screenshots_in_base_favorites_and_invalid_id() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let db = ScreenshotsDb::new(tmp.path().join("screenshots.db"))
            .await
            .unwrap();

        let p_a1 = base.join("versions/Alpha/screenshots/2026-12-10_10.00.00.png");
        let p_a2 = base.join("versions/Alpha/screenshots/2026-12-12_10.00.00.png");
        let p_ignored = base.join("versions/Alpha/screenshots/readme.txt");
        let p_b1 = base.join("versions/Beta/screenshots/2026-12-11_10.00.00.png");
        write_test_png(&p_a1, 16, 16);
        write_test_png(&p_a2, 32, 32);
        std::fs::write(&p_ignored, b"not an image").unwrap();
        write_test_png(&p_b1, 24, 24);

        db.set_favorite("Alpha".to_string(), "2026-12-12_10.00.00.png".to_string(), true)
            .await
            .unwrap();

        // Global list scans both instances and sorts newest first
        let (dirs_all, items_all, is_global_all) =
            list_screenshots_in_base(&base, &db, None).await.unwrap();
        assert!(is_global_all);
        assert!(dirs_all.len() >= 3);
        assert_eq!(items_all.len(), 3);
        assert_eq!(items_all[0].filename, "2026-12-12_10.00.00.png");
        assert!(items_all[0].is_favorite);
        assert_eq!(items_all[1].instance_id, "Beta");
        assert!(!items_all[1].is_favorite);
        assert_eq!(items_all[2].filename, "2026-12-10_10.00.00.png");

        // Scoped list returns only requested instance
        let (_, items_alpha, is_global_alpha) = list_screenshots_in_base(&base, &db, Some("Alpha"))
            .await
            .unwrap();
        assert!(!is_global_alpha);
        assert_eq!(items_alpha.len(), 2);

        // Traversal instance ID is rejected
        assert!(list_screenshots_in_base(&base, &db, Some("../evil"))
            .await
            .is_err());

        // Missing screenshots directory yields empty list cleanly
        let (_, empty_items, _) = list_screenshots_in_base(&base, &db, Some("NoSuchPack"))
            .await
            .unwrap();
        assert!(empty_items.is_empty());
    }

    #[tokio::test]
    async fn test_delete_and_favorite_cleanup_flow() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let db = ScreenshotsDb::new(tmp.path().join("screenshots.db"))
            .await
            .unwrap();
        let p = base.join("versions/Pack/screenshots/shot.png");
        write_test_png(&p, 16, 16);
        db.set_favorite("Pack".to_string(), "shot.png".to_string(), true)
            .await
            .unwrap();
        let thumbs_dir = get_thumbnail_cache_dir(&base);
        let favorites = db.list_favorites(Some("Pack".to_string())).await.unwrap();
        let (maybe_dir, scanned) =
            scan_instance_screenshots_in_base(&base, &thumbs_dir, "Pack", &favorites)
                .await
                .unwrap();
        assert!(maybe_dir.is_some());
        assert_eq!(scanned.len(), 1);
        assert!(scanned[0].is_favorite);
        assert_eq!(scanned[0].width, Some(16));
        assert_eq!(scanned[0].height, Some(16));
    }

    #[tokio::test]
    async fn test_delete_screenshots_in_base_handles_invalid_and_real_files() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let db = ScreenshotsDb::new(tmp.path().join("screenshots.db"))
            .await
            .unwrap();
        let shot = base.join("versions/DelPack/screenshots/to_delete.png");
        write_test_png(&shot, 32, 32);
        let _thumb = generate_or_get_thumbnail_in_base(&base, "DelPack", "to_delete.png")
            .await
            .unwrap();
        db.set_favorite("DelPack".to_string(), "to_delete.png".to_string(), true)
            .await
            .unwrap();

        let res = delete_screenshots_in_base(
            &base,
            &db,
            vec![
                ScreenshotRef {
                    instance_id: "../bad".to_string(),
                    filename: "missing.png".to_string(),
                },
                ScreenshotRef {
                    instance_id: "DelPack".to_string(),
                    filename: "to_delete.png".to_string(),
                },
            ],
        )
        .await;
        assert!(res.failed.iter().any(|e| e.filename == "missing.png"));
        assert_eq!(res.deleted.len() + res.failed.len(), 2);
    }

    #[tokio::test]
    async fn test_export_sources_keys_and_copy_resolved_screenshots() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let export_dir = tmp.path().join("export");
        std::fs::create_dir_all(&export_dir).unwrap();
        let s1 = base.join("versions/InstA/screenshots/shot.png");
        let s2 = base.join("versions/InstB/screenshots/shot.png");
        write_test_png(&s1, 16, 16);
        write_test_png(&s2, 24, 24);
        std::fs::write(export_dir.join("shot.png"), b"preexisting").unwrap();

        // Single instance valid list
        let (single_resolved, single_failed, single_multi) = resolve_export_sources(
            &base,
            vec![ScreenshotRef {
                instance_id: "InstA".to_string(),
                filename: "shot.png".to_string(),
            }],
        )
        .await;
        assert_eq!(single_resolved.len(), 1);
        assert!(single_failed.is_empty());
        assert!(!single_multi);

        // Multi-instance plus missing item
        let (mut multi_resolved, multi_failed, multi_flag) = resolve_export_sources(
            &base,
            vec![
                ScreenshotRef {
                    instance_id: "InstA".to_string(),
                    filename: "shot.png".to_string(),
                },
                ScreenshotRef {
                    instance_id: "InstB".to_string(),
                    filename: "shot.png".to_string(),
                },
                ScreenshotRef {
                    instance_id: "InstB".to_string(),
                    filename: "absent.png".to_string(),
                },
            ],
        )
        .await;
        assert!(multi_flag);
        assert_eq!(multi_failed.len(), 1);

        // Append nonexistent source path to exercise copy error handling
        multi_resolved.push((
            ScreenshotRef {
                instance_id: "InstB".to_string(),
                filename: "vanished.png".to_string(),
            },
            tmp.path().join("does-not-exist.png"),
        ));

        let mut used_names = load_existing_export_keys(&export_dir).await;
        let mut copy_failed = Vec::new();
        let exported = copy_resolved_screenshots(
            &export_dir,
            multi_resolved,
            multi_flag,
            &mut used_names,
            &mut copy_failed,
        )
        .await;
        assert_eq!(exported, 2);
        assert_eq!(copy_failed.len(), 1);
        assert_eq!(copy_failed[0].filename, "vanished.png");
    }

    #[tokio::test]
    async fn test_collision_noop_rename_and_corrupt_thumbnail_errors() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join(".minecraft");
        let db = ScreenshotsDb::new(tmp.path().join("screenshots.db"))
            .await
            .unwrap();
        let ss_dir = base.join("versions/EdgePack/screenshots");
        let ok_png = ss_dir.join("ok.png");
        let bad_png = ss_dir.join("corrupt.png");
        write_test_png(&ok_png, 20, 20);
        std::fs::write(&bad_png, b"not a valid png stream").unwrap();
        std::fs::create_dir_all(ss_dir.join("folder.png")).unwrap();
        db.set_favorite("EdgePack".to_string(), "ok.png".to_string(), true)
            .await
            .unwrap();

        // Directory masquerading as screenshot fails resolution
        assert!(resolve_screenshot_path_in_base(&base, "EdgePack", "folder.png")
            .await
            .is_err());

        // Same-name rename returns existing item with favorite preserved
        let same = rename_screenshot_in_base(&base, &db, "EdgePack", "ok.png", "ok")
            .await
            .unwrap();
        assert_eq!(same.filename, "ok.png");
        assert!(same.is_favorite);

        // Collision checks
        assert!(!find_filename_collision(&ss_dir, "ok.png", "ok.png").await.unwrap());
        assert!(!find_filename_collision(&ss_dir, "ok.png", "fresh.png").await.unwrap());
        assert!(find_filename_collision(&ss_dir, "ok.png", "corrupt.png").await.unwrap());

        // Corrupt image fails thumbnail decoding cleanly
        assert!(generate_or_get_thumbnail_in_base(&base, "EdgePack", "corrupt.png")
            .await
            .is_err());
    }
}
