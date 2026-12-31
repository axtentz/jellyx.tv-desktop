use serde_json::{json, Value};
use thiserror::Error;

pub const DEFAULT_CONCURRENT_BLOCK_KEYWORDS: &[&str] = &[
    "playbackblockedexception",
    "pantalla",
    "simult",
    "concurrent",
    "screen",
    "limit",
    "límite",
    "dispositivo",
    "strike",
    "exceso",
    "sesión",
    "sesion",
    "bloque",
    "advertencia",
    "warning",
    "cuenta",
];

#[derive(Debug, Clone, Error)]
pub enum JellyfinError {
    #[error("Jellyfin HTTP {status} {status_text} ({url})")]
    Http {
        status: u16,
        status_text: String,
        url: String,
        body: String,
    },

    #[error("Network error: {0}")]
    Network(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Authentication error: {0}")]
    Auth(String),

    #[error("Concurrent stream limit blocked: {0}")]
    ConcurrentLimitBlocked(String),

    #[error("{0}")]
    Other(String),
}

impl JellyfinError {
    pub fn from_http_status(status: u16, status_text: String, url: String, body: String) -> Self {
        if status == 403 && is_concurrent_limit_body(&body) {
            let detail = if body.trim().is_empty() {
                format!("HTTP 403 {status_text} ({url})")
            } else {
                body
            };
            return Self::ConcurrentLimitBlocked(detail);
        }
        Self::Http {
            status,
            status_text,
            url,
            body,
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        match self {
            Self::Http { status, .. } => *status == 401,
            Self::Auth(_) => true,
            _ => false,
        }
    }

    pub fn is_concurrent_limit_blocked(&self) -> bool {
        matches!(self, Self::ConcurrentLimitBlocked(_))
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            Self::Auth(_) => Some(401),
            Self::ConcurrentLimitBlocked(_) => Some(403),
            _ => None,
        }
    }

    /// Serializes the error into the IPC contract expected by the frontend so it can
    /// reconstruct `JellyfinHttpError` or handle auth/concurrent limit blocks cleanly.
    pub fn to_ipc_payload(&self) -> Value {
        match self {
            Self::Http {
                status,
                status_text,
                url,
                body,
            } => json!({
                "kind": "Http",
                "status": status,
                "statusText": status_text,
                "url": url,
                "body": body,
                "message": self.to_string(),
            }),
            Self::Network(msg) => json!({
                "kind": "Network",
                "status": Value::Null,
                "statusText": "",
                "url": "",
                "body": "",
                "message": msg,
            }),
            Self::Serialization(msg) => json!({
                "kind": "Serialization",
                "status": Value::Null,
                "statusText": "",
                "url": "",
                "body": "",
                "message": msg,
            }),
            Self::Auth(msg) => json!({
                "kind": "Auth",
                "status": 401,
                "statusText": "Unauthorized",
                "url": "",
                "body": "",
                "message": msg,
            }),
            Self::ConcurrentLimitBlocked(msg) => json!({
                "kind": "ConcurrentLimitBlocked",
                "status": 403,
                "statusText": "Forbidden",
                "url": "",
                "body": msg,
                "message": msg,
            }),
            Self::Other(msg) => json!({
                "kind": "Other",
                "status": Value::Null,
                "statusText": "",
                "url": "",
                "body": "",
                "message": msg,
            }),
        }
    }
}

pub fn is_concurrent_limit_body(body: &str) -> bool {
    let lower = body.to_lowercase();
    DEFAULT_CONCURRENT_BLOCK_KEYWORDS
        .iter()
        .any(|kw| lower.contains(kw))
}

impl From<reqwest::Error> for JellyfinError {
    fn from(err: reqwest::Error) -> Self {
        Self::Network(err.to_string())
    }
}

impl From<serde_json::Error> for JellyfinError {
    fn from(err: serde_json::Error) -> Self {
        Self::Serialization(err.to_string())
    }
}

impl From<url::ParseError> for JellyfinError {
    fn from(err: url::ParseError) -> Self {
        Self::Other(format!("Invalid URL: {err}"))
    }
}
