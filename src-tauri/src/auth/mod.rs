#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(unused_variables)]
use crate::error::DawnlandError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;
pub mod authlib;
pub mod microsoft;

pub use authlib::{
    add_authlib_server, authenticate_authlib_user, fetch_authlib_servers, get_authlib_meta,
    remove_authlib_server, save_authlib_accounts, ensure_authlib_token_valid,
};
pub use microsoft::{
    ensure_microsoft_token_valid, login_microsoft_oauth, poll_microsoft_token,
    refresh_microsoft_token, refresh_microsoft_token_if_unchanged, start_microsoft_login,
    LoginInitResponse,
};

#[cfg(test)]
pub(crate) static TEST_MUTEX: std::sync::LazyLock<tokio::sync::Mutex<()>> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

#[cfg(test)]
pub(crate) static FORCE_SAVE_ACCOUNTS_ERROR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub static ACCOUNTS_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> = std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

static ACCOUNT_AUTH_LOCKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Return the per-account singleflight lock so concurrent launches of the same
/// account serialize token validation/refresh instead of invalidating each other.
pub fn get_account_auth_lock(account_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let key = account_id.replace('-', "").to_lowercase();
    let mut map = ACCOUNT_AUTH_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key)
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Account types supported by the launcher.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum AccountType {
    Offline,
    Microsoft,
    Authlib,
}

/// Account textures
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountTextures {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cape_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// A player account stored in the launcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// Unique account ID (UUID).
    pub id: String,
    /// Player's in-game username.
    pub username: String,
    /// Type of account.
    pub account_type: AccountType,
    /// Microsoft access token (for MC services).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    /// Optional refresh token for Microsoft accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Player's textures (skin, cape).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub textures: Option<AccountTextures>,
    /// Optional Yggdrasil API URL for Authlib accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authlib_url: Option<String>,
    /// Optional Yggdrasil Server Name for Authlib accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authlib_server_name: Option<String>,
    /// Optional Yggdrasil Client Token for Authlib accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_token: Option<String>,
    /// Optional original login email for Authlib accounts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authlib_email: Option<String>,
    /// Unix timestamp (seconds) when the Microsoft MC access token expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Microsoft OAuth flow used to obtain the refresh token ("pkce" or "device_code").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms_auth_flow: Option<String>,
    /// Whether the current Authlib access token is known to be bound to this profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authlib_profile_bound: Option<bool>,
}

/// Get the accounts file path.
fn accounts_file_path() -> Result<PathBuf, DawnlandError> {
    let base = std::env::current_exe()
        .map(|p| p.parent().unwrap().to_path_buf())
        .unwrap_or_else(|_| PathBuf::from("."));
    Ok(base.join(".dawnland").join("accounts.json"))
}

/// Load all accounts from disk without acquiring `ACCOUNTS_LOCK`.
/// Callers must already hold `ACCOUNTS_LOCK`.
async fn load_accounts_unlocked() -> Result<Vec<Account>, DawnlandError> {
    let path = accounts_file_path()?;

    if !path.exists() {
        return Ok(Vec::new());
    }

    let content = tokio::fs::read_to_string(&path).await?;

    if content.trim().is_empty() {
        return Ok(Vec::new());
    }

    let accounts: Vec<Account> = serde_json::from_str(&content)?;

    Ok(accounts)
}

/// Save all accounts atomically without acquiring `ACCOUNTS_LOCK`.
/// Callers must already hold `ACCOUNTS_LOCK`.
async fn save_accounts_unlocked(accounts: &[Account]) -> Result<(), DawnlandError> {
    #[cfg(test)]
    if FORCE_SAVE_ACCOUNTS_ERROR.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(DawnlandError::Io(std::io::Error::other(
            "simulated disk write failure",
        )));
    }

    let path = accounts_file_path()?;

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let content = serde_json::to_string_pretty(accounts)?;
    crate::core::fs_utils::write_file_atomic(&path, content.as_bytes())
        .await
        .map_err(|e| match e {
            crate::core::fs_utils::FsError::Io(io_err) => DawnlandError::Io(io_err),
            other => DawnlandError::Unknown(other.to_string()),
        })?;

    Ok(())
}

/// Load all accounts from disk under `ACCOUNTS_LOCK`.
pub async fn load_accounts() -> Result<Vec<Account>, DawnlandError> {
    let _lock = ACCOUNTS_LOCK.lock().await;
    load_accounts_unlocked().await
}

/// Save all accounts atomically to disk under `ACCOUNTS_LOCK`.
pub async fn save_accounts(accounts: &[Account]) -> Result<(), DawnlandError> {
    let _lock = ACCOUNTS_LOCK.lock().await;
    save_accounts_unlocked(accounts).await
}

/// Atomically read, mutate, and persist the accounts store under `ACCOUNTS_LOCK`.
pub async fn modify_accounts<F, R>(f: F) -> Result<R, DawnlandError>
where
    F: FnOnce(&mut Vec<Account>) -> Result<R, DawnlandError>,
{
    let _lock = ACCOUNTS_LOCK.lock().await;
    let mut accounts = load_accounts_unlocked().await?;
    let result = f(&mut accounts)?;
    save_accounts_unlocked(&accounts).await?;
    Ok(result)
}

/// Generate offline player UUID v3 from username.
/// Uses "OfflinePlayer:" namespace as per Minecraft convention.
pub fn generate_offline_uuid(username: &str) -> String {
    // Namespace UUID for offline players (Mojang convention)
    let namespace_uuid =
        Uuid::parse_str("068e7e19-b9f9-4e11-a3d7-0050c06a030c").expect("Valid UUID");
    Uuid::new_v3(&namespace_uuid, username.as_bytes()).to_string()
}

/// Add a new offline account.
pub async fn add_offline_account(username: &str) -> Result<Account, DawnlandError> {
    if username.trim().is_empty() {
        return Err(DawnlandError::Unknown(
            "Username cannot be empty".to_string(),
        ));
    }

    let username_owned = username.to_string();
    modify_accounts(|accounts| {
        if accounts
            .iter()
            .any(|a| a.username == username_owned && a.account_type == AccountType::Offline)
        {
            return Err(DawnlandError::Unknown(
                "Offline account already exists".to_string(),
            ));
        }

        let account = Account {
            id: generate_offline_uuid(&username_owned),
            username: username_owned,
            account_type: AccountType::Offline,
            access_token: None,
            refresh_token: None,
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: None,
        };

        accounts.push(account.clone());
        Ok(account)
    })
    .await
}

/// Get all accounts.
pub async fn get_accounts() -> Result<Vec<Account>, DawnlandError> {
    load_accounts().await
}

/// Remove an account by ID.
pub async fn remove_account(id: &str) -> Result<(), DawnlandError> {
    let auth_lock = get_account_auth_lock(id);
    let _auth_guard = auth_lock.lock().await;

    let target_id = id.to_string();
    modify_accounts(|accounts| {
        let original_len = accounts.len();
        accounts.retain(|a| a.id != target_id);

        if accounts.len() == original_len {
            return Err(DawnlandError::Unknown("Account not found".to_string()));
        }

        Ok(())
    })
    .await?;

    microsoft::clear_pending_rotated_refresh_token(id);
    Ok(())
}

/// Update an existing account.
pub async fn update_account(account: Account) -> Result<(), DawnlandError> {
    let auth_lock = get_account_auth_lock(&account.id);
    let _auth_guard = auth_lock.lock().await;

    modify_accounts(|accounts| {
        if let Some(existing) = accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account;
            Ok(())
        } else {
            Err(DawnlandError::Unknown("Account not found".to_string()))
        }
    })
    .await
}
