const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const { installOriginFetch, spawnServer, stopServer, stopServerKeepData } = require('./helpers');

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

// Shared core server A: <= 6 DELETE /api/pads calls (well under 10/15m limit).
test.describe('trash core semantics (shared server)', () => {
  let server;
  let owner;
  let other;

  test.before(async () => {
    server = await spawnServer(
      { ADMIN_TOKEN: ADMIN, FTS_SYNC_DEBOUNCE_MS: '100' },
      { label: 'trash-a' }
    );
    owner = await register(server.baseUrl);
    other = await register(server.baseUrl);
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('soft delete hides the pad from state, search, detail and revisions', async () => {
    const padId = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padId, 'soft delete body', 0, owner.cookie);
    await trashPad(server.baseUrl, padId, owner.cookie);

    const state = await call(server.baseUrl, 'GET', '/api/state', { cookie: owner.cookie });
    assert.ok(!state.body.pads.some((p) => p.id === padId));
    const search = await call(server.baseUrl, 'GET', '/api/search?q=delete', { cookie: owner.cookie });
    assert.ok(!(search.body.results || []).some((r) => r.id === padId));
    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie })).status, 404);
    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie })).status, 404);
  });

  test('attachments are frozen while trashed and downloadable after restore', async () => {
    const padId = await createPad(server.baseUrl, owner.cookie);
    const formData = new FormData();
    formData.append('padId', String(padId));
    formData.append('file', new Blob(['attachment payload']), 'note.txt');
    const up = await fetch(`${server.baseUrl}/api/upload`, {
      method: 'POST',
      headers: { Cookie: owner.cookie },
      body: formData,
    });
    assert.equal(up.status, 200);
    const file = await up.json();
    await putText(server.baseUrl, padId, `see /api/files/${file.id}`, 0, owner.cookie);

    await trashPad(server.baseUrl, padId, owner.cookie);
    await delay(250);

    const dl1 = await fetch(`${server.baseUrl}/api/files/${file.id}`, { headers: { Cookie: owner.cookie } });
    assert.equal(dl1.status, 404);
    assert.ok(fs.existsSync(path.join(server.dataDir, 'files', file.filename)));

    const restore = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie: owner.cookie });
    assert.equal(restore.status, 200, JSON.stringify(restore.body));
    const dl2 = await fetch(`${server.baseUrl}/api/files/${file.id}`, { headers: { Cookie: owner.cookie } });
    assert.equal(dl2.status, 200);
    assert.equal(await dl2.text(), 'attachment payload');
    const state = await call(server.baseUrl, 'GET', '/api/state', { cookie: owner.cookie });
    assert.ok(state.body.pads.some((p) => p.id === padId));
  });

  test('restore preserves SHA256/version/password and rejects 409/403/404 invalid restores', async () => {
    const padId = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padId, 'integrity check body 🔒', 0, owner.cookie);
    const before = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie });
    const hashBefore = sha256(before.body.text);
    await call(server.baseUrl, 'POST', `/api/pads/${padId}/password`, {
      cookie: owner.cookie,
      body: { password: 'padpw' },
    });

    const active = await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie: owner.cookie });
    assert.equal(active.status, 409);
    assert.equal(active.body.code, 'not-in-trash');

    await trashPad(server.baseUrl, padId, owner.cookie);
    assert.equal((await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie: other.cookie })).status, 403);
    assert.equal((await call(server.baseUrl, 'POST', '/api/trash/9999/restore', { cookie: owner.cookie })).status, 404);

    assert.equal((await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie: owner.cookie })).status, 200);
    const after = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie });
    assert.equal(after.status, 403);
    assert.equal(after.body.hasPassword, true);

    const unlock = await call(server.baseUrl, 'POST', `/api/pads/${padId}/unlock`, {
      cookie: owner.cookie,
      body: { password: 'padpw' },
    });
    assert.equal(unlock.status, 200);
    const padHeaders = { 'X-Pad-Token': unlock.body.token };
    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie, headers: padHeaders });
    assert.equal(pad.status, 200);
    assert.equal(sha256(pad.body.text), hashBefore);
    assert.equal(pad.body.textVersion, before.body.textVersion);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie, headers: padHeaders })).body;
    assert.ok(list.length > 0);
  });

  test('purge wipes pad, files and search hits permanently, enforcing 409 active and manage rights', async () => {
    const padA = await createPad(server.baseUrl, owner.cookie);
    const formData = new FormData();
    formData.append('padId', String(padA));
    formData.append('file', new Blob(['purge me']), 'gone.txt');
    const up = await fetch(`${server.baseUrl}/api/upload`, {
      method: 'POST',
      headers: { Cookie: owner.cookie },
      body: formData,
    });
    const file = await up.json();
    await putText(server.baseUrl, padA, 'purge marker zzyyxx + /api/files/' + file.id, 0, owner.cookie);
    await trashPad(server.baseUrl, padA, owner.cookie);

    const purge = await call(server.baseUrl, 'DELETE', `/api/trash/${padA}`, { cookie: owner.cookie });
    assert.equal(purge.status, 200, JSON.stringify(purge.body));
    assert.equal(purge.body.deletedFiles, 1);
    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padA}`, { cookie: owner.cookie })).status, 404);
    assert.ok(!((await call(server.baseUrl, 'GET', '/api/search?q=zzyyxx', { cookie: owner.cookie })).body.results || []).some((r) => r.id === padA));
    assert.equal((await call(server.baseUrl, 'POST', `/api/trash/${padA}/restore`, { cookie: owner.cookie })).status, 404);
    await delay(300);
    assert.ok(!fs.existsSync(path.join(server.dataDir, 'files', file.filename)));
    assert.equal((await call(server.baseUrl, 'GET', `/api/files/${file.id}`, { cookie: owner.cookie })).status, 404);

    const padB = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padB, 'not trashed yet', 0, owner.cookie);
    const active = await call(server.baseUrl, 'DELETE', `/api/trash/${padB}`, { cookie: owner.cookie });
    assert.equal(active.status, 409);
    assert.equal(active.body.code, 'not-in-trash');
    await trashPad(server.baseUrl, padB, owner.cookie);
    assert.equal((await call(server.baseUrl, 'DELETE', `/api/trash/${padB}`, { cookie: other.cookie })).status, 403);
    assert.equal((await call(server.baseUrl, 'DELETE', `/api/trash/${padB}`, { admin: ADMIN })).status, 200);
  });
});

// Shared server B: forced-snapshot + trash listing & title visibility (6 DELETEs total <= 10/15m).
test.describe('trash final snapshot and list visibility (shared server)', () => {
  let server;
  let alice;
  let bob;

  test.before(async () => {
    server = await spawnServer(
      { REVISION_SNAPSHOT_INTERVAL_MS: '600000', REVISION_MAX_VERSION_GAP: '1' },
      { label: 'trash-b' }
    );
    alice = await register(server.baseUrl);
    bob = await register(server.baseUrl);
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('forced final snapshot holds the pre-delete body across restore', async () => {
    const padId = await createPad(server.baseUrl, alice.cookie);
    const v = await putText(server.baseUrl, padId, 'final body before trash', 0, alice.cookie);
    await trashPad(server.baseUrl, padId, alice.cookie);
    await call(server.baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie: alice.cookie });

    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: alice.cookie })).body;
    assert.equal(list[0].textVersion, v);
    const preview = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions/${list[0].id}`, {
      cookie: alice.cookie,
    });
    assert.equal(preview.body.text, 'final body before trash');
  });

  test('trash list isolates by manage rights and reveals titles only for unlocked pads', async () => {
    const alicePad = await createPad(server.baseUrl, alice.cookie);
    const bobPad = await createPad(server.baseUrl, bob.cookie);
    await trashPad(server.baseUrl, alicePad, alice.cookie);
    await trashPad(server.baseUrl, bobPad, bob.cookie);

    const aliceView = (await call(server.baseUrl, 'GET', '/api/trash', { cookie: alice.cookie })).body;
    assert.ok(aliceView.some((p) => p.id === alicePad));
    assert.ok(!aliceView.some((p) => p.id === bobPad));
    for (const entry of aliceView) {
      assert.ok('deletedAt' in entry && 'expiresAt' in entry);
    }

    const explicitPad = await createPad(server.baseUrl, bob.cookie);
    await putText(server.baseUrl, explicitPad, '# Body line', 0, bob.cookie);
    assert.equal((await call(server.baseUrl, 'PATCH', `/api/pads/${explicitPad}`, { cookie: bob.cookie, body: { title: '归档计划' } })).status, 200);
    await trashPad(server.baseUrl, explicitPad, bob.cookie);

    const derivedPad = await createPad(server.baseUrl, bob.cookie);
    await putText(server.baseUrl, derivedPad, '# 推导标题示例\n正文内容', 0, bob.cookie);
    await trashPad(server.baseUrl, derivedPad, bob.cookie);

    const lockedPad = await createPad(server.baseUrl, bob.cookie);
    await putText(server.baseUrl, lockedPad, '# Secret body', 0, bob.cookie);
    assert.equal((await call(server.baseUrl, 'PATCH', `/api/pads/${lockedPad}`, { cookie: bob.cookie, body: { title: '机密标题' } })).status, 200);
    assert.equal((await call(server.baseUrl, 'POST', `/api/pads/${lockedPad}/password`, { cookie: bob.cookie, body: { password: 'secret-trash-password' } })).status, 200);
    await trashPad(server.baseUrl, lockedPad, bob.cookie);

    const trashRes = await call(server.baseUrl, 'GET', '/api/trash', { cookie: bob.cookie });
    assert.equal(trashRes.status, 200);
    const byId = new Map(trashRes.body.map((item) => [item.id, item]));
    assert.equal(byId.get(explicitPad)?.title, '归档计划');
    assert.equal(byId.get(derivedPad)?.title, '推导标题示例');
    assert.equal(byId.get(lockedPad)?.title, null);
    assert.equal(byId.get(lockedPad)?.hasPassword, true);
  });
});

// Tests requiring restart / backdated SQLite state / dedicated limits stay isolated.
test('trash: soft-deleted content stays unsearchable across a restart (reconcile leak regression)', async () => {
  const server = await spawnServer({}, { label: 'trash-leak' });
  let server2 = null;
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'xwjqtleak secret phrase', 0, cookie);
    await trashPad(server.baseUrl, padId, cookie);

    await stopServerKeepData(server);
    server2 = await spawnServer({ DATA_DIR: server.dataDir }, { label: 'trash-leak2' });

    const search = await call(server2.baseUrl, 'GET', '/api/search?q=xwjqtleak', { cookie });
    assert.ok(!(search.body.results || []).some((r) => r.id === padId));
    assert.equal((await call(server2.baseUrl, 'GET', `/api/pads/${padId}`, { cookie })).status, 404);
  } finally {
    if (server2) await stopServer(server2);
    else fs.rmSync(server.dataDir, { recursive: true, force: true });
  }
});

test('trash: TTL sweep purges expired entries at boot and the process stays healthy', async () => {
  const server = await spawnServer({ TRASH_TTL_DAYS: '1' }, { label: 'trash-ttl1' });
  let server2 = null;
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'expired trash body', 0, cookie);
    await trashPad(server.baseUrl, padId, cookie);

    await stopServerKeepData(server);
    const Database = require('better-sqlite3');
    const db = new Database(path.join(server.dataDir, 'store.db'));
    db.prepare('UPDATE pads SET deleted_at = ? WHERE id = ?').run(Date.now() - 2 * 86400000, padId);
    db.close();

    server2 = await spawnServer({ DATA_DIR: server.dataDir, TRASH_TTL_DAYS: '1' }, { label: 'trash-ttl2' });
    assert.equal((await call(server2.baseUrl, 'GET', '/api/health')).status, 200);
    await delay(300);
    const trashList = await call(server2.baseUrl, 'GET', '/api/trash', { cookie });
    assert.ok(!trashList.body.some((p) => p.id === padId));
    assert.equal((await call(server2.baseUrl, 'GET', `/api/pads/${padId}`, { cookie })).status, 404);
    const freshId = await createPad(server2.baseUrl, cookie);
    await trashPad(server2.baseUrl, freshId, cookie);
    assert.ok((await call(server2.baseUrl, 'GET', '/api/trash', { cookie })).body.some((p) => p.id === freshId));
  } finally {
    if (server2) await stopServer(server2);
    else fs.rmSync(server.dataDir, { recursive: true, force: true });
  }
});

test('trash: soft-deleted pads do not count toward the MAX_PADS ceiling', async () => {
  const PAD_CEILING = 50;
  const server = await spawnServer({}, { label: 'trash-quota' });
  let server2 = null;
  try {
    const { code, cookie } = await register(server.baseUrl);
    await stopServerKeepData(server);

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
    assert.equal((await call(server2.baseUrl, 'POST', '/api/pads', { cookie })).status, 200);
    for (let i = 1; i < PAD_CEILING; i++) {
      assert.equal((await call(server2.baseUrl, 'POST', '/api/pads', { cookie })).status, 200);
    }
    const overflow = await call(server2.baseUrl, 'POST', '/api/pads', { cookie });
    assert.equal(overflow.status, 400);
    assert.match(overflow.body.error, /Maximum 50 pads reached/);
  } finally {
    if (server2) await stopServer(server2);
    else fs.rmSync(server.dataDir, { recursive: true, force: true });
  }
});
