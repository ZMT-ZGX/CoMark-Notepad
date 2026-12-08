const test = require('node:test');
const assert = require('node:assert/strict');
const WebSocket = require('ws');

const { installOriginFetch, spawnServer, stopServer } = require('./helpers');

installOriginFetch();

const ADMIN = 'secret-token';
const GATED_ENV = { WRITE_ACCESS_MODE: 'gated', WRITE_PASSPHRASES: 'team2026', ADMIN_TOKEN: ADMIN };

async function register(baseUrl) {
  const res = await fetch(`${baseUrl}/api/auth/register`, { method: 'POST' });
  const body = await res.json();
  return { code: body.code, cookie: res.headers.get('set-cookie').split(';')[0] };
}

async function call(baseUrl, method, urlPath, { cookie, body, admin } = {}) {
  const headers = { 'Content-Type': 'application/json' };
  if (cookie) headers.Cookie = cookie;
  if (admin) headers['X-Admin-Token'] = admin;
  const res = await fetch(`${baseUrl}${urlPath}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  let json = null;
  try {
    json = await res.json();
  } catch {}
  return { status: res.status, body: json };
}

function writeRequests(baseUrl, cookie, padId = 1) {
  const form = new FormData();
  form.append('file', new Blob(['hello']), 'note.txt');
  form.append('padId', String(padId));

  return [
    {
      name: 'POST /api/upload',
      run: async () => {
        const r = await fetch(`${baseUrl}/api/upload`, {
          method: 'POST',
          headers: { Cookie: cookie },
          body: form,
        });
        let b = null;
        try {
          b = await r.json();
        } catch {}
        return { status: r.status, body: b };
      },
    },
    { name: 'DELETE /api/files/:id', run: () => call(baseUrl, 'DELETE', '/api/files/missing', { cookie }) },
    { name: 'DELETE /api/files (clear)', run: () => call(baseUrl, 'DELETE', '/api/files', { cookie, body: { padId } }) },
    { name: 'PUT /api/pads/:id/text', run: () => call(baseUrl, 'PUT', `/api/pads/${padId}/text`, { cookie, body: { text: 'x' } }) },
    { name: 'POST /api/pads/:id/text', run: () => call(baseUrl, 'POST', `/api/pads/${padId}/text`, { cookie, body: { text: 'x' } }) },
    { name: 'PATCH /api/pads/:id', run: () => call(baseUrl, 'PATCH', `/api/pads/${padId}`, { cookie, body: { title: 'new title' } }) },
    { name: 'POST /api/pads (create)', run: () => call(baseUrl, 'POST', '/api/pads', { cookie, body: {} }) },
    { name: 'POST /api/pads/:id/password', run: () => call(baseUrl, 'POST', `/api/pads/${padId}/password`, { cookie, body: { password: 'x' } }) },
    { name: 'DELETE /api/pads/:id', run: () => call(baseUrl, 'DELETE', `/api/pads/${padId}`, { cookie }) },
    { name: 'POST /api/pads/:id/revisions/:rid/restore', run: () => call(baseUrl, 'POST', `/api/pads/${padId}/revisions/999/restore`, { cookie, body: { baseVersion: 0 } }) },
    { name: 'POST /api/trash/:id/restore', run: () => call(baseUrl, 'POST', `/api/trash/${padId}/restore`, { cookie }) },
    { name: 'DELETE /api/trash/:id', run: () => call(baseUrl, 'DELETE', `/api/trash/${padId}`, { cookie }) },
    { name: 'POST /api/invitations', run: () => call(baseUrl, 'POST', '/api/invitations', { cookie, body: { maxUses: 1 } }) },
    { name: 'POST /api/convert/:fileId', run: () => call(baseUrl, 'POST', '/api/convert/missing', { cookie, body: {} }) },
  ];
}

test('open mode: gate never fires and display name updates /api/auth/me', async () => {
  const server = await spawnServer({}, { label: 'wa-open', timeoutMs: 8000 });
  try {
    const { cookie } = await register(server.baseUrl);
    for (const req of writeRequests(server.baseUrl, cookie)) {
      const { status, body } = await req.run();
      if (status === 403) {
        assert.notEqual(
          body?.code,
          'WRITE_REQUIRED',
          `${req.name} must not be blocked by the gate in open mode`
        );
      }
    }

    const res = await fetch(`${server.baseUrl}/api/auth/me`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: JSON.stringify({ displayName: '张三' }),
    });
    assert.equal(res.status, 200);
    const me = await (await fetch(`${server.baseUrl}/api/auth/me`, { headers: { Cookie: cookie } })).json();
    assert.equal(me.displayName, '张三');
  } finally {
    await stopServer(server);
  }
});

test.describe('gated mode', () => {
  let server;
  let member;

  test.before(async () => {
    server = await spawnServer(GATED_ENV, { label: 'wa-gated', timeoutMs: 8000 });
    const boot = await fetch(`${server.baseUrl}/api/pads`, {
      method: 'POST',
      headers: { 'X-Admin-Token': ADMIN, Origin: server.baseUrl },
    });
    if (!boot.ok) {
      await stopServer(server);
      throw new Error(`bootstrap pad failed: ${boot.status}`);
    }
    member = await register(server.baseUrl);
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('member list requires admin token while read paths stay open', async () => {
    const denied = await call(server.baseUrl, 'GET', '/api/members', { cookie: member.cookie });
    assert.equal(denied.status, 403);

    const res = await fetch(`${server.baseUrl}/api/members`, {
      headers: { 'X-Admin-Token': ADMIN },
    });
    assert.equal(res.status, 200);
    const body = await res.json();
    assert.equal(body.members.length, 1);
    assert.equal(body.members[0].writeAccess.allowed, false);

    for (const p of ['/api/state', '/api/pads/1', '/api/convert/capabilities', '/api/auth/me']) {
      const r = await fetch(`${server.baseUrl}${p}`, { headers: { Cookie: member.cookie } });
      assert.equal(r.status, 200, `${p} must stay readable in gated mode`);
    }
  });

  test('blocks all 14 HTTP write paths and WebSocket edits (4405) without a grant, while allowing invite revocation', async () => {
    for (const req of writeRequests(server.baseUrl, member.cookie)) {
      const res = await req.run();
      assert.equal(res.status, 403, `${req.name} must be blocked in gated mode`);
      assert.equal(res.body?.code, 'WRITE_REQUIRED', `${req.name} must carry the gate code`);
    }

    const revokeNoGrant = await call(server.baseUrl, 'DELETE', '/api/invitations/nonexistent', {
      cookie: member.cookie,
    });
    assert.equal(revokeNoGrant.status, 404);
    assert.notEqual(revokeNoGrant.body?.code, 'WRITE_REQUIRED');

    const code = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`${server.wsUrl}/?pad=1`, { headers: { Cookie: member.cookie } });
      let sawDenied = false;
      ws.on('message', (raw) => {
        if (JSON.parse(String(raw)).type === 'write-denied') sawDenied = true;
      });
      ws.on('open', () => {
        ws.send(JSON.stringify({ type: 'patch', padId: 1, data: '', baseVersion: 0 }));
      });
      ws.on('close', (c) => {
        assert.equal(c, 4405);
        assert.equal(sawDenied, true);
        resolve(c);
      });
      ws.on('error', reject);
      setTimeout(() => reject(new Error('timed out waiting for close')), 5000);
    });
    assert.equal(code, 4405);
  });

  test('redeeming a passphrase opens writes, wrong phrase fails, and release blocks writes', async () => {
    const user = await register(server.baseUrl);
    const wrong = await call(server.baseUrl, 'POST', '/api/write-access/redeem', {
      cookie: user.cookie,
      body: { passphrase: 'nope' },
    });
    assert.equal(wrong.status, 403);
    assert.equal(wrong.body.code, 'INVALID_PASSPHRASE');

    const ok = await call(server.baseUrl, 'POST', '/api/write-access/redeem', {
      cookie: user.cookie,
      body: { passphrase: 'team2026' },
    });
    assert.equal(ok.status, 200);
    assert.equal(ok.body.writeAccess.allowed, true);
    assert.equal(ok.body.writeAccess.source, 'passphrase');
    assert.equal(ok.body.writeAccess.permanent, false);

    const created = await call(server.baseUrl, 'POST', '/api/pads', { cookie: user.cookie, body: {} });
    assert.equal(created.status, 200);
    const write = await call(server.baseUrl, 'PUT', `/api/pads/${created.body.id}/text`, {
      cookie: user.cookie,
      body: { text: 'now allowed', baseVersion: 0 },
    });
    assert.equal(write.status, 200);

    const createdInvite = await call(server.baseUrl, 'POST', '/api/invitations', {
      cookie: user.cookie,
      body: { maxUses: 1 },
    });
    assert.equal(createdInvite.status, 200);
    const inviteToken = createdInvite.body.token;

    const released = await call(server.baseUrl, 'DELETE', '/api/write-access/release', { cookie: user.cookie });
    assert.equal(released.status, 200);
    const blocked = await call(server.baseUrl, 'POST', '/api/pads', { cookie: user.cookie, body: {} });
    assert.equal(blocked.status, 403);

    const revokedAfterRelease = await call(server.baseUrl, 'DELETE', `/api/invitations/${inviteToken}`, {
      cookie: user.cookie,
    });
    assert.equal(revokedAfterRelease.status, 200);
  });

  test('admin can grant/revoke permanent write access and passphrase does not downgrade it', async () => {
    const user = await register(server.baseUrl);
    const blocked = await call(server.baseUrl, 'POST', '/api/pads', { cookie: user.cookie, body: {} });
    assert.equal(blocked.status, 403);

    const granted = await call(server.baseUrl, 'POST', `/api/members/${user.code}/write`, {
      admin: ADMIN,
    });
    assert.equal(granted.status, 200);
    assert.equal(granted.body.grant.expiresAt, null);

    const created = await call(server.baseUrl, 'POST', '/api/pads', { cookie: user.cookie, body: {} });
    assert.equal(created.status, 200);

    const redeemed = await call(server.baseUrl, 'POST', '/api/write-access/redeem', {
      cookie: user.cookie,
      body: { passphrase: 'team2026' },
    });
    assert.equal(redeemed.status, 200);

    const status = await call(server.baseUrl, 'GET', '/api/write-access/status', { cookie: user.cookie });
    assert.equal(status.body.writeAccess.permanent, true);
    assert.equal(status.body.writeAccess.source, 'admin');
    assert.equal(status.body.writeAccess.expiresAt, null);

    await call(server.baseUrl, 'DELETE', `/api/members/${user.code}/write`, { admin: ADMIN });
    const afterRevoke = await call(server.baseUrl, 'POST', '/api/pads', { cookie: user.cookie, body: {} });
    assert.equal(afterRevoke.status, 403);
  });
});
