'use strict';

// Create a transactionally consistent — and VERIFIED — snapshot of the SQLite
// database, then check the uploads directory against it.
//
// Runs INSIDE the app container so it can reuse the app's own better-sqlite3
// build — but only from the right directory. Node resolves `require` from the
// SCRIPT's directory, never the working directory, so scripts/backup.sh stages
// this file under the data volume (/app/data/backups/), where resolution walks
// up to /app/node_modules. From /tmp, where it used to be copied, it died with
// "Cannot find module 'better-sqlite3'" on every run. That location is pinned
// by a test in tests/integrity.test.js.
//
// Snapshotting through SQLite's backup API (rather than copying store.db with
// `cp`) is what makes the result safe to take while the server is live: SQLite
// keeps a -wal file beside the database, so a plain file copy can capture a
// half-checkpointed page set that fails to open exactly when you need the
// backup.
//
// Verification is the other half of that promise. An unverified backup is a
// file that exists; the difference between it and a working backup is only
// discovered during a restore, which is the worst possible moment. So the
// snapshot is opened again and integrity-checked, and every `files` row is
// checked against the uploads directory that the tar step is about to archive.
//
// Exit codes (backup.sh propagates them, so a cron job fails visibly):
//   0  snapshot is integral and nothing it references has been lost
//   1  the snapshot could not be created, or fails its integrity check
//   2  the snapshot is sound but uploads are incomplete — rows the LIVE
//      database still references whose bytes are missing on disk
//
// `verify` is exported so the classification below can be tested directly;
// the command-line entry point is at the bottom.

const fs = require('fs');
const path = require('path');
const Database = require('better-sqlite3');

const listSample = (rows) => {
  for (const row of rows.slice(0, 5)) {
    console.error(`    ${row.id} → ${row.filename}`);
  }
  if (rows.length > 5) console.error(`    … and ${rows.length - 5} more`);
};

/**
 * Prove the snapshot that will be restored is sound. Returns the exit code.
 *
 * @param {string} snapshotPath  the finished snapshot
 * @param {object} [live]        open handle on the LIVE database, used to tell
 *                               a racing delete from real data loss
 * @param {string} filesDir      the uploads directory about to be archived
 */
function verify(snapshotPath, live, filesDir) {
  // Opened read-write for the same reason as the live database: a snapshot of
  // a WAL database carries the WAL flag, and a read-only connection can fail
  // when it needs to create the -shm file.
  const snapshot = new Database(snapshotPath);
  try {
    // The full check, not quick_check: this runs on the finished file, off the
    // request path, so thoroughness is free.
    const integrity = snapshot.pragma('integrity_check', { simple: true });
    if (integrity !== 'ok') {
      console.error(`  integrity check FAILED on the snapshot: ${integrity}`);
      return 1;
    }

    const fileCount = snapshot.prepare('SELECT COUNT(*) AS cnt FROM files').get().cnt;
    const pads = snapshot
      .prepare('SELECT COUNT(*) AS live, SUM(deleted_at IS NOT NULL) AS trashed FROM pads')
      .get();
    const revisions = snapshot.prepare('SELECT COUNT(*) AS cnt FROM pad_revisions').get().cnt;
    console.log(
      `  integrity check: ok — ${pads.live} pads (${pads.trashed || 0} in trash), ` +
        `${fileCount} files, ${revisions} revisions`
    );

    // Attachments live outside SQLite. A snapshot whose rows point at bytes
    // that are not on disk restores to a pile of broken links, so compare the
    // two now: tar runs right after this script, so what is on disk at this
    // moment is exactly what the archive will contain.
    const hasSizeCol = snapshot
      .prepare('PRAGMA table_info(files)')
      .all()
      .some((col) => col.name === 'size');
    const selectCols = hasSizeCol ? 'id, filename, size' : 'id, filename';
    const missing = snapshot
      .prepare(`SELECT ${selectCols} FROM files`)
      .all()
      .filter((row) => {
        const st = fs.lstatSync(path.join(filesDir, row.filename), { throwIfNoEntry: false });
        if (!st || !st.isFile()) return true;
        return hasSizeCol && Number.isFinite(row.size) && st.size !== row.size;
      });
    if (missing.length === 0) {
      console.log(`  uploads: all ${fileCount} files present on disk`);
      console.log(`  sqlite snapshot ok -> ${snapshotPath}`);
      return 0;
    }

    // The snapshot is from moment T and the disk is checked at T+δ, so a file
    // the user deleted in between is absent here — but gone from the live
    // database too. That is an ordinary concurrent delete, not data loss:
    // reporting it would fail the occasional nightly backup for nothing. Only
    // a row the live database STILL references is bytes that are truly lost.
    const stillReferenced = live
      ? live.prepare('SELECT 1 AS present FROM files WHERE id = ?')
      : null;
    const lost = [];
    const raced = [];
    for (const row of missing) {
      // Only the live database can excuse a missing file (the row is gone from
      // it too). Without a handle to consult, nothing can: report it.
      const deletedSinceSnapshot = stillReferenced && !stillReferenced.get(row.id);
      (deletedSinceSnapshot ? raced : lost).push(row);
    }

    if (lost.length > 0) {
      console.error(
        `  ${lost.length} of ${fileCount} uploaded files are missing on disk — the archive would be incomplete:`
      );
      listSample(lost);
      return 2;
    }

    console.log(
      `  uploads: ${raced.length} file(s) deleted while the backup was running (not an error)`
    );
    console.log(`  sqlite snapshot ok -> ${snapshotPath}`);
    return 0;
  } finally {
    snapshot.close();
  }
}

function main() {
  const stamp = process.env.STAMP;
  if (!stamp || !/^[a-zA-Z0-9._-]+$/.test(stamp) || stamp.includes('..')) {
    console.error('Valid STAMP env var is required');
    process.exit(1);
  }

  const dataDir = process.env.DATA_DIR || '/app/data';
  const src = path.join(dataDir, 'store.db');
  const dest = path.join(dataDir, 'backups', `${stamp}.db`);
  const filesDir = process.env.FILES_DIR || path.join(dataDir, 'files');

  fs.mkdirSync(path.dirname(dest), { recursive: true });

  // Opened read-write on purpose: in WAL mode a read-only connection can fail
  // if it needs to create the -shm file. Also set busy_timeout per-connection
  // (it is NOT database-wide in SQLite).
  const db = new Database(src);
  db.pragma('busy_timeout = 5000');
  db
    .backup(dest)
    .then(() => verify(dest, db, filesDir))
    .then(
      (code) => {
        db.close();
        process.exit(code);
      },
      (err) => {
        console.error('  sqlite snapshot FAILED:', err);
        process.exit(1);
      }
    );
}

module.exports = { verify };

if (require.main === module) {
  main();
}
