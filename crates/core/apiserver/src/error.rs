//! API errors and their JSON form.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mola_parts::resource_store::StoreError;
use mola_types::{FieldError, ValidationError};
use serde_json::json;

/// An error returned to the client as
/// `{"code": 409, "reason": "Conflict", "message": "...", "fields": [...]}`.
#[derive(Debug)]
pub(crate) struct ApiError {
    pub status: StatusCode,
    /// Stable machine-readable name, such as `AlreadyExists` or `Conflict`.
    pub reason: &'static str,
    pub message: String,
    /// The rejected fields, for `Invalid`.
    pub fields: Vec<FieldError>,
}

impl ApiError {
    pub fn new(status: StatusCode, reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            message: message.into(),
            fields: Vec::new(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "NotFound", message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "BadRequest", message)
    }

    pub fn invalid(message: impl Into<String>, fields: Vec<FieldError>) -> Self {
        Self {
            fields,
            ..Self::new(StatusCode::UNPROCESSABLE_ENTITY, "Invalid", message)
        }
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "a valid bearer token is required",
        )
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "Forbidden", message)
    }

    pub fn method_not_allowed(message: impl Into<String>) -> Self {
        Self::new(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", message)
    }

    /// The JSON body, also used inside a watch `ERROR` event.
    pub fn body(&self) -> serde_json::Value {
        let mut body = json!({
            "code": self.status.as_u16(),
            "reason": self.reason,
            "message": self.message,
        });
        if !self.fields.is_empty() {
            body["fields"] = self
                .fields
                .iter()
                .map(|f| json!({ "field": f.field, "message": f.message }))
                .collect();
        }
        body
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body())).into_response()
    }
}

impl From<ValidationError> for ApiError {
    fn from(e: ValidationError) -> Self {
        ApiError::invalid(e.to_string(), e.errors)
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        let message = e.to_string();
        match e {
            StoreError::AlreadyExists(_) => ApiError::new(StatusCode::CONFLICT, "AlreadyExists", message),
            StoreError::NotFound(_) => ApiError::not_found(message),
            StoreError::Conflict { .. } => ApiError::new(StatusCode::CONFLICT, "Conflict", message),
            StoreError::Expired { .. } => ApiError::new(StatusCode::GONE, "Expired", message),
            StoreError::Invalid(_) => ApiError::invalid(message, Vec::new()),
            StoreError::Unavailable(_) => {
                tracing::warn!(error = %message, "store unavailable");
                ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "Unavailable", message)
            }
        }
    }
}
