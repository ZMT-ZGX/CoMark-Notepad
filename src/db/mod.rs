pub mod files;
pub mod invitations;
pub mod pad_file_refs;
pub mod pads;
pub mod revisions;
pub mod revoked_tokens;
pub mod users;
pub mod write_grants;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::config::Config;
use crate::error::AppError;
use crate::types::Pad;
use crate::utils::now_ms;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS pads (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  text TEXT NOT NULL DEFAULT '',
  text_version INTEGER NOT NULL DEFAULT 0,
  password TEXT,
  created_at INTEGER NOT NULL,
  owner_user_id TEXT,
  creator_code TEXT,
  title TEXT,
  folder TEXT,
  tags TEXT,
  pinned INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS files (
  id TEXT PRIMARY KEY,
  filename TEXT NOT NULL,
  original_name TEXT NOT NULL,
  size INTEGER NOT NULL,
  mime_type TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  owner_user_id TEXT,
  pad_id INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS users (
  code TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  display_name TEXT
);

CREATE TABLE IF NOT EXISTS write_grants (
  user_code TEXT PRIMARY KEY REFERENCES users(code) ON DELETE CASCADE,
  source TEXT NOT NULL,
  granted_at INTEGER NOT NULL,
  expires_at INTEGER,
  last_used_at INTEGER,
  granted_by TEXT
);

CREATE TABLE IF NOT EXISTS invitations (
  token TEXT PRIMARY KEY,
  creator_code TEXT NOT NULL,
  max_uses INTEGER NOT NULL,
  use_count INTEGER NOT NULL DEFAULT 0,
  expires_at INTEGER,
  created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS access_grants (
  invite_token TEXT NOT NULL REFERENCES invitations(token) ON DELETE CASCADE,
  grantor_code TEXT NOT NULL,
  grantee_code TEXT NOT NULL,
  granted_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_access_grants_grantor_grantee
  ON access_grants(grantor_code, grantee_code);
CREATE INDEX IF NOT EXISTS idx_access_grants_grantee
  ON access_grants(grantee_code);
CREATE INDEX IF NOT EXISTS idx_access_grants_token
  ON access_grants(invite_token);
CREATE INDEX IF NOT EXISTS idx_invitations_creator
  ON invitations(creator_code);
CREATE INDEX IF NOT EXISTS idx_files_pad_created
  ON files(pad_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_write_grants_expires
  ON write_grants(expires_at);

CREATE TABLE IF NOT EXISTS revoked_tokens (
  token TEXT PRIMARY KEY,
  expires_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS pad_file_refs (
  pad_id INTEGER NOT NULL,
  file_id TEXT NOT NULL,
  PRIMARY KEY (pad_id, file_id)
);
CREATE INDEX IF NOT EXISTS idx_pad_file_refs_file
  ON pad_file_refs(file_id);

CREATE TABLE IF NOT EXISTS pad_revisions (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  pad_id        INTEGER NOT NULL REFERENCES pads(id) ON DELETE CASCADE,
  text          TEXT NOT NULL,
  text_version  INTEGER NOT NULL,
  author_code   TEXT,
  created_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pad_revisions_pad_version
  ON pad_revisions(pad_id, text_version DESC);
CREATE INDEX IF NOT EXISTS idx_pad_revisions_pad_id
  ON pad_revisions(pad_id, id DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS pad_search USING fts5(
  id UNINDEXED,
  title,
  content,
  tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS pad_ai AFTER INSERT ON pads BEGIN
  INSERT INTO pad_search(id, title, content) VALUES (NEW.id, '', NEW.text);
END;

CREATE TRIGGER IF NOT EXISTS pad_ad AFTER DELETE ON pads BEGIN
  DELETE FROM pad_search WHERE id = OLD.id;
END;

CREATE TRIGGER IF NOT EXISTS pad_frd AFTER DELETE ON pads BEGIN
  DELETE FROM pad_file_refs WHERE pad_id = OLD.id;
END;
"#;

#[derive(Debug, Clone)]
pub struct IntegrityVerdict {
    pub ok: bool,
    pub detail: String,
    pub ms: u64,
}

pub(crate) struct DbInner {
    pub conn: Option<Connection>,
    pub body_cache: HashMap<i64, Pad>,
    pub known_users_order: VecDeque<String>,
    pub known_users_set: HashSet<String>,
}

pub(crate) struct PendingSyncInner {
    pub entries: HashMap<i64, String>,
    pub cancel_tx: Option<oneshot::Sender<()>>,
    pub retry_count: u8,
}

#[derive(Clone)]
pub struct SqliteDb {
    pub(crate) inner: Arc<Mutex<DbInner>>,
    pub(crate) pending_sync: Arc<Mutex<PendingSyncInner>>,
    pub files_dir: PathBuf,
    pub sqlite_file: PathBuf,
    pub store_file: PathBuf,
    pub fts_sync_debounce_ms: u64,
    pub integrity: IntegrityVerdict,
}

impl SqliteDb {
    pub fn open(config: &Config) -> Result<Self, String> {
        fs::create_dir_all(&config.data_dir)
            .map_err(|e| format!("Failed to create data dir: {e}"))?;
        fs::create_dir_all(&config.files_dir)
            .map_err(|e| format!("Failed to create files dir: {e}"))?;

        let conn = Connection::open(&config.sqlite_file)
            .map_err(|e| format!("Failed to open SQLite DB: {e}"))?;
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| format!("Failed to set busy_timeout: {e}"))?;

        // Integrity check BEFORE setting journal_mode=WAL or modifying schema.
        let integrity = check_integrity(&conn);
        if !integrity.ok {
            tracing::error!(
                detail = %integrity.detail,
                ms = integrity.ms,
                "SQLite integrity check FAILED: database is damaged; booting in degraded read-only mode"
            );
            return Ok(Self {
                inner: Arc::new(Mutex::new(DbInner {
                    conn: Some(conn),
                    body_cache: HashMap::new(),
                    known_users_order: VecDeque::new(),
                    known_users_set: HashSet::new(),
                })),
                pending_sync: Arc::new(Mutex::new(PendingSyncInner {
                    entries: HashMap::new(),
                    cancel_tx: None,
                    retry_count: 0,
                })),
                files_dir: config.files_dir.clone(),
                sqlite_file: config.sqlite_file.clone(),
                store_file: config.store_file.clone(),
                fts_sync_debounce_ms: config.fts_sync_debounce_ms,
                integrity,
            });
        }

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )
        .map_err(|e| format!("Failed to configure SQLite pragmas: {e}"))?;

        conn.execute_batch(
            "DROP TRIGGER IF EXISTS pad_au;
             DROP INDEX IF EXISTS idx_files_pad_id;",
        )
        .map_err(|e| format!("Failed to drop legacy triggers/indexes: {e}"))?;

        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("Failed to initialize schema: {e}"))?;

        ensure_column(&conn, "users", "display_name", "TEXT")?;
        ensure_column(&conn, "pads", "deleted_at", "INTEGER")?;
        ensure_column(&conn, "pads", "last_revision_at", "INTEGER")?;
        ensure_column(&conn, "pads", "last_revision_version", "INTEGER")?;
        ensure_column(&conn, "pads", "title", "TEXT")?;
        ensure_column(&conn, "pads", "folder", "TEXT")?;
        ensure_column(&conn, "pads", "tags", "TEXT")?;
        ensure_column(&conn, "pads", "pinned", "INTEGER NOT NULL DEFAULT 0")?;

        // Import legacy store.json BEFORE rebuilding derived indexes.
        migrate_from_json(&conn, &config.store_file);

        reconcile_search_index(&conn).map_err(|e| format!("Failed to reconcile FTS index: {e}"))?;
        pad_file_refs::rebuild_all(&conn)
            .map_err(|e| format!("Failed to rebuild pad_file_refs: {e}"))?;

        tracing::info!(file = %config.sqlite_file.display(), "SQLite opened");

        Ok(Self {
            inner: Arc::new(Mutex::new(DbInner {
                conn: Some(conn),
                body_cache: HashMap::new(),
                known_users_order: VecDeque::new(),
                known_users_set: HashSet::new(),
            })),
            pending_sync: Arc::new(Mutex::new(PendingSyncInner {
                entries: HashMap::new(),
                cancel_tx: None,
                retry_count: 0,
            })),
            files_dir: config.files_dir.clone(),
            sqlite_file: config.sqlite_file.clone(),
            store_file: config.store_file.clone(),
            fts_sync_debounce_ms: config.fts_sync_debounce_ms,
            integrity,
        })
    }

    pub fn is_healthy(&self) -> bool {
        self.integrity.ok
    }

    pub fn integrity(&self) -> &IntegrityVerdict {
        &self.integrity
    }

    pub fn close(&self) {
        let mut inner = self.inner.lock();
        if inner.conn.take().is_some() {
            inner.body_cache.clear();
            inner.known_users_order.clear();
            inner.known_users_set.clear();
            tracing::info!("SQLite closed");
        }
    }

    pub(crate) fn with_conn<T, F>(&self, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&mut Connection) -> Result<T, AppError>,
    {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("SQLite database not initialized"))?;
        f(conn)
    }

    pub fn schedule_search_sync(&self, pad_id: i64, text: String) {
        let should_spawn = {
            let mut ps = self.pending_sync.lock();
            ps.entries.insert(pad_id, text);
            ps.cancel_tx.is_none()
        };
        if !should_spawn {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let (tx, rx) = oneshot::channel::<()>();
            {
                let mut ps = self.pending_sync.lock();
                if ps.cancel_tx.is_some() {
                    return;
                }
                ps.cancel_tx = Some(tx);
            }
            let db_clone = self.clone();
            let delay = Duration::from_millis(self.fts_sync_debounce_ms);
            handle.spawn(async move {
                tokio::select! {
                    _ = rx => {}
                    _ = tokio::time::sleep(delay) => {
                        db_clone.flush_search_sync(false);
                    }
                }
            });
        }
    }

    pub fn flush_search_sync_now(&self) -> bool {
        let cancel = {
            let mut ps = self.pending_sync.lock();
            ps.cancel_tx.take()
        };
        if let Some(tx) = cancel {
            let _ = tx.send(());
        }
        self.flush_search_sync(false)
    }

    fn flush_search_sync(&self, from_retry: bool) -> bool {
        let (entries, attempt) = {
            let mut ps = self.pending_sync.lock();
            ps.cancel_tx = None;
            if ps.entries.is_empty() {
                ps.retry_count = 0;
                return true;
            }
            let drained: Vec<(i64, String)> = ps.entries.drain().collect();
            let att = if from_retry { ps.retry_count } else { 0 };
            (drained, att)
        };
        self.write_search_entries(entries, attempt)
    }

    fn write_search_entries(&self, entries: Vec<(i64, String)>, attempt: u8) -> bool {
        let result = self.with_conn(|conn| {
            let tx = conn
                .transaction()
                .map_err(|e| AppError::internal(format!("FTS sync tx failed: {e}")))?;
            let ref_lengths = pad_file_refs::file_id_lengths(&tx)
                .map_err(|e| AppError::internal(format!("file_id_lengths failed: {e}")))?;
            {
                let mut read_active = tx
                    .prepare("SELECT text FROM pads WHERE id = ?1 AND deleted_at IS NULL")
                    .map_err(|e| AppError::internal(e.to_string()))?;
                let mut update_fts = tx
                    .prepare("UPDATE pad_search SET content = ?1 WHERE id = ?2")
                    .map_err(|e| AppError::internal(e.to_string()))?;
                for (id, _fallback_text) in &entries {
                    let current: Option<String> =
                        read_active.query_row(params![id], |row| row.get(0)).ok();
                    let Some(latest_text) = current else {
                        continue;
                    };
                    let body = latest_text;
                    update_fts
                        .execute(params![body, id])
                        .map_err(|e| AppError::internal(e.to_string()))?;
                    pad_file_refs::refresh(&tx, *id, &body, &ref_lengths)
                        .map_err(|e| AppError::internal(e.to_string()))?;
                }
            }
            tx.commit()
                .map_err(|e| AppError::internal(format!("FTS sync commit failed: {e}")))?;
            Ok(())
        });

        match result {
            Ok(()) => {
                self.pending_sync.lock().retry_count = 0;
                true
            }
            Err(err) => {
                if attempt < 1 {
                    let mut should_retry = false;
                    {
                        let mut ps = self.pending_sync.lock();
                        for (id, text) in entries {
                            ps.entries.entry(id).or_insert(text);
                        }
                        ps.retry_count = attempt + 1;
                        if ps.cancel_tx.is_none() {
                            should_retry = true;
                        }
                    }
                    if should_retry {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            let (tx, rx) = oneshot::channel::<()>();
                            let mut set = false;
                            {
                                let mut ps = self.pending_sync.lock();
                                if ps.cancel_tx.is_none() {
                                    ps.cancel_tx = Some(tx);
                                    set = true;
                                }
                            }
                            if set {
                                let db_clone = self.clone();
                                let delay = Duration::from_millis(self.fts_sync_debounce_ms);
                                handle.spawn(async move {
                                    tokio::select! {
                                        _ = rx => {}
                                        _ = tokio::time::sleep(delay) => {
                                            db_clone.flush_search_sync(true);
                                        }
                                    }
                                });
                            }
                        }
                    }
                    false
                } else {
                    self.pending_sync.lock().retry_count = 0;
                    tracing::error!(
                        error = %err,
                        pads = entries.len(),
                        "Derived-index refresh failed after retry; rebuilt at next boot"
                    );
                    false
                }
            }
        }
    }
}

fn check_integrity(conn: &Connection) -> IntegrityVerdict {
    let started = Instant::now();
    let detail = match conn.prepare("PRAGMA quick_check") {
        Ok(mut stmt) => {
            let rows = stmt.query_map([], |row| {
                let v: rusqlite::types::Value = row.get(0)?;
                Ok(match v {
                    rusqlite::types::Value::Text(s) => s,
                    rusqlite::types::Value::Integer(i) => i.to_string(),
                    rusqlite::types::Value::Real(f) => f.to_string(),
                    rusqlite::types::Value::Null => "null".to_string(),
                    rusqlite::types::Value::Blob(b) => format!("{b:?}"),
                })
            });
            match rows {
                Ok(iter) => {
                    let mut parts = Vec::new();
                    for item in iter {
                        match item {
                            Ok(s) => parts.push(s),
                            Err(e) => {
                                parts.push(e.to_string());
                                break;
                            }
                        }
                    }
                    parts.join("; ")
                }
                Err(e) => e.to_string(),
            }
        }
        Err(e) => e.to_string(),
    };
    let ms = started.elapsed().as_millis() as u64;
    IntegrityVerdict {
        ok: detail == "ok",
        detail,
        ms,
    }
}

fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    col_type: &str,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| format!("PRAGMA table_info({table}) failed: {e}"))?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .any(|name| name == column);
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {col_type}"),
            [],
        )
        .map_err(|e| format!("ALTER TABLE {table} ADD COLUMN {column} failed: {e}"))?;
        tracing::info!("Schema migration: added {table}.{column}");
    }
    Ok(())
}

pub fn reconcile_search_index(conn: &Connection) -> Result<(), rusqlite::Error> {
    let cnt: i64 = conn.query_row("SELECT COUNT(*) FROM pads", [], |r| r.get(0))?;
    if cnt == 0 {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM pad_search", [])?;
    // WHERE deleted_at IS NULL is the trash zero-leak contract.
    tx.execute(
        "INSERT INTO pad_search(id, title, content)
         SELECT id, COALESCE(title, ''), text FROM pads WHERE deleted_at IS NULL",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_from_json(conn: &Connection, store_file: &PathBuf) {
    if !store_file.exists() {
        return;
    }
    let cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM pads", [], |r| r.get(0))
        .unwrap_or(0);
    if cnt > 0 {
        return;
    }
    let backup_path = format!("{}.backup.{}", store_file.display(), now_ms());
    if let Err(err) = fs::copy(store_file, &backup_path) {
        tracing::warn!(error = %err, "Failed to backup store.json");
    } else {
        tracing::info!("Backed up store.json to {backup_path}");
    }
    let content = match fs::read_to_string(store_file) {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err, "store.json unreadable, skipping migration");
            return;
        }
    };
    let raw: Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(error = %err, "store.json unparseable, skipping migration");
            return;
        }
    };

    let now = now_ms();
    let is_legacy_single = raw.get("pads").is_none() && raw.get("text").is_some();

    let tx = match conn.unchecked_transaction() {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(error = %err, "Failed to start store.json migration tx");
            return;
        }
    };

    if is_legacy_single {
        let old_text = raw.get("text").and_then(Value::as_str).unwrap_or("");
        let old_ver = raw.get("textVersion").and_then(Value::as_i64).unwrap_or(0);
        let _ = tx.execute(
            "INSERT OR REPLACE INTO pads (id, text, text_version, password, created_at, owner_user_id, creator_code)
             VALUES (1, ?1, ?2, NULL, ?3, NULL, NULL)",
            params![old_text, old_ver, now],
        );
        tracing::info!("Migrated old single-pad store to multi-pad format (pad #1)");
    } else if let Some(pads) = raw.get("pads").and_then(Value::as_array) {
        for p in pads {
            let Some(id) = p.get("id").and_then(Value::as_i64) else {
                continue;
            };
            let text = p.get("text").and_then(Value::as_str).unwrap_or("");
            let ver = p.get("textVersion").and_then(Value::as_i64).unwrap_or(0);
            let pw = p.get("password").and_then(Value::as_str);
            let created = p.get("createdAt").and_then(Value::as_i64).unwrap_or(now);
            let owner = p.get("ownerUserId").and_then(Value::as_str);
            let creator = p.get("creatorCode").and_then(Value::as_str);
            let _ = tx.execute(
                "INSERT OR REPLACE INTO pads (id, text, text_version, password, created_at, owner_user_id, creator_code)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, text, ver, pw, created, owner, creator],
            );
        }
    }

    if let Some(files) = raw.get("files").and_then(Value::as_array) {
        for f in files {
            let (Some(id), Some(filename), Some(orig), Some(size), Some(mime)) = (
                f.get("id").and_then(Value::as_str),
                f.get("filename").and_then(Value::as_str),
                f.get("originalName").and_then(Value::as_str),
                f.get("size").and_then(Value::as_i64),
                f.get("mimeType").and_then(Value::as_str),
            ) else {
                continue;
            };
            let created = f.get("createdAt").and_then(Value::as_i64).unwrap_or(now);
            let owner = f.get("ownerUserId").and_then(Value::as_str);
            let pad_id = f.get("padId").and_then(Value::as_i64).unwrap_or(1);
            let _ = tx.execute(
                "INSERT OR REPLACE INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, filename, orig, size, mime, created, owner, pad_id],
            );
        }
    }

    if let Some(users) = raw.get("users").and_then(Value::as_array) {
        for u in users {
            let Some(code) = u.get("code").and_then(Value::as_str) else {
                continue;
            };
            let created = u.get("createdAt").and_then(Value::as_i64).unwrap_or(now);
            let _ = tx.execute(
                "INSERT OR REPLACE INTO users (code, created_at) VALUES (?1, ?2)",
                params![code, created],
            );
        }
    }

    if let Some(invites) = raw.get("inviteTokens").and_then(Value::as_array) {
        for t in invites {
            let (Some(token), Some(creator)) = (
                t.get("token").and_then(Value::as_str),
                t.get("creatorCode").and_then(Value::as_str),
            ) else {
                continue;
            };
            let max_uses = t.get("maxUses").and_then(Value::as_i64).unwrap_or(0);
            let use_count = t.get("useCount").and_then(Value::as_i64).unwrap_or(0);
            let expires_at = t.get("expiresAt").and_then(Value::as_i64);
            let created = t.get("createdAt").and_then(Value::as_i64).unwrap_or(now);
            let _ = tx.execute(
                "INSERT OR REPLACE INTO invitations (token, creator_code, max_uses, use_count, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![token, creator, max_uses, use_count, expires_at, created],
            );
        }
    }

    if let Some(grants) = raw.get("accessGrants").and_then(Value::as_array) {
        for g in grants {
            let (Some(tok), Some(grantor), Some(grantee)) = (
                g.get("inviteToken").and_then(Value::as_str),
                g.get("grantorCode").and_then(Value::as_str),
                g.get("granteeCode").and_then(Value::as_str),
            ) else {
                continue;
            };
            let granted = g.get("grantedAt").and_then(Value::as_i64).unwrap_or(now);
            let _ = tx.execute(
                "INSERT INTO access_grants (invite_token, grantor_code, grantee_code, granted_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![tok, grantor, grantee, granted],
            );
        }
    }

    if let Some(revoked) = raw.get("revokedTokens").and_then(Value::as_object) {
        for (token, exp) in revoked {
            if let Some(exp_val) = exp.as_f64() {
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO revoked_tokens (token, expires_at) VALUES (?1, ?2)",
                    params![token, exp_val as i64],
                );
            }
        }
    }

    if let Err(err) = tx.commit() {
        tracing::warn!(error = %err, "Failed to commit store.json migration");
    } else {
        tracing::info!("Migrated store.json data to SQLite");
    }
}
