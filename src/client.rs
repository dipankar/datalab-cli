//! HTTP client for the Datalab API.
//!
//! Datalab's processing endpoints are asynchronous: a submit request returns a
//! `request_check_url`, which is polled until the job reports `complete` or
//! `failed`. This module handles submission, polling (with backoff and an
//! overall deadline), retries of transient failures and streaming uploads and
//! downloads, so large files are never held in memory.

use crate::error::{DatalabError, Result};
use crate::output::Progress;
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::time::sleep;

const DEFAULT_BASE_URL: &str = "https://www.datalab.to/api/v1";
const DEFAULT_TIMEOUT_SECS: u64 = 300;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for a single poll request; the overall deadline still applies.
const POLL_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const INITIAL_POLL_DELAY_MS: u64 = 500;
const MAX_POLL_DELAY_MS: u64 = 5000;
const POLL_BACKOFF_MULTIPLIER: f64 = 1.5;
const DEFAULT_MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY_MS: u64 = 500;
const RETRY_MAX_DELAY_MS: u64 = 8000;
/// Longest `Retry-After` the CLI will wait for before giving up.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

#[derive(Debug, Deserialize)]
pub struct SubmitResponse {
    pub success: Option<bool>,
    pub request_id: Option<String>,
    pub request_check_url: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Value,
}

/// Retry behaviour for transient failures (HTTP 429/502/503/504, connection errors).
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Retries after the first attempt (0 disables retries).
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        let max_retries = std::env::var("DATALAB_MAX_RETRIES")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(DEFAULT_MAX_RETRIES);
        Self {
            max_retries,
            base_delay: Duration::from_millis(RETRY_BASE_DELAY_MS),
            max_delay: Duration::from_millis(RETRY_MAX_DELAY_MS),
        }
    }
}

impl RetryPolicy {
    /// Exponential backoff with jitter: a random delay in `[d/2, d]` where
    /// `d = min(base * 2^attempt, max)`.
    pub fn backoff(&self, attempt: u32) -> Duration {
        let exp = self
            .base_delay
            .saturating_mul(2u32.saturating_pow(attempt.min(16)))
            .min(self.max_delay);
        let half = exp / 2;
        half + half.mul_f64(jitter_fraction())
    }
}

/// Poll interval schedule for asynchronous jobs.
#[derive(Debug, Clone)]
pub struct PollPolicy {
    pub initial_delay: Duration,
    pub max_delay: Duration,
    pub multiplier: f64,
}

impl Default for PollPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(INITIAL_POLL_DELAY_MS),
            max_delay: Duration::from_millis(MAX_POLL_DELAY_MS),
            multiplier: POLL_BACKOFF_MULTIPLIER,
        }
    }
}

impl PollPolicy {
    pub fn next_delay(&self, current: Duration) -> Duration {
        current.mul_f64(self.multiplier).min(self.max_delay)
    }
}

/// Pseudo-random value in `[0, 1)` for backoff jitter (no extra dependency).
fn jitter_fraction() -> f64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    (hasher.finish() % 10_000) as f64 / 10_000.0
}

/// Parse a `Retry-After` header given in seconds (HTTP-date values are ignored).
fn retry_after(response: &Response) -> Option<Duration> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Options for one logical request (possibly several attempts).
#[derive(Clone, Copy)]
struct SendOpts {
    /// Safe to repeat after the server may have seen it (GET, PUT, DELETE).
    idempotent: bool,
    max_retries: u32,
    /// Per-attempt timeout (clamped to the deadline).
    timeout: Duration,
    deadline: Option<Instant>,
}

/// State of an asynchronous job, derived from a poll response.
#[derive(Debug, PartialEq)]
pub enum PollState {
    Pending(String),
    Complete,
    Failed(String),
}

/// Classify a poll response body. Datalab reports `status` as `processing`
/// (or similar) while running, then `complete` (with `success`) or `failed`.
pub fn classify_poll(body: &serde_json::Value) -> PollState {
    let success = body.get("success").and_then(|v| v.as_bool());
    let failure_message = || error_message(body).unwrap_or_else(|| "Processing failed".to_string());

    match body.get("status").and_then(|v| v.as_str()) {
        Some("complete") | Some("completed") => {
            if success == Some(false) {
                PollState::Failed(failure_message())
            } else {
                PollState::Complete
            }
        }
        Some("failed") | Some("error") | Some("cancelled") => PollState::Failed(failure_message()),
        Some(other) => PollState::Pending(other.to_string()),
        None if success == Some(false) => PollState::Failed(failure_message()),
        None => PollState::Failed("Poll response has no 'status' field".to_string()),
    }
}

/// Extract a human-readable error message from an API error body.
/// Handles `error`, `detail` (FastAPI, string or validation list) and `message`.
pub fn error_message(body: &serde_json::Value) -> Option<String> {
    for key in ["error", "detail", "message"] {
        match body.get(key) {
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => return Some(s.clone()),
            Some(serde_json::Value::Array(items)) if !items.is_empty() => {
                let parts: Vec<String> = items
                    .iter()
                    .map(|item| match item.get("msg").and_then(|m| m.as_str()) {
                        Some(msg) => match item.get("loc") {
                            Some(loc) => format!("{} ({})", msg, loc),
                            None => msg.to_string(),
                        },
                        None => item.to_string(),
                    })
                    .collect();
                return Some(parts.join("; "));
            }
            Some(v @ serde_json::Value::Object(_)) => return Some(v.to_string()),
            _ => {}
        }
    }
    None
}

pub struct DatalabClient {
    client: Client,
    api_key: String,
    base_url: String,
    timeout_secs: u64,
    retry: RetryPolicy,
    poll: PollPolicy,
}

impl DatalabClient {
    /// Build a client from `DATALAB_API_KEY` / `DATALAB_BASE_URL`.
    /// `timeout_secs` bounds each command end to end (submit + polling).
    pub fn new(timeout_secs: Option<u64>) -> Result<Self> {
        let api_key = std::env::var("DATALAB_API_KEY").unwrap_or_default();
        let base_url = std::env::var("DATALAB_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        Self::with_config(api_key, base_url, timeout_secs)
    }

    /// Build a client with explicit settings (used by tests and embedders).
    pub fn with_config(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        timeout_secs: Option<u64>,
    ) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(DatalabError::MissingApiKey);
        }
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("datalab-cli/", env!("CARGO_PKG_VERSION")))
            .build()?;

        Ok(Self {
            client,
            api_key: api_key.trim().to_string(),
            base_url: base_url.into(),
            timeout_secs: timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS),
            retry: RetryPolicy::default(),
            poll: PollPolicy::default(),
        })
    }

    pub fn with_retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn with_poll_policy(mut self, poll: PollPolicy) -> Self {
        self.poll = poll;
        self
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }

    fn timeout_error(&self, request_id: Option<&str>) -> DatalabError {
        DatalabError::Timeout {
            seconds: self.timeout_secs,
            request_id: request_id.map(String::from),
        }
    }

    fn endpoint(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Resolve a `request_check_url`, which may be absolute or relative.
    fn resolve_url(&self, url: &str) -> Result<String> {
        if url.starts_with("http://") || url.starts_with("https://") {
            return Ok(url.to_string());
        }
        let base = reqwest::Url::parse(&self.base_url)
            .map_err(|e| DatalabError::InvalidInput(format!("Invalid DATALAB_BASE_URL: {}", e)))?;
        base.join(url)
            .map(|u| u.to_string())
            .map_err(|e| DatalabError::InvalidResponse(format!("Bad request_check_url: {}", e)))
    }

    fn authed(&self, method: Method, url: &str) -> RequestBuilder {
        self.client
            .request(method, url)
            .header("X-API-Key", &self.api_key)
    }

    fn opts(&self, idempotent: bool) -> SendOpts {
        SendOpts {
            idempotent,
            max_retries: self.retry.max_retries,
            timeout: self.timeout(),
            deadline: None,
        }
    }

    /// Send a request, retrying transient failures with backoff and jitter.
    ///
    /// * 429 is retried for every method (the request was rejected, not run),
    ///   honouring `Retry-After`.
    /// * 502/503/504 and timeouts are retried only for idempotent requests.
    /// * Connection failures are retried for every method (nothing was sent).
    async fn send<F>(
        &self,
        opts: SendOpts,
        progress: Option<&Progress>,
        build: F,
    ) -> Result<Response>
    where
        F: Fn() -> Result<RequestBuilder>,
    {
        let mut attempt: u32 = 0;
        loop {
            let timeout = match opts.deadline {
                Some(deadline) => {
                    let left = remaining(deadline);
                    if left.is_zero() {
                        return Err(self.timeout_error(None));
                    }
                    left.min(opts.timeout)
                }
                None => opts.timeout,
            };

            let result = build()?.timeout(timeout).send().await;

            let (reason, server_delay) = match &result {
                Ok(resp) => {
                    let status = resp.status();
                    if status == StatusCode::TOO_MANY_REQUESTS {
                        (Some("rate_limited".to_string()), retry_after(resp))
                    } else if opts.idempotent && matches!(status.as_u16(), 502..=504) {
                        (Some(format!("http_{}", status.as_u16())), retry_after(resp))
                    } else {
                        (None, None)
                    }
                }
                Err(e) if e.is_connect() => (Some("connect_error".to_string()), None),
                Err(e) if opts.idempotent && e.is_timeout() => (Some("timeout".to_string()), None),
                Err(_) => (None, None),
            };

            let give_up = |result: std::result::Result<Response, reqwest::Error>| match result {
                Ok(resp) => Ok(resp),
                Err(e) if e.is_timeout() => Err(self.timeout_error(None)),
                Err(e) => Err(DatalabError::NetworkError(e)),
            };

            let Some(reason) = reason else {
                return give_up(result);
            };
            if attempt >= opts.max_retries {
                return give_up(result);
            }

            let delay = match server_delay {
                Some(d) if d > MAX_RETRY_AFTER => return give_up(result),
                Some(d) => d,
                None => self.retry.backoff(attempt),
            };
            if let Some(deadline) = opts.deadline {
                if delay >= remaining(deadline) {
                    return give_up(result);
                }
            }

            attempt += 1;
            if let Some(p) = progress {
                p.retry(attempt, delay.as_secs_f64(), &reason);
            }
            sleep(delay).await;
        }
    }

    async fn handle_response(&self, response: Response) -> Result<serde_json::Value> {
        let status = response.status();

        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = retry_after(&response).map(|d| d.as_secs());
            return Err(DatalabError::RateLimited { retry_after });
        }

        let bytes = response.bytes().await?;
        let parsed = serde_json::from_slice::<serde_json::Value>(&bytes);

        if !status.is_success() {
            let message = match &parsed {
                Ok(body) => error_message(body),
                Err(_) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let text = text.trim();
                    (!text.is_empty()).then(|| text.chars().take(300).collect())
                }
            }
            .unwrap_or_else(|| {
                status
                    .canonical_reason()
                    .unwrap_or("Unknown error")
                    .to_string()
            });
            return Err(DatalabError::ApiError {
                status: status.as_u16(),
                message,
            });
        }

        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(serde_json::Value::Null);
        }
        parsed.map_err(|e| {
            DatalabError::InvalidResponse(format!(
                "expected JSON from the API (HTTP {}): {}",
                status.as_u16(),
                e
            ))
        })
    }

    pub async fn get(&self, path: &str) -> Result<serde_json::Value> {
        let url = self.endpoint(path);
        let response = self
            .send(self.opts(true), None, || Ok(self.authed(Method::GET, &url)))
            .await?;
        self.handle_response(response).await
    }

    pub async fn delete(&self, path: &str) -> Result<serde_json::Value> {
        let url = self.endpoint(path);
        let response = self
            .send(self.opts(true), None, || {
                Ok(self.authed(Method::DELETE, &url))
            })
            .await?;
        self.handle_response(response).await
    }

    pub async fn post_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let url = self.endpoint(path);
        let response = self
            .send(self.opts(false), None, || {
                Ok(self.authed(Method::POST, &url).json(body))
            })
            .await?;
        self.handle_response(response).await
    }

    /// POST a multipart form. `make_form` is called once per attempt because a
    /// form (and its streamed file body) can only be sent once.
    pub async fn post_form<F>(&self, path: &str, make_form: F) -> Result<serde_json::Value>
    where
        F: Fn() -> Result<Form>,
    {
        let url = self.endpoint(path);
        let response = self
            .send(self.opts(false), None, || {
                Ok(self.authed(Method::POST, &url).multipart(make_form()?))
            })
            .await?;
        self.handle_response(response).await
    }

    /// Submit a multipart job and poll until it finishes or `--timeout` elapses.
    pub async fn submit_and_poll<F>(
        &self,
        path: &str,
        make_form: F,
        progress: &Progress,
    ) -> Result<serde_json::Value>
    where
        F: Fn() -> Result<Form>,
    {
        let deadline = Instant::now() + self.timeout();
        let url = self.endpoint(path);
        let opts = SendOpts {
            deadline: Some(deadline),
            ..self.opts(false)
        };
        let response = self
            .send(opts, Some(progress), || {
                Ok(self.authed(Method::POST, &url).multipart(make_form()?))
            })
            .await?;
        let body = self.handle_response(response).await?;
        self.poll_submitted(body, deadline, progress).await
    }

    /// Submit a JSON job and poll until it finishes or `--timeout` elapses.
    pub async fn submit_json_and_poll(
        &self,
        path: &str,
        body: &serde_json::Value,
        progress: &Progress,
    ) -> Result<serde_json::Value> {
        let deadline = Instant::now() + self.timeout();
        let url = self.endpoint(path);
        let opts = SendOpts {
            deadline: Some(deadline),
            ..self.opts(false)
        };
        let response = self
            .send(opts, Some(progress), || {
                Ok(self.authed(Method::POST, &url).json(body))
            })
            .await?;
        let submitted = self.handle_response(response).await?;
        self.poll_submitted(submitted, deadline, progress).await
    }

    async fn poll_submitted(
        &self,
        body: serde_json::Value,
        deadline: Instant,
        progress: &Progress,
    ) -> Result<serde_json::Value> {
        let submit: SubmitResponse = serde_json::from_value(body.clone()).map_err(|e| {
            DatalabError::InvalidResponse(format!("unexpected submit response: {}", e))
        })?;

        if submit.success == Some(false) {
            let msg = error_message(&body).unwrap_or_else(|| "Request submission failed".into());
            return Err(DatalabError::ProcessingFailed(msg));
        }

        if let Some(ref request_id) = submit.request_id {
            progress.submit(request_id);
        }

        let check_url = submit.request_check_url.ok_or_else(|| {
            DatalabError::InvalidResponse("submit response has no request_check_url".to_string())
        })?;
        let check_url = self.resolve_url(&check_url)?;

        self.poll_until_complete(&check_url, submit.request_id.as_deref(), deadline, progress)
            .await
    }

    async fn poll_until_complete(
        &self,
        check_url: &str,
        request_id: Option<&str>,
        deadline: Instant,
        progress: &Progress,
    ) -> Result<serde_json::Value> {
        let with_id = |msg: String| match request_id {
            Some(id) => format!("{} (request_id: {})", msg, id),
            None => msg,
        };
        // Transient poll failures are retried until the deadline: the job is
        // already running server-side, so giving up early would waste it.
        let opts = SendOpts {
            idempotent: true,
            max_retries: u32::MAX,
            timeout: POLL_REQUEST_TIMEOUT,
            deadline: Some(deadline),
        };
        let mut delay = self.poll.initial_delay;

        loop {
            let left = remaining(deadline);
            if left.is_zero() {
                return Err(self.timeout_error(request_id));
            }
            sleep(delay.min(left)).await;

            let response = self
                .send(opts, Some(progress), || {
                    Ok(self.authed(Method::GET, check_url))
                })
                .await
                .map_err(|e| match e {
                    DatalabError::Timeout { .. } => self.timeout_error(request_id),
                    other => other,
                })?;
            let body = self.handle_response(response).await?;

            match classify_poll(&body) {
                PollState::Complete => {
                    progress.poll("complete");
                    return Ok(body);
                }
                PollState::Failed(msg) => {
                    progress.poll("failed");
                    return Err(DatalabError::ProcessingFailed(with_id(msg)));
                }
                PollState::Pending(status) => {
                    progress.poll(&status);
                    delay = self.poll.next_delay(delay);
                }
            }
        }
    }

    /// Upload a file to a presigned URL, streaming it from disk.
    /// The API key is deliberately not sent to the presigned host.
    pub async fn upload_file_to_presigned_url(
        &self,
        upload_url: &str,
        file_path: &Path,
        content_type: &str,
        progress: &Progress,
    ) -> Result<()> {
        let total_bytes = file_size(file_path)?;
        progress.upload(0, total_bytes);

        let response = self
            .send(self.opts(true), Some(progress), || {
                Ok(self
                    .client
                    .put(upload_url)
                    .header(reqwest::header::CONTENT_TYPE, content_type)
                    .header(reqwest::header::CONTENT_LENGTH, total_bytes)
                    .body(open_body(file_path)?))
            })
            .await?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let text = response.text().await.unwrap_or_default();
            let detail: String = text.trim().chars().take(300).collect();
            return Err(DatalabError::ApiError {
                status,
                message: if detail.is_empty() {
                    "Failed to upload file to presigned URL".to_string()
                } else {
                    format!("Failed to upload file to presigned URL: {}", detail)
                },
            });
        }

        progress.upload(total_bytes, total_bytes);
        Ok(())
    }

    /// Stream a (presigned) URL to `output`. Returns the number of bytes written.
    /// A partially written file is removed on failure.
    pub async fn download_to_file(&self, url: &str, output: &Path) -> Result<u64> {
        let mut response = self
            .send(self.opts(true), None, || Ok(self.client.get(url)))
            .await?;

        if !response.status().is_success() {
            return Err(DatalabError::ApiError {
                status: response.status().as_u16(),
                message: "Failed to download file".to_string(),
            });
        }

        let result: Result<u64> = async {
            let mut file = tokio::fs::File::create(output).await?;
            let mut written = 0u64;
            while let Some(chunk) = response.chunk().await? {
                file.write_all(&chunk).await?;
                written += chunk.len() as u64;
            }
            file.flush().await?;
            Ok(written)
        }
        .await;

        if result.is_err() {
            let _ = tokio::fs::remove_file(output).await;
        }
        result
    }
}

fn file_size(path: &Path) -> Result<u64> {
    std::fs::metadata(path)
        .map(|m| m.len())
        .map_err(|_| DatalabError::FileNotFound(path.to_path_buf()))
}

fn open_body(path: &Path) -> Result<reqwest::Body> {
    let file =
        std::fs::File::open(path).map_err(|_| DatalabError::FileNotFound(path.to_path_buf()))?;
    Ok(reqwest::Body::from(tokio::fs::File::from_std(file)))
}

/// Build a multipart `file` part that streams from disk with a known length,
/// so large documents are not loaded into memory.
pub fn file_part(file_path: &Path) -> Result<Part> {
    let len = file_size(file_path)?;
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let mime_type = mime_guess::from_path(file_path)
        .first_or_octet_stream()
        .to_string();

    Part::stream_with_length(open_body(file_path)?, len)
        .file_name(file_name)
        .mime_str(&mime_type)
        .map_err(|e| DatalabError::InvalidInput(e.to_string()))
}

/// A multipart form whose `file` field streams `file_path` from disk.
pub fn file_form(file_path: &Path) -> Result<Form> {
    Ok(Form::new().part("file", file_part(file_path)?))
}

/// A multipart form for a local file or, for `http(s)://` inputs, `file_url`.
pub fn input_form(file_path: Option<&Path>, input: &str) -> Result<Form> {
    match file_path {
        Some(path) => file_form(path),
        None => Ok(Form::new().text("file_url", input.to_string())),
    }
}

/// Read a file into memory and build a multipart form from it.
///
/// Prefer [`file_form`], which streams from disk.
pub fn build_form_with_file(file_path: &PathBuf) -> Result<(Form, Vec<u8>)> {
    let file_content =
        std::fs::read(file_path).map_err(|_| DatalabError::FileNotFound(file_path.clone()))?;
    let form = Form::new().part("file", file_part(file_path)?);
    Ok((form, file_content))
}

pub fn add_form_field(form: Form, name: &str, value: &str) -> Form {
    form.text(name.to_string(), value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classify_poll_states() {
        assert_eq!(
            classify_poll(&json!({"status": "processing"})),
            PollState::Pending("processing".into())
        );
        assert_eq!(
            classify_poll(&json!({"status": "complete", "success": true})),
            PollState::Complete
        );
        assert_eq!(
            classify_poll(&json!({"status": "complete", "success": false, "error": "bad pdf"})),
            PollState::Failed("bad pdf".into())
        );
        assert_eq!(
            classify_poll(&json!({"status": "failed", "error": null})),
            PollState::Failed("Processing failed".into())
        );
        assert!(matches!(classify_poll(&json!({})), PollState::Failed(_)));
    }

    #[test]
    fn error_message_variants() {
        assert_eq!(
            error_message(&json!({"detail": "Not authenticated"})).unwrap(),
            "Not authenticated"
        );
        let msg =
            error_message(&json!({"detail": [{"loc": ["body", "file"], "msg": "field required"}]}))
                .unwrap();
        assert!(msg.contains("field required"));
        assert_eq!(
            error_message(&json!({"error": null, "message": "m"})).unwrap(),
            "m"
        );
        assert!(error_message(&json!({"foo": 1})).is_none());
    }

    #[test]
    fn backoff_is_bounded_and_grows() {
        let policy = RetryPolicy {
            max_retries: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(1000),
        };
        for attempt in 0..20 {
            let d = policy.backoff(attempt);
            assert!(d <= Duration::from_millis(1000), "attempt {attempt}: {d:?}");
        }
        let d0 = policy.backoff(0);
        assert!(d0 >= Duration::from_millis(50) && d0 <= Duration::from_millis(100));
        assert!(policy.backoff(10) >= Duration::from_millis(500));
    }

    #[test]
    fn poll_delay_caps() {
        let p = PollPolicy::default();
        let mut d = p.initial_delay;
        for _ in 0..20 {
            d = p.next_delay(d);
        }
        assert_eq!(d, p.max_delay);
    }

    #[test]
    fn missing_api_key_rejected() {
        assert!(matches!(
            DatalabClient::with_config("  ", DEFAULT_BASE_URL, None),
            Err(DatalabError::MissingApiKey)
        ));
    }

    #[test]
    fn resolves_relative_check_url() {
        let c = DatalabClient::with_config("k", "https://example.test/api/v1", None).unwrap();
        assert_eq!(
            c.resolve_url("/api/v1/convert/abc").unwrap(),
            "https://example.test/api/v1/convert/abc"
        );
        assert_eq!(
            c.resolve_url("https://other.test/x").unwrap(),
            "https://other.test/x"
        );
    }
}
