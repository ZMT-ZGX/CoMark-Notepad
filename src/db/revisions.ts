'use strict';

/**
 * Revision history storage (pad_revisions).
 *
 * Full-body snapshots written on a throttled schedule after successful text
 * writes, plus forced snapshots around destructive moments (rollback, trash).
 * See revision-history-and-trash.md §5.1-§5.2 for the strategy contract.
 *
 * Lifecycle: rows cascade-delete with their pad (ON DELETE CASCADE), so a
 * physical (trash-purge) delete cleans history automatically while a soft
 * delete keeps it for restore.
 */

const sqlite = require('./sqlite');

import type { PadRevision, PadRevisionMeta } from '../types';

/**
 * Insert one snapshot, prune the pad to its ceiling (the first-version anchor
 * always survives) and record the throttle bookkeeping — as ONE transaction.
 *
 * These used to be three independent auto-commits. Besides paying the commit
 * overhead three times on a path that fires mid-keystroke, that left a window
 * in which a crash between "snapshot written" and "throttle meta updated" made
 * the next write snapshot the same body again — a harmless duplicate, but a
 * duplicated 100KB body. Atomic, the bookkeeping always describes the
 * snapshots that actually exist.
 */
let cachedTxn: {
  db: any;
  fn: (
    rev: { padId: number; text: string; textVersion: number; authorCode: string | null },
    maxPerPad: number,
    createdAt: number
  ) => PadRevision;
} | null = null;

function getSnapshotTxn(db: any) {
  if (cachedTxn && cachedTxn.db === db) return cachedTxn.fn;
  const fn = db.transaction(
    (
      rev: { padId: number; text: string; textVersion: number; authorCode: string | null },
      maxPerPad: number,
      createdAt: number
    ): PadRevision => {
      const result = sqlite
        .prepareCached(
          'INSERT INTO pad_revisions (pad_id, text, text_version, author_code, created_at) VALUES (?, ?, ?, ?, ?)'
        )
        .run(rev.padId, rev.text, rev.textVersion, rev.authorCode ?? null, createdAt);
      pruneRevisions(rev.padId, maxPerPad);
      sqlite
        .prepareCached(
          'UPDATE pads SET last_revision_at = ?, last_revision_version = ? WHERE id = ?'
        )
        .run(createdAt, rev.textVersion, rev.padId);
      return {
        id: Number(result.lastInsertRowid),
        padId: rev.padId,
        text: rev.text,
        textVersion: rev.textVersion,
        authorCode: rev.authorCode ?? null,
        createdAt,
      };
    }
  );
  cachedTxn = { db, fn };
  return fn;
}

function writeSnapshot(
  rev: {
    padId: number;
    text: string;
    textVersion: number;
    authorCode: string | null;
  },
  maxPerPad: number
): PadRevision {
  const db = sqlite.getDb();
  const createdAt = Date.now();
  // Lazy require: db/index.ts loads pads.ts before this module and the two
  // must not depend on each other at load time.
  const pads = require('./pads');
  const saved = getSnapshotTxn(db)(rev, maxPerPad, createdAt);
  pads.syncRevisionMetaCache(rev.padId, createdAt, rev.textVersion);
  return saved;
}

// Metadata only — the list endpoint must never drag every snapshot body out
// of SQLite just to render the history panel. LENGTH(text) gives the UI its
// size column without materializing any body.
function listRevisions(padId: number): PadRevisionMeta[] {
  const rows = sqlite
    .prepareCached(
      'SELECT id, pad_id, text_version, author_code, created_at, LENGTH(text) AS char_count FROM pad_revisions WHERE pad_id = ? ORDER BY id DESC'
    )
    .all(padId) as any[];
  return rows.map((row) => ({
    id: row.id,
    padId: row.pad_id,
    textVersion: row.text_version,
    authorCode: row.author_code ?? null,
    createdAt: row.created_at,
    charCount: row.char_count ?? 0,
  }));
}

// Scoped by (padId, revisionId): a revision id from another pad must look up
// as "not found", not leak its body across pads.
function findRevision(padId: number, revisionId: number): PadRevision | undefined {
  const row = sqlite
    .prepareCached('SELECT * FROM pad_revisions WHERE pad_id = ? AND id = ?')
    .get(padId, revisionId);
  if (!row) return undefined;
  return {
    id: row.id,
    padId: row.pad_id,
    text: row.text,
    textVersion: row.text_version,
    authorCode: row.author_code ?? null,
    createdAt: row.created_at,
  };
}

/**
 * Keep at most `maxPerPad` newest snapshots plus the first-anchor revision
 * (the oldest one, text_version 0), deleting everything else. The anchor is
 * protected separately so "roll back to the very beginning" always remains
 * possible even after years of pruning.
 */
function pruneRevisions(padId: number, maxPerPad: number): void {
  const total = sqlite
    .prepareCached('SELECT COUNT(*) FROM pad_revisions WHERE pad_id = ?')
    .pluck()
    .get(padId) as number;
  if (total <= maxPerPad) return;
  const anchor = sqlite
    .prepareCached('SELECT id FROM pad_revisions WHERE pad_id = ? ORDER BY id ASC LIMIT 1')
    .get(padId);
  sqlite
    .prepareCached(
      `DELETE FROM pad_revisions
       WHERE pad_id = ?
         AND id NOT IN (SELECT id FROM pad_revisions WHERE pad_id = ? ORDER BY id DESC LIMIT ?)
         AND id != ?`
    )
    .run(padId, padId, maxPerPad, anchor?.id ?? -1);
}

module.exports = {
  writeSnapshot,
  listRevisions,
  findRevision,
};
