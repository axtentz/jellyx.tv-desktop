use thiserror::Error;

#[derive(Debug, Error)]
pub enum OsError {
    #[error("Core error: {0}")]
    Core(#[from] jellyx_core::CoreError),

    #[error("Invalid window embed configuration: {0}")]
    InvalidWindowEmbed(String),
}
