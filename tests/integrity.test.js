const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const Database = require('better-sqlite3');
const WebSocket = require('ws');

const { PROJECT_DIR, installOriginFetch, spawnServer, stopServer, stopServerKeepData } = require('./helpers');

// Auto-inject Origin on state-changing requests so the CSRF check passes.
installOriginFetch();

// ── Data integrity: verified backups and a boot-time integrity verdict ─────
//
// Two halves of one promise. scripts/sqlite-backup.js proves a snapshot is
// sound BEFORE it is archived (a backup that has never been verified is only
// a file that exists), and the server checks its database at boot so a
// damaged one announces itself on the readiness probe instead of serving
// random 500s behind a green liveness check.

const BACKUP_SCRIPT = path.join(PROJECT_DIR, 'scripts', 'sqlite-backup.js');

/**
 * Run the verifier from where it lives, on the host. This covers what the
 * script DOES; how backup.sh invokes it inside the container is a separate
 * contract, pinned by the staging test at the bottom of this file.
 */
function runBackup(dataDir, stamp) {
  const result = spawnSync(process.execPath, [BACKUP_SCRIPT], {
    cwd: PROJECT_DIR,
    env: { ...process.env, STAMP: stamp, DATA_DIR: dataDir },
    encoding: 'utf8',
  });
  return { status: result.status, output: `${result.stdout}${result.stderr}` };
}

/**
 * A stopped server whose data dir holds one public pad with one uploaded
 * attachment — enough rows for the verification to have something to count.
 * The caller owns `dataDir`.
 */
async function makeStoppedInstance(label) {
  const server = await spawnServer({}, { label });
  const created = await fetch(`${server.baseUrl}/api/pads`, { method: 'POST' });
  assert.equal(created.status, 200);
  const padId = (await created.json()).id;

  const formData = new FormData();
  formData.append('padId', String(padId));
  formData.append('file', new Blob(['attachment bytes\n'], { type: 'text/plain' }), 'notes.txt');
  const upload = await fetch(`${server.baseUrl}/api/upload`, { method: 'POST', body: formData });
  assert.equal(upload.status, 200);
  const file = await upload.json();

  await stopServerKeepData(server);
  return { dataDir: server.dataDir, file };
}

/**
 * Overwrite the on-disk root page of `table` with garbage, so SQLite reports
 * a malformed image for that table. Must run with the server stopped (a clean
 * shutdown checkpoints the WAL into the main file, which is what is patched).
 */
function damageTable(dataDir, table) {
  const dbFile = path.join(dataDir, 'store.db');
  const db = new Database(dbFile);
  const root = db.prepare("SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = ?").get(table)
    .rootpage;
  const pageSize = db.pragma('page_size', { simple: true });
  db.close();

  const fd = fs.openSync(dbFile, 'r+');
  try {
    fs.writeSync(fd, Buffer.alloc(pageSize, 0xff), 0, pageSize, (root - 1) * pageSize);
  } finally {
    fs.closeSync(fd);
  }
}

const rm = (dataDir) => fs.rmSync(dataDir, { recursive: true, force: true });

test('backup: the snapshot is integrity-checked and every upload is accounted for', async () => {
  const { dataDir, file } = await makeStoppedInstance('backup-ok');
  try {
    const run = runBackup(dataDir, 't-ok');
    assert.equal(run.status, 0, run.output);
    assert.match(run.output, /integrity check: ok/);
    assert.match(run.output, /1 pads/);
    assert.match(run.output, /1 files/);

    // The artifact itself is a complete, openable database holding the rows.
    const snapshot = path.join(dataDir, 'backups', 't-ok.db');
    assert.ok(fs.existsSync(snapshot), 'the snapshot is left for backup.sh to copy out');
    const db = new Database(snapshot);
    try {
      assert.equal(db.prepare('SELECT COUNT(*) AS cnt FROM files').get().cnt, 1);
      assert.equal(db.prepare('SELECT id FROM files').get().id, file.id);
    } finally {
      db.close();
    }
  } finally {
    rm(dataDir);
  }
});

test('backup: fails loudly when an uploaded file is missing on disk', async () => {
  const { dataDir, file } = await makeStoppedInstance('backup-missing');
  try {
    // The row survives; its bytes do not — a restore would yield a broken link.
    fs.rmSync(path.join(dataDir, 'files', file.filename));

    const run = runBackup(dataDir, 't-missing');
    assert.equal(run.status, 2, run.output);
    assert.match(run.output, /1 of 1 uploaded files are missing on disk/);
    // The database half is still reported as sound, so the operator knows
    // which half of the backup to look at.
    assert.match(run.output, /integrity check: ok/);
  } finally {
    rm(dataDir);
  }
});

test('backup: a damaged database never yields a "verified" snapshot', async () => {
  const { dataDir } = await makeStoppedInstance('backup-corrupt');
  try {
    damageTable(dataDir, 'files');
    const run = runBackup(dataDir, 't-corrupt');
    // Exit 1 covers both ways this can go wrong: the backup API refusing the
    // source, or a snapshot that copies fine but fails its integrity check.
    assert.equal(run.status, 1, run.output);
    assert.doesNotMatch(run.output, /sqlite snapshot ok/);
  } finally {
    rm(dataDir);
  }
});

test('backup: a file deleted while the backup runs is not reported as data loss', () => {
  // The snapshot is taken at T and the disk is checked at T+δ. A file the user
  // deletes in between is absent on disk but gone from the live database too —
  // an ordinary concurrent delete. Failing the nightly backup for it would be
  // a false alarm; only a row the live database STILL references is lost.
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'comark-backup-race-'));
  const filesDir = path.join(dir, 'files');
  fs.mkdirSync(filesDir, { recursive: true });
  const snapshotPath = path.join(dir, 'snap.db');
  const { verify } = require(BACKUP_SCRIPT);
  const schema = `
    CREATE TABLE files (id TEXT PRIMARY KEY, filename TEXT NOT NULL);
    CREATE TABLE pads (id INTEGER PRIMARY KEY, deleted_at INTEGER);
    CREATE TABLE pad_revisions (id INTEGER PRIMARY KEY);
    INSERT INTO files (id, filename) VALUES ('gone', 'gone.bin');`;
  try {
    const snapshot = new Database(snapshotPath);
    snapshot.exec(schema);
    snapshot.close();

    // No bytes on disk for the row the snapshot holds.
    assert.equal(fs.existsSync(path.join(filesDir, 'gone.bin')), false);

    // (1) Live database no longer has the row → raced delete → not an error.
    const afterDelete = new Database(':memory:');
    afterDelete.exec('CREATE TABLE files (id TEXT PRIMARY KEY, filename TEXT NOT NULL)');
    assert.equal(verify(snapshotPath, afterDelete, filesDir), 0);
    afterDelete.close();

    // (2) Live database still references it → the bytes are really lost.
    const stillThere = new Database(':memory:');
    stillThere.exec(schema);
    assert.equal(verify(snapshotPath, stillThere, filesDir), 2);
    stillThere.close();

    // (3) No live handle to consult (direct invocation): be conservative.
    assert.equal(verify(snapshotPath, null, filesDir), 2);
  } finally {
    rm(dir);
  }
});

// backup.sh does not run the script where it lives: it stages a copy inside
// the container. WHERE it stages it is load-bearing. Node resolves `require`
// from the SCRIPT's directory, never the working directory, so a copy in /tmp
// cannot see /app/node_modules — which is where backup.sh put it from v1.2.0
// to v1.3.x, so every in-container backup died with "Cannot find module
// 'better-sqlite3'". Staged under the data volume instead, resolution walks up
// to /app/node_modules, and the file belongs to the app user, who can remove
// it again. The tests above never caught any of this: they run the script
// from inside the project tree, where it resolves.
test('backup: the script resolves the app driver from where backup.sh stages it', async () => {
  const { dataDir } = await makeStoppedInstance('backup-bin');
  // A stand-in for the container's /app: node_modules, and the data volume below it.
  const appDir = fs.mkdtempSync(path.join(os.tmpdir(), 'comark-backup-app-'));
  const strayDir = fs.mkdtempSync(path.join(os.tmpdir(), 'comark-backup-stray-'));
  try {
    fs.symlinkSync(path.join(PROJECT_DIR, 'node_modules'), path.join(appDir, 'node_modules'));
    const staged = path.join(appDir, 'data', 'backups', 'sqlite-backup.js');
    fs.mkdirSync(path.dirname(staged), { recursive: true });
    fs.copyFileSync(BACKUP_SCRIPT, staged);
    const stray = path.join(strayDir, 'sqlite-backup.js');
    fs.copyFileSync(BACKUP_SCRIPT, stray);

    const run = (scriptPath, stamp) => {
      const result = spawnSync(process.execPath, [scriptPath], {
        cwd: '/', // docker exec starts in the image's WORKDIR; irrelevant to resolution
        env: { STAMP: stamp, DATA_DIR: dataDir },
        encoding: 'utf8',
      });
      return { status: result.status, output: `${result.stdout}${result.stderr}` };
    };

    // Outside the app directory (where backup.sh used to copy it): no driver.
    const lost = run(stray, 't-stray');
    assert.notEqual(lost.status, 0);
    assert.match(lost.output, /Cannot find module 'better-sqlite3'/);

    // Staged under the data volume, as backup.sh does: the same bytes run end
    // to end — snapshot, integrity check, upload check.
    const ok = run(staged, 't-staged');
    assert.equal(ok.status, 0, ok.output);
    assert.match(ok.output, /integrity check: ok/);
    assert.match(ok.output, /uploads: all 1 files present on disk/);

    // So backup.sh has to keep staging it there — and must not go back to
    // `docker cp` into /tmp, which leaves a root-owned file behind.
    const backupSh = fs.readFileSync(path.join(PROJECT_DIR, 'scripts', 'backup.sh'), 'utf8');
    assert.doesNotMatch(backupSh, /docker cp[^\n]*sqlite-backup\.js/);
    const invocation = backupSh
      .replace(/\\\n/g, ' ')
      .split('\n')
      .find((line) => /node \/[^ ]*sqlite-backup\.js/.test(line));
    assert.ok(invocation, 'backup.sh runs the script inside the container');
    assert.match(invocation, /node \/app\/data\/backups\/sqlite-backup\.js/);

    // Staged through stdin, so the exec needs -i: without it cat reads EOF at
    // once and writes an EMPTY script — which exits 0.
    const staging = backupSh
      .replace(/\\\n/g, ' ')
      .split('\n')
      .find((line) => /cat > \/app\/data\/backups\/sqlite-backup\.js/.test(line));
    assert.ok(staging, 'backup.sh stages the verifier in the container');
    assert.match(staging, /docker exec -i /);
    assert.match(staging, /< "\$SCRIPT_DIR\/sqlite-backup\.js"/);

    // And a run must not leave its staged files behind when it fails: a
    // verification failure that repeats nightly would otherwise park a full
    // snapshot in the data volume on every attempt.
    assert.match(backupSh, /trap cleanup EXIT/);
  } finally {
    rm(dataDir);
    // unlink never follows: this drops the link, not the tree it points at.
    // It must happen before anything recursive touches `appDir`.
    const link = path.join(appDir, 'node_modules');
    if (fs.lstatSync(link, { throwIfNoEntry: false })) fs.unlinkSync(link);
    fs.rmSync(appDir, { recursive: true, force: true });
    fs.rmSync(strayDir, { recursive: true, force: true });
  }
});

test('readiness reports a damaged database as not ready while liveness stays up', async () => {
  const { dataDir } = await makeStoppedInstance('integrity-boot');
  let server = null;
  try {
    // Sanity: the same database is ready before it is damaged.
    server = await spawnServer({ DATA_DIR: dataDir }, { label: 'integrity-healthy' });
    const healthy = await fetch(`${server.baseUrl}/api/health/ready`);
    assert.equal(healthy.status, 200);
    await stopServerKeepData(server);
    server = null;

    damageTable(dataDir, 'files');
    server = await spawnServer({ DATA_DIR: dataDir }, { label: 'integrity-damaged' });

    // Liveness is about the process; it must stay green so an orchestrator
    // does not restart-loop a container whose problem a restart cannot fix.
    const liveness = await fetch(`${server.baseUrl}/api/health`);
    assert.equal(liveness.status, 200);

    // Readiness is about the database: 503, with the failure reason stated
    // generically (the endpoint is unauthenticated).
    const readiness = await fetch(`${server.baseUrl}/api/health/ready`);
    assert.equal(readiness.status, 503);
    const body = await readiness.json();
    assert.equal(body.status, 'error');
    assert.equal(body.error, 'database integrity check failed');

    // The verdict is fixed at boot: the probe does not re-run the scan.
    const again = await fetch(`${server.baseUrl}/api/health/ready`);
    assert.equal(again.status, 503);

    // ── Degraded means read-only ──
    // Reads that do not touch the damaged table still answer.
    const padList = await fetch(`${server.baseUrl}/api/pads/1`);
    assert.equal(padList.status, 200);

    // HTTP writes are refused before any handler runs. Anything accepted in
    // this state would be lost at restore time, and SQLite advises against
    // writing to a corrupted database.
    const put = await fetch(`${server.baseUrl}/api/pads/1/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'written into a damaged database', baseVersion: 0 }),
    });
    assert.equal(put.status, 503);
    assert.equal((await put.json()).code, 'DB_INTEGRITY');
    const after = await (await fetch(`${server.baseUrl}/api/pads/1`)).json();
    assert.notEqual(after.text, 'written into a damaged database');

    // So are WebSocket patches: the socket is admitted (reads work), the
    // patch frame is refused with 1013 and nothing reaches the database.
    const ws = new WebSocket(`${server.wsUrl}/?pad=1`);
    await new Promise((resolve, reject) => {
      ws.once('error', reject);
      ws.on('message', (raw) => {
        if (JSON.parse(String(raw)).type === 'hello') resolve();
      });
    });
    const closeCode = new Promise((resolve) => ws.once('close', resolve));
    ws.send(
      JSON.stringify({ type: 'patch', padId: 1, data: '@@ -0,0 +1,1 @@\n+x', baseVersion: after.textVersion })
    );
    assert.equal(await closeCode, 1013);
    const final = await (await fetch(`${server.baseUrl}/api/pads/1`)).json();
    assert.equal(final.textVersion, after.textVersion, 'the refused patch must not be applied');
  } finally {
    if (server) await stopServer(server);
    else rm(dataDir);
  }
});
