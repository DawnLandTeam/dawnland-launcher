use crate::core::mojang::get_dawnland_dir;
use crate::core::resource_naming::extract_short_zh_name;
use crate::core::security::secure_request;
use crate::core::utils::get_http_client;
use crate::models::instance::AssetCategory;
use flate2::read::GzDecoder;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub const TRUST_AI_DRAFT: u8 = 1;
pub const TRUST_AUTHOR_LANG: u8 = 2;
pub const TRUST_VERIFIED: u8 = 3;
pub const TRUST_USER: u8 = 4;

const STARTER_SEED_JSON: &str = include_str!("starter_consensus_seed.json");

static SEED_INITIALIZED: OnceLock<()> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationEntry {
    pub category: String,
    #[serde(default)]
    pub cf_project_id: Option<String>,
    #[serde(default)]
    pub cf_slug: Option<String>,
    #[serde(default)]
    pub mr_project_id: Option<String>,
    #[serde(default)]
    pub mr_slug: Option<String>,
    #[serde(default)]
    pub mod_ids: String,
    #[serde(default)]
    pub raw_name: String,
    pub zh_name: String,
    #[serde(default)]
    pub zh_short_name: String,
    #[serde(default)]
    pub zh_aliases: String,
    #[serde(default)]
    pub zh_summary: String,
    #[serde(default)]
    pub wiki_id: u32,
    #[serde(default = "default_verified_trust")]
    pub trust_level: u8,
    #[serde(default = "default_source_tag")]
    pub source_tag: String,
    #[serde(default)]
    pub updated_at: i64,
}

fn default_verified_trust() -> u8 {
    TRUST_VERIFIED
}

fn default_source_tag() -> String {
    "consensus".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModIdentityHints {
    pub cf_project_id: Option<String>,
    pub cf_slug: Option<String>,
    pub mr_project_id: Option<String>,
    pub mr_slug: Option<String>,
    pub mod_ids: Vec<String>,
    pub raw_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationLookupResult {
    pub zh_name: String,
    pub zh_short_name: String,
    pub zh_summary: Option<String>,
    pub wiki_id: Option<u32>,
    pub trust_level: u8,
    pub source_tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationSearchCandidate {
    pub category: String,
    pub cf_project_id: Option<String>,
    pub cf_slug: Option<String>,
    pub mr_project_id: Option<String>,
    pub mr_slug: Option<String>,
    pub raw_name: String,
    pub zh_name: String,
    pub zh_short_name: String,
    pub wiki_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashMappingEntry {
    pub sha1: String,
    pub cf_murmur2: Option<u32>,
    pub source: String,
    pub project_id: String,
    pub slug: String,
    pub version_id: Option<String>,
    pub category: String,
    pub raw_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslationDbStats {
    pub total_entries: usize,
    pub verified_entries: usize,
    pub user_entries: usize,
    pub ai_entries: usize,
    pub snapshot_version: String,
    pub last_sync_at: i64,
}

pub fn category_to_key(category: &AssetCategory) -> &'static str {
    match category {
        AssetCategory::Mod => "mod",
        AssetCategory::ResourcePack => "resourcepack",
        AssetCategory::ShaderPack => "shaderpack",
        AssetCategory::Datapack => "datapack",
        AssetCategory::Save => "save",
    }
}

pub fn get_translations_db_path() -> PathBuf {
    get_dawnland_dir().join("translations.db")
}

/// Checkpoint WAL and compact `translations.db` if it exists on disk.
pub async fn vacuum_default_db() -> Result<(), String> {
    let path = get_translations_db_path();
    tokio::task::spawn_blocking(move || {
        if !path.exists() {
            return Ok(());
        }
        let conn = rusqlite::Connection::open(&path)
            .map_err(|e| format!("Failed to open translations database: {}", e))?;
        conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| format!("Failed to vacuum translations database: {}", e))?;
        Ok(())
    })
    .await
    .map_err(|e| format!("Translations DB vacuum join error: {}", e))?
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub struct TranslationDb {
    db_path: PathBuf,
}

impl TranslationDb {
    pub fn open_default() -> Result<Self, String> {
        let path = get_translations_db_path();
        let db = Self { db_path: path };
        db.init_and_seed_once()?;
        Ok(db)
    }

    pub fn open_at(db_path: PathBuf) -> Result<Self, String> {
        let db = Self { db_path };
        db.init_schema()?;
        Ok(db)
    }

    /// Open a reusable single-connection lookup session with prepared statement caching.
    pub fn open_lookup_session(&self) -> Result<TranslationLookupSession, String> {
        let conn = self.connect()?;
        Ok(TranslationLookupSession { conn })
    }

    fn connect(&self) -> Result<Connection, String> {
        if let Some(parent) = self.db_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(&self.db_path).map_err(|e| e.to_string())?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
        Ok(conn)
    }

    fn init_schema(&self) -> Result<(), String> {
        let mut conn = self.connect()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS resource_translations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                category TEXT NOT NULL,
                cf_project_id TEXT,
                cf_slug TEXT,
                mr_project_id TEXT,
                mr_slug TEXT,
                mod_ids TEXT NOT NULL DEFAULT '',
                raw_name TEXT NOT NULL DEFAULT '',
                zh_name TEXT NOT NULL,
                zh_short_name TEXT NOT NULL,
                zh_aliases TEXT NOT NULL DEFAULT '',
                zh_summary TEXT NOT NULL DEFAULT '',
                wiki_id INTEGER NOT NULL DEFAULT 0,
                trust_level INTEGER NOT NULL,
                source_tag TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_rt_cf_pid ON resource_translations (category, cf_project_id);
            CREATE INDEX IF NOT EXISTS idx_rt_cf_slug ON resource_translations (category, cf_slug);
            CREATE INDEX IF NOT EXISTS idx_rt_cf_slug_lower ON resource_translations (category, LOWER(cf_slug));
            CREATE INDEX IF NOT EXISTS idx_rt_mr_pid ON resource_translations (category, mr_project_id);
            CREATE INDEX IF NOT EXISTS idx_rt_mr_slug ON resource_translations (category, mr_slug);
            CREATE INDEX IF NOT EXISTS idx_rt_mr_slug_lower ON resource_translations (category, LOWER(mr_slug));
            CREATE INDEX IF NOT EXISTS idx_rt_raw_name ON resource_translations (category, raw_name);
            CREATE INDEX IF NOT EXISTS idx_rt_raw_name_lower ON resource_translations (category, LOWER(raw_name));

            CREATE TABLE IF NOT EXISTS file_hash_map (
                sha1 TEXT PRIMARY KEY,
                cf_murmur2 INTEGER,
                source TEXT NOT NULL,
                project_id TEXT NOT NULL,
                slug TEXT NOT NULL,
                version_id TEXT,
                category TEXT NOT NULL,
                raw_name TEXT,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_fhm_murmur ON file_hash_map (cf_murmur2);

            CREATE TABLE IF NOT EXISTS resource_translation_mod_ids (
                category TEXT NOT NULL,
                mod_id TEXT NOT NULL,
                translation_id INTEGER NOT NULL,
                trust_level INTEGER NOT NULL,
                PRIMARY KEY (category, mod_id, translation_id)
            );
            CREATE INDEX IF NOT EXISTS idx_rtmi_lookup
                ON resource_translation_mod_ids (category, mod_id, trust_level DESC);

            CREATE TABLE IF NOT EXISTS translation_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
        )
        .map_err(|e| format!("Failed to initialize translations.db schema: {}", e))?;
        backfill_mod_ids_index_once(&mut conn)?;
        Ok(())
    }

    fn init_and_seed_once(&self) -> Result<(), String> {
        if SEED_INITIALIZED.get().is_none() || !self.db_path.exists() {
            self.init_schema()?;
            self.seed_builtin_consensus()?;
            let _ = SEED_INITIALIZED.set(());
        }
        Ok(())
    }

    /// One-time idempotent removal of historical `cfpa_info` English-as-Chinese rows
    /// (`trust_level = TRUST_AUTHOR_LANG`), leaving local JAR translations and user overrides intact.
    pub fn cleanup_legacy_cfpa_info_once(&self) -> Result<usize, String> {
        if self.get_meta("cleanup_cfpa_info_v1").as_deref() == Some("1") {
            return Ok(0);
        }
        let deleted = self.cleanup_legacy_cfpa_info()?;
        self.set_meta("cleanup_cfpa_info_v1", "1")?;
        if deleted > 0 {
            tracing::info!(
                target: "dawnland_launcher_lib::translation",
                deleted = deleted,
                "Cleaned up legacy cfpa_info placeholder translation rows"
            );
        }
        Ok(deleted)
    }

    /// Delete legacy `cfpa_info` placeholder rows (`trust_level = TRUST_AUTHOR_LANG`).
    pub fn cleanup_legacy_cfpa_info(&self) -> Result<usize, String> {
        let mut conn = self.connect()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let deleted = cleanup_legacy_cfpa_info_in_tx(&tx)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(deleted)
    }

    pub fn seed_builtin_consensus(&self) -> Result<(), String> {
        let entries: Vec<TranslationEntry> = serde_json::from_str(STARTER_SEED_JSON)
            .map_err(|e| format!("Failed to parse starter consensus seed: {}", e))?;
        self.upsert_entries_batch(&entries)
    }

    /// Upsert translation entries enforcing monotonic trust-level protection:
    /// an entry with a lower `trust_level` NEVER overwrites a higher-trust entry.
    pub fn upsert_entries_batch(&self, entries: &[TranslationEntry]) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut conn = self.connect()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        upsert_entries_in_tx(&tx, entries)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Atomically clean up any legacy `cfpa_info` placeholder rows, upsert all synced entries,
    /// and update snapshot metadata within a single transaction.
    pub fn apply_synced_snapshot(
        &self,
        entries: &[TranslationEntry],
        version: &str,
        md5: &str,
        updated_at: i64,
    ) -> Result<TranslationDbStats, String> {
        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;

        // Filter out legacy cfpa_info placeholder entries before upserting so stale mirrors
        // or snapshots can never reintroduce English-as-Chinese placeholders.
        upsert_entries_in_tx(
            &tx,
            entries.iter().filter(|item| {
                !(item.source_tag.trim().eq_ignore_ascii_case("cfpa_info")
                    && item.trust_level == TRUST_AUTHOR_LANG)
            }),
        )?;

        let cleanup_done: bool = tx
            .query_row(
                "SELECT value FROM translation_meta WHERE key = 'cleanup_cfpa_info_v1'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map(|v| v == "1")
            .unwrap_or(false);
        if !cleanup_done {
            let deleted = cleanup_legacy_cfpa_info_in_tx(&tx)?;
            tx.execute(
                "INSERT OR REPLACE INTO translation_meta (key, value) VALUES ('cleanup_cfpa_info_v1', '1')",
                [],
            )
            .map_err(|e| e.to_string())?;
            if deleted > 0 {
                tracing::info!(
                    target: "dawnland_launcher_lib::translation",
                    deleted = deleted,
                    "Cleaned up legacy cfpa_info placeholder translation rows during snapshot sync"
                );
            }
        }

        let mut meta_stmt = tx
            .prepare_cached("INSERT OR REPLACE INTO translation_meta (key, value) VALUES (?1, ?2)")
            .map_err(|e| e.to_string())?;
        meta_stmt
            .execute(params!["snapshot_version", version])
            .map_err(|e| e.to_string())?;
        meta_stmt
            .execute(params!["snapshot_md5", md5])
            .map_err(|e| e.to_string())?;
        let updated_str = updated_at.to_string();
        meta_stmt
            .execute(params!["last_sync_at", updated_str])
            .map_err(|e| e.to_string())?;
        drop(meta_stmt);

        tx.commit().map_err(|e| e.to_string())?;
        self.get_stats()
    }

    pub fn lookup(
        &self,
        category: &AssetCategory,
        source: Option<&str>,
        project_id: Option<&str>,
        slug: Option<&str>,
        mod_id: Option<&str>,
        raw_name: Option<&str>,
    ) -> Option<TranslationLookupResult> {
        let session = self.open_lookup_session().ok()?;
        session.lookup(category, source, project_id, slug, mod_id, raw_name)
    }

    /// Look up verified cross-platform identity hints for a mod (`category = 'mod'`)
    /// using exact `project_id` or platform-scoped `slug` matching (`trust_level >= TRUST_VERIFIED`).
    /// Never falls back to `raw_name` to avoid colliding with add-on or similarly named mods.
    pub fn lookup_mod_identity(
        &self,
        source: &str,
        project_id: &str,
        slug: &str,
    ) -> Result<Option<ModIdentityHints>, String> {
        let src_lower = source.trim().to_ascii_lowercase();
        if src_lower != "curseforge" && src_lower != "modrinth" {
            return Ok(None);
        }

        let conn = self.connect()?;
        let pid = project_id.trim();
        let sl = slug.trim();
        let min_trust = TRUST_VERIFIED as i64;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ModIdentityHints> {
            let cf_project_id: Option<String> = row.get(0)?;
            let cf_slug: Option<String> = row.get(1)?;
            let mr_project_id: Option<String> = row.get(2)?;
            let mr_slug: Option<String> = row.get(3)?;
            let mod_ids_raw: String = row.get(4).unwrap_or_default();
            let raw_name_val: String = row.get(5).unwrap_or_default();

            let clean_opt = |opt: Option<String>| -> Option<String> {
                opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
            };
            let mod_ids = mod_ids_raw
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let raw_name = {
                let trimmed = raw_name_val.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            };

            Ok(ModIdentityHints {
                cf_project_id: clean_opt(cf_project_id),
                cf_slug: clean_opt(cf_slug),
                mr_project_id: clean_opt(mr_project_id),
                mr_slug: clean_opt(mr_slug),
                mod_ids,
                raw_name,
            })
        };

        // Step A: Exact project_id match on the specified platform
        if !pid.is_empty() {
            let sql = match src_lower.as_str() {
                "curseforge" => {
                    "SELECT cf_project_id, cf_slug, mr_project_id, mr_slug, mod_ids, raw_name
                     FROM resource_translations
                     WHERE category = 'mod' AND trust_level >= ?1 AND cf_project_id = ?2
                     ORDER BY trust_level DESC LIMIT 1"
                }
                _ => {
                    "SELECT cf_project_id, cf_slug, mr_project_id, mr_slug, mod_ids, raw_name
                     FROM resource_translations
                     WHERE category = 'mod' AND trust_level >= ?1 AND mr_project_id = ?2
                     ORDER BY trust_level DESC LIMIT 1"
                }
            };
            match conn.query_row(sql, params![min_trust, pid], map_row) {
                Ok(hints) => return Ok(Some(hints)),
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => {
                    return Err(format!(
                        "Failed to query mod identity by project_id: {}",
                        e
                    ));
                }
            }
        }

        // Step B: Fallback to exact slug match restricted to the requested platform's slug column,
        // filtering non-conflicting same-platform project IDs inside SQL so collisions do not shadow matches.
        if !sl.is_empty() {
            let sql = match src_lower.as_str() {
                "curseforge" => {
                    "SELECT cf_project_id, cf_slug, mr_project_id, mr_slug, mod_ids, raw_name
                     FROM resource_translations
                     WHERE category = 'mod'
                       AND LOWER(cf_slug) = LOWER(?1)
                       AND trust_level >= ?2
                       AND (?3 = '' OR cf_project_id IS NULL OR cf_project_id = '' OR cf_project_id = ?3)
                     ORDER BY trust_level DESC LIMIT 1"
                }
                _ => {
                    "SELECT cf_project_id, cf_slug, mr_project_id, mr_slug, mod_ids, raw_name
                     FROM resource_translations
                     WHERE category = 'mod'
                       AND LOWER(mr_slug) = LOWER(?1)
                       AND trust_level >= ?2
                       AND (?3 = '' OR mr_project_id IS NULL OR mr_project_id = '' OR mr_project_id = ?3)
                     ORDER BY trust_level DESC LIMIT 1"
                }
            };
            match conn.query_row(sql, params![sl, min_trust, pid], map_row) {
                Ok(hints) => return Ok(Some(hints)),
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => {
                    return Err(format!("Failed to query mod identity by slug: {}", e));
                }
            }
        }

        Ok(None)
    }

    pub fn search_candidates(
        &self,
        category: &AssetCategory,
        query: &str,
        limit: usize,
    ) -> Vec<TranslationSearchCandidate> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let Ok(conn) = self.connect() else {
            return Vec::new();
        };
        let cat = category_to_key(category);
        let like_pattern = format!("%{}%", q);
        let prefix_pattern = format!("{}%", q);
        let limit_i64 = limit.clamp(1, 50) as i64;

        let Ok(mut stmt) = conn.prepare(
            "SELECT category, cf_project_id, cf_slug, mr_project_id, mr_slug, raw_name, zh_name, zh_short_name, wiki_id
             FROM resource_translations
             WHERE category = ?1
               AND (zh_name LIKE ?2 OR zh_short_name LIKE ?2 OR zh_aliases LIKE ?2 OR raw_name LIKE ?2)
             ORDER BY
               CASE
                 WHEN LOWER(zh_short_name) = LOWER(?3) OR LOWER(zh_name) = LOWER(?3) THEN 0
                 WHEN zh_short_name LIKE ?4 OR zh_name LIKE ?4 THEN 1
                 WHEN zh_aliases LIKE ?2 THEN 2
                 ELSE 3
               END,
               trust_level DESC
             LIMIT ?5",
        ) else {
            return Vec::new();
        };

        let Ok(rows) = stmt.query_map(
            params![cat, like_pattern, q, prefix_pattern, limit_i64],
            |row| {
                let wiki_id_val: i64 = row.get(8).unwrap_or(0);
                Ok(TranslationSearchCandidate {
                    category: row.get(0)?,
                    cf_project_id: row.get(1)?,
                    cf_slug: row.get(2)?,
                    mr_project_id: row.get(3)?,
                    mr_slug: row.get(4)?,
                    raw_name: row.get(5)?,
                    zh_name: row.get(6)?,
                    zh_short_name: row.get(7)?,
                    wiki_id: if wiki_id_val > 0 {
                        Some(wiki_id_val as u32)
                    } else {
                        None
                    },
                })
            },
        ) else {
            return Vec::new();
        };

        rows.filter_map(Result::ok).collect()
    }

    pub fn get_hash_mapping(&self, sha1: &str) -> Option<HashMappingEntry> {
        let session = self.open_lookup_session().ok()?;
        session.get_hash_mapping(sha1)
    }

    pub fn save_hash_mappings(&self, mappings: &[HashMappingEntry]) -> Result<(), String> {
        if mappings.is_empty() {
            return Ok(());
        }
        let mut conn = self.connect()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = now_unix_secs();
        for m in mappings {
            tx.execute(
                "INSERT OR REPLACE INTO file_hash_map
                 (sha1, cf_murmur2, source, project_id, slug, version_id, category, raw_name, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    m.sha1.to_ascii_lowercase(),
                    m.cf_murmur2.map(|v| v as i64),
                    m.source,
                    m.project_id,
                    m.slug,
                    m.version_id,
                    m.category,
                    m.raw_name,
                    now
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Option<String> {
        let conn = self.connect().ok()?;
        conn.query_row(
            "SELECT value FROM translation_meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .ok()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.connect()?;
        conn.execute(
            "INSERT OR REPLACE INTO translation_meta (key, value) VALUES (?1, ?2)",
            params![key, value],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_stats(&self) -> Result<TranslationDbStats, String> {
        let conn = self.connect()?;
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM resource_translations", [], |r| r.get(0))
            .unwrap_or(0);
        let verified: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM resource_translations WHERE trust_level = ?1",
                params![TRUST_VERIFIED as i64],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let user: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM resource_translations WHERE trust_level = ?1",
                params![TRUST_USER as i64],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let ai: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM resource_translations WHERE trust_level = ?1",
                params![TRUST_AI_DRAFT as i64],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let mut snapshot_version = self
            .get_meta("snapshot_version")
            .unwrap_or_else(|| "v2026.11.14".to_string());
        if snapshot_version.starts_with("v-1794") || snapshot_version == "latest" {
            snapshot_version = chrono::Utc::now().format("v%Y.%m.%d").to_string();
        }
        let last_sync_at = self
            .get_meta("last_sync_at")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        Ok(TranslationDbStats {
            total_entries: total.max(0) as usize,
            verified_entries: verified.max(0) as usize,
            user_entries: user.max(0) as usize,
            ai_entries: ai.max(0) as usize,
            snapshot_version,
            last_sync_at,
        })
    }

    /// Remove poisoned `TRUST_USER` rows whose `cf_project_id` or `mr_project_id` matches
    /// a modpack project ID accidentally stamped onto individual mod records.
    pub fn purge_polluted_user_entries(
        &self,
        polluted_pids: &std::collections::HashSet<String>,
    ) -> Result<usize, String> {
        if polluted_pids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.connect()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut deleted = 0usize;
        for pid in polluted_pids {
            let trimmed = pid.trim();
            if trimmed.is_empty() {
                continue;
            }
            let _ = tx.execute(
                "DELETE FROM resource_translation_mod_ids
                 WHERE translation_id IN (
                     SELECT id FROM resource_translations
                     WHERE trust_level = ?1 AND (cf_project_id = ?2 OR mr_project_id = ?2)
                 )",
                params![TRUST_USER as i64, trimmed],
            );
            if let Ok(n) = tx.execute(
                "DELETE FROM resource_translations
                 WHERE trust_level = ?1 AND (cf_project_id = ?2 OR mr_project_id = ?2)",
                params![TRUST_USER as i64, trimmed],
            ) {
                deleted += n;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(deleted)
    }
}

/// Reusable single-connection lookup session backed by `prepare_cached` statements
/// to eliminate connection churn during batch mod/asset enrichment.
pub struct TranslationLookupSession {
    conn: Connection,
}

impl TranslationLookupSession {
    pub fn get_hash_mapping(&self, sha1: &str) -> Option<HashMappingEntry> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT sha1, cf_murmur2, source, project_id, slug, version_id, category, raw_name
                 FROM file_hash_map WHERE LOWER(sha1) = LOWER(?1) LIMIT 1",
            )
            .ok()?;
        stmt.query_row(params![sha1], |row| {
            let murmur_opt: Option<i64> = row.get(1)?;
            Ok(HashMappingEntry {
                sha1: row.get(0)?,
                cf_murmur2: murmur_opt.map(|v| v as u32),
                source: row.get(2)?,
                project_id: row.get(3)?,
                slug: row.get(4)?,
                version_id: row.get(5)?,
                category: row.get(6)?,
                raw_name: row.get(7)?,
            })
        })
        .ok()
    }

    pub fn lookup(
        &self,
        category: &AssetCategory,
        source: Option<&str>,
        project_id: Option<&str>,
        slug: Option<&str>,
        mod_id: Option<&str>,
        raw_name: Option<&str>,
    ) -> Option<TranslationLookupResult> {
        let cat = category_to_key(category);
        let src_lower = source.unwrap_or("").trim().to_ascii_lowercase();
        let pid = project_id.map(str::trim).filter(|s| !s.is_empty());
        let sl = slug.map(str::trim).filter(|s| !s.is_empty());
        let mid = mod_id.map(str::trim).filter(|s| !s.is_empty());
        let rname = raw_name.map(str::trim).filter(|s| !s.is_empty());

        // 1. Exact project_id match
        if let Some(p) = pid {
            let query = match src_lower.as_str() {
                "curseforge" => "SELECT zh_name, zh_short_name, zh_summary, wiki_id, trust_level, source_tag FROM resource_translations WHERE category = ?1 AND cf_project_id = ?2 ORDER BY trust_level DESC LIMIT 1",
                "modrinth" => "SELECT zh_name, zh_short_name, zh_summary, wiki_id, trust_level, source_tag FROM resource_translations WHERE category = ?1 AND mr_project_id = ?2 ORDER BY trust_level DESC LIMIT 1",
                _ => "SELECT zh_name, zh_short_name, zh_summary, wiki_id, trust_level, source_tag FROM resource_translations WHERE category = ?1 AND (cf_project_id = ?2 OR mr_project_id = ?2) ORDER BY trust_level DESC LIMIT 1",
            };
            if let Some(res) = query_lookup_row_cached(&self.conn, query, params![cat, p]) {
                return Some(res);
            }
        }

        // 2. Exact slug match (checks both platform slug columns because cross-platform mods share slugs)
        if let Some(s) = sl {
            if let Some(res) = query_lookup_row_cached(
                &self.conn,
                "SELECT zh_name, zh_short_name, zh_summary, wiki_id, trust_level, source_tag
                 FROM resource_translations
                 WHERE category = ?1 AND (LOWER(cf_slug) = LOWER(?2) OR LOWER(mr_slug) = LOWER(?2))
                 ORDER BY trust_level DESC LIMIT 1",
                params![cat, s],
            ) {
                return Some(res);
            }
        }

        // 3. Indexed mod_id match via inverted index table
        if let Some(m) = mid {
            let mid_lower = m.to_ascii_lowercase();
            if let Some(res) = query_lookup_row_cached(
                &self.conn,
                "SELECT t.zh_name, t.zh_short_name, t.zh_summary, t.wiki_id, t.trust_level, t.source_tag
                 FROM resource_translation_mod_ids m
                 INNER JOIN resource_translations t ON t.id = m.translation_id
                 WHERE m.category = ?1 AND m.mod_id = ?2
                 ORDER BY m.trust_level DESC LIMIT 1",
                params![cat, mid_lower],
            ) {
                return Some(res);
            }
        }

        // 4. Case-insensitive raw_name match
        if let Some(rn) = rname {
            if let Some(res) = query_lookup_row_cached(
                &self.conn,
                "SELECT zh_name, zh_short_name, zh_summary, wiki_id, trust_level, source_tag
                 FROM resource_translations
                 WHERE category = ?1 AND LOWER(raw_name) = LOWER(?2)
                 ORDER BY trust_level DESC LIMIT 1",
                params![cat, rn],
            ) {
                return Some(res);
            }
        }

        None
    }
}

fn sync_mod_ids_index(
    conn: &Connection,
    translation_id: i64,
    category: &str,
    mod_ids_raw: &str,
    trust_level: u8,
    replace_existing: bool,
) -> Result<(), String> {
    if replace_existing && mod_ids_raw.is_empty() {
        let mut update_trust = conn
            .prepare_cached(
                "UPDATE resource_translation_mod_ids SET trust_level = ?1 WHERE translation_id = ?2",
            )
            .map_err(|e| e.to_string())?;
        update_trust
            .execute(params![trust_level as i64, translation_id])
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    if replace_existing {
        let mut delete_stmt = conn
            .prepare_cached("DELETE FROM resource_translation_mod_ids WHERE translation_id = ?1")
            .map_err(|e| e.to_string())?;
        delete_stmt
            .execute(params![translation_id])
            .map_err(|e| e.to_string())?;
    }

    if mod_ids_raw.is_empty() {
        return Ok(());
    }

    let mut insert_stmt = conn
        .prepare_cached(
            "INSERT OR REPLACE INTO resource_translation_mod_ids (category, mod_id, translation_id, trust_level)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .map_err(|e| e.to_string())?;
    for token in mod_ids_raw.split(';') {
        let clean = token.trim().to_ascii_lowercase();
        if clean.is_empty() {
            continue;
        }
        insert_stmt
            .execute(params![category, clean, translation_id, trust_level as i64])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn cleanup_legacy_cfpa_info_in_tx(tx: &Connection) -> Result<usize, String> {
    tx.execute(
        "DELETE FROM resource_translation_mod_ids
         WHERE translation_id IN (
             SELECT id FROM resource_translations WHERE source_tag = 'cfpa_info' AND trust_level = ?1
         )",
        params![TRUST_AUTHOR_LANG as i64],
    )
    .map_err(|e| format!("Failed to clean up legacy cfpa_info index rows: {}", e))?;
    let deleted = tx
        .execute(
            "DELETE FROM resource_translations WHERE source_tag = 'cfpa_info' AND trust_level = ?1",
            params![TRUST_AUTHOR_LANG as i64],
        )
        .map_err(|e| format!("Failed to clean up legacy cfpa_info rows: {}", e))?;
    Ok(deleted)
}

fn upsert_entries_in_tx<'a>(
    tx: &Connection,
    entries: impl IntoIterator<Item = &'a TranslationEntry>,
) -> Result<(), String> {
    let now = now_unix_secs();
    for item in entries {
        let cat = item.category.trim().to_ascii_lowercase();
        let zh_name = item.zh_name.trim();
        if cat.is_empty() || zh_name.is_empty() {
            continue;
        }
        let short = if item.zh_short_name.trim().is_empty() {
            extract_short_zh_name(zh_name)
        } else {
            item.zh_short_name.trim().to_string()
        };
        let cf_pid = item.cf_project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let cf_slug = item.cf_slug.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mr_pid = item.mr_project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mr_slug = item.mr_slug.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let raw_name = item.raw_name.trim();
        let updated_at = if item.updated_at > 0 { item.updated_at } else { now };

        let existing = find_existing_row(tx, &cat, cf_pid, cf_slug, mr_pid, mr_slug, raw_name)?;
        match existing {
            Some((row_id, existing_trust)) => {
                if item.trust_level < existing_trust {
                    continue;
                }
                let mut update_stmt = tx
                    .prepare_cached(
                        "UPDATE resource_translations SET
                            cf_project_id = COALESCE(?1, cf_project_id),
                            cf_slug = COALESCE(?2, cf_slug),
                            mr_project_id = COALESCE(?3, mr_project_id),
                            mr_slug = COALESCE(?4, mr_slug),
                            mod_ids = CASE WHEN ?5 != '' THEN ?5 ELSE mod_ids END,
                            raw_name = CASE WHEN ?6 != '' THEN ?6 ELSE raw_name END,
                            zh_name = ?7,
                            zh_short_name = ?8,
                            zh_aliases = CASE WHEN ?9 != '' THEN ?9 ELSE zh_aliases END,
                            zh_summary = CASE WHEN ?10 != '' THEN ?10 ELSE zh_summary END,
                            wiki_id = CASE WHEN ?11 > 0 THEN ?11 ELSE wiki_id END,
                            trust_level = ?12,
                            source_tag = ?13,
                            updated_at = ?14
                         WHERE id = ?15",
                    )
                    .map_err(|e| e.to_string())?;
                update_stmt
                    .execute(params![
                        cf_pid,
                        cf_slug,
                        mr_pid,
                        mr_slug,
                        item.mod_ids.trim(),
                        raw_name,
                        zh_name,
                        short,
                        item.zh_aliases.trim(),
                        item.zh_summary.trim(),
                        item.wiki_id as i64,
                        item.trust_level as i64,
                        item.source_tag.trim(),
                        updated_at,
                        row_id
                    ])
                    .map_err(|e| e.to_string())?;
                sync_mod_ids_index(
                    tx,
                    row_id,
                    &cat,
                    item.mod_ids.trim(),
                    item.trust_level,
                    true,
                )?;
            }
            None => {
                let mut insert_stmt = tx
                    .prepare_cached(
                        "INSERT INTO resource_translations (
                            category, cf_project_id, cf_slug, mr_project_id, mr_slug,
                            mod_ids, raw_name, zh_name, zh_short_name, zh_aliases,
                            zh_summary, wiki_id, trust_level, source_tag, updated_at
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    )
                    .map_err(|e| e.to_string())?;
                insert_stmt
                    .execute(params![
                        cat,
                        cf_pid,
                        cf_slug,
                        mr_pid,
                        mr_slug,
                        item.mod_ids.trim(),
                        raw_name,
                        zh_name,
                        short,
                        item.zh_aliases.trim(),
                        item.zh_summary.trim(),
                        item.wiki_id as i64,
                        item.trust_level as i64,
                        item.source_tag.trim(),
                        updated_at
                    ])
                    .map_err(|e| e.to_string())?;
                let new_id = tx.last_insert_rowid();
                sync_mod_ids_index(
                    tx,
                    new_id,
                    &cat,
                    item.mod_ids.trim(),
                    item.trust_level,
                    false,
                )?;
            }
        }
    }
    Ok(())
}

fn backfill_mod_ids_index_once(conn: &mut Connection) -> Result<(), String> {
    let already_done: bool = conn
        .query_row(
            "SELECT value FROM translation_meta WHERE key = 'mod_ids_index_v1'",
            [],
            |row| row.get::<_, String>(0),
        )
        .map(|v| v == "1")
        .unwrap_or(false);
    if already_done {
        return Ok(());
    }

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;

    let done_in_tx: bool = tx
        .query_row(
            "SELECT value FROM translation_meta WHERE key = 'mod_ids_index_v1'",
            [],
            |row| row.get::<_, String>(0),
        )
        .map(|v| v == "1")
        .unwrap_or(false);
    if done_in_tx {
        return Ok(());
    }

    let rows: Vec<(i64, String, String, u8)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, category, mod_ids, trust_level FROM resource_translations WHERE mod_ids != ''",
            )
            .map_err(|e| e.to_string())?;
        let collected = stmt
            .query_map([], |row| {
                let trust: i64 = row.get(3)?;
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, trust as u8))
            })
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        collected
    };

    for (id, cat, mod_ids, trust) in rows {
        sync_mod_ids_index(&tx, id, &cat, &mod_ids, trust, false)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO translation_meta (key, value) VALUES ('mod_ids_index_v1', '1')",
        [],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

fn find_existing_row(
    conn: &Connection,
    category: &str,
    cf_pid: Option<&str>,
    cf_slug: Option<&str>,
    mr_pid: Option<&str>,
    mr_slug: Option<&str>,
    raw_name: &str,
) -> Result<Option<(i64, u8)>, String> {
    if let Some(p) = cf_pid {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, trust_level FROM resource_translations WHERE category = ?1 AND cf_project_id = ?2 LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        if let Ok(row) = stmt.query_row(params![category, p], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u8))
        }) {
            return Ok(Some(row));
        }
    }
    if let Some(p) = mr_pid {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, trust_level FROM resource_translations WHERE category = ?1 AND mr_project_id = ?2 LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        if let Ok(row) = stmt.query_row(params![category, p], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u8))
        }) {
            return Ok(Some(row));
        }
    }
    if let Some(s) = cf_slug {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, trust_level FROM resource_translations WHERE category = ?1 AND LOWER(cf_slug) = LOWER(?2) LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        if let Ok(row) = stmt.query_row(params![category, s], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u8))
        }) {
            return Ok(Some(row));
        }
    }
    if let Some(s) = mr_slug {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, trust_level FROM resource_translations WHERE category = ?1 AND LOWER(mr_slug) = LOWER(?2) LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        if let Ok(row) = stmt.query_row(params![category, s], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u8))
        }) {
            return Ok(Some(row));
        }
    }
    if !raw_name.is_empty() {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, trust_level FROM resource_translations WHERE category = ?1 AND LOWER(raw_name) = LOWER(?2) LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        if let Ok(row) = stmt.query_row(params![category, raw_name], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u8))
        }) {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

fn query_lookup_row_cached<P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
) -> Option<TranslationLookupResult> {
    let mut stmt = conn.prepare_cached(sql).ok()?;
    stmt.query_row(params, |row| {
        let zh_name: String = row.get(0)?;
        let zh_short_name: String = row.get(1)?;
        let summary_raw: String = row.get(2).unwrap_or_default();
        let wiki_raw: i64 = row.get(3).unwrap_or(0);
        let trust_level: i64 = row.get(4).unwrap_or(TRUST_VERIFIED as i64);
        let source_tag: String = row.get(5).unwrap_or_default();
        Ok(TranslationLookupResult {
            zh_name,
            zh_short_name,
            zh_summary: if summary_raw.trim().is_empty() {
                None
            } else {
                Some(summary_raw)
            },
            wiki_id: if wiki_raw > 0 {
                Some(wiki_raw as u32)
            } else {
                None
            },
            trust_level: trust_level as u8,
            source_tag,
        })
    })
    .ok()
}

/// Async helper to look up a single resource translation in `translations.db` without blocking Tokio.
pub async fn lookup_translation_async(
    category: AssetCategory,
    source: Option<String>,
    project_id: Option<String>,
    slug: Option<String>,
    mod_id: Option<String>,
    raw_name: Option<String>,
) -> Option<TranslationLookupResult> {
    tokio::task::spawn_blocking(move || {
        let db = TranslationDb::open_default().ok()?;
        db.lookup(
            &category,
            source.as_deref(),
            project_id.as_deref(),
            slug.as_deref(),
            mod_id.as_deref(),
            raw_name.as_deref(),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Search translation candidates for Chinese-to-English search augmentation.
#[tauri::command]
pub async fn search_translation_candidates(
    category: AssetCategory,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<TranslationSearchCandidate>, String> {
    let lim = limit.unwrap_or(15);
    tokio::task::spawn_blocking(move || {
        let db = TranslationDb::open_default()?;
        Ok(db.search_candidates(&category, &query, lim))
    })
    .await
    .map_err(|e| format!("Translation search task error: {}", e))?
}

#[tauri::command]
pub async fn get_translation_db_stats() -> Result<TranslationDbStats, String> {
    tokio::task::spawn_blocking(move || {
        let db = TranslationDb::open_default()?;
        db.get_stats()
    })
    .await
    .map_err(|e| format!("Translation stats task error: {}", e))?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackendTranslationMetaResponse {
    snapshot_version: Option<String>,
    snapshot_url: Option<String>,
    #[serde(default)]
    download_url: Option<String>,
    #[serde(default)]
    mirror_urls: Vec<String>,
    #[serde(default)]
    md5: Option<String>,
    #[serde(default)]
    updated_at: i64,
}

struct FetchedTranslationPayload {
    bytes: Vec<u8>,
    verified_md5: String,
    target_version: String,
    updated_at: i64,
}

fn collect_explicit_translation_candidates(meta: &BackendTranslationMetaResponse) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(dl) = &meta.download_url {
        let dl_clean = dl.trim();
        if !dl_clean.is_empty() && !candidates.contains(&dl_clean.to_string()) {
            candidates.push(dl_clean.to_string());
        }
    }
    for m in &meta.mirror_urls {
        let m_clean = m.trim();
        if !m_clean.is_empty() && !candidates.contains(&m_clean.to_string()) {
            candidates.push(m_clean.to_string());
        }
    }
    if let Some(snap) = &meta.snapshot_url {
        let snap_clean = snap.trim();
        if !snap_clean.is_empty() && !candidates.contains(&snap_clean.to_string()) {
            candidates.push(snap_clean.to_string());
        }
    }
    candidates
}

fn verify_candidate_payload(
    raw: Vec<u8>,
    candidate_url: &str,
    target_md5: &str,
    last_error: &mut String,
) -> Option<(Vec<u8>, String)> {
    match verify_downloaded_md5(&raw, target_md5) {
        Ok(verified_md5) => Some((raw, verified_md5)),
        Err(e) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::translation",
                url = %candidate_url,
                error = %e,
                "Discarding downloaded consensus dictionary due to MD5 mismatch"
            );
            *last_error = format!("{} failed checksum: {}", candidate_url, e);
            None
        }
    }
}

struct TranslationHttpCtx<'a> {
    manager: &'a crate::core::backend::BackendEndpointManager,
    client: &'a reqwest::Client,
    snap_opts: &'a crate::core::backend::BackendRequestOptions<'a>,
}

async fn try_backend_candidate(
    http: &TranslationHttpCtx<'_>,
    matched_ep: &str,
    backend_path: &str,
    candidate_url: &str,
    target_md5: &str,
    last_error: &mut String,
) -> Option<(Vec<u8>, String)> {
    let res = if !target_md5.is_empty() {
        http.manager
            .send_request(http.client, reqwest::Method::GET, backend_path, http.snap_opts)
            .await
    } else {
        http.manager
            .send_request_to_endpoint(
                http.client,
                matched_ep,
                reqwest::Method::GET,
                backend_path,
                http.snap_opts,
            )
            .await
    };
    match res {
        Ok(resp) if resp.status().is_success() => {
            verify_candidate_payload(resp.into_bytes(), candidate_url, target_md5, last_error)
        }
        Ok(resp) => {
            *last_error = format!("{} returned status {}", candidate_url, resp.status());
            None
        }
        Err(e) => {
            *last_error = format!("Request to {} failed: {}", candidate_url, e);
            None
        }
    }
}

async fn try_direct_candidate(
    client: &reqwest::Client,
    candidate_url: &str,
    target_md5: &str,
    last_error: &mut String,
) -> Option<(Vec<u8>, String)> {
    match client
        .get(candidate_url)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.bytes().await {
            Ok(b) => verify_candidate_payload(b.to_vec(), candidate_url, target_md5, last_error),
            Err(e) => {
                *last_error = format!("Failed to read bytes from {}: {}", candidate_url, e);
                None
            }
        },
        Ok(resp) => {
            *last_error = format!("{} returned status {}", candidate_url, resp.status());
            None
        }
        Err(e) => {
            *last_error = format!("Request to {} failed: {}", candidate_url, e);
            None
        }
    }
}

async fn try_download_translation_candidates(
    manager: &crate::core::backend::BackendEndpointManager,
    client: &reqwest::Client,
    candidates: &[String],
    target_md5: &str,
    last_error: &mut String,
) -> Option<(Vec<u8>, String)> {
    let snap_opts = crate::core::backend::BackendRequestOptions {
        signed: true,
        timeout: Some(std::time::Duration::from_secs(60)),
        ..Default::default()
    };

    let http = TranslationHttpCtx {
        manager,
        client,
        snap_opts: &snap_opts,
    };

    for candidate_url in candidates {
        tracing::info!(
            target: "dawnland_launcher_lib::translation",
            url = %candidate_url,
            "Downloading consensus dictionary"
        );
        let result = if let Some((matched_ep, backend_path)) =
            manager.match_backend_path(candidate_url)
        {
            try_backend_candidate(
                &http,
                &matched_ep,
                &backend_path,
                candidate_url,
                target_md5,
                last_error,
            )
            .await
        } else {
            try_direct_candidate(client, candidate_url, target_md5, last_error).await
        };
        if result.is_some() {
            return result;
        }
    }

    None
}

fn normalize_meta_md5(meta: &BackendTranslationMetaResponse) -> String {
    meta.md5
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn should_skip_translation_download(
    force: bool,
    needs_cfpa_cleanup: bool,
    local_version: &str,
    local_md5: &str,
    target_version: &str,
    target_md5: &str,
) -> bool {
    if force || needs_cfpa_cleanup {
        return false;
    }
    let md5_matches = !target_md5.is_empty() && !local_md5.is_empty() && local_md5 == target_md5;
    let version_matches = target_md5.is_empty()
        && !target_version.is_empty()
        && local_version == target_version;
    md5_matches || version_matches
}

async fn download_snapshot_with_md5(
    manager: &crate::core::backend::BackendEndpointManager,
    client: &reqwest::Client,
    target_md5: &str,
    target_version: &str,
    updated_at: i64,
    snap_opts: &crate::core::backend::BackendRequestOptions<'_>,
    last_error: &mut String,
) -> Option<FetchedTranslationPayload> {
    match manager
        .send_request(
            client,
            reqwest::Method::GET,
            "/api/translations/snapshot",
            snap_opts,
        )
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let raw = resp.into_bytes();
            match verify_downloaded_md5(&raw, target_md5) {
                Ok(verified_md5) => Some(FetchedTranslationPayload {
                    bytes: raw,
                    verified_md5,
                    target_version: target_version.to_string(),
                    updated_at,
                }),
                Err(e) => {
                    *last_error = format!("/api/translations/snapshot failed checksum: {}", e);
                    None
                }
            }
        }
        Ok(resp) => {
            *last_error = format!("/api/translations/snapshot returned status {}", resp.status());
            None
        }
        Err(e) => {
            *last_error = format!("Request to /api/translations/snapshot failed: {}", e);
            None
        }
    }
}

async fn download_snapshot_from_single_endpoint(
    http: &TranslationHttpCtx<'_>,
    endpoint: &str,
    target_md5: &str,
    target_version: &str,
    updated_at: i64,
    last_error: &mut String,
) -> Option<FetchedTranslationPayload> {
    match http
        .manager
        .send_request_to_endpoint(
            http.client,
            endpoint,
            reqwest::Method::GET,
            "/api/translations/snapshot",
            http.snap_opts,
        )
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let raw = resp.into_bytes();
            match verify_downloaded_md5(&raw, target_md5) {
                Ok(verified_md5) => Some(FetchedTranslationPayload {
                    bytes: raw,
                    verified_md5,
                    target_version: target_version.to_string(),
                    updated_at,
                }),
                Err(e) => {
                    *last_error = format!(
                        "{}/api/translations/snapshot failed checksum: {}",
                        endpoint, e
                    );
                    None
                }
            }
        }
        Ok(resp) => {
            *last_error = format!(
                "{}/api/translations/snapshot returned status {}",
                endpoint,
                resp.status()
            );
            None
        }
        Err(e) => {
            *last_error = format!(
                "Request to {}/api/translations/snapshot failed: {}",
                endpoint, e
            );
            None
        }
    }
}

async fn try_fallback_endpoints_for_snapshot(
    manager: &crate::core::backend::BackendEndpointManager,
    client: &reqwest::Client,
    excluded_endpoint: &str,
    meta_opts: &crate::core::backend::BackendRequestOptions<'_>,
    snap_opts: &crate::core::backend::BackendRequestOptions<'_>,
    last_error: &mut String,
) -> Option<FetchedTranslationPayload> {
    for other_ep in manager.endpoints() {
        if other_ep == excluded_endpoint {
            continue;
        }
        let other_meta_resp = match manager
            .send_request_to_endpoint(
                client,
                other_ep,
                reqwest::Method::GET,
                "/api/translations/meta",
                meta_opts,
            )
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                *last_error = format!(
                    "{}/api/translations/meta returned status {}",
                    other_ep,
                    r.status()
                );
                continue;
            }
            Err(e) => {
                *last_error = format!("Request to {}/api/translations/meta failed: {}", other_ep, e);
                continue;
            }
        };

        let other_meta: BackendTranslationMetaResponse = match other_meta_resp.json() {
            Ok(m) => m,
            Err(e) => {
                *last_error = format!("Invalid translation meta JSON from {}: {}", other_ep, e);
                continue;
            }
        };
        let other_version = other_meta.snapshot_version.clone().unwrap_or_default();
        let other_md5 = normalize_meta_md5(&other_meta);
        let other_candidates = collect_explicit_translation_candidates(&other_meta);

        if let Some((bytes, verified_md5)) = try_download_translation_candidates(
            manager,
            client,
            &other_candidates,
            &other_md5,
            last_error,
        )
        .await
        {
            manager.record_failover_to_endpoint(other_ep).await;
            return Some(FetchedTranslationPayload {
                bytes,
                verified_md5,
                target_version: other_version,
                updated_at: other_meta.updated_at,
            });
        }

        let http = TranslationHttpCtx {
            manager,
            client,
            snap_opts,
        };
        if let Some(payload) = download_snapshot_from_single_endpoint(
            &http,
            other_ep,
            &other_md5,
            &other_version,
            other_meta.updated_at,
            last_error,
        )
        .await
        {
            manager.record_failover_to_endpoint(other_ep).await;
            return Some(payload);
        }
    }
    None
}

async fn fetch_translation_snapshot_with_manager(
    manager: &crate::core::backend::BackendEndpointManager,
    client: &reqwest::Client,
    local_version: &str,
    local_md5: &str,
    needs_cfpa_cleanup: bool,
    force: bool,
) -> Result<Option<FetchedTranslationPayload>, String> {
    let meta_opts = crate::core::backend::BackendRequestOptions {
        signed: true,
        timeout: Some(std::time::Duration::from_secs(10)),
        ..Default::default()
    };

    let meta_resp = manager
        .send_request(client, reqwest::Method::GET, "/api/translations/meta", &meta_opts)
        .await
        .map_err(|e| format!("Failed to reach translation server: {}", e))?;
    let meta_endpoint = meta_resp.endpoint().to_string();

    if !meta_resp.status().is_success() {
        return Err(format!("Translation meta API returned {}", meta_resp.status()));
    }

    let meta: BackendTranslationMetaResponse = meta_resp
        .json()
        .map_err(|e| format!("Invalid translation meta JSON: {}", e))?;
    let target_version = meta.snapshot_version.clone().unwrap_or_default();
    let target_md5 = normalize_meta_md5(&meta);

    if should_skip_translation_download(
        force,
        needs_cfpa_cleanup,
        local_version,
        local_md5,
        &target_version,
        &target_md5,
    ) {
        return Ok(None);
    }

    let candidates = collect_explicit_translation_candidates(&meta);
    let mut last_error = String::new();

    if let Some((bytes, verified_md5)) =
        try_download_translation_candidates(manager, client, &candidates, &target_md5, &mut last_error)
            .await
    {
        return Ok(Some(FetchedTranslationPayload {
            bytes,
            verified_md5,
            target_version,
            updated_at: meta.updated_at,
        }));
    }

    let snap_opts = crate::core::backend::BackendRequestOptions {
        signed: true,
        timeout: Some(std::time::Duration::from_secs(60)),
        ..Default::default()
    };

    let payload = if !target_md5.is_empty() {
        download_snapshot_with_md5(
            manager,
            client,
            &target_md5,
            &target_version,
            meta.updated_at,
            &snap_opts,
            &mut last_error,
        )
        .await
    } else if let Some(same_ep_payload) = download_snapshot_from_single_endpoint(
        &TranslationHttpCtx {
            manager,
            client,
            snap_opts: &snap_opts,
        },
        &meta_endpoint,
        "",
        &target_version,
        meta.updated_at,
        &mut last_error,
    )
    .await
    {
        Some(same_ep_payload)
    } else {
        try_fallback_endpoints_for_snapshot(
            manager,
            client,
            &meta_endpoint,
            &meta_opts,
            &snap_opts,
            &mut last_error,
        )
        .await
    };

    payload.map(Some).ok_or_else(|| {
        format!(
            "Failed to download valid translation package from all candidate sources: {}",
            last_error
        )
    })
}

/// Sync latest consensus translations package from upstream/backend and write to local SQLite db.
#[tauri::command]
pub async fn sync_translations_from_backend(force_full: Option<bool>) -> Result<TranslationDbStats, String> {
    let (local_version, local_md5, needs_cfpa_cleanup) = tokio::task::spawn_blocking(|| {
        let db = TranslationDb::open_default()?;
        Ok::<_, String>((
            db.get_meta("snapshot_version").unwrap_or_default(),
            db.get_meta("snapshot_md5").unwrap_or_default(),
            db.get_meta("cleanup_cfpa_info_v1").as_deref() != Some("1"),
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    let force = force_full.unwrap_or(false);
    let Some(fetched) = fetch_translation_snapshot_with_manager(
        crate::core::backend::global(),
        get_http_client(),
        &local_version,
        &local_md5,
        needs_cfpa_cleanup,
        force,
    )
    .await?
    else {
        return get_translation_db_stats().await;
    };

    let bytes = fetched.bytes;
    let verified_md5 = fetched.verified_md5;
    let target_version = fetched.target_version;
    let meta_updated_at = fetched.updated_at;

    let entries = tokio::task::spawn_blocking(move || decode_snapshot_bytes(&bytes))
        .await
        .map_err(|e| e.to_string())??;

    let version_to_save = if !target_version.is_empty() && !target_version.starts_with("v-1794") && target_version != "latest" {
        target_version
    } else {
        chrono::Utc::now().format("v%Y.%m.%d").to_string()
    };
    let updated_to_save = meta_updated_at.max(now_unix_secs());

    tokio::task::spawn_blocking(move || {
        let db = TranslationDb::open_default()?;
        db.apply_synced_snapshot(&entries, &version_to_save, &verified_md5, updated_to_save)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn verify_downloaded_md5(bytes: &[u8], expected_md5: &str) -> Result<String, String> {
    let actual = format!("{:x}", md5::compute(bytes));
    let expected = expected_md5.trim().to_ascii_lowercase();
    if !expected.is_empty() && actual != expected {
        return Err(format!("MD5 mismatch: expected {}, got {}", expected, actual));
    }
    Ok(actual)
}

fn decode_snapshot_bytes(bytes: &[u8]) -> Result<Vec<TranslationEntry>, String> {
    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut decoder = GzDecoder::new(bytes);
        let mut decoded = String::new();
        decoder
            .read_to_string(&mut decoded)
            .map_err(|e| format!("Failed to gunzip snapshot: {}", e))?;
        serde_json::from_str(&decoded).map_err(|e| format!("Invalid gunzipped snapshot JSON: {}", e))
    } else {
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid snapshot JSON: {}", e))
    }
}

/// Save a user-defined Chinese translation override locally.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn set_custom_resource_translation(
    category: AssetCategory,
    source: Option<String>,
    project_id: Option<String>,
    slug: Option<String>,
    raw_name: Option<String>,
    zh_name: String,
    instance_id: Option<String>,
    rel_path: Option<String>,
) -> Result<TranslationLookupResult, String> {
    let trimmed_zh = zh_name.trim().to_string();
    if trimmed_zh.is_empty() {
        return Err("Translation name cannot be empty".to_string());
    }
    let short = extract_short_zh_name(&trimmed_zh);
    let cat_key = category_to_key(&category).to_string();
    let src_lower = source.clone().unwrap_or_default().to_ascii_lowercase();

    let mut effective_project_id = project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // Sanitize polluted modpack project IDs and update assets.json display_name_zh when instance_id is supplied
    if let Some(iid) = instance_id.as_deref() {
        if crate::core::fs_utils::is_safe_single_name(iid) {
            let _lock = crate::core::manager::MANIFEST_LOCK.lock().await;
            let instance_dir = crate::core::mojang::get_minecraft_base()
                .join("versions")
                .join(iid);
            let assets_path = instance_dir.join("assets.json");
            if assets_path.exists() {
                if let Ok(content) = tokio::fs::read_to_string(&assets_path).await {
                    if let Ok(mut manifest) =
                        serde_json::from_str::<crate::models::instance::AssetManifest>(&content)
                    {
                        let (polluted, mut changed) =
                            crate::core::resource_rename_ops::sanitize_polluted_modpack_manifest(
                                &instance_dir,
                                &mut manifest,
                            )
                            .await;
                        if let Some(ref pid) = effective_project_id {
                            if polluted.contains(pid) {
                                effective_project_id = None;
                            }
                        }
                        if let Some(rp) = rel_path.as_deref() {
                            if let Some(record) = manifest.assets.get_mut(rp) {
                                record.display_name_zh = Some(trimmed_zh.clone());
                                changed = true;
                            }
                        }
                        if changed {
                            if let Ok(json_str) = serde_json::to_string_pretty(&manifest) {
                                let _ = crate::core::fs_utils::write_file_atomic(
                                    &assets_path,
                                    json_str.as_bytes(),
                                )
                                .await;
                            }
                        }
                    }
                }
            }
        }
    }

    let clean_slug = slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("examplemod"))
        .map(str::to_string);
    let clean_raw_name = raw_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if effective_project_id.is_some() || clean_slug.is_some() || clean_raw_name.is_some() {
        let (cf_pid, mr_pid) = match src_lower.as_str() {
            "curseforge" => (effective_project_id.clone(), None),
            "modrinth" => (None, effective_project_id.clone()),
            _ => (None, None),
        };
        let (cf_slug, mr_slug) = match src_lower.as_str() {
            "curseforge" => (clean_slug.clone(), None),
            "modrinth" => (None, clean_slug.clone()),
            _ => (clean_slug.clone(), clean_slug.clone()),
        };

        let entry = TranslationEntry {
            category: cat_key,
            cf_project_id: cf_pid,
            cf_slug,
            mr_project_id: mr_pid,
            mr_slug,
            mod_ids: String::new(),
            raw_name: clean_raw_name.unwrap_or_default(),
            zh_name: trimmed_zh.clone(),
            zh_short_name: short.clone(),
            zh_aliases: String::new(),
            zh_summary: String::new(),
            wiki_id: 0,
            trust_level: TRUST_USER,
            source_tag: "user".to_string(),
            updated_at: now_unix_secs(),
        };

        tokio::task::spawn_blocking(move || {
            let db = TranslationDb::open_default()?;
            db.upsert_entries_batch(&[entry])
        })
        .await
        .map_err(|e| e.to_string())??;
    }

    Ok(TranslationLookupResult {
        zh_name: trimmed_zh,
        zh_short_name: short,
        zh_summary: None,
        wiki_id: None,
        trust_level: TRUST_USER,
        source_tag: "user".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_golden_consensus_seed_accuracy() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();
        db.seed_builtin_consensus().unwrap();

        let cases = [
            (AssetCategory::Mod, "create", "机械动力"),
            (AssetCategory::Mod, "applied-energistics-2", "应用能源2"),
            (AssetCategory::Mod, "mekanism", "通用机械"),
            (AssetCategory::Mod, "botania", "植物魔法"),
            (AssetCategory::Mod, "tinkers-construct", "匠魂"),
            (AssetCategory::Mod, "farmers-delight", "农夫乐事"),
            (AssetCategory::Mod, "waystones", "传送石碑"),
            (AssetCategory::Mod, "appleskin", "苹果皮"),
            (AssetCategory::Mod, "sophisticated-backpacks", "精妙背包"),
            (AssetCategory::ShaderPack, "complementary-reimagined", "互补光影重制版"),
            (AssetCategory::ResourcePack, "fresh-animations", "灵动动画"),
        ];

        for (cat, slug, expected_short) in cases {
            let found = db
                .lookup(&cat, None, None, Some(slug), None, None)
                .unwrap_or_else(|| panic!("Missing golden consensus entry for {}", slug));
            assert_eq!(found.zh_short_name, expected_short);
            assert_eq!(found.trust_level, TRUST_VERIFIED);
        }
    }

    #[test]
    fn test_trust_level_monotonic_protection() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        // 1. Insert AI draft first
        let ai_entry = TranslationEntry {
            category: "mod".to_string(),
            cf_project_id: None,
            cf_slug: Some("demo-mod".to_string()),
            mr_project_id: None,
            mr_slug: Some("demo-mod".to_string()),
            mod_ids: String::new(),
            raw_name: "Demo Mod".to_string(),
            zh_name: "演示模组机翻".to_string(),
            zh_short_name: "演示模组机翻".to_string(),
            zh_aliases: String::new(),
            zh_summary: String::new(),
            wiki_id: 0,
            trust_level: TRUST_AI_DRAFT,
            source_tag: "remote_ai".to_string(),
            updated_at: 100,
        };
        db.upsert_entries_batch(&[ai_entry]).unwrap();

        // 2. Verified entry MUST upgrade AI draft
        let verified_entry = TranslationEntry {
            category: "mod".to_string(),
            cf_project_id: None,
            cf_slug: Some("demo-mod".to_string()),
            mr_project_id: None,
            mr_slug: Some("demo-mod".to_string()),
            mod_ids: String::new(),
            raw_name: "Demo Mod".to_string(),
            zh_name: "公认模组名".to_string(),
            zh_short_name: "公认模组名".to_string(),
            zh_aliases: String::new(),
            zh_summary: String::new(),
            wiki_id: 999,
            trust_level: TRUST_VERIFIED,
            source_tag: "consensus".to_string(),
            updated_at: 200,
        };
        db.upsert_entries_batch(std::slice::from_ref(&verified_entry)).unwrap();
        let res = db
            .lookup(&AssetCategory::Mod, None, None, Some("demo-mod"), None, None)
            .unwrap();
        assert_eq!(res.zh_short_name, "公认模组名");
        assert_eq!(res.trust_level, TRUST_VERIFIED);

        // 3. User override MUST NOT be overwritten by verified entry
        let user_entry = TranslationEntry {
            zh_name: "我的自定义名".to_string(),
            zh_short_name: "我的自定义名".to_string(),
            trust_level: TRUST_USER,
            source_tag: "user".to_string(),
            updated_at: 300,
            ..verified_entry.clone()
        };
        db.upsert_entries_batch(&[user_entry]).unwrap();
        db.upsert_entries_batch(&[verified_entry]).unwrap();

        let res2 = db
            .lookup(&AssetCategory::Mod, None, None, Some("demo-mod"), None, None)
            .unwrap();
        assert_eq!(res2.zh_short_name, "我的自定义名");
        assert_eq!(res2.trust_level, TRUST_USER);
    }

    #[test]
    fn test_chinese_search_candidates() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();
        db.seed_builtin_consensus().unwrap();

        let hits = db.search_candidates(&AssetCategory::Mod, "机械动力", 10);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].mr_slug.as_deref(), Some("create"));

        let alias_hits = db.search_candidates(&AssetCategory::Mod, "AE2", 10);
        assert!(alias_hits
            .iter()
            .any(|c| c.cf_slug.as_deref() == Some("applied-energistics-2")));
    }

    #[test]
    fn test_lookup_mod_identity_verified_and_conflict_guards() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        let verified_iris = TranslationEntry {
            category: "mod".to_string(),
            cf_project_id: Some("455508".to_string()),
            cf_slug: Some("irisshaders".to_string()),
            mr_project_id: Some("YL57xq9U".to_string()),
            mr_slug: Some("iris".to_string()),
            mod_ids: "iris".to_string(),
            raw_name: "Iris Shaders".to_string(),
            zh_name: "Iris光影".to_string(),
            zh_short_name: "Iris光影".to_string(),
            zh_aliases: String::new(),
            zh_summary: String::new(),
            wiki_id: 3864,
            trust_level: TRUST_VERIFIED,
            source_tag: "consensus".to_string(),
            updated_at: 100,
        };

        let ai_draft_mod = TranslationEntry {
            category: "mod".to_string(),
            cf_project_id: Some("999001".to_string()),
            cf_slug: Some("ai-only-mod".to_string()),
            mr_project_id: Some("aiOnlyMr".to_string()),
            mr_slug: Some("ai-only-mod".to_string()),
            mod_ids: "ai_only".to_string(),
            raw_name: "AI Only Mod".to_string(),
            zh_name: "机翻模组".to_string(),
            zh_short_name: "机翻模组".to_string(),
            zh_aliases: String::new(),
            zh_summary: String::new(),
            wiki_id: 0,
            trust_level: TRUST_AI_DRAFT,
            source_tag: "remote_ai".to_string(),
            updated_at: 100,
        };

        db.upsert_entries_batch(&[verified_iris, ai_draft_mod])
            .unwrap();

        // Insert two rows sharing `cf_slug = 'shared-slug'` directly (bypassing upsert_entries_batch
        // deduplication) to simulate a slug collision in a populated translations database.
        {
            let conn = db.connect().unwrap();
            conn.execute(
                "INSERT INTO resource_translations (
                    category, cf_project_id, cf_slug, mr_project_id, mr_slug,
                    mod_ids, raw_name, zh_name, zh_short_name, zh_aliases,
                    zh_summary, wiki_id, trust_level, source_tag, updated_at
                ) VALUES ('mod', '111111', 'shared-slug', 'mrOther', 'other-mr-slug', 'other_mod', 'Other Mod', '其他模组', '其他模组', '', '', 1, ?1, 'user', 200)",
                params![TRUST_USER as i64],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO resource_translations (
                    category, cf_project_id, cf_slug, mr_project_id, mr_slug,
                    mod_ids, raw_name, zh_name, zh_short_name, zh_aliases,
                    zh_summary, wiki_id, trust_level, source_tag, updated_at
                ) VALUES ('mod', NULL, 'shared-slug', 'mrSharedTarget', 'shared-target', 'shared_target', 'Shared Target', '目标模组', '目标模组', '', '', 2, ?1, 'consensus', 100)",
                params![TRUST_VERIFIED as i64],
            )
            .unwrap();
        }

        // 1. Exact project_id lookup returns full cross-platform hints
        let by_pid = db
            .lookup_mod_identity("modrinth", "YL57xq9U", "iris")
            .unwrap()
            .expect("should resolve by exact mr_project_id");
        assert_eq!(by_pid.cf_project_id.as_deref(), Some("455508"));
        assert_eq!(by_pid.cf_slug.as_deref(), Some("irisshaders"));
        assert_eq!(by_pid.mr_project_id.as_deref(), Some("YL57xq9U"));
        assert_eq!(by_pid.mr_slug.as_deref(), Some("iris"));
        assert_eq!(by_pid.mod_ids, vec!["iris".to_string()]);
        assert_eq!(by_pid.raw_name.as_deref(), Some("Iris Shaders"));

        // 2. Fallback to exact slug on the SAME platform when project_id is absent
        let by_slug = db
            .lookup_mod_identity("curseforge", "", "IrIsShAdErS")
            .unwrap()
            .expect("should resolve by exact case-insensitive cf_slug");
        assert_eq!(by_slug.mr_project_id.as_deref(), Some("YL57xq9U"));

        // 3. Rejects cross-column slug matches (cf_slug must NOT match a Modrinth lookup)
        assert_eq!(
            db.lookup_mod_identity("modrinth", "", "irisshaders")
                .unwrap(),
            None
        );

        // 4. Rejects unknown/unrecognized sources
        assert_eq!(
            db.lookup_mod_identity("unknown", "455508", "irisshaders")
                .unwrap(),
            None
        );

        // 5. Rejects TRUST_AI_DRAFT rows
        assert_eq!(
            db.lookup_mod_identity("curseforge", "999001", "ai-only-mod")
                .unwrap(),
            None
        );
        assert_eq!(
            db.lookup_mod_identity("modrinth", "", "ai-only-mod")
                .unwrap(),
            None
        );

        // 6. Rejects slug fallback when same-platform project_id conflicts and no compatible row exists
        assert_eq!(
            db.lookup_mod_identity("modrinth", "DIFFERENT_MR_ID", "iris")
                .unwrap(),
            None
        );
        assert_eq!(
            db.lookup_mod_identity("curseforge", "123456", "irisshaders")
                .unwrap(),
            None
        );

        // 7. On a slug collision where a higher-trust row has a conflicting cf_project_id,
        // the SQL filter skips it and still resolves the compatible row.
        let by_non_conflicting_slug = db
            .lookup_mod_identity("curseforge", "222222", "shared-slug")
            .unwrap()
            .expect("conflicting higher-trust row must not shadow compatible row");
        assert_eq!(
            by_non_conflicting_slug.mr_project_id.as_deref(),
            Some("mrSharedTarget")
        );

        // 8. Verify EXPLAIN QUERY PLAN uses the LOWER(cf_slug)/LOWER(mr_slug) expression indexes
        let conn = db.connect().unwrap();
        let mut cf_stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT cf_project_id, cf_slug, mr_project_id, mr_slug, mod_ids, raw_name
                 FROM resource_translations
                 WHERE category = 'mod'
                   AND LOWER(cf_slug) = LOWER(?1)
                   AND trust_level >= ?2
                   AND (?3 = '' OR cf_project_id IS NULL OR cf_project_id = '' OR cf_project_id = ?3)
                 ORDER BY trust_level DESC LIMIT 1",
            )
            .unwrap();
        let cf_plan: Vec<String> = cf_stmt
            .query_map(params!["irisshaders", TRUST_VERIFIED as i64, "455508"], |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            cf_plan.iter().any(|d| d.contains("idx_rt_cf_slug_lower")),
            "expected idx_rt_cf_slug_lower in CF query plan: {:?}",
            cf_plan
        );

        let mut mr_stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT cf_project_id, cf_slug, mr_project_id, mr_slug, mod_ids, raw_name
                 FROM resource_translations
                 WHERE category = 'mod'
                   AND LOWER(mr_slug) = LOWER(?1)
                   AND trust_level >= ?2
                   AND (?3 = '' OR mr_project_id IS NULL OR mr_project_id = '' OR mr_project_id = ?3)
                 ORDER BY trust_level DESC LIMIT 1",
            )
            .unwrap();
        let mr_plan: Vec<String> = mr_stmt
            .query_map(params!["iris", TRUST_VERIFIED as i64, "YL57xq9U"], |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            mr_plan.iter().any(|d| d.contains("idx_rt_mr_slug_lower")),
            "expected idx_rt_mr_slug_lower in MR query plan: {:?}",
            mr_plan
        );
    }

    #[test]
    fn test_compact_snapshot_deserialization() {
        let compact_json = r#"[
            {"category":"mod","zhName":"机械动力 (Create)","mrSlug":"create","modIds":"create","wikiId":2973},
            {"category":"mod","zhName":"未覆盖模组 (Uncovered)","mrSlug":"uncovered-mod","trustLevel":1,"sourceTag":"ai_draft"},
            {"category":"shaderpack","zhName":"光子光影 (Photon Shaders)","mrSlug":"photon-shader","mrProjectId":"lLqFfGNs"}
        ]"#
        .as_bytes();
        let entries = decode_snapshot_bytes(compact_json).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].trust_level, TRUST_VERIFIED);
        assert_eq!(entries[0].source_tag, "consensus");
        assert_eq!(entries[1].trust_level, TRUST_AI_DRAFT);
        assert_eq!(entries[1].source_tag, "ai_draft");
        assert_eq!(entries[2].category, "shaderpack");
        assert_eq!(entries[2].mr_project_id.as_deref(), Some("lLqFfGNs"));
    }

    #[test]
    fn test_cleanup_legacy_cfpa_info_pollution() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        db.upsert_entries_batch(&[
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("305840".to_string()),
                cf_slug: Some("absent-by-design".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: "absent_by_design".to_string(),
                raw_name: "Absent by Design".to_string(),
                zh_name: "Absent by Design".to_string(),
                zh_short_name: "Absent by Design".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_AUTHOR_LANG,
                source_tag: "cfpa_info".to_string(),
                updated_at: 100,
            },
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: None,
                cf_slug: Some("local-jar-mod".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: "localjarmod".to_string(),
                raw_name: "Local Jar Mod".to_string(),
                zh_name: "本地模组名".to_string(),
                zh_short_name: "本地模组名".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_AUTHOR_LANG,
                source_tag: "jar_zh_cn".to_string(),
                updated_at: 100,
            },
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("123".to_string()),
                cf_slug: Some("user-mod".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: String::new(),
                raw_name: "User Mod".to_string(),
                zh_name: "用户自定义模组".to_string(),
                zh_short_name: "用户自定义模组".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_USER,
                source_tag: "user".to_string(),
                updated_at: 100,
            },
        ])
        .unwrap();

        let deleted = db.cleanup_legacy_cfpa_info_once().unwrap();
        assert_eq!(deleted, 1);
        assert!(db
            .lookup(&AssetCategory::Mod, Some("curseforge"), Some("305840"), None, None, None)
            .is_none());
        assert_eq!(
            db.lookup(&AssetCategory::Mod, None, None, Some("local-jar-mod"), None, None)
                .unwrap()
                .zh_short_name,
            "本地模组名"
        );
        assert_eq!(
            db.lookup(&AssetCategory::Mod, Some("curseforge"), Some("123"), None, None, None)
                .unwrap()
                .zh_short_name,
            "用户自定义模组"
        );

        // Second invocation is an idempotent no-op
        assert_eq!(db.cleanup_legacy_cfpa_info_once().unwrap(), 0);
    }

    #[test]
    fn test_raw_name_lower_index_used() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();
        let conn = db.connect().unwrap();
        let mut stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT id, trust_level FROM resource_translations
                 WHERE category = ?1 AND LOWER(raw_name) = LOWER(?2) LIMIT 1",
            )
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(params!["mod", "Create"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            plan.iter().any(|d| d.contains("idx_rt_raw_name_lower")),
            "expected idx_rt_raw_name_lower in query plan: {:?}",
            plan
        );
    }

    #[test]
    fn test_large_batch_upsert_and_non_mod_lookup() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        let mut entries: Vec<TranslationEntry> = (0..5000)
            .map(|i| TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some(format!("{}", 100000 + i)),
                cf_slug: Some(format!("test-mod-{}", i)),
                mr_project_id: Some(format!("mr{:06}", i)),
                mr_slug: Some(format!("test-mod-{}", i)),
                mod_ids: format!("test_mod_{}", i),
                raw_name: format!("Test Mod {}", i),
                zh_name: format!("测试模组 {} (Test Mod {})", i, i),
                zh_short_name: format!("测试模组 {}", i),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: (i + 1) as u32,
                trust_level: TRUST_VERIFIED,
                source_tag: "hmcl_mcmod".to_string(),
                updated_at: 1000,
            })
            .collect();

        entries.push(TranslationEntry {
            category: "shaderpack".to_string(),
            cf_project_id: None,
            cf_slug: None,
            mr_project_id: Some("lLqFfGNs".to_string()),
            mr_slug: Some("photon-shader".to_string()),
            mod_ids: String::new(),
            raw_name: "Photon Shaders".to_string(),
            zh_name: "光子光影 (Photon Shaders)".to_string(),
            zh_short_name: "光子光影".to_string(),
            zh_aliases: "光子;Photon".to_string(),
            zh_summary: String::new(),
            wiki_id: 0,
            trust_level: TRUST_VERIFIED,
            source_tag: "dawnland_seed".to_string(),
            updated_at: 1000,
        });

        db.upsert_entries_batch(&entries).unwrap();
        let stats = db.get_stats().unwrap();
        assert_eq!(stats.total_entries, 5001);

        let mod_hit = db
            .lookup(&AssetCategory::Mod, Some("modrinth"), Some("mr004999"), None, None, None)
            .unwrap();
        assert_eq!(mod_hit.zh_short_name, "测试模组 4999");

        let shader_hit = db
            .lookup(&AssetCategory::ShaderPack, Some("modrinth"), None, Some("photon-shader"), None, None)
            .unwrap();
        assert_eq!(shader_hit.zh_short_name, "光子光影");
    }

    #[test]
    fn test_mod_ids_inverted_index_query_plan_and_lookup() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        db.upsert_entries_batch(&[
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("328085".to_string()),
                cf_slug: Some("create".to_string()),
                mr_project_id: Some("LNytGWDc".to_string()),
                mr_slug: Some("create".to_string()),
                mod_ids: "create;flywheel".to_string(),
                raw_name: "Create".to_string(),
                zh_name: "机械动力 (Create)".to_string(),
                zh_short_name: "机械动力".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 2973,
                trust_level: TRUST_VERIFIED,
                source_tag: "dawnland_seed".to_string(),
                updated_at: 100,
            },
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("900001".to_string()),
                cf_slug: Some("legacy-cfpa".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: "legacy_cfpa_mod".to_string(),
                raw_name: "Legacy CFPA".to_string(),
                zh_name: "Legacy CFPA".to_string(),
                zh_short_name: "Legacy CFPA".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_AUTHOR_LANG,
                source_tag: "cfpa_info".to_string(),
                updated_at: 100,
            },
        ])
        .unwrap();

        let session = db.open_lookup_session().unwrap();
        let by_primary = session
            .lookup(&AssetCategory::Mod, None, None, None, Some("Create"), None)
            .unwrap();
        assert_eq!(by_primary.zh_short_name, "机械动力");

        let by_secondary = session
            .lookup(&AssetCategory::Mod, None, None, None, Some("flywheel"), None)
            .unwrap();
        assert_eq!(by_secondary.zh_short_name, "机械动力");

        // Verify EXPLAIN QUERY PLAN uses idx_rtmi_lookup without scanning resource_translations
        let conn = db.connect().unwrap();
        let mut stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT t.zh_name, t.zh_short_name, t.zh_summary, t.wiki_id, t.trust_level, t.source_tag
                 FROM resource_translation_mod_ids m
                 INNER JOIN resource_translations t ON t.id = m.translation_id
                 WHERE m.category = ?1 AND m.mod_id = ?2
                 ORDER BY m.trust_level DESC
                 LIMIT 1",
            )
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(params!["mod", "flywheel"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            plan.iter().any(|d| d.contains("idx_rtmi_lookup")),
            "expected idx_rtmi_lookup in query plan: {:?}",
            plan
        );
        assert!(
            !plan.iter().any(|d| d.contains("SCAN resource_translations")),
            "unexpected full scan in query plan: {:?}",
            plan
        );
        drop(stmt);
        drop(conn);

        // Cleanup removes inverted index rows as well
        assert_eq!(db.cleanup_legacy_cfpa_info().unwrap(), 1);
        assert!(session
            .lookup(&AssetCategory::Mod, None, None, None, Some("legacy_cfpa_mod"), None)
            .is_none());
    }

    #[test]
    fn test_lookup_session_batch_performance_on_large_db() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        let entries: Vec<TranslationEntry> = (0..5000)
            .map(|i| TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: None,
                cf_slug: Some(format!("slug-{}", i)),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: format!("mod_id_{};alias_mod_{}", i, i),
                raw_name: format!("Raw Mod {}", i),
                zh_name: format!("模组 {} (Raw Mod {})", i, i),
                zh_short_name: format!("模组 {}", i),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: (i + 1) as u32,
                trust_level: TRUST_VERIFIED,
                source_tag: "hmcl_mcmod".to_string(),
                updated_at: 1000,
            })
            .collect();
        db.upsert_entries_batch(&entries).unwrap();

        let session = db.open_lookup_session().unwrap();
        for i in (0..3000).step_by(10) {
            let hit = session
                .lookup(
                    &AssetCategory::Mod,
                    None,
                    None,
                    None,
                    Some(&format!("alias_mod_{}", i)),
                    None,
                )
                .unwrap();
            assert_eq!(hit.zh_short_name, format!("模组 {}", i));
        }
    }

    #[test]
    fn test_verify_downloaded_md5() {
        let payload = b"[{\"category\":\"mod\",\"zhName\":\"Test\"}]";
        let expected = format!("{:x}", md5::compute(payload));

        assert_eq!(verify_downloaded_md5(payload, "").unwrap(), expected);
        assert_eq!(
            verify_downloaded_md5(payload, &expected.to_ascii_uppercase()).unwrap(),
            expected
        );
        let err = verify_downloaded_md5(payload, "00000000000000000000000000000000").unwrap_err();
        assert!(err.contains("MD5 mismatch"));
    }

    #[test]
    fn test_apply_synced_snapshot_atomic_cleanup_and_meta() {
        let dir = tempdir().unwrap();
        let db = TranslationDb::open_at(dir.path().join("translations.db")).unwrap();

        // Seed legacy cfpa_info, local jar translation, and user override
        db.upsert_entries_batch(&[
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("305840".to_string()),
                cf_slug: Some("absent-by-design".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: "absent_by_design".to_string(),
                raw_name: "Absent by Design".to_string(),
                zh_name: "Absent by Design".to_string(),
                zh_short_name: "Absent by Design".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_AUTHOR_LANG,
                source_tag: "cfpa_info".to_string(),
                updated_at: 100,
            },
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: None,
                cf_slug: Some("local-jar".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: "local_jar".to_string(),
                raw_name: "Local Jar".to_string(),
                zh_name: "本地模组".to_string(),
                zh_short_name: "本地模组".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_AUTHOR_LANG,
                source_tag: "jar_zh_cn".to_string(),
                updated_at: 100,
            },
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("123".to_string()),
                cf_slug: Some("user-mod".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: String::new(),
                raw_name: "User Mod".to_string(),
                zh_name: "用户自定义".to_string(),
                zh_short_name: "用户自定义".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_USER,
                source_tag: "user".to_string(),
                updated_at: 100,
            },
        ])
        .unwrap();

        let synced = vec![
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("328085".to_string()),
                cf_slug: Some("create".to_string()),
                mr_project_id: Some("LNytGWDc".to_string()),
                mr_slug: Some("create".to_string()),
                mod_ids: "create;flywheel".to_string(),
                raw_name: "Create".to_string(),
                zh_name: "机械动力 (Create)".to_string(),
                zh_short_name: "机械动力".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 2973,
                trust_level: TRUST_VERIFIED,
                source_tag: "dawnland_seed".to_string(),
                updated_at: 200,
            },
            // Even if a stale mirror snapshot still includes legacy cfpa_info rows,
            // apply_synced_snapshot must filter them out.
            TranslationEntry {
                category: "mod".to_string(),
                cf_project_id: Some("305841".to_string()),
                cf_slug: Some("stale-cfpa-mod".to_string()),
                mr_project_id: None,
                mr_slug: None,
                mod_ids: "stale_cfpa_mod".to_string(),
                raw_name: "Stale CFPA Mod".to_string(),
                zh_name: "Stale CFPA Mod".to_string(),
                zh_short_name: "Stale CFPA Mod".to_string(),
                zh_aliases: String::new(),
                zh_summary: String::new(),
                wiki_id: 0,
                trust_level: TRUST_AUTHOR_LANG,
                source_tag: "cfpa_info".to_string(),
                updated_at: 200,
            },
        ];

        let stats = db
            .apply_synced_snapshot(&synced, "v2026.12.07", "deadbeefmd5", 1700000200)
            .unwrap();
        assert_eq!(stats.snapshot_version, "v2026.12.07");
        assert_eq!(stats.last_sync_at, 1700000200);
        assert_eq!(db.get_meta("snapshot_md5").as_deref(), Some("deadbeefmd5"));
        assert_eq!(db.get_meta("cleanup_cfpa_info_v1").as_deref(), Some("1"));

        // Legacy cfpa_info rows (both pre-existing and in snapshot) are absent
        assert!(db
            .lookup(&AssetCategory::Mod, None, None, None, Some("absent_by_design"), None)
            .is_none());
        assert!(db
            .lookup(&AssetCategory::Mod, None, None, None, Some("stale_cfpa_mod"), None)
            .is_none());

        // Subsequent sync after cleanup_cfpa_info_v1 = '1' must also refuse cfpa_info placeholders
        db.apply_synced_snapshot(&synced, "v2026.12.08", "deadbeefmd5_2", 1700000300)
            .unwrap();
        assert!(db
            .lookup(&AssetCategory::Mod, None, None, None, Some("stale_cfpa_mod"), None)
            .is_none());
        assert_eq!(
            db.lookup(&AssetCategory::Mod, None, None, None, Some("local_jar"), None)
                .unwrap()
                .zh_short_name,
            "本地模组"
        );
        assert_eq!(
            db.lookup(&AssetCategory::Mod, Some("curseforge"), Some("123"), None, None, None)
                .unwrap()
                .zh_short_name,
            "用户自定义"
        );
        assert_eq!(
            db.lookup(&AssetCategory::Mod, None, None, None, Some("flywheel"), None)
                .unwrap()
                .zh_short_name,
            "机械动力"
        );
    }

    #[test]
    fn test_backfill_mod_ids_index_once_transactional() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("translations.db");
        let db = TranslationDb::open_at(db_path.clone()).unwrap();

        // Simulate a legacy DB row inserted before resource_translation_mod_ids existed
        {
            let conn = db.connect().unwrap();
            conn.execute(
                "INSERT INTO resource_translations (
                    category, cf_project_id, cf_slug, mr_project_id, mr_slug,
                    mod_ids, raw_name, zh_name, zh_short_name, zh_aliases,
                    zh_summary, wiki_id, trust_level, source_tag, updated_at
                ) VALUES ('mod', NULL, 'legacy-mod', NULL, NULL, 'legacy_a;Legacy_B', 'Legacy Mod', '旧版模组', '旧版模组', '', '', 1, ?1, 'consensus', 100)",
                params![TRUST_VERIFIED as i64],
            )
            .unwrap();
            conn.execute("DELETE FROM translation_meta WHERE key = 'mod_ids_index_v1'", [])
                .unwrap();
        }

        // Re-opening runs backfill_mod_ids_index_once atomically inside an immediate transaction
        let reopened = TranslationDb::open_at(db_path).unwrap();
        assert_eq!(reopened.get_meta("mod_ids_index_v1").as_deref(), Some("1"));
        assert_eq!(
            reopened
                .lookup(&AssetCategory::Mod, None, None, None, Some("legacy_b"), None)
                .unwrap()
                .zh_short_name,
            "旧版模组"
        );
    }

    #[tokio::test]
    async fn test_translation_sync_fallback_snapshot_fails_over_coherently_without_md5() {
        let mut server_a = mockito::Server::new_async().await;
        let mut server_b = mockito::Server::new_async().await;

        let _ping_a = server_a.mock("GET", "/ping").with_status(200).create_async().await;
        let _ping_b = server_b.mock("GET", "/ping").with_status(503).create_async().await;

        // Server A returns meta v1 (no MD5, no explicit URLs), then fails on /snapshot.
        let _meta_a = server_a
            .mock("GET", "/api/translations/meta")
            .with_status(200)
            .with_body(r#"{"snapshotVersion":"v-from-a","updatedAt":1000}"#)
            .expect(1)
            .create_async()
            .await;
        let _snap_a = server_a
            .mock("GET", "/api/translations/snapshot")
            .with_status(502)
            .expect(1)
            .create_async()
            .await;

        // Server B has coherent v2 meta + snapshot; must NOT pair v-from-a with B's snapshot!
        let _meta_b = server_b
            .mock("GET", "/api/translations/meta")
            .with_status(200)
            .with_body(r#"{"snapshotVersion":"v-from-b","updatedAt":2000}"#)
            .expect(1)
            .create_async()
            .await;
        let _snap_b = server_b
            .mock("GET", "/api/translations/snapshot")
            .with_status(200)
            .with_body(r#"[]"#)
            .expect(1)
            .create_async()
            .await;

        let manager = crate::core::backend::BackendEndpointManager::new(vec![
            server_a.url(),
            server_b.url(),
        ]);
        let fetched = fetch_translation_snapshot_with_manager(
            &manager,
            get_http_client(),
            "",
            "",
            false,
            false,
        )
        .await
        .expect("should fail over to server B coherently")
        .expect("payload should be downloaded");

        assert_eq!(fetched.target_version, "v-from-b");
        assert_eq!(fetched.updated_at, 2000);
        assert_eq!(fetched.bytes, b"[]");
    }

    #[tokio::test]
    async fn test_translation_sync_signs_snapshot_url_pointing_to_primary_when_fallback_active() {
        let mut primary = mockito::Server::new_async().await;
        let mut fallback = mockito::Server::new_async().await;

        // Probe selects fallback because primary /ping returns 503.
        let _ping_primary = primary.mock("GET", "/ping").with_status(503).create_async().await;
        let _ping_fallback = fallback.mock("GET", "/ping").with_status(200).create_async().await;

        let snap_url_on_primary = format!("{}/api/translations/snapshot?v=9", primary.url());
        let meta_body = serde_json::json!({
            "snapshotVersion": "v9",
            "snapshotUrl": snap_url_on_primary,
            "updatedAt": 9000
        })
        .to_string();

        let _meta_fallback = fallback
            .mock("GET", "/api/translations/meta")
            .with_status(200)
            .with_body(meta_body)
            .expect(1)
            .create_async()
            .await;
        let snap_primary_signed = primary
            .mock("GET", "/api/translations/snapshot?v=9")
            .match_header("x-launcher-time", mockito::Matcher::Any)
            .match_header("x-launcher-signature", mockito::Matcher::Any)
            .with_status(200)
            .with_body(r#"[]"#)
            .expect(1)
            .create_async()
            .await;

        let manager = crate::core::backend::BackendEndpointManager::new(vec![
            primary.url(),
            fallback.url(),
        ]);
        let fetched = fetch_translation_snapshot_with_manager(
            &manager,
            get_http_client(),
            "",
            "",
            false,
            false,
        )
        .await
        .expect("should sign snapshot_url pointing to primary even when fallback is active")
        .expect("payload should be downloaded");

        assert_eq!(fetched.target_version, "v9");
        snap_primary_signed.assert_async().await;
    }

    fn compute_md5_hex(data: &[u8]) -> String {
        format!("{:x}", md5::compute(data))
    }

    #[test]
    fn test_collect_explicit_translation_candidates_and_verify_payload() {
        let meta = BackendTranslationMetaResponse {
            snapshot_version: Some("v1".to_string()),
            download_url: Some("  https://cdn.example/a.json  ".to_string()),
            mirror_urls: vec![
                "".to_string(),
                "https://cdn.example/a.json".to_string(),
                "  https://mirror.example/b.json ".to_string(),
            ],
            snapshot_url: Some("https://mirror.example/b.json".to_string()),
            md5: None,
            updated_at: 1,
        };
        let candidates = collect_explicit_translation_candidates(&meta);
        assert_eq!(
            candidates,
            vec![
                "https://cdn.example/a.json".to_string(),
                "https://mirror.example/b.json".to_string(),
            ]
        );

        let payload = b"hello world".to_vec();
        let good_md5 = compute_md5_hex(&payload);
        let mut last_error = String::new();
        assert_eq!(
            verify_candidate_payload(payload.clone(), "http://x", &good_md5, &mut last_error)
                .unwrap()
                .1,
            good_md5
        );
        assert_eq!(
            verify_candidate_payload(payload.clone(), "http://x", "", &mut last_error)
                .unwrap()
                .1,
            good_md5
        );
        assert!(verify_candidate_payload(payload, "http://bad", "00000000000000000000000000000000", &mut last_error).is_none());
        assert!(last_error.contains("checksum"));
    }

    #[tokio::test]
    async fn test_try_direct_and_backend_candidates_and_snapshot_downloads() {
        let mut server = mockito::Server::new_async().await;
        let _ping = server.mock("GET", "/ping").with_status(200).create_async().await;
        let body = b"[]";
        let good_md5 = compute_md5_hex(body);

        let _ok_direct = server
            .mock("GET", "/direct-ok.json")
            .with_status(200)
            .with_body(body)
            .create_async()
            .await;
        let _err_direct = server
            .mock("GET", "/direct-500.json")
            .with_status(500)
            .create_async()
            .await;

        let client = get_http_client();
        let mut last_error = String::new();
        let ok_url = format!("{}/direct-ok.json", server.url());
        let err_url = format!("{}/direct-500.json", server.url());

        assert!(try_direct_candidate(client, &ok_url, &good_md5, &mut last_error).await.is_some());
        assert!(try_direct_candidate(client, &ok_url, "deadbeef", &mut last_error).await.is_none());
        assert!(last_error.contains("checksum"));
        assert!(try_direct_candidate(client, &err_url, "", &mut last_error).await.is_none());
        assert!(last_error.contains("500"));

        let manager = crate::core::backend::BackendEndpointManager::new(vec![server.url()]);
        let snap_opts = crate::core::backend::BackendRequestOptions::default();
        let http = TranslationHttpCtx {
            manager: &manager,
            client,
            snap_opts: &snap_opts,
        };

        // Test try_backend_candidate with non-empty md5 (send_request) and empty md5 (send_request_to_endpoint)
        assert!(try_backend_candidate(&http, &server.url(), "/direct-ok.json", &ok_url, &good_md5, &mut last_error).await.is_some());
        assert!(try_backend_candidate(&http, &server.url(), "/direct-ok.json", &ok_url, "", &mut last_error).await.is_some());
        assert!(try_backend_candidate(&http, &server.url(), "/direct-500.json", &err_url, "", &mut last_error).await.is_none());

        // Test download_snapshot_with_md5 and download_snapshot_from_single_endpoint
        let _snap_ok = server
            .mock("GET", "/api/translations/snapshot")
            .with_status(200)
            .with_body(body)
            .create_async()
            .await;
        let fetched = download_snapshot_with_md5(&manager, client, &good_md5, "v2", 100, &snap_opts, &mut last_error)
            .await
            .expect("valid snapshot download");
        assert_eq!(fetched.target_version, "v2");
        assert!(download_snapshot_with_md5(&manager, client, "badmd5", "v2", 100, &snap_opts, &mut last_error).await.is_none());
        assert!(download_snapshot_from_single_endpoint(&http, &server.url(), &good_md5, "v3", 200, &mut last_error).await.is_some());
        assert!(download_snapshot_from_single_endpoint(&http, &server.url(), "badmd5", "v3", 200, &mut last_error).await.is_none());
    }

    #[tokio::test]
    async fn test_snapshot_status_errors_and_fallback_skip_invalid_meta() {
        let mut s1 = mockito::Server::new_async().await;
        let mut s2 = mockito::Server::new_async().await;
        let mut s3 = mockito::Server::new_async().await;
        let _p1 = s1.mock("GET", "/ping").with_status(200).create_async().await;
        let _p2 = s2.mock("GET", "/ping").with_status(503).create_async().await;
        let _p3 = s3.mock("GET", "/ping").with_status(503).create_async().await;

        let _m2 = s2.mock("GET", "/api/translations/meta").with_status(500).create_async().await;
        let _m3 = s3.mock("GET", "/api/translations/meta").with_status(200).with_body("{not-json").create_async().await;
        let _snap1 = s1.mock("GET", "/api/translations/snapshot").with_status(503).create_async().await;

        let manager = crate::core::backend::BackendEndpointManager::new(vec![s1.url(), s2.url(), s3.url()]);
        let opts = crate::core::backend::BackendRequestOptions::default();
        let mut last_error = String::new();
        let client = get_http_client();

        assert!(download_snapshot_with_md5(&manager, client, "md5", "v1", 1, &opts, &mut last_error).await.is_none());
        assert!(try_fallback_endpoints_for_snapshot(&manager, client, &s1.url(), &opts, &opts, &mut last_error).await.is_none());

        let http = TranslationHttpCtx {
            manager: &manager,
            client,
            snap_opts: &opts,
        };
        assert!(download_snapshot_from_single_endpoint(&http, &s1.url(), "", "v1", 1, &mut last_error).await.is_none());
        assert!(download_snapshot_from_single_endpoint(&http, "http://127.0.0.1:1", "", "v1", 1, &mut last_error).await.is_none());
    }

    #[tokio::test]
    async fn test_fetch_translation_snapshot_skip_and_error_paths() {
        let mut server = mockito::Server::new_async().await;
        let _ping = server.mock("GET", "/ping").with_status(200).create_async().await;
        let body = b"[]";
        let md5 = compute_md5_hex(body);

        // Matching local MD5 skips download
        let _meta_match = server
            .mock("GET", "/api/translations/meta")
            .with_status(200)
            .with_body(serde_json::json!({
                "snapshotVersion": "v10",
                "md5": md5,
                "updatedAt": 10
            }).to_string())
            .create_async()
            .await;

        let manager = crate::core::backend::BackendEndpointManager::new(vec![server.url()]);
        let skipped = fetch_translation_snapshot_with_manager(&manager, get_http_client(), "v10", &md5, false, false)
            .await
            .unwrap();
        assert!(skipped.is_none());

        // Forced download with missing snapshot returns Err
        let _snap_404 = server
            .mock("GET", "/api/translations/snapshot")
            .with_status(404)
            .create_async()
            .await;
        let err = fetch_translation_snapshot_with_manager(&manager, get_http_client(), "v10", &md5, false, true)
            .await
            .err()
            .expect("expected download error");
        assert!(err.contains("Failed to download valid translation package"));

        // Meta 500 returns Err
        let mut err_server = mockito::Server::new_async().await;
        let _ep = err_server.mock("GET", "/ping").with_status(200).create_async().await;
        let _em = err_server.mock("GET", "/api/translations/meta").with_status(500).create_async().await;
        let err_mgr = crate::core::backend::BackendEndpointManager::new(vec![err_server.url()]);
        assert!(fetch_translation_snapshot_with_manager(&err_mgr, get_http_client(), "", "", false, false).await.is_err());

        // Meta invalid JSON returns Err
        let mut bad_json = mockito::Server::new_async().await;
        let _bp = bad_json.mock("GET", "/ping").with_status(200).create_async().await;
        let _bm = bad_json.mock("GET", "/api/translations/meta").with_status(200).with_body("nope").create_async().await;
        let bad_mgr = crate::core::backend::BackendEndpointManager::new(vec![bad_json.url()]);
        assert!(fetch_translation_snapshot_with_manager(&bad_mgr, get_http_client(), "", "", false, false).await.is_err());
    }
}
