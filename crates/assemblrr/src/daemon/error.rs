use assemblrr_core::CoreError;
use assemblrr_protocol::ApiErrorResponse;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

pub struct DaemonApiError(pub CoreError);

impl From<CoreError> for DaemonApiError {
    fn from(err: CoreError) -> Self {
        Self(err)
    }
}

impl IntoResponse for DaemonApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self.0 {
            CoreError::Validation(msg) => (
                StatusCode::BAD_REQUEST,
                ApiErrorResponse::new("validation_error", msg),
            ),
            CoreError::FieldValidation(fields) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorResponse::new("field_validation_error", "Validation failed")
                    .with_details(serde_json::to_value(fields).unwrap_or_default()),
            ),
            CoreError::NotConfigured(msg) => (
                StatusCode::PRECONDITION_REQUIRED,
                ApiErrorResponse::new("not_configured", msg),
            ),
            CoreError::Unauthorized(msg) => (
                StatusCode::UNAUTHORIZED,
                ApiErrorResponse::new("unauthorized", msg),
            ),
            CoreError::Forbidden(msg) => (
                StatusCode::FORBIDDEN,
                ApiErrorResponse::new("forbidden", msg),
            ),
            CoreError::NotFound(msg) => (
                StatusCode::NOT_FOUND,
                ApiErrorResponse::new("not_found", msg),
            ),
            CoreError::Conflict(msg) => (
                StatusCode::CONFLICT,
                ApiErrorResponse::new("conflict", msg),
            ),
            CoreError::Upstream { service, message } => (
                StatusCode::BAD_GATEWAY,
                ApiErrorResponse::new(format!("{service}_error"), message),
            ),
            CoreError::Docker(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ApiErrorResponse::new("docker_error", msg),
            ),
            CoreError::Io(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ApiErrorResponse::new("io_error", e.to_string()),
            ),
            CoreError::ConfigFormat(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ApiErrorResponse::new("config_error", msg),
            ),
        };
        (status, Json(body)).into_response()
    }
}
