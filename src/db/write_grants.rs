use rusqlite::{params, OptionalExtension, Row};

use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::WriteGrant;
use crate::utils::now_ms;

fn row_to_grant(row: &Row<'_>) -> Result<WriteGrant, rusqlite::Error> {
    Ok(WriteGrant {
        user_code: row.get("user_code")?,
        source: row.get("source")?,
        granted_at: row.get("granted_at")?,
        expires_at: row.get("expires_at")?,
        last_used_at: row.get("last_used_at")?,
        granted_by: row.get("granted_by")?,
    })
}

impl SqliteDb {
    pub fn find_write_grant(&self, code: &str) -> Option<WriteGrant> {
        let inner = self.inner.lock();
        let conn = inner.conn.as_ref()?;
        let res = conn
            .prepare_cached("SELECT * FROM write_grants WHERE user_code = ?1")
            .ok()?
            .query_row(params![code], row_to_grant)
            .optional()
            .ok()?;
        res
    }

    pub fn find_all_write_grants(&self) -> Vec<WriteGrant> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare("SELECT * FROM write_grants ORDER BY granted_at") else {
            return Vec::new();
        };
        stmt.query_map([], row_to_grant)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn upsert_write_grant(&self, grant: &WriteGrant) -> Result<WriteGrant, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        conn.execute(
            "INSERT INTO write_grants (user_code, source, granted_at, expires_at, last_used_at, granted_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(user_code) DO UPDATE SET
               source = excluded.source,
               granted_at = excluded.granted_at,
               expires_at = excluded.expires_at,
               last_used_at = excluded.last_used_at,
               granted_by = excluded.granted_by",
            params![
                grant.user_code,
                grant.source,
                grant.granted_at,
                grant.expires_at,
                grant.last_used_at,
                grant.granted_by,
            ],
        )
        .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(grant.clone())
    }

    pub fn remove_write_grant(&self, code: &str) -> Result<bool, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let changes = conn
            .execute(
                "DELETE FROM write_grants WHERE user_code = ?1",
                params![code],
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(changes > 0)
    }

    pub fn touch_write_grant(&self, code: &str, expires_at: Option<i64>) {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return;
        };
        if let Ok(mut stmt) = conn.prepare_cached(
            "UPDATE write_grants SET last_used_at = ?1, expires_at = ?2 WHERE user_code = ?3 AND expires_at IS NOT NULL",
        ) {
            let _ = stmt.execute(params![now_ms(), expires_at, code]);
        };
    }
}
