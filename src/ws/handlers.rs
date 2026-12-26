use crate::services::pad_service::ApplyPatchResult;
use crate::state::AppState;
use crate::types::WsServerMessage;
use crate::utils::now_ms;
use crate::ws::broadcast::Broadcast;
use crate::ws::connections::ClientHandle;
use crate::ws::validate::WsClientMessage;

const PRESENCE_THROTTLE_MS: i64 = 400;

pub struct PatchWindowState {
    pub start_ms: i64,
    pub count: usize,
}

pub async fn handle_message(
    state: &AppState,
    client: &ClientHandle,
    msg: WsClientMessage,
    patch_window: &mut PatchWindowState,
) {
    match msg {
        WsClientMessage::Presence { name, active, line } => {
            handle_presence(state, client, name, active, line);
        }
        WsClientMessage::Patch {
            pad_id,
            data,
            seq,
            operation_id,
            base_version,
        } => {
            handle_patch(
                state,
                client,
                pad_id,
                data,
                seq,
                operation_id,
                base_version,
                patch_window,
            )
            .await;
        }
        WsClientMessage::Auth { .. } => {
            client.safe_close(4400, "Invalid message");
        }
    }
}

fn handle_presence(
    state: &AppState,
    client: &ClientHandle,
    name: Option<String>,
    active: Option<bool>,
    line: Option<i64>,
) {
    let now = now_ms();
    if now - client.last_presence() < PRESENCE_THROTTLE_MS {
        return;
    }
    client.set_last_presence(now);
    let out = WsServerMessage::Presence {
        pad_id: client.pad_id,
        ws_id: client.client_id.clone(),
        name,
        active,
        line,
        gone: None,
    };
    state.broadcast.to_pad(
        client.pad_id,
        &out,
        Some(&client.client_id),
        None::<fn(&_) -> bool>,
    );
}

#[allow(clippy::too_many_arguments)]
async fn handle_patch(
    state: &AppState,
    client: &ClientHandle,
    pad_id: i64,
    data: String,
    seq: Option<i64>,
    operation_id: Option<String>,
    base_version: Option<i64>,
    patch_window: &mut PatchWindowState,
) {
    if pad_id != client.pad_id {
        return;
    }
    if let Some(ref tok) = client.session_token {
        if state.session.verify(Some(tok)).is_none() {
            client.safe_close(4401, "Session expired");
            return;
        }
    }

    // Re-check write gate on every patch.
    if state.write_access_service.gated() {
        let status = state
            .write_access_service
            .status(client.user_id.as_deref(), false);
        if !status.allowed {
            let denied = WsServerMessage::WriteDenied {
                pad_id: client.pad_id,
                reason: "no_grant".to_string(),
            };
            client.send_and_close(Broadcast::encode(&denied), 4405, "Write access required");
            return;
        }
        state
            .write_access_service
            .renew_from_status(client.user_id.as_deref(), &status);
    }

    // Per-connection + per-actor patch rate limit.
    let now = now_ms();
    if now - patch_window.start_ms > state.config.ws_patch_window_ms {
        patch_window.start_ms = now;
        patch_window.count = 0;
    }
    patch_window.count += 1;
    let actor_key = match client.user_id.as_deref() {
        Some(uid) => format!("u:{uid}"),
        None => format!(
            "ip:{}",
            if client.ip_key.is_empty() {
                "unknown"
            } else {
                &client.ip_key
            }
        ),
    };
    if patch_window.count > state.config.max_ws_patches_per_window
        || !state.hub.check_actor_patch_limit(
            &actor_key,
            now,
            state.config.ws_patch_window_ms,
            state.config.max_ws_patches_per_window,
        )
    {
        tracing::warn!(
            pad_id = client.pad_id,
            client_id = %client.client_id,
            count = patch_window.count,
            "WS patch rate limit exceeded, closing connection"
        );
        client.safe_close(4001, "Patch rate limit exceeded");
        return;
    }

    let unlock = client.get_unlock_token();
    let res = state
        .pad_service
        .apply_patch(
            client.user_id.as_deref(),
            client.pad_id,
            &data,
            Some(&client.client_id),
            operation_id.as_deref(),
            base_version,
            unlock.as_deref(),
        )
        .await;

    match res {
        ApplyPatchResult::Denied => client.safe_close(4401, "Access denied"),
        ApplyPatchResult::NotFound => client.safe_close(4404, "Pad not found"),
        ApplyPatchResult::Locked => client.safe_close(4403, "Pad locked"),
        ApplyPatchResult::Ok { pad, rebased } => {
            let ack = WsServerMessage::PatchAck {
                text_version: pad.text_version,
                seq,
                rebased: if rebased { Some(true) } else { None },
                text: if rebased { Some(pad.text) } else { None },
            };
            client.send_text(Broadcast::encode(&ack));
        }
        ApplyPatchResult::Nack { reason, pad } => {
            let nack = WsServerMessage::PatchNack {
                pad_id: client.pad_id,
                reason: reason.to_string(),
                text: pad.text,
                text_version: pad.text_version,
            };
            client.send_text(Broadcast::encode(&nack));
        }
    }
}
