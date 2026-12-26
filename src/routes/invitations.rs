use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use serde_json::Value;

use crate::error::AppError;
use crate::middleware::security::{check_origin_headers, AuthContext};
use crate::middleware::validate::{
    extract_json_object, is_safe_int, validation_err, ParsedJsonBody,
};
use crate::routes::{
    attach_rl_headers, check_rate_limit, client_ip_key_from_req, require_write_access,
};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", post(create_invitation).get(list_invitations))
        .route("/redeem", post(redeem_invitation))
        .route("/{token}", delete(delete_invitation))
}

async fn create_invitation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    let key = match auth.user_id.as_deref() {
        Some(uid) => uid.to_string(),
        None => client_ip_key_from_req(
            &headers,
            connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
            state.config.trust_proxy_hops,
        ),
    };
    let rl = match check_rate_limit(&state.limiters.create_invite, &key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/invitations",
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

    let max_uses: i64 = match body.get("maxUses") {
        None => 1,
        Some(val) => {
            let Some(n) = is_safe_int(val) else {
                return Ok(attach_rl_headers(
                    validation_err("maxUses", "Expected integer").into_response(),
                    rl,
                ));
            };
            if !(0..=10_000).contains(&n) {
                return Ok(attach_rl_headers(
                    validation_err("maxUses", "Must be between 0 and 10000").into_response(),
                    rl,
                ));
            }
            n
        }
    };

    let expires_in_hours: f64 = match body.get("expiresInHours") {
        None => 0.0,
        Some(val) => {
            let Some(n) = val.as_f64() else {
                return Ok(attach_rl_headers(
                    validation_err("expiresInHours", "Expected number").into_response(),
                    rl,
                ));
            };
            if !n.is_finite() || n <= 0.0 || n > 87_600.0 {
                return Ok(attach_rl_headers(
                    validation_err("expiresInHours", "Must be > 0 and <= 87600").into_response(),
                    rl,
                ));
            }
            n
        }
    };

    let Some(uid) = auth.user_id else {
        return Ok(attach_rl_headers(
            AppError::unauthorized("Authentication required").into_response(),
            rl,
        ));
    };

    match state
        .invite_service
        .create(&uid, max_uses, expires_in_hours)
    {
        Ok(val) => Ok(attach_rl_headers(Json(val).into_response(), rl)),
        Err(err) => Ok(attach_rl_headers(err.into_response(), rl)),
    }
}

/// Exempt from `writeGate` so users without a write grant can redeem invites.
async fn redeem_invitation(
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
    let rl = match check_rate_limit(&state.limiters.redeem_invite, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/invitations/redeem",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    let Some(token) = body.get("token").and_then(Value::as_str) else {
        return Ok(attach_rl_headers(
            validation_err("token", "Expected string").into_response(),
            rl,
        ));
    };
    let len = token.encode_utf16().count();
    if !(1..=512).contains(&len) {
        return Ok(attach_rl_headers(
            validation_err("token", "Length must be between 1 and 512").into_response(),
            rl,
        ));
    }

    let Some(uid) = auth.user_id else {
        return Ok(attach_rl_headers(
            AppError::unauthorized("Authentication required").into_response(),
            rl,
        ));
    };

    match state.invite_service.redeem(&uid, token) {
        Ok(val) => Ok(attach_rl_headers(Json(val).into_response(), rl)),
        Err(err) => Ok(attach_rl_headers(err.into_response(), rl)),
    }
}

async fn list_invitations(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<Value>, AppError> {
    let Some(uid) = auth.user_id else {
        return Err(AppError::unauthorized("Authentication required"));
    };
    Ok(Json(state.invite_service.list(&uid)))
}

/// Exempt from `writeGate` so users whose grant expired can still revoke invites.
async fn delete_invitation(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        &format!("/api/invitations/{token}"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(resp);
    }

    let Some(uid) = auth.user_id else {
        return Err(AppError::unauthorized("Authentication required"));
    };
    Ok(Json(state.invite_service.delete(&uid, &token)?).into_response())
}
