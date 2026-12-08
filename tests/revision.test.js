const test = require('node:test');
const assert = require('node:assert/strict');

const { installOriginFetch, spawnServer, stopServer } = require('./helpers');

installOriginFetch();

async function register(baseUrl) {
  const res = await fetch(`${baseUrl}/api/auth/register`, { method: 'POST' });
  const body = await res.json();
  return { code: body.code, cookie: res.headers.get('set-cookie').split(';')[0] };
}

async function call(baseUrl, method, urlPath, { cookie, body, headers } = {}) {
  const h = { 'Content-Type': 'application/json', ...(headers || {}) };
  if (cookie) h.Cookie = cookie;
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

const delay = (ms) => new Promise((r) => setTimeout(r, ms));

test('revision: no snapshot inside the throttle window, one after it passes', async () => {
  const server = await spawnServer({ REVISION_SNAPSHOT_INTERVAL_MS: '300' }, { label: 'rev-throttle' });
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    await putText(server.baseUrl, padId, 'first', 0, cookie);
    const list1 = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.equal(list1.length, 1);

    await delay(350);
    await putText(server.baseUrl, padId, 'second', 1, cookie);
    const list2 = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.equal(list2.length, 2);
    assert.ok(list2.some((r) => r.textVersion === 2 && r.charCount === 'second'.length));
  } finally {
    await stopServer(server);
  }
});

test('revision: version-gap threshold forces a snapshot inside the window', async () => {
  const server = await spawnServer(
    { REVISION_MAX_VERSION_GAP: '3', REVISION_SNAPSHOT_INTERVAL_MS: '600000' },
    { label: 'rev-gap' }
  );
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    let v = 0;
    for (let i = 0; i < 3; i++) v = await putText(server.baseUrl, padId, `gap write ${i}`, v, cookie);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.ok(list.some((r) => r.textVersion === 3));
    assert.equal(list.length, 2);
  } finally {
    await stopServer(server);
  }
});

test('revision: ceiling prunes oldest snapshots but keeps the newest and the anchor', async () => {
  const server = await spawnServer(
    { REVISION_MAX_VERSION_GAP: '1', REVISION_SNAPSHOT_INTERVAL_MS: '600000', MAX_REVISIONS_PER_PAD: '3' },
    { label: 'rev-prune' }
  );
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    let v = 0;
    for (let i = 0; i < 6; i++) v = await putText(server.baseUrl, padId, `prune write ${i}`, v, cookie);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.ok(list.length <= 4);
    assert.ok(list.some((r) => r.textVersion === 0));
    assert.ok(list.some((r) => r.textVersion === 6));
  } finally {
    await stopServer(server);
  }
});

test.describe('revision list, preview, and rollback (shared server)', () => {
  let server;
  let owner;
  let other;

  test.before(async () => {
    server = await spawnServer(
      { REVISION_MAX_VERSION_GAP: '1', REVISION_SNAPSHOT_INTERVAL_MS: '600000' },
      { label: 'rev-shared' }
    );
    owner = await register(server.baseUrl);
    other = await register(server.baseUrl);
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('anchor creation, metadata-only list authz, and scoped snapshot preview', async () => {
    const padA = await createPad(server.baseUrl, owner.cookie);
    const padB = await createPad(server.baseUrl, owner.cookie);

    const anchorList = await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions`, { cookie: owner.cookie });
    assert.equal(anchorList.status, 200);
    assert.equal(anchorList.body.length, 1);
    assert.equal(anchorList.body[0].textVersion, 0);
    assert.equal(anchorList.body[0].charCount, 0);
    assert.equal(anchorList.body[0].authorCode, owner.code);

    await putText(server.baseUrl, padA, 'body of A', 0, owner.cookie);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions`, { cookie: owner.cookie })).body;
    for (const rev of list) assert.ok(!('text' in rev));

    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions`, { cookie: other.cookie })).status, 403);

    const revId = list.find((r) => r.textVersion === 1).id;
    const preview = await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions/${revId}`, { cookie: owner.cookie });
    assert.equal(preview.status, 200);
    assert.equal(preview.body.text, 'body of A');
    assert.equal(preview.body.authorName, null);

    const cross = await call(server.baseUrl, 'GET', `/api/pads/${padB}/revisions/${revId}`, { cookie: owner.cookie });
    assert.equal(cross.status, 404);
    assert.equal(cross.body.code, 'revision-not-found');
    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions/${revId}`, { cookie: other.cookie })).status, 403);

    await call(server.baseUrl, 'POST', `/api/pads/${padA}/password`, {
      cookie: owner.cookie,
      body: { password: 'pw123' },
    });
    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions`, { cookie: owner.cookie })).status, 403);
    assert.equal(
      (await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions`, {
        cookie: owner.cookie,
        headers: { 'X-Pad-Token': 'invalid' },
      })).status,
      403
    );
  });

  test('rollback restores the body, bumps the version, and keeps a pre-rollback snapshot', async () => {
    const padId = await createPad(server.baseUrl, owner.cookie);
    const v1 = await putText(server.baseUrl, padId, 'version one body', 0, owner.cookie);
    const v2 = await putText(server.baseUrl, padId, 'version two body', v1, owner.cookie);

    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie })).body;
    const anchor = list.find((r) => r.textVersion === 0);

    const restore = await call(server.baseUrl, 'POST', `/api/pads/${padId}/revisions/${anchor.id}/restore`, {
      cookie: owner.cookie,
      body: { baseVersion: v2 },
    });
    assert.equal(restore.status, 200);
    assert.equal(restore.body.ok, true);

    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie });
    assert.equal(pad.body.text, '');
    assert.equal(pad.body.textVersion, v2 + 1);

    const after = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie })).body;
    const preSnapshot = after.find((r) => r.textVersion === v2);
    assert.ok(preSnapshot);
    const preview = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions/${preSnapshot.id}`, {
      cookie: owner.cookie,
    });
    assert.equal(preview.body.text, 'version two body');
    assert.equal(preSnapshot.authorCode, owner.code);
  });

  test('rollback rejects baseVersion conflicts (409/400) and non-managers (403) with zero side effects', async () => {
    const padId = await createPad(server.baseUrl, owner.cookie);
    const v1 = await putText(server.baseUrl, padId, 'conflict body', 0, owner.cookie);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie })).body;
    const anchor = list.find((r) => r.textVersion === 0);
    const countBefore = list.length;

    const restore = await call(server.baseUrl, 'POST', `/api/pads/${padId}/revisions/${anchor.id}/restore`, {
      cookie: owner.cookie,
      body: { baseVersion: v1 - 1 },
    });
    assert.equal(restore.status, 409);
    assert.equal(restore.body.conflict, true);

    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie });
    assert.equal(pad.body.text, 'conflict body');
    const listAfter = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie })).body;
    assert.equal(listAfter.length, countBefore);

    assert.equal(
      (await call(server.baseUrl, 'POST', `/api/pads/${padId}/revisions/${anchor.id}/restore`, {
        cookie: owner.cookie,
        body: {},
      })).status,
      400
    );

    const denied = await call(server.baseUrl, 'POST', `/api/pads/${padId}/revisions/${anchor.id}/restore`, {
      cookie: other.cookie,
      body: { baseVersion: v1 },
    });
    assert.equal(denied.status, 403);
    assert.equal((await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie })).body.text, 'conflict body');
  });
});
