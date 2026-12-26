use axum::body::Body;
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use http_body_util::BodyExt;
use serde_json::{json, Map, Value};

use crate::config::JSON_BODY_LIMIT;
use crate::error::{AppError, ValidationIssue};
use crate::utils::file::format_bytes;

/// Global parsed JSON body stored in request extensions by `json_body_middleware`.
/// Runs before route handlers (after general/delete rate limiters, before auth & db_integrity_gate)
/// to match Express `express.json({ limit: JSON_BODY_LIMIT })` semantics.
#[derive(Debug, Clone)]
pub struct ParsedJsonBody(pub Option<Value>);

pub fn is_json_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let media = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

/// Extract an object body from `ParsedJsonBody`, treating missing/non-JSON/`null` as `{}`.
pub fn extract_json_object(
    parsed: Option<&ParsedJsonBody>,
) -> Result<Map<String, Value>, AppError> {
    match parsed.and_then(|p| p.0.as_ref()) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err(AppError::Validation {
            details: vec![ValidationIssue {
                field: String::new(),
                message: "Expected object".to_string(),
            }],
        }),
    }
}

/// Custom JSON body extractor matching Express behavior:
/// - Empty bodies and JSON `null` deserialize to `{}` instead of failing with 400
/// - Bodies exceeding `JSON_BODY_LIMIT` return 413
/// - Invalid JSON returns 400 `{ "error": "Bad request" }`
pub struct OptionalJsonBody(pub Map<String, Value>);

impl<S> FromRequest<S> for OptionalJsonBody
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request<Body>, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(parsed) = req.extensions().get::<ParsedJsonBody>() {
            return extract_json_object(Some(parsed))
                .map(OptionalJsonBody)
                .map_err(IntoResponse::into_response);
        }
        let ct = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        if ct.is_some() && !is_json_content_type(ct) {
            return Ok(OptionalJsonBody(Map::new()));
        }
        let content_len = req
            .headers()
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());
        if let Some(len) = content_len {
            if len > JSON_BODY_LIMIT {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({
                        "error": format!("Request body too large (max {})", format_bytes(JSON_BODY_LIMIT as u64))
                    })),
                )
                    .into_response());
            }
        }

        let mut body = req.into_body();
        let mut collected = Vec::new();
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Bad request" })),
                )
                    .into_response()
            })?;
            if let Ok(data) = frame.into_data() {
                if collected.len().saturating_add(data.len()) > JSON_BODY_LIMIT {
                    return Err((
                        StatusCode::PAYLOAD_TOO_LARGE,
                        Json(json!({
                            "error": format!("Request body too large (max {})", format_bytes(JSON_BODY_LIMIT as u64))
                        })),
                    )
                        .into_response());
                }
                collected.extend_from_slice(&data);
            }
        }

        if collected.is_empty() || collected.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(OptionalJsonBody(Map::new()));
        }

        let parsed: Value = serde_json::from_slice(&collected).map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Bad request" })),
            )
                .into_response()
        })?;
        extract_json_object(Some(&ParsedJsonBody(Some(parsed))))
            .map(OptionalJsonBody)
            .map_err(IntoResponse::into_response)
    }
}

pub async fn parse_json_body_bytes(
    req: Request<Body>,
) -> Result<(axum::http::request::Parts, Body, Option<Value>), Response> {
    let (parts, mut body) = req.into_parts();
    let ct = parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    if !is_json_content_type(ct) {
        return Ok((parts, body, None));
    }
    let content_len = parts
        .headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok());
    if let Some(len) = content_len {
        if len > JSON_BODY_LIMIT {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({
                    "error": format!("Request body too large (max {})", format_bytes(JSON_BODY_LIMIT as u64))
                })),
            )
                .into_response());
        }
    }

    let mut collected = Vec::new();
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Bad request" })),
            )
                .into_response()
        })?;
        if let Ok(data) = frame.into_data() {
            if collected.len().saturating_add(data.len()) > JSON_BODY_LIMIT {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({
                        "error": format!("Request body too large (max {})", format_bytes(JSON_BODY_LIMIT as u64))
                    })),
                )
                    .into_response());
            }
            collected.extend_from_slice(&data);
        }
    }

    if collected.is_empty() || collected.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok((parts, Body::empty(), None));
    }

    let parsed: Value = serde_json::from_slice(&collected).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Bad request" })),
        )
            .into_response()
    })?;
    Ok((parts, Body::empty(), Some(parsed)))
}

pub fn parse_positive_int_id(raw: &str, label: &str) -> Result<i64, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::bad_request(format!("Invalid {label}")));
    }
    let id = trimmed
        .parse::<i64>()
        .map_err(|_| AppError::bad_request(format!("Invalid {label}")))?;
    if id <= 0 || id > 9_007_199_254_740_991 {
        return Err(AppError::bad_request(format!("Invalid {label}")));
    }
    Ok(id)
}

pub fn is_safe_int(v: &Value) -> Option<i64> {
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    if let Some(i) = v.as_i64() {
        if (-MAX_SAFE..=MAX_SAFE).contains(&i) {
            Some(i)
        } else {
            None
        }
    } else if let Some(u) = v.as_u64() {
        if u <= MAX_SAFE as u64 {
            Some(u as i64)
        } else {
            None
        }
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX_SAFE as f64 {
            Some(f as i64)
        } else {
            None
        }
    } else {
        None
    }
}

pub fn validation_err(field: &str, message: impl Into<String>) -> AppError {
    AppError::Validation {
        details: vec![ValidationIssue {
            field: field.to_string(),
            message: message.into(),
        }],
    }
}
