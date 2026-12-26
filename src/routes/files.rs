use std::io::SeekFrom;
use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::stream;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::error::AppError;
use crate::middleware::security::{
    check_origin_headers, extract_pad_tokens, is_admin, AuthContext,
};
use crate::middleware::validate::{
    extract_json_object, is_safe_int, validation_err, ParsedJsonBody,
};
use crate::routes::{
    attach_rl_headers, check_rate_limit, client_ip_key_from_req, compute_weak_etag,
    format_http_date, if_none_match_matches, require_pad_unlock, require_write_access,
};
use crate::state::AppState;
use crate::utils::file::content_disposition;

const ALLOWED_DOWNLOAD_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
    "text/plain",
    "text/markdown",
    "text/csv",
    "application/pdf",
];

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", delete(clear_files))
        .route("/{id}", get(download_file).delete(delete_file))
}

enum ByteRange {
    Satisfied(u64, u64), // inclusive start, inclusive end
    Unsatisfiable,
}

fn parse_single_byte_range(raw: &str, total_len: u64) -> Option<ByteRange> {
    let spec = raw.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') || spec.is_empty() {
        return None;
    }
    if total_len == 0 {
        return Some(ByteRange::Unsatisfiable);
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        let suffix = end_s.parse::<u64>().ok()?;
        if suffix == 0 {
            return Some(ByteRange::Unsatisfiable);
        }
        let start = total_len.saturating_sub(suffix);
        return Some(ByteRange::Satisfied(start, total_len - 1));
    }
    let start = start_s.parse::<u64>().ok()?;
    if start >= total_len {
        return Some(ByteRange::Unsatisfiable);
    }
    if end_s.is_empty() {
        return Some(ByteRange::Satisfied(start, total_len - 1));
    }
    let end = end_s.parse::<u64>().ok()?;
    if end < start {
        return Some(ByteRange::Unsatisfiable);
    }
    Some(ByteRange::Satisfied(start, end.min(total_len - 1)))
}

async fn download_file(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
) -> Result<Response, AppError> {
    let tokens = extract_pad_tokens(&headers);
    let (file, filepath) =
        state
            .file_service
            .download_file(auth.user_id.as_deref(), &file_id, &tokens)?;

    // Open and stat BEFORE setting download headers so ENOENT returns clean 404 JSON.
    let mut f = match tokio::fs::File::open(&filepath).await {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok((
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "File not found on disk" })),
            )
                .into_response());
        }
        Err(_) => {
            return Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Download failed" })),
            )
                .into_response());
        }
    };
    let meta = f.metadata().await.ok();
    let total_len = meta.as_ref().map(|m| m.len());
    let mtime = meta.as_ref().and_then(|m| m.modified().ok());
    let etag = total_len.map(|l| compute_weak_etag(l, mtime));
    let last_modified = mtime.map(format_http_date);

    let base_mime = file
        .mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let safe_mime = if ALLOWED_DOWNLOAD_MIMES.contains(&base_mime.as_str()) {
        base_mime.as_str()
    } else {
        "application/octet-stream"
    };

    let apply_common_headers = |h: &mut HeaderMap| {
        h.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox"),
        );
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(hv) = HeaderValue::from_str(&content_disposition(
            "attachment",
            Some(&file.original_name),
        )) {
            h.insert(header::CONTENT_DISPOSITION, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(safe_mime) {
            h.insert(header::CONTENT_TYPE, hv);
        }
        if let Some(ref et) = etag {
            if let Ok(hv) = HeaderValue::from_str(et) {
                h.insert(header::ETAG, hv);
            }
        }
        if let Some(ref lm) = last_modified {
            if let Ok(hv) = HeaderValue::from_str(lm) {
                h.insert(header::LAST_MODIFIED, hv);
            }
        }
    };

    // Conditional caching (If-None-Match takes precedence over If-Modified-Since).
    if let Some(ref et) = etag {
        if if_none_match_matches(&headers, et) {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::NOT_MODIFIED;
            apply_common_headers(resp.headers_mut());
            return Ok(resp);
        }
    }
    if headers.get(header::IF_NONE_MATCH).is_none() {
        if let (Some(ims), Some(lm)) = (
            headers
                .get(header::IF_MODIFIED_SINCE)
                .and_then(|v| v.to_str().ok()),
            last_modified.as_deref(),
        ) {
            if ims.trim() == lm {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::NOT_MODIFIED;
                apply_common_headers(resp.headers_mut());
                return Ok(resp);
            }
        }
    }

    // Optional single byte Range request.
    let mut range_slice: Option<(u64, u64)> = None;
    if let (Some(range_hdr), Some(len)) = (
        headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
        total_len,
    ) {
        match parse_single_byte_range(range_hdr, len) {
            Some(ByteRange::Unsatisfiable) => {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                apply_common_headers(resp.headers_mut());
                if let Ok(hv) = HeaderValue::from_str(&format!("bytes */{len}")) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, hv);
                }
                return Ok(resp);
            }
            Some(ByteRange::Satisfied(start, end)) => {
                if f.seek(SeekFrom::Start(start)).await.is_err() {
                    return Ok((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "Download failed" })),
                    )
                        .into_response());
                }
                range_slice = Some((start, end));
            }
            None => {}
        }
    }

    let (status, send_len, remaining_opt) = match (range_slice, total_len) {
        (Some((start, end)), _) => {
            let count = end - start + 1;
            (StatusCode::PARTIAL_CONTENT, Some(count), Some(count))
        }
        (None, Some(len)) => (StatusCode::OK, Some(len), None),
        (None, None) => (StatusCode::OK, None, None),
    };

    let stream = stream::try_unfold((f, remaining_opt), |(mut fh, mut rem)| async move {
        if rem == Some(0) {
            return Ok::<_, std::io::Error>(None);
        }
        let max_read = match rem {
            Some(r) => (r.min(64 * 1024)) as usize,
            None => 64 * 1024,
        };
        let mut buf = vec![0u8; max_read];
        match fh.read(&mut buf).await {
            Ok(0) => Ok(None),
            Ok(n) => {
                buf.truncate(n);
                if let Some(ref mut r) = rem {
                    *r = r.saturating_sub(n as u64);
                }
                Ok(Some((Bytes::from(buf), (fh, rem))))
            }
            Err(e) => Err(e),
        }
    });

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    apply_common_headers(h);
    if let (Some((start, end)), Some(len)) = (range_slice, total_len) {
        if let Ok(hv) = HeaderValue::from_str(&format!("bytes {start}-{end}/{len}")) {
            h.insert(header::CONTENT_RANGE, hv);
        }
    }
    if let Some(len) = send_len {
        if let Ok(hv) = HeaderValue::from_str(&len.to_string()) {
            h.insert(header::CONTENT_LENGTH, hv);
        }
    }
    Ok(resp)
}

async fn delete_file(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        &format!("/api/files/{file_id}"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(resp);
    }

    require_write_access(&state, &auth, &headers)?;
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    if auth.user_id.is_none() && !admin {
        return Err(AppError::unauthorized("Authentication required"));
    }

    if let Some(file) = state.file_service.get_file_by_id(&file_id) {
        if let Some(pid) = file.pad_id {
            require_pad_unlock(&state, &auth, &headers, pid)?;
        }
    }

    let body = extract_json_object(parsed_body.as_ref().map(|e| &e.0))?;

    // Validate DeleteFileSchema
    let exclude_ws_id = match body.get("_wsId") {
        None => None,
        Some(Value::String(s)) if utf16_len(s) <= 128 => Some(s.as_str()),
        Some(Value::String(_)) => {
            return Err(validation_err("_wsId", "Maximum length is 128"));
        }
        Some(_) => {
            return Err(validation_err("_wsId", "Expected string"));
        }
    };

    let result = state
        .file_service
        .delete_file(auth.user_id.as_deref(), admin, &file_id, exclude_ws_id)
        .await?;
    Ok(Json(result).into_response())
}

async fn clear_files(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.clear_files, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        "/api/files",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    if let Err(err) = require_write_access(&state, &auth, &headers) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    // Validate ClearFilesSchema BEFORE clearPadUnlock so missing padId returns 400.
    let target_pad_id = match body.get("padId").and_then(is_safe_int) {
        Some(n) if n > 0 => n,
        Some(_) => {
            return Ok(attach_rl_headers(
                validation_err("padId", "Must be > 0").into_response(),
                rl,
            ));
        }
        None => {
            return Ok(attach_rl_headers(
                validation_err("padId", "Expected integer").into_response(),
                rl,
            ));
        }
    };
    let exclude_ws_id = match body.get("_wsId") {
        None => None,
        Some(Value::String(s)) if utf16_len(s) <= 128 => Some(s.as_str()),
        Some(Value::String(_)) => {
            return Ok(attach_rl_headers(
                validation_err("_wsId", "Maximum length is 128").into_response(),
                rl,
            ));
        }
        Some(_) => {
            return Ok(attach_rl_headers(
                validation_err("_wsId", "Expected string").into_response(),
                rl,
            ));
        }
    };

    if let Err(err) = require_pad_unlock(&state, &auth, &headers, target_pad_id) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let resp = match state
        .file_service
        .clear_files(auth.user_id.as_deref(), admin, target_pad_id, exclude_ws_id)
        .await
    {
        Ok(val) => Json(val).into_response(),
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}
