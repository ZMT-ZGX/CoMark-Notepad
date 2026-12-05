'use strict';

const Database = require('better-sqlite3');
const fs = require('fs');
const logger = require('../utils/logger');
const { SQLITE_FILE, STORE_FILE } = require('../config');

let db: any;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS pads (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  text TEXT NOT NULL DEFAULT '',
  text_version INTEGER NOT NULL DEFAULT 0,
  password TEXT,
  created_at INTEGER NOT NULL,
  owner_user_id TEXT,
  creator_code TEXT,
  title TEXT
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

-- Write-access grants. Bound to user_code (not to a cookie) so an admin can
-- inspect, grant and revoke them server-side, and so they survive a browser
-- restart. expires_at IS NULL means permanent (admin-granted trusted member).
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
CREATE INDEX IF NOT EXISTS idx_files_pad_id
  ON files(pad_id);
CREATE INDEX IF NOT EXISTS idx_write_grants_expires
  ON write_grants(expires_at);

CREATE TABLE IF NOT EXISTS revoked_tokens (
  token TEXT PRIMARY KEY,
  expires_at INTEGER NOT NULL
);

-- Junction of "pad body references file" edges, derived from pads.text and
-- maintained by padFileRefs.ts on the debounced text flush. Lets the TTL
-- sweep answer "is this file referenced?" with an indexed lookup instead of
-- a per-candidate instr() scan over every pad body.
CREATE TABLE IF NOT EXISTS pad_file_refs (
  pad_id INTEGER NOT NULL,
  file_id TEXT NOT NULL,
  PRIMARY KEY (pad_id, file_id)
);
CREATE INDEX IF NOT EXISTS idx_pad_file_refs_file
  ON pad_file_refs(file_id);

-- Full-body snapshots of a pad, written on a throttled schedule after
-- successful text writes (revision-history-and-trash.md §5.1). Deleting a
-- pad physically (trash purge) cascades to its revisions; a soft-deleted
-- pad keeps them so a restore brings back its history untouched.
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

-- Same lifecycle as the FTS rows: a deleted pad leaves no reference edges
-- behind, so files it was the last referent of become TTL-collectable.
CREATE TRIGGER IF NOT EXISTS pad_frd AFTER DELETE ON pads BEGIN
  DELETE FROM pad_file_refs WHERE pad_id = OLD.id;
END;
`;

/**
 * Add a column to an existing table unless it is already present.
 * `CREATE TABLE IF NOT EXISTS` only handles brand-new tables, so schema
 * additions after the first release need an explicit ALTER.
 */
function ensureColumn(table: string, column: string, type: string): void {
  const cols = db.prepare(`PRAGMA table_info(${table})`).all() as any[];
  if (cols.some((c: any) => c.name === column)) return;
  db.exec(`ALTER TABLE ${table} ADD COLUMN ${column} ${type}`);
  logger.info(`Schema migration: added ${table}.${column}`);
}

// ── Integrity ──────────────────────────────────────────────────────
// Verdict of the boot-time check; null until open() has run it.
let integrity: { ok: boolean; detail: string; ms: number } | null = null;

/**
 * PRAGMA quick_check on the database this process is about to serve.
 *
 * quick_check is integrity_check minus the index↔table count verification:
 * the same corruption detection for a fraction of the work. (The full check
 * belongs offline, on the finished snapshot — scripts/sqlite-backup.js.)
 * Cost scales with database size and is paid once per boot.
 */
function checkIntegrity(): { ok: boolean; detail: string; ms: number } {
  const startedAt = Date.now();
  let detail: string;
  try {
    const rows = db.pragma('quick_check') as Array<Record<string, unknown>>;
    detail = rows.map((row) => String(Object.values(row)[0])).join('; ');
  } catch (err) {
    detail = (err as Error).message;
  }
  integrity = { ok: detail === 'ok', detail, ms: Date.now() - startedAt };
  if (!integrity.ok) {
    logger.error(
      { detail, ms: integrity.ms },
      'SQLite integrity check FAILED: the database is damaged. Serving is degraded — ' +
        '/api/health/ready reports 503 and the derived indexes were not rebuilt. ' +
        'Restore the most recent verified backup (docs/DEPLOYMENT.md §5, ' +
        'scripts/restore.sh) rather than keep writing to this database.'
    );
  }
  return integrity;
}

/** The boot-time verdict, or null before the database has been opened. */
function getIntegrity(): { ok: boolean; detail: string; ms: number } | null {
  return integrity;
}

/**
 * Open SQLite database, create schema, migrate from store.json if needed.
 */
function open(): any {
  db = new Database(SQLITE_FILE);
  db.pragma('busy_timeout = 5000');

  // Integrity before anything else touches the file. A damaged database used
  // to be opened, migrated and indexed like a healthy one: the instance came
  // up, /api/health said 200, reads failed at random and every write was a
  // chance to widen the damage. The check also runs BEFORE the pragmas below
  // on purpose: journal_mode rewrites the file header, and on a damaged header
  // it throws — which would turn the degraded mode set up here into a boot
  // failure before any verdict was recorded.
  if (!checkIntegrity().ok) {
    // Degraded, not dead: no schema migration and no derived-index rebuild on
    // a database that cannot be trusted (both would only throw on it), and
    // /api/health/ready answers 503 while every write path refuses (see
    // app.ts and ws/index.ts). Liveness still says the process is up — it is.
    return db;
  }

  db.pragma('journal_mode = WAL');
  db.pragma('foreign_keys = ON');
  // WAL + NORMAL: a commit no longer forces a full fsync (the WAL is only
  // synced at checkpoints). A power loss may lose the most recent commits but
  // cannot corrupt the database — the standard trade for a write-heavy editor
  // where every keystroke commits.
  db.pragma('synchronous = NORMAL');
  // Deliberately NOT set here: a larger page cache, mmap_size or an in-memory
  // temp store. They were measured against the bench (boot / patch / state /
  // search, three runs each) and moved nothing — this instance is a single
  // connection over a small database, so the default 2MB cache plus the OS page
  // cache already cover it — while costing 2–3MB of RSS. See
  // docs/performance-and-data-security-2026-12.md (P5).

  // The per-update FTS trigger was removed in favour of a throttled sync
  // (every keystroke re-tokenized the whole body through the trigram
  // tokenizer). Older databases still carry the trigger, and leaving it in
  // place would defeat the throttle entirely — drop it idempotently.
  db.exec('DROP TRIGGER IF EXISTS pad_au');
  db.exec(SCHEMA);
  // CREATE TABLE IF NOT EXISTS cannot add columns to an existing table, so
  // later additions are applied here. Idempotent — safe on every boot.
  ensureColumn('users', 'display_name', 'TEXT');
  // Soft-delete + revision-throttle columns (revision-history-and-trash.md
  // §5.1). NULL deleted_at = active. last_revision_* live on the pads row so
  // the hot-path throttle check is one indexed meta read, not a second
  // lookup into a state table.
  ensureColumn('pads', 'deleted_at', 'INTEGER');
  ensureColumn('pads', 'last_revision_at', 'INTEGER');
  ensureColumn('pads', 'last_revision_version', 'INTEGER');
  // Explicit title (batch-2026-12-titles-images-drill.md §2). NULL = unnamed,
  // in which case the title is derived from the body's first line.
  ensureColumn('pads', 'title', 'TEXT');

  // Import the legacy JSON store BEFORE the derived indexes are rebuilt. Both
  // rebuilds below are boot-time only; running them on the empty pre-migration
  // table left the file-reference junction without a single edge for imported
  // pads, and the TTL sweep that fires right after listen then deleted every
  // imported attachment older than FILE_TTL_HOURS — referenced or not. (The
  // search index dodged the same fate only because the pad_ai trigger fires on
  // INSERT; the junction has no such trigger.)
  migrateFromJSON();

  reconcileSearchIndex();
  // Lazy require: padFileRefs requires this module back for getDb(), so a
  // top-level require would be a load-order cycle. Bounded by MAX_PADS.
  require('./padFileRefs').rebuildAll();
  logger.info(`SQLite opened: ${SQLITE_FILE}`);

  return db;
}

/**
 * Rebuild the FTS index from the pads table. Runs at boot so the index can
 * never drift from the bodies: the throttled sync defers refreshes, and a
 * crash between a body write and its refresh would otherwise leave stale
 * search results until the pad is edited again. Pads are capped at MAX_PADS,
 * so the rebuild is bounded and cheap. The file-reference junction is rebuilt
 * right after it (see open()) and lives by the same contract.
 */
function reconcileSearchIndex(): void {
  const padCount = db.prepare('SELECT COUNT(*) AS cnt FROM pads').get().cnt;
  if (padCount === 0) return;
  const rebuild = db.transaction(() => {
    db.exec('DELETE FROM pad_search');
    // WHERE deleted_at IS NULL: a soft-deleted pad must NOT re-enter the FTS
    // index on reboot — this is the silent-leak regression point pinned by
    // tests (revision-history-and-trash.md §5.3). The explicit title is
    // indexed with the body: a rename is only findable while its index row
    // says so, and this is where a reboot would otherwise drop it.
    db.exec(
      "INSERT INTO pad_search(id, title, content) SELECT id, COALESCE(title, ''), text FROM pads WHERE deleted_at IS NULL"
    );
  });
  rebuild();
}

/**
 * One-time migration: import store.json data into SQLite.
 * Only runs when the pads table is empty and store.json exists.
 */
function migrateFromJSON() {
  // No store.json — nothing to migrate. A fresh install deliberately starts
  // with zero pads: the legacy always-seeded Pad #1 was public (owner NULL),
  // which on a public deployment made it readable by anyone who registered.
  if (!fs.existsSync(STORE_FILE)) return;

  const padCount = db.prepare('SELECT COUNT(*) as cnt FROM pads').get().cnt;
  if (padCount > 0) return; // Already has data, skip migration

  // Backup store.json before migration for rollback safety
  const backupPath = `${STORE_FILE}.backup.${Date.now()}`;
  try {
    fs.copyFileSync(STORE_FILE, backupPath);
    logger.info(`Backed up store.json to ${backupPath}`);
  } catch (e: any) {
    logger.warn(`Failed to backup store.json: ${e.message}`);
  }

  let raw;
  try {
    raw = JSON.parse(fs.readFileSync(STORE_FILE, 'utf-8'));
  } catch (e: any) {
    logger.warn(`store.json unreadable, skipping migration: ${e.message}`);
    return;
  }

  const migrateInsert = db.transaction((rawData: any) => {
    // Handle old single-pad format: { text, textVersion } → { pads: [{ ... }] }
    let data = rawData;
    if (!data.pads && data.text !== undefined) {
      const oldText = data.text || '';
      const oldVersion = Number.isInteger(data.textVersion) ? data.textVersion : 0;
      data = {
        pads: [
          {
            id: 1,
            text: oldText,
            textVersion: oldVersion,
            password: null,
            createdAt: Date.now(),
            ownerUserId: null,
            creatorCode: null,
          },
        ],
        files: data.files || [],
        users: data.users || [],
        inviteTokens: data.inviteTokens || [],
        accessGrants: data.accessGrants || [],
        revokedTokens: data.revokedTokens || {},
      };
      logger.info('Migrated old single-pad store to multi-pad format (pad #1)');
    }

    // Migrate pads
    const insertPad = db.prepare(
      'INSERT OR REPLACE INTO pads (id, text, text_version, password, created_at, owner_user_id, creator_code) VALUES (?, ?, ?, ?, ?, ?, ?)'
    );
    if (Array.isArray(data.pads)) {
      for (const p of data.pads) {
        insertPad.run(
          p.id,
          p.text || '',
          p.textVersion || 0,
          p.password || null,
          p.createdAt || Date.now(),
          p.ownerUserId || null,
          p.creatorCode || null
        );
      }
    }

    // Migrate files
    const insertFile = db.prepare(
      'INSERT OR REPLACE INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)'
    );
    if (Array.isArray(data.files)) {
      for (const f of data.files) {
        insertFile.run(
          f.id,
          f.filename,
          f.originalName,
          f.size,
          f.mimeType,
          f.createdAt || Date.now(),
          f.ownerUserId || null,
          f.padId ?? 1
        );
      }
    }

    // Migrate users
    const insertUser = db.prepare('INSERT OR REPLACE INTO users (code, created_at) VALUES (?, ?)');
    if (Array.isArray(data.users)) {
      for (const u of data.users) {
        insertUser.run(u.code, u.createdAt || Date.now());
      }
    }

    // Migrate invitations
    const insertInvite = db.prepare(
      'INSERT OR REPLACE INTO invitations (token, creator_code, max_uses, use_count, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?)'
    );
    if (Array.isArray(data.inviteTokens)) {
      for (const t of data.inviteTokens) {
        insertInvite.run(
          t.token,
          t.creatorCode,
          t.maxUses || 0,
          t.useCount || 0,
          t.expiresAt || null,
          t.createdAt || Date.now()
        );
      }
    }

    // Migrate access grants
    const insertGrant = db.prepare(
      'INSERT INTO access_grants (invite_token, grantor_code, grantee_code, granted_at) VALUES (?, ?, ?, ?)'
    );
    if (Array.isArray(data.accessGrants)) {
      for (const g of data.accessGrants) {
        insertGrant.run(g.inviteToken, g.grantorCode, g.granteeCode, g.grantedAt || Date.now());
      }
    }

    // Migrate revoked tokens
    const insertRevoked = db.prepare(
      'INSERT OR REPLACE INTO revoked_tokens (token, expires_at) VALUES (?, ?)'
    );
    if (data.revokedTokens && typeof data.revokedTokens === 'object') {
      for (const [token, expiresAt] of Object.entries(data.revokedTokens)) {
        insertRevoked.run(token, expiresAt);
      }
    }
  });

  migrateInsert(raw);
  logger.info('Migrated store.json data to SQLite');
}

/**
 * Close the database connection.
 */
function close(): void {
  if (db) {
    db.close();
    db = null;
    logger.info('SQLite closed');
  }
}

/**
 * Get the raw database handle.
 */
function getDb(): any {
  return db;
}

// Statement cache: db.prepare() recompiles SQL on every call, which is pure
// overhead for statements that run per keystroke or per request. Prepare once
// per SQL text per database handle and reuse — the same pattern as the search
// snippet statements in db/pads.ts. Call it lazily inside functions, never at
// module top level: getDb() is null until open().
let prepared: { db: any; bySql: Map<string, any> } | null = null;

function prepareCached(sql: string): any {
  if (!db) {
    throw new Error('SQLite database not initialized');
  }
  if (!prepared || prepared.db !== db) {
    prepared = { db, bySql: new Map() };
  }
  let stmt = prepared.bySql.get(sql);
  if (!stmt) {
    stmt = db.prepare(sql);
    prepared.bySql.set(sql, stmt);
  }
  return stmt;
}

/**
 * Load all data from SQLite into a plain object (for backward-compat getStore()).
 */
function getStoreSnapshot() {
  const pads = db.prepare('SELECT * FROM pads ORDER BY id').all().map(rowToPad);
  const files = db.prepare('SELECT * FROM files ORDER BY created_at DESC').all().map(rowToFile);
  const users = db.prepare('SELECT * FROM users').all().map(rowToUser);
  const inviteTokens = db.prepare('SELECT * FROM invitations').all().map(rowToInvitation);
  const accessGrants = db.prepare('SELECT * FROM access_grants').all().map(rowToGrant);
  const revokedTokens: Record<string, number> = {};
  for (const row of db.prepare('SELECT token, expires_at FROM revoked_tokens').all()) {
    revokedTokens[row.token] = row.expires_at;
  }
  return { pads, files, users, inviteTokens, accessGrants, revokedTokens };
}

// ── Row → Object mappers ──────────────────────────────────────────

function rowToPad(row: any) {
  return {
    id: row.id,
    text: row.text,
    textVersion: row.text_version,
    password: row.password ?? null,
    createdAt: row.created_at,
    ownerUserId: row.owner_user_id ?? null,
    creatorCode: row.creator_code ?? null,
  };
}

function rowToFile(row: any) {
  return {
    id: row.id,
    filename: row.filename,
    originalName: row.original_name,
    size: row.size,
    mimeType: row.mime_type,
    createdAt: row.created_at,
    ownerUserId: row.owner_user_id ?? null,
    padId: row.pad_id,
  };
}

function rowToUser(row: any) {
  return { code: row.code, createdAt: row.created_at, displayName: row.display_name ?? null };
}

function rowToInvitation(row: any) {
  return {
    token: row.token,
    creatorCode: row.creator_code,
    maxUses: row.max_uses,
    useCount: row.use_count,
    expiresAt: row.expires_at ?? null,
    createdAt: row.created_at,
  };
}

function rowToGrant(row: any) {
  return {
    inviteToken: row.invite_token,
    grantorCode: row.grantor_code,
    granteeCode: row.grantee_code,
    grantedAt: row.granted_at,
  };
}

module.exports = {
  open,
  close,
  getDb,
  prepareCached,
  getStoreSnapshot,
  getIntegrity,
  rowToUser,
};
