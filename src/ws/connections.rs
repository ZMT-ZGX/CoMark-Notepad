use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::ws::close::truncate_close_reason;

const MAX_ACTOR_BUCKETS: usize = 10_000;

#[derive(Debug, Clone)]
pub enum WsCloseSignal {
    Close {
        code: u16,
        reason: String,
        final_text: Option<Arc<str>>,
    },
    Terminate,
}

#[derive(Clone)]
pub struct ClientHandle {
    pub client_id: String,
    pub pad_id: i64,
    pub user_id: Option<String>,
    pub session_token: Option<String>,
    pub ip_key: String,
    pub unlock_token: Arc<Mutex<Option<String>>>,
    pub last_presence_sent: Arc<AtomicI64>,
    pub tx: mpsc::Sender<Arc<str>>,
    pub close_tx: tokio::sync::watch::Sender<Option<WsCloseSignal>>,
}

impl ClientHandle {
    pub fn send_text(&self, payload: Arc<str>) -> bool {
        self.tx.try_send(payload).is_ok()
    }

    pub fn safe_close(&self, code: u16, reason: &str) {
        let bounded = truncate_close_reason(reason);
        self.close_tx.send_modify(|sig| {
            if sig.is_none() {
                *sig = Some(WsCloseSignal::Close {
                    code,
                    reason: bounded.clone(),
                    final_text: None,
                });
            }
        });
    }

    pub fn send_and_close(&self, payload: Arc<str>, code: u16, reason: &str) {
        let bounded = truncate_close_reason(reason);
        self.close_tx.send_modify(|sig| {
            if sig.is_none() {
                *sig = Some(WsCloseSignal::Close {
                    code,
                    reason: bounded.clone(),
                    final_text: Some(payload.clone()),
                });
            }
        });
    }

    pub fn terminate(&self) {
        self.close_tx.send_modify(|sig| {
            if sig.is_none() {
                *sig = Some(WsCloseSignal::Terminate);
            }
        });
    }

    pub fn get_unlock_token(&self) -> Option<String> {
        self.unlock_token.lock().clone()
    }

    pub fn set_unlock_token(&self, token: Option<String>) {
        *self.unlock_token.lock() = token;
    }

    pub fn last_presence(&self) -> i64 {
        self.last_presence_sent.load(Ordering::Relaxed)
    }

    pub fn set_last_presence(&self, ts: i64) {
        self.last_presence_sent.store(ts, Ordering::Relaxed);
    }
}

struct ActorBucket {
    window_start: i64,
    count: usize,
}

struct HubInner {
    pad_clients: HashMap<i64, HashMap<String, ClientHandle>>,
    per_ip: HashMap<String, usize>,
    pending_total: usize,
    pending_per_ip: HashMap<String, usize>,
    last_presence_reset_at: HashMap<i64, i64>,
    actor_patch_buckets: HashMap<String, ActorBucket>,
    actor_bucket_order: VecDeque<(String, i64)>,
}

#[derive(Clone)]
pub struct WsHub {
    inner: Arc<Mutex<HubInner>>,
}

impl WsHub {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                pad_clients: HashMap::new(),
                per_ip: HashMap::new(),
                pending_total: 0,
                pending_per_ip: HashMap::new(),
                last_presence_reset_at: HashMap::new(),
                actor_patch_buckets: HashMap::new(),
                actor_bucket_order: VecDeque::new(),
            })),
        }
    }

    pub fn try_reserve(
        &self,
        ip_key: &str,
        max_total: usize,
        max_per_ip: usize,
    ) -> Result<ReservationGuard, &'static str> {
        let mut inner = self.inner.lock();
        let total_live: usize = inner.pad_clients.values().map(|m| m.len()).sum();
        if total_live + inner.pending_total >= max_total {
            return Err("Server overloaded");
        }
        let ip_live = inner.per_ip.get(ip_key).copied().unwrap_or(0);
        let ip_pending = inner.pending_per_ip.get(ip_key).copied().unwrap_or(0);
        if ip_live + ip_pending >= max_per_ip {
            return Err("Connection limit reached for this IP");
        }
        inner.pending_total += 1;
        if !ip_key.is_empty() {
            *inner.pending_per_ip.entry(ip_key.to_string()).or_insert(0) += 1;
        }
        Ok(ReservationGuard {
            hub: self.clone(),
            ip_key: ip_key.to_string(),
            active: true,
        })
    }

    pub fn check_ceilings(
        &self,
        ip_key: &str,
        max_total: usize,
        max_per_ip: usize,
    ) -> Option<&'static str> {
        let inner = self.inner.lock();
        let total_live: usize = inner.pad_clients.values().map(|m| m.len()).sum();
        if total_live + inner.pending_total >= max_total {
            return Some("Server overloaded");
        }
        let ip_live = inner.per_ip.get(ip_key).copied().unwrap_or(0);
        let ip_pending = inner.pending_per_ip.get(ip_key).copied().unwrap_or(0);
        if ip_live + ip_pending >= max_per_ip {
            return Some("Connection limit reached for this IP");
        }
        None
    }

    fn release_reservation_locked(inner: &mut HubInner, ip_key: &str) {
        if inner.pending_total > 0 {
            inner.pending_total -= 1;
        }
        if !ip_key.is_empty() {
            if let Some(c) = inner.pending_per_ip.get_mut(ip_key) {
                if *c <= 1 {
                    inner.pending_per_ip.remove(ip_key);
                } else {
                    *c -= 1;
                }
            }
        }
    }

    fn release_reservation(&self, ip_key: &str) {
        let mut inner = self.inner.lock();
        Self::release_reservation_locked(&mut inner, ip_key);
    }

    /// Atomically move a reserved slot into the live pad registry under one lock.
    pub fn commit_reservation(&self, handle: ClientHandle, reservation: &mut ReservationGuard) {
        let mut inner = self.inner.lock();
        let pad_id = handle.pad_id;
        let ip = handle.ip_key.clone();
        let cid = handle.client_id.clone();
        let inserted = inner
            .pad_clients
            .entry(pad_id)
            .or_default()
            .insert(cid, handle)
            .is_none();
        if inserted && !ip.is_empty() {
            *inner.per_ip.entry(ip).or_insert(0) += 1;
        }
        if reservation.active {
            reservation.active = false;
            Self::release_reservation_locked(&mut inner, &reservation.ip_key);
        }
    }

    pub fn add(&self, handle: ClientHandle) {
        let mut inner = self.inner.lock();
        let pad_id = handle.pad_id;
        let ip = handle.ip_key.clone();
        let cid = handle.client_id.clone();
        let inserted = inner
            .pad_clients
            .entry(pad_id)
            .or_default()
            .insert(cid, handle)
            .is_none();
        if inserted && !ip.is_empty() {
            *inner.per_ip.entry(ip).or_insert(0) += 1;
        }
    }

    /// Remove a client; returns remaining count on that pad.
    pub fn remove(&self, pad_id: i64, client_id: &str) -> usize {
        let mut inner = self.inner.lock();
        let mut removed_ip: Option<String> = None;
        let remaining = if let Some(map) = inner.pad_clients.get_mut(&pad_id) {
            if let Some(h) = map.remove(client_id) {
                removed_ip = Some(h.ip_key);
            }
            let rem = map.len();
            if rem == 0 {
                inner.pad_clients.remove(&pad_id);
                inner.last_presence_reset_at.remove(&pad_id);
            }
            rem
        } else {
            0
        };
        if let Some(ip) = removed_ip {
            if !ip.is_empty() {
                if let Some(c) = inner.per_ip.get_mut(&ip) {
                    if *c <= 1 {
                        inner.per_ip.remove(&ip);
                    } else {
                        *c -= 1;
                    }
                }
            }
        }
        remaining
    }

    pub fn get_pad_count(&self, pad_id: i64) -> usize {
        let inner = self.inner.lock();
        inner.pad_clients.get(&pad_id).map_or(0, |m| m.len())
    }

    pub fn get_pad_clients(&self, pad_id: i64) -> Vec<ClientHandle> {
        let inner = self.inner.lock();
        inner
            .pad_clients
            .get(&pad_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn all_clients(&self) -> Vec<ClientHandle> {
        let inner = self.inner.lock();
        let mut out = Vec::new();
        for map in inner.pad_clients.values() {
            out.extend(map.values().cloned());
        }
        out
    }

    pub fn close_pad_clients(&self, pad_id: i64, code: u16, reason: &str) {
        for client in self.get_pad_clients(pad_id) {
            client.safe_close(code, reason);
        }
    }

    pub fn close_all(&self, code: u16, reason: &str) {
        for client in self.all_clients() {
            client.safe_close(code, reason);
        }
    }

    pub fn maybe_reset_presence_throttle(&self, pad_id: i64, now_ms: i64, cooldown_ms: i64) {
        let mut inner = self.inner.lock();
        let last = inner
            .last_presence_reset_at
            .get(&pad_id)
            .copied()
            .unwrap_or(0);
        if now_ms - last >= cooldown_ms {
            inner.last_presence_reset_at.insert(pad_id, now_ms);
            if let Some(map) = inner.pad_clients.get(&pad_id) {
                for client in map.values() {
                    client.set_last_presence(0);
                }
            }
        }
    }

    pub fn check_actor_patch_limit(
        &self,
        key: &str,
        now_ms: i64,
        window_ms: i64,
        max_patches: usize,
    ) -> bool {
        let mut inner = self.inner.lock();
        let expired = inner
            .actor_patch_buckets
            .get(key)
            .is_none_or(|b| now_ms - b.window_start > window_ms);
        if expired {
            inner.actor_patch_buckets.remove(key);
            while inner.actor_patch_buckets.len() >= MAX_ACTOR_BUCKETS {
                if let Some((oldest, ts)) = inner.actor_bucket_order.pop_front() {
                    if inner
                        .actor_patch_buckets
                        .get(&oldest)
                        .is_some_and(|b| b.window_start == ts)
                    {
                        inner.actor_patch_buckets.remove(&oldest);
                    }
                } else {
                    break;
                }
            }
            let k = key.to_string();
            inner.actor_bucket_order.push_back((k.clone(), now_ms));
            inner.actor_patch_buckets.insert(
                k,
                ActorBucket {
                    window_start: now_ms,
                    count: 1,
                },
            );
            if inner.actor_bucket_order.len() > MAX_ACTOR_BUCKETS * 2 {
                let live: HashMap<String, i64> = inner
                    .actor_patch_buckets
                    .iter()
                    .map(|(k, b)| (k.clone(), b.window_start))
                    .collect();
                inner
                    .actor_bucket_order
                    .retain(|(k, ts)| live.get(k) == Some(ts));
            }
            return 1 <= max_patches;
        }
        let bucket = inner.actor_patch_buckets.get_mut(key).unwrap();
        bucket.count += 1;
        bucket.count <= max_patches
    }
}

impl Default for WsHub {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ReservationGuard {
    hub: WsHub,
    ip_key: String,
    active: bool,
}

impl ReservationGuard {
    pub fn release(&mut self) {
        if self.active {
            self.active = false;
            self.hub.release_reservation(&self.ip_key);
        }
    }
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        self.release();
    }
}
