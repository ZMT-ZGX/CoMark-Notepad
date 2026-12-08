'use strict';

const sqlite = require('./sqlite');
const { FTS_SYNC_DEBOUNCE_MS } = require('../config');
const logger = require('../utils/logger');
const padFileRefs = require('./padFileRefs');

import type { Pad, SearchRow } from '../types';

// ── Per-pad body cache ────────────────────────────────────────────────
// The WS patch path re-reads the full body from SQLite on every keystroke
// purely to have a patch base — but that base necessarily equals the body the
// previous updateText() wrote. Keep the latest body of each pad in memory and
// invalidate on every write; pads are capped at MAX_PADS, so the cache is
// bounded (≈ MAX_PADS × body size). The row is the source of truth and the
// cache is transparent to a SIGKILL: a fresh process rebuilds it from SQLite
// on first read. Callers always receive a shallow copy, never the cached
// object itself (the text string is shared — strings are immutable).
const bodyCache = new Map<number, Pad>();
let cacheDb: any = null;

function syncBodyCacheHandle(): void {
  const current = sqlite.getDb();
  if (cacheDb !== current) {
    bodyCache.clear();
    cacheDb = current;
  }
}

function findById(id: number): Pad | undefined {
  syncBodyCacheHandle();
  const hit = bodyCache.get(id);
  if (hit) return { ...hit };
  const row = sqlite
    .prepareCached('SELECT * FROM pads WHERE id = ? AND deleted_at IS NULL')
    .get(id);
  if (!row) return undefined;
  const pad = rowToPad(row);
  bodyCache.set(id, pad);
  return { ...pad };
}

const META_COLUMNS =
  'id, password, created_at, owner_user_id, creator_code, text_version, deleted_at, last_revision_at, last_revision_version, title, folder, tags, pinned';

function findByIdMeta(id: number): Pad | undefined {
  syncBodyCacheHandle();
  const hit = bodyCache.get(id);
  if (hit) return { ...hit, text: '' };
  const row = sqlite
    .prepareCached(`SELECT ${META_COLUMNS} FROM pads WHERE id = ? AND deleted_at IS NULL`)
    .get(id);
  return row ? rowToPad(row) : undefined;
}

function findAllMeta(): Pad[] {
  return sqlite
    .prepareCached(`SELECT ${META_COLUMNS} FROM pads WHERE deleted_at IS NULL ORDER BY id`)
    .all()
    .map(rowToPad);
}

// The start of each body, for callers that must derive a pad's title: the
// label comes from the first line, so a short prefix is all they need — never
// the whole body. That prefix is CONTENT: hand it out only through the
// reveal rule in padService (a locked pad's title stays hidden until unlock).
function findAllMetaWithHead(): Pad[] {
  return sqlite
    .prepareCached(
      `SELECT ${META_COLUMNS}, CASE WHEN title IS NULL THEN substr(text, 1, 400) END AS head FROM pads WHERE deleted_at IS NULL ORDER BY id`
    )
    .all()
    .map(rowToPad);
}

// Live pads only. This backs the MAX_PADS ceiling, and a trashed pad is
// already on a timer (TRASH_TTL_DAYS) — counting it would let a user lock
// themselves out of creating pads for as long as the trash retention.
function count(): number {
  return sqlite.prepareCached('SELECT COUNT(*) AS cnt FROM pads WHERE deleted_at IS NULL').get()
    .cnt;
}

function create(
  pad: Partial<Pad> & { ownerUserId?: string | null; creatorCode?: string | null }
): Pad | undefined {
  const db = sqlite.getDb();
  const createdAt = Date.now();

  const result = db
    .prepare(
      'INSERT INTO pads (id, text, text_version, password, created_at, owner_user_id, creator_code) VALUES (NULL, ?, 0, ?, ?, ?, ?)'
    )
    .run('', null, createdAt, pad.ownerUserId || null, pad.creatorCode || null);

  return findById(Number(result.lastInsertRowid));
}

function updateText(id: number, text: string): Pad | null {
  // RETURNING reads back only the scalar columns. The caller already knows the
  // body it just wrote, so re-selecting the whole row would drag up to 100KB
  // back out of SQLite on every keystroke purely to learn the new version.
  const row = sqlite
    .prepareCached(
      `UPDATE pads SET text = ?, text_version = text_version + 1 WHERE id = ? AND deleted_at IS NULL
       RETURNING ${META_COLUMNS}`
    )
    .get(text, id);
  if (!row) return null;
  scheduleSearchSync(id, text);
  const updated = { ...rowToPad(row), text, textVersion: row.text_version };
  // The cache entry is a separate object: a caller holding `updated` must not
  // be able to mutate what findById() hands out later.
  bodyCache.set(id, { ...updated });
  return updated;
}

// ── Throttled derived-index sync (FTS + file references) ─────────────
// The pads row is written synchronously on every edit (durability is
// unchanged), but refreshing the trigram index used to ride along via an
// UPDATE trigger — one full re-tokenize of the whole body per keystroke. The
// refresh is now deferred per pad: the first edit schedules a sync, further
// edits inside the window only overwrite the pending body, and one UPDATE
// runs when the window closes. A crash before the flush is repaired by the
// boot-time reconcileSearchIndex(). The pad_file_refs junction rides the
// same flush (padFileRefs.refresh) so the TTL sweep reads edges that match
// the current bodies.

// Pending bodies, one entry per dirty pad. Kept outside the timer so
// flushSearchSync() can drain synchronously on shutdown.
const pendingSearchSync = new Map<number, string>();
let searchSyncTimer: ReturnType<typeof setTimeout> | null = null;
let searchSyncRetryCount = 0;

function scheduleSearchSync(id: number, text: string): void {
  pendingSearchSync.set(id, text);
  if (searchSyncTimer) return;
  searchSyncTimer = setTimeout(() => flushSearchSync(false), FTS_SYNC_DEBOUNCE_MS);
  searchSyncTimer.unref?.();
}

function flushSearchSync(fromRetry = false): boolean {
  searchSyncTimer = null;
  if (pendingSearchSync.size === 0) {
    searchSyncRetryCount = 0;
    return true;
  }
  const entries = Array.from(pendingSearchSync);
  pendingSearchSync.clear();
  return writeSearchEntries(entries, fromRetry ? searchSyncRetryCount : 0);
}

/**
 * Apply the deferred FTS + reference refreshes safely. Always verifies the pad
 * is still present and active in `pads` before updating derived indexes so
 * stale retries or deletes can never resurrect `pad_file_refs` or overwrite
 * newer content. Retries once via the single tracked `searchSyncTimer`.
 */
function writeSearchEntries(entries: [number, string][], attempt: number): boolean {
  try {
    const db = sqlite.getDb();
    const readActive = db.prepare('SELECT text FROM pads WHERE id = ? AND deleted_at IS NULL');
    const update = db.prepare('UPDATE pad_search SET content = ? WHERE id = ?');
    const batch = db.transaction((rows: [number, string][]) => {
      const refLengths = padFileRefs.fileIdLengths(db);
      for (const [id, fallbackText] of rows) {
        const current = readActive.get(id) as { text?: string } | undefined;
        if (!current) continue;
        const latestText = typeof current.text === 'string' ? current.text : fallbackText;
        update.run(latestText, id);
        padFileRefs.refresh(id, latestText, refLengths);
      }
    });
    batch(entries);
    searchSyncRetryCount = 0;
    return true;
  } catch (err) {
    if (attempt < 1) {
      for (const [id, text] of entries) {
        if (!pendingSearchSync.has(id)) pendingSearchSync.set(id, text);
      }
      searchSyncRetryCount = attempt + 1;
      if (!searchSyncTimer) {
        searchSyncTimer = setTimeout(() => flushSearchSync(true), FTS_SYNC_DEBOUNCE_MS);
        searchSyncTimer.unref?.();
      }
      return false;
    }
    searchSyncRetryCount = 0;
    logger.error(
      { err, pads: entries.length },
      'Derived-index refresh failed after retry; rebuilt at next boot'
    );
    return false;
  }
}

/**
 * Synchronously flush any pending derived-index refreshes ("now", as opposed
 * to the debounced flush). Returns true when pending entries flushed cleanly.
 */
function flushSearchSyncNow(): boolean {
  if (searchSyncTimer) {
    clearTimeout(searchSyncTimer);
    searchSyncTimer = null;
  }
  return flushSearchSync(false);
}

function updatePassword(
  id: number,
  passwordHash: string | null,
  expectedPasswordHash?: string | null
): Pad | null {
  const result =
    expectedPasswordHash !== undefined
      ? sqlite
          .prepareCached(
            'UPDATE pads SET password = ? WHERE id = ? AND deleted_at IS NULL AND password IS ?'
          )
          .run(passwordHash, id, expectedPasswordHash)
      : sqlite
          .prepareCached('UPDATE pads SET password = ? WHERE id = ? AND deleted_at IS NULL')
          .run(passwordHash, id);
  if (result.changes === 0) return null;
  // The cached body carries the old password hash — drop it so findById
  // re-reads the row instead of answering from the stale entry.
  bodyCache.delete(id);
  return findById(id) || null;
}

/**
 * Set (null clears) a pad's explicit title and keep the search index in step,
 * as one transaction: the FTS row is what makes the title findable, and a
 * title stored without its index entry would be a rename that search ignores
 * until the next reboot. The throttled content sync never touches `title`, so
 * this is the only writer. Null for a pad that is missing or in the trash.
 */
function updateTitle(id: number, title: string | null): Pad | null {
  return updateMeta(id, { title });
}

function updateMeta(
  id: number,
  patch: { title?: string | null; folder?: string | null; tags?: string[]; pinned?: boolean }
): Pad | null {
  const sets: string[] = [];
  const params: Array<string | number | null> = [];
  if (Object.prototype.hasOwnProperty.call(patch, 'title')) {
    sets.push('title = ?');
    params.push(patch.title ?? null);
  }
  if (Object.prototype.hasOwnProperty.call(patch, 'folder')) {
    sets.push('folder = ?');
    params.push(patch.folder ?? null);
  }
  if (Object.prototype.hasOwnProperty.call(patch, 'tags')) {
    const serialized = patch.tags && patch.tags.length > 0 ? JSON.stringify(patch.tags) : null;
    sets.push('tags = ?');
    params.push(serialized);
  }
  if (Object.prototype.hasOwnProperty.call(patch, 'pinned')) {
    sets.push('pinned = ?');
    params.push(patch.pinned ? 1 : 0);
  }
  if (sets.length === 0) return findByIdMeta(id) ?? null;

  const db = sqlite.getDb();
  let updated = false;
  const run = db.transaction(() => {
    const row = sqlite
      .prepareCached(
        `UPDATE pads SET ${sets.join(', ')} WHERE id = ? AND deleted_at IS NULL RETURNING id`
      )
      .get(...params, id);
    if (!row) return;
    if (Object.prototype.hasOwnProperty.call(patch, 'title')) {
      sqlite
        .prepareCached("UPDATE pad_search SET title = COALESCE(?, '') WHERE id = ?")
        .run(patch.title ?? null, id);
    }
    updated = true;
  });
  run();
  if (!updated) return null;
  const hit = bodyCache.get(id);
  if (hit) {
    if (Object.prototype.hasOwnProperty.call(patch, 'title')) hit.title = patch.title ?? null;
    if (Object.prototype.hasOwnProperty.call(patch, 'folder')) hit.folder = patch.folder ?? null;
    if (Object.prototype.hasOwnProperty.call(patch, 'tags'))
      hit.tags = patch.tags ? [...patch.tags] : [];
    if (Object.prototype.hasOwnProperty.call(patch, 'pinned')) hit.pinned = Boolean(patch.pinned);
  }
  return findByIdMeta(id) ?? null;
}

function remove(id: number): void {
  pendingSearchSync.delete(id);
  bodyCache.delete(id);
  sqlite.prepareCached('DELETE FROM pads WHERE id = ?').run(id);
}

/**
 * Atomically purge a trashed pad and all of its file rows inside one SQLite
 * transaction. Aborts with `purged: false` if the pad was restored concurrently
 * (deleted_at IS NULL) or already removed, preventing TTL sweep TOCTOU loss.
 */
function purgeTrashedPad(id: number): {
  purged: boolean;
  files: Array<{ id: string; filename: string }>;
} {
  const db = sqlite.getDb();
  let files: Array<{ id: string; filename: string }> = [];
  let purged = false;
  const run = db.transaction(() => {
    const delPad = db.prepare('DELETE FROM pads WHERE id = ? AND deleted_at IS NOT NULL').run(id);
    if (delPad.changes === 0) return;
    files = db.prepare('SELECT id, filename FROM files WHERE pad_id = ?').all(id);
    if (files.length > 0) {
      db.prepare('DELETE FROM files WHERE pad_id = ?').run(id);
    }
    purged = true;
  });
  run();
  if (purged) {
    pendingSearchSync.delete(id);
    bodyCache.delete(id);
  }
  return { purged, files };
}

// ── Soft delete / trash (revision-history-and-trash.md §5.3) ────────
//
// A soft delete flips `deleted_at` and removes the FTS row. The pad_ad /
// pad_frd triggers only fire on physical DELETE, so file-reference edges and
// revisions survive a soft delete by construction (attachments stay frozen
// for a possible restore; history is preserved). The FTS row MUST be removed
// explicitly — nothing else does it, and a missed row means the trashed body
// stays searchable (silent data leak).

function softDeletePad(id: number, deletedAt: number): boolean {
  const db = sqlite.getDb();
  const run = db.transaction(() => {
    const result = db
      .prepare('UPDATE pads SET deleted_at = ? WHERE id = ? AND deleted_at IS NULL')
      .run(deletedAt, id);
    if (result.changes === 0) return false;
    db.prepare('DELETE FROM pad_search WHERE id = ?').run(id);
    return true;
  });
  const ok = run();
  // A trashed pad must vanish from every cache-backed read too; the entry is
  // rebuilt from scratch if the pad is ever restored.
  pendingSearchSync.delete(id);
  bodyCache.delete(id);
  return ok;
}

function restorePad(id: number): Pad | null {
  const db = sqlite.getDb();
  let restored: Pad | null = null;
  const run = db.transaction(() => {
    const row = db
      .prepare('UPDATE pads SET deleted_at = NULL WHERE id = ? AND deleted_at IS NOT NULL')
      .run(id);
    if (row.changes === 0) return;
    // Re-enter the FTS index. Reads the body inline: restores are rare and
    // user-initiated, unlike the per-keystroke paths this module optimizes.
    const pad = db.prepare('SELECT * FROM pads WHERE id = ?').get(id);
    db.prepare('INSERT INTO pad_search(id, title, content) VALUES (?, ?, ?)').run(
      id,
      pad.title ?? '',
      pad.text
    );
    restored = rowToPad(pad);
  });
  run();
  if (restored) bodyCache.delete(id);
  return restored;
}

// Trash lookups deliberately bypass the `deleted_at IS NULL` filter — they
// exist to see the trash. charCount rides along for the trash list UI, and so
// does the head of the body: a trashed pad is identified by its title, which
// may be a derived one.
const TRASH_META_COLUMNS = `${META_COLUMNS}, LENGTH(text) AS char_count, substr(text, 1, 400) AS head`;

function trashRowToPad(row: any): Pad & { charCount: number } {
  return { ...rowToPad(row), charCount: row.char_count ?? 0 };
}

function findTrashPadMetaById(id: number): (Pad & { charCount: number }) | undefined {
  const row = sqlite.prepareCached(`SELECT ${TRASH_META_COLUMNS} FROM pads WHERE id = ?`).get(id);
  return row ? trashRowToPad(row) : undefined;
}

function listTrashMeta(): Array<Pad & { charCount: number }> {
  return sqlite
    .prepareCached(
      `SELECT ${TRASH_META_COLUMNS} FROM pads WHERE deleted_at IS NOT NULL ORDER BY deleted_at DESC`
    )
    .all()
    .map(trashRowToPad);
}

function findExpiredTrash(ttlMs: number): Array<{ id: number }> {
  return sqlite
    .prepareCached('SELECT id FROM pads WHERE deleted_at IS NOT NULL AND deleted_at <= ?')
    .all(Date.now() - ttlMs);
}

/**
 * Bring the per-pad bodyCache entry in line with revision bookkeeping that has
 * just been COMMITTED to the pads row. The cached pad feeds the next throttle
 * decision, and a stale `lastRevisionAt` would re-fire the (time-based) trigger
 * one write early for every snapshot taken.
 *
 * Cache only, on purpose: the UPDATE itself lives inside the snapshot
 * transaction (db/revisions.ts writeSnapshot) and this runs after it commits.
 * Patching the cache inside the transaction meant a failed COMMIT left the
 * in-memory throttle ahead of what was stored — and the snapshot that failed
 * to save was never retried.
 */
function syncRevisionMetaCache(
  id: number,
  lastRevisionAt: number,
  lastRevisionVersion: number
): void {
  const hit = bodyCache.get(id);
  if (hit) {
    hit.lastRevisionAt = lastRevisionAt;
    hit.lastRevisionVersion = lastRevisionVersion;
  }
}

// Relevance cap on search results. It is applied in SQL TOGETHER with the
// caller's pad-id filter, which is the whole point: capping first and
// filtering by permission afterwards returned nothing whenever twenty
// better-ranked pads belonged to someone else — a user's own pads became
// unfindable for any common term on a multi-user instance.
const SEARCH_RESULT_LIMIT = 20;

/**
 * Full-text search via FTS5 (trigram tokenizer), restricted to `padIds` (the
 * pads the caller may read). Returns padId + content (truncated to 200 chars),
 * best match first. `shortTokens` are the sub-3-char tokens of a mixed query;
 * they cannot be expressed by the trigram index, so they ride along as LIKE
 * terms — inside the same query, so the cap stays exact for mixed queries too.
 */
function searchPads(matchQuery: string, padIds: number[], shortTokens: string[] = []): SearchRow[] {
  if (padIds.length === 0) return [];
  const db = sqlite.getDb();
  const idFilter = padIds.map(() => '?').join(',');
  const short = likeConstraints(shortTokens, '');
  const where = ['pad_search MATCH ?', `id IN (${idFilter})`, short.where]
    .filter(Boolean)
    .join(' AND ');
  // Dynamic IN / variable LIKE clauses use db.prepare directly instead of
  // prepareCached so variable query shapes never bloat the statement cache.
  return db
    .prepare(
      `SELECT id, substr(content, 1, 200) AS content,
              snippet(pad_search, 2, '${SNIPPET_MARK_OPEN}', '${SNIPPET_MARK_CLOSE}', '…', 32) AS snippet
       FROM pad_search
       WHERE ${where}
       ORDER BY bm25(pad_search, 1.0, 8.0, 1.0)
       LIMIT ${SEARCH_RESULT_LIMIT}`
    )
    .all(matchQuery, ...padIds, ...short.params) as SearchRow[];
}

const SNIPPET_MARK_OPEN = '\uE000';
const SNIPPET_MARK_CLOSE = '\uE001';

// ── Substring search for short tokens (LIKE path) ───────────────────
// The trigram tokenizer cannot represent tokens shorter than three unicode
// characters: a 2-char CJK query ("架构") matches nothing under MATCH, and
// FTS5 prefix queries ("tok*") are silently empty under trigram as well
// (verified against the bundled SQLite). Tokens ≥3 chars already get substring
// semantics for free — a trigram phrase "arch" is the trigram sequence of
// "architecture". For the short ones we scan pad_search with LIKE instead:
// the table is bounded by MAX_PADS, so a full scan is negligible, and SQLite
// LIKE is case-insensitive for ASCII just like the trigram tokenizer.

function escapeLike(token: string): string {
  return token.replace(/[\\%_]/g, (c) => `\\${c}`);
}

// One constraint per short token, ANDed: `(content LIKE %tok% OR title LIKE
// %tok%)`, with ESCAPE so user input cannot inject % or _ wildcards. The
// title column is searched too: a two-character title ("周会") can only be
// found this way, since neither it nor the query is expressible by the
// trigram index. `prefix` qualifies the FTS columns when the query joins
// other tables.
function likeConstraints(tokens: string[], prefix = ''): { where: string; params: string[] } {
  const params: string[] = [];
  const clauses = tokens.map((t) => {
    const pattern = `%${escapeLike(t)}%`;
    params.push(pattern, pattern);
    return `(${prefix}content LIKE ? ESCAPE '\\' OR ${prefix}title LIKE ? ESCAPE '\\')`;
  });
  return { where: clauses.join(' AND '), params };
}

/**
 * Short-token (1–2 unicode chars) substring search over `pad_search` titles
 * and bodies, restricted to `padIds`. No relevance ranking — LIKE has none —
 * but the caller's pad-id filter still precedes the cap (see
 * SEARCH_RESULT_LIMIT).
 */
function searchPadsLike(tokens: string[], padIds: number[]): SearchRow[] {
  if (tokens.length === 0 || padIds.length === 0) return [];
  const db = sqlite.getDb();
  const { where, params } = likeConstraints(tokens, '');
  const idFilter = padIds.map(() => '?').join(',');
  const rows = db
    .prepare(
      `SELECT id, content
       FROM pad_search
       WHERE id IN (${idFilter}) AND ${where}
       LIMIT ${SEARCH_RESULT_LIMIT}`
    )
    .all(...padIds, ...params) as Array<{ id: number; content: string }>;
  return rows.map((row) => ({
    id: row.id,
    content: row.content.slice(0, 200),
    snippet: likeSnippet(row.content, tokens),
  }));
}

// Manual snippet builder for LIKE-path hits — FTS5's snippet() only works on
// MATCH queries. Wraps the first token occurrence in the same private-use
// delimiters the FTS path uses, so the client's escape-then-restore pipeline
// treats both paths identically.
const LIKE_SNIPPET_RADIUS = 40;

function likeSnippet(content: string, tokens: string[]): string {
  const lower = content.toLowerCase();
  let at = -1;
  let token: string | null = null;
  for (const t of tokens) {
    const idx = lower.indexOf(t.toLowerCase());
    if (idx !== -1 && (at === -1 || idx < at)) {
      at = idx;
      token = t;
    }
  }
  if (at === -1) return content.slice(0, 200);
  const start = Math.max(0, at - LIKE_SNIPPET_RADIUS);
  const end = Math.min(content.length, at + token!.length + LIKE_SNIPPET_RADIUS);
  const head = start > 0 ? '…' : '';
  const tail = end < content.length ? '…' : '';
  return (
    head +
    content.slice(start, at) +
    SNIPPET_MARK_OPEN +
    content.slice(at, at + token!.length) +
    SNIPPET_MARK_CLOSE +
    content.slice(at + token!.length, end) +
    tail
  );
}

function parseTags(raw: unknown): string[] {
  if (typeof raw !== 'string' || !raw) return [];
  try {
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((t): t is string => typeof t === 'string') : [];
  } catch {
    return [];
  }
}

function rowToPad(row: any): Pad {
  return {
    id: row.id,
    text: row.text ?? '',
    textVersion: row.text_version ?? 0,
    password: row.password ?? null,
    createdAt: row.created_at,
    ownerUserId: row.owner_user_id ?? null,
    creatorCode: row.creator_code ?? null,
    deletedAt: row.deleted_at ?? null,
    lastRevisionAt: row.last_revision_at ?? null,
    lastRevisionVersion: row.last_revision_version ?? 0,
    title: row.title ?? null,
    folder: row.folder ?? null,
    tags: parseTags(row.tags),
    pinned: Boolean(row.pinned),
    ...(row.head != null ? { head: row.head } : {}),
  };
}

module.exports = {
  findById,
  findByIdMeta,
  findAllMeta,
  findAllMetaWithHead,
  count,
  create,
  updateText,
  updateTitle,
  updateMeta,
  updatePassword,
  syncRevisionMetaCache,
  remove,
  purgeTrashedPad,
  softDeletePad,
  restorePad,
  findTrashPadMetaById,
  listTrashMeta,
  findExpiredTrash,
  searchPads,
  searchPadsLike,
  flushSearchSyncNow,
};
