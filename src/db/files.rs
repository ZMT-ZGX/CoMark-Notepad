use rusqlite::{params, params_from_iter, OptionalExtension, Row};

use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::FileInfo;
use crate::utils::now_ms;

const FILE_SELECT_COLS: &str =
    "id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id";

fn row_to_file(row: &Row<'_>) -> Result<FileInfo, rusqlite::Error> {
    Ok(FileInfo {
        id: row.get(0)?,
        filename: row.get(1)?,
        original_name: row.get(2)?,
        size: row.get::<_, i64>(3)?.max(0) as u64,
        mime_type: row.get(4)?,
        created_at: row.get(5)?,
        owner_user_id: row.get(6)?,
        pad_id: row.get(7)?,
    })
}

impl SqliteDb {
    pub fn find_file_by_id(&self, id: &str) -> Option<FileInfo> {
        let inner = self.inner.lock();
        let conn = inner.conn.as_ref()?;
        let sql = format!("SELECT {FILE_SELECT_COLS} FROM files WHERE id = ?1");
        let res = conn
            .prepare_cached(&sql)
            .ok()?
            .query_row(params![id], row_to_file)
            .optional()
            .ok()?;
        res
    }

    pub fn find_files_by_pad_id(&self, pad_id: i64) -> Vec<FileInfo> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let sql = format!(
            "SELECT {FILE_SELECT_COLS} FROM files WHERE pad_id = ?1 ORDER BY created_at DESC"
        );
        let Ok(mut stmt) = conn.prepare_cached(&sql) else {
            return Vec::new();
        };
        stmt.query_map(params![pad_id], row_to_file)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn find_files_by_pad_ids(&self, pad_ids: &[i64]) -> Vec<FileInfo> {
        if pad_ids.is_empty() {
            return Vec::new();
        }
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let placeholders = std::iter::repeat_n("?", pad_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {FILE_SELECT_COLS} FROM files WHERE pad_id IN ({placeholders}) ORDER BY created_at DESC"
        );
        let Ok(mut stmt) = conn.prepare_cached(&sql) else {
            return Vec::new();
        };
        stmt.query_map(params_from_iter(pad_ids.iter()), row_to_file)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn find_files_without_pad(&self) -> Vec<FileInfo> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let sql = format!(
            "SELECT {FILE_SELECT_COLS} FROM files WHERE pad_id IS NULL ORDER BY created_at DESC"
        );
        let Ok(mut stmt) = conn.prepare_cached(&sql) else {
            return Vec::new();
        };
        stmt.query_map([], row_to_file)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn count_files(&self) -> Result<usize, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let cnt: i64 = conn
            .prepare_cached("SELECT COUNT(*) FROM files")
            .map_err(|e| AppError::internal(e.to_string()))?
            .query_row([], |r| r.get(0))
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(cnt as usize)
    }

    pub fn create_file(&self, info: &FileInfo) -> Result<FileInfo, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let created = if info.created_at > 0 {
            info.created_at
        } else {
            now_ms()
        };
        conn.prepare_cached(
            "INSERT INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .map_err(|e| AppError::internal(e.to_string()))?
        .execute(params![
            info.id,
            info.filename,
            info.original_name,
            info.size as i64,
            info.mime_type,
            created,
            info.owner_user_id,
            info.pad_id.unwrap_or(1),
        ])
        .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(info.clone())
    }

    pub fn remove_file(&self, id: &str) -> Result<(), AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        conn.prepare_cached("DELETE FROM files WHERE id = ?1")
            .map_err(|e| AppError::internal(e.to_string()))?
            .execute(params![id])
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(())
    }

    pub fn replace_file(&self, new_file: &FileInfo, old_file_id: &str) -> Result<bool, AppError> {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::internal(e.to_string()))?;
        let removed = tx
            .execute("DELETE FROM files WHERE id = ?1", params![old_file_id])
            .map_err(|e| AppError::internal(e.to_string()))?;
        if removed == 0 {
            return Ok(false);
        }
        let created = if new_file.created_at > 0 {
            new_file.created_at
        } else {
            now_ms()
        };
        tx.execute(
            "INSERT INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                new_file.id,
                new_file.filename,
                new_file.original_name,
                new_file.size as i64,
                new_file.mime_type,
                created,
                new_file.owner_user_id,
                new_file.pad_id.unwrap_or(1),
            ],
        )
        .map_err(|e| AppError::internal(e.to_string()))?;
        tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
        Ok(true)
    }

    pub fn remove_files_many(&self, ids: &[String]) -> Result<(), AppError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::internal(e.to_string()))?;
        for chunk in ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("DELETE FROM files WHERE id IN ({placeholders})");
            tx.execute(&sql, params_from_iter(chunk.iter()))
                .map_err(|e| AppError::internal(e.to_string()))?;
        }
        tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
        Ok(())
    }

    pub fn remove_expired_files(&self, ttl_ms: i64) -> Result<Vec<FileInfo>, AppError> {
        let cutoff = now_ms().saturating_sub(ttl_ms);
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::internal(e.to_string()))?;
        let expired: Vec<FileInfo> = {
            let sql = format!(
                "SELECT {FILE_SELECT_COLS} FROM files
                 WHERE created_at < ?1
                   AND id NOT IN (SELECT file_id FROM pad_file_refs)"
            );
            let mut stmt = tx
                .prepare(&sql)
                .map_err(|e| AppError::internal(e.to_string()))?;
            let rows = stmt
                .query_map(params![cutoff], row_to_file)
                .map_err(|e| AppError::internal(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| AppError::internal(e.to_string()))?;
            rows
        };
        if !expired.is_empty() {
            for chunk in expired.chunks(500) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!("DELETE FROM files WHERE id IN ({placeholders})");
                tx.execute(&sql, params_from_iter(chunk.iter().map(|f| &f.id)))
                    .map_err(|e| AppError::internal(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
        Ok(expired)
    }

    pub fn sum_file_bytes(&self, owner_user_id: Option<&str>) -> u64 {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return 0;
        };
        let total: i64 = match owner_user_id {
            Some(owner) => conn
                .prepare_cached("SELECT COALESCE(SUM(size), 0) FROM files WHERE owner_user_id = ?1")
                .ok()
                .and_then(|mut s| s.query_row(params![owner], |r| r.get(0)).ok())
                .unwrap_or(0),
            None => conn
                .prepare_cached("SELECT COALESCE(SUM(size), 0) FROM files")
                .ok()
                .and_then(|mut s| s.query_row([], |r| r.get(0)).ok())
                .unwrap_or(0),
        };
        total.max(0) as u64
    }
}
