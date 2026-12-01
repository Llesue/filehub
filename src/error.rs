use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("too large: {0}")]
    TooLarge(String),
    #[error("quota exceeded")]
    QuotaExceeded,
    #[error("file count limit exceeded")]
    EntryLimitExceeded,
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
    #[error("permission denied")]
    PermissionDenied,
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("confirmation required")]
    ConfirmRequired,
    #[error("precondition failed")]
    PreconditionFailed,
    #[error("the selected encoding cannot represent the content")]
    EncodingUnrepresentable,
    #[error("unsupported media: {0}")]
    UnsupportedMedia(String),
    #[error("remote token is no longer valid")]
    RemoteTokenInvalid,
    #[error("remote grant has been revoked")]
    RemoteGrantRevoked,
    #[error("remote server is unreachable")]
    RemoteOffline,
    #[error("remote server timed out")]
    RemoteTimeout,
    #[error("setup required")]
    SetupRequired,
    #[error("too many requests")]
    TooManyRequests,
    #[error("background queue is full")]
    QueueFull,
    #[error("operation cancelled")]
    Cancelled,
    #[error("not found")]
    NotFound,
    #[error("share has been stopped")]
    ShareRevoked,
    #[error("share has expired")]
    ShareExpired,
    #[error("federation token revoked")]
    TokenRevoked,
    #[error("federation token expired")]
    TokenExpired,
    #[error("federation grant revoked")]
    GrantRevoked,
    #[error("operation is not supported for remote directories")]
    RemoteUnsupported,
    #[error("the upstream grant does not allow chained sharing")]
    ChainSharingDisabled,
    #[error("chained sharing depth exceeded")]
    ChainDepthExceeded,
    #[error("chained sharing loop detected")]
    ChainLoop,
    #[error("hash mismatch: {0}")]
    HashMismatch(String),
    #[error("hash too large: {0}")]
    HashTooLarge(String),
    #[error("hash verification is too large for a synchronous request")]
    HashVerifyTooLarge,
    #[error("hash queue is full")]
    HashQueueFull,
    #[error("hash is not supported for this path")]
    HashUnsupported,
    #[error("password change required: {0}")]
    PasswordChangeRequired(String),
    #[error("weak password: {0}")]
    WeakPassword(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl AppError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    pub fn invalid_path(message: impl Into<String>) -> Self {
        Self::InvalidPath(message.into())
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::TooLarge(message.into())
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    pub fn internal(err: impl Into<anyhow::Error>) -> Self {
        Self::Internal(err.into())
    }

    /// Stable machine-readable code shared by HTTP errors and job failures.
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "BAD_REQUEST",
            Self::InvalidPath(_) => "INVALID_PATH",
            Self::TooLarge(_) => "TOO_LARGE",
            Self::QuotaExceeded => "QUOTA_EXCEEDED",
            Self::EntryLimitExceeded => "ENTRY_LIMIT_EXCEEDED",
            Self::Unauthorized => "UNAUTHORIZED",
            Self::Forbidden => "FORBIDDEN",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::Conflict(_) => "CONFLICT",
            Self::ConfirmRequired => "CONFIRM_REQUIRED",
            Self::PreconditionFailed => "PRECONDITION_FAILED",
            Self::EncodingUnrepresentable => "ENCODING_UNREPRESENTABLE",
            Self::UnsupportedMedia(_) => "UNSUPPORTED_MEDIA",
            Self::SetupRequired => "SETUP_REQUIRED",
            Self::TooManyRequests => "RATE_LIMITED",
            Self::QueueFull => "QUEUE_FULL",
            Self::Cancelled => "CANCELLED",
            Self::NotFound => "NOT_FOUND",
            Self::ShareRevoked => "SHARE_REVOKED",
            Self::ShareExpired => "SHARE_EXPIRED",
            Self::TokenRevoked => "TOKEN_REVOKED",
            Self::TokenExpired => "TOKEN_EXPIRED",
            Self::GrantRevoked => "GRANT_REVOKED",
            Self::RemoteUnsupported => "REMOTE_ROOT_UNSUPPORTED",
            Self::ChainSharingDisabled => "CHAIN_SHARING_DISABLED",
            Self::ChainDepthExceeded => "CHAIN_DEPTH_EXCEEDED",
            Self::ChainLoop => "CHAIN_LOOP",
            Self::HashMismatch(_) => "HASH_MISMATCH",
            Self::HashTooLarge(_) => "HASH_TOO_LARGE",
            Self::HashVerifyTooLarge => "HASH_VERIFY_TOO_LARGE",
            Self::HashQueueFull => "HASH_QUEUE_FULL",
            Self::HashUnsupported => "HASH_UNSUPPORTED",
            Self::PasswordChangeRequired(_) => "PASSWORD_CHANGE_REQUIRED",
            Self::WeakPassword(_) => "WEAK_PASSWORD",
            Self::RemoteTokenInvalid => "REMOTE_TOKEN_INVALID",
            Self::RemoteGrantRevoked => "REMOTE_GRANT_REVOKED",
            Self::RemoteOffline => "REMOTE_OFFLINE",
            Self::RemoteTimeout => "REMOTE_TIMEOUT",
            Self::Internal(_) => "INTERNAL_ERROR",
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message) = match &self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, "BAD_REQUEST", message.clone()),
            Self::InvalidPath(message) => {
                (StatusCode::BAD_REQUEST, "INVALID_PATH", message.clone())
            }
            Self::TooLarge(message) => {
                (StatusCode::PAYLOAD_TOO_LARGE, "TOO_LARGE", message.clone())
            }
            Self::QuotaExceeded => (
                StatusCode::INSUFFICIENT_STORAGE,
                "QUOTA_EXCEEDED",
                "User quota exceeded".to_owned(),
            ),
            Self::EntryLimitExceeded => (
                StatusCode::INSUFFICIENT_STORAGE,
                "ENTRY_LIMIT_EXCEEDED",
                "File count limit exceeded".to_owned(),
            ),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "Authentication required".to_owned(),
            ),
            Self::Forbidden => (StatusCode::FORBIDDEN, "FORBIDDEN", "Forbidden".to_owned()),
            Self::PermissionDenied => (
                StatusCode::FORBIDDEN,
                "PERMISSION_DENIED",
                "The server process does not have permission to access this path".to_owned(),
            ),
            Self::Conflict(message) => (StatusCode::CONFLICT, "CONFLICT", message.clone()),
            Self::ConfirmRequired => (
                StatusCode::CONFLICT,
                "CONFIRM_REQUIRED",
                "Confirmation is required".to_owned(),
            ),
            Self::PreconditionFailed => (
                StatusCode::PRECONDITION_FAILED,
                "PRECONDITION_FAILED",
                "The file has changed".to_owned(),
            ),
            Self::EncodingUnrepresentable => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "ENCODING_UNREPRESENTABLE",
                "The selected encoding cannot represent the content".to_owned(),
            ),
            Self::UnsupportedMedia(message) => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "UNSUPPORTED_MEDIA",
                message.clone(),
            ),
            Self::SetupRequired => (
                StatusCode::CONFLICT,
                "SETUP_REQUIRED",
                "Initial setup is required".to_owned(),
            ),
            Self::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "Too many attempts, try again later".to_owned(),
            ),
            Self::QueueFull => (
                StatusCode::SERVICE_UNAVAILABLE,
                "QUEUE_FULL",
                "Too many background jobs are pending; try again later".to_owned(),
            ),
            Self::Cancelled => (
                StatusCode::CONFLICT,
                "CANCELLED",
                "The operation was cancelled".to_owned(),
            ),
            Self::NotFound => (StatusCode::NOT_FOUND, "NOT_FOUND", "Not found".to_owned()),
            Self::ShareRevoked => (
                StatusCode::GONE,
                "SHARE_REVOKED",
                "Share has been stopped".to_owned(),
            ),
            Self::ShareExpired => (
                StatusCode::GONE,
                "SHARE_EXPIRED",
                "Share has expired".to_owned(),
            ),
            Self::TokenRevoked => (
                StatusCode::GONE,
                "TOKEN_REVOKED",
                "Token has been revoked".to_owned(),
            ),
            Self::TokenExpired => (
                StatusCode::GONE,
                "TOKEN_EXPIRED",
                "Token has expired".to_owned(),
            ),
            Self::GrantRevoked => (
                StatusCode::GONE,
                "GRANT_REVOKED",
                "Grant has been revoked".to_owned(),
            ),
            Self::RemoteUnsupported => (
                StatusCode::FORBIDDEN,
                "REMOTE_ROOT_UNSUPPORTED",
                "This operation is not supported for remote directories".to_owned(),
            ),
            Self::ChainSharingDisabled => (
                StatusCode::FORBIDDEN,
                "CHAIN_SHARING_DISABLED",
                "The upstream grant does not allow chained sharing".to_owned(),
            ),
            Self::ChainDepthExceeded => (
                StatusCode::BAD_REQUEST,
                "CHAIN_DEPTH_EXCEEDED",
                "Chained sharing depth exceeded".to_owned(),
            ),
            Self::ChainLoop => (
                StatusCode::BAD_REQUEST,
                "CHAIN_LOOP",
                "Chained sharing loop detected".to_owned(),
            ),
            Self::HashMismatch(message) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "HASH_MISMATCH",
                message.clone(),
            ),
            Self::HashTooLarge(message) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "HASH_TOO_LARGE",
                message.clone(),
            ),
            Self::HashVerifyTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "HASH_VERIFY_TOO_LARGE",
                "The file is too large for synchronous hash verification".to_owned(),
            ),
            Self::HashQueueFull => (
                StatusCode::SERVICE_UNAVAILABLE,
                "HASH_QUEUE_FULL",
                "Too many hash jobs are pending; try again later".to_owned(),
            ),
            Self::HashUnsupported => (
                StatusCode::NOT_IMPLEMENTED,
                "HASH_UNSUPPORTED",
                "Hashing is not supported for this path".to_owned(),
            ),
            Self::PasswordChangeRequired(message) => (
                StatusCode::FORBIDDEN,
                "PASSWORD_CHANGE_REQUIRED",
                message.clone(),
            ),
            Self::WeakPassword(message) => {
                (StatusCode::BAD_REQUEST, "WEAK_PASSWORD", message.clone())
            }
            Self::RemoteTokenInvalid => (
                StatusCode::FAILED_DEPENDENCY,
                "REMOTE_TOKEN_INVALID",
                "The remote token is no longer valid".to_owned(),
            ),
            Self::RemoteGrantRevoked => (
                StatusCode::FAILED_DEPENDENCY,
                "REMOTE_GRANT_REVOKED",
                "The remote grant has been revoked".to_owned(),
            ),
            Self::RemoteOffline => (
                StatusCode::SERVICE_UNAVAILABLE,
                "REMOTE_OFFLINE",
                "Remote server is unreachable".to_owned(),
            ),
            Self::RemoteTimeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "REMOTE_TIMEOUT",
                "Remote server timed out".to_owned(),
            ),
            Self::Internal(err) => {
                tracing::error!(error = %err, "internal server error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR",
                    "Internal server error".to_owned(),
                )
            }
        };

        (
            status,
            Json(json!({
                "error": {
                    "code": code,
                    "message": message,
                }
            })),
        )
            .into_response()
    }
}
