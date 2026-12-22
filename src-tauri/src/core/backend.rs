use std::borrow::Cow;
use std::fmt;
use std::net::IpAddr;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};
use tracing::Instrument;

const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Default)]
pub struct BackendRequestOptions<'a> {
    pub body: Option<&'a str>,
    pub signed: bool,
    pub extra_headers: &'a [(&'a str, &'a str)],
    pub timeout: Option<Duration>,
}

#[derive(Debug)]
pub enum BackendRequestError {
    NotConfigured,
    Network(reqwest::Error),
}

impl fmt::Display for BackendRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => {
                write!(
                    f,
                    "Backend API URL is not configured (missing VITE_WEB_BACKEND_URL)"
                )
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

#[derive(Debug)]
pub enum BackendDownloadError {
    NotConfigured,
    HttpStatus(reqwest::StatusCode),
    Network(reqwest::Error),
    Io(std::io::Error),
    Cancelled,
}

impl fmt::Display for BackendDownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => write!(
                f,
                "Backend API URL is not configured (missing VITE_WEB_BACKEND_URL)"
            ),
            Self::HttpStatus(status) => write!(f, "Download failed: {}", status),
            Self::Network(err) => write!(f, "Network error during download: {}", err),
            Self::Io(err) => write!(f, "File I/O error during download: {}", err),
            Self::Cancelled => write!(f, "Download cancelled by user"),
        }
    }
}

impl std::error::Error for BackendDownloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Network(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackendResponse {
    endpoint: String,
    status: reqwest::StatusCode,
    body: Vec<u8>,
}

impl BackendResponse {
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn status(&self) -> reqwest::StatusCode {
        self.status
    }

    pub fn bytes(&self) -> &[u8] {
        &self.body
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.body
    }

    pub fn text(&self) -> Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.body.clone())
    }

    pub fn text_lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_slice(&self.body).map_err(|e| {
            let text = String::from_utf8_lossy(&self.body);
            let snippet = crate::core::utils::truncate_utf8(&text, 200);
            format!("Failed to parse JSON: {} - body: {}", e, snippet)
        })
    }
}

#[derive(Debug)]
struct EndpointState {
    active_index: usize,
    probed: bool,
}

#[derive(Debug)]
pub struct BackendEndpointManager {
    endpoints: Vec<String>,
    state: RwLock<EndpointState>,
    probe_lock: Mutex<()>,
    probe_timeout: Duration,
}

/// Allow HTTPS endpoints unconditionally, and allow plain HTTP only for loopback development hosts.
pub fn is_allowed_backend_endpoint(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.is_empty() {
        return false;
    }
    match parsed.scheme() {
        "https" => true,
        "http" => {
            if host.eq_ignore_ascii_case("localhost") {
                return true;
            }
            let ip_str = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host);
            ip_str
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

fn push_normalized_endpoints(raw: Option<&str>, out: &mut Vec<String>) {
    let Some(value) = raw else {
        return;
    };
    for part in value.split(',') {
        let normalized = part.trim().trim_end_matches('/');
        if normalized.is_empty() {
            continue;
        }
        if !is_allowed_backend_endpoint(normalized) {
            tracing::warn!(
                target: "dawnland_launcher_lib::backend",
                endpoint = %normalized,
                "Rejecting insecure or invalid backend endpoint URL (HTTPS required for non-loopback hosts)"
            );
            continue;
        }
        if !out.iter().any(|existing| existing == normalized) {
            out.push(normalized.to_string());
        }
    }
}

/// Parses primary and fallback backend URL strings (supporting comma-separated lists)
/// into a deduplicated, normalized list of allowed base URLs.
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
        if clean.is_empty() {
            continue;
        }
        if !is_allowed_backend_endpoint(clean) {
            tracing::warn!(
                target: "dawnland_launcher_lib::backend",
                endpoint = %clean,
                "Rejecting insecure or invalid backend endpoint URL (HTTPS required for non-loopback hosts)"
            );
            continue;
        }
        if !normalized.iter().any(|existing| existing == clean) {
            normalized.push(clean.to_string());
        }
    }
    normalized
}

fn normalize_path_and_query(path_and_query: &str) -> String {
    if path_and_query.is_empty() || path_and_query.starts_with('/') {
        path_and_query.to_string()
    } else {
        format!("/{}", path_and_query)
    }
}

fn is_idempotent_method(method: &reqwest::Method) -> bool {
    matches!(
        *method,
        reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::OPTIONS
    )
}

impl BackendEndpointManager {
    pub fn new(endpoints: Vec<String>) -> Self {
        Self::with_probe_timeout(endpoints, DEFAULT_PROBE_TIMEOUT)
    }

    pub fn with_probe_timeout(endpoints: Vec<String>, probe_timeout: Duration) -> Self {
        Self {
            endpoints: normalize_endpoint_list(endpoints),
            state: RwLock::new(EndpointState {
                active_index: 0,
                probed: false,
            }),
            probe_lock: Mutex::new(()),
            probe_timeout,
        }
    }

    pub fn endpoints(&self) -> &[String] {
        &self.endpoints
    }

    fn match_endpoint_path(parsed: &reqwest::Url, base: &str) -> Option<(String, String)> {
        let base_url = reqwest::Url::parse(base).ok()?;
        let base_host = base_url.host_str()?;
        let req_host = parsed.host_str()?;
        if parsed.scheme() != base_url.scheme()
            || !req_host.eq_ignore_ascii_case(base_host)
            || parsed.port_or_known_default() != base_url.port_or_known_default()
        {
            return None;
        }

        let req_path = parsed.path();
        let base_path = base_url.path().trim_end_matches('/');
        let suffix = if base_path.is_empty() {
            req_path
        } else if req_path == base_path {
            ""
        } else {
            req_path
                .strip_prefix(base_path)
                .filter(|rest| rest.starts_with('/'))?
        };

        let mut path_and_query = if suffix.is_empty() {
            "/".to_string()
        } else {
            suffix.to_string()
        };
        if let Some(q) = parsed.query() {
            path_and_query.push('?');
            path_and_query.push_str(q);
        }
        Some((base.to_string(), path_and_query))
    }

    /// Checks whether `url` belongs to any configured backend endpoint, returning
    /// `(matched_endpoint_base, path_and_query)` when matched.
    pub fn match_backend_path(&self, url: &str) -> Option<(String, String)> {
        let parsed = reqwest::Url::parse(url).ok()?;
        self.endpoints
            .iter()
            .find_map(|base| Self::match_endpoint_path(&parsed, base))
    }

    /// Races `GET /ping` across all configured endpoints once and picks the fastest healthy one.
    pub async fn ensure_probed(&self, client: &reqwest::Client) {
        if self.endpoints.is_empty() {
            let mut state = self.state.write().await;
            if !state.probed {
                state.probed = true;
                tracing::error!(
                    target: "dawnland_launcher_lib::backend",
                    "No valid backend API endpoints configured; set VITE_WEB_BACKEND_URL"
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

    pub async fn record_failover_to_endpoint(&self, endpoint: &str) {
        if let Some(idx) = self.endpoints.iter().position(|ep| ep == endpoint) {
            self.record_failover(idx).await;
        }
    }

    async fn record_failover(&self, new_index: usize) {
        let mut state = self.state.write().await;
        if state.active_index != new_index && new_index < self.endpoints.len() {
            state.active_index = new_index;
            tracing::info!(
                target: "dawnland_launcher_lib::backend",
                endpoint = %self.endpoints[new_index],
                "Switched active backend endpoint after failover"
            );
        }
    }

    async fn candidate_indices(&self) -> Vec<usize> {
        let initial_active = self
            .state
            .read()
            .await
            .active_index
            .min(self.endpoints.len().saturating_sub(1));

        let mut candidates = Vec::with_capacity(self.endpoints.len());
        candidates.push(initial_active);
        for idx in 0..self.endpoints.len() {
            if idx != initial_active {
                candidates.push(idx);
            }
        }
        candidates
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

    /// Sends an HTTP request directly to one specific configured endpoint and buffers its body.
    pub async fn send_request_to_endpoint(
        &self,
        client: &reqwest::Client,
        endpoint: &str,
        method: reqwest::Method,
        path_and_query: &str,
        options: &BackendRequestOptions<'_>,
    ) -> Result<BackendResponse, BackendRequestError> {
        let Some(idx) = self.endpoints.iter().position(|ep| ep == endpoint) else {
            return Err(BackendRequestError::NotConfigured);
        };
        let normalized_path = normalize_path_and_query(path_and_query);
        let resp = self
            .send_once(client, idx, method, &normalized_path, options)
            .await
            .map_err(BackendRequestError::Network)?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(BackendRequestError::Network)?;
        Ok(BackendResponse {
            endpoint: self.endpoints[idx].clone(),
            status,
            body: bytes.to_vec(),
        })
    }

    async fn handle_request_response(
        &self,
        resp: reqwest::Response,
        idx: usize,
        initial_active: usize,
        normalized_path: &str,
        can_retry_after_send: bool,
        has_more: bool,
    ) -> Result<Option<BackendResponse>, BackendRequestError> {
        let base = &self.endpoints[idx];
        let status = resp.status();
        if status.is_server_error() && can_retry_after_send && has_more {
            tracing::warn!(
                target: "dawnland_launcher_lib::backend",
                endpoint = %base,
                status = %status,
                path = %normalized_path,
                "Backend returned 5xx; failing over to next endpoint"
            );
            return Ok(None);
        }

        match resp.bytes().await {
            Ok(bytes) => {
                if idx != initial_active && !status.is_server_error() {
                    self.record_failover(idx).await;
                }
                Ok(Some(BackendResponse {
                    endpoint: base.to_string(),
                    status,
                    body: bytes.to_vec(),
                }))
            }
            Err(err) if can_retry_after_send && has_more => {
                tracing::warn!(
                    target: "dawnland_launcher_lib::backend",
                    endpoint = %base,
                    error = %err,
                    path = %normalized_path,
                    "Backend body read failed; failing over to next endpoint"
                );
                Ok(None)
            }
            Err(err) => Err(BackendRequestError::Network(err)),
        }
    }

    /// Sends an HTTP request to the active backend endpoint and reads its response body
    /// inside the retry loop. Retries idempotent requests on 5xx, network, and body-read
    /// failures; retries non-idempotent requests only on connection-establishment failures.
    pub async fn send_request(
        &self,
        client: &reqwest::Client,
        method: reqwest::Method,
        path_and_query: &str,
        options: &BackendRequestOptions<'_>,
    ) -> Result<BackendResponse, BackendRequestError> {
        if self.endpoints.is_empty() {
            return Err(BackendRequestError::NotConfigured);
        }

        self.ensure_probed(client).await;

        let candidates = self.candidate_indices().await;
        let initial_active = candidates[0];
        let normalized_path = normalize_path_and_query(path_and_query);
        let can_retry_after_send = is_idempotent_method(&method);

        for (pos, &idx) in candidates.iter().enumerate() {
            let has_more = pos + 1 < candidates.len();
            let base = &self.endpoints[idx];
            match self
                .send_once(client, idx, method.clone(), &normalized_path, options)
                .await
            {
                Ok(resp) => {
                    if let Some(done) = self
                        .handle_request_response(
                            resp,
                            idx,
                            initial_active,
                            &normalized_path,
                            can_retry_after_send,
                            has_more,
                        )
                        .await?
                    {
                        return Ok(done);
                    }
                }
                Err(err) if has_more && (can_retry_after_send || err.is_connect()) => {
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

        Err(BackendRequestError::NotConfigured)
    }

    async fn try_reuse_complete_file(
        &self,
        dest_path: &Path,
        total_size: u64,
        idx: usize,
        initial_active: usize,
        on_progress: &(impl Fn(u64, u64) + Send + Sync),
    ) -> bool {
        if total_size == 0 || !dest_path.exists() {
            return false;
        }
        let matches = tokio::fs::metadata(dest_path)
            .await
            .is_ok_and(|meta| meta.len() == total_size);
        if !matches {
            return false;
        }
        if idx != initial_active {
            self.record_failover(idx).await;
        }
        on_progress(total_size, total_size);
        true
    }

    async fn stream_body_to_file<F, C>(
        resp: &mut reqwest::Response,
        dest_path: &Path,
        total_size: u64,
        on_progress: &F,
        is_cancelled: &C,
    ) -> Result<(), BackendDownloadError>
    where
        F: Fn(u64, u64) + Send + Sync,
        C: Fn() -> bool + Send + Sync,
    {
        let mut file = tokio::fs::File::create(dest_path)
            .await
            .map_err(BackendDownloadError::Io)?;
        let mut downloaded: u64 = 0;
        on_progress(0, total_size);

        while let Some(chunk_res) = {
            if is_cancelled() {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(BackendDownloadError::Cancelled);
            }
            resp.chunk().await.transpose()
        } {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(err) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(dest_path).await;
                    on_progress(0, 0);
                    return Err(BackendDownloadError::Network(err));
                }
            };
            if let Err(io_err) = file.write_all(&chunk).await {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(BackendDownloadError::Io(io_err));
            }
            downloaded += chunk.len() as u64;
            on_progress(downloaded, total_size);
        }

        if let Err(io_err) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(BackendDownloadError::Io(io_err));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn attempt_download_from_endpoint<F, C>(
        &self,
        client: &reqwest::Client,
        idx: usize,
        initial_active: usize,
        normalized_path: &str,
        opts: &BackendRequestOptions<'_>,
        dest_path: &Path,
        has_more: bool,
        on_progress: &F,
        is_cancelled: &C,
    ) -> Result<bool, BackendDownloadError>
    where
        F: Fn(u64, u64) + Send + Sync,
        C: Fn() -> bool + Send + Sync,
    {
        let base = &self.endpoints[idx];
        let mut resp = match self
            .send_once(client, idx, reqwest::Method::GET, normalized_path, opts)
            .await
        {
            Ok(r) => r,
            Err(err) if has_more => {
                tracing::warn!(
                    target: "dawnland_launcher_lib::backend",
                    endpoint = %base,
                    error = %err,
                    path = %normalized_path,
                    "Backend file download request failed; failing over to next endpoint"
                );
                return Ok(false);
            }
            Err(err) => return Err(BackendDownloadError::Network(err)),
        };

        let status = resp.status();
        if status.is_server_error() && has_more {
            tracing::warn!(
                target: "dawnland_launcher_lib::backend",
                endpoint = %base,
                status = %status,
                path = %normalized_path,
                "Backend file download returned 5xx; failing over to next endpoint"
            );
            return Ok(false);
        }
        if !status.is_success() {
            return Err(BackendDownloadError::HttpStatus(status));
        }

        let total_size = resp.content_length().unwrap_or(0);
        if self
            .try_reuse_complete_file(dest_path, total_size, idx, initial_active, on_progress)
            .await
        {
            return Ok(true);
        }

        match Self::stream_body_to_file(&mut resp, dest_path, total_size, on_progress, is_cancelled)
            .await
        {
            Ok(()) => {
                if idx != initial_active {
                    self.record_failover(idx).await;
                }
                Ok(true)
            }
            Err(BackendDownloadError::Network(err)) if has_more => {
                tracing::warn!(
                    target: "dawnland_launcher_lib::backend",
                    endpoint = %base,
                    error = %err,
                    path = %normalized_path,
                    "Backend file download stream interrupted; failing over to next endpoint"
                );
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    /// Streams a file from the backend endpoints to `dest_path`, failing over across
    /// configured endpoints if headers fail, 5xx is returned, or the body stream breaks.
    pub async fn download_to_file<F, C>(
        &self,
        client: &reqwest::Client,
        path_and_query: &str,
        dest_path: &Path,
        signed: bool,
        on_progress: F,
        is_cancelled: C,
    ) -> Result<(), BackendDownloadError>
    where
        F: Fn(u64, u64) + Send + Sync,
        C: Fn() -> bool + Send + Sync,
    {
        if self.endpoints.is_empty() {
            return Err(BackendDownloadError::NotConfigured);
        }
        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(BackendDownloadError::Io)?;
        }

        self.ensure_probed(client).await;

        let candidates = self.candidate_indices().await;
        let initial_active = candidates[0];
        let normalized_path = normalize_path_and_query(path_and_query);
        let opts = BackendRequestOptions {
            signed,
            ..Default::default()
        };

        for (pos, &idx) in candidates.iter().enumerate() {
            if is_cancelled() {
                return Err(BackendDownloadError::Cancelled);
            }
            let has_more = pos + 1 < candidates.len();
            if self
                .attempt_download_from_endpoint(
                    client,
                    idx,
                    initial_active,
                    &normalized_path,
                    &opts,
                    dest_path,
                    has_more,
                    &on_progress,
                    &is_cancelled,
                )
                .await?
            {
                return Ok(());
            }
        }

        Err(BackendDownloadError::NotConfigured)
    }
}

static GLOBAL_BACKEND: OnceLock<BackendEndpointManager> = OnceLock::new();

#[cfg(any(debug_assertions, feature = "e2e"))]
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

#[cfg(not(any(debug_assertions, feature = "e2e")))]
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
) -> Result<BackendResponse, BackendRequestError> {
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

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

    #[test]
    fn test_parse_backend_endpoints_rejects_non_loopback_http() {
        assert_eq!(
            parse_backend_endpoints(
                Some("http://api.example.com, https://secure.example.com/, http://10.0.0.5:3030"),
                Some("http://localhost:3030/, http://127.0.0.1:3031/, http://[::1]:3032/")
            ),
            vec![
                "https://secure.example.com".to_string(),
                "http://localhost:3030".to_string(),
                "http://127.0.0.1:3031".to_string(),
                "http://[::1]:3032".to_string(),
            ]
        );
    }

    #[test]
    fn test_match_backend_path_recognizes_all_configured_endpoints_only() {
        let manager = BackendEndpointManager::new(vec![
            "https://api.example.com".to_string(),
            "https://backup.example.org:8443/sub".to_string(),
        ]);

        assert_eq!(
            manager.match_backend_path("https://api.example.com/api/translations/snapshot?v=2"),
            Some((
                "https://api.example.com".to_string(),
                "/api/translations/snapshot?v=2".to_string()
            ))
        );
        assert_eq!(
            manager.match_backend_path("https://BACKUP.example.org:8443/sub/api/servers/42/pack"),
            Some((
                "https://backup.example.org:8443/sub".to_string(),
                "/api/servers/42/pack".to_string()
            ))
        );
        // Reject scheme mismatch, port mismatch, subpath prefix confusion, and evil suffix host.
        assert_eq!(
            manager.match_backend_path("http://api.example.com/api/translations/snapshot"),
            None
        );
        assert_eq!(
            manager.match_backend_path("https://api.example.com.evil.com/api/servers/1/pack"),
            None
        );
        assert_eq!(
            manager.match_backend_path("https://backup.example.org:8443/sub2/api/servers/1/pack"),
            None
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

        let _mock_a = server_a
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

        // Only assert mock_b because join_set.abort_all() may cancel server_a's in-flight probe.
        mock_b.assert_async().await;
    }

    #[tokio::test]
    async fn test_failover_on_5xx_retries_backup_and_updates_active() {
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

        let manager = BackendEndpointManager::new(vec![primary.url(), backup.url()]);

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
        assert_eq!(resp1.endpoint(), backup.url());
        assert_eq!(manager.active_url(get_http_client()).await, Some(backup.url()));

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
    async fn test_failover_updates_active_immediately_on_repeated_switches() {
        let mut server_a = Server::new_async().await;
        let mut server_b = Server::new_async().await;

        let _ping_a = server_a
            .mock("GET", "/ping")
            .with_status(200)
            .create_async()
            .await;
        let _ping_b = server_b
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        // First switch: A returns 502, B returns 200 -> active must become B immediately.
        let _a_fail = server_a
            .mock("GET", "/api/test-switch-1")
            .with_status(502)
            .expect(1)
            .create_async()
            .await;
        let _b_ok = server_b
            .mock("GET", "/api/test-switch-1")
            .with_status(200)
            .expect(1)
            .create_async()
            .await;

        // Second switch immediately after (no cooldown wait): B returns 503, A returns 200 -> active must switch back to A immediately.
        let _b_fail = server_b
            .mock("GET", "/api/test-switch-2")
            .with_status(503)
            .expect(1)
            .create_async()
            .await;
        let _a_ok = server_a
            .mock("GET", "/api/test-switch-2")
            .with_status(200)
            .expect(1)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![server_a.url(), server_b.url()]);
        assert_eq!(manager.active_url(get_http_client()).await, Some(server_a.url()));

        let r1 = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/test-switch-1",
                &BackendRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(r1.status(), reqwest::StatusCode::OK);
        assert_eq!(manager.active_url(get_http_client()).await, Some(server_b.url()));

        let r2 = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/test-switch-2",
                &BackendRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(r2.status(), reqwest::StatusCode::OK);
        assert_eq!(manager.active_url(get_http_client()).await, Some(server_a.url()));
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

    async fn closed_loopback_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{}", addr)
    }

    #[tokio::test]
    async fn test_failover_on_connection_error() {
        let dead_primary_url = closed_loopback_url().await;
        let mut backup = Server::new_async().await;

        // Probe sees connection error on dead_primary_url and 503 on backup -> keeps active_index = 0.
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

        let manager = BackendEndpointManager::new(vec![dead_primary_url.clone(), backup.url()]);
        assert_eq!(manager.active_url(get_http_client()).await, Some(dead_primary_url));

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
    async fn test_non_idempotent_post_does_not_retry_on_5xx() {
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

        let mock_primary_500 = primary
            .mock("POST", "/api/microsoft/token")
            .with_status(500)
            .expect(1)
            .create_async()
            .await;
        let mock_backup_never = backup
            .mock("POST", "/api/microsoft/token")
            .with_status(200)
            .expect(0)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![primary.url(), backup.url()]);
        let opts = BackendRequestOptions {
            body: Some(r#"{"device_code":"abc"}"#),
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
            .expect("500 on POST should return without retrying backup");

        assert_eq!(resp.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
        mock_primary_500.assert_async().await;
        mock_backup_never.assert_async().await;
    }

    #[tokio::test]
    async fn test_post_fails_over_on_connect_refused_preserving_body_and_hmac() {
        let dead_primary_url = closed_loopback_url().await;
        let mut backup = Server::new_async().await;

        let _ping_backup = backup
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        let body_payload = r#"{"device_code":"abc"}"#;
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

        let manager = BackendEndpointManager::new(vec![dead_primary_url.clone(), backup.url()]);
        assert_eq!(manager.active_url(get_http_client()).await, Some(dead_primary_url));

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
            .expect("POST should fail over on connect error and preserve body + HMAC headers");

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        mock_backup_ok.assert_async().await;
    }

    async fn spawn_truncated_http_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /ping") {
                    let _ = socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await;
                } else {
                    // Send valid 200 headers promising 100 bytes, write 7 bytes, then drop socket.
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial",
                        )
                        .await;
                }
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{}", addr), handle)
    }

    #[tokio::test]
    async fn test_failover_on_truncated_body_read_error() {
        let (broken_url, handle) = spawn_truncated_http_server().await;
        let mut backup = Server::new_async().await;

        let _ping_backup = backup
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;
        let mock_backup_ok = backup
            .mock("GET", "/api/servers/1/pack")
            .with_status(200)
            .with_body("full-valid-body")
            .expect(1)
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![broken_url, backup.url()]);
        let resp = manager
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/api/servers/1/pack",
                &BackendRequestOptions::default(),
            )
            .await
            .expect("truncated body read should fail over to backup");

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.bytes(), b"full-valid-body");
        assert_eq!(manager.active_url(get_http_client()).await, Some(backup.url()));
        mock_backup_ok.assert_async().await;
        handle.abort();
    }

    #[tokio::test]
    async fn test_download_to_file_fails_over_on_5xx_and_truncated_stream() {
        let (broken_url, handle) = spawn_truncated_http_server().await;
        let mut server_502 = Server::new_async().await;
        let mut healthy = Server::new_async().await;

        let _ping_502 = server_502
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;
        let _ping_healthy = healthy
            .mock("GET", "/ping")
            .with_status(503)
            .create_async()
            .await;

        let mock_502 = server_502
            .mock("GET", "/api/servers/7/pack")
            .with_status(502)
            .expect(1)
            .create_async()
            .await;
        let mock_healthy = healthy
            .mock("GET", "/api/servers/7/pack")
            .match_header("x-launcher-time", Matcher::Any)
            .match_header("x-launcher-signature", Matcher::Any)
            .with_status(200)
            .with_body("zip-archive-bytes")
            .expect(1)
            .create_async()
            .await;

        let temp_dir = tempfile::tempdir().unwrap();
        let dest = temp_dir.path().join("pack.zip");
        let last_dl = Arc::new(AtomicU64::new(0));
        let last_dl_clone = last_dl.clone();

        let manager =
            BackendEndpointManager::new(vec![broken_url, server_502.url(), healthy.url()]);
        manager
            .download_to_file(
                get_http_client(),
                "/api/servers/7/pack",
                &dest,
                true,
                move |dl, _total| {
                    last_dl_clone.store(dl, Ordering::Relaxed);
                },
                || false,
            )
            .await
            .expect("download_to_file should recover across truncated stream and 502");

        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"zip-archive-bytes");
        assert_eq!(last_dl.load(Ordering::Relaxed), 17);
        assert_eq!(manager.active_url(get_http_client()).await, Some(healthy.url()));
        mock_502.assert_async().await;
        mock_healthy.assert_async().await;
        handle.abort();
    }

    #[test]
    fn test_backend_error_traits_response_helpers_and_endpoint_validation() {
        use std::error::Error;

        let req_unconf = BackendRequestError::NotConfigured;
        assert!(req_unconf.to_string().contains("not configured"));
        assert!(req_unconf.source().is_none());

        let dl_unconf = BackendDownloadError::NotConfigured;
        assert!(dl_unconf.to_string().contains("not configured"));
        assert!(dl_unconf.source().is_none());

        let dl_status = BackendDownloadError::HttpStatus(reqwest::StatusCode::NOT_FOUND);
        assert!(dl_status.to_string().contains("404"));
        assert!(dl_status.source().is_none());

        let dl_io = BackendDownloadError::Io(std::io::Error::other("disk full"));
        assert!(dl_io.to_string().contains("disk full"));
        assert!(dl_io.source().is_some());

        let dl_cancel = BackendDownloadError::Cancelled;
        assert!(dl_cancel.to_string().contains("cancelled"));
        assert!(dl_cancel.source().is_none());

        let resp = BackendResponse {
            endpoint: "https://api.example.com".to_string(),
            status: reqwest::StatusCode::OK,
            body: vec![0xff, 0xfe, b'o', b'k'],
        };
        assert_eq!(resp.endpoint(), "https://api.example.com");
        assert!(resp.text_lossy().contains("ok"));
        assert!(resp.json::<serde_json::Value>().is_err());

        assert!(!is_allowed_backend_endpoint("not-a-url"));
        assert!(!is_allowed_backend_endpoint("ftp://example.com"));
        assert!(!is_allowed_backend_endpoint("http://example.com"));
        assert!(is_allowed_backend_endpoint("https://api.example.com"));
        assert!(is_allowed_backend_endpoint("http://localhost:3000"));
        assert!(is_allowed_backend_endpoint("http://127.0.0.1:8080"));
        assert!(is_allowed_backend_endpoint("http://[::1]:8080"));

        let normalized = normalize_endpoint_list(vec![
            "".to_string(),
            "  http://insecure.example.com  ".to_string(),
            " https://a.example.com/ ".to_string(),
            "https://a.example.com".to_string(),
        ]);
        assert_eq!(normalized, vec!["https://a.example.com".to_string()]);
        assert_eq!(normalize_path_and_query("api/test"), "/api/test");
        assert_eq!(normalize_path_and_query("/api/test"), "/api/test");
    }

    #[tokio::test]
    async fn test_backend_empty_endpoints_cancel_404_and_reuse_complete_file() {
        let empty = BackendEndpointManager::new(vec![]);
        let req_err = empty
            .send_request(
                get_http_client(),
                reqwest::Method::GET,
                "/ping",
                &BackendRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(req_err, BackendRequestError::NotConfigured));

        let temp_dir = tempfile::tempdir().unwrap();
        let dest = temp_dir.path().join("file.bin");
        let dl_err = empty
            .download_to_file(get_http_client(), "/file", &dest, false, |_, _| {}, || false)
            .await
            .unwrap_err();
        assert!(matches!(dl_err, BackendDownloadError::NotConfigured));

        let mut server = Server::new_async().await;
        let _ping = server.mock("GET", "/ping").with_status(200).create_async().await;
        let _nf = server.mock("GET", "/missing").with_status(404).create_async().await;
        let _ok = server
            .mock("GET", "/data")
            .with_status(200)
            .with_body("1234567890")
            .create_async()
            .await;

        let manager = BackendEndpointManager::new(vec![server.url()]);
        let cancelled = manager
            .download_to_file(get_http_client(), "/data", &dest, false, |_, _| {}, || true)
            .await
            .unwrap_err();
        assert!(matches!(cancelled, BackendDownloadError::Cancelled));

        let not_found = manager
            .download_to_file(get_http_client(), "/missing", &dest, false, |_, _| {}, || false)
            .await
            .unwrap_err();
        assert!(matches!(not_found, BackendDownloadError::HttpStatus(reqwest::StatusCode::NOT_FOUND)));

        // Pre-seed destination with matching size to cover try_reuse_complete_file
        tokio::fs::write(&dest, b"abcdefghij").await.unwrap();
        let seen = Arc::new(AtomicU64::new(0));
        let seen_clone = seen.clone();
        manager
            .download_to_file(
                get_http_client(),
                "/data",
                &dest,
                false,
                move |dl, total| {
                    if dl == total {
                        seen_clone.store(dl, Ordering::Relaxed);
                    }
                },
                || false,
            )
            .await
            .unwrap();
        assert_eq!(seen.load(Ordering::Relaxed), 10);
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"abcdefghij");
    }
}
