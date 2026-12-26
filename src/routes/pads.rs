use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::middleware::security::{
    check_origin_headers, extract_pad_tokens, is_admin, AuthContext,
};
use crate::middleware::validate::{
    extract_json_object, is_safe_int, parse_positive_int_id, validation_err, ParsedJsonBody,
};
use crate::routes::{
    attach_rl_headers, check_rate_limit, client_ip_key_from_req, require_pad_unlock,
    require_write_access,
};
use crate::services::pad_service::{UpdatePadMetaInput, UpdateTextResult};
use crate::state::AppState;

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", post(create_pad))
        .route(
            "/{id}",
            get(get_pad).patch(update_pad_meta).delete(delete_pad),
        )
        .route(
            "/{id}/text",
            axum::routing::put(update_pad_text).post(update_pad_text),
        )
        .route("/{id}/password", post(set_password))
        .route("/{id}/unlock", post(unlock_pad))
        .route("/{id}/revisions", get(list_revisions))
        .route("/{id}/revisions/{rid}", get(get_revision))
        .route("/{id}/revisions/{rid}/restore", post(restore_revision))
}

async fn get_pad(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let pad_id = parse_positive_int_id(&raw_id, "pad ID")?;
    require_pad_unlock(&state, &auth, &headers, pad_id)?;
    let pad = state.pad_service.get_pad(auth.user_id.as_deref(), pad_id)?;
    Ok(Json(json!({
        "id": pad.id,
        "text": pad.text,
        "textVersion": pad.text_version,
        "hasPassword": pad.password.is_some(),
    })))
}

async fn update_pad_text(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    parsed_body: Option<Extension<ParsedJsonBody>>,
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
        &Method::PUT,
        &format!("/api/pads/{raw_id}/text"),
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

    if let Err(err) = require_pad_unlock(&state, &auth, &headers, pad_id) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    // Validate UpdateTextSchema
    let Some(text) = body.get("text").and_then(Value::as_str) else {
        return Ok(attach_rl_headers(
            validation_err("text", "Expected string").into_response(),
            rl,
        ));
    };
    if utf16_len(text) > 100_000 {
        return Ok(attach_rl_headers(
            validation_err("text", "Maximum length is 100000").into_response(),
            rl,
        ));
    }
    let ws_id = match body.get("_wsId") {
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
    let base_version = match body.get("baseVersion") {
        None => None,
        Some(v) => match is_safe_int(v) {
            Some(n) if n >= 0 => Some(n),
            Some(_) => {
                return Ok(attach_rl_headers(
                    validation_err("baseVersion", "Must be >= 0").into_response(),
                    rl,
                ));
            }
            None => {
                return Ok(attach_rl_headers(
                    validation_err("baseVersion", "Expected integer").into_response(),
                    rl,
                ));
            }
        },
    };

    let resp = match state
        .pad_service
        .update_text(
            auth.user_id.as_deref(),
            pad_id,
            text,
            ws_id,
            base_version,
            false,
        )
        .await
    {
        Ok(UpdateTextResult::Conflict(pad)) => (
            StatusCode::CONFLICT,
            Json(json!({
                "conflict": true,
                "text": pad.text,
                "textVersion": pad.text_version,
            })),
        )
            .into_response(),
        Ok(UpdateTextResult::Updated(updated)) => {
            Json(json!({ "ok": true, "textVersion": updated.text_version })).into_response()
        }
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}

async fn create_pad(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Skip public_pad_create limiter for authenticated users.
    let rl = if auth.user_id.is_none() {
        let ip_key = client_ip_key_from_req(
            &headers,
            connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
            state.config.trust_proxy_hops,
        );
        match check_rate_limit(&state.limiters.public_pad_create, &ip_key) {
            Ok(v) => Some(v),
            Err(resp) => return Ok(resp),
        }
    } else {
        None
    };

    let wrap = |r: Response| match rl {
        Some(info) => attach_rl_headers(r, info),
        None => r,
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        "/api/pads",
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(wrap(resp));
    }

    if let Err(err) = require_write_access(&state, &auth, &headers) {
        return Ok(wrap(err.into_response()));
    }

    let resp = match state.pad_service.create_pad(auth.user_id.as_deref()) {
        Ok(pad) => Json(json!({
            "id": pad.id,
            "text": "",
            "textVersion": 0,
            "hasPassword": false,
            "ownerUserId": pad.owner_user_id,
        }))
        .into_response(),
        Err(err) => err.into_response(),
    };
    Ok(wrap(resp))
}

async fn update_pad_meta(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    parsed_body: Option<Extension<ParsedJsonBody>>,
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
        &Method::PATCH,
        &format!("/api/pads/{raw_id}"),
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

    if let Err(err) = require_pad_unlock(&state, &auth, &headers, pad_id) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    // Validate UpdatePadMetaSchema
    let mut input = UpdatePadMetaInput::default();
    if let Some(v) = body.get("title") {
        match v {
            Value::Null => input.title = Some(None),
            Value::String(s) if utf16_len(s) <= 512 => input.title = Some(Some(s.clone())),
            Value::String(_) => {
                return Ok(attach_rl_headers(
                    validation_err("title", "Maximum length is 512").into_response(),
                    rl,
                ));
            }
            _ => {
                return Ok(attach_rl_headers(
                    validation_err("title", "Expected string or null").into_response(),
                    rl,
                ));
            }
        }
    }
    if let Some(v) = body.get("folder") {
        match v {
            Value::Null => input.folder = Some(None),
            Value::String(s) if utf16_len(s) <= 256 => input.folder = Some(Some(s.clone())),
            Value::String(_) => {
                return Ok(attach_rl_headers(
                    validation_err("folder", "Maximum length is 256").into_response(),
                    rl,
                ));
            }
            _ => {
                return Ok(attach_rl_headers(
                    validation_err("folder", "Expected string or null").into_response(),
                    rl,
                ));
            }
        }
    }
    if let Some(v) = body.get("tags") {
        let Some(arr) = v.as_array() else {
            return Ok(attach_rl_headers(
                validation_err("tags", "Expected array of strings").into_response(),
                rl,
            ));
        };
        if arr.len() > 20 {
            return Ok(attach_rl_headers(
                validation_err("tags", "Maximum 20 items").into_response(),
                rl,
            ));
        }
        let mut tags = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Ok(attach_rl_headers(
                    validation_err("tags", "Expected array of strings").into_response(),
                    rl,
                ));
            };
            if utf16_len(s) > 128 {
                return Ok(attach_rl_headers(
                    validation_err("tags", "Item maximum length is 128").into_response(),
                    rl,
                ));
            }
            tags.push(s.to_string());
        }
        input.tags = Some(tags);
    }
    if let Some(v) = body.get("pinned") {
        let Some(b) = v.as_bool() else {
            return Ok(attach_rl_headers(
                validation_err("pinned", "Expected boolean").into_response(),
                rl,
            ));
        };
        input.pinned = Some(b);
    }

    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let resp = match state
        .pad_service
        .update_pad_meta(auth.user_id.as_deref(), admin, pad_id, input)
        .await
    {
        Ok(val) => Json(val).into_response(),
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}

async fn set_password(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.unlock, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        &format!("/api/pads/{raw_id}/password"),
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

    // Validate SetPasswordSchema
    let password: Option<String> = match body.get("password") {
        Some(Value::Null) => None,
        Some(Value::String(s)) if utf16_len(s) <= 1024 => Some(s.clone()),
        Some(Value::String(_)) => {
            return Ok(attach_rl_headers(
                validation_err("password", "Maximum length is 1024").into_response(),
                rl,
            ));
        }
        _ => {
            return Ok(attach_rl_headers(
                validation_err("password", "Expected string or null").into_response(),
                rl,
            ));
        }
    };
    let current_password: Option<String> = match body.get("currentPassword") {
        None => None,
        Some(Value::String(s)) if utf16_len(s) <= 1024 => Some(s.clone()),
        Some(Value::String(_)) => {
            return Ok(attach_rl_headers(
                validation_err("currentPassword", "Maximum length is 1024").into_response(),
                rl,
            ));
        }
        Some(_) => {
            return Ok(attach_rl_headers(
                validation_err("currentPassword", "Expected string").into_response(),
                rl,
            ));
        }
    };
    let ws_id: Option<String> = match body.get("_wsId") {
        None => None,
        Some(Value::String(s)) if utf16_len(s) <= 128 => Some(s.clone()),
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

    let pad_id = match parse_positive_int_id(&raw_id, "pad ID") {
        Ok(id) => id,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    let tokens = extract_pad_tokens(&headers);
    let unlock_token = tokens
        .iter()
        .find(|t| state.pad_service.is_valid_unlock_token(Some(t), pad_id))
        .cloned()
        .or_else(|| tokens.first().cloned());

    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let resp = match state
        .pad_service
        .set_password(
            auth.user_id.as_deref(),
            admin,
            pad_id,
            password,
            current_password,
            unlock_token,
            ws_id,
        )
        .await
    {
        Ok(val) => Json(val).into_response(),
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}

async fn delete_pad(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    if let Err(resp) = check_origin_headers(
        &Method::DELETE,
        &format!("/api/pads/{raw_id}"),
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
        .delete_pad(auth.user_id.as_deref(), admin, pad_id)
        .await?;
    state.hub.close_pad_clients(pad_id, 4404, "Pad deleted");
    Ok(Json(result).into_response())
}

async fn unlock_pad(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    parsed_body: Option<Extension<ParsedJsonBody>>,
) -> Result<Response, AppError> {
    let ip_key = client_ip_key_from_req(
        &headers,
        connect_info.as_ref().map(|Extension(ConnectInfo(a))| *a),
        state.config.trust_proxy_hops,
    );
    let rl = match check_rate_limit(&state.limiters.unlock, &ip_key) {
        Ok(v) => v,
        Err(resp) => return Ok(resp),
    };

    if let Err(resp) = check_origin_headers(
        &Method::POST,
        &format!("/api/pads/{raw_id}/unlock"),
        &headers,
        state.config.explicit_public_origin.as_deref(),
    ) {
        return Ok(attach_rl_headers(resp, rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    let Some(password) = body.get("password").and_then(Value::as_str) else {
        return Ok(attach_rl_headers(
            validation_err("password", "Expected string").into_response(),
            rl,
        ));
    };
    let len = utf16_len(password);
    if !(1..=1024).contains(&len) {
        return Ok(attach_rl_headers(
            validation_err("password", "Length must be between 1 and 1024").into_response(),
            rl,
        ));
    }

    let pad_id = match parse_positive_int_id(&raw_id, "pad ID") {
        Ok(id) => id,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    if let Err(err) = state.pad_service.get_pad(auth.user_id.as_deref(), pad_id) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }
    let resp = match state
        .pad_service
        .unlock_pad(auth.user_id.as_deref(), pad_id, password.to_string())
        .await
    {
        Ok(val) => Json(val).into_response(),
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}

async fn list_revisions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    let pad_id = parse_positive_int_id(&raw_id, "pad ID")?;
    require_pad_unlock(&state, &auth, &headers, pad_id)?;
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    Ok(Json(
        state
            .pad_service
            .list_revisions(auth.user_id.as_deref(), admin, pad_id)?,
    )
    .into_response())
}

async fn get_revision(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    Path((raw_id, raw_rid)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let pad_id = parse_positive_int_id(&raw_id, "pad ID")?;
    require_pad_unlock(&state, &auth, &headers, pad_id)?;
    let revision_id = parse_positive_int_id(&raw_rid, "revision ID")?;
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    Ok(Json(
        state
            .pad_service
            .get_revision(auth.user_id.as_deref(), admin, pad_id, revision_id)?,
    )
    .into_response())
}

async fn restore_revision(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path((raw_id, raw_rid)): Path<(String, String)>,
    parsed_body: Option<Extension<ParsedJsonBody>>,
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
        &format!("/api/pads/{raw_id}/revisions/{raw_rid}/restore"),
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

    if let Err(err) = require_pad_unlock(&state, &auth, &headers, pad_id) {
        return Ok(attach_rl_headers(err.into_response(), rl));
    }

    let body = match extract_json_object(parsed_body.as_ref().map(|e| &e.0)) {
        Ok(m) => m,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };

    // baseVersion is MANDATORY on rollback.
    let base_version = match body.get("baseVersion").and_then(is_safe_int) {
        Some(n) if n >= 0 => n,
        Some(_) => {
            return Ok(attach_rl_headers(
                validation_err("baseVersion", "Must be >= 0").into_response(),
                rl,
            ));
        }
        None => {
            return Ok(attach_rl_headers(
                validation_err("baseVersion", "Expected integer").into_response(),
                rl,
            ));
        }
    };
    let ws_id = match body.get("_wsId") {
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

    let revision_id = match parse_positive_int_id(&raw_rid, "revision ID") {
        Ok(id) => id,
        Err(err) => return Ok(attach_rl_headers(err.into_response(), rl)),
    };
    let admin = is_admin(&headers, state.config.admin_token.as_deref());
    let resp = match state
        .pad_service
        .restore_revision(
            auth.user_id.as_deref(),
            admin,
            pad_id,
            revision_id,
            base_version,
            ws_id,
        )
        .await
    {
        Ok(UpdateTextResult::Conflict(pad)) => (
            StatusCode::CONFLICT,
            Json(json!({
                "conflict": true,
                "error": "Version conflict",
                "text": pad.text,
                "textVersion": pad.text_version,
            })),
        )
            .into_response(),
        Ok(UpdateTextResult::Updated(updated)) => {
            Json(json!({ "ok": true, "textVersion": updated.text_version })).into_response()
        }
        Err(err) => err.into_response(),
    };
    Ok(attach_rl_headers(resp, rl))
}
