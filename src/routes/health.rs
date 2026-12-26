use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use qrcode::render::svg;
use qrcode::QrCode;
use serde_json::json;
use url::Url;

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/health/ready", get(health_ready))
        .route("/qrcode", get(qr_code))
}

/// Liveness probe — deliberately never touches SQLite.
async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "status": "ok",
        "uptime": state.uptime_secs(),
    }))
}

/// Readiness probe — verifies boot-time integrity verdict and live SQLite counts.
async fn health_ready(State(state): State<AppState>) -> Response {
    if !state.db.is_healthy() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "error",
                "error": "database integrity check failed",
            })),
        )
            .into_response();
    }

    match (state.db.count_pads(), state.db.count_files()) {
        (Ok(pads), Ok(files)) => Json(json!({
            "status": "ok",
            "uptime": state.uptime_secs(),
            "pads": pads,
            "files": files,
        }))
        .into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "error",
                "error": "database unavailable",
            })),
        )
            .into_response(),
    }
}

async fn qr_code(State(state): State<AppState>) -> Response {
    let port = state.current_port();
    let mut url = format!("http://{}:{port}", state.lan_ip);
    if let Some(ref raw) = state.config.raw_public_origin {
        if let Ok(parsed) = Url::parse(raw) {
            if parsed.scheme() == "http" || parsed.scheme() == "https" {
                let origin = parsed.origin().ascii_serialization();
                if origin != "null" {
                    url = origin;
                }
            }
        }
    }

    let svg_str = {
        let mut cache = state.qr_cache.lock();
        if let Some((ref cached_url, ref cached_svg)) = *cache {
            if cached_url == &url {
                cached_svg.clone()
            } else {
                let rendered = match render_qr_svg(&url) {
                    Ok(s) => s,
                    Err(err) => {
                        return crate::error::AppError::internal(format!(
                            "Failed to generate QR code: {err}"
                        ))
                        .into_response();
                    }
                };
                *cache = Some((url, rendered.clone()));
                rendered
            }
        } else {
            let rendered = match render_qr_svg(&url) {
                Ok(s) => s,
                Err(err) => {
                    return crate::error::AppError::internal(format!(
                        "Failed to generate QR code: {err}"
                    ))
                    .into_response();
                }
            };
            *cache = Some((url, rendered.clone()));
            rendered
        }
    };

    let mut resp = svg_str.into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml; charset=utf-8"),
    );
    resp
}

fn render_qr_svg(url: &str) -> Result<String, qrcode::types::QrError> {
    let code = QrCode::new(url.as_bytes())?;
    Ok(code
        .render::<svg::Color>()
        .min_dimensions(200, 200)
        .quiet_zone(true)
        .build())
}
