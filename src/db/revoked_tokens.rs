use rusqlite::params;

use crate::db::SqliteDb;
use crate::utils::now_sec_f64;

impl SqliteDb {
    pub fn persist_revoked_token(&self, token: &str, expires_at_epoch: i64) {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return;
        };
        if let Err(err) = conn.execute(
            "INSERT OR REPLACE INTO revoked_tokens (token, expires_at) VALUES (?1, ?2)",
            params![token, expires_at_epoch],
        ) {
            tracing::warn!(
                error = %err,
                "Failed to persist a revoked session token; it will be valid again after a restart"
            );
        }
    }

    pub fn delete_revoked_token(&self, token: &str) {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return;
        };
        let _ = conn.execute(
            "DELETE FROM revoked_tokens WHERE token = ?1",
            params![token],
        );
    }

    pub fn cleanup_expired_revoked_tokens(&self, now_sec: f64) {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return;
        };
        let _ = conn.execute(
            "DELETE FROM revoked_tokens WHERE expires_at < ?1",
            params![now_sec],
        );
    }

    pub fn load_active_revoked_tokens(&self) -> Vec<(String, i64)> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let now_sec = now_sec_f64();
        let Ok(mut stmt) =
            conn.prepare("SELECT token, expires_at FROM revoked_tokens WHERE expires_at > ?1")
        else {
            tracing::error!("Failed to prepare revoked_tokens restore query");
            return Vec::new();
        };
        stmt.query_map(params![now_sec], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })
        .map(|iter| iter.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }
}
