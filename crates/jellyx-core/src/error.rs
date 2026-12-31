use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Platform directory unavailable: {0}")]
    MissingDirectory(&'static str),

    #[error("Invalid preferences patch: {0}")]
    InvalidPreferences(String),
}
