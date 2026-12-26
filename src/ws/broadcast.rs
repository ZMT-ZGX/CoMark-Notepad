use std::sync::Arc;

use crate::types::WsServerMessage;
use crate::ws::connections::{ClientHandle, WsHub};

#[derive(Clone)]
pub struct Broadcast {
    hub: WsHub,
}

impl Broadcast {
    pub fn new(hub: WsHub) -> Self {
        Self { hub }
    }

    pub fn encode(msg: &WsServerMessage) -> Arc<str> {
        let json = serde_json::to_string(msg).unwrap_or_else(|_| "{}".to_string());
        Arc::from(json)
    }

    pub fn to_pad<F>(
        &self,
        pad_id: i64,
        msg: &WsServerMessage,
        exclude_ws_id: Option<&str>,
        filter: Option<F>,
    ) where
        F: Fn(&ClientHandle) -> bool,
    {
        let clients = self.hub.get_pad_clients(pad_id);
        if clients.is_empty() {
            return;
        }
        let encoded = Self::encode(msg);
        for client in clients {
            if exclude_ws_id == Some(client.client_id.as_str()) {
                continue;
            }
            if let Some(ref f) = filter {
                if !f(&client) {
                    continue;
                }
            }
            if !client.send_text(encoded.clone()) && client.tx.is_closed() {
                self.hub.remove(pad_id, &client.client_id);
            }
        }
    }

    pub fn to_all<F>(&self, msg: &WsServerMessage, filter: F)
    where
        F: Fn(&ClientHandle) -> bool,
    {
        let clients = self.hub.all_clients();
        if clients.is_empty() {
            return;
        }
        let encoded = Self::encode(msg);
        for client in clients {
            if !filter(&client) {
                continue;
            }
            if !client.send_text(encoded.clone()) && client.tx.is_closed() {
                self.hub.remove(client.pad_id, &client.client_id);
            }
        }
    }
}
