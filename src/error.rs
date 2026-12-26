use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Clone, Serialize)]
pub struct ValidationIssue {
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum AppError {
    Standard {
        status: StatusCode,
        message: String,
        code: String,
    },
    PadLocked,
    WriteRequired {
        gated: bool,
    },
    Validation {
        details: Vec<ValidationIssue>,
    },
    MessageOnly {
        status: StatusCode,
        message: String,
    },
}

impl AppError {
    pub fn new(status: StatusCode, message: impl Into<String>, code: impl Into<String>) -> Self {
        Self::Standard {
            status,
            message: message.into(),
            code: code.into(),
        }
    }

    pub fn message_only(status: StatusCode, message: impl Into<String>) -> Self {
        Self::MessageOnly {
            status,
            message: message.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, msg, "NOT_FOUND")
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, msg, "FORBIDDEN")
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg, "BAD_REQUEST")
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, msg, "UNAUTHORIZED")
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, msg, "CONFLICT")
    }

    pub fn gone(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, msg, "GONE")
    }

    pub fn service_unavailable(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, msg, "SERVICE_UNAVAILABLE")
    }

    pub fn request_timeout(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::GATEWAY_TIMEOUT, msg, "REQUEST_TIMEOUT")
    }

    pub fn storage_quota(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, msg, "STORAGE_QUOTA")
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, msg, "SYSTEM_ERROR")
    }

    pub fn status(&self) -> StatusCode {
        match self {
            AppError::Standard { status, .. } => *status,
            AppError::PadLocked => StatusCode::FORBIDDEN,
            AppError::WriteRequired { .. } => StatusCode::FORBIDDEN,
            AppError::Validation { .. } => StatusCode::BAD_REQUEST,
            AppError::MessageOnly { status, .. } => *status,
        }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppError::Standard { message, .. } => write!(f, "{message}"),
            AppError::PadLocked => write!(f, "Pad locked"),
            AppError::WriteRequired { .. } => write!(f, "Write access required"),
            AppError::Validation { .. } => write!(f, "Invalid input"),
            AppError::MessageOnly { message, .. } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for AppError {}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::Standard {
                status,
                message,
                code,
            } => {
                let public_message =
                    if status == StatusCode::INTERNAL_SERVER_ERROR && code == "SYSTEM_ERROR" {
                        tracing::error!(detail = %message, "Internal Server Error");
                        "Internal Server Error".to_string()
                    } else {
                        message
                    };
                (
                    status,
                    Json(json!({ "error": public_message, "code": code })),
                )
                    .into_response()
            }
            AppError::PadLocked => (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Pad locked", "hasPassword": true })),
            )
                .into_response(),
            AppError::WriteRequired { gated } => (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "Write access required",
                    "code": "WRITE_REQUIRED",
                    "gated": gated,
                })),
            )
                .into_response(),
            AppError::Validation { details } => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid input", "details": details })),
            )
                .into_response(),
            AppError::MessageOnly { status, message } => {
                (status, Json(json!({ "error": message }))).into_response()
            }
        }
    }
}
