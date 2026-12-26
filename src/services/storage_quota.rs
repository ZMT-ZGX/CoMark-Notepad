use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::db::SqliteDb;
use crate::error::AppError;

#[derive(Default)]
struct QuotaInner {
    pending_total: u64,
    pending_by_user: HashMap<String, u64>,
}

#[derive(Clone)]
pub struct StorageQuota {
    max_total_bytes: u64,
    max_per_user_bytes: u64,
    inner: Arc<Mutex<QuotaInner>>,
}

pub struct QuotaReservation {
    quota: StorageQuota,
    size: u64,
    owner_user_id: Option<String>,
    released: bool,
}

impl QuotaReservation {
    pub fn release(&mut self) {
        if self.released || self.size == 0 {
            self.released = true;
            return;
        }
        self.released = true;
        let mut inner = self.quota.inner.lock();
        inner.pending_total = inner.pending_total.saturating_sub(self.size);
        if let Some(ref owner) = self.owner_user_id {
            if let Some(cur) = inner.pending_by_user.get_mut(owner) {
                if *cur <= self.size {
                    inner.pending_by_user.remove(owner);
                } else {
                    *cur -= self.size;
                }
            }
        }
    }
}

impl Drop for QuotaReservation {
    fn drop(&mut self) {
        self.release();
    }
}

impl StorageQuota {
    pub fn new(max_total_bytes: u64, max_per_user_bytes: u64) -> Self {
        Self {
            max_total_bytes,
            max_per_user_bytes,
            inner: Arc::new(Mutex::new(QuotaInner::default())),
        }
    }

    pub fn used(&self, committed_bytes: u64) -> u64 {
        let inner = self.inner.lock();
        committed_bytes.saturating_add(inner.pending_total)
    }

    pub fn max_total_bytes(&self) -> u64 {
        self.max_total_bytes
    }

    /// Atomically verify instance and per-account storage quotas and reserve `size` bytes.
    /// The returned RAII guard releases automatically on drop or explicit `.release()`.
    pub fn reserve_checked(
        &self,
        db: &SqliteDb,
        size: u64,
        owner_user_id: Option<&str>,
    ) -> Result<QuotaReservation, AppError> {
        let mut inner = self.inner.lock();
        let used_total = db.sum_file_bytes(None).saturating_add(inner.pending_total);
        if used_total.saturating_add(size) > self.max_total_bytes {
            tracing::warn!(
                used = used_total.saturating_add(size),
                incoming_size = size,
                limit = self.max_total_bytes,
                "upload rejected: instance storage quota exceeded"
            );
            return Err(AppError::storage_quota("Storage quota exceeded"));
        }
        if let Some(owner) = owner_user_id {
            let pending_user = inner.pending_by_user.get(owner).copied().unwrap_or(0);
            let used_user = db.sum_file_bytes(Some(owner)).saturating_add(pending_user);
            if used_user.saturating_add(size) > self.max_per_user_bytes {
                tracing::warn!(
                    owner_user_id = owner,
                    used = used_user.saturating_add(size),
                    incoming_size = size,
                    limit = self.max_per_user_bytes,
                    "upload rejected: per-account storage quota exceeded"
                );
                return Err(AppError::storage_quota(
                    "Storage quota exceeded for this account",
                ));
            }
        }
        if size > 0 {
            inner.pending_total = inner.pending_total.saturating_add(size);
            if let Some(owner) = owner_user_id {
                *inner.pending_by_user.entry(owner.to_string()).or_insert(0) += size;
            }
        }
        Ok(QuotaReservation {
            quota: self.clone(),
            size,
            owner_user_id: owner_user_id.map(|s| s.to_string()),
            released: size == 0,
        })
    }
}
