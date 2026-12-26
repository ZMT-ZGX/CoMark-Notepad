use rusqlite::{params, OptionalExtension, Row};

use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::{PadRevision, PadRevisionMeta};
use crate::utils::now_ms;

fn row_to_revision(row: &Row<'_>) -> Result<PadRevision, rusqlite::Error> {
    Ok(PadRevision {
        id: row.get("id")?,
        pad_id: row.get("pad_id")?,
        text: row.get("text")?,
        text_version: row.get("text_version")?,
        author_code: row.get("author_code")?,
        created_at: row.get("created_at")?,
    })
}

impl SqliteDb {
    /// Insert one snapshot, prune to `max_per_pad` newest (preserving the oldest
    /// anchor), and record throttle bookkeeping on `pads` in ONE transaction.
    /// The in-memory `body_cache` is updated strictly AFTER commit.
    pub fn write_snapshot(
        &self,
        pad_id: i64,
        text: &str,
        text_version: i64,
        author_code: Option<&str>,
        max_per_pad: usize,
    ) -> Result<PadRevision, AppError> {
        let created_at = now_ms();
        let saved = {
            let mut inner = self.inner.lock();
            let conn = inner
                .conn
                .as_mut()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            let tx = conn
                .transaction()
                .map_err(|e| AppError::internal(e.to_string()))?;

            tx.execute(
                "INSERT INTO pad_revisions (pad_id, text, text_version, author_code, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![pad_id, text, text_version, author_code, created_at],
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
            let id = tx.last_insert_rowid();

            let total: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM pad_revisions WHERE pad_id = ?1",
                    params![pad_id],
                    |r| r.get(0),
                )
                .map_err(|e| AppError::internal(e.to_string()))?;
            if total as usize > max_per_pad {
                let anchor_id: i64 = tx
                    .query_row(
                        "SELECT id FROM pad_revisions WHERE pad_id = ?1 ORDER BY id ASC LIMIT 1",
                        params![pad_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| AppError::internal(e.to_string()))?
                    .unwrap_or(-1);
                tx.execute(
                    "DELETE FROM pad_revisions
                     WHERE pad_id = ?1
                       AND id NOT IN (SELECT id FROM pad_revisions WHERE pad_id = ?1 ORDER BY id DESC LIMIT ?2)
                       AND id != ?3",
                    params![pad_id, max_per_pad as i64, anchor_id],
                )
                .map_err(|e| AppError::internal(e.to_string()))?;
            }

            tx.execute(
                "UPDATE pads SET last_revision_at = ?1, last_revision_version = ?2 WHERE id = ?3",
                params![created_at, text_version, pad_id],
            )
            .map_err(|e| AppError::internal(e.to_string()))?;

            tx.commit().map_err(|e| AppError::internal(e.to_string()))?;

            PadRevision {
                id,
                pad_id,
                text: text.to_string(),
                text_version,
                author_code: author_code.map(|s| s.to_string()),
                created_at,
            }
        };
        self.sync_revision_meta_cache(pad_id, created_at, text_version);
        Ok(saved)
    }

    /// Metadata only — never selects `text` body.
    pub fn list_revisions(&self, pad_id: i64) -> Vec<PadRevisionMeta> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT id, pad_id, text_version, author_code, created_at, LENGTH(text) AS char_count
             FROM pad_revisions WHERE pad_id = ?1 ORDER BY id DESC",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![pad_id], |r| {
            Ok(PadRevisionMeta {
                id: r.get(0)?,
                pad_id: r.get(1)?,
                text_version: r.get(2)?,
                author_code: r.get(3)?,
                created_at: r.get(4)?,
                char_count: r.get::<_, Option<i64>>(5)?.unwrap_or(0).max(0) as usize,
            })
        })
        .map(|iter| iter.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// Scoped by `(pad_id, revision_id)` so cross-pad revision ids cannot leak.
    pub fn find_revision(&self, pad_id: i64, revision_id: i64) -> Option<PadRevision> {
        let inner = self.inner.lock();
        let conn = inner.conn.as_ref()?;
        let res = conn
            .prepare_cached("SELECT * FROM pad_revisions WHERE pad_id = ?1 AND id = ?2")
            .ok()?
            .query_row(params![pad_id, revision_id], row_to_revision)
            .optional()
            .ok()?;
        res
    }
}
