#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(unused_variables)]
use crate::auth::{get_accounts, modify_accounts, Account, AccountType};
use crate::error::{AppError, DawnlandError};
use serde::{Deserialize, Serialize};

/// Device code flow response from Microsoft.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DeviceCodeResponse {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub expires_in: i64,
    pub interval: Option<i64>,
    pub message: Option<String>,
}

/// Response for frontend to initiate Microsoft login.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginInitResponse {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub message: String,
}

/// Error types for Microsoft auth.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthError {
    pub code: String,
    pub message: String,
}

impl AuthError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

fn http_client() -> reqwest::Client {
    static MS_HTTP_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    MS_HTTP_CLIENT
        .get_or_init(|| {
            crate::core::utils::http_client_builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_else(|e| {
                    tracing::warn!("Failed to build Microsoft HTTP client: {}", e);
                    crate::core::utils::get_http_client().clone()
                })
        })
        .clone()
}

#[cfg(test)]
pub static MOCK_SERVER_URL: std::sync::LazyLock<std::sync::RwLock<String>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new("".to_string()));

#[cfg(test)]
fn get_mock_server_url() -> String {
    MOCK_SERVER_URL.read().unwrap().clone()
}

async fn send_microsoft_backend_post(
    client: &reqwest::Client,
    path: &str,
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<crate::core::backend::BackendResponse, crate::core::backend::BackendRequestError> {
    let opts = crate::core::backend::BackendRequestOptions {
        body,
        signed: true,
        extra_headers,
        timeout: None,
    };
    #[cfg(not(test))]
    {
        crate::core::backend::send_backend_request(client, reqwest::Method::POST, path, &opts).await
    }
    #[cfg(test)]
    {
        let manager =
            crate::core::backend::BackendEndpointManager::new(vec![get_mock_server_url()]);
        manager
            .send_request(client, reqwest::Method::POST, path, &opts)
            .await
    }
}

#[cfg(not(test))]
fn get_xbox_live_url() -> String {
    "https://user.auth.xboxlive.com/user/authenticate".to_string()
}

#[cfg(test)]
fn get_xbox_live_url() -> String {
    format!("{}/user/authenticate", get_mock_server_url())
}

#[cfg(not(test))]
fn get_xsts_url() -> String {
    "https://xsts.auth.xboxlive.com/xsts/authorize".to_string()
}

#[cfg(test)]
fn get_xsts_url() -> String {
    format!("{}/xsts/authorize", get_mock_server_url())
}

#[cfg(not(test))]
fn get_minecraft_auth_url() -> String {
    "https://api.minecraftservices.com/authentication/login_with_xbox".to_string()
}

#[cfg(test)]
fn get_minecraft_auth_url() -> String {
    format!("{}/authentication/login_with_xbox", get_mock_server_url())
}

#[cfg(not(test))]
fn get_minecraft_profile_url() -> String {
    "https://api.minecraftservices.com/minecraft/profile".to_string()
}

#[cfg(test)]
fn get_minecraft_profile_url() -> String {
    format!("{}/minecraft/profile", get_mock_server_url())
}

#[cfg(not(test))]
fn get_oauth_token_url() -> String {
    "https://login.live.com/oauth20_token.srf".to_string()
}

#[cfg(test)]
fn get_oauth_token_url() -> String {
    format!("{}/oauth20_token.srf", get_mock_server_url())
}

/// Initiate Microsoft Device Code Flow.
pub async fn start_microsoft_login() -> Result<LoginInitResponse, AppError> {
    let client = http_client();

    let response =
        send_microsoft_backend_post(&client, "/api/microsoft/devicecode", None, &[])
            .await
            .map_err(|e| format!("Failed to request device code: {e:?}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text_lossy().into_owned();
        return Err(DawnlandError::Unknown(format!(
            "Device code request failed: {} - {}",
            status, body
        ))
        .into());
    }

    let raw_text = response
        .text()
        .map_err(|e| format!("Failed to read response: {e}"))?;
    tracing::debug!("Received device code response from backend");

    let device_code: DeviceCodeResponse = serde_json::from_str(&raw_text).map_err(|e| {
        format!("Failed to parse device code response: {e}")
    })?;

    Ok(LoginInitResponse {
        user_code: device_code.user_code,
        device_code: device_code.device_code,
        verification_uri: device_code.verification_uri,
        message: device_code
            .message
            .unwrap_or_else(|| "Please enter the code on the website.".to_string()),
    })
}

/// Token request payload.
#[derive(Serialize)]
struct TokenPayload<'a> {
    device_code: &'a str,
}

/// Poll for token - returns (access_token, refresh_token).
async fn poll_for_token(device_code: &str) -> Result<(String, String), AppError> {
    let client = http_client();

    loop {
        let payload = TokenPayload { device_code };

        let body_str = serde_json::to_string(&payload).unwrap_or_default();
        let response = send_microsoft_backend_post(
            &client,
            "/api/microsoft/token",
            Some(&body_str),
            &[("Content-Type", "application/json")],
        )
        .await
        .map_err(|e| format!("Token request failed: {e:?}"))?;

        let raw_text = response
            .text()
            .map_err(|e| format!("Failed to read token response: {e}"))?;

        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: Option<String>,
            refresh_token: Option<String>,
            error: Option<String>,
            error_description: Option<String>,
        }

        let token_resp: TokenResponse = serde_json::from_str(&raw_text)
            .map_err(|e| format!("Failed to parse token response: {e}. Raw: {}", raw_text))?;

        if let Some(access_token) = token_resp.access_token {
            let refresh_token = token_resp.refresh_token.unwrap_or_default();
            tracing::debug!("Received Microsoft access token");
            return Ok((access_token, refresh_token));
        }

        if let Some(error) = &token_resp.error {
            // authorization_pending means user hasn't completed auth yet, continue polling
            if error == "authorization_pending" {
                tracing::debug!("User hasn't completed auth yet, polling...");
                tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
                continue;
            }
            // authorization_declined means user cancelled
            if error == "authorization_declined" {
                return Err(DawnlandError::Unknown(
                    "Authorization was declined by the user".to_string(),
                )
                .into());
            }
            // expired_token means the flow expired
            if error == "expired_token" {
                return Err(DawnlandError::Unknown(
                    "Device code flow expired. Please try again.".to_string(),
                )
                .into());
            }
            return Err(DawnlandError::Unknown(format!(
                "Token error: {} - {}",
                error,
                token_resp.error_description.unwrap_or_default()
            ))
            .into());
        }

        // No access_token and no error - wait and continue
        tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
    }
}

/// Exchange Microsoft token for Xbox Live token.
async fn get_xbox_live_token(ms_token: &str) -> Result<String, AppError> {
    let client = http_client();

    #[derive(Serialize)]
    struct XboxLiveAuthRequest {
        #[serde(rename = "Properties")]
        properties: XboxLiveProperties,
        #[serde(rename = "RelyingParty")]
        relying_party: &'static str,
        #[serde(rename = "TokenType")]
        token_type: &'static str,
    }

    #[derive(Serialize)]
    struct XboxLiveProperties {
        #[serde(rename = "AuthMethod")]
        auth_method: &'static str,
        #[serde(rename = "SiteName")]
        site_name: &'static str,
        #[serde(rename = "RpsTicket")]
        rps_ticket: String,
    }

    let request = XboxLiveAuthRequest {
        properties: XboxLiveProperties {
            auth_method: "RPS",
            site_name: "user.auth.xboxlive.com",
            rps_ticket: format!("d={}", ms_token),
        },
        relying_party: "http://auth.xboxlive.com",
        token_type: "JWT",
    };

    let response = client
        .post(get_xbox_live_url())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&request)
        .send()
        .await
        .map_err(|e| format!("Xbox Live auth request failed: {e:?}"))?;

    let status = response.status();
    let raw_text = response.text().await.unwrap_or_default();

    if !status.is_success() {
        let sanitized_body = sanitize_ms_log_text(&raw_text);
        if is_transient_http_status(status) {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Xbox Live auth temporarily unavailable ({}): {}",
                status,
                sanitized_body
            );
            return Err(DawnlandError::TransientRemoteError(format!(
                "Xbox Live auth temporarily unavailable ({})",
                status
            ))
            .into());
        }
        tracing::error!(
            target: "dawnland_launcher_lib::auth",
            "Xbox Live auth failed: {} - {}",
            status,
            sanitized_body
        );
        return Err(DawnlandError::Unknown(format!(
            "Xbox Live auth failed: {} - {}",
            status, sanitized_body
        ))
        .into());
    }

    #[derive(Deserialize)]
    struct XboxLiveAuthResponse {
        #[serde(rename = "Token")]
        token: Option<String>,
    }

    let xbl_resp: XboxLiveAuthResponse = serde_json::from_str(&raw_text)
        .map_err(|e| format!("Failed to parse Xbox Live response: {e}. Raw: {}", raw_text))?;

    let xbl_token = xbl_resp
        .token
        .ok_or_else(|| "No Xbox Live token in response".to_string())?;

    tracing::debug!("Received Xbox Live token");
    Ok(xbl_token)
}

/// Exchange Xbox Live token for XSTS token.
async fn get_xsts_token(xbl_token: &str) -> Result<(String, String), AppError> {
    let client = http_client();

    #[derive(Serialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct XstsRequest {
        pub properties: XstsProperties,
        pub relying_party: String,
        pub token_type: String,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct XstsProperties {
        pub sandbox_id: String,
        pub user_tokens: Vec<String>,
    }

    let request = XstsRequest {
        properties: XstsProperties {
            sandbox_id: "RETAIL".to_string(),
            user_tokens: vec![xbl_token.to_string()],
        },
        relying_party: "rp://api.minecraftservices.com/".to_string(),
        token_type: "JWT".to_string(),
    };

    tracing::debug!("Sending XSTS token exchange request");

    let response = client
        .post(get_xsts_url())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&request)
        .send()
        .await
        .map_err(|e| format!("XSTS auth request failed: {e:?}"))?;

    let status = response.status();
    let raw_text = response.text().await.unwrap_or_default();

    tracing::debug!("XSTS response status: {}", status);

    if !status.is_success() {
        let sanitized_body = sanitize_ms_log_text(&raw_text);
        if is_transient_http_status(status) {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "XSTS auth temporarily unavailable ({}): body='{}'",
                status,
                sanitized_body
            );
            return Err(DawnlandError::TransientRemoteError(format!(
                "XSTS auth temporarily unavailable ({})",
                status
            ))
            .into());
        }
        tracing::error!(
            target: "dawnland_launcher_lib::auth",
            "XSTS auth failed ({}): body='{}'",
            status,
            sanitized_body
        );
        // Try to parse the error as XErr for more details
        #[derive(Deserialize)]
        struct XErrResponse {
            #[serde(rename = "XErr")]
            xerr: Option<i64>,
            #[serde(rename = "Message")]
            message: Option<String>,
        }

        if let Ok(xerr_resp) = serde_json::from_str::<XErrResponse>(&raw_text) {
            if let Some(xerr) = xerr_resp.xerr {
                let detailed_error = match xerr {
                    2148916233 => "This account does not have Xbox Live. Please subscribe to Xbox Live.",
                    2148916235 => "This is a child account without adult approval. Please use an adult account.",
                    2148916236 => "This account is a child and needs parental verification.",
                    2148916237 => "This account requires parental consent for Xbox Live.",
                    _ => xerr_resp.message.as_deref().unwrap_or("Unknown XSTS error"),
                };
                return Err(DawnlandError::Unknown(format!(
                    "XSTS error ({}): {}",
                    xerr, detailed_error
                ))
                .into());
            }
        }
        return Err(
            DawnlandError::Unknown(format!("XSTS auth failed: {} - {}", status, sanitized_body))
                .into(),
        );
    }

    #[derive(Deserialize)]
    struct XSTSAuthResponse {
        #[serde(rename = "Token")]
        token: Option<String>,
        #[serde(rename = "DisplayClaims")]
        display_claims: Option<XSTSDisplayClaims>,
    }

    #[derive(Deserialize)]
    struct XSTSDisplayClaims {
        #[serde(rename = "xui")]
        xui: Option<Vec<XSTSUserClaim>>,
    }

    #[derive(Deserialize)]
    struct XSTSUserClaim {
        #[serde(rename = "uhs")]
        uhs: Option<String>,
    }

    let xsts_resp: XSTSAuthResponse = serde_json::from_str(&raw_text)
        .map_err(|e| format!("Failed to parse XSTS response: {e}. Raw: {}", raw_text))?;

    let token = xsts_resp
        .token
        .ok_or_else(|| "No XSTS token in response".to_string())?;

    // Get UHS from display claims.
    let uhs = xsts_resp
        .display_claims
        .and_then(|dc| dc.xui)
        .and_then(|mut xui| xui.pop())
        .and_then(|u| u.uhs)
        .unwrap_or_default();

    tracing::debug!("Received XSTS token");
    Ok((token, uhs))
}

fn current_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Extract the `exp` claim (Unix seconds) from a 3-part JWT without external JWT dependencies.
pub fn extract_jwt_exp(token: &str) -> Option<i64> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

    let mut parts = token.split('.');
    let header = parts.next()?;
    let payload = parts.next()?;
    let sig = parts.next()?;
    if parts.next().is_some() || header.is_empty() || payload.is_empty() || sig.is_empty() {
        return None;
    }

    let decoded = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    json.get("exp").and_then(|v| v.as_i64())
}

/// Exchange XSTS token for Minecraft access token and expiration timestamp.
async fn get_minecraft_token(xsts_token: &str, uhs: &str) -> Result<(String, Option<i64>), AppError> {
    let client = http_client();

    #[derive(Serialize)]
    struct MCAuthRequest {
        #[serde(rename = "identityToken")]
        identity_token: String,
    }

    let request = MCAuthRequest {
        identity_token: format!("XBL3.0 x={};{}", uhs, xsts_token),
    };

    let response = client
        .post(get_minecraft_auth_url())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&request)
        .send()
        .await
        .map_err(|e| format!("Minecraft auth request failed: {e:?}"))?;

    let status = response.status();
    let raw_text = response.text().await.unwrap_or_default();

    if !status.is_success() {
        let sanitized_body = sanitize_ms_log_text(&raw_text);
        if is_transient_http_status(status) {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Minecraft auth temporarily unavailable ({}): {}",
                status,
                sanitized_body
            );
            return Err(DawnlandError::TransientRemoteError(format!(
                "Minecraft auth temporarily unavailable ({})",
                status
            ))
            .into());
        }
        tracing::error!(
            target: "dawnland_launcher_lib::auth",
            "Minecraft auth failed: {} - {}",
            status,
            sanitized_body
        );
        return Err(DawnlandError::Unknown(format!(
            "Minecraft auth failed: {} - {}",
            status, sanitized_body
        ))
        .into());
    }

    #[derive(Deserialize)]
    struct MCAuthResponse {
        #[serde(rename = "access_token")]
        access_token: Option<String>,
        #[serde(rename = "expires_in")]
        expires_in: Option<i64>,
        #[serde(rename = "error")]
        error: Option<String>,
        #[serde(rename = "errorMessage")]
        error_message: Option<String>,
    }

    let mc_resp: MCAuthResponse = serde_json::from_str(&raw_text).map_err(|e| {
        format!(
            "Failed to parse Minecraft auth response: {e}. Raw: {}",
            raw_text
        )
    })?;

    if let Some(error) = mc_resp.error {
        return Err(DawnlandError::Unknown(format!(
            "Minecraft auth error: {} - {}",
            error,
            mc_resp.error_message.unwrap_or_default()
        ))
        .into());
    }

    let token = mc_resp
        .access_token
        .ok_or_else(|| "No Minecraft access token in response".to_string())?;
    let expires_at = extract_jwt_exp(&token)
        .or_else(|| mc_resp.expires_in.filter(|&s| s > 0).map(|s| current_unix_secs() + s));

    tracing::debug!("Received Minecraft access token");
    Ok((token, expires_at))
}

/// Get Minecraft profile (UUID, username, and textures).
pub async fn get_minecraft_profile(mc_token: &str) -> Result<(String, String, Option<crate::auth::AccountTextures>), AppError> {
    let client = http_client();

    let response = client
        .get(get_minecraft_profile_url())
        .header("Authorization", format!("Bearer {}", mc_token))
        .send()
        .await
        .map_err(DawnlandError::Network)?;

    let status = response.status();
    let raw_text = response
        .text()
        .await
        .map_err(DawnlandError::Network)?;

    if !status.is_success() {
        let code_u16 = status.as_u16();
        if code_u16 == 404 {
            tracing::error!("Account does not own Minecraft Java Edition");
            return Err(DawnlandError::MinecraftProfileRejected(
                "Account does not own Minecraft Java Edition. Please purchase the game first."
                    .to_string(),
            )
            .into());
        }
        if code_u16 == 401 || code_u16 == 403 {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Minecraft profile rejected access token ({})",
                status
            );
            return Err(DawnlandError::MinecraftProfileRejected(format!(
                "Minecraft profile rejected access token ({})",
                status
            ))
            .into());
        }
        if is_transient_http_status(status) {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Minecraft profile temporarily unavailable ({})",
                status
            );
            return Err(DawnlandError::TransientRemoteError(format!(
                "Minecraft profile temporarily unavailable ({})",
                status
            ))
            .into());
        }
        let sanitized = sanitize_ms_log_text(&raw_text);
        tracing::error!("Minecraft profile request failed: {} - {}", status, sanitized);
        return Err(DawnlandError::Unknown(format!(
            "Minecraft profile request failed: {} - {}",
            status, sanitized
        ))
        .into());
    }

    #[derive(Deserialize)]
    struct MCSkin {
        url: Option<String>,
        variant: Option<String>,
        state: Option<String>,
    }

    #[derive(Deserialize)]
    struct MCCape {
        url: Option<String>,
        state: Option<String>,
    }

    #[derive(Deserialize)]
    struct MCProfileResponse {
        #[serde(rename = "id")]
        id: Option<String>,
        #[serde(rename = "name")]
        name: Option<String>,
        skins: Option<Vec<MCSkin>>,
        capes: Option<Vec<MCCape>>,
    }

    let profile: MCProfileResponse = serde_json::from_str(&raw_text)
        .map_err(|e| format!("Failed to parse Minecraft profile: {e}. Raw: {}", raw_text))?;

    let uuid = profile
        .id
        .ok_or_else(|| "No UUID in profile response".to_string())?;
    let username = profile
        .name
        .ok_or_else(|| "No name in profile response".to_string())?;

    let mut textures = crate::auth::AccountTextures {
        skin_url: None,
        cape_url: None,
        variant: None,
    };

    if let Some(skins) = profile.skins {
        let active_skin = skins.iter().find(|s| s.state.as_deref() == Some("ACTIVE")).or_else(|| skins.first());
        if let Some(skin) = active_skin {
            textures.skin_url = skin.url.clone();
            textures.variant = skin.variant.clone();
        }
    }

    if let Some(capes) = profile.capes {
        let active_cape = capes.iter().find(|c| c.state.as_deref() == Some("ACTIVE")).or_else(|| capes.first());
        if let Some(cape) = active_cape {
            textures.cape_url = cape.url.clone();
        }
    }

    tracing::debug!("Received Minecraft profile: {} ({})", username, uuid);
    Ok((uuid, username, Some(textures)))
}

/// Poll for Microsoft login and complete the full authentication chain.
pub async fn poll_microsoft_token(device_code: &str) -> Result<Account, AppError> {
    tracing::debug!("Polling for Microsoft token...");

    // Step 1: Poll for Microsoft access token.
    let (ms_token, refresh_token) = poll_for_token(device_code).await?;
    tracing::debug!("Received Microsoft access token");

    // Step 2: Get Xbox Live token.
    let xbl_token = get_xbox_live_token(&ms_token).await?;
    tracing::debug!("Received Xbox Live token");

    // Step 3: Get XSTS token.
    let (xsts_token, uhs) = get_xsts_token(&xbl_token).await?;
    tracing::debug!("Received XSTS token");

    // Step 4: Get Minecraft access token.
    let (mc_token, expires_at) = get_minecraft_token(&xsts_token, &uhs).await?;
    tracing::debug!("Received Minecraft access token");

    // Step 5: Get Minecraft profile.
    let (uuid, username, textures) = get_minecraft_profile(&mc_token).await?;
    tracing::info!("Microsoft device-code login completed: {} ({})", username, uuid);

    // Create account.
    let account = Account {
        id: uuid,
        username,
        account_type: AccountType::Microsoft,
        access_token: Some(mc_token.clone()),
        refresh_token: Some(refresh_token.clone()),
        textures,
        authlib_url: None,
        authlib_server_name: None,
        client_token: None,
        authlib_email: None,
        expires_at,
        ms_auth_flow: Some("device_code".to_string()),
        authlib_profile_bound: None,
    };

    save_logged_in_microsoft_account(account.clone()).await?;

    Ok(account)
}

#[derive(Clone)]
struct PendingRotatedRefreshToken {
    replaced_refresh_token: String,
    new_refresh_token: String,
    ms_auth_flow: String,
}

static PENDING_ROTATED_REFRESH_TOKENS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, PendingRotatedRefreshToken>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

pub(crate) fn clear_pending_rotated_refresh_token(account_id: &str) {
    let key = account_id.replace('-', "").to_lowercase();
    let mut map = PENDING_ROTATED_REFRESH_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.remove(&key);
}

fn cache_pending_rotated_refresh_token(account_id: &str, pending: PendingRotatedRefreshToken) {
    let key = account_id.replace('-', "").to_lowercase();
    let mut map = PENDING_ROTATED_REFRESH_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.insert(key, pending);
}

fn resolve_effective_refresh_credentials(
    account: &Account,
) -> Result<(String, Option<String>, String), AppError> {
    let disk_rt = account
        .refresh_token
        .as_deref()
        .filter(|t| !t.is_empty())
        .ok_or(DawnlandError::MicrosoftReauthRequired)?
        .to_string();

    let key = account.id.replace('-', "").to_lowercase();
    let mut map = PENDING_ROTATED_REFRESH_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(pending) = map.get(&key) {
        if pending.replaced_refresh_token == disk_rt {
            return Ok((
                pending.new_refresh_token.clone(),
                Some(pending.ms_auth_flow.clone()),
                disk_rt,
            ));
        }
        map.remove(&key);
    }

    Ok((disk_rt.clone(), account.ms_auth_flow.clone(), disk_rt))
}

async fn save_logged_in_microsoft_account(account: Account) -> Result<(), DawnlandError> {
    let auth_lock = crate::auth::get_account_auth_lock(&account.id);
    let _auth_guard = auth_lock.lock().await;
    clear_pending_rotated_refresh_token(&account.id);

    modify_accounts(|accounts| {
        accounts.retain(|a| {
            let same_type = a.account_type == AccountType::Microsoft;
            let same_id =
                a.id.replace('-', "")
                    .eq_ignore_ascii_case(&account.id.replace('-', ""));
            !(same_type && same_id)
        });

        accounts.push(account);
        Ok(())
    })
    .await
}

#[derive(Deserialize)]
struct OAuthRefreshResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn sanitize_ms_log_text(raw: &str) -> String {
    let redacted = crate::logger::redact::redact_sensitive(raw);
    crate::logger::redact::truncate_for_log(&redacted, 256)
}

fn is_transient_http_status(status: reqwest::StatusCode) -> bool {
    let code = status.as_u16();
    code == 408 || code == 429 || status.is_server_error()
}

fn parse_oauth_refresh_response(
    raw_text: &str,
    fallback_refresh_token: &str,
) -> Result<(String, String), AppError> {
    let refresh_resp: OAuthRefreshResponse = serde_json::from_str(raw_text).map_err(|e| {
        format!(
            "Failed to parse refresh response: {e}. Raw: {}",
            sanitize_ms_log_text(raw_text)
        )
    })?;

    if let Some(error) = &refresh_resp.error {
        let error_desc = refresh_resp.error_description.clone().unwrap_or_default();

        // Only treat specific OAuth error codes as requiring re-authentication.
        // Other errors (like transient server errors) should not invalidate the session.
        let is_auth_error = error == "invalid_grant"
            || error == "invalid_client"
            || error == "invalid_request"
            || error == "unauthorized_client"
            || error == "refresh_token_expired";

        if is_auth_error {
            tracing::info!(
                target: "dawnland_launcher_lib::auth",
                "Microsoft token has expired or is invalid ({}): {}. User needs to re-authenticate.",
                error,
                error_desc
            );
            return Err(DawnlandError::MicrosoftReauthRequired.into());
        }

        tracing::error!(
            target: "dawnland_launcher_lib::auth",
            "Token refresh failed: {} - {}",
            error,
            error_desc
        );
        return Err(DawnlandError::Unknown(format!(
            "Token refresh error: {} - {}",
            error, error_desc
        ))
        .into());
    }

    let new_ms_token = refresh_resp
        .access_token
        .ok_or_else(|| "No access token in refresh response".to_string())?;

    let new_refresh_token = refresh_resp
        .refresh_token
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| fallback_refresh_token.to_string());

    Ok((new_ms_token, new_refresh_token))
}

async fn refresh_ms_oauth_pkce(refresh_token: &str) -> Result<(String, String), AppError> {
    let client = http_client();
    let client_id = "780ab3ca-a1a0-4830-ac98-92a595e85a13";
    let token_url = get_oauth_token_url();

    let params = [
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];

    let response = client
        .post(token_url)
        .header("Origin", "http://localhost:23333")
        .form(&params)
        .send()
        .await
        .map_err(DawnlandError::Network)?;

    let status = response.status();
    let raw_text = response
        .text()
        .await
        .map_err(|e| format!("Failed to read refresh response: {e}"))?;

    if is_transient_http_status(status) {
        tracing::warn!(
            target: "dawnland_launcher_lib::auth",
            "Microsoft OAuth refresh temporarily unavailable ({}): {}",
            status,
            sanitize_ms_log_text(&raw_text)
        );
        return Err(DawnlandError::TransientRemoteError(format!(
            "Microsoft OAuth refresh temporarily unavailable ({})",
            status
        ))
        .into());
    }

    parse_oauth_refresh_response(&raw_text, refresh_token)
}

async fn refresh_ms_oauth_device_code(refresh_token: &str) -> Result<(String, String), AppError> {
    #[derive(Serialize)]
    struct BackendRefreshPayload<'a> {
        refresh_token: &'a str,
    }

    let client = http_client();
    let body_str = serde_json::to_string(&BackendRefreshPayload { refresh_token }).unwrap_or_default();

    let response = send_microsoft_backend_post(
        &client,
        "/api/microsoft/refresh",
        Some(&body_str),
        &[("Content-Type", "application/json")],
    )
    .await
    .map_err(|e| match e {
        crate::core::backend::BackendRequestError::Network(err) => DawnlandError::Network(err),
        crate::core::backend::BackendRequestError::NotConfigured => {
            DawnlandError::Unknown(e.to_string())
        }
    })?;

    let status = response.status();
    let raw_text = response
        .text()
        .map_err(|e| format!("Failed to read device-code refresh response: {e}"))?;

    if is_transient_http_status(status) {
        tracing::warn!(
            target: "dawnland_launcher_lib::auth",
            "Microsoft OAuth refresh temporarily unavailable ({}): {}",
            status,
            sanitize_ms_log_text(&raw_text)
        );
        return Err(DawnlandError::TransientRemoteError(format!(
            "Microsoft OAuth refresh temporarily unavailable ({})",
            status
        ))
        .into());
    }

    parse_oauth_refresh_response(&raw_text, refresh_token)
}

async fn exchange_microsoft_refresh_token(
    refresh_token: &str,
    stored_flow: Option<&str>,
) -> Result<(String, String, &'static str), AppError> {
    match stored_flow {
        Some("device_code") => match refresh_ms_oauth_device_code(refresh_token).await {
            Ok((ms, rt)) => Ok((ms, rt, "device_code")),
            Err(e) if e.code == "MICROSOFT_REAUTH_REQUIRED" => {
                match refresh_ms_oauth_pkce(refresh_token).await {
                    Ok((ms, rt)) => Ok((ms, rt, "pkce")),
                    Err(fallback_err)
                        if crate::error::is_transient_remote_error(&fallback_err) =>
                    {
                        Err(fallback_err)
                    }
                    Err(_) => Err(DawnlandError::MicrosoftReauthRequired.into()),
                }
            }
            Err(e) => Err(e),
        },
        Some("pkce") => {
            let (ms, rt) = refresh_ms_oauth_pkce(refresh_token).await?;
            Ok((ms, rt, "pkce"))
        }
        _ => match refresh_ms_oauth_pkce(refresh_token).await {
            Ok((ms, rt)) => Ok((ms, rt, "pkce")),
            Err(e) if e.code == "MICROSOFT_REAUTH_REQUIRED" => {
                match refresh_ms_oauth_device_code(refresh_token).await {
                    Ok((ms, rt)) => Ok((ms, rt, "device_code")),
                    Err(fallback_err)
                        if crate::error::is_transient_remote_error(&fallback_err) =>
                    {
                        Err(fallback_err)
                    }
                    Err(_) => Err(DawnlandError::MicrosoftReauthRequired.into()),
                }
            }
            Err(e) => Err(e),
        },
    }
}

async fn persist_early_rotated_refresh_token(
    account_id: &str,
    expected_access_token: &Option<String>,
    expected_disk_rt: &str,
    new_refresh_token: &str,
    effective_flow: &str,
) -> Result<Option<Account>, AppError> {
    cache_pending_rotated_refresh_token(
        account_id,
        PendingRotatedRefreshToken {
            replaced_refresh_token: expected_disk_rt.to_string(),
            new_refresh_token: new_refresh_token.to_string(),
            ms_auth_flow: effective_flow.to_string(),
        },
    );

    let early_refresh_token = new_refresh_token.to_string();
    let early_flow = effective_flow.to_string();
    let expected_access = expected_access_token.clone();
    let expected_rt = expected_disk_rt.to_string();
    let target_id = account_id.to_string();

    let cas_result = modify_accounts(|all_accounts| {
        let a = all_accounts
            .iter_mut()
            .find(|a| a.id == target_id)
            .ok_or_else(|| DawnlandError::Unknown("Account not found".to_string()))?;

        let unchanged = a.access_token == expected_access
            && a.refresh_token.as_deref() == Some(expected_rt.as_str());
        if !unchanged {
            tracing::info!(
                target: "dawnland_launcher_lib::auth",
                "Microsoft account {} credentials changed while OAuth refresh was in flight; keeping newer login",
                target_id
            );
            return Ok(Some(a.clone()));
        }

        a.refresh_token = Some(early_refresh_token);
        a.ms_auth_flow = Some(early_flow);
        Ok(None)
    })
    .await;

    match cas_result {
        Ok(newer_opt) => {
            clear_pending_rotated_refresh_token(account_id);
            Ok(newer_opt)
        }
        Err(write_err) => {
            tracing::error!(
                target: "dawnland_launcher_lib::auth",
                "Failed to persist rotated Microsoft refresh token to disk (retained in recovery cache): {}",
                write_err
            );
            Err(DawnlandError::AccountPersistFailed(format!(
                "Failed to persist rotated Microsoft refresh token: {}",
                write_err
            ))
            .into())
        }
    }
}

struct FinalMicrosoftTokens {
    mc_token: String,
    refresh_token: String,
    expires_at: Option<i64>,
    flow: String,
    username: String,
    textures: Option<crate::auth::AccountTextures>,
}

async fn persist_final_microsoft_account(
    account_id: &str,
    expected_access_token: &Option<String>,
    expected_refresh_token: &str,
    tokens: FinalMicrosoftTokens,
) -> Result<Account, AppError> {
    let target_id = account_id.to_string();
    let expected_access = expected_access_token.clone();
    let expected_rt = expected_refresh_token.to_string();

    modify_accounts(|all_accounts| {
        let target = all_accounts
            .iter_mut()
            .find(|a| a.id == target_id)
            .ok_or_else(|| DawnlandError::Unknown("Account not found".to_string()))?;

        let unchanged = target.access_token == expected_access
            && target.refresh_token.as_deref() == Some(expected_rt.as_str());
        if !unchanged {
            tracing::info!(
                target: "dawnland_launcher_lib::auth",
                "Microsoft account {} changed before final token save; keeping newer credentials",
                target_id
            );
            return Ok(target.clone());
        }

        target.access_token = Some(tokens.mc_token);
        target.refresh_token = Some(tokens.refresh_token);
        target.expires_at = tokens.expires_at;
        target.ms_auth_flow = Some(tokens.flow);
        target.username = tokens.username;
        target.textures = tokens.textures;
        Ok(target.clone())
    })
    .await
    .map_err(|write_err| {
        DawnlandError::AccountPersistFailed(format!(
            "Failed to persist refreshed Microsoft account: {}",
            write_err
        ))
        .into()
    })
}

async fn refresh_microsoft_token_inner(account_id: &str) -> Result<Account, AppError> {
    tracing::info!(
        target: "dawnland_launcher_lib::auth",
        "Refreshing Microsoft token for account: {}",
        account_id
    );

    let accounts = get_accounts().await?;
    let account = accounts
        .into_iter()
        .find(|a| a.id == account_id)
        .ok_or_else(|| DawnlandError::Unknown("Account not found".to_string()))?;

    if account.account_type != AccountType::Microsoft {
        return Err(
            DawnlandError::Unknown("Account is not a Microsoft account".to_string()).into(),
        );
    }

    let expected_access_token = account.access_token.clone();
    let (refresh_token_to_use, flow_to_use, expected_disk_rt) =
        resolve_effective_refresh_credentials(&account)?;

    // Step 1: Refresh Microsoft OAuth token via matching flow (with legacy fallback).
    let (new_ms_token, new_refresh_token, effective_flow) =
        exchange_microsoft_refresh_token(&refresh_token_to_use, flow_to_use.as_deref()).await?;

    // Persist rotated refresh_token immediately (with in-memory recovery cache & CAS guard).
    if let Some(newer_account) = persist_early_rotated_refresh_token(
        account_id,
        &expected_access_token,
        &expected_disk_rt,
        &new_refresh_token,
        effective_flow,
    )
    .await?
    {
        return Ok(newer_account);
    }

    tracing::debug!("Microsoft token refreshed successfully");

    // Step 2: Get new Xbox Live token
    let xbl_token = get_xbox_live_token(&new_ms_token).await?;
    tracing::debug!("Xbox Live token refreshed");

    // Step 3: Get new XSTS token
    let (xsts_token, uhs) = get_xsts_token(&xbl_token).await?;
    tracing::debug!("XSTS token refreshed");

    // Step 4: Get new Minecraft access token
    let (mc_token, expires_at) = get_minecraft_token(&xsts_token, &uhs).await?;
    tracing::debug!("Minecraft access token refreshed");

    // Step 5: Fetch profile; only retain existing metadata on explicitly transient failures.
    let (new_username, textures) = match get_minecraft_profile(&mc_token).await {
        Ok((_, uname, tex)) => (uname, tex),
        Err(e) if crate::error::is_transient_remote_error(&e) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Profile fetch failed transiently after MC token refresh ({}): {}. Retaining existing profile metadata.",
                e.code,
                sanitize_ms_log_text(&e.message)
            );
            (account.username.clone(), account.textures.clone())
        }
        Err(e) => return Err(e),
    };

    let updated_account = persist_final_microsoft_account(
        account_id,
        &expected_access_token,
        &new_refresh_token,
        FinalMicrosoftTokens {
            mc_token,
            refresh_token: new_refresh_token.clone(),
            expires_at,
            flow: effective_flow.to_string(),
            username: new_username,
            textures,
        },
    )
    .await?;

    tracing::info!(
        target: "dawnland_launcher_lib::auth",
        "Account token refreshed for: {}",
        account_id
    );
    Ok(updated_account)
}

/// Refresh Microsoft token for a given account (serialized per account).
/// Returns updated account if successful, Err if refresh fails.
pub async fn refresh_microsoft_token(account_id: &str) -> Result<Account, AppError> {
    let auth_lock = crate::auth::get_account_auth_lock(account_id);
    let _auth_guard = auth_lock.lock().await;
    refresh_microsoft_token_inner(account_id).await
}

/// Refresh Microsoft token only if the stored `access_token` still matches `rejected_access_token`
/// (or is near/past expiry). Prevents double-rotating tokens after a concurrent refresh on 401.
pub async fn refresh_microsoft_token_if_unchanged(
    account_id: &str,
    rejected_access_token: Option<&str>,
) -> Result<Account, AppError> {
    const MC_TOKEN_EXPIRY_MARGIN_SECS: i64 = 300;
    let auth_lock = crate::auth::get_account_auth_lock(account_id);
    let _auth_guard = auth_lock.lock().await;

    if let Some(rejected) = rejected_access_token {
        let accounts = get_accounts().await?;
        if let Some(account) = accounts.into_iter().find(|a| a.id == account_id) {
            if let Some(current_token) = account.access_token.as_deref().filter(|t| !t.is_empty())
            {
                let not_expired = account
                    .expires_at
                    .or_else(|| extract_jwt_exp(current_token))
                    .is_none_or(|exp| exp - current_unix_secs() > MC_TOKEN_EXPIRY_MARGIN_SECS);
                if current_token != rejected && not_expired {
                    tracing::debug!(
                        target: "dawnland_launcher_lib::auth",
                        "Microsoft token for {} was already refreshed concurrently; reusing newer token",
                        account_id
                    );
                    return Ok(account);
                }
            }
        }
    }

    refresh_microsoft_token_inner(account_id).await
}

async fn probe_and_cache_microsoft_profile(
    account_id: &str,
    mut account: Account,
    token: &str,
) -> Result<Account, AppError> {
    match get_minecraft_profile(token).await {
        Ok((_, new_username, textures)) => {
            let cached_exp = current_unix_secs() + 900;
            account.expires_at = Some(cached_exp);
            account.username = new_username.clone();
            account.textures = textures.clone();
            let token_owned = token.to_string();
            let _ = modify_accounts(|all_accounts| {
                if let Some(a) = all_accounts.iter_mut().find(|a| a.id == account_id) {
                    if a.access_token.as_deref() == Some(token_owned.as_str()) {
                        a.expires_at = Some(cached_exp);
                        a.username = new_username;
                        a.textures = textures;
                    }
                }
                Ok(())
            })
            .await;
            Ok(account)
        }
        Err(e) if crate::error::is_transient_remote_error(&e) => {
            tracing::warn!(
                target: "dawnland_launcher_lib::auth",
                "Transient error or offline mode while probing Microsoft token ({}). Reusing existing token.",
                e.code
            );
            Ok(account)
        }
        Err(_) => refresh_microsoft_token_inner(account_id).await,
    }
}

/// Ensure the Microsoft account's Minecraft access token is valid, reusing cached
/// unexpired tokens across concurrent launches and only refreshing when needed.
pub async fn ensure_microsoft_token_valid(account_id: &str) -> Result<Account, AppError> {
    const MC_TOKEN_EXPIRY_MARGIN_SECS: i64 = 300;
    let auth_lock = crate::auth::get_account_auth_lock(account_id);
    let _auth_guard = auth_lock.lock().await;

    let accounts = get_accounts().await?;
    let mut account = accounts
        .into_iter()
        .find(|a| a.id == account_id)
        .ok_or_else(|| DawnlandError::Unknown("Account not found".to_string()))?;

    if account.account_type != AccountType::Microsoft {
        return Ok(account);
    }

    let Some(token) = account
        .access_token
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
    else {
        return refresh_microsoft_token_inner(account_id).await;
    };

    if let Some(exp) = account.expires_at.or_else(|| extract_jwt_exp(&token)) {
        if exp - current_unix_secs() <= MC_TOKEN_EXPIRY_MARGIN_SECS {
            return refresh_microsoft_token_inner(account_id).await;
        }
        if account.expires_at.is_none() {
            account.expires_at = Some(exp);
            let token_owned = token.clone();
            let _ = modify_accounts(|all_accounts| {
                if let Some(a) = all_accounts.iter_mut().find(|a| a.id == account_id) {
                    if a.access_token.as_deref() == Some(token_owned.as_str()) {
                        a.expires_at = Some(exp);
                    }
                }
                Ok(())
            })
            .await;
        }
        tracing::debug!(
            target: "dawnland_launcher_lib::auth",
            "Reusing valid Microsoft MC token for {}",
            account_id
        );
        return Ok(account);
    }

    // Legacy or non-JWT token without stored expiry: probe /minecraft/profile once.
    probe_and_cache_microsoft_profile(account_id, account, &token).await
}

/// Start Microsoft OAuth 2.0 PKCE flow
static OAUTH_LISTENER: tokio::sync::OnceCell<tokio::net::TcpListener> =
    tokio::sync::OnceCell::const_new();

pub async fn login_microsoft_oauth() -> Result<Account, AppError> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    tracing::info!("Starting Microsoft OAuth login flow");

    let client_id = "780ab3ca-a1a0-4830-ac98-92a595e85a13";
    let redirect_uri = "http://localhost:23333/auth-callback";

    // 1. Generate state and code verifier
    let state = uuid::Uuid::new_v4().simple().to_string();
    let code_verifier = format!(
        "{}{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );

    // 2. Generate code challenge
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());

    // 3. Construct URL
    let auth_url = format!(
        "https://login.live.com/oauth20_authorize.srf?client_id={}&response_type=code&redirect_uri={}&scope=XboxLive.signin%20offline_access&prompt=select_account&code_challenge={}&code_challenge_method=S256&state={}",
        client_id, urlencoding::encode(redirect_uri), code_challenge, state
    );

    // 4. Start local HTTP server
    // Reuse the listener so multiple clicks don't cause port binding errors
    let listener = OAUTH_LISTENER
        .get_or_try_init(|| async { tokio::net::TcpListener::bind("127.0.0.1:23333").await })
        .await
        .map_err(|e| format!("Failed to bind local server on port 23333: {}", e))?;

    // 5. Open browser
    open::that(auth_url).map_err(|e| format!("Failed to open browser: {}", e))?;

    // 6. Wait for callback with timeout
    let callback_result: Result<Result<String, String>, _> = tokio::time::timeout(tokio::time::Duration::from_secs(300), async {
        loop {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0; 4096];
                if let Ok(n) = stream.read(&mut buf).await {
                    let request = String::from_utf8_lossy(&buf[..n]);
                    // Look for GET /auth-callback?code=...&state=...
                    if request.starts_with("GET /auth-callback") {
                        let first_line = request.lines().next().unwrap_or("");
                        let parts: Vec<&str> = first_line.split(' ').collect();
                        if parts.len() >= 2 {
                            let path = parts[1];
                            if let Some(query) = path.split('?').nth(1) {
                                let mut code = String::new();
                                let mut returned_state = String::new();
                                for param in query.split('&') {
                                    let kv: Vec<&str> = param.split('=').collect();
                                    if kv.len() == 2 {
                                        if kv[0] == "code" {
                                            code = urlencoding::decode(kv[1]).map(|c| c.into_owned()).unwrap_or_else(|_| kv[1].to_string());
                                        } else if kv[0] == "state" {
                                            returned_state = urlencoding::decode(kv[1]).map(|c| c.into_owned()).unwrap_or_else(|_| kv[1].to_string());
                                        }
                                    }
                                }
                                
                                if returned_state == state && !code.is_empty() {
                                    // Send success response
                                    let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><head><title>Login Successful</title></head><body style=\"font-family: sans-serif; display: flex; align-items: center; justify-content: center; height: 100vh; background: #121212; color: white;\"><div style=\"text-align: center;\"><h1 style=\"color: #4ade80;\">Login Successful!</h1><p style=\"color: #d4d4d8; font-size: 14px;\">You can safely close this window and return to the launcher.</p></div></body></html>";
                                    let _ = stream.write_all(html.as_bytes()).await;
                                    return Ok(code);
                                } else {
                                    let html = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\n\r\nInvalid state or code.";
                                    let _ = stream.write_all(html.as_bytes()).await;
                                }
                            }
                        }
                    }
                }
            }
        }
    }).await;

    let code = match callback_result {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return Err(DawnlandError::Unknown(e).into()),
        Err(_) => {
            return Err(
                DawnlandError::Unknown("Login timed out after 5 minutes.".to_string()).into(),
            )
        }
    };

    tracing::debug!("Received authorization code from browser callback.");

    // 7. Exchange code for token
    let client = http_client();
    let token_url = get_oauth_token_url();

    let params = [
        ("client_id", client_id),
        ("code", &code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
        ("code_verifier", &code_verifier),
    ];

    let response = client
        .post(token_url)
        .header("Origin", "http://localhost:23333")
        .form(&params)
        .send()
        .await
        .map_err(|e| format!("Token request failed: {}", e))?;

    let raw_text = response
        .text()
        .await
        .map_err(|e| format!("Failed to read token response: {}", e))?;

    #[derive(Deserialize)]
    struct TokenResponse {
        access_token: Option<String>,
        refresh_token: Option<String>,
        error: Option<String>,
        error_description: Option<String>,
    }

    let token_resp: TokenResponse = serde_json::from_str(&raw_text).map_err(|e| {
        DawnlandError::Unknown(format!(
            "Failed to parse token response: {}. Raw: {}",
            e, raw_text
        ))
    })?;

    if let Some(error) = token_resp.error {
        return Err(DawnlandError::Unknown(format!(
            "Token error: {} - {}",
            error,
            token_resp.error_description.unwrap_or_default()
        ))
        .into());
    }

    let ms_token = token_resp
        .access_token
        .ok_or_else(|| DawnlandError::Unknown("No access token in response".to_string()))?;
    let refresh_token = token_resp.refresh_token.unwrap_or_default();

    tracing::debug!("Received Microsoft access token from OAuth flow");

    // 8. Continue with standard flow
    let xbl_token = get_xbox_live_token(&ms_token).await?;
    let (xsts_token, uhs) = get_xsts_token(&xbl_token).await?;
    let (mc_token, expires_at) = get_minecraft_token(&xsts_token, &uhs).await?;
    let (uuid, username, textures) = get_minecraft_profile(&mc_token).await?;
    tracing::info!("Microsoft OAuth login completed: {} ({})", username, uuid);

    // Create account
    let account = Account {
        id: uuid,
        username,
        account_type: AccountType::Microsoft,
        access_token: Some(mc_token.clone()),
        refresh_token: Some(refresh_token.clone()),
        textures,
        authlib_url: None,
        authlib_server_name: None,
        client_token: None,
        authlib_email: None,
        expires_at,
        ms_auth_flow: Some("pkce".to_string()),
        authlib_profile_bound: None,
    };

    save_logged_in_microsoft_account(account.clone()).await?;

    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Server;
    use std::sync::LazyLock;
    use tokio::sync::Mutex;

    use crate::auth::TEST_MUTEX;

    async fn clear_accounts() {
        let _ = crate::auth::save_accounts(&[]).await;
    }

    #[tokio::test]
    async fn test_start_microsoft_login() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;

        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }

        let mock = server
            .mock("POST", "/api/microsoft/devicecode")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "user_code": "ABCDEFGH",
                "device_code": "device_code_123",
                "verification_uri": "https://microsoft.com/link",
                "expires_in": 900,
                "interval": 5,
                "message": "Enter code ABCDEFGH at https://microsoft.com/link"
            }"#,
            )
            .create_async()
            .await;

        let result = start_microsoft_login().await;
        assert!(result.is_ok());
        let response = result.unwrap();
        assert_eq!(response.user_code, "ABCDEFGH");
        assert_eq!(response.device_code, "device_code_123");

        mock.assert_async().await;
    }

    #[tokio::test]
    async fn test_poll_microsoft_token_success() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;

        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }

        let mock_token = server
            .mock("POST", "/api/microsoft/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "access_token": "ms_access_token",
                "refresh_token": "ms_refresh_token"
            }"#,
            )
            .create_async()
            .await;

        let mock_xbl = server
            .mock("POST", "/user/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "Token": "xbl_token"
            }"#,
            )
            .create_async()
            .await;

        let mock_xsts = server
            .mock("POST", "/xsts/authorize")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "Token": "xsts_token",
                "DisplayClaims": {
                    "xui": [{"uhs": "user_hash"}]
                }
            }"#,
            )
            .create_async()
            .await;

        let mock_mc = server
            .mock("POST", "/authentication/login_with_xbox")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "access_token": "mc_access_token"
            }"#,
            )
            .create_async()
            .await;

        let mock_profile = server
            .mock("GET", "/minecraft/profile")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "id": "uuid-1234",
                "name": "TestPlayer"
            }"#,
            )
            .create_async()
            .await;

        clear_accounts().await;

        let result = poll_microsoft_token("dummy_device_code").await;
        assert!(
            result.is_ok(),
            "Failed to poll microsoft token: {:?}",
            result.err()
        );

        let account = result.unwrap();
        assert_eq!(account.username, "TestPlayer");
        assert_eq!(account.id, "uuid-1234");
        assert_eq!(account.access_token, Some("mc_access_token".to_string()));

        mock_token.assert_async().await;
        mock_xbl.assert_async().await;
        mock_xsts.assert_async().await;
        mock_mc.assert_async().await;
        mock_profile.assert_async().await;
    }

    #[tokio::test]
    async fn test_refresh_microsoft_token_success() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;

        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }

        // Setup a mock account in storage
        let account = Account {
            id: "test-uuid-refresh".to_string(),
            username: "RefreshPlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("old_mc_token".to_string()),
            refresh_token: Some("old_ms_refresh".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: None,
            ms_auth_flow: None,
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let mock_token = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{
                "access_token": "new_ms_access_token",
                "refresh_token": "new_ms_refresh_token"
            }"#)
            .create_async()
            .await;

        let mock_xbl = server
            .mock("POST", "/user/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "Token": "new_xbl_token" }"#)
            .create_async()
            .await;

        let mock_xsts = server
            .mock("POST", "/xsts/authorize")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "Token": "new_xsts_token", "DisplayClaims": { "xui": [{"uhs": "user_hash"}] } }"#)
            .create_async()
            .await;

        let mock_mc = server
            .mock("POST", "/authentication/login_with_xbox")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "access_token": "new_mc_access_token" }"#)
            .create_async()
            .await;
            
        let mock_profile = server
            .mock("GET", "/minecraft/profile")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "id": "test-uuid-refresh", "name": "test_username" }"#)
            .create_async()
            .await;

        let result = refresh_microsoft_token("test-uuid-refresh").await;
        assert!(result.is_ok(), "Refresh failed: {:?}", result.as_ref().err());
        let updated = result.unwrap();
        
        assert_eq!(updated.access_token, Some("new_mc_access_token".to_string()));
        assert_eq!(updated.refresh_token, Some("new_ms_refresh_token".to_string()));

        // Verify that the persisted account was updated as well
        let accounts = crate::auth::get_accounts().await.expect("failed to load accounts");
        let stored = accounts
            .into_iter()
            .find(|a| a.id == "test-uuid-refresh")
            .expect("persisted account should exist after refresh");
        assert_eq!(stored.access_token, Some("new_mc_access_token".to_string()));
        assert_eq!(stored.refresh_token, Some("new_ms_refresh_token".to_string()));

        mock_token.assert_async().await;
        mock_xbl.assert_async().await;
        mock_xsts.assert_async().await;
        mock_mc.assert_async().await;
        mock_profile.assert_async().await;
    }

    #[tokio::test]
    async fn test_ensure_microsoft_token_valid_reuses_unexpired_jwt() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let _guard = TEST_MUTEX.lock().await;
        let server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        clear_accounts().await;

        let future_exp = current_unix_secs() + 3600;
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{}}}"#, future_exp).as_bytes());
        let jwt = format!("{}.{}.sig", header, payload);

        let account = Account {
            id: "ms-jwt-uuid".to_string(),
            username: "JwtPlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some(jwt.clone()),
            refresh_token: Some("ms_rt".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: None,
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let first = ensure_microsoft_token_valid("ms-jwt-uuid").await.unwrap();
        let second = ensure_microsoft_token_valid("ms-jwt-uuid").await.unwrap();
        assert_eq!(first.access_token.as_deref(), Some(jwt.as_str()));
        assert_eq!(second.access_token.as_deref(), Some(jwt.as_str()));
        assert_eq!(first.expires_at, Some(future_exp));

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored[0].expires_at, Some(future_exp));
    }

    #[tokio::test]
    async fn test_refresh_microsoft_token_saves_rotated_refresh_token_before_downstream_failure() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        clear_accounts().await;

        let account = Account {
            id: "ms-rotate-uuid".to_string(),
            username: "RotatePlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("old_mc_token".to_string()),
            refresh_token: Some("old_refresh_token".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(1),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let mock_token = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "access_token": "new_ms_access_token",
                "refresh_token": "rotated_refresh_token"
            }"#,
            )
            .create_async()
            .await;

        let mock_xbl_429 = server
            .mock("POST", "/user/authenticate")
            .with_status(429)
            .with_body("Too Many Requests")
            .create_async()
            .await;

        let err = refresh_microsoft_token("ms-rotate-uuid").await.unwrap_err();
        assert_ne!(err.code, "MICROSOFT_REAUTH_REQUIRED");

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(
            stored[0].refresh_token.as_deref(),
            Some("rotated_refresh_token")
        );

        mock_token.assert_async().await;
        mock_xbl_429.assert_async().await;
    }

    #[tokio::test]
    async fn test_refresh_microsoft_token_if_unchanged_skips_when_already_rotated() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let _guard = TEST_MUTEX.lock().await;
        let server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        clear_accounts().await;

        let future_exp = current_unix_secs() + 3600;
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{}}}"#, future_exp).as_bytes());
        let newer_jwt = format!("{}.{}.sig", header, payload);

        let account = Account {
            id: "ms-unchanged-uuid".to_string(),
            username: "UnchangedPlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some(newer_jwt.clone()),
            refresh_token: Some("ms_rt".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(future_exp),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let res = refresh_microsoft_token_if_unchanged(
            "ms-unchanged-uuid",
            Some("stale_rejected_tok"),
        )
        .await
        .unwrap();
        assert_eq!(res.access_token.as_deref(), Some(newer_jwt.as_str()));
    }

    #[tokio::test]
    async fn test_rotated_refresh_token_recovered_after_persist_failure() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        crate::auth::FORCE_SAVE_ACCOUNTS_ERROR.store(false, std::sync::atomic::Ordering::SeqCst);
        clear_pending_rotated_refresh_token("ms-recover-uuid");
        clear_accounts().await;

        let account = Account {
            id: "ms-recover-uuid".to_string(),
            username: "RecoverPlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("old_mc_token".to_string()),
            refresh_token: Some("old_rt".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(1),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let mock_token_1 = server
            .mock("POST", "/oauth20_token.srf")
            .match_body(mockito::Matcher::Regex("refresh_token=old_rt".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"ms_tok_1","refresh_token":"rotated_rt"}"#)
            .expect(1)
            .create_async()
            .await;

        crate::auth::FORCE_SAVE_ACCOUNTS_ERROR.store(true, std::sync::atomic::Ordering::SeqCst);
        let first_err = refresh_microsoft_token("ms-recover-uuid").await;
        crate::auth::FORCE_SAVE_ACCOUNTS_ERROR.store(false, std::sync::atomic::Ordering::SeqCst);

        let err = first_err.unwrap_err();
        assert_eq!(err.code, "ACCOUNT_PERSIST_FAILED");

        let disk_after_fail = crate::auth::get_accounts().await.unwrap();
        assert_eq!(disk_after_fail[0].refresh_token.as_deref(), Some("old_rt"));

        let mock_token_2 = server
            .mock("POST", "/oauth20_token.srf")
            .match_body(mockito::Matcher::Regex("refresh_token=rotated_rt".to_string()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"ms_tok_2","refresh_token":"rotated_rt_2"}"#)
            .expect(1)
            .create_async()
            .await;
        let mock_xbl = server
            .mock("POST", "/user/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "Token": "xbl_tok" }"#)
            .create_async()
            .await;
        let mock_xsts = server
            .mock("POST", "/xsts/authorize")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "Token": "xsts_tok", "DisplayClaims": { "xui": [{"uhs": "uhs"}] } }"#)
            .create_async()
            .await;
        let mock_mc = server
            .mock("POST", "/authentication/login_with_xbox")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "access_token": "mc_tok_2" }"#)
            .create_async()
            .await;
        let mock_profile = server
            .mock("GET", "/minecraft/profile")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "id": "ms-recover-uuid", "name": "RecoverPlayer" }"#)
            .create_async()
            .await;

        let recovered = refresh_microsoft_token("ms-recover-uuid").await.unwrap();
        assert_eq!(recovered.access_token.as_deref(), Some("mc_tok_2"));
        assert_eq!(recovered.refresh_token.as_deref(), Some("rotated_rt_2"));

        mock_token_1.assert_async().await;
        mock_token_2.assert_async().await;
        mock_xbl.assert_async().await;
        mock_xsts.assert_async().await;
        mock_mc.assert_async().await;
        mock_profile.assert_async().await;
    }

    #[tokio::test]
    async fn test_refresh_microsoft_token_propagates_profile_401_and_probe_tolerates_503() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        clear_accounts().await;

        // Part A: 401 from /minecraft/profile during refresh must propagate MINECRAFT_PROFILE_REJECTED
        let account_a = Account {
            id: "ms-prof-401".to_string(),
            username: "Prof401".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("old_tok_a".to_string()),
            refresh_token: Some("rt_a".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(1),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account_a]).await.unwrap();

        let mock_token = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"ms_tok_a","refresh_token":"rt_a_2"}"#)
            .expect(1)
            .create_async()
            .await;
        let mock_xbl = server
            .mock("POST", "/user/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "Token": "xbl_a" }"#)
            .create_async()
            .await;
        let mock_xsts = server
            .mock("POST", "/xsts/authorize")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "Token": "xsts_a", "DisplayClaims": { "xui": [{"uhs": "uhs_a"}] } }"#)
            .create_async()
            .await;
        let mock_mc = server
            .mock("POST", "/authentication/login_with_xbox")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{ "access_token": "rejected_mc_tok" }"#)
            .create_async()
            .await;
        let mock_profile_401 = server
            .mock("GET", "/minecraft/profile")
            .with_status(401)
            .expect(1)
            .create_async()
            .await;

        let err = refresh_microsoft_token("ms-prof-401").await.unwrap_err();
        assert_eq!(err.code, "MINECRAFT_PROFILE_REJECTED");
        let stored_a = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored_a[0].access_token.as_deref(), Some("old_tok_a"));

        mock_token.assert_async().await;
        mock_xbl.assert_async().await;
        mock_xsts.assert_async().await;
        mock_mc.assert_async().await;
        mock_profile_401.assert_async().await;

        // Part B: 503 on legacy non-JWT probe reuses existing token without OAuth refresh
        let account_b = Account {
            id: "ms-probe-503".to_string(),
            username: "Probe503".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("opaque_valid_tok".to_string()),
            refresh_token: Some("rt_b".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: None,
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account_b]).await.unwrap();

        let mock_profile_503 = server
            .mock("GET", "/minecraft/profile")
            .with_status(503)
            .expect(1)
            .create_async()
            .await;
        let mock_oauth_never = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(200)
            .expect(0)
            .create_async()
            .await;

        let reused = ensure_microsoft_token_valid("ms-probe-503").await.unwrap();
        assert_eq!(reused.access_token.as_deref(), Some("opaque_valid_tok"));
        mock_profile_503.assert_async().await;
        mock_oauth_never.assert_async().await;
    }

    #[tokio::test]
    async fn test_refresh_does_not_overwrite_concurrent_login_replacement() {
        let _guard = TEST_MUTEX.lock().await;
        clear_pending_rotated_refresh_token("ms-cas-uuid");
        clear_accounts().await;

        let newer_account = Account {
            id: "ms-cas-uuid".to_string(),
            username: "NewerLogin".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("newer_mc_tok".to_string()),
            refresh_token: Some("newer_rt".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(current_unix_secs() + 3600),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[newer_account]).await.unwrap();

        let cas_result = persist_early_rotated_refresh_token(
            "ms-cas-uuid",
            &Some("stale_mc_tok".to_string()),
            "stale_rt",
            "stale_rotated_rt",
            "pkce",
        )
        .await
        .unwrap();

        let returned = cas_result.expect("CAS mismatch should return replacement account");
        assert_eq!(returned.access_token.as_deref(), Some("newer_mc_tok"));
        assert_eq!(returned.refresh_token.as_deref(), Some("newer_rt"));

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored[0].access_token.as_deref(), Some("newer_mc_tok"));
        assert_eq!(stored[0].refresh_token.as_deref(), Some("newer_rt"));
    }

    #[tokio::test]
    async fn test_refresh_microsoft_token_oauth_503_html_is_transient_and_keeps_account() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        clear_pending_rotated_refresh_token("ms-oauth-503");
        clear_accounts().await;

        let account = Account {
            id: "ms-oauth-503".to_string(),
            username: "OutagePlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("existing_mc_tok".to_string()),
            refresh_token: Some("existing_rt".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(current_unix_secs() - 60),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let mock_oauth_503 = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(503)
            .with_header("content-type", "text/html")
            .with_body("<html><body>503 Service Unavailable</body></html>")
            .expect(1)
            .create_async()
            .await;

        let err = refresh_microsoft_token("ms-oauth-503").await.unwrap_err();
        assert_eq!(err.code, "TRANSIENT_REMOTE_ERROR");
        mock_oauth_503.assert_async().await;

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, "ms-oauth-503");
        assert_eq!(stored[0].refresh_token.as_deref(), Some("existing_rt"));
    }

    #[tokio::test]
    async fn test_refresh_microsoft_token_mc_auth_503_is_transient_and_keeps_account() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }
        clear_pending_rotated_refresh_token("ms-mc-503");
        clear_accounts().await;

        let account = Account {
            id: "ms-mc-503".to_string(),
            username: "McOutagePlayer".to_string(),
            account_type: AccountType::Microsoft,
            access_token: Some("existing_mc_tok".to_string()),
            refresh_token: Some("existing_rt".to_string()),
            textures: None,
            authlib_url: None,
            authlib_server_name: None,
            client_token: None,
            authlib_email: None,
            expires_at: Some(current_unix_secs() - 60),
            ms_auth_flow: Some("pkce".to_string()),
            authlib_profile_bound: None,
        };
        crate::auth::save_accounts(&[account]).await.unwrap();

        let mock_oauth = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"new_ms_tok","refresh_token":"rotated_rt"}"#)
            .create_async()
            .await;
        let mock_xbl = server
            .mock("POST", "/user/authenticate")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Token":"xbl_tok"}"#)
            .create_async()
            .await;
        let mock_xsts = server
            .mock("POST", "/xsts/authorize")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Token":"xsts_tok","DisplayClaims":{"xui":[{"uhs":"uhs123"}]}}"#)
            .create_async()
            .await;
        let mock_mc_503 = server
            .mock("POST", "/authentication/login_with_xbox")
            .with_status(503)
            .with_header("content-type", "text/html")
            .with_body("<html>503 Service Unavailable</html>")
            .create_async()
            .await;

        let err = refresh_microsoft_token("ms-mc-503").await.unwrap_err();
        assert_eq!(err.code, "TRANSIENT_REMOTE_ERROR");

        mock_oauth.assert_async().await;
        mock_xbl.assert_async().await;
        mock_xsts.assert_async().await;
        mock_mc_503.assert_async().await;

        let stored = crate::auth::get_accounts().await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, "ms-mc-503");
        assert_eq!(stored[0].refresh_token.as_deref(), Some("rotated_rt"));
    }

    #[tokio::test]
    async fn test_exchange_refresh_legacy_fallback_propagates_transient_503() {
        let _guard = TEST_MUTEX.lock().await;
        let mut server = Server::new_async().await;
        {
            let mut url = MOCK_SERVER_URL.write().unwrap();
            *url = server.url();
        }

        let mock_pkce_invalid = server
            .mock("POST", "/oauth20_token.srf")
            .with_status(400)
            .with_header("content-type", "application/json")
            .with_body(r#"{"error":"invalid_grant","error_description":"wrong client"}"#)
            .expect(1)
            .create_async()
            .await;
        let mock_device_503 = server
            .mock("POST", "/api/microsoft/refresh")
            .with_status(503)
            .with_header("content-type", "text/html")
            .with_body("<html>503 Bad Gateway</html>")
            .expect(1)
            .create_async()
            .await;

        let err = exchange_microsoft_refresh_token("legacy_rt", None)
            .await
            .unwrap_err();
        assert_eq!(err.code, "TRANSIENT_REMOTE_ERROR");
        mock_pkce_invalid.assert_async().await;
        mock_device_503.assert_async().await;
    }
}
