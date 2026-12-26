pub mod broadcast;
pub mod close;
pub mod connections;
pub mod handlers;
pub mod validate;

use std::net::SocketAddr;
use std::sync::atomic::AtomicI64;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use axum::http::HeaderMap;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::middleware::security::{is_allowed_origin, parse_cookies_from_headers};
use crate::state::AppState;
use crate::types::WsServerMessage;
use crate::utils::client_ip::{client_ip_key, resolve_client_ip};
use crate::utils::crypto::generate_id;
use crate::utils::now_ms;
use crate::ws::broadcast::Broadcast;
use crate::ws::close::truncate_close_reason;
use crate::ws::connections::{ClientHandle, WsCloseSignal};
use crate::ws::handlers::{handle_message, PatchWindowState};
use crate::ws::validate::{parse_ws_message, WsClientMessage};

const PRESENCE_RESET_COOLDOWN_MS: i64 = 2000;
const AUTH_TIMEOUT_MS: u64 = 1500;
const MAX_FRAMES_PER_WINDOW: usize = 360;
const FRAME_WINDOW_MS: i64 = 60_000;
const NON_PATCH_MAX_BYTES: usize = 4096;

async fn close_socket(socket: &mut WebSocket, code: u16, reason: &str) {
    let bounded = truncate_close_reason(reason);
    let frame = CloseFrame {
        code,
        reason: Utf8Bytes::from(bounded),
    };
    let _ = socket.send(Message::Close(Some(frame))).await;
    let _ = socket.close().await;
}

pub async fn handle_ws_connection(
    mut socket: WebSocket,
    state: AppState,
    headers: HeaderMap,
    query_pad: Option<String>,
    socket_addr: Option<SocketAddr>,
) {
    let raw_ip = resolve_client_ip(&headers, socket_addr, state.config.trust_proxy_hops);
    let ip_key = client_ip_key(&raw_ip);

    // ── Connection ceilings ──────────────────────────────────────────
    if let Some(reason) = state.hub.check_ceilings(
        &ip_key,
        state.config.max_ws_connections,
        state.config.max_ws_connections_per_ip,
    ) {
        close_socket(&mut socket, 1013, reason).await;
        return;
    }

    // ── Origin check ─────────────────────────────────────────────────
    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    let origin_ok = match origin {
        None => state.config.ws_allow_no_origin,
        Some(o) => is_allowed_origin(o, state.config.explicit_public_origin.as_deref()),
    };
    if !origin_ok {
        close_socket(&mut socket, 4400, "Invalid origin").await;
        return;
    }

    // ── Parse padId ──────────────────────────────────────────────────
    let pad_id: i64 = match query_pad.as_deref().and_then(|s| s.parse::<f64>().ok()) {
        Some(n) if n.is_finite() && n.fract() == 0.0 && n > 0.0 && n <= 9_007_199_254_740_991.0 => {
            n as i64
        }
        _ => {
            close_socket(&mut socket, 4400, "Invalid pad id").await;
            return;
        }
    };

    // ── Session ──────────────────────────────────────────────────────
    let cookies = parse_cookies_from_headers(&headers);
    let token = cookies.get("session_token").cloned();
    let verified_uid = state.session.verify(token.as_deref());
    let user_id = verified_uid.filter(|uid| state.db.user_exists(uid));
    let session_token = if user_id.is_some() { token } else { None };

    // ── Access control ───────────────────────────────────────────────
    let Some(target_pad) = state.db.find_pad_by_id(pad_id) else {
        close_socket(&mut socket, 4404, "Pad not found").await;
        return;
    };
    if let Some(ref owner) = target_pad.owner_user_id {
        let allowed = match user_id.as_deref() {
            Some(uid) if uid == owner => true,
            Some(uid) => state.db.has_access_grant(owner, uid),
            None => false,
        };
        if !allowed {
            close_socket(&mut socket, 4401, "Access denied").await;
            return;
        }
    }

    // ── Password-protected pad: reserve pending slot + auth handshake ─
    let mut reservation = match state.hub.try_reserve(
        &ip_key,
        state.config.max_ws_connections,
        state.config.max_ws_connections_per_ip,
    ) {
        Ok(g) => g,
        Err(reason) => {
            close_socket(&mut socket, 1013, reason).await;
            return;
        }
    };

    let unlock_token = if target_pad.password.is_some() {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(AUTH_TIMEOUT_MS);
        let raw_bytes = loop {
            match tokio::time::timeout_at(deadline, socket.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => break t.as_bytes().to_vec(),
                Ok(Some(Ok(Message::Binary(b)))) => break b.to_vec(),
                Ok(Some(Ok(Message::Ping(p)))) => {
                    if socket.send(Message::Pong(p)).await.is_err() {
                        return;
                    }
                    continue;
                }
                Ok(Some(Ok(Message::Pong(_)))) => continue,
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => return,
                Err(_) => {
                    close_socket(&mut socket, 4403, "Pad locked").await;
                    return;
                }
            }
        };
        if raw_bytes.len() > NON_PATCH_MAX_BYTES {
            tracing::warn!(pad_id, "WS frame rejected: oversized auth handshake");
            close_socket(&mut socket, 4400, "Invalid message").await;
            return;
        }
        let raw_obj: Value = match serde_json::from_slice(&raw_bytes) {
            Ok(v) => v,
            Err(_) => {
                tracing::warn!(pad_id, "WS frame rejected: auth handshake unparseable JSON");
                close_socket(&mut socket, 4400, "Invalid message").await;
                return;
            }
        };
        let parsed = match parse_ws_message(&raw_obj) {
            Ok(m) => m,
            Err(err) => {
                tracing::warn!(pad_id, detail = %err, "WS frame rejected");
                close_socket(&mut socket, 4400, "Invalid message").await;
                return;
            }
        };
        let pad_token = match parsed {
            WsClientMessage::Auth { pad_token } => pad_token,
            _ => {
                tracing::warn!(pad_id, "WS frame rejected: expected auth message");
                close_socket(&mut socket, 4400, "Expected auth message").await;
                return;
            }
        };
        if !state
            .pad_service
            .is_valid_unlock_token(Some(&pad_token), pad_id)
        {
            close_socket(&mut socket, 4403, "Pad locked").await;
            return;
        }
        // Re-verify session, pad existence & invite grant after async wait.
        if user_id.is_some() && state.session.verify(session_token.as_deref()).is_none() {
            close_socket(&mut socket, 4401, "Session expired").await;
            return;
        }
        let Some(latest_pad) = state.db.find_pad_by_id(pad_id) else {
            close_socket(&mut socket, 4404, "Pad not found").await;
            return;
        };
        if let Some(ref owner) = latest_pad.owner_user_id {
            let allowed = match user_id.as_deref() {
                Some(uid) if uid == owner => true,
                Some(uid) => state.db.has_access_grant(owner, uid),
                None => false,
            };
            if !allowed {
                close_socket(&mut socket, 4401, "Access denied").await;
                return;
            }
        }
        Some(pad_token)
    } else {
        None
    };

    // ── Finalize connection ──────────────────────────────────────────
    let client_id = generate_id();
    let (tx, mut rx) = mpsc::channel::<Arc<str>>(1024);
    let (close_tx, mut close_rx) = watch::channel::<Option<WsCloseSignal>>(None);
    let client = ClientHandle {
        client_id: client_id.clone(),
        pad_id,
        user_id: user_id.clone(),
        session_token: session_token.clone(),
        ip_key,
        unlock_token: Arc::new(Mutex::new(unlock_token)),
        last_presence_sent: Arc::new(AtomicI64::new(0)),
        tx,
        close_tx,
    };

    // Atomically transfer from pending reservation to live hub.
    state
        .hub
        .commit_reservation(client.clone(), &mut reservation);

    // Send hello + presence bootstrap + online count.
    let hello = WsServerMessage::Hello {
        ws_id: client_id.clone(),
        pad_id,
        user_id,
    };
    let (mut sender, mut receiver) = socket.split();
    if sender
        .send(Message::Text(Broadcast::encode(&hello).as_ref().into()))
        .await
        .is_err()
    {
        cleanup_client(&state, &client).await;
        return;
    }

    state
        .hub
        .maybe_reset_presence_throttle(pad_id, now_ms(), PRESENCE_RESET_COOLDOWN_MS);
    state.broadcast.to_pad(
        pad_id,
        &WsServerMessage::PresenceRequest { pad_id },
        None,
        None::<fn(&_) -> bool>,
    );
    state.broadcast.to_pad(
        pad_id,
        &WsServerMessage::OnlineCount {
            pad_id,
            count: state.hub.get_pad_count(pad_id),
        },
        None,
        None::<fn(&_) -> bool>,
    );

    let mut is_alive = true;
    let mut frame_window_start = now_ms();
    let mut frame_count = 0usize;
    let mut patch_window = PatchWindowState {
        start_ms: now_ms(),
        count: 0,
    };
    let mut heartbeat =
        tokio::time::interval(Duration::from_millis(state.config.heartbeat_interval_ms));
    // Skip the immediate first tick.
    heartbeat.tick().await;

    loop {
        tokio::select! {
            biased;
            res = close_rx.changed() => {
                if res.is_ok() {
                    let sig = close_rx.borrow().clone();
                    match sig {
                        Some(WsCloseSignal::Close {
                            code,
                            reason,
                            final_text,
                        }) => {
                            if let Some(text) = final_text {
                                let _ = sender.send(Message::Text(text.as_ref().into())).await;
                            }
                            send_close(&mut sender, code, &reason).await;
                        }
                        Some(WsCloseSignal::Terminate) | None => {}
                    }
                }
                break;
            }
            outbound = rx.recv() => {
                match outbound {
                    Some(text) => {
                        if sender.send(Message::Text(text.as_ref().into())).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = heartbeat.tick() => {
                if let Some(ref tok) = client.session_token {
                    if state.session.verify(Some(tok)).is_none() {
                        send_close(&mut sender, 4401, "Session expired").await;
                        break;
                    }
                }
                let Some(meta) = state.db.find_pad_meta_by_id(pad_id) else {
                    send_close(&mut sender, 4404, "Pad not found").await;
                    break;
                };
                if let Some(ref owner) = meta.owner_user_id {
                    let allowed = match client.user_id.as_deref() {
                        Some(uid) if uid == owner => true,
                        Some(uid) => state.db.has_access_grant(owner, uid),
                        None => false,
                    };
                    if !allowed {
                        send_close(&mut sender, 4401, "Access denied").await;
                        break;
                    }
                }
                if let Some(ref tok) = client.get_unlock_token() {
                    if !state.pad_service.is_valid_unlock_token(Some(tok), pad_id) {
                        send_close(&mut sender, 4403, "Pad locked").await;
                        break;
                    }
                }
                if !is_alive {
                    break;
                }
                is_alive = false;
                if sender.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            inbound = receiver.next() => {
                let Some(Ok(msg)) = inbound else {
                    break;
                };
                match msg {
                    Message::Pong(_) => {
                        is_alive = true;
                    }
                    Message::Ping(p) => {
                        is_alive = true;
                        if sender.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    Message::Text(t) => {
                        if !process_raw_frame(
                            &state,
                            &client,
                            t.as_bytes(),
                            &mut frame_window_start,
                            &mut frame_count,
                            &mut patch_window,
                        ).await {
                            let sig = close_rx.borrow().clone();
                            if let Some(WsCloseSignal::Close {
                                code,
                                reason,
                                final_text,
                            }) = sig
                            {
                                if let Some(text) = final_text {
                                    let _ = sender.send(Message::Text(text.as_ref().into())).await;
                                }
                                send_close(&mut sender, code, &reason).await;
                            }
                            break;
                        }
                    }
                    Message::Binary(b) => {
                        if !process_raw_frame(
                            &state,
                            &client,
                            &b,
                            &mut frame_window_start,
                            &mut frame_count,
                            &mut patch_window,
                        ).await {
                            let sig = close_rx.borrow().clone();
                            if let Some(WsCloseSignal::Close {
                                code,
                                reason,
                                final_text,
                            }) = sig
                            {
                                if let Some(text) = final_text {
                                    let _ = sender.send(Message::Text(text.as_ref().into())).await;
                                }
                                send_close(&mut sender, code, &reason).await;
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    cleanup_client(&state, &client).await;
}

async fn send_close<S>(sender: &mut S, code: u16, reason: &str)
where
    S: futures_util::Sink<Message> + Unpin,
{
    let frame = CloseFrame {
        code,
        reason: Utf8Bytes::from(truncate_close_reason(reason)),
    };
    let _ = sender.send(Message::Close(Some(frame))).await;
    let _ = sender.close().await;
}

async fn process_raw_frame(
    state: &AppState,
    client: &ClientHandle,
    raw: &[u8],
    frame_window_start: &mut i64,
    frame_count: &mut usize,
    patch_window: &mut PatchWindowState,
) -> bool {
    let now = now_ms();
    if now - *frame_window_start > FRAME_WINDOW_MS {
        *frame_window_start = now;
        *frame_count = 0;
    }
    *frame_count += 1;
    if *frame_count > MAX_FRAMES_PER_WINDOW {
        client.safe_close(4001, "Rate limit exceeded");
        return false;
    }

    let raw_obj: Value = match serde_json::from_slice(raw) {
        Ok(v) => v,
        Err(_) => {
            tracing::warn!(pad_id = client.pad_id, client_id = %client.client_id, "WS frame rejected: unparseable JSON");
            client.safe_close(4400, "Invalid message");
            return false;
        }
    };

    if raw.len() > NON_PATCH_MAX_BYTES
        && raw_obj.get("type").and_then(Value::as_str) != Some("patch")
    {
        tracing::warn!(pad_id = client.pad_id, client_id = %client.client_id, "WS frame rejected: oversized control frame");
        client.safe_close(4400, "Invalid message");
        return false;
    }

    let parsed = match parse_ws_message(&raw_obj) {
        Ok(m) => m,
        Err(err) => {
            tracing::warn!(
                pad_id = client.pad_id,
                client_id = %client.client_id,
                detail = %err.chars().take(200).collect::<String>(),
                "WS frame rejected"
            );
            client.safe_close(4400, "Invalid message");
            return false;
        }
    };

    if matches!(parsed, WsClientMessage::Auth { .. }) {
        tracing::warn!(pad_id = client.pad_id, client_id = %client.client_id, "WS frame rejected: unexpected auth frame");
        client.safe_close(4400, "Invalid message");
        return false;
    }

    if matches!(parsed, WsClientMessage::Patch { .. }) && !state.db.is_healthy() {
        tracing::warn!(
            pad_id = client.pad_id,
            client_id = %client.client_id,
            "Patch refused: database integrity check failed (instance is read-only)"
        );
        client.safe_close(1013, "Database integrity check failed");
        return false;
    }

    handle_message(state, client, parsed, patch_window).await;
    true
}

async fn cleanup_client(state: &AppState, client: &ClientHandle) {
    let remaining = state.hub.remove(client.pad_id, &client.client_id);
    state.broadcast.to_pad(
        client.pad_id,
        &WsServerMessage::OnlineCount {
            pad_id: client.pad_id,
            count: remaining,
        },
        None,
        None::<fn(&_) -> bool>,
    );
    state.broadcast.to_pad(
        client.pad_id,
        &WsServerMessage::Presence {
            pad_id: client.pad_id,
            ws_id: client.client_id.clone(),
            name: None,
            active: None,
            line: None,
            gone: Some(true),
        },
        None,
        None::<fn(&_) -> bool>,
    );
}
