const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const { installOriginFetch, spawnServer, stopServer } = require('./helpers');

// Auto-inject Origin for state-changing methods so CSRF checks pass.
installOriginFetch();

const ADMIN = 'trash-admin-token';

const delay = (ms) => new Promise((r) => setTimeout(r, ms));

async function register(baseUrl) {
  const res = await fetch(`${baseUrl}/api/auth/register`, { method: 'POST' });
  const body = await res.json();
  return { code: body.code, cookie: res.headers.get('set-cookie').split(';')[0] };
}

async function call(baseUrl, method, urlPath, { cookie, body, headers, admin } = {}) {
  const h = { 'Content-Type': 'application/json', ...(headers || {}) };
  if (cookie) h.Cookie = cookie;
  if (admin) h['X-Admin-Token'] = admin;
  const res = await fetch(`${baseUrl}${urlPath}`, {
    method,
    headers: h,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  let json = null;
  try {
    json = await res.json();
  } catch {}
  return { status: res.status, body: json };
}

async function createPad(baseUrl, cookie) {
  const { status, body } = await call(baseUrl, 'POST', '/api/pads', { cookie });
  assert.equal(status, 200, JSON.stringify(body));
  return body.id;
}

async function putText(baseUrl, padId, text, baseVersion, cookie) {
  const { status, body } = await call(baseUrl, 'PUT', `/api/pads/${padId}/text`, {
    cookie,
    body: { text, baseVersion },
  });
  assert.equal(status, 200, JSON.stringify(body));
  return body.textVersion;
}

async function trashPad(baseUrl, padId, cookie, admin) {
  const { status, body } = await call(baseUrl, 'DELETE', `/api/pads/${padId}`, { cookie, admin });
  assert.equal(status, 200, JSON.stringify(body));
  assert.equal(body.trashed, true);
}

function sha256(text) {
  return crypto.createHash('sha256').update(text).digest('hex');
}

// ── R4/M1: soft delete semantics ───────────────────────────────────────

test('trash: soft delete hides the pad from state, search, detail and WS admission', async () => {
  const server = await spawnServer({}, { label: 'trash-hide' });
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'soft delete body', 0, cookie);

    await trashPad(server.baseUrl, padId, cookie);

    const state = await call(server.baseUrl, 'GET', '/api/state', { cookie });
    assert.ok(
      !state.body.pads.some((p) => p.id === padId),
      'a soft-deleted pad must vanish from /api/state'
    );
    const search = await call(server.baseUrl, 'GET', '/api/search?q=delete', { cookie });
    assert.ok(
      !(search.body.results || []).some((r) => r.id === padId),
      'a soft-deleted pad must vanish from /api/search'
    );
    const detail = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(detail.status, 404, 'direct access to a soft-deleted pad must 404');
    const revisions = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie });
    assert.equal(revisions.status, 404, 'history of a soft-deleted pad must 404 too');
  } finally {
    await stopServer(server);
  }
});

test('trash: soft-deleted content stays unsearchable across a restart (reconcile leak regression)', async () => {
  const server = await spawnServer({}, { label: 'trash-leak' });
  let server2 = null;
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'xwjqtleak secret phrase', 0, cookie);
    await trashPad(server.baseUrl, padId, cookie);

    // Stop the server, then boot a NEW instance on the SAME data dir. Boot
    // runs reconcileSearchIndex() — the classic silent-leak regression point.
    await stopServer(server);
    server2 = await spawnServer({ DATA_DIR: server.dataDir }, { label: 'trash-leak2' });

    const search = await call(server2.baseUrl, 'GET', '/api/search?q=xwjqtleak', { cookie });
    assert.ok(
      !(search.body.results || []).some((r) => r.id === padId),
      'the reboot rebuild must not re-index a soft-deleted pad (WHERE deleted_at IS NULL)'
    );
    const detail = await call(server2.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(detail.status, 404);
  } finally {
    if (server2) await stopServer(server2);
  }
});

test('trash: attachments are frozen while trashed and downloadable after restore', async () => {
  const server = await spawnServer({}, { label: 'trash-files' });
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    // Upload through the real endpoint so the file row is owner-bound.
    const formData = new FormData();
    formData.append('padId', String(padId));
    formData.append('file', new Blob(['attachment payload']), 'note.txt');
    const up = await fetch(`${server.baseUrl}/api/upload`, {
      method: 'POST',
      headers: { Cookie: cookie },
      body: formData,
    });
    assert.equal(up.status, 200);
    const file = await up.json();
    await putText(server.baseUrl, padId, `see /api/files/${file.id}`, 0, cookie);

    await trashPad(server.baseUrl, padId, cookie);
    await delay(1500); // let the debounced derived-index flush settle

    // While trashed: zero visibility (M1) — downloads 404, but the file row
    // and its disk bytes are FROZEN, not TTL-collected (the pad_file_refs
    // edge survives a soft delete by design, AD4).
    const dl1 = await fetch(`${server.baseUrl}/api/files/${file.id}`, {
      headers: { Cookie: cookie },
    });
    assert.equal(dl1.status, 404, 'a trashed pad’s attachments are invisible (M1)');
    assert.ok(
      fs.existsSync(path.join(server.dataDir, 'files', file.filename)),
      'the attachment must stay on disk during the trash window'
    );

    // Restore: body + attachment reference work immediately.
    const restore = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie });
    assert.equal(restore.status, 200, JSON.stringify(restore.body));
    const dl2 = await fetch(`${server.baseUrl}/api/files/${file.id}`, {
      headers: { Cookie: cookie },
    });
    assert.equal(dl2.status, 200);
    assert.equal(await dl2.text(), 'attachment payload');
    const state = await call(server.baseUrl, 'GET', '/api/state', { cookie });
    assert.ok(state.body.pads.some((p) => p.id === padId));
  } finally {
    await stopServer(server);
  }
});

test('trash: a forced final snapshot holds the pre-delete body (visible after restore)', async () => {
  const server = await spawnServer(
    { REVISION_SNAPSHOT_INTERVAL_MS: '600000', REVISION_MAX_VERSION_GAP: '1' },
    { label: 'trash-final' }
  );
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    const v = await putText(server.baseUrl, padId, 'final body before trash', 0, cookie);
    // GAP=1 already snapshotted every write; trash anyway — the final forced
    // snapshot must exist and hold the last body.
    await trashPad(server.baseUrl, padId, cookie);
    await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie });

    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    const latest = list[0];
    assert.equal(latest.textVersion, v, 'the final snapshot sits at the pre-delete version');
    const preview = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions/${latest.id}`, {
      cookie,
    });
    assert.equal(preview.body.text, 'final body before trash');
  } finally {
    await stopServer(server);
  }
});

// ── R5: restore & purge ────────────────────────────────────────────────

test('trash: restore preserves body SHA256, version counter and password protection', async () => {
  const server = await spawnServer({}, { label: 'trash-restore' });
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'integrity check body 🔒', 0, cookie);
    const before = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    const hashBefore = sha256(before.body.text);
    await call(server.baseUrl, 'POST', `/api/pads/${padId}/password`, {
      cookie,
      body: { password: 'padpw' },
    });

    await trashPad(server.baseUrl, padId, cookie);
    const restore = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie });
    assert.equal(restore.status, 200);

    const after = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(after.status, 403, 'the pad must still be password-protected after restore');
    assert.equal(after.body.hasPassword, true);

    // Unlock via the real endpoint; every later read carries the pad token.
    const unlock = await call(server.baseUrl, 'POST', `/api/pads/${padId}/unlock`, {
      cookie,
      body: { password: 'padpw' },
    });
    assert.equal(unlock.status, 200);
    const token = unlock.body.token;
    const padHeaders = { 'X-Pad-Token': token };
    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, {
      cookie,
      headers: padHeaders,
    });
    assert.equal(pad.status, 200);
    assert.equal(sha256(pad.body.text), hashBefore, 'body bytes must be identical after the round-trip');
    assert.equal(pad.body.textVersion, before.body.textVersion, 'the version counter must not reset');
    const list = (
      await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, {
        cookie,
        headers: padHeaders,
      })
    ).body;
    assert.ok(list.length > 0, 'revision history survives the trash round-trip');
  } finally {
    await stopServer(server);
  }
});

test('trash: restore conflict (409 not-in-trash) and permission denials', async () => {
  const server = await spawnServer({}, { label: 'trash-conflict' });
  try {
    const owner = await register(server.baseUrl);
    const other = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, owner.cookie);

    // Restore an ACTIVE pad → 409 not-in-trash.
    const active = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, {
      cookie: owner.cookie,
    });
    assert.equal(active.status, 409);
    assert.equal(active.body.code, 'not-in-trash');

    // Restore someone else's (trashed) pad → 403.
    await trashPad(server.baseUrl, padId, owner.cookie);
    const denied = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, {
      cookie: other.cookie,
    });
    assert.equal(denied.status, 403);

    // Restore a pad id that never existed → 404.
    const missing = await call(server.baseUrl, 'POST', '/api/trash/9999/restore', {
      cookie: owner.cookie,
    });
    assert.equal(missing.status, 404);
  } finally {
    await stopServer(server);
  }
});

test('trash: purge wipes the pad, its files and search hits permanently', async () => {
  const server = await spawnServer({}, { label: 'trash-purge' });
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    const formData = new FormData();
    formData.append('padId', String(padId));
    formData.append('file', new Blob(['purge me']), 'gone.txt');
    const up = await fetch(`${server.baseUrl}/api/upload`, {
      method: 'POST',
      headers: { Cookie: cookie },
      body: formData,
    });
    const file = await up.json();
    await putText(server.baseUrl, padId, 'purge marker zzyyxx + /api/files/' + file.id, 0, cookie);

    await trashPad(server.baseUrl, padId, cookie);
    const purge = await call(server.baseUrl, 'DELETE', `/api/trash/${padId}`, { cookie });
    assert.equal(purge.status, 200, JSON.stringify(purge.body));
    assert.equal(purge.body.deletedFiles, 1);

    const detail = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(detail.status, 404);
    const search = await call(server.baseUrl, 'GET', '/api/search?q=zzyyxx', { cookie });
    assert.ok(!(search.body.results || []).some((r) => r.id === padId));
    const restore = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie });
    assert.equal(restore.status, 404, 'a purged pad can no longer be restored');
    await delay(300);
    const filePath = path.join(server.dataDir, 'files', file.filename);
    assert.ok(!fs.existsSync(filePath), 'the attachment must be unlinked from disk');
    const fileApi = await call(server.baseUrl, 'GET', `/api/files/${file.id}`, { cookie });
    assert.equal(fileApi.status, 404, 'the file DB row must be gone');
  } finally {
    await stopServer(server);
  }
});

test('trash: purge requires manage rights; active pads cannot be purged', async () => {
  const server = await spawnServer({ ADMIN_TOKEN: ADMIN }, { label: 'trash-perm' });
  try {
    const owner = await register(server.baseUrl);
    const other = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padId, 'not trashed yet', 0, owner.cookie);

    // Purging an ACTIVE pad → 409 not-in-trash (even for the owner).
    const active = await call(server.baseUrl, 'DELETE', `/api/trash/${padId}`, {
      cookie: owner.cookie,
    });
    assert.equal(active.status, 409);
    assert.equal(active.body.code, 'not-in-trash');

    await trashPad(server.baseUrl, padId, owner.cookie);
    const denied = await call(server.baseUrl, 'DELETE', `/api/trash/${padId}`, {
      cookie: other.cookie,
    });
    assert.equal(denied.status, 403);

    // Admin break-glass purge works (public-ish pad with an owner → admin).
    const adminPurge = await call(server.baseUrl, 'DELETE', `/api/trash/${padId}`, { admin: ADMIN });
    assert.equal(adminPurge.status, 200, JSON.stringify(adminPurge.body));
  } finally {
    await stopServer(server);
  }
});

// ── R6: TTL cleanup ────────────────────────────────────────────────────

test('trash: TTL sweep purges expired entries at boot and the process stays healthy', async () => {
  const server = await spawnServer({ TRASH_TTL_DAYS: '1' }, { label: 'trash-ttl1' });
  let server2 = null;
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'expired trash body', 0, cookie);
    await trashPad(server.baseUrl, padId, cookie);

    // Stop WITHOUT removing the data dir (helpers.stopServer cleans it up):
    // the TTL test needs to backdate the trash timestamp directly in SQLite —
    // TRASH_TTL_DAYS has a 1-day floor, so time-travel is the only way to
    // exercise the sweep without waiting. Same pattern as smoke's TTL test.
    await new Promise((resolve) => {
      if (server.child.exitCode !== null) return resolve();
      const killer = setTimeout(() => server.child.kill('SIGKILL'), 1000);
      server.child.once('exit', () => {
        clearTimeout(killer);
        resolve();
      });
      server.child.kill('SIGINT');
    });

    const Database = require('better-sqlite3');
    const db = new Database(path.join(server.dataDir, 'store.db'));
    const twoDaysAgo = Date.now() - 2 * 86400000;
    db.prepare('UPDATE pads SET deleted_at = ? WHERE id = ?').run(twoDaysAgo, padId);
    db.close();

    // Boot runs the initial cleanup sweep: the expired pad is purged, the
    // process must come up healthy (no event-loop-blocking cleanup).
    server2 = await spawnServer({ DATA_DIR: server.dataDir, TRASH_TTL_DAYS: '1' }, { label: 'trash-ttl2' });
    const health = await call(server2.baseUrl, 'GET', '/api/health');
    assert.equal(health.status, 200);
    await delay(300); // give the boot sweep a moment to finish
    const trashList = await call(server2.baseUrl, 'GET', '/api/trash', { cookie });
    assert.ok(
      !trashList.body.some((p) => p.id === padId),
      'an entry past TRASH_TTL_DAYS must be purged by the boot sweep'
    );
    const detail = await call(server2.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(detail.status, 404);
    // A still-fresh entry survives.
    const freshId = await createPad(server2.baseUrl, cookie);
    await trashPad(server2.baseUrl, freshId, cookie);
    const stillThere = await call(server2.baseUrl, 'GET', '/api/trash', { cookie });
    assert.ok(stillThere.body.some((p) => p.id === freshId));
  } finally {
    if (server2) await stopServer(server2);
    else fs.rmSync(server.dataDir, { recursive: true, force: true });
  }
});

// The pad ceiling is a bound on LIVE pads. A trashed pad is already on a timer
// (TRASH_TTL_DAYS) and must not hold a slot: otherwise deleting everything
// leaves an instance whose sidebar is empty and which still refuses to create
// a pad — for up to a month.
test('trash: soft-deleted pads do not count toward the MAX_PADS ceiling', async () => {
  // Mirrors MAX_PADS in src/config.ts (tests run under plain node, no tsx).
  const PAD_CEILING = 50;
  const server = await spawnServer({}, { label: 'trash-quota' });
  let server2 = null;
  try {
    const { code, cookie } = await register(server.baseUrl);

    // Stop WITHOUT removing the data dir, then fill the table with
    // PAD_CEILING soft-deleted rows. They are inserted directly: the pad
    // delete limiter caps at 10 per 15 minutes, far below the ceiling.
    await new Promise((resolve) => {
      if (server.child.exitCode !== null) return resolve();
      const killer = setTimeout(() => server.child.kill('SIGKILL'), 1000);
      server.child.once('exit', () => {
        clearTimeout(killer);
        resolve();
      });
      server.child.kill('SIGINT');
    });

    const Database = require('better-sqlite3');
    const db = new Database(path.join(server.dataDir, 'store.db'));
    const now = Date.now();
    const insert = db.prepare(
      'INSERT INTO pads (text, text_version, password, created_at, owner_user_id, creator_code, deleted_at) VALUES (?, 1, NULL, ?, ?, ?, ?)'
    );
    db.transaction(() => {
      for (let i = 0; i < PAD_CEILING; i++) insert.run(`trashed ${i}`, now, code, code, now);
    })();
    db.close();

    server2 = await spawnServer({ DATA_DIR: server.dataDir }, { label: 'trash-quota2' });
    const created = await call(server2.baseUrl, 'POST', '/api/pads', { cookie });
    assert.equal(
      created.status,
      200,
      `a full trash must not block pad creation: ${JSON.stringify(created.body)}`
    );

    // The ceiling itself still binds — on live pads. Fill the remaining
    // slots and confirm the next creation is refused.
    for (let i = 1; i < PAD_CEILING; i++) {
      const res = await call(server2.baseUrl, 'POST', '/api/pads', { cookie });
      assert.equal(res.status, 200, `live pad #${i + 1}`);
    }
    const overflow = await call(server2.baseUrl, 'POST', '/api/pads', { cookie });
    assert.equal(overflow.status, 400);
    assert.match(overflow.body.error, /Maximum 50 pads reached/);
  } finally {
    if (server2) await stopServer(server2);
    else fs.rmSync(server.dataDir, { recursive: true, force: true });
  }
});

test('trash: the trash list only shows pads the caller can manage', async () => {
  const server = await spawnServer({}, { label: 'trash-list' });
  try {
    const alice = await register(server.baseUrl);
    const bob = await register(server.baseUrl);
    const alicePad = await createPad(server.baseUrl, alice.cookie);
    const bobPad = await createPad(server.baseUrl, bob.cookie);
    await trashPad(server.baseUrl, alicePad, alice.cookie);
    await trashPad(server.baseUrl, bobPad, bob.cookie);

    const aliceView = (await call(server.baseUrl, 'GET', '/api/trash', { cookie: alice.cookie })).body;
    assert.ok(aliceView.some((p) => p.id === alicePad), 'Alice sees her own trashed pad');
    assert.ok(
      !aliceView.some((p) => p.id === bobPad),
      'Alice must not see Bob’s trashed pad'
    );
    for (const entry of aliceView) {
      assert.ok('deletedAt' in entry && 'expiresAt' in entry, 'entries carry retention metadata');
    }
  } finally {
    await stopServer(server);
  }
});

test('trash: trash list returns effective title for unlocked pads and hides locked pad titles', async () => {
  const server = await spawnServer({}, { label: 'trash-title' });
  try {
    const { cookie } = await register(server.baseUrl);
    const explicitPad = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, explicitPad, '# Body line', 0, cookie);
    assert.equal(
      (await call(server.baseUrl, 'PATCH', `/api/pads/${explicitPad}`, {
        cookie,
        body: { title: '归档计划' },
      })).status,
      200
    );
    await trashPad(server.baseUrl, explicitPad, cookie);

    const derivedPad = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, derivedPad, '# 推导标题示例\n正文内容', 0, cookie);
    await trashPad(server.baseUrl, derivedPad, cookie);

    const lockedPad = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, lockedPad, '# Secret body', 0, cookie);
    assert.equal(
      (await call(server.baseUrl, 'PATCH', `/api/pads/${lockedPad}`, {
        cookie,
        body: { title: '机密标题' },
      })).status,
      200
    );
    assert.equal(
      (await call(server.baseUrl, 'POST', `/api/pads/${lockedPad}/password`, {
        cookie,
        body: { password: 'secret-trash-password' },
      })).status,
      200
    );
    await trashPad(server.baseUrl, lockedPad, cookie);

    const trashRes = await call(server.baseUrl, 'GET', '/api/trash', { cookie });
    assert.equal(trashRes.status, 200);
    const byId = new Map(trashRes.body.map((item) => [item.id, item]));
    assert.equal(byId.get(explicitPad)?.title, '归档计划');
    assert.equal(byId.get(derivedPad)?.title, '推导标题示例');
    assert.equal(byId.get(lockedPad)?.title, null);
    assert.equal(byId.get(lockedPad)?.hasPassword, true);
  } finally {
    await stopServer(server);
  }
});
