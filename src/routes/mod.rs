pub mod auth;
pub mod convert;
pub mod files;
pub mod health;
pub mod invitations;
pub mod pads;
pub mod trash;
pub mod write_access;

use std::net::SocketAddr;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, Extension, FromRequest, FromRequestParts, Multipart, Query,
    Request, State, WebSocketUpgrade,
};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use tower::ServiceExt;
use tower_http::services::ServeDir;

use crate::error::AppError;
use crate::middleware::security::{
    attach_rate_headers_full, check_origin_headers, extract_pad_tokens, is_admin,
    parse_cookies_from_headers, AuthContext, RateLimiter,
};
use crate::middleware::validate::{parse_json_body_bytes, ParsedJsonBody};
use crate::state::AppState;
use crate::utils::client_ip::{client_ip_key, resolve_client_ip};
use crate::ws::handle_ws_connection;

const DEFAULT_CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self'; img-src 'self' data: blob:; connect-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'self'; font-src 'self' https: data:; form-action 'self'; frame-ancestors 'self'; object-src 'none'; script-src-attr 'none'";
const MAX_EARLY_DRAIN_BYTES: usize = 256 * 1024;

pub(crate) type RateLimitInfo = (usize, usize, u64, u64);

pub(crate) fn client_ip_key_from_req(
    headers: &HeaderMap,
    socket_addr: Option<SocketAddr>,
    trust_proxy_hops: usize,
) -> String {
    let raw = resolve_client_ip(headers, socket_addr, trust_proxy_hops);
    client_ip_key(&raw)
}

pub(crate) fn check_rate_limit(
    limiter: &RateLimiter,
    key: &str,
) -> Result<RateLimitInfo, Response> {
    limiter
        .check(key)
        .map(|(limit, remaining, reset)| (limit, remaining, reset, limiter.window_secs()))
}

pub(crate) fn attach_rl_headers(mut resp: Response, rl: RateLimitInfo) -> Response {
    attach_rate_headers_full(resp.headers_mut(), rl.0, rl.1, rl.2, rl.3);
    resp
}

pub(crate) fn require_write_access(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    let admin = is_admin(headers, state.config.admin_token.as_deref());
    let status = state
        .write_access_service
        .status(auth.user_id.as_deref(), admin);
    if !status.allowed {
        return Err(AppError::WriteRequired {
            gated: state.write_access_service.gated(),
        });
    }
    state
        .write_access_service
        .renew_from_status(auth.user_id.as_deref(), &status);
    Ok(())
}

pub(crate) fn require_pad_unlock(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    pad_id: i64,
) -> Result<(), AppError> {
    if pad_id <= 0 {
        return Ok(());
    }
    let Some(pad) = state.pad_service.get_pad_meta_by_id(pad_id) else {
        return Ok(());
    };
    if pad.password.is_none() {
        return Ok(());
    }
    // Do not disclose lock status to users who cannot access this private pad.
    if !state
        .pad_service
        .can_access_pad(auth.user_id.as_deref(), &pad)
    {
        return Ok(());
    }
    let tokens = extract_pad_tokens(headers);
    if !tokens
        .iter()
        .any(|t| state.pad_service.is_valid_unlock_token(Some(t), pad.id))
    {
        return Err(AppError::PadLocked);
    }
    Ok(())
}

/// Format a `SystemTime` as an RFC 7231 IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`).
pub(crate) fn format_http_date(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }

    const DOW: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let dow = DOW[days.rem_euclid(7) as usize];
    let mon = MON[(m - 1) as usize];
    format!("{dow}, {d:02} {mon} {y:04} {hour:02}:{minute:02}:{second:02} GMT")
}

pub(crate) fn compute_weak_etag(len: u64, mtime: Option<SystemTime>) -> String {
    let mtime_ms = mtime
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("W/\"{len:x}-{mtime_ms:x}\"")
}

pub(crate) fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed == "*" {
        return true;
    }
    let bare_etag = etag.strip_prefix("W/").unwrap_or(etag);
    trimmed.split(',').any(|cand| {
        let c = cand.trim();
        c == etag || c.strip_prefix("W/").unwrap_or(c) == bare_etag
    })
}

async fn drain_body_tail(mut body: Body, max_bytes: usize) {
    let mut drained = 0usize;
    while drained < max_bytes {
        match body.frame().await {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    drained = drained.saturating_add(data.len());
                }
            }
            _ => break,
        }
    }
}

#[derive(Deserialize)]
struct WsQuery {
    pad: Option<String>,
}

pub fn build_router(state: AppState) -> Router {
    let api_inner = Router::new()
        .route("/state", get(get_state))
        .route("/search", get(search))
        .route("/upload", post(upload).layer(DefaultBodyLimit::disable()))
        .nest("/auth", auth::router())
        .nest("/pads", pads::router())
        .nest("/trash", trash::router())
        .nest("/files", files::router())
        .nest("/invitations", invitations::router())
        .nest("/convert", convert::router())
        .nest("/write-access", write_access::write_access_router())
        .nest("/members", write_access::members_router())
        .merge(health::router())
        .fallback(api_not_found)
        .with_state(state.clone());

    let api_router = api_inner
        .clone()
        .fallback(move |req: Request| {
            let inner = api_inner.clone();
            async move {
                let path = req.uri().path();
                if path.len() > 1 && path.ends_with('/') {
                    let trimmed = path.trim_end_matches('/');
                    let new_path = if trimmed.is_empty() { "/" } else { trimmed };
                    let pq = match req.uri().query() {
                        Some(q) => format!("{new_path}?{q}"),
                        None => new_path.to_string(),
                    };
                    if let Ok(new_uri) = pq.parse::<Uri>() {
                        let (mut parts, body) = req.into_parts();
                        parts.uri = new_uri;
                        let new_req = Request::from_parts(parts, body);
                        return inner
                            .oneshot(new_req)
                            .await
                            .unwrap_or_else(|_| api_not_found_sync());
                    }
                }
                api_not_found_sync()
            }
        })
        // Layers execute outer -> inner in reverse order of `.layer(...)` calls.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            db_integrity_gate,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            authenticate_middleware,
        ))
        .layer(middleware::from_fn(json_body_middleware))
        .layer(middleware::from_fn(api_method_compat_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            delete_rate_limit_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            general_rate_limit_middleware,
        ));

    let vendor_dir = state.config.public_dir.join("vendor");
    let vendor_service = Router::new()
        .fallback_service(ServeDir::new(vendor_dir))
        .layer(middleware::from_fn(vendor_cache_middleware));

    let public_dir = state.config.public_dir.clone();
    let static_router = Router::new()
        .fallback_service(ServeDir::new(&public_dir))
        .layer(middleware::from_fn(static_cache_middleware));

    let fallback_state = state.clone();
    Router::new()
        .route("/", get(root_or_ws))
        .nest("/vendor", vendor_service)
        .nest_service("/api", api_router)
        .fallback(move |req: Request| {
            let st = fallback_state.clone();
            let statics = static_router.clone();
            async move {
                if is_ws_upgrade_req(&req) {
                    return try_upgrade_ws(st, req).await;
                }
                statics
                    .oneshot(req)
                    .await
                    .unwrap_or_else(|_| (StatusCode::NOT_FOUND, "Not found").into_response())
            }
        })
        .layer(middleware::from_fn(html_cache_middleware))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            access_log_middleware,
        ))
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state)
}

fn is_ws_upgrade_req(req: &Request) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

async fn try_upgrade_ws(state: AppState, req: Request) -> Response {
    let (mut parts, _body) = req.into_parts();
    let headers = parts.headers.clone();
    let socket_addr = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| *a);
    let query_pad = Query::<WsQuery>::from_request_parts(&mut parts, &state)
        .await
        .ok()
        .and_then(|q| q.0.pad);
    let max_payload = state.config.json_body_limit;
    match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
        Ok(ws) => {
            let st = state.clone();
            ws.max_message_size(max_payload)
                .max_frame_size(max_payload)
                .on_upgrade(move |socket| async move {
                    handle_ws_connection(socket, st, headers, query_pad, socket_addr).await;
                })
                .into_response()
        }
        Err(err) => err.into_response(),
    }
}

async fn root_or_ws(State(state): State<AppState>, req: Request) -> Response {
    if is_ws_upgrade_req(&req) {
        return try_upgrade_ws(state, req).await;
    }

    let req_headers = req.headers().clone();
    let index_path = state.config.public_dir.join("index.html");
    match tokio::fs::read(&index_path).await {
        Ok(bytes) => {
            let meta = tokio::fs::metadata(&index_path).await.ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let etag = compute_weak_etag(bytes.len() as u64, mtime);
            let mut resp = if if_none_match_matches(&req_headers, &etag) {
                let mut r = Response::new(Body::empty());
                *r.status_mut() = StatusCode::NOT_MODIFIED;
                r
            } else {
                Response::new(Body::from(bytes))
            };
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store, no-cache, must-revalidate"),
            );
            if let Ok(hv) = HeaderValue::from_str(&etag) {
                h.insert(header::ETAG, hv);
            }
            if let Some(mt) = mtime {
                if let Ok(hv) = HeaderValue::from_str(&format_http_date(mt)) {
                    h.insert(header::LAST_MODIFIED, hv);
                }
            }
            resp
        }
        Err(_) => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

async fn get_state(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
) -> Response {
    let tokens = extract_pad_tokens(&headers);
    Json(
        state
            .pad_service
            .get_state(auth.user_id.as_deref(), &tokens),
    )
    .into_response()
}

async fn search(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let mut query_text = String::new();
    if let Some(raw_q) = uri.query() {
        let vals: Vec<String> = url::form_urlencoded::parse(raw_q.as_bytes())
            .filter(|(k, _)| k == "q")
            .map(|(_, v)| v.into_owned())
            .collect();
        if !vals.is_empty() {
            query_text = vals.join(",");
        }
    }
    let tokens = extract_pad_tokens(&headers);
    let results = state
        .pad_service
        .search(auth.user_id.as_deref(), &query_text, &tokens);
    Json(json!({ "results": results })).into_response()
}

async fn upload(State(state): State<AppState>, req: Request) -> Result<Response, AppError> {
    let auth = req
        .extensions()
        .get::<AuthContext>()
        .cloned()
        .unwrap_or(AuthContext { user_id: None });
    let socket_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| *a);
    let headers = req.headers().clone();

    let ip_key = client_ip_key_from_req(&headers, socket_addr, state.config.trust_proxy_hops);
    let rl = match check_rate_limit(&state.limiters.upload, &ip_key) {
        Ok(v) => v,
        Err(resp) => {
            drain_body_tail(req.into_body(), MAX_EARLY_DRAIN_BYTES).await;
            return Ok(resp);
        }
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/upload",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        drain_body_tail(req.into_body(), MAX_EARLY_DRAIN_BYTES).await;
        return Ok(attach_rl_headers(resp, rl));
    }

    if let Err(err) = require_write_access(&state, &auth, &headers) {
        drain_body_tail(req.into_body(), MAX_EARLY_DRAIN_BYTES).await;
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        drain_body_tail(req.into_body(), MAX_EARLY_DRAIN_BYTES).await;
        return Ok(attach_rl_headers(
            AppError::bad_request("multipart/form-data required").into_response(),
            rl,
        ));
    }

    let multipart = match Multipart::from_request(req, &state).await {
        Ok(m) => m,
        Err(_) => {
            return Ok(attach_rl_headers(
                AppError::bad_request("Invalid multipart form data").into_response(),
                rl,
            ));
        }
    };

    let tokens = extract_pad_tokens(&headers);
    let resp = match state
        .file_service
        .upload(auth.user_id.as_deref(), &tokens, &content_type, multipart)
        .await
    {
        Ok(info) => Json(info).into_response(),
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}

fn api_not_found_sync() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response()
}

async fn api_not_found() -> Response {
    api_not_found_sync()
}

async fn api_method_compat_middleware(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let resp = next.run(req).await;
    if resp.status() == StatusCode::METHOD_NOT_ALLOWED {
        if method == Method::OPTIONS {
            let allow_val = resp.headers().get(header::ALLOW).cloned();
            let allow_str = allow_val
                .as_ref()
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let mut out = (StatusCode::OK, allow_str).into_response();
            if let Some(av) = allow_val {
                out.headers_mut().insert(header::ALLOW, av);
            }
            for k in [
                "ratelimit-limit",
                "ratelimit-remaining",
                "ratelimit-reset",
                "ratelimit-policy",
            ] {
                if let Some(v) = resp.headers().get(k).cloned() {
                    out.headers_mut().insert(k, v);
                }
            }
            return out;
        }
        let mut out = api_not_found_sync();
        for k in [
            "ratelimit-limit",
            "ratelimit-remaining",
            "ratelimit-reset",
            "ratelimit-policy",
        ] {
            if let Some(v) = resp.headers().get(k).cloned() {
                out.headers_mut().insert(k, v);
            }
        }
        return out;
    }
    resp
}

async fn json_body_middleware(req: Request, next: Next) -> Response {
    match parse_json_body_bytes(req).await {
        Ok((mut parts, body, val)) => {
            parts.extensions.insert(ParsedJsonBody(val));
            next.run(Request::from_parts(parts, body)).await
        }
        Err(resp) => resp,
    }
}

async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.remove("x-powered-by");
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert("x-dns-prefetch-control", HeaderValue::from_static("off"));
    h.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    h.insert(
        "x-permitted-cross-domain-policies",
        HeaderValue::from_static("none"),
    );
    h.insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    h.insert("origin-agent-cluster", HeaderValue::from_static("?1"));
    h.insert("x-download-options", HeaderValue::from_static("noopen"));
    h.insert("x-xss-protection", HeaderValue::from_static("0"));
    // Preserve route-level CSP (e.g. `sandbox` on /api/files/{id}).
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DEFAULT_CSP),
        );
    }
    resp
}

async fn access_log_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let trimmed = path.trim_end_matches('/');
    if trimmed == "/api/health" || trimmed == "/api/health/ready" {
        return next.run(req).await;
    }
    let method = req.method().clone();
    let socket_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| *a);
    let ip = resolve_client_ip(req.headers(), socket_addr, state.config.trust_proxy_hops);
    let started = Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let duration_ms = (started.elapsed().as_secs_f64() * 10000.0).round() / 10.0;

    if status >= 500 {
        tracing::error!(method = %method, path = %path, status, durationMs = duration_ms, ip = %ip, "request failed");
    } else if status >= 400 {
        tracing::warn!(method = %method, path = %path, status, durationMs = duration_ms, ip = %ip, "request rejected");
    } else {
        tracing::info!(method = %method, path = %path, status, durationMs = duration_ms, ip = %ip, "request completed");
    }
    resp
}

async fn html_cache_middleware(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let no_store = path == "/" || path.ends_with(".html") || path == "/sw.js";
    let mut resp = next.run(req).await;
    if no_store && (resp.status().is_success() || resp.status() == StatusCode::NOT_MODIFIED) {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-cache, must-revalidate"),
        );
    }
    resp
}

async fn vendor_cache_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    if resp.status().is_success() && !resp.headers().contains_key(header::CACHE_CONTROL) {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=604800"),
        );
    }
    resp
}

async fn static_cache_middleware(req: Request, next: Next) -> Response {
    let req_headers = req.headers().clone();
    let mut resp = next.run(req).await;
    if resp.status().is_success() {
        let etag = resp
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|len| {
                let lm = resp
                    .headers()
                    .get(header::LAST_MODIFIED)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
                for b in lm.bytes() {
                    hash ^= b as u64;
                    hash = hash.wrapping_mul(0x100_0000_01b3);
                }
                len.parse::<u64>()
                    .ok()
                    .map(|l| format!("W/\"{l:x}-{hash:x}\""))
            });
        if !resp.headers().contains_key(header::CACHE_CONTROL) {
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=0"),
            );
        }
        if let Some(et) = etag {
            let matched = if_none_match_matches(&req_headers, &et);
            if let Ok(hv) = HeaderValue::from_str(&et) {
                resp.headers_mut().insert(header::ETAG, hv);
            }
            if matched {
                let mut not_mod = Response::new(Body::empty());
                *not_mod.status_mut() = StatusCode::NOT_MODIFIED;
                for k in [header::ETAG, header::LAST_MODIFIED, header::CACHE_CONTROL] {
                    if let Some(v) = resp.headers().get(&k).cloned() {
                        not_mod.headers_mut().insert(k, v);
                    }
                }
                return not_mod;
            }
        }
    }
    resp
}

async fn general_rate_limit_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let trimmed = path.trim_end_matches('/');
    if trimmed == "/health"
        || trimmed == "/health/ready"
        || trimmed == "/api/health"
        || trimmed == "/api/health/ready"
    {
        return next.run(req).await;
    }
    let socket_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| *a);
    let ip_key = client_ip_key_from_req(req.headers(), socket_addr, state.config.trust_proxy_hops);
    match check_rate_limit(&state.limiters.general, &ip_key) {
        Ok(rl) => {
            let mut resp = next.run(req).await;
            // Preserve tighter route-level ratelimit headers if already set.
            if !resp.headers().contains_key("ratelimit-limit") {
                resp = attach_rl_headers(resp, rl);
            }
            resp
        }
        Err(resp) => resp,
    }
}

async fn delete_rate_limit_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let is_target = req.method() == Method::DELETE
        && (path == "/pads"
            || path == "/trash"
            || path == "/api/pads"
            || path == "/api/trash"
            || path.starts_with("/pads/")
            || path.starts_with("/trash/")
            || path.starts_with("/api/pads/")
            || path.starts_with("/api/trash/"));
    if !is_target {
        return next.run(req).await;
    }
    let socket_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(a)| *a);
    let ip_key = client_ip_key_from_req(req.headers(), socket_addr, state.config.trust_proxy_hops);
    match check_rate_limit(&state.limiters.delete, &ip_key) {
        Ok(rl) => attach_rl_headers(next.run(req).await, rl),
        Err(resp) => resp,
    }
}

async fn authenticate_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let cookies = parse_cookies_from_headers(req.headers());
    let token = cookies
        .get("session_token")
        .filter(|s| !s.is_empty())
        .map(|s| s.as_str())
        .or_else(|| {
            req.headers()
                .get("x-session-token")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
        });
    let user_id = state
        .session
        .verify(token)
        .filter(|uid| state.db.user_exists(uid));
    req.extensions_mut().insert(AuthContext { user_id });
    next.run(req).await
}

async fn db_integrity_gate(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let method = req.method();
    if *method == Method::GET || *method == Method::HEAD || *method == Method::OPTIONS {
        return next.run(req).await;
    }
    if !state.db.is_healthy() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "Database integrity check failed: the instance is read-only until it is restored",
                "code": "DB_INTEGRITY",
            })),
        )
            .into_response();
    }
    next.run(req).await
}
