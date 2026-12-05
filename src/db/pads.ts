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

function findById(id: number): Pad | undefined {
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

function findAll(): Pad[] {
  const db = sqlite.getDb();
  return db.prepare('SELECT * FROM pads ORDER BY id').all().map(rowToPad);
}

// Columns needed for listing, lock checks and permission/version decisions.
// Deliberately excludes `text`, which is up to 100KB per pad: reading every
// body just to render the sidebar or to gate a search result pulled megabytes
// into memory per request. `text_version` IS included — a meta row must be
// able to answer "what version is this pad on" (e.g. the conditional-update
// check) without dragging the body out of SQLite. The revision-throttle
// columns ride along so versionService.maybeSnapshot() can decide from the
// same meta row the write already produced. `title` is the pad's explicit
// title (NULL = unnamed, the body decides — see utils/padTitle). `deleted_at
// IS NULL` filters the trash out of every user-facing read path (M1:
// soft-deleted pads are 404 / invisible everywhere; zero-visibility is the
// leak-prevention contract).
const META_COLUMNS =
  'id, password, created_at, owner_user_id, creator_code, text_version, deleted_at, last_revision_at, last_revision_version, title';

function findByIdMeta(id: number): Pad | undefined {
  const row = sqlite
    .prepareCached(`SELECT ${META_COLUMNS} FROM pads WHERE id = ? AND deleted_at IS NULL`)
    .get(id);
  return row ? rowToPadMeta(row) : undefined;
}

function findAllMeta(): Pad[] {
  return sqlite
    .prepareCached(`SELECT ${META_COLUMNS} FROM pads WHERE deleted_at IS NULL ORDER BY id`)
    .all()
    .map(rowToPadMeta);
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
    .map(rowToPadMeta);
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
      `UPDATE pads SET text = ?, text_version = text_version + 1 WHERE id = ?
       RETURNING ${META_COLUMNS}`
    )
    .get(text, id);
  if (!row) return null;
  scheduleSearchSync(id, text);
  const updated = { ...rowToPadMeta(row), text, textVersion: row.text_version };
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

const SEARCH_SYNC_DEBOUNCE_MS = FTS_SYNC_DEBOUNCE_MS;

// Pending bodies, one entry per dirty pad. Kept outside the timer so
// flushSearchSync() can drain synchronously on shutdown.
const pendingSearchSync = new Map<number, string>();
let searchSyncTimer: ReturnType<typeof setTimeout> | null = null;

function scheduleSearchSync(id: number, text: string): void {
  pendingSearchSync.set(id, text);
  if (searchSyncTimer) return;
  searchSyncTimer = setTimeout(flushSearchSync, SEARCH_SYNC_DEBOUNCE_MS);
  searchSyncTimer.unref?.();
}

function flushSearchSync(): void {
  searchSyncTimer = null;
  if (pendingSearchSync.size === 0) return;
  // Snapshot and clear up front: from here the entries are the timer's
  // responsibility. flushSearchSync runs inside a setTimeout callback, so an
  // unhandled throw would take the whole process down — we never let one
  // escape onto the timer stack.
  const entries = Array.from(pendingSearchSync);
  pendingSearchSync.clear();
  writeSearchEntries(entries, 0);
}

/**
 * Apply the deferred FTS + reference refreshes with the timer-surviving
 * guarantee above. Any SQLite error is swallowed and retried once on the
 * next tick (covers the transient cases — SQLITE_BUSY under a concurrent
 * writer, a WAL checkpoint); a second failure drops the entries rather than
 * retrying forever. Nothing here is unrecoverable: reconcileSearchIndex()
 * rebuilds both derived indexes from the bodies at boot, and any pad edited
 * again schedules a fresh sync.
 */
function writeSearchEntries(entries: [number, string][], attempt: number): void {
  try {
    const db = sqlite.getDb();
    const update = db.prepare('UPDATE pad_search SET content = ? WHERE id = ?');
    const batch = db.transaction((rows: [number, string][]) => {
      const refLengths = padFileRefs.fileIdLengths(db);
      for (const [id, text] of rows) {
        update.run(text, id);
        padFileRefs.refresh(id, text, refLengths);
      }
    });
    batch(entries);
  } catch (err) {
    if (attempt < 1) {
      const retry = setTimeout(
        () => writeSearchEntries(entries, attempt + 1),
        SEARCH_SYNC_DEBOUNCE_MS
      );
      retry.unref?.();
      return;
    }
    logger.error(
      { err, pads: entries.length },
      'Derived-index refresh failed after retry; rebuilt at next boot'
    );
  }
}

/**
 * Synchronously flush any pending derived-index refreshes ("now", as opposed
 * to the debounced flush). Called on graceful shutdown so a search started
 * right after a restart never misses recent edits, and by the file TTL sweep
 * so it never acts on reference edges that trail a just-written body.
 */
function flushSearchSyncNow(): void {
  if (searchSyncTimer) {
    clearTimeout(searchSyncTimer);
    searchSyncTimer = null;
  }
  flushSearchSync();
}

function updatePassword(id: number, passwordHash: string | null): Pad | null {
  const result = sqlite
    .prepareCached('UPDATE pads SET password = ? WHERE id = ?')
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
  const db = sqlite.getDb();
  let renamed = false;
  const run = db.transaction(() => {
    const row = sqlite
      .prepareCached('UPDATE pads SET title = ? WHERE id = ? AND deleted_at IS NULL RETURNING id')
      .get(title, id);
    if (!row) return;
    // An empty string rather than NULL: that is how the insert trigger and
    // the boot reconcile write an unnamed pad, and the index rows stay uniform.
    sqlite
      .prepareCached("UPDATE pad_search SET title = COALESCE(?, '') WHERE id = ?")
      .run(title, id);
    renamed = true;
  });
  run();
  if (!renamed) return null;
  // Same idea as updatePassword, without the re-read: only the title field of
  // the cached entry is stale, and the caller already knows the new value.
  const hit = bodyCache.get(id);
  if (hit) hit.title = title;
  return findByIdMeta(id) ?? null;
}

function remove(id: number): void {
  pendingSearchSync.delete(id);
  bodyCache.delete(id);
  sqlite.prepareCached('DELETE FROM pads WHERE id = ?').run(id);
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
    const result = db.prepare('UPDATE pads SET deleted_at = ? WHERE id = ?').run(deletedAt, id);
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
  return { ...rowToPadMeta(row), charCount: row.char_count ?? 0 };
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
  // bm25() gives relevance ranking; lower score = better match. The column
  // weights follow the table's column order (id, title, content): a hit on the
  // title outranks a hit on the body, where a term merely repeated a lot would
  // otherwise win. FTS5 requires the MATCH / bm25() operand to reference the
  // virtual table by its actual name (aliasing it as `s MATCH` fails with "no
  // such column: s").
  const idFilter = padIds.map(() => '?').join(',');
  const short = likeConstraints(shortTokens, 's.');
  const where = ['pad_search MATCH ?', `s.id IN (${idFilter})`, short.where]
    .filter(Boolean)
    .join(' AND ');
  const rows = db
    .prepare(
      `SELECT s.id, substr(s.content, 1, 200) as content, p.owner_user_id as ownerUserId
       FROM pad_search s
       JOIN pads p ON p.id = s.id
       WHERE ${where}
       ORDER BY bm25(pad_search, 1.0, 8.0, 1.0)
       LIMIT ${SEARCH_RESULT_LIMIT}`
    )
    .all(matchQuery, ...padIds, ...short.params);
  return rows;
}

// Private-use delimiters (U+E000 / U+E001) so the client can re-wrap matches
// in <mark> after HTML-escaping the rest. Using real <mark> here would be
// indistinguishable from user-authored "<mark>" in pad text and enable XSS
// after un-escape.
const SNIPPET_MARK_OPEN = '\uE000';
const SNIPPET_MARK_CLOSE = '\uE001';

// Compiled statements are cached per database handle. `prepare()` compiles SQL,
// and the search route calls this once per result (up to 20 per request), so
// building the statement inline meant 20 compilations on every search.
let snippetCache: { db: any; withPad: any; global: any } | null = null;

function snippetStatements(db: any) {
  if (!snippetCache || snippetCache.db !== db) {
    // Only the constant SQL text is baked in; the MATCH query and pad id stay
    // bound parameters on every call.
    const select = (where: string) =>
      `SELECT snippet(pad_search, 2, '${SNIPPET_MARK_OPEN}', '${SNIPPET_MARK_CLOSE}', '…', 32) AS snippet
         FROM pad_search
         WHERE ${where}
         LIMIT 1`;
    snippetCache = {
      db,
      withPad: db.prepare(select('pad_search MATCH ? AND id = ?')),
      global: db.prepare(select('pad_search MATCH ?')),
    };
  }
  return snippetCache;
}

/**
 * Return a highlighted snippet of the pad text centered on the first match,
 * using FTS5's built-in snippet() helper. Returns '' if no match.
 */
function searchSnippet(matchQuery: string, padId?: number): string {
  try {
    const stmts = snippetStatements(sqlite.getDb());
    const row = padId != null ? stmts.withPad.get(matchQuery, padId) : stmts.global.get(matchQuery);
    return row?.snippet || '';
  } catch {
    return '';
  }
}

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
  const { where, params } = likeConstraints(tokens, 's.');
  const idFilter = padIds.map(() => '?').join(',');
  return db
    .prepare(
      `SELECT s.id, substr(s.content, 1, 200) as content, p.owner_user_id as ownerUserId
       FROM pad_search s
       JOIN pads p ON p.id = s.id
       WHERE s.id IN (${idFilter}) AND ${where}
       LIMIT ${SEARCH_RESULT_LIMIT}`
    )
    .all(...padIds, ...params);
}

function getPadSearchContent(padId: number): string {
  const row = sqlite.getDb().prepare('SELECT content FROM pad_search WHERE id = ?').get(padId);
  return row?.content || '';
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

function rowToPad(row: any): Pad {
  return {
    id: row.id,
    text: row.text,
    textVersion: row.text_version,
    password: row.password ?? null,
    createdAt: row.created_at,
    ownerUserId: row.owner_user_id ?? null,
    creatorCode: row.creator_code ?? null,
    deletedAt: row.deleted_at ?? null,
    lastRevisionAt: row.last_revision_at ?? null,
    lastRevisionVersion: row.last_revision_version ?? 0,
    title: row.title ?? null,
    ...(row.head != null ? { head: row.head } : {}),
  };
}

// Used for the metadata-only queries. `text` is intentionally empty: these
// rows exist for listing, lock checks and permission decisions, and any code
// that needs the document body must go through findById / findAll. Unlike
// `text`, `textVersion` carries the real value (see META_COLUMNS), and so does
// `title`. `head` is present only on rows from the with-head queries.
function rowToPadMeta(row: any): Pad {
  return {
    id: row.id,
    text: '',
    textVersion: row.text_version ?? 0,
    password: row.password ?? null,
    createdAt: row.created_at,
    ownerUserId: row.owner_user_id ?? null,
    creatorCode: row.creator_code ?? null,
    deletedAt: row.deleted_at ?? null,
    lastRevisionAt: row.last_revision_at ?? null,
    lastRevisionVersion: row.last_revision_version ?? 0,
    title: row.title ?? null,
    ...(row.head != null ? { head: row.head } : {}),
  };
}

module.exports = {
  findById,
  findByIdMeta,
  findAll,
  findAllMeta,
  findAllMetaWithHead,
  count,
  create,
  updateText,
  updateTitle,
  updatePassword,
  syncRevisionMetaCache,
  remove,
  softDeletePad,
  restorePad,
  findTrashPadMetaById,
  listTrashMeta,
  findExpiredTrash,
  searchPads,
  searchPadsLike,
  getPadSearchContent,
  likeSnippet,
  searchSnippet,
  flushSearchSyncNow,
};
