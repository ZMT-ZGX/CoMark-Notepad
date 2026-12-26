use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};

use crate::error::AppError;
use crate::middleware::security::{check_origin_headers, is_admin, AuthContext};
use crate::middleware::validate::parse_positive_int_id;
use crate::routes::{
    attach_rl_headers, check_rate_limit, client_ip_key_from_req, require_write_access,
};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_trash))
        .route("/{id}/restore", post(restore_trash_pad))
        .route("/{id}", delete(purge_trash_pad))
}

async fn list_trash(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
) -> Response {
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    Json(state.pad_service.list_trash(auth.user_id.as_deref(), admin)).into_response()
}

async fn restore_trash_pad(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.write, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        &format!("/api/trash/{raw_id}/restore"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    if let Err(err) = require_write_access(&state, &auth, &headers) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let pad_id = match parse_positive_int_id(&raw_id, "pad ID") {
        Ok(id) => id,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let result = state
        .pad_service
        .restore_trash_pad(auth.user_id.as_deref(), admin, pad_id)
        .await;
    match result {
        Ok(val) => Ok(attach_rl_headers(Json(val).into_response(), rl)),
        Err(err) => Ok(attach_rl_headers(err.into_response(), rl)),
    }
}

async fn purge_trash_pad(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        &format!("/api/trash/{raw_id}"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(resp);
    }

    require_write_access(&state, &auth, &headers)?;
    let pad_id = parse_positive_int_id(&raw_id, "pad ID")?;
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let result = state
        .pad_service
        .purge_trash_pad(auth.user_id.as_deref(), admin, pad_id)
        .await?;
    state.hub.close_pad_clients(pad_id, 4404, "Pad deleted");
    Ok(Json(result).into_response())
}
