use assemblrr_protocol::FieldValidationError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("validation failed: {0}")]
    Validation(String),

    #[error("field validation failed")]
    FieldValidation(Vec<FieldValidationError>),

    #[error("not configured: {0}")]
    NotConfigured(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("external service error ({service}): {message}")]
    Upstream { service: String, message: String },

    #[error("docker error: {0}")]
    Docker(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("config serialization error: {0}")]
    ConfigFormat(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
