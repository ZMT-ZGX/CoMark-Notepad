use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};

use crate::error::AppError;
use crate::middleware::security::{
    check_origin_headers, extract_pad_tokens, is_admin, AuthContext,
};
use crate::routes::{
    attach_rl_headers, check_rate_limit, client_ip_key_from_req, require_pad_unlock,
    require_write_access,
};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/capabilities", get(capabilities))
        .route("/{fileId}", post(convert_file))
}

async fn capabilities(State(state): State<AppState>) -> Response {
    Json(state.convert_service.get_capabilities()).into_response()
}

async fn convert_file(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(file_id): Path<String>,
) -> Result<Response, AppError> {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.convert, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        &format!("/api/convert/{file_id}"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    if let Err(err) = require_write_access(&state, &auth, &headers) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    if let Some(file) = state.convert_service.get_file_by_id(&file_id) {
        if let Some(pid) = file.pad_id {
            if let Err(err) = require_pad_unlock(&state, &auth, &headers, pid) {
                return Ok(attach_rl_headers(err.into_response(), rl));
            }
        }
    }

    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let tokens = extract_pad_tokens(&headers);
    match state
        .convert_service
        .convert(
            auth.user_id.as_deref(),
            admin,
            &file_id,
            &tokens,
            &state.pad_service,
        )
        .await
    {
        Ok(info) => Ok(attach_rl_headers(Json(info).into_response(), rl)),
        Err(err) => Ok(attach_rl_headers(err.into_response(), rl)),
    }
}
