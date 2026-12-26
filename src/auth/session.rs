use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::db::SqliteDb;
use crate::utils::crypto::verify_session_token_with_expiry;
use crate::utils::now_sec_f64;

const VERIFIED_CACHE_MAX: usize = 2000;

struct SessionInner {
    revoked: HashMap<String, i64>,
    verified_cache: HashMap<String, (String, i64, u64)>,
    verified_order: VecDeque<(String, u64)>,
    next_seq: u64,
}

#[derive(Clone)]
pub struct SessionManager {
    secret: String,
    db: SqliteDb,
    inner: Arc<Mutex<SessionInner>>,
}

impl SessionManager {
    pub fn new(secret: String, db: SqliteDb) -> Self {
        Self {
            secret,
            db,
            inner: Arc::new(Mutex::new(SessionInner {
                revoked: HashMap::new(),
                verified_cache: HashMap::new(),
                verified_order: VecDeque::new(),
                next_seq: 0,
            })),
        }
    }

    pub fn restore_from_store(&self) {
        let rows = self.db.load_active_revoked_tokens();
        let count = rows.len();
        let mut inner = self.inner.lock();
        for (token, exp) in rows {
            inner.revoked.insert(token, exp);
        }
        tracing::info!("Restored {count} revoked tokens from SQLite");
    }

    pub fn revoke_token(&self, token: &str, expires_at_epoch: i64) {
        {
            let mut inner = self.inner.lock();
            inner.verified_cache.remove(token);
            inner.revoked.insert(token.to_string(), expires_at_epoch);
        }
        self.db.persist_revoked_token(token, expires_at_epoch);
    }

    pub fn is_token_revoked(&self, token: &str) -> bool {
        let expired = {
            let mut inner = self.inner.lock();
            let Some(&exp) = inner.revoked.get(token) else {
                return false;
            };
            if now_sec_f64() > exp as f64 {
                inner.revoked.remove(token);
                true
            } else {
                return true;
            }
        };
        if expired && self.db.is_healthy() {
            self.db.delete_revoked_token(token);
        }
        false
    }

    pub fn cleanup_expired(&self) {
        let now = now_sec_f64();
        {
            let mut inner = self.inner.lock();
            inner.revoked.retain(|_, exp| now <= *exp as f64);
            inner
                .verified_cache
                .retain(|_, (_, exp, _)| now <= *exp as f64);
            // Keep verified_order bounded and consistent on cleanup
            let live_keys: HashMap<String, u64> = inner
                .verified_cache
                .iter()
                .map(|(k, (_, _, seq))| (k.clone(), *seq))
                .collect();
            inner
                .verified_order
                .retain(|(k, seq)| live_keys.get(k) == Some(seq));
        }
        if self.db.is_healthy() {
            self.db.cleanup_expired_revoked_tokens(now);
        }
    }

    pub fn verify(&self, token: Option<&str>) -> Option<String> {
        let token = token.filter(|s| !s.is_empty())?;
        if self.is_token_revoked(token) {
            self.inner.lock().verified_cache.remove(token);
            return None;
        }
        let now = now_sec_f64();
        {
            let mut inner = self.inner.lock();
            if let Some((uid, exp, _)) = inner.verified_cache.get(token).cloned() {
                if now <= exp as f64 {
                    return Some(uid);
                }
                inner.verified_cache.remove(token);
            }
        }
        let (user_id, expires_at) = verify_session_token_with_expiry(&self.secret, token)?;
        let mut expired_revoked = false;
        {
            let mut inner = self.inner.lock();
            if let Some(&rev_exp) = inner.revoked.get(token) {
                if now_sec_f64() <= rev_exp as f64 {
                    inner.verified_cache.remove(token);
                    return None;
                }
                inner.revoked.remove(token);
                expired_revoked = true;
            }
            if !inner.verified_cache.contains_key(token) {
                while inner.verified_cache.len() >= VERIFIED_CACHE_MAX {
                    if let Some((oldest, seq)) = inner.verified_order.pop_front() {
                        if inner
                            .verified_cache
                            .get(&oldest)
                            .is_some_and(|(_, _, s)| *s == seq)
                        {
                            inner.verified_cache.remove(&oldest);
                        }
                    } else {
                        break;
                    }
                }
                let seq = inner.next_seq;
                inner.next_seq = inner.next_seq.wrapping_add(1);
                let k = token.to_string();
                inner.verified_order.push_back((k.clone(), seq));
                inner
                    .verified_cache
                    .insert(k, (user_id.clone(), expires_at, seq));
                if inner.verified_order.len() > VERIFIED_CACHE_MAX * 2 {
                    let live_keys: HashMap<String, u64> = inner
                        .verified_cache
                        .iter()
                        .map(|(k, (_, _, s))| (k.clone(), *s))
                        .collect();
                    inner
                        .verified_order
                        .retain(|(k, s)| live_keys.get(k) == Some(s));
                }
            }
        }
        if expired_revoked && self.db.is_healthy() {
            self.db.delete_revoked_token(token);
        }
        Some(user_id)
    }

    pub fn verify_with_expiry(&self, token: &str) -> Option<(String, i64)> {
        verify_session_token_with_expiry(&self.secret, token)
    }
}
