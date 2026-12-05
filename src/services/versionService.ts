'use strict';

/**
 * Revision snapshot service (revision-history-and-trash.md §5.2).
 *
 * One throttled entry point for the write hot path (maybeSnapshot) and one
 * unconditional entry point for destructive moments (forceSnapshot: pad
 * creation anchor, rollback before/after, trash). Snapshots are full bodies —
 * rollback is then O(1) and the storage bound is a simple per-pad ceiling.
 *
 * The throttle reads `last_revision_at` / `last_revision_version` straight off
 * the pad meta the caller already holds: no second SQLite lookup on the
 * per-keystroke path. A snapshot that does fire costs one short transaction
 * (insert + prune + bookkeeping) — still a bounded, rare event (default: ≥5
 * min apart or ≥50 versions apart).
 */

import type { DataStore, Pad } from '../types';
const {
  REVISION_SNAPSHOT_INTERVAL_MS,
  REVISION_MAX_VERSION_GAP,
  MAX_REVISIONS_PER_PAD,
} = require('../config');
const logger = require('../utils/logger');

class VersionService {
  store: DataStore;

  constructor(store: DataStore) {
    this.store = store;
  }

  /**
   * Snapshot after a successful text write, throttled by "time OR version
   * gap" — whichever fires first. A pad that has never been snapshotted
   * (lastRevisionAt null) always snapshots, anchoring its history.
   *
   * Best-effort, unlike forceSnapshot's other callers. The text write this
   * follows has ALREADY committed: a snapshot that fails here (disk full, a
   * busy timeout) must not reject the enclosing applyPatch / updateText — the
   * client would never see the ack for an edit that was in fact saved. The
   * error is logged, and because the throttle bookkeeping is only advanced by
   * a committed snapshot, the next write simply tries again.
   */
  maybeSnapshot(pad: Pad, authorCode: string | null): void {
    const now = Date.now();
    const lastAt = pad.lastRevisionAt ?? 0;
    const lastVersion = pad.lastRevisionVersion ?? 0;
    const timeTriggered = now - lastAt >= REVISION_SNAPSHOT_INTERVAL_MS;
    const gapTriggered = pad.textVersion - lastVersion >= REVISION_MAX_VERSION_GAP;
    if (!timeTriggered && !gapTriggered) return;
    try {
      this.forceSnapshot(pad, authorCode);
    } catch (err) {
      logger.error(
        { err, padId: pad.id, textVersion: pad.textVersion },
        'Revision snapshot failed; the pad body itself is saved and the snapshot is retried on the next write'
      );
    }
  }

  /**
   * Unconditional snapshot + prune, written atomically with the throttle
   * bookkeeping (db/revisions.writeSnapshot). Caller passes the post-write pad
   * (with text).
   */
  forceSnapshot(pad: Pad, authorCode: string | null): void {
    this.store.writeSnapshot(
      {
        padId: pad.id,
        text: pad.text,
        textVersion: pad.textVersion,
        authorCode,
      },
      MAX_REVISIONS_PER_PAD
    );
  }
}

export = VersionService;
