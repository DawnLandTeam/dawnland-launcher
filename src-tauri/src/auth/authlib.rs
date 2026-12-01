use crate::error::{AppError, DawnlandError};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{get_accounts, modify_accounts, Account, AccountType};

#[derive(Serialize)]
struct Agent {
    name: String,
    version: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthenticateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<Agent>,
    username: String,
    password: String,
    client_token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ValidateRequest {
    access_token: String,
    client_token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefreshRequest {
    access_token: String,
    client_token: String,
    request_user: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_profile: Option<YggdrasilProfile>,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct YggdrasilProfile {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticateResponse {
    pub access_token: String,
    pub client_token: String,
    pub available_profiles: Option<Vec<YggdrasilProfile>>,
    pub selected_profile: Option<YggdrasilProfile>,
}

#[derive(Deserialize, Debug)]
struct YggdrasilError {
    error: Option<String>,
    #[serde(rename = "errorMessage")]
    error_message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthlibAuthResult {
    pub access_token: String,
    pub client_token: String,
    pub available_profiles: Vec<YggdrasilProfile>,
    pub selected_profile: Option<YggdrasilProfile>,
    pub authlib_server_name: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct YggdrasilMetaLinks {
    pub homepage: Option<String>,
    pub register: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct YggdrasilMeta {
    pub server_name: Option<String>,
    pub links: Option<YggdrasilMetaLinks>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct YggdrasilRootResponse {
    pub meta: Option<YggdrasilMeta>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AuthlibServer {
    pub url: String,
    pub name: String,
}

pub async fn get_authlib_servers() -> Result<Vec<AuthlibServer>, DawnlandError> {
    let mut config_path = std::env::current_exe()
        .map(|p| p.parent().unwrap().to_path_buf())
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    config_path.push(".dawnland");
    tokio::fs::create_dir_all(&config_path).await?;
    config_path.push("authlib_servers.json");

    if !config_path.exists() {
        return Ok(Vec::new());
    }

    let contents = tokio::fs::read_to_string(&config_path).await?;
    let servers: Vec<AuthlibServer> = serde_json::from_str(&contents)?;
    Ok(servers)
}

#[tauri::command]
pub async fn fetch_authlib_servers() -> Result<Vec<AuthlibServer>, AppError> {
    Ok(get_authlib_servers().await?)
}

#[tauri::command]
pub async fn add_authlib_server(url: String) -> Result<AuthlibServer, AppError> {
    let meta = get_authlib_meta(url.clone()).await?;
    let name = meta
        .meta
        .and_then(|m| m.server_name)
        .unwrap_or_else(|| "Unknown Server".to_string());
    let server = AuthlibServer {
        url: url.clone(),
        name,
    };

    let mut servers = get_authlib_servers().await?;
    servers.retain(|s| s.url != url);
    servers.push(server.clone());

    let mut config_path = std::env::current_exe()
        .map(|p| p.parent().unwrap().to_path_buf())
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    config_path.push(".dawnland");
    tokio::fs::create_dir_all(&config_path).await?;
    config_path.push("authlib_servers.json");

    let json = serde_json::to_string_pretty(&servers)?;
    crate::core::fs_utils::write_file_atomic(&config_path, json.as_bytes())
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()))?;

    Ok(server)
}

#[tauri::command]
pub async fn remove_authlib_server(url: String) -> Result<(), AppError> {
    let mut servers = get_authlib_servers().await?;
    servers.retain(|s| s.url != url);

    let mut config_path = std::env::current_exe()
        .map(|p| p.parent().unwrap().to_path_buf())
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    config_path.push(".dawnland");
    tokio::fs::create_dir_all(&config_path).await?;
    config_path.push("authlib_servers.json");

    let json = serde_json::to_string_pretty(&servers)?;
    crate::core::fs_utils::write_file_atomic(&config_path, json.as_bytes())
        .await
        .map_err(|e| DawnlandError::Unknown(e.to_string()))?;

    Ok(())
}

#[tauri::command]
pub async fn get_authlib_meta(url: String) -> Result<YggdrasilRootResponse, AppError> {
    let client = crate::core::utils::get_http_client();
    let res = client.get(&url).send().await?;

    if !res.status().is_success() {
        return Err(
            DawnlandError::Unknown(format!("Server returned status {}", res.status())).into(),
        );
    }

    let meta_res: YggdrasilRootResponse = res.json().await?;
    Ok(meta_res)
}

fn same_uuid(a: &str, b: &str) -> bool {
    a.replace('-', "").eq_ignore_ascii_case(&b.replace('-', ""))
}

async fn authenticate_authlib_raw(
    url: &str,
    username: &str,
    password: &str,
) -> Result<AuthenticateResponse, AppError> {
    let client_token = Uuid::new_v4().to_string();
    let client = crate::core::utils::get_http_client();

    let auth_url = if url.ends_with('/') {
        format!("{}authserver/authenticate", url)
    } else {
        format!("{}/authserver/authenticate", url)
    };

    let req_body = AuthenticateRequest {
        agent: Some(Agent {
            name: "Minecraft".to_string(),
            version: 1,
        }),
        username: username.to_string(),
        password: password.to_string(),
        client_token,
    };

    let res = client.post(&auth_url).json(&req_body).send().await?;

    if !res.status().is_success() {
        let err_body = res.text().await.unwrap_or_default();
        if let Ok(ygg_err) = serde_json::from_str::<YggdrasilError>(&err_body) {
            return Err(
                DawnlandError::Unknown(ygg_err.error_message.unwrap_or_else(|| {
                    ygg_err
                        .error
                        .unwrap_or_else(|| "Unknown authentication error".to_string())
                }))
                .into(),
            );
        }
        return Err(DawnlandError::Unknown("Authentication failed".to_string()).into());
    }

    let auth_res: AuthenticateResponse = res.json().await?;
    Ok(auth_res)
}

#[tauri::command]
pub async fn authenticate_authlib_user(
    url: String,
    username: String,
    password: String,
) -> Result<AuthlibAuthResult, AppError> {
    let auth_res = authenticate_authlib_raw(&url, &username, &password).await?;
    let selected_profile = auth_res.selected_profile.clone();

    let mut profiles = auth_res.available_profiles.unwrap_or_default();
    if profiles.is_empty() {
        if let Some(sp) = auth_res.selected_profile {
            profiles.push(sp);
        }
    }

    if profiles.is_empty() {
        return Err(
            DawnlandError::Unknown("No profile available for this account".to_string()).into(),
        );
    }

    let authlib_server_name = get_authlib_meta(url)
        .await
        .ok()
        .and_then(|r| r.meta.and_then(|m| m.server_name));

    Ok(AuthlibAuthResult {
        access_token: auth_res.access_token,
        client_token: auth_res.client_token,
        available_profiles: profiles,
        selected_profile,
        authlib_server_name,
    })
}

pub async fn validate_authlib_token(url: &str, access_token: &str, client_token: &str) -> Result<bool, AppError> {
    let client = crate::core::utils::get_http_client();
    let auth_url = format!("{}/authserver/validate", url.trim_end_matches('/'));

    let req_body = ValidateRequest {
        access_token: access_token.to_string(),
        client_token: client_token.to_string(),
    };

    let res = client
        .post(&auth_url)
        .json(&req_body)
        .send()
        .await
        .map_err(DawnlandError::Network)?;

    let status = res.status();
    if status.is_success() {
        return Ok(true);
    }

    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Ok(false);
    }

    if status == reqwest::StatusCode::BAD_REQUEST {
        let err_body = res.text().await.unwrap_or_default();
        if err_body.contains("ForbiddenOperationException") || err_body.contains("Invalid token") {
            return Ok(false);
        }
    }

    Err(DawnlandError::TransientRemoteError(format!(
        "Authlib validate returned transient HTTP {}",
        status
    ))
    .into())
}

pub async fn refresh_authlib_token(url: &str, access_token: &str, client_token: &str, selected_profile: Option<YggdrasilProfile>) -> Result<AuthenticateResponse, AppError> {
    let client = crate::core::utils::get_http_client();
    let auth_url = format!("{}/authserver/refresh", url.trim_end_matches('/'));

    let req_body = RefreshRequest {
        access_token: access_token.to_string(),
        client_token: client_token.to_string(),
        request_user: true,
        selected_profile,
    };

    let res = client.post(&auth_url).json(&req_body).send().await?;

    if !res.status().is_success() {
        let err_body = res.text().await.unwrap_or_default();
        if let Ok(ygg_err) = serde_json::from_str::<YggdrasilError>(&err_body) {
            return Err(DawnlandError::Unknown(
                ygg_err.error_message.unwrap_or_else(|| {
                    ygg_err.error.unwrap_or_else(|| "Unknown refresh error".to_string())
                }),
            ).into());
        }
        return Err(DawnlandError::Unknown("Refresh failed".to_string()).into());
    }

    let auth_res: AuthenticateResponse = res.json().await?;
    Ok(auth_res)
}


fn sanitize_auth_error_msg(msg: &str) -> String {
    let redacted = crate::logger::redact::redact_sensitive(msg);
    crate::logger::redact::truncate_for_log(&redacted, 256)
}

/// Fast path: validate an already-bound Authlib token without refreshing it so
/// concurrently running instances keep their active sessions.
async fn try_reuse_bound_authlib_token(
    account: &Account,
    authlib_url: &str,
    access_token: &str,
    client_token: &str,
) -> Option<Result<Account, AppError>> {
    if account.authlib_profile_bound != Some(true) {
        return None;
    }

    match validate_authlib_token(authlib_url, access_token, client_token).await {
        Ok(true) => {
            tracing::debug!(
                target: "dawnland_launcher_lib::auth",
                "Authlib token valid for {}, reusing without refresh",
                account.username
            );
            Some(Ok(account.clone()))
        }
        Err(e) if crate::error::is_transient_remote_error(&e) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Transient error or offline mode during Authlib validate ({}); preserving existing token.",
                e.code
            );
            Some(Ok(account.clone()))
        }
        Ok(false) => {
            tracing::debug!(
                target: "dawnland_launcher_lib::auth",
                "Authlib token validation returned invalid for {}, attempting refresh",
                account.username
            );
            None
        }
        Err(e) => {
            tracing::debug!(
                target: "dawnland_launcher_lib::auth",
                "Authlib validate failed ({}): {}, attempting refresh",
                e.code,
                sanitize_auth_error_msg(&e.message)
            );
            None
        }
    }
}

fn ensure_response_matches_profile(
    res: AuthenticateResponse,
    expected_id: &str,
) -> Result<AuthenticateResponse, AppError> {
    if res
        .selected_profile
        .as_ref()
        .is_some_and(|sp| same_uuid(&sp.id, expected_id))
    {
        Ok(res)
    } else {
        tracing::warn!(
            target: "dawnland_launcher_lib::auth",
            "Authlib refresh response did not match expected profile {}. Reauth required.",
            expected_id
        );
        Err(DawnlandError::AuthlibReauthRequired.into())
    }
}

async fn refresh_unbound_or_legacy_authlib_token(
    account: &Account,
    authlib_url: &str,
    access_token: &str,
    client_token: &str,
    profile_to_bind: YggdrasilProfile,
) -> Result<AuthenticateResponse, AppError> {
    match refresh_authlib_token(authlib_url, access_token, client_token, None).await {
        Ok(res) => {
            if res
                .selected_profile
                .as_ref()
                .is_some_and(|sp| same_uuid(&sp.id, &account.id))
            {
                return Ok(res);
            }
            let rebound = refresh_authlib_token(
                authlib_url,
                &res.access_token,
                &res.client_token,
                Some(profile_to_bind),
            )
            .await?;
            ensure_response_matches_profile(rebound, &account.id)
        }
        Err(e) if crate::error::is_transient_remote_error(&e) => Err(e),
        Err(_) => {
            let rebound = refresh_authlib_token(
                authlib_url,
                access_token,
                client_token,
                Some(profile_to_bind),
            )
            .await?;
            ensure_response_matches_profile(rebound, &account.id)
        }
    }
}

/// Refresh an Authlib token, verifying or completing character profile binding when needed.
async fn refresh_and_bind_authlib_token(
    account: &Account,
    authlib_url: &str,
    access_token: &str,
    client_token: &str,
) -> Result<AuthenticateResponse, AppError> {
    let profile_to_bind = YggdrasilProfile {
        id: account.id.replace('-', "").to_lowercase(),
        name: account.username.clone(),
    };

    if account.authlib_profile_bound == Some(true) {
        tracing::info!(
            target: "dawnland_launcher_lib::auth",
            "Refreshing expired bound Authlib token for profile {}",
            profile_to_bind.name
        );
        let res = refresh_authlib_token(authlib_url, access_token, client_token, None).await?;
        return ensure_response_matches_profile(res, &account.id);
    }

    tracing::info!(
        target: "dawnland_launcher_lib::auth",
        "Refreshing Authlib token to verify/bind profile {}",
        profile_to_bind.name
    );
    refresh_unbound_or_legacy_authlib_token(
        account,
        authlib_url,
        access_token,
        client_token,
        profile_to_bind,
    )
    .await
}

/// Apply a refreshed Authlib response to `account` and persist it atomically with a CAS guard
/// so a stale refresh never overwrites credentials replaced by a concurrent login/save.
async fn persist_refreshed_authlib_account(
    account: &mut Account,
    expected_access_token: &str,
    expected_client_token: &str,
    refreshed: AuthenticateResponse,
) -> Result<(), AppError> {
    let refreshed = ensure_response_matches_profile(refreshed, &account.id)?;
    let new_username = refreshed
        .selected_profile
        .as_ref()
        .filter(|sp| same_uuid(&sp.id, &account.id) && !sp.name.is_empty())
        .map(|sp| sp.name.clone())
        .unwrap_or_else(|| account.username.clone());

    let account_id = account.id.clone();
    let new_access = refreshed.access_token;
    let new_client = refreshed.client_token;
    let expected_access = expected_access_token.to_string();
    let expected_client = expected_client_token.to_string();

    let stored = modify_accounts(|all_accounts| {
        if let Some(a) = all_accounts
            .iter_mut()
            .find(|a| same_uuid(&a.id, &account_id) && a.account_type == AccountType::Authlib)
        {
            let unchanged = a.access_token.as_deref() == Some(expected_access.as_str())
                && a.client_token.as_deref() == Some(expected_client.as_str());
            if unchanged {
                a.access_token = Some(new_access);
                a.client_token = Some(new_client);
                a.authlib_profile_bound = Some(true);
                a.username = new_username;
            } else {
                tracing::info!(
                    target: "dawnland_launcher_lib::auth",
                    "Authlib account {} changed while refresh was in flight; keeping newer credentials",
                    account_id
                );
            }
            return Ok(Some(a.clone()));
        }
        Ok(None)
    })
    .await?;

    if let Some(updated) = stored {
        *account = updated;
    }
    Ok(())
}

pub async fn ensure_authlib_token_valid(account_id: &str) -> Result<Account, AppError> {
    let auth_lock = crate::auth::get_account_auth_lock(account_id);
    let _auth_guard = auth_lock.lock().await;

    let accounts = get_accounts().await?;
    let mut account = accounts
        .into_iter()
        .find(|a| a.id == account_id)
        .ok_or_else(|| DawnlandError::Unknown("Account not found".to_string()))?;

    if account.account_type != AccountType::Authlib {
        return Ok(account);
    }

    let authlib_url = account
        .authlib_url
        .as_ref()
        .ok_or_else(|| DawnlandError::Unknown("Missing authlib URL".to_string()))?
        .clone();
    let access_token = account.access_token.as_deref().unwrap_or("").to_string();
    let client_token = account.client_token.as_deref().unwrap_or("").to_string();

    if access_token.is_empty() || client_token.is_empty() {
        return Err(DawnlandError::AuthlibReauthRequired.into());
    }

    if let Some(cached) =
        try_reuse_bound_authlib_token(&account, &authlib_url, &access_token, &client_token).await
    {
        return cached;
    }

    match refresh_and_bind_authlib_token(&account, &authlib_url, &access_token, &client_token).await
    {
        Ok(refreshed) => {
            persist_refreshed_authlib_account(&mut account, &access_token, &client_token, refreshed)
                .await?;
            Ok(account)
        }
        Err(e) if crate::error::is_transient_remote_error(&e) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Offline or transient error detected. Proceeding with existing Authlib token."
            );
            Ok(account)
        }
        Err(e) if e.code == "AUTHLIB_REAUTH_REQUIRED" => Err(e),
        Err(e) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Failed to refresh Authlib token ({}): {}. Forcing reauth.",
                e.code,
                sanitize_auth_error_msg(&e.message)
            );
            Err(DawnlandError::AuthlibReauthRequired.into())
        }
    }
}

struct ProfileTokenContext<'a> {
    url: &'a str,
    access_token: &'a str,
    client_token: &'a str,
    initial_selected_profile: Option<&'a YggdrasilProfile>,
    authlib_email: Option<&'a str>,
    authlib_password: Option<&'a str>,
}

fn verify_profile_bound_response(
    bound: AuthenticateResponse,
    requested_profile_id: &str,
) -> Result<(String, String, Option<bool>), AppError> {
    if bound
        .selected_profile
        .as_ref()
        .is_some_and(|sp| same_uuid(&sp.id, requested_profile_id))
    {
        Ok((bound.access_token, bound.client_token, Some(true)))
    } else {
        Err(DawnlandError::Unknown(
            "Authlib server did not bind the requested character profile".to_string(),
        )
        .into())
    }
}

/// Resolve an independent, profile-bound `(access_token, client_token, bound_state)`
/// tuple for a single Authlib character during account save.
async fn resolve_profile_authlib_tokens(
    idx: usize,
    profile: &YggdrasilProfile,
    ctx: &ProfileTokenContext<'_>,
) -> Result<(String, String, Option<bool>), AppError> {
    let clean_profile = YggdrasilProfile {
        id: profile.id.replace('-', "").to_lowercase(),
        name: profile.name.clone(),
    };

    if idx == 0 {
        if ctx
            .initial_selected_profile
            .is_some_and(|sp| same_uuid(&sp.id, &profile.id))
        {
            return Ok((
                ctx.access_token.to_string(),
                ctx.client_token.to_string(),
                Some(true),
            ));
        }

        let bound = refresh_authlib_token(
            ctx.url,
            ctx.access_token,
            ctx.client_token,
            Some(clean_profile),
        )
        .await?;
        return verify_profile_bound_response(bound, &profile.id);
    }

    let (Some(email), Some(password)) = (
        ctx.authlib_email.filter(|s| !s.trim().is_empty()),
        ctx.authlib_password.filter(|s| !s.is_empty()),
    ) else {
        return Err(DawnlandError::Unknown(
            "Authlib credentials are required to issue independent sessions for multiple profiles"
                .to_string(),
        )
        .into());
    };

    let auth_i = authenticate_authlib_raw(ctx.url, email, password).await?;
    if auth_i
        .selected_profile
        .as_ref()
        .is_some_and(|sp| same_uuid(&sp.id, &profile.id))
    {
        return Ok((auth_i.access_token, auth_i.client_token, Some(true)));
    }

    let bound = refresh_authlib_token(
        ctx.url,
        &auth_i.access_token,
        &auth_i.client_token,
        Some(clean_profile),
    )
    .await?;
    verify_profile_bound_response(bound, &profile.id)
}

async fn upsert_single_authlib_account(account: Account) -> Result<(), DawnlandError> {
    let auth_lock = crate::auth::get_account_auth_lock(&account.id);
    let _auth_guard = auth_lock.lock().await;

    modify_accounts(|accounts| {
        accounts.retain(|a| !(a.account_type == AccountType::Authlib && same_uuid(&a.id, &account.id)));
        accounts.push(account);
        Ok(())
    })
    .await
}

fn normalize_uuid(uuid_str: &str) -> String {
    if uuid_str.len() == 32 && uuid_str.is_ascii() {
        format!(
            "{}-{}-{}-{}-{}",
            &uuid_str[0..8],
            &uuid_str[8..12],
            &uuid_str[12..16],
            &uuid_str[16..20],
            &uuid_str[20..32]
        )
    } else {
        uuid_str.to_string()
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn save_authlib_accounts(
    url: String,
    selected_profiles: Vec<YggdrasilProfile>,
    access_token: String,
    client_token: String,
    authlib_server_name: Option<String>,
    authlib_email: Option<String>,
    initial_selected_profile: Option<YggdrasilProfile>,
    authlib_password: Option<String>,
) -> Result<Vec<Account>, AppError> {
    if selected_profiles.is_empty() {
        return Err(DawnlandError::Unknown("No profiles selected".to_string()).into());
    }

    let has_credentials = authlib_email
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        && authlib_password
            .as_deref()
            .is_some_and(|s| !s.is_empty());
    if selected_profiles.len() > 1 && !has_credentials {
        return Err(DawnlandError::Unknown(
            "Authlib credentials are required to issue independent sessions for multiple profiles"
                .to_string(),
        )
        .into());
    }

    let mut added_accounts = Vec::with_capacity(selected_profiles.len());

    let token_ctx = ProfileTokenContext {
        url: &url,
        access_token: &access_token,
        client_token: &client_token,
        initial_selected_profile: initial_selected_profile.as_ref(),
        authlib_email: authlib_email.as_deref(),
        authlib_password: authlib_password.as_deref(),
    };

    // Perform per-profile token binding/issuance and persist each profile immediately under its
    // per-account lock so a later profile failure never discards an already-rotated server token.
    for (idx, profile) in selected_profiles.into_iter().enumerate() {
        let (tok, cli, bound_state) =
            resolve_profile_authlib_tokens(idx, &profile, &token_ctx).await?;

        let uuid_with_hyphens = normalize_uuid(&profile.id);
        let account = Account {
            id: uuid_with_hyphens,
            username: profile.name,
            account_type: AccountType::Authlib,
            access_token: Some(tok),
            refresh_token: None,
            textures: None,
            authlib_url: Some(url.clone()),
            authlib_server_name: authlib_server_name.clone(),
            client_token: Some(cli),
            authlib_email: authlib_email.clone(),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: bound_state,
        };

        upsert_single_authlib_account(account.clone()).await?;
        added_accounts.push(account);
    }

    Ok(added_accounts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Server;
    use std::sync::LazyLock;
    use tokio::sync::Mutex;

    use crate::auth::TEST_MUTEX;

    async fn clear_authlib_files() {
        let mut config_path = std::env::current_exe()
            .map(|p| p.parent().unwrap().to_path_buf())
            .unwrap_or_else(|_| std::path::PathBuf::from("."));
        config_path.push(".dawnland");
        config_path.push("authlib_servers.json");
        let _ = tokio::fs::remove_file(config_path).await;

        let _ = crate::auth::save_accounts(&[]).await;
    }

    #[tokio::test]
    async fn test_get_authlib_meta() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "meta": {
                    "serverName": "Test Authlib Server",
                    "links": {
                        "homepage": "https://test.com",
                        "register": "https://test.com/register"
                    }
                }
            }"#,
            )
            .create_async()
            .await;

        let result = get_authlib_meta(server.url()).await;
        assert!(result.is_ok());
        let meta = result.unwrap();
        assert_eq!(
            meta.meta.unwrap().server_name.unwrap(),
            "Test Authlib Server"
        );

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_add_remove_authlib_server() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"meta": {"serverName": "Mock Server"}}"#)
            .create_async()
            .await;

        let url = server.url();

        let add_res = add_authlib_server(url.clone()).await;
        assert!(add_res.is_ok());
        assert_eq!(add_res.unwrap().name, "Mock Server");

        let servers = fetch_authlib_servers().await.unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].url, url);

        let remove_res = remove_authlib_server(url.clone()).await;
        assert!(remove_res.is_ok());

        let servers_after = fetch_authlib_servers().await.unwrap();
        assert_eq!(servers_after.len(), 0);

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_authenticate_and_save_authlib_account() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;

        // Mock root meta
        let mock_meta = server
            .mock("GET", "/")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"meta": {"serverName": "My Authlib"}}"#)
            .create_async()
            .await;

        // Mock authenticate
        let mock_auth = server
            .mock("POST", "/authserver/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "mock_access_token",
                "clientToken": "mock_client_token",
                "availableProfiles": [
                    {
                        "id": "1234567890abcdef1234567890abcdef",
                        "name": "AuthlibPlayer1"
                    },
                    {
                        "id": "abcdef1234567890abcdef1234567890",
                        "name": "AuthlibPlayer2"
                    }
                ]
            }"#,
            )
            .create_async()
            .await;

        let result =
            authenticate_authlib_user(server.url(), "user".to_string(), "pass".to_string()).await;
        assert!(result.is_ok(), "Failed: {:?}", result.err());
        let auth_res = result.unwrap();

        assert_eq!(auth_res.available_profiles.len(), 2);
        assert_eq!(auth_res.available_profiles[0].name, "AuthlibPlayer1");
        assert_eq!(auth_res.authlib_server_name, Some("My Authlib".to_string()));

        let missing_creds_err = save_authlib_accounts(
            server.url(),
            auth_res.available_profiles.clone(),
            auth_res.access_token.clone(),
            auth_res.client_token.clone(),
            auth_res.authlib_server_name.clone(),
            None,
            None,
            None,
        )
        .await;
        assert!(missing_creds_err.is_err());

        let mock_auth_second = server
            .mock("POST", "/authserver/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "mock_access_token_2",
                "clientToken": "mock_client_token_2",
                "availableProfiles": [
                    {
                        "id": "1234567890abcdef1234567890abcdef",
                        "name": "AuthlibPlayer1"
                    },
                    {
                        "id": "abcdef1234567890abcdef1234567890",
                        "name": "AuthlibPlayer2"
                    }
                ]
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let mock_refresh_one = server
            .mock("POST", "/authserver/refresh")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"mock_access_token""#.to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "bound_access_1",
                "clientToken": "mock_client_token",
                "selectedProfile": {
                    "id": "1234567890abcdef1234567890abcdef",
                    "name": "AuthlibPlayer1"
                }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let mock_refresh_two = server
            .mock("POST", "/authserver/refresh")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"mock_access_token_2""#.to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "bound_access_2",
                "clientToken": "mock_client_token_2",
                "selectedProfile": {
                    "id": "abcdef1234567890abcdef1234567890",
                    "name": "AuthlibPlayer2"
                }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let save_result = save_authlib_accounts(
            server.url(),
            auth_res.available_profiles,
            auth_res.access_token,
            auth_res.client_token,
            auth_res.authlib_server_name,
            Some("user".to_string()),
            None,
            Some("pass".to_string()),
        )
        .await;

        assert!(save_result.is_ok(), "Save failed: {:?}", save_result.err());
        let added_accounts = save_result.unwrap();
        assert_eq!(added_accounts.len(), 2);
        assert_eq!(added_accounts[0].username, "AuthlibPlayer1");
        assert_eq!(added_accounts[0].id, "12345678-90ab-cdef-1234-567890abcdef");
        assert_eq!(added_accounts[0].access_token.as_deref(), Some("bound_access_1"));
        assert_eq!(added_accounts[1].username, "AuthlibPlayer2");
        assert_eq!(added_accounts[1].access_token.as_deref(), Some("bound_access_2"));

        mock_meta.assert_async().await;
        mock_auth.assert_async().await;
        mock_auth_second.assert_async().await;
        mock_refresh_one.assert_async().await;
        mock_refresh_two.assert_async().await;
    }

    #[tokio::test]
    async fn test_validate_and_refresh_authlib_token() {
        let mut server = Server::new_async().await;
        
        // Mock validate (success)
        let mock_validate = server
            .mock("POST", "/authserver/validate")
            .with_status(204)
            .create_async()
            .await;

        // Mock refresh
        let mock_refresh = server
            .mock("POST", "/authserver/refresh")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{
                "accessToken": "new_access",
                "clientToken": "new_client",
                "selectedProfile": {
                    "id": "123",
                    "name": "RefreshPlayer"
                }
            }"#)
            .create_async()
            .await;

        let url = server.url();
        let valid = validate_authlib_token(&url, "token1", "client1").await.unwrap();
        assert!(valid);
        mock_validate.assert_async().await;

        let refresh_res = refresh_authlib_token(&url, "token1", "client1", None).await.unwrap();
        assert_eq!(refresh_res.access_token, "new_access");
        assert_eq!(refresh_res.client_token, "new_client");
        mock_refresh.assert_async().await;
    }

    #[tokio::test]
    async fn test_ensure_authlib_token_valid_reuses_token_without_refresh() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock_validate = server
            .mock("POST", "/authserver/validate")
            .with_status(204)
            .expect(2)
            .create_async()
            .await;
        let mock_refresh = server
            .mock("POST", "/authserver/refresh")
            .with_status(200)
            .expect(0)
            .create_async()
            .await;

        let account = Account {
            id: "11111111-2222-3333-4444-555555555555".to_string(),
            username: "BoundPlayer".to_string(),
            account_type: AccountType::Authlib,
            access_token: Some("valid_tok_1".to_string()),
            refresh_token: None,
            textures: None,
            authlib_url: Some(server.url()),
            authlib_server_name: Some("Test".to_string()),
            client_token: Some("client_1".to_string()),
            authlib_email: Some("player@example.com".to_string()),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: Some(true),
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let first = ensure_authlib_token_valid("11111111-2222-3333-4444-555555555555")
            .await
            .unwrap();
        let second = ensure_authlib_token_valid("11111111-2222-3333-4444-555555555555")
            .await
            .unwrap();

        assert_eq!(first.access_token.as_deref(), Some("valid_tok_1"));
        assert_eq!(second.access_token.as_deref(), Some("valid_tok_1"));
        mock_validate.assert_async().await;
        mock_refresh.assert_async().await;
    }

    #[tokio::test]
    async fn test_save_authlib_multiple_profiles_issues_distinct_tokens() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock_auth = server
            .mock("POST", "/authserver/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "acc_tok_2",
                "clientToken": "cli_tok_2",
                "availableProfiles": [
                    { "id": "1234567890abcdef1234567890abcdef", "name": "CharOne" },
                    { "id": "abcdef1234567890abcdef1234567890", "name": "CharTwo" }
                ]
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let mock_refresh_one = server
            .mock("POST", "/authserver/refresh")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"acc_tok_1""#.to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "bound_tok_1",
                "clientToken": "cli_tok_1",
                "selectedProfile": { "id": "1234567890abcdef1234567890abcdef", "name": "CharOne" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let mock_refresh_two = server
            .mock("POST", "/authserver/refresh")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"acc_tok_2""#.to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "bound_tok_2",
                "clientToken": "cli_tok_2",
                "selectedProfile": { "id": "abcdef1234567890abcdef1234567890", "name": "CharTwo" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let saved = save_authlib_accounts(
            server.url(),
            vec![
                YggdrasilProfile {
                    id: "1234567890abcdef1234567890abcdef".to_string(),
                    name: "CharOne".to_string(),
                },
                YggdrasilProfile {
                    id: "abcdef1234567890abcdef1234567890".to_string(),
                    name: "CharTwo".to_string(),
                },
            ],
            "acc_tok_1".to_string(),
            "cli_tok_1".to_string(),
            Some("Test Authlib".to_string()),
            Some("user@example.com".to_string()),
            None,
            Some("secret_pw".to_string()),
        )
        .await
        .unwrap();

        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].access_token.as_deref(), Some("bound_tok_1"));
        assert_eq!(saved[0].client_token.as_deref(), Some("cli_tok_1"));
        assert_eq!(saved[0].authlib_profile_bound, Some(true));
        assert_eq!(saved[1].access_token.as_deref(), Some("bound_tok_2"));
        assert_eq!(saved[1].client_token.as_deref(), Some("cli_tok_2"));
        assert_eq!(saved[1].authlib_profile_bound, Some(true));
        assert_ne!(saved[0].access_token, saved[1].access_token);
        assert_ne!(saved[0].client_token, saved[1].client_token);

        mock_auth.assert_async().await;
        mock_refresh_one.assert_async().await;
        mock_refresh_two.assert_async().await;
    }

    #[tokio::test]
    async fn test_ensure_authlib_token_valid_concurrent_singleflight() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock_validate_expired = server
            .mock("POST", "/authserver/validate")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"expired_tok""#.to_string()))
            .with_status(403)
            .expect(1)
            .create_async()
            .await;
        let mock_validate_fresh = server
            .mock("POST", "/authserver/validate")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"fresh_tok""#.to_string()))
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        let mock_refresh = server
            .mock("POST", "/authserver/refresh")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "fresh_tok",
                "clientToken": "client_sf",
                "selectedProfile": { "id": "aaaa1111bbbb2222cccc3333dddd4444", "name": "SingleflightPlayer" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let account = Account {
            id: "aaaa1111-bbbb-2222-cccc-3333dddd4444".to_string(),
            username: "SingleflightPlayer".to_string(),
            account_type: AccountType::Authlib,
            access_token: Some("expired_tok".to_string()),
            refresh_token: None,
            textures: None,
            authlib_url: Some(server.url()),
            authlib_server_name: None,
            client_token: Some("client_sf".to_string()),
            authlib_email: Some("sf@example.com".to_string()),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: Some(true),
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let (res_a, res_b) = tokio::join!(
            ensure_authlib_token_valid("aaaa1111-bbbb-2222-cccc-3333dddd4444"),
            ensure_authlib_token_valid("aaaa1111-bbbb-2222-cccc-3333dddd4444")
        );

        assert_eq!(res_a.unwrap().access_token.as_deref(), Some("fresh_tok"));
        assert_eq!(res_b.unwrap().access_token.as_deref(), Some("fresh_tok"));

        mock_validate_expired.assert_async().await;
        mock_validate_fresh.assert_async().await;
        mock_refresh.assert_async().await;
    }

    #[tokio::test]
    async fn test_authlib_transient_503_on_validate_preserves_existing_token() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock_validate = server
            .mock("POST", "/authserver/validate")
            .with_status(503)
            .with_body("Service Unavailable")
            .expect(1)
            .create_async()
            .await;
        let mock_refresh = server
            .mock("POST", "/authserver/refresh")
            .with_status(200)
            .expect(0)
            .create_async()
            .await;

        let account = Account {
            id: "11111111-bbbb-2222-cccc-3333dddd4444".to_string(),
            username: "TransientPlayer".to_string(),
            account_type: AccountType::Authlib,
            access_token: Some("still_valid_tok".to_string()),
            refresh_token: None,
            textures: None,
            authlib_url: Some(server.url()),
            authlib_server_name: None,
            client_token: Some("client_tr".to_string()),
            authlib_email: Some("tr@example.com".to_string()),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: Some(true),
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let res = ensure_authlib_token_valid("11111111-bbbb-2222-cccc-3333dddd4444")
            .await
            .unwrap();
        assert_eq!(res.access_token.as_deref(), Some("still_valid_tok"));

        mock_validate.assert_async().await;
        mock_refresh.assert_async().await;
    }

    #[tokio::test]
    async fn test_authlib_bound_refresh_rejects_mismatched_selected_profile() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock_validate = server
            .mock("POST", "/authserver/validate")
            .with_status(403)
            .expect(1)
            .create_async()
            .await;
        let mock_refresh = server
            .mock("POST", "/authserver/refresh")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "wrong_profile_tok",
                "clientToken": "client_wrong",
                "selectedProfile": { "id": "99999999999999999999999999999999", "name": "OtherChar" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let account = Account {
            id: "11111111-1111-1111-1111-111111111111".to_string(),
            username: "TargetChar".to_string(),
            account_type: AccountType::Authlib,
            access_token: Some("old_bound_tok".to_string()),
            refresh_token: None,
            textures: None,
            authlib_url: Some(server.url()),
            authlib_server_name: None,
            client_token: Some("client_target".to_string()),
            authlib_email: Some("target@example.com".to_string()),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: Some(true),
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let err = ensure_authlib_token_valid("11111111-1111-1111-1111-111111111111")
            .await
            .unwrap_err();
        assert_eq!(err.code, "AUTHLIB_REAUTH_REQUIRED");

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored[0].access_token.as_deref(), Some("old_bound_tok"));

        mock_validate.assert_async().await;
        mock_refresh.assert_async().await;
    }

    #[tokio::test]
    async fn test_authlib_unbound_mismatched_profile_retries_with_requested_profile() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let mut server = Server::new_async().await;
        let mock_refresh_step1 = server
            .mock("POST", "/authserver/refresh")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"legacy_tok""#.to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "token_step1",
                "clientToken": "client_legacy",
                "selectedProfile": { "id": "99999999999999999999999999999999", "name": "PrimaryChar" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let mock_refresh_step2 = server
            .mock("POST", "/authserver/refresh")
            .match_body(mockito::Matcher::Regex(r#""accessToken"\s*:\s*"token_step1""#.to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "token_step2",
                "clientToken": "client_legacy",
                "selectedProfile": { "id": "22222222222222222222222222222222", "name": "SecondaryChar" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let account = Account {
            id: "22222222-2222-2222-2222-222222222222".to_string(),
            username: "SecondaryChar".to_string(),
            account_type: AccountType::Authlib,
            access_token: Some("legacy_tok".to_string()),
            refresh_token: None,
            textures: None,
            authlib_url: Some(server.url()),
            authlib_server_name: None,
            client_token: Some("client_legacy".to_string()),
            authlib_email: Some("legacy@example.com".to_string()),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let updated = ensure_authlib_token_valid("22222222-2222-2222-2222-222222222222")
            .await
            .unwrap();
        assert_eq!(updated.access_token.as_deref(), Some("token_step2"));
        assert_eq!(updated.authlib_profile_bound, Some(true));

        mock_refresh_step1.assert_async().await;
        mock_refresh_step2.assert_async().await;
    }

    #[tokio::test]
    async fn test_save_authlib_persists_earlier_profile_when_later_profile_fails() {
        let _guard = TEST_MUTEX.lock().await;
        clear_authlib_files().await;

        let pre_existing = Account {
            id: "12345678-90ab-cdef-1234-567890abcdef".to_string(),
            username: "CharOne".to_string(),
            account_type: AccountType::Authlib,
            access_token: Some("old_tok_1".to_string()),
            refresh_token: None,
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: Some("cli_old".to_string()),
            authlib_email: Some("user@example.com".to_string()),
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: Some(false),
        };
        crate::auth::save_accounts(&[pre_existing]).await.unwrap();

        let mut server = Server::new_async().await;
        let mock_refresh_one = server
            .mock("POST", "/authserver/refresh")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "accessToken": "bound_tok_1",
                "clientToken": "cli_tok_1",
                "selectedProfile": { "id": "1234567890abcdef1234567890abcdef", "name": "CharOne" }
            }"#,
            )
            .expect(1)
            .create_async()
            .await;

        let mock_auth_two_fail = server
            .mock("POST", "/authserver/authenticate")
            .with_status(403)
            .with_header("content-type", "application/json")
            .with_body(r#"{"error":"ForbiddenOperationException","errorMessage":"Too many tokens"}"#)
            .expect(1)
            .create_async()
            .await;

        let err = save_authlib_accounts(
            server.url(),
            vec![
                YggdrasilProfile {
                    id: "1234567890abcdef1234567890abcdef".to_string(),
                    name: "CharOne".to_string(),
                },
                YggdrasilProfile {
                    id: "abcdef1234567890abcdef1234567890".to_string(),
                    name: "CharTwo".to_string(),
                },
            ],
            "acc_tok_1".to_string(),
            "cli_tok_1".to_string(),
            None,
            Some("user@example.com".to_string()),
            None,
            Some("secret_pw".to_string()),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("Too many tokens"));

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].access_token.as_deref(), Some("bound_tok_1"));
        assert_eq!(stored[0].authlib_profile_bound, Some(true));

        mock_refresh_one.assert_async().await;
        mock_auth_two_fail.assert_async().await;
    }
}
