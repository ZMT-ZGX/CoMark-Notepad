'use strict';

const sqlite = require('./sqlite');

import type { FileInfo } from '../types';

const FILE_SELECT_COLS =
  'id, filename, original_name AS originalName, size, mime_type AS mimeType, created_at AS createdAt, owner_user_id AS ownerUserId, pad_id AS padId';

function findById(id: string): FileInfo | undefined {
  // Runs on every file access check (download / delete / convert / list
  // gating) — keep it compiled once.
  return sqlite.prepareCached(`SELECT ${FILE_SELECT_COLS} FROM files WHERE id = ?`).get(id) as
    FileInfo | undefined;
}

// Targeted lookups through idx_files_pad_created(pad_id, created_at DESC),
// returning camelCase FileInfo directly from SQLite to skip per-row mapping.
function findByPadId(padId: number): FileInfo[] {
  return sqlite
    .prepareCached(
      `SELECT ${FILE_SELECT_COLS} FROM files WHERE pad_id = ? ORDER BY created_at DESC`
    )
    .all(padId) as FileInfo[];
}

// The statement cache is keyed by SQL text, so the IN-list form compiles once
// per distinct list length — bounded by MAX_PADS, the ceiling on pad ids.
function findByPadIds(padIds: number[]): FileInfo[] {
  if (padIds.length === 0) return [];
  const placeholders = padIds.map(() => '?').join(',');
  return sqlite
    .prepareCached(
      `SELECT ${FILE_SELECT_COLS} FROM files WHERE pad_id IN (${placeholders}) ORDER BY created_at DESC`
    )
    .all(...padIds) as FileInfo[];
}

// Rows with no pad attribution (pre-multi-pad uploads). `pad_id` is NOT NULL
// DEFAULT 1 today, so this is normally empty; it exists for the null-padId
// visibility branch in getState, which must keep working should such rows
// ever be present.
function findWithoutPad(): FileInfo[] {
  return sqlite
    .prepareCached(
      `SELECT ${FILE_SELECT_COLS} FROM files WHERE pad_id IS NULL ORDER BY created_at DESC`
    )
    .all() as FileInfo[];
}

// Metadata-only count.
function count(): number {
  return sqlite.prepareCached('SELECT COUNT(*) FROM files').pluck().get() as number;
}

function create(fileInfo: FileInfo): FileInfo {
  sqlite
    .prepareCached(
      'INSERT INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)'
    )
    .run(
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
  sqlite.prepareCached('DELETE FROM files WHERE id = ?').run(id);
}

function removeMany(ids: string[]): void {
  if (!ids || ids.length === 0) return;
  const db = sqlite.getDb();
  const CHUNK_SIZE = 500;
  const run = db.transaction((allIds: string[]) => {
    for (let i = 0; i < allIds.length; i += CHUNK_SIZE) {
      const chunk = allIds.slice(i, i + CHUNK_SIZE);
      const placeholders = chunk.map(() => '?').join(',');
      db.prepare(`DELETE FROM files WHERE id IN (${placeholders})`).run(...chunk);
    }
  });
  run(ids);
}

function findExpired(ttlMs: number): FileInfo[] {
  const cutoff = Date.now() - ttlMs;
  return sqlite
    .prepareCached(
      `SELECT ${FILE_SELECT_COLS} FROM files
       WHERE created_at < ?
         AND id NOT IN (SELECT file_id FROM pad_file_refs)`
    )
    .all(cutoff) as FileInfo[];
}

function removeExpired(ttlMs: number): FileInfo[] {
  const expired = findExpired(ttlMs);
  if (expired.length === 0) return [];
  const expiredIds = expired.map((f: FileInfo) => f.id);
  removeMany(expiredIds);
  return expired;
}

// Total bytes currently held on disk. Passing `ownerUserId` narrows the sum
// to a single account; otherwise it is the instance-wide total. Backs the
// aggregate storage caps, so it must count committed rows only.
function sumBytes(ownerUserId?: string | null): number {
  const row = ownerUserId
    ? sqlite
        .prepareCached('SELECT COALESCE(SUM(size), 0) AS total FROM files WHERE owner_user_id = ?')
        .get(ownerUserId)
    : sqlite.prepareCached('SELECT COALESCE(SUM(size), 0) AS total FROM files').get();
  return Number(row.total) || 0;
}

module.exports = {
  findById,
  findByPadId,
  findByPadIds,
  findWithoutPad,
  count,
  create,
  sumBytes,
  remove,
  removeMany,
  removeExpired,
};
