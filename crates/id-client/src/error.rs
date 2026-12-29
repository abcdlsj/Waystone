use std::fmt;

use thiserror::Error;

/// Canonical conflict returned by `PUT /v1/apps/:app/config/:ns` on revision mismatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictError {
    pub latest_revision: Option<i64>,
    pub latest_ciphertext: Option<String>,
    pub latest_iv: Option<String>,
    pub latest_updated_at: Option<String>,
}

impl fmt::Display for ConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.latest_revision {
            Some(rev) => write!(f, "config revision conflict (latest revision: {rev})"),
            None => write!(f, "config revision conflict"),
        }
    }
}

impl std::error::Error for ConflictError {}

/// HTTP API error response from the ID server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub retry_after_seconds: Option<u64>,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.code.is_empty() {
            write!(f, "id server HTTP {}: {}", self.status, self.message)
        } else {
            write!(
                f,
                "id server HTTP {} ({}): {}",
                self.status, self.code, self.message
            )
        }
    }
}

impl std::error::Error for ApiError {}

/// Errors produced by `id-client`.
#[derive(Debug, Error)]
pub enum IdError {
    #[error("server URL is not configured")]
    ServerNotConfigured,

    #[error("invalid server URL: {0}")]
    InvalidServerUrl(String),

    #[error("invalid deep link: {0}")]
    InvalidDeepLink(String),

    #[error("not signed in")]
    NotSignedIn,

    #[error("vault is locked")]
    VaultLocked,

    #[error("vault is not initialized on server")]
    VaultNotInitialized,

    #[error("session expired; sign in again")]
    Unauthorized,

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("OAuth error: {0}")]
    OAuth(String),

    #[error("transport error: {0}")]
    Transport(String),

    #[error(transparent)]
    Api(#[from] ApiError),

    #[error(transparent)]
    Conflict(#[from] ConflictError),

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, IdError>;
