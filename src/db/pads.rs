use rusqlite::{params, params_from_iter, types::Value as SqlValue, OptionalExtension, Row};

use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::{Pad, SearchRow, TrashPadRow};
use crate::utils::now_ms;

const META_COLUMNS: &str = "id, password, created_at, owner_user_id, creator_code, text_version, deleted_at, last_revision_at, last_revision_version, title, folder, tags, pinned";
const TRASH_META_COLUMNS: &str = "id, password, created_at, owner_user_id, creator_code, text_version, deleted_at, last_revision_at, last_revision_version, title, folder, tags, pinned, LENGTH(text) AS char_count, substr(text, 1, 400) AS head";

const SEARCH_RESULT_LIMIT: usize = 20;
const SNIPPET_MARK_OPEN: char = '\u{E000}';
const SNIPPET_MARK_CLOSE: char = '\u{E001}';
const LIKE_SNIPPET_RADIUS: usize = 40;

fn parse_tags(raw: Option<String>) -> Vec<String> {
    let Some(s) = raw.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&s).unwrap_or_default()
}

fn row_to_pad(row: &Row<'_>, has_text: bool, has_head: bool) -> Result<Pad, rusqlite::Error> {
    let tags_raw: Option<String> = row.get("tags")?;
    let pinned_int: i64 = row.get::<_, Option<i64>>("pinned")?.unwrap_or(0);
    let text = if has_text {
        row.get::<_, Option<String>>("text")?.unwrap_or_default()
    } else {
        String::new()
    };
    let head = if has_head {
        row.get::<_, Option<String>>("head")?
    } else {
        None
    };
    Ok(Pad {
        id: row.get("id")?,
        text,
        text_version: row.get::<_, Option<i64>>("text_version")?.unwrap_or(0),
        password: row.get("password")?,
        created_at: row.get("created_at")?,
        owner_user_id: row.get("owner_user_id")?,
        creator_code: row.get("creator_code")?,
        deleted_at: row.get("deleted_at")?,
        last_revision_at: row.get("last_revision_at")?,
        last_revision_version: row
            .get::<_, Option<i64>>("last_revision_version")?
            .unwrap_or(0),
        title: row.get("title")?,
        folder: row.get("folder")?,
        tags: parse_tags(tags_raw),
        pinned: pinned_int != 0,
        head,
    })
}

fn escape_like(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    for c in token.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn like_constraints(tokens: &[String]) -> (String, Vec<String>) {
    let mut params = Vec::with_capacity(tokens.len() * 2);
    let mut clauses = Vec::with_capacity(tokens.len());
    for t in tokens {
        let pattern = format!("%{}%", escape_like(t));
        params.push(pattern.clone());
        params.push(pattern);
        clauses.push("(content LIKE ? ESCAPE '\\' OR title LIKE ? ESCAPE '\\')");
    }
    (clauses.join(" AND "), params)
}

fn like_snippet(content: &str, tokens: &[String]) -> String {
    // Work on chars with lowercase mapping to avoid UTF-8 slice panics on Unicode case folds.
    let chars: Vec<char> = content.chars().collect();
    let lower_chars: Vec<char> = content.to_lowercase().chars().collect();
    // Build a safe mapping only when lengths match (common case); otherwise fall back to ASCII lower.
    let (haystack, map_1to1) = if lower_chars.len() == chars.len() {
        (lower_chars, true)
    } else {
        (
            chars.iter().map(|c| c.to_ascii_lowercase()).collect(),
            false,
        )
    };

    let mut best_pos: Option<usize> = None;
    let mut best_len: usize = 0;

    for t in tokens {
        let needle: Vec<char> = if map_1to1 {
            t.to_lowercase().chars().collect()
        } else {
            t.chars().map(|c| c.to_ascii_lowercase()).collect()
        };
        if needle.is_empty() || needle.len() > haystack.len() {
            continue;
        }
        if let Some(pos) = haystack
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
        {
            if best_pos.is_none() || pos < best_pos.unwrap() {
                best_pos = Some(pos);
                best_len = needle.len();
            }
        }
    }

    let Some(at) = best_pos else {
        return chars.iter().take(200).collect();
    };
    let start = at.saturating_sub(LIKE_SNIPPET_RADIUS);
    let end = (at + best_len + LIKE_SNIPPET_RADIUS).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..at]);
    out.push(SNIPPET_MARK_OPEN);
    out.extend(&chars[at..at + best_len]);
    out.push(SNIPPET_MARK_CLOSE);
    out.extend(&chars[at + best_len..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

#[derive(Debug, Default)]
pub struct PadMetaPatch {
    pub title: Option<Option<String>>,
    pub folder: Option<Option<String>>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
}

impl SqliteDb {
    pub fn find_pad_by_id(&self, id: i64) -> Option<Pad> {
        let mut inner = self.inner.lock();
        if let Some(hit) = inner.body_cache.get(&id) {
            return Some(hit.clone());
        }
        let conn = inner.conn.as_ref()?;
        let pad = conn
            .prepare_cached("SELECT * FROM pads WHERE id = ?1 AND deleted_at IS NULL")
            .ok()?
            .query_row(params![id], |row| row_to_pad(row, true, false))
            .optional()
            .ok()??;
        inner.body_cache.insert(id, pad.clone());
        Some(pad)
    }

    pub fn find_pad_meta_by_id(&self, id: i64) -> Option<Pad> {
        let inner = self.inner.lock();
        if let Some(hit) = inner.body_cache.get(&id) {
            let mut meta = hit.clone();
            meta.text.clear();
            return Some(meta);
        }
        let conn = inner.conn.as_ref()?;
        let sql = format!("SELECT {META_COLUMNS} FROM pads WHERE id = ?1 AND deleted_at IS NULL");
        let res = conn
            .prepare_cached(&sql)
            .ok()?
            .query_row(params![id], |row| row_to_pad(row, false, false))
            .optional()
            .ok()?;
        res
    }

    pub fn find_all_pad_meta(&self) -> Vec<Pad> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let sql = format!("SELECT {META_COLUMNS} FROM pads WHERE deleted_at IS NULL ORDER BY id");
        let Ok(mut stmt) = conn.prepare_cached(&sql) else {
            return Vec::new();
        };
        stmt.query_map([], |row| row_to_pad(row, false, false))
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn find_all_pad_meta_with_head(&self) -> Vec<Pad> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let sql = format!(
            "SELECT {META_COLUMNS}, CASE WHEN title IS NULL THEN substr(text, 1, 400) END AS head
             FROM pads WHERE deleted_at IS NULL ORDER BY id"
        );
        let Ok(mut stmt) = conn.prepare_cached(&sql) else {
            return Vec::new();
        };
        stmt.query_map([], |row| row_to_pad(row, false, true))
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn count_pads(&self) -> Result<usize, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let cnt: i64 = conn
            .prepare_cached("SELECT COUNT(*) FROM pads WHERE deleted_at IS NULL")
            .map_err(|e| AppError::internal(e.to_string()))?
            .query_row([], |r| r.get(0))
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(cnt as usize)
    }

    pub fn create_pad_checked(
        &self,
        owner_user_id: Option<&str>,
        creator_code: Option<&str>,
        max_pads: usize,
    ) -> Result<Pad, AppError> {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::internal(e.to_string()))?;
        let live_cnt: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM pads WHERE deleted_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        if live_cnt as usize >= max_pads {
            return Err(AppError::bad_request(format!(
                "Maximum {max_pads} pads reached"
            )));
        }
        let trash_cnt: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM pads WHERE deleted_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        let max_trash = max_pads * 2;
        if trash_cnt as usize >= max_trash {
            return Err(AppError::bad_request(format!(
                "Trash limit reached ({max_trash} pads)"
            )));
        }
        let created_at = now_ms();
        tx.execute(
            "INSERT INTO pads (id, text, text_version, password, created_at, owner_user_id, creator_code)
             VALUES (NULL, '', 0, NULL, ?1, ?2, ?3)",
            params![created_at, owner_user_id, creator_code],
        )
        .map_err(|e| AppError::internal(e.to_string()))?;
        let id = tx.last_insert_rowid();
        let pad = tx
            .query_row("SELECT * FROM pads WHERE id = ?1", params![id], |row| {
                row_to_pad(row, true, false)
            })
            .map_err(|e| AppError::internal(e.to_string()))?;
        tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
        inner.body_cache.insert(id, pad.clone());
        Ok(pad)
    }

    pub fn update_pad_text(&self, id: i64, text: &str) -> Result<Option<Pad>, AppError> {
        let updated = {
            let mut inner = self.inner.lock();
            let conn = inner
                .conn
                .as_ref()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            let sql = format!(
                "UPDATE pads SET text = ?1, text_version = text_version + 1
                 WHERE id = ?2 AND deleted_at IS NULL
                 RETURNING {META_COLUMNS}"
            );
            let row = conn
                .prepare_cached(&sql)
                .map_err(|e| AppError::internal(e.to_string()))?
                .query_row(params![text, id], |r| row_to_pad(r, false, false))
                .optional()
                .map_err(|e| AppError::internal(e.to_string()))?;
            let Some(mut pad) = row else {
                return Ok(None);
            };
            pad.text = text.to_string();
            inner.body_cache.insert(id, pad.clone());
            pad
        };
        self.schedule_search_sync(id, updated.text.clone());
        Ok(Some(updated))
    }

    pub fn update_pad_password(
        &self,
        id: i64,
        password_hash: Option<&str>,
        expected_hash: Option<Option<&str>>,
    ) -> Result<Option<Pad>, AppError> {
        let mut inner = self.inner.lock();
        let changes = {
            let conn = inner
                .conn
                .as_ref()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            match expected_hash {
                Some(expected) => conn
                    .prepare_cached(
                        "UPDATE pads SET password = ?1 WHERE id = ?2 AND deleted_at IS NULL AND password IS ?3",
                    )
                    .map_err(|e| AppError::internal(e.to_string()))?
                    .execute(params![password_hash, id, expected])
                    .map_err(|e| AppError::internal(e.to_string()))?,
                None => conn
                    .prepare_cached("UPDATE pads SET password = ?1 WHERE id = ?2 AND deleted_at IS NULL")
                    .map_err(|e| AppError::internal(e.to_string()))?
                    .execute(params![password_hash, id])
                    .map_err(|e| AppError::internal(e.to_string()))?,
            }
        };
        if changes == 0 {
            return Ok(None);
        }
        inner.body_cache.remove(&id);
        let pad = {
            let conn = inner
                .conn
                .as_ref()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            conn.prepare_cached("SELECT * FROM pads WHERE id = ?1 AND deleted_at IS NULL")
                .map_err(|e| AppError::internal(e.to_string()))?
                .query_row(params![id], |r| row_to_pad(r, true, false))
                .optional()
                .map_err(|e| AppError::internal(e.to_string()))?
        };
        if let Some(ref p) = pad {
            inner.body_cache.insert(id, p.clone());
        }
        Ok(pad)
    }

    pub fn update_pad_meta(&self, id: i64, patch: &PadMetaPatch) -> Result<Option<Pad>, AppError> {
        let mut sets = Vec::new();
        let mut sql_params: Vec<SqlValue> = Vec::new();
        if let Some(ref t) = patch.title {
            sets.push("title = ?");
            sql_params.push(match t {
                Some(s) => SqlValue::Text(s.clone()),
                None => SqlValue::Null,
            });
        }
        if let Some(ref f) = patch.folder {
            sets.push("folder = ?");
            sql_params.push(match f {
                Some(s) => SqlValue::Text(s.clone()),
                None => SqlValue::Null,
            });
        }
        if let Some(ref tags) = patch.tags {
            sets.push("tags = ?");
            if tags.is_empty() {
                sql_params.push(SqlValue::Null);
            } else {
                let json = serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string());
                sql_params.push(SqlValue::Text(json));
            }
        }
        if let Some(pinned) = patch.pinned {
            sets.push("pinned = ?");
            sql_params.push(SqlValue::Integer(if pinned { 1 } else { 0 }));
        }
        if sets.is_empty() {
            return Ok(self.find_pad_meta_by_id(id));
        }
        sql_params.push(SqlValue::Integer(id));

        let mut inner = self.inner.lock();
        let updated_ok = {
            let conn = inner
                .conn
                .as_mut()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            let tx = conn
                .transaction()
                .map_err(|e| AppError::internal(e.to_string()))?;
            let sql = format!(
                "UPDATE pads SET {} WHERE id = ? AND deleted_at IS NULL RETURNING id",
                sets.join(", ")
            );
            let updated_id: Option<i64> = tx
                .query_row(&sql, params_from_iter(sql_params.iter()), |r| r.get(0))
                .optional()
                .map_err(|e| AppError::internal(e.to_string()))?;
            if updated_id.is_none() {
                false
            } else {
                if let Some(ref title) = patch.title {
                    tx.execute(
                        "UPDATE pad_search SET title = COALESCE(?1, '') WHERE id = ?2",
                        params![title.as_deref(), id],
                    )
                    .map_err(|e| AppError::internal(e.to_string()))?;
                }
                tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
                true
            }
        };
        if !updated_ok {
            return Ok(None);
        }

        if let Some(hit) = inner.body_cache.get_mut(&id) {
            if let Some(ref t) = patch.title {
                hit.title = t.clone();
            }
            if let Some(ref f) = patch.folder {
                hit.folder = f.clone();
            }
            if let Some(ref tags) = patch.tags {
                hit.tags = tags.clone();
            }
            if let Some(pinned) = patch.pinned {
                hit.pinned = pinned;
            }
            let mut meta = hit.clone();
            meta.text.clear();
            return Ok(Some(meta));
        }

        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let meta_sql =
            format!("SELECT {META_COLUMNS} FROM pads WHERE id = ?1 AND deleted_at IS NULL");
        let meta = conn
            .prepare_cached(&meta_sql)
            .map_err(|e| AppError::internal(e.to_string()))?
            .query_row(params![id], |r| row_to_pad(r, false, false))
            .optional()
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(meta)
    }

    pub fn soft_delete_pad(&self, id: i64, deleted_at: i64) -> Result<bool, AppError> {
        let ok = {
            let mut inner = self.inner.lock();
            let conn = inner
                .conn
                .as_mut()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            let tx = conn
                .transaction()
                .map_err(|e| AppError::internal(e.to_string()))?;
            let changes = tx
                .execute(
                    "UPDATE pads SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                    params![deleted_at, id],
                )
                .map_err(|e| AppError::internal(e.to_string()))?;
            if changes == 0 {
                false
            } else {
                let text: String = tx
                    .query_row("SELECT text FROM pads WHERE id = ?1", params![id], |r| {
                        r.get(0)
                    })
                    .map_err(|e| AppError::internal(e.to_string()))?;
                let lengths = crate::db::pad_file_refs::file_id_lengths(&tx)
                    .map_err(|e| AppError::internal(e.to_string()))?;
                crate::db::pad_file_refs::refresh(&tx, id, &text, &lengths)
                    .map_err(|e| AppError::internal(e.to_string()))?;
                tx.execute("DELETE FROM pad_search WHERE id = ?1", params![id])
                    .map_err(|e| AppError::internal(e.to_string()))?;
                tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
                inner.body_cache.remove(&id);
                true
            }
        };
        if ok {
            self.pending_sync.lock().entries.remove(&id);
        }
        Ok(ok)
    }

    pub fn restore_pad_checked(&self, id: i64, max_pads: usize) -> Result<Option<Pad>, AppError> {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::internal(e.to_string()))?;
        let live_cnt: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM pads WHERE deleted_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        if live_cnt as usize >= max_pads {
            return Err(AppError::bad_request(format!(
                "Maximum {max_pads} pads reached"
            )));
        }
        let changes = tx
            .execute(
                "UPDATE pads SET deleted_at = NULL WHERE id = ?1 AND deleted_at IS NOT NULL",
                params![id],
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        if changes == 0 {
            return Ok(None);
        }
        let pad = tx
            .query_row("SELECT * FROM pads WHERE id = ?1", params![id], |r| {
                row_to_pad(r, true, false)
            })
            .map_err(|e| AppError::internal(e.to_string()))?;
        tx.execute(
            "INSERT INTO pad_search(id, title, content) VALUES (?1, ?2, ?3)",
            params![id, pad.title.as_deref().unwrap_or(""), pad.text],
        )
        .map_err(|e| AppError::internal(e.to_string()))?;
        tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
        inner.body_cache.remove(&id);
        Ok(Some(pad))
    }

    pub fn purge_trashed_pad(&self, id: i64) -> Result<(bool, Vec<(String, String)>), AppError> {
        let res = {
            let mut inner = self.inner.lock();
            let conn = inner
                .conn
                .as_mut()
                .ok_or_else(|| AppError::internal("DB unavailable"))?;
            let tx = conn
                .transaction()
                .map_err(|e| AppError::internal(e.to_string()))?;
            let del_changes = tx
                .execute(
                    "DELETE FROM pads WHERE id = ?1 AND deleted_at IS NOT NULL",
                    params![id],
                )
                .map_err(|e| AppError::internal(e.to_string()))?;
            if del_changes == 0 {
                (false, Vec::new())
            } else {
                let files: Vec<(String, String)> = {
                    let mut stmt = tx
                        .prepare("SELECT id, filename FROM files WHERE pad_id = ?1")
                        .map_err(|e| AppError::internal(e.to_string()))?;
                    let rows = stmt
                        .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .map_err(|e| AppError::internal(e.to_string()))?
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| AppError::internal(e.to_string()))?;
                    rows
                };
                if !files.is_empty() {
                    tx.execute("DELETE FROM files WHERE pad_id = ?1", params![id])
                        .map_err(|e| AppError::internal(e.to_string()))?;
                }
                tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
                inner.body_cache.remove(&id);
                (true, files)
            }
        };
        if res.0 {
            self.pending_sync.lock().entries.remove(&id);
        }
        Ok(res)
    }

    pub fn find_trash_pad_meta_by_id(&self, id: i64) -> Option<TrashPadRow> {
        let inner = self.inner.lock();
        let conn = inner.conn.as_ref()?;
        let sql = format!("SELECT {TRASH_META_COLUMNS} FROM pads WHERE id = ?1");
        let res = conn
            .prepare_cached(&sql)
            .ok()?
            .query_row(params![id], |r| {
                let pad = row_to_pad(r, false, true)?;
                let char_count =
                    r.get::<_, Option<i64>>("char_count")?.unwrap_or(0).max(0) as usize;
                Ok(TrashPadRow { pad, char_count })
            })
            .optional()
            .ok()?;
        res
    }

    pub fn list_trash_meta(&self) -> Vec<TrashPadRow> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let sql = format!(
            "SELECT {TRASH_META_COLUMNS} FROM pads WHERE deleted_at IS NOT NULL ORDER BY deleted_at DESC"
        );
        let Ok(mut stmt) = conn.prepare_cached(&sql) else {
            return Vec::new();
        };
        stmt.query_map([], |r| {
            let pad = row_to_pad(r, false, true)?;
            let char_count = r.get::<_, Option<i64>>("char_count")?.unwrap_or(0).max(0) as usize;
            Ok(TrashPadRow { pad, char_count })
        })
        .map(|iter| iter.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn find_expired_trash(&self, ttl_ms: i64) -> Vec<i64> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let cutoff = now_ms().saturating_sub(ttl_ms);
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT id FROM pads WHERE deleted_at IS NOT NULL AND deleted_at <= ?1",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![cutoff], |r| r.get::<_, i64>(0))
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn sync_revision_meta_cache(
        &self,
        id: i64,
        last_revision_at: i64,
        last_revision_version: i64,
    ) {
        let mut inner = self.inner.lock();
        if let Some(hit) = inner.body_cache.get_mut(&id) {
            hit.last_revision_at = Some(last_revision_at);
            hit.last_revision_version = last_revision_version;
        }
    }

    pub fn search_pads(
        &self,
        match_query: &str,
        pad_ids: &[i64],
        short_tokens: &[String],
    ) -> Result<Vec<SearchRow>, rusqlite::Error> {
        if pad_ids.is_empty() {
            return Ok(Vec::new());
        }
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Ok(Vec::new());
        };
        let id_filter = std::iter::repeat_n("?", pad_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let (short_where, short_params) = like_constraints(short_tokens);
        let mut where_parts = vec![
            "pad_search MATCH ?".to_string(),
            format!("id IN ({id_filter})"),
        ];
        if !short_where.is_empty() {
            where_parts.push(short_where);
        }
        let sql = format!(
            "SELECT id, substr(content, 1, 200) AS content,
                    snippet(pad_search, 2, '{SNIPPET_MARK_OPEN}', '{SNIPPET_MARK_CLOSE}', '…', 32) AS snippet
             FROM pad_search
             WHERE {}
             ORDER BY bm25(pad_search, 1.0, 8.0, 1.0)
             LIMIT {SEARCH_RESULT_LIMIT}",
            where_parts.join(" AND ")
        );
        let mut sql_params: Vec<SqlValue> =
            Vec::with_capacity(1 + pad_ids.len() + short_params.len());
        sql_params.push(SqlValue::Text(match_query.to_string()));
        for &id in pad_ids {
            sql_params.push(SqlValue::Integer(id));
        }
        for p in short_params {
            sql_params.push(SqlValue::Text(p));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params.iter()), |r| {
            Ok(SearchRow {
                id: r.get(0)?,
                content: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                snippet: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            })
        })?;
        rows.collect()
    }

    pub fn search_pads_like(
        &self,
        tokens: &[String],
        pad_ids: &[i64],
    ) -> Result<Vec<SearchRow>, rusqlite::Error> {
        if tokens.is_empty() || pad_ids.is_empty() {
            return Ok(Vec::new());
        }
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Ok(Vec::new());
        };
        let (like_where, like_params) = like_constraints(tokens);
        let id_filter = std::iter::repeat_n("?", pad_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT id, content FROM pad_search
             WHERE id IN ({id_filter}) AND {like_where}
             LIMIT {SEARCH_RESULT_LIMIT}"
        );
        let mut sql_params: Vec<SqlValue> = Vec::with_capacity(pad_ids.len() + like_params.len());
        for &id in pad_ids {
            sql_params.push(SqlValue::Integer(id));
        }
        for p in like_params {
            sql_params.push(SqlValue::Text(p));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<(i64, String)> = stmt
            .query_map(params_from_iter(sql_params.iter()), |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(id, content)| {
                let excerpt: String = content.chars().take(200).collect();
                let snippet = like_snippet(&content, tokens);
                SearchRow {
                    id,
                    content: excerpt,
                    snippet,
                }
            })
            .collect())
    }
}
