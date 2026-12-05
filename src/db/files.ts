'use strict';

const sqlite = require('./sqlite');

import type { FileInfo } from '../types';

function findById(id: string): FileInfo | undefined {
  // Runs on every file access check (download / delete / convert / list
  // gating) — keep it compiled once.
  const row = sqlite.prepareCached('SELECT * FROM files WHERE id = ?').get(id);
  return row ? rowToFile(row) : undefined;
}

function findAll(): FileInfo[] {
  const db = sqlite.getDb();
  return db.prepare('SELECT * FROM files ORDER BY created_at DESC').all().map(rowToFile);
}

// Targeted lookups. `findAll()` materializes every row of a table that grows
// with every upload — and /api/state, which every client re-pulls on each pad
// event, used to pay for all of them just to filter most back out. These read
// only the rows a caller can actually use, through idx_files_pad_id. Ordering
// matches findAll() (created_at DESC).
function findByPadId(padId: number): FileInfo[] {
  return sqlite
    .prepareCached('SELECT * FROM files WHERE pad_id = ? ORDER BY created_at DESC')
    .all(padId)
    .map(rowToFile);
}

// The statement cache is keyed by SQL text, so the IN-list form compiles once
// per distinct list length — bounded by MAX_PADS, the ceiling on pad ids.
function findByPadIds(padIds: number[]): FileInfo[] {
  if (padIds.length === 0) return [];
  const db = sqlite.getDb();
  const placeholders = padIds.map(() => '?').join(',');
  return db
    .prepare(`SELECT * FROM files WHERE pad_id IN (${placeholders}) ORDER BY created_at DESC`)
    .all(...padIds)
    .map(rowToFile);
}

// Rows with no pad attribution (pre-multi-pad uploads). `pad_id` is NOT NULL
// DEFAULT 1 today, so this is normally empty; it exists for the null-padId
// visibility branch in getState, which must keep working should such rows
// ever be present.
function findWithoutPad(): FileInfo[] {
  return sqlite
    .prepareCached('SELECT * FROM files WHERE pad_id IS NULL ORDER BY created_at DESC')
    .all()
    .map(rowToFile);
}

// Metadata-only count. Callers that just need a total (health check, pad
// listing) must use this instead of findAll().length — findAll() materializes
// every row and maps it through rowToFile.
function count(): number {
  const db = sqlite.getDb();
  return db.prepare('SELECT COUNT(*) AS cnt FROM files').get().cnt;
}

function create(fileInfo: FileInfo): FileInfo {
  const db = sqlite.getDb();
  db.prepare(
    'INSERT INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)'
  ).run(
    fileInfo.id,
    fileInfo.filename,
    fileInfo.originalName,
    fileInfo.size,
    fileInfo.mimeType,
    fileInfo.createdAt || Date.now(),
    fileInfo.ownerUserId || null,
    fileInfo.padId ?? 1
  );
  return fileInfo;
}

function remove(id: string): void {
  const db = sqlite.getDb();
  db.prepare('DELETE FROM files WHERE id = ?').run(id);
}

function removeByPadId(padId: number): void {
  const db = sqlite.getDb();
  db.prepare('DELETE FROM files WHERE pad_id = ?').run(padId);
}

function removeMany(ids: string[]): void {
  if (!ids || ids.length === 0) return;
  const db = sqlite.getDb();
  const placeholders = ids.map(() => '?').join(',');
  db.prepare(`DELETE FROM files WHERE id IN (${placeholders})`).run(...ids);
}

// A file whose lifetime has expired is only collectable when NO pad body
// links to it. Pad text can embed `/api/files/<id>` references (manual
// Markdown image/link syntax), and deleting a referenced file would leave a
// permanently broken image or link behind — the attachment outlives the TTL
// as long as some pad still uses it.
//
// The reference check reads the pad_file_refs junction (pad_id ↔ file_id),
// maintained by padFileRefs.ts on the debounced text flush and rebuilt at
// boot — the same derived-index contract as the search index. It replaced a
// per-expired-candidate `instr()` scan over every pad body, which blocked
// the event loop for seconds per hourly sweep once bodies and files
// accumulated. Callers must drain the pending flush first (server.ts does)
// so the junction always reflects the current bodies.
//
// The needle contract is unchanged: the bare `files/<id>` substring, which
// errs in the safe direction — a file is kept longer than strictly needed,
// never deleted while referenced (see padFileRefs.ts for the exact
// extraction semantics).
function findExpired(ttlMs: number): FileInfo[] {
  const db = sqlite.getDb();
  const cutoff = Date.now() - ttlMs;
  return db
    .prepare(
      `SELECT * FROM files
       WHERE created_at < ?
         AND id NOT IN (SELECT file_id FROM pad_file_refs)`
    )
    .all(cutoff)
    .map(rowToFile);
}

function removeExpired(ttlMs: number): FileInfo[] {
  const expired = findExpired(ttlMs);
  if (expired.length === 0) return [];
  const expiredIds = expired.map((f: FileInfo) => f.id);
  removeMany(expiredIds);
  return expired;
}

function rowToFile(row: any): FileInfo {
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

// Total bytes currently held on disk. Passing `ownerUserId` narrows the sum
// to a single account; otherwise it is the instance-wide total. Backs the
// aggregate storage caps, so it must count committed rows only.
function sumBytes(ownerUserId?: string | null): number {
  const db = sqlite.getDb();
  const row = ownerUserId
    ? db
        .prepare('SELECT COALESCE(SUM(size), 0) AS total FROM files WHERE owner_user_id = ?')
        .get(ownerUserId)
    : db.prepare('SELECT COALESCE(SUM(size), 0) AS total FROM files').get();
  return Number(row.total) || 0;
}

module.exports = {
  findById,
  findAll,
  findByPadId,
  findByPadIds,
  findWithoutPad,
  count,
  create,
  sumBytes,
  remove,
  removeByPadId,
  removeMany,
  findExpired,
  removeExpired,
};
