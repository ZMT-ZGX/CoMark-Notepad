use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::middleware::security::{check_origin_headers, parse_cookies_from_headers, AuthContext};
use crate::middleware::validate::{
    extract_json_object, is_safe_int, validation_err, ParsedJsonBody,
};
use crate::routes::{attach_rl_headers, check_rate_limit, client_ip_key_from_req};
use crate::state::AppState;
use crate::types::User;
use crate::utils::crypto::{generate_user_code, sign_session_token};
use crate::utils::now_ms;

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/register", post(register))
        .route("/verify", post(verify))
        .route("/me", get(get_me).patch(update_me))
        .route("/logout", post(logout))
}

async fn register(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.register, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/auth/register",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    // Validate RegisterSchema
    let mut requested_days: Option<i64> = None;
    if let Some(val) = body.get("expiresInDays") {
        let Some(n) = is_safe_int(val) else {
            return Ok(attach_rl_headers(
                validation_err("expiresInDays", "Expected integer").into_response(),
                rl,
            ));
        };
        if n < 1 {
            return Ok(attach_rl_headers(
                validation_err("expiresInDays", "Must be >= 1").into_response(),
                rl,
            ));
        }
        requested_days = Some(n);
    }

    let mut display_name: Option<String> = None;
    if let Some(val) = body.get("displayName") {
        let Some(s) = val.as_str() else {
            return Ok(attach_rl_headers(
                validation_err("displayName", "Expected string").into_response(),
                rl,
            ));
        };
        let trimmed = s.trim();
        if utf16_len(trimmed) > 64 {
            return Ok(attach_rl_headers(
                validation_err("displayName", "Maximum length is 64").into_response(),
                rl,
            ));
        }
        if !trimmed.is_empty() {
            display_name = Some(trimmed.to_string());
        }
    }

    let mut code = String::new();
    for _ in 0..10 {
        let candidate = generate_user_code();
        if !state.db.user_exists(&candidate) {
            code = candidate;
            break;
        }
    }
    if code.is_empty() {
        return Ok(attach_rl_headers(
            AppError::message_only(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to generate unique user code",
            )
            .into_response(),
            rl,
        ));
    }

    let user = User {
        code: code.clone(),
        created_at: now_ms(),
        display_name,
    };
    if let Err(err) = state.db.create_user(&user) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let max_days = state.config.session_token_ttl_days;
    let expires_in_days = requested_days
        .map(|d| (d as u64).clamp(1, max_days))
        .unwrap_or(max_days);

    let token = sign_session_token(&state.config.session_secret, &code, expires_in_days);
    let cookie = format!(
        "session_token={token}; {}; Max-Age={}",
        state.config.cookie_flags,
        expires_in_days.saturating_mul(86400)
    );

    // Do not echo the raw token in the response body (HttpOnly cookie only).
    let mut resp = Json(json!({ "code": code, "expiresInDays": expires_in_days })).into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    Ok(attach_rl_headers(resp, rl))
}

async fn verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/auth/verify",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(resp);
    }

    let body = extract_json_object(parsed_body.as_ref().map(|e| &e.0))?;

    let Some(token) = body.get("token").and_then(Value::as_str) else {
        return Err(validation_err("token", "Expected string"));
    };
    let len = utf16_len(token);
    if len < 1 {
        return Err(validation_err("token", "Minimum length is 1"));
    }
    if len > 512 {
        return Err(validation_err("token", "Maximum length is 512"));
    }

    if let Some(uid) = state.session.verify(Some(token)) {
        if state.db.user_exists(&uid) {
            return Ok(Json(json!({ "valid": true, "code": uid })).into_response());
        }
    }
    Ok(Json(json!({ "valid": false })).into_response())
}

async fn get_me(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<Value>, AppError> {
    let Some(uid) = auth.user_id else {
        return Err(AppError::unauthorized("Not authenticated"));
    };
    let user = state.db.find_user_by_code(&uid);
    Ok(Json(json!({
        "code": uid,
        "displayName": user.and_then(|u| u.display_name),
    })))
}

async fn update_me(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::PATCH,
        "/api/auth/me",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(resp);
    }

    let body = extract_json_object(parsed_body.as_ref().map(|e| &e.0))?;

    let normalized: Option<String> = match body.get("displayName") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if utf16_len(trimmed) > 64 {
                return Err(validation_err("displayName", "Maximum length is 64"));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err(validation_err("displayName", "Expected string or null")),
    };

    let Some(uid) = auth.user_id else {
        return Err(AppError::unauthorized("Not authenticated"));
    };
    state
        .db
        .set_user_display_name(&uid, normalized.as_deref())?;
    Ok(Json(json!({
        "ok": true,
        "code": uid,
        "displayName": normalized,
    }))
    .into_response())
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/auth/logout",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return resp;
    }

    let cookies = parse_cookies_from_headers(&headers);
    let cookie_token = cookies.get("session_token").cloned();
    let header_token = headers
        .get("x-session-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let mut revoked: Vec<String> = Vec::new();
    if let Some(tok) = cookie_token {
        if let Some((_, expires_at)) = state.session.verify_with_expiry(&tok) {
            state.session.revoke_token(&tok, expires_at);
            revoked.push(tok);
        }
    }
    if let Some(tok) = header_token {
        if let Some((_, expires_at)) = state.session.verify_with_expiry(&tok) {
            state.session.revoke_token(&tok, expires_at);
            revoked.push(tok);
        }
    }

    if !revoked.is_empty() {
        for client in state.hub.all_clients() {
            if let Some(ref stok) = client.session_token {
                if revoked.iter().any(|r| r == stok) {
                    client.safe_close(4401, "Session revoked");
                }
            }
        }
    }

    let clear_cookie = format!("session_token=; {}; Max-Age=0", state.config.cookie_flags);
    let mut resp = Json(json!({ "ok": true })).into_response();
    if let Ok(hv) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}
