use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::middleware::security::{check_origin_headers, is_admin, AuthContext};
use crate::middleware::validate::{extract_json_object, validation_err, ParsedJsonBody};
use crate::routes::{attach_rl_headers, check_rate_limit, client_ip_key_from_req};
use crate::state::AppState;

pub fn write_access_router() -> Router<AppState> {
    Router::new()
        .route("/status", get(status))
        .route("/redeem", post(redeem))
        .route("/release", delete(release))
}

pub fn members_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_members))
        .route("/{code}/write", post(grant_write).delete(revoke_write))
}

async fn status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
) -> Json<Value> {
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let wa = state
        .write_access_service
        .status(auth.user_id.as_deref(), admin);
    Json(json!({
        "gated": state.write_access_service.gated(),
        "mode": state.write_access_service.mode_str(),
        "writeAccess": wa,
    }))
}

async fn redeem(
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
    let rl = match check_rate_limit(&state.limiters.redeem_passphrase, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/write-access/redeem",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    let Some(passphrase) = body.get("passphrase").and_then(Value::as_str) else {
        return Ok(attach_rl_headers(
            validation_err("passphrase", "Expected string").into_response(),
            rl,
        ));
    };
    let len = passphrase.encode_utf16().count();
    if !(1..=256).contains(&len) {
        return Ok(attach_rl_headers(
            validation_err("passphrase", "Length must be between 1 and 256").into_response(),
            rl,
        ));
    }

    let Some(uid) = auth.user_id else {
        return Ok(attach_rl_headers(
            AppError::unauthorized("Authentication required").into_response(),
            rl,
        ));
    };

    match state.write_access_service.redeem(Some(&uid), passphrase) {
        Ok((false, _)) => Ok(attach_rl_headers(
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Invalid passphrase", "code": "INVALID_PASSPHRASE" })),
            )
                .into_response(),
            rl,
        )),
        Ok((true, st)) => Ok(attach_rl_headers(
            Json(json!({ "ok": true, "writeAccess": st })).into_response(),
            rl,
        )),
        Err(err) => Ok(attach_rl_headers(err.into_response(), rl)),
    }
}

async fn release(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        "/api/write-access/release",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(resp);
    }

    let Some(uid) = auth.user_id else {
        return Err(AppError::unauthorized("Authentication required"));
    };
    state.write_access_service.revoke(&uid)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn list_members(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.members_admin, &ip_key) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    if !is_admin(&headers, state.config.admin_token.as_deref()) {
        return attach_rl_headers(
            AppError::forbidden("Admin token required").into_response(),
            rl,
        );
    }
    attach_rl_headers(
        Json(json!({ "members": state.write_access_service.list() })).into_response(),
        rl,
    )
}

async fn grant_write(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.members_admin, &ip_key) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        &format!("/api/members/{code}/write"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return attach_rl_headers(resp, rl);
    }

    if !is_admin(&headers, state.config.admin_token.as_deref()) {
        return attach_rl_headers(
            AppError::forbidden("Admin token required").into_response(),
            rl,
        );
    }
    if !state.db.user_exists(&code) {
        return attach_rl_headers(AppError::not_found("Unknown member").into_response(), rl);
    }
    match state
        .write_access_service
        .grant_trusted(&code, auth.user_id.as_deref())
    {
        Ok(grant) => attach_rl_headers(
            Json(json!({ "ok": true, "grant": grant })).into_response(),
            rl,
        ),
        Err(err) => attach_rl_headers(err.into_response(), rl),
    }
}

async fn revoke_write(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.members_admin, &ip_key) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        &format!("/api/members/{code}/write"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return attach_rl_headers(resp, rl);
    }

    if !is_admin(&headers, state.config.admin_token.as_deref()) {
        return attach_rl_headers(
            AppError::forbidden("Admin token required").into_response(),
            rl,
        );
    }
    match state.write_access_service.revoke(&code) {
        Ok(revoked) => attach_rl_headers(
            Json(json!({ "ok": true, "revoked": revoked })).into_response(),
            rl,
        ),
        Err(err) => attach_rl_headers(err.into_response(), rl),
    }
}
