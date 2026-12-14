use serde::Serialize;
use std::path::PathBuf;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum DatalabError {
    #[error("API error ({status}): {message}")]
    ApiError { status: u16, message: String },

    #[error("Rate limited. Retry after {retry_after:?} seconds")]
    RateLimited { retry_after: Option<u64> },

    #[error("Request timed out after {seconds} seconds{}", fmt_request_id(.request_id))]
    Timeout {
        seconds: u64,
        /// Datalab request ID, when the job was submitted before the deadline.
        request_id: Option<String>,
    },

    #[error("Network error: {0}")]
    NetworkError(#[from] reqwest::Error),

    /// Local I/O failure (reading inputs, writing outputs or the cache).
    /// Keeps the historical `CACHE_ERROR` code for compatibility.
    #[error("I/O error: {0}")]
    CacheError(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    JsonError(#[from] serde_json::Error),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Missing API key. Set DATALAB_API_KEY environment variable")]
    MissingApiKey,

    #[error("File not found: {0}")]
    FileNotFound(PathBuf),

    #[error("Processing failed: {0}")]
    ProcessingFailed(String),

    #[error("Unexpected API response: {0}")]
    InvalidResponse(String),
}

fn fmt_request_id(request_id: &Option<String>) -> String {
    match request_id {
        Some(id) => format!(" (request_id: {})", id),
        None => String::new(),
    }
}

/// Process exit codes. These are part of the CLI contract; see
/// `documentation/docs/reference/exit-codes.md`.
pub mod exit_code {
    /// Success.
    pub const OK: u8 = 0;
    /// General or API error (including failed processing jobs).
    pub const GENERAL: u8 = 1;
    /// Usage error: bad arguments or invalid input values.
    pub const USAGE: u8 = 2;
    /// Authentication or configuration error (missing/invalid API key, HTTP 401/403).
    pub const AUTH: u8 = 3;
    /// Not found: local input file or remote resource (HTTP 404).
    pub const NOT_FOUND: u8 = 4;
    /// Rate limited (HTTP 429) after retries were exhausted.
    pub const RATE_LIMITED: u8 = 5;
    /// Network failure or timeout.
    pub const NETWORK: u8 = 6;
}

/// JSON error object written to stderr when stderr is not a terminal.
///
/// `error` and `code` are the original fields and stay stable; `message`,
/// `hint`, `status` and `exit_code` were added later.
#[derive(Serialize)]
pub struct ErrorResponse {
    pub error: String,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub exit_code: u8,
}

impl DatalabError {
    pub fn code(&self) -> &'static str {
        match self {
            DatalabError::ApiError { .. } => "API_ERROR",
            DatalabError::RateLimited { .. } => "RATE_LIMITED",
            DatalabError::Timeout { .. } => "TIMEOUT",
            DatalabError::NetworkError(_) => "NETWORK_ERROR",
            DatalabError::CacheError(_) => "CACHE_ERROR",
            DatalabError::JsonError(_) => "JSON_ERROR",
            DatalabError::InvalidInput(_) => "INVALID_INPUT",
            DatalabError::MissingApiKey => "MISSING_API_KEY",
            DatalabError::FileNotFound(_) => "FILE_NOT_FOUND",
            DatalabError::ProcessingFailed(_) => "PROCESSING_FAILED",
            DatalabError::InvalidResponse(_) => "INVALID_RESPONSE",
        }
    }

    /// Process exit code for this error (see [`exit_code`]).
    pub fn exit_code(&self) -> u8 {
        match self {
            DatalabError::MissingApiKey => exit_code::AUTH,
            DatalabError::ApiError { status, .. } => match status {
                401 | 403 => exit_code::AUTH,
                404 => exit_code::NOT_FOUND,
                429 => exit_code::RATE_LIMITED,
                408 => exit_code::NETWORK,
                _ => exit_code::GENERAL,
            },
            DatalabError::RateLimited { .. } => exit_code::RATE_LIMITED,
            DatalabError::Timeout { .. } | DatalabError::NetworkError(_) => exit_code::NETWORK,
            DatalabError::FileNotFound(_) => exit_code::NOT_FOUND,
            DatalabError::InvalidInput(_) => exit_code::USAGE,
            DatalabError::CacheError(_)
            | DatalabError::JsonError(_)
            | DatalabError::ProcessingFailed(_)
            | DatalabError::InvalidResponse(_) => exit_code::GENERAL,
        }
    }

    /// HTTP status associated with the error, if any.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            DatalabError::ApiError { status, .. } => Some(*status),
            DatalabError::RateLimited { .. } => Some(429),
            DatalabError::NetworkError(e) => e.status().map(|s| s.as_u16()),
            _ => None,
        }
    }

    pub fn to_json(&self) -> String {
        let message = self.to_string();
        let response = ErrorResponse {
            error: message.clone(),
            code: self.code().to_string(),
            message,
            hint: self.suggestion(),
            status: self.http_status(),
            exit_code: self.exit_code(),
        };
        serde_json::to_string(&response)
            .unwrap_or_else(|_| format!(r#"{{"error":"{}","code":"{}"}}"#, self, self.code()))
    }

    /// Returns an actionable suggestion for fixing the error
    pub fn suggestion(&self) -> Option<String> {
        match self {
            DatalabError::MissingApiKey => Some(
                "Set your API key:\n  export DATALAB_API_KEY=\"your-api-key\"".to_string()
            ),
            DatalabError::ApiError { status, .. } => match status {
                401 => Some(
                    "Your API key appears to be invalid. Check that DATALAB_API_KEY is set correctly.".to_string()
                ),
                404 => Some(
                    "The requested resource was not found. Check the ID and that DATALAB_BASE_URL is correct.".to_string()
                ),
                403 => Some(
                    "Access forbidden. Your API key may not have permission for this operation.".to_string()
                ),
                413 => Some(
                    "File too large. Maximum file size is 200MB.".to_string()
                ),
                429 => Some(
                    "Rate limit exceeded. Wait a moment before retrying.".to_string()
                ),
                500..=599 => Some(
                    "The API server encountered an error (the CLI already retried where safe). Try again later.".to_string()
                ),
                _ => None,
            },
            DatalabError::RateLimited { retry_after } => {
                if let Some(secs) = retry_after {
                    Some(format!(
                        "You've exceeded the rate limit. Wait {} seconds before retrying.",
                        secs
                    ))
                } else {
                    Some(
                        "You've exceeded the rate limit. Wait a moment before retrying.".to_string()
                    )
                }
            }
            DatalabError::Timeout { seconds, .. } => Some(format!(
                "The request timed out after {} seconds. Try:\n  \
                 - Using --timeout with a higher value\n  \
                 - Processing fewer pages with --max-pages\n  \
                 - Checking your network connection",
                seconds
            )),
            DatalabError::NetworkError(_) => Some(
                "Could not reach the API. Check your internet connection (and DATALAB_BASE_URL if set).".to_string()
            ),
            DatalabError::FileNotFound(path) => Some(format!(
                "The file '{}' does not exist or is not readable.\n  \
                 Check that the path is correct and you have read permissions.",
                path.display()
            )),
            DatalabError::InvalidInput(msg) => {
                if msg.contains("schema") || msg.contains("JSON") {
                    Some(
                        "Ensure your JSON is valid. You can validate it with: jq . your-file.json".to_string()
                    )
                } else {
                    None
                }
            }
            DatalabError::ProcessingFailed(msg) => {
                if msg.contains("unsupported") {
                    Some(
                        "This file format may not be supported. Supported formats: PDF, PNG, JPG, DOCX.".to_string()
                    )
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Returns a help URL for more information about the error
    pub fn help_url(&self) -> Option<&'static str> {
        match self {
            DatalabError::MissingApiKey => Some("https://www.datalab.to/app/keys"),
            DatalabError::ApiError { status, .. } if *status == 429 => {
                Some("https://documentation.datalab.to/docs/common/limits")
            }
            DatalabError::RateLimited { .. } => {
                Some("https://documentation.datalab.to/docs/common/limits")
            }
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, DatalabError>;
