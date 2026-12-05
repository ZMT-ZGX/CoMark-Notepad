const test = require('node:test');
const assert = require('node:assert/strict');

const { installOriginFetch, spawnServer, stopServer } = require('./helpers');

// Auto-inject Origin for state-changing methods so CSRF checks pass.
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

// ── R1: snapshot generation ────────────────────────────────────────────

test('revision: first-version anchor exists right after pad creation', async () => {
  const server = await spawnServer({}, { label: 'rev-anchor' });
  try {
    const { cookie, code } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    const { status, body } = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie });
    assert.equal(status, 200);
    assert.equal(body.length, 1, 'a fresh pad must carry exactly one anchor revision');
    assert.equal(body[0].textVersion, 0);
    assert.equal(body[0].charCount, 0);
    assert.equal(body[0].authorCode, code, 'the anchor records the creating user');
  } finally {
    await stopServer(server);
  }
});

test('revision: no snapshot inside the throttle window, one after it passes', async () => {
  const server = await spawnServer(
    { REVISION_SNAPSHOT_INTERVAL_MS: '300' },
    { label: 'rev-throttle' }
  );
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    // Two quick writes inside the window: only the anchor exists.
    await putText(server.baseUrl, padId, 'first', 0, cookie);
    const list1 = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.equal(list1.length, 1, 'writes inside the throttle window must not snapshot');

    await delay(350);
    await putText(server.baseUrl, padId, 'second', 1, cookie);
    const list2 = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.equal(list2.length, 2, 'a write after the interval must snapshot');
    assert.ok(
      list2.some((r) => r.textVersion === 2 && r.charCount === 'second'.length),
      'the new snapshot carries the post-write version and body size'
    );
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
    // 3 quick writes → version 3; gap since the anchor (v0) reaches 3.
    let v = 0;
    for (let i = 0; i < 3; i++) {
      v = await putText(server.baseUrl, padId, `gap write ${i}`, v, cookie);
    }
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.ok(
      list.some((r) => r.textVersion === 3),
      'the version-gap trigger must snapshot even inside the time window'
    );
    assert.equal(list.length, 2, 'anchor + gap-triggered snapshot only');
  } finally {
    await stopServer(server);
  }
});

test('revision: ceiling prunes oldest snapshots but keeps the newest and the anchor', async () => {
  const server = await spawnServer(
    {
      REVISION_MAX_VERSION_GAP: '1',
      REVISION_SNAPSHOT_INTERVAL_MS: '600000',
      MAX_REVISIONS_PER_PAD: '3',
    },
    { label: 'rev-prune' }
  );
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    // GAP=1: every write snapshots. 6 writes → 7 total without pruning.
    let v = 0;
    for (let i = 0; i < 6; i++) {
      v = await putText(server.baseUrl, padId, `prune write ${i}`, v, cookie);
    }
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.ok(list.length <= 4, `pruning must cap revisions at 3+anchor, got ${list.length}`);
    assert.ok(list.some((r) => r.textVersion === 0), 'the first-version anchor must survive pruning');
    assert.ok(
      list.some((r) => r.textVersion === 6),
      'the newest snapshot must survive pruning'
    );
  } finally {
    await stopServer(server);
  }
});

// ── R2: revision list & preview ────────────────────────────────────────

test('revision: list carries no body; non-manager and locked pad are refused', async () => {
  const server = await spawnServer({}, { label: 'rev-authz' });
  try {
    const owner = await register(server.baseUrl);
    const other = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padId, 'owner secret body', 0, owner.cookie);

    const list = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, {
      cookie: owner.cookie,
    });
    assert.equal(list.status, 200);
    for (const rev of list.body) {
      assert.ok(!('text' in rev), 'the metadata list must never carry revision bodies');
    }

    const denied = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, {
      cookie: other.cookie,
    });
    assert.equal(denied.status, 403);

    // Lock the pad, then require a token for the list.
    await call(server.baseUrl, 'POST', `/api/pads/${padId}/password`, {
      cookie: owner.cookie,
      body: { password: 'pw123' },
    });
    const locked = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, {
      cookie: owner.cookie,
    });
    assert.equal(locked.status, 403, 'a locked pad must refuse the list without a token');
    const unlocked = await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, {
      cookie: owner.cookie,
      headers: { 'X-Pad-Token': 'invalid' },
    });
    assert.equal(unlocked.status, 403);
  } finally {
    await stopServer(server);
  }
});

test('revision: single-snapshot preview returns the body; cross-pad id is 404; non-manager 403', async () => {
  const server = await spawnServer(
    { REVISION_MAX_VERSION_GAP: '1', REVISION_SNAPSHOT_INTERVAL_MS: '600000' },
    { label: 'rev-preview' }
  );
  try {
    const owner = await register(server.baseUrl);
    const other = await register(server.baseUrl);
    const padA = await createPad(server.baseUrl, owner.cookie);
    const padB = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padA, 'body of A', 0, owner.cookie);

    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions`, { cookie: owner.cookie })).body;
    const revId = list.find((r) => r.textVersion === 1).id;

    const preview = await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions/${revId}`, {
      cookie: owner.cookie,
    });
    assert.equal(preview.status, 200);
    assert.equal(preview.body.text, 'body of A');
    assert.equal(preview.body.authorName, null);

    const cross = await call(server.baseUrl, 'GET', `/api/pads/${padB}/revisions/${revId}`, {
      cookie: owner.cookie,
    });
    assert.equal(cross.status, 404);
    assert.equal(cross.body.code, 'revision-not-found');

    const denied = await call(server.baseUrl, 'GET', `/api/pads/${padA}/revisions/${revId}`, {
      cookie: other.cookie,
    });
    assert.equal(denied.status, 403);
  } finally {
    await stopServer(server);
  }
});

// ── R3: rollback ───────────────────────────────────────────────────────

test('revision: rollback restores the body, bumps the version, keeps a pre-rollback snapshot', async () => {
  const server = await spawnServer(
    { REVISION_MAX_VERSION_GAP: '1', REVISION_SNAPSHOT_INTERVAL_MS: '600000' },
    { label: 'rev-rollback' }
  );
  try {
    const { cookie, code } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    const v1 = await putText(server.baseUrl, padId, 'version one body', 0, cookie);
    const v2 = await putText(server.baseUrl, padId, 'version two body', v1, cookie);

    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    const anchor = list.find((r) => r.textVersion === 0);

    const restore = await call(
      server.baseUrl,
      'POST',
      `/api/pads/${padId}/revisions/${anchor.id}/restore`,
      { cookie, body: { baseVersion: v2 } }
    );
    assert.equal(restore.status, 200, JSON.stringify(restore.body));
    assert.equal(restore.body.ok, true);

    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(pad.body.text, '', 'the body must equal the anchor snapshot (empty)');
    assert.equal(pad.body.textVersion, v2 + 1, 'rollback walks the normal version protocol');

    const after = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    const preSnapshot = after.find((r) => r.textVersion === v2);
    assert.ok(preSnapshot, 'the pre-rollback state must be preserved as a snapshot');
    const preview = await call(
      server.baseUrl,
      'GET',
      `/api/pads/${padId}/revisions/${preSnapshot.id}`,
      { cookie }
    );
    assert.equal(preview.body.text, 'version two body', 'pre-rollback snapshot holds the replaced body');

    // The author code of the forced snapshot is the roller-backer.
    assert.equal(preSnapshot.authorCode, code);
  } finally {
    await stopServer(server);
  }
});

test('revision: conflicting rollback is 409 with zero side effects', async () => {
  const server = await spawnServer(
    { REVISION_MAX_VERSION_GAP: '1', REVISION_SNAPSHOT_INTERVAL_MS: '600000' },
    { label: 'rev-conflict' }
  );
  try {
    const { cookie } = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, cookie);
    const v1 = await putText(server.baseUrl, padId, 'conflict body', 0, cookie);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    const anchor = list.find((r) => r.textVersion === 0);
    const countBefore = list.length;

    // Stale baseVersion → 409, body unchanged, no snapshots written.
    const restore = await call(
      server.baseUrl,
      'POST',
      `/api/pads/${padId}/revisions/${anchor.id}/restore`,
      { cookie, body: { baseVersion: v1 - 1 } }
    );
    assert.equal(restore.status, 409);
    assert.equal(restore.body.conflict, true);

    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
    assert.equal(pad.body.text, 'conflict body', 'a conflicting rollback must not touch the body');
    const listAfter = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie })).body;
    assert.equal(listAfter.length, countBefore, 'a conflicting rollback must write no snapshots');

    // Missing baseVersion → 400 (schema), also zero side effects.
    const missing = await call(
      server.baseUrl,
      'POST',
      `/api/pads/${padId}/revisions/${anchor.id}/restore`,
      { cookie, body: {} }
    );
    assert.equal(missing.status, 400);
  } finally {
    await stopServer(server);
  }
});

test('revision: rollback is rejected for non-managers (canManagePad, not just write access)', async () => {
  const server = await spawnServer(
    { REVISION_MAX_VERSION_GAP: '1', REVISION_SNAPSHOT_INTERVAL_MS: '600000' },
    { label: 'rev-perm' }
  );
  try {
    const owner = await register(server.baseUrl);
    const member = await register(server.baseUrl);
    const padId = await createPad(server.baseUrl, owner.cookie);
    await putText(server.baseUrl, padId, 'owner content', 0, owner.cookie);
    const list = (await call(server.baseUrl, 'GET', `/api/pads/${padId}/revisions`, { cookie: owner.cookie })).body;
    const anchor = list.find((r) => r.textVersion === 0);

    const denied = await call(
      server.baseUrl,
      'POST',
      `/api/pads/${padId}/revisions/${anchor.id}/restore`,
      { cookie: member.cookie, body: { baseVersion: 1 } }
    );
    assert.equal(denied.status, 403);
    const pad = await call(server.baseUrl, 'GET', `/api/pads/${padId}`, { cookie: owner.cookie });
    assert.equal(pad.body.text, 'owner content', 'body untouched after a denied rollback');
  } finally {
    await stopServer(server);
  }
});
