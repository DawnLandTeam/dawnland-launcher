use std::fmt;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};
use tracing::Instrument;

const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_SWITCH_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum BackendRequestError {
    NotConfigured,
    Network(reqwest::Error),
}

impl fmt::Display for BackendRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => {
                write!(f, "Backend API URL is not configured (missing VITE_WEB_BACKEND_URL)")
            }
            Self::Network(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for BackendRequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotConfigured => None,
            Self::Network(err) => Some(err),
        }
    }
}

impl From<reqwest::Error> for BackendRequestError {
    fn from(err: reqwest::Error) -> Self {
        Self::Network(err)
    }
}

#[derive(Debug, Clone, Default)]
pub struct BackendRequestOptions<'a> {
    pub body: Option<&'a str>,
    pub signed: bool,
    pub extra_headers: &'a [(&'a str, &'a str)],
    pub timeout: Option<Duration>,
}

#[derive(Debug)]
struct EndpointState {
    active_index: usize,
    probed: bool,
    last_switch_at: Option<Instant>,
}

#[derive(Debug)]
pub struct BackendEndpointManager {
    endpoints: Vec<String>,
    state: RwLock<EndpointState>,
    probe_lock: Mutex<()>,
    probe_timeout: Duration,
    switch_cooldown: Duration,
}

fn push_normalized_endpoints(raw: Option<&str>, out: &mut Vec<String>) {
    let Some(value) = raw else {
        return;
    };
    for part in value.split(',') {
        let normalized = part.trim().trim_end_matches('/');
        if !normalized.is_empty() && !out.iter().any(|existing| existing == normalized) {
            out.push(normalized.to_string());
        }
    }
}

/// Parses primary and fallback backend URL strings (supporting comma-separated lists)
/// into a deduplicated, normalized list of base URLs.
pub fn parse_backend_endpoints(primary: Option<&str>, fallback: Option<&str>) -> Vec<String> {
    let mut endpoints = Vec::new();
    push_normalized_endpoints(primary, &mut endpoints);
    push_normalized_endpoints(fallback, &mut endpoints);
    endpoints
}

fn normalize_endpoint_list(endpoints: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for item in endpoints {
        let clean = item.trim().trim_end_matches('/');
        if !clean.is_empty() && !normalized.iter().any(|existing| existing == clean) {
            normalized.push(clean.to_string());
        }
    }
    normalized
}

impl BackendEndpointManager {
    pub fn new(endpoints: Vec<String>) -> Self {
        Self::with_timeouts(endpoints, DEFAULT_PROBE_TIMEOUT, DEFAULT_SWITCH_COOLDOWN)
    }

    pub fn with_timeouts(
        endpoints: Vec<String>,
        probe_timeout: Duration,
        switch_cooldown: Duration,
    ) -> Self {
        Self {
            endpoints: normalize_endpoint_list(endpoints),
            state: RwLock::new(EndpointState {
                active_index: 0,
                probed: false,
                last_switch_at: None,
            }),
            probe_lock: Mutex::new(()),
            probe_timeout,
            switch_cooldown,
        }
    }

    /// Races `GET /ping` across all configured endpoints once and picks the fastest healthy one.
    pub async fn ensure_probed(&self, client: &reqwest::Client) {
        if self.endpoints.is_empty() {
            let mut state = self.state.write().await;
            if !state.probed {
                state.probed = true;
                tracing::error!(
                    target: "dawnland_launcher_lib::backend",
                    "No backend API endpoints configured; set VITE_WEB_BACKEND_URL"
                );
            }
            return;
        }

        if self.endpoints.len() == 1 {
            let mut state = self.state.write().await;
            state.probed = true;
            return;
        }

        if self.state.read().await.probed {
            return;
        }

        let _guard = self.probe_lock.lock().await;
        if self.state.read().await.probed {
            return;
        }

        let started_at = Instant::now();
        let mut join_set = tokio::task::JoinSet::new();
        for (idx, base) in self.endpoints.iter().enumerate() {
            let url = format!("{}/ping", base);
            let client_clone = client.clone();
            let timeout = self.probe_timeout;
            join_set.spawn(
                async move {
                    let res = client_clone.get(&url).timeout(timeout).send().await;
                    (idx, res)
                }
                .instrument(tracing::Span::current()),
            );
        }

        let mut winner: Option<usize> = None;
        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, Ok(resp))) = joined {
                if resp.status().is_success() {
                    winner = Some(idx);
                    join_set.abort_all();
                    break;
                }
            }
        }

        let mut state = self.state.write().await;
        if let Some(winner_idx) = winner {
            state.active_index = winner_idx;
            state.probed = true;
            tracing::info!(
                target: "dawnland_launcher_lib::backend",
                endpoint = %self.endpoints[winner_idx],
                elapsed_ms = started_at.elapsed().as_millis() as u64,
                "Selected fastest healthy backend endpoint"
            );
        } else {
            state.active_index = 0;
            state.probed = true;
            tracing::warn!(
                target: "dawnland_launcher_lib::backend",
                fallback = %self.endpoints[0],
                "All backend /ping probes failed; keeping primary endpoint"
            );
        }
    }

    pub async fn active_url(&self, client: &reqwest::Client) -> Option<String> {
        self.ensure_probed(client).await;
        if self.endpoints.is_empty() {
            return None;
        }
        let idx = self
            .state
            .read()
            .await
            .active_index
            .min(self.endpoints.len() - 1);
        Some(self.endpoints[idx].clone())
    }

    async fn record_failover(&self, new_index: usize) {
        let mut state = self.state.write().await;
        if state.active_index != new_index {
            let cooldown_elapsed = state
                .last_switch_at
                .map(|t| t.elapsed() >= self.switch_cooldown)
                .unwrap_or(true);
            if cooldown_elapsed {
                state.active_index = new_index;
                state.last_switch_at = Some(Instant::now());
                tracing::info!(
                    target: "dawnland_launcher_lib::backend",
                    endpoint = %self.endpoints[new_index],
                    "Switched active backend endpoint after failover"
                );
            }
        }
    }

    async fn send_once(
        &self,
        client: &reqwest::Client,
        endpoint_idx: usize,
        method: reqwest::Method,
        normalized_path: &str,
        options: &BackendRequestOptions<'_>,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let base = &self.endpoints[endpoint_idx];
        let url = format!("{}{}", base, normalized_path);
        let mut req = if options.signed {
            crate::core::security::secure_request(
                client,
                method,
                &url,
                options.body.unwrap_or(""),
            )
        } else {
            client.request(method, &url)
        };
        for &(k, v) in options.extra_headers {
            req = req.header(k, v);
        }
        if let Some(b) = options.body {
            req = req.body(b.to_string());
        }
        if let Some(t) = options.timeout {
            req = req.timeout(t);
        }
        req.send().await
    }

    /// Sends an HTTP request to the active backend endpoint, automatically failing over
    /// to backup endpoints on network/timeout errors or HTTP 5xx responses.
    pub async fn send_request(
        &self,
        client: &reqwest::Client,
        method: reqwest::Method,
        path_and_query: &str,
        options: &BackendRequestOptions<'_>,
    ) -> Result<reqwest::Response, BackendRequestError> {
        if self.endpoints.is_empty() {
            return Err(BackendRequestError::NotConfigured);
        }

        self.ensure_probed(client).await;

        let initial_active = self
            .state
            .read()
            .await
            .active_index
            .min(self.endpoints.len() - 1);

        let mut candidates = Vec::with_capacity(self.endpoints.len());
        candidates.push(initial_active);
        for idx in 0..self.endpoints.len() {
            if idx != initial_active {
                candidates.push(idx);
            }
        }

        let normalized_path = if path_and_query.is_empty() || path_and_query.starts_with('/') {
            path_and_query.to_string()
        } else {
            format!("/{}", path_and_query)
        };

        for (pos, &idx) in candidates.iter().enumerate() {
            let has_more = pos + 1 < candidates.len();
            let base = &self.endpoints[idx];
            match self
                .send_once(client, idx, method.clone(), &normalized_path, options)
                .await
            {
                Ok(resp) if resp.status().is_server_error() && has_more => {
                    tracing::warn!(
                        target: "dawnland_launcher_lib::backend",
                        endpoint = %base,
                        status = %resp.status(),
                        path = %normalized_path,
                        "Backend returned 5xx; failing over to next endpoint"
                    );
                }
                Ok(resp) => {
                    if idx != initial_active && !resp.status().is_server_error() {
                        self.record_failover(idx).await;
                    }
                    return Ok(resp);
                }
                Err(err) if has_more => {
                    tracing::warn!(
                        target: "dawnland_launcher_lib::backend",
                        endpoint = %base,
                        error = %err,
                        path = %normalized_path,
                        "Backend request failed; failing over to next endpoint"
                    );
                }
                Err(err) => return Err(BackendRequestError::Network(err)),
            }
        }

        self.send_once(client, initial_active, method, &normalized_path, options)
            .await
            .map_err(BackendRequestError::Network)
    }
}

static GLOBAL_BACKEND: OnceLock<BackendEndpointManager> = OnceLock::new();

#[cfg(debug_assertions)]
fn resolve_global_endpoints() -> Vec<String> {
    let primary = std::env::var("VITE_WEB_BACKEND_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| option_env!("VITE_WEB_BACKEND_URL").map(String::from));
    let fallback = std::env::var("VITE_WEB_BACKEND_FALLBACK_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| option_env!("VITE_WEB_BACKEND_FALLBACK_URL").map(String::from));
    parse_backend_endpoints(primary.as_deref(), fallback.as_deref())
}

#[cfg(not(debug_assertions))]
fn resolve_global_endpoints() -> Vec<String> {
    parse_backend_endpoints(
        option_env!("VITE_WEB_BACKEND_URL"),
        option_env!("VITE_WEB_BACKEND_FALLBACK_URL"),
    )
}

pub fn global() -> &'static BackendEndpointManager {
    GLOBAL_BACKEND.get_or_init(|| BackendEndpointManager::new(resolve_global_endpoints()))
}

pub async fn warm_up_backend_endpoint() {
    global()
        .ensure_probed(crate::core::utils::get_http_client())
        .await;
}

pub async fn active_backend_url() -> Option<String> {
    global()
        .active_url(crate::core::utils::get_http_client())
        .await
}

pub async fn send_backend_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    path_and_query: &str,
    options: &BackendRequestOptions<'_>,
) -> Result<reqwest::Response, BackendRequestError> {
    global()
        .send_request(client, method, path_and_query, options)
        .await
}

#[tauri::command]
pub async fn get_active_backend_url() -> Result<String, String> {
    active_backend_url()
        .await
        .ok_or_else(|| BackendRequestError::NotConfigured.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::utils::get_http_client;
    use mockito::{Matcher, Server};

    #[test]
    fn test_parse_backend_endpoints_primary_and_fallback() {
        assert_eq!(
            parse_backend_endpoints(
                Some("https://primary.example.com/"),
                Some("https://fallback.example.com/")
            ),
            vec![
                "https://primary.example.com".to_string(),
                "https://fallback.example.com".to_string()
            ]
        );

        assert_eq!(
            parse_backend_endpoints(
                Some(" https://a.example.com/ , https://b.example.com "),
                Some("https://b.example.com/, https://c.example.com/")
            ),
            vec![
                "https://a.example.com".to_string(),
                "https://b.example.com".to_string(),
                "https://c.example.com".to_string()
            ]
        );

        assert_eq!(
            parse_backend_endpoints(None, Some("   ")),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn test_unconfigured_manager_returns_not_configured_error() {
        let manager = BackendEndpointManager::new(vec![]);
        assert_eq!(manager.active_url(get_http_client()).await, None);

        let err = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/client-config",
                &BackendRequestOptions::default(),
            )
            .await
            .expect_err("empty endpoint manager should fail explicitly");
        assert!(matches!(err, BackendRequestError::NotConfigured));
    }

    #[tokio::test]
    async fn test_probe_selects_healthy_or_faster_endpoint() {
        let mut server_a = Server::new_async().await;
        let mut server_b = Server::new_async().await;

        let mock_a = server_a
            .mock("GET", "/ping")
            .with_status(500)
            .create_async()
            .await;
        let mock_b = server_b
            .mock("GET", "/ping")
            .with_status(200)
            .with_body(r#"{"message":"pong"}"#)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![server_a.url(), server_b.url()]);
        let active = manager.active_url(get_http_client()).await;
        assert_eq!(active, Some(server_b.url()));

        mock_a.assert_async().await;
        mock_b.assert_async().await;
    }

    #[tokio::test]
    async fn test_failover_on_5xx_retries_backup_and_updates_active() {
        let mut primary = Server::new_async().await;
        let mut backup = Server::new_async().await;

        // Ensure startup probe deterministically selects primary.
        let _ping_primary = primary
            .mock("GET", "/ping")
            .with_status(200)
            .create_async()
            .await;
        let _ping_backup = backup
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        let mock_primary_fail = primary
            .mock("GET", "/api/client-config")
            .with_status(502)
            .expect(1)
            .create_async()
            .await;
        let mock_backup_ok = backup
            .mock("GET", "/api/client-config")
            .with_status(200)
            .with_body(r#"{"curseforgeApiKey":"ok"}"#)
            .expect(2)
            .create_async()
            .await;

        let manager = BackendEndpointManager::with_timeouts(
            vec![primary.url(), backup.url()],
            Duration::from_secs(2),
            Duration::from_secs(0),
        );

        let resp1 = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/client-config",
                &BackendRequestOptions::default(),
            )
            .await
            .expect("first request should fail over to backup");
        assert_eq!(resp1.status(), reqwest::StatusCode::OK);
        assert_eq!(manager.active_url(get_http_client()).await, Some(backup.url()));

        // Second request should go directly to backup without hitting primary again.
        let resp2 = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/client-config",
                &BackendRequestOptions::default(),
            )
            .await
            .expect("second request should use switched active backup");
        assert_eq!(resp2.status(), reqwest::StatusCode::OK);

        mock_primary_fail.assert_async().await;
        mock_backup_ok.assert_async().await;
    }

    #[tokio::test]
    async fn test_no_failover_on_4xx() {
        let mut primary = Server::new_async().await;
        let mut backup = Server::new_async().await;

        let _ping_primary = primary
            .mock("GET", "/ping")
            .with_status(200)
            .create_async()
            .await;
        let _ping_backup = backup
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        let mock_primary_403 = primary
            .mock("GET", "/api/servers/999")
            .with_status(403)
            .expect(1)
            .create_async()
            .await;
        let mock_backup_never = backup
            .mock("GET", "/api/servers/999")
            .with_status(200)
            .expect(0)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![primary.url(), backup.url()]);
        let resp = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/servers/999",
                &BackendRequestOptions::default(),
            )
            .await
            .expect("403 response should be returned without failover");

        assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN);
        assert_eq!(manager.active_url(get_http_client()).await, Some(primary.url()));
        mock_primary_403.assert_async().await;
        mock_backup_never.assert_async().await;
    }

    #[tokio::test]
    async fn test_failover_on_connection_error() {
        let mut primary = Server::new_async().await;
        let mut backup = Server::new_async().await;

        let _ping_primary = primary
            .mock("GET", "/ping")
            .with_status(200)
            .create_async()
            .await;
        let _ping_backup = backup
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        let mock_backup = backup
            .mock("GET", "/api/launcher/announcement")
            .with_status(200)
            .with_body(r#"{"announcements":[]}"#)
            .expect(1)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![primary.url(), backup.url()]);
        assert_eq!(manager.active_url(get_http_client()).await, Some(primary.url()));

        // Shut down primary mid-session to simulate sudden connection refusal.
        drop(primary);

        let resp = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/launcher/announcement",
                &BackendRequestOptions::default(),
            )
            .await
            .expect("connection error should fail over to backup");

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(manager.active_url(get_http_client()).await, Some(backup.url()));
        mock_backup.assert_async().await;
    }

    #[tokio::test]
    async fn test_post_body_and_hmac_headers_preserved_on_failover() {
        let mut primary = Server::new_async().await;
        let mut backup = Server::new_async().await;

        let _ping_primary = primary
            .mock("GET", "/ping")
            .with_status(200)
            .create_async()
            .await;
        let _ping_backup = backup
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        let body_payload = r#"{"device_code":"abc"}"#;
        let mock_primary_503 = primary
            .mock("POST", "/api/microsoft/token")
            .with_status(503)
            .expect(1)
            .create_async()
            .await;
        let mock_backup_ok = backup
            .mock("POST", "/api/microsoft/token")
            .match_header("content-type", "application/json")
            .match_header("x-launcher-time", Matcher::Any)
            .match_header("x-launcher-signature", Matcher::Any)
            .match_body(body_payload)
            .with_status(200)
            .with_body(r#"{"access_token":"tok","refresh_token":"ref"}"#)
            .expect(1)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![primary.url(), backup.url()]);
        let opts = BackendRequestOptions {
            body: Some(body_payload),
            signed: true,
            extra_headers: &[("Content-Type", "application/json")],
            timeout: None,
        };
        let resp = manager
            .send_request(
                get_http_client(),
                reqwest::Method::POST,
                "/api/microsoft/token",
                &opts,
            )
            .await
            .expect("POST should preserve body and HMAC headers on failover");

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        mock_primary_503.assert_async().await;
        mock_backup_ok.assert_async().await;
    }
}
