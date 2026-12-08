const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const WebSocket = require('ws');

const { installOriginFetch, getPristineFetch, spawnServer, stopServer } = require('./helpers');

installOriginFetch();

function startServer(extraEnv = {}, { bootstrap = true } = {}) {
  return spawnServer(extraEnv).then(async (server) => {
    if (!bootstrap) return server;
    try {
      const res = await fetch(`${server.baseUrl}/api/pads`, {
        method: 'POST',
        headers: { Origin: extraEnv.PUBLIC_ORIGIN || server.baseUrl },
      });
      if (!res.ok) throw new Error(`bootstrap pad failed: ${res.status}`);
    } catch (e) {
      await stopServer(server);
      throw e;
    }
    return server;
  });
}

function extractCookie(res) {
  const raw = res.headers.get('set-cookie');
  const match = raw && raw.match(/session_token=([^;]+)/);
  return match ? match[1] : null;
}

function cookieHeader(cookie) {
  return { Cookie: `session_token=${cookie}` };
}

async function registerUser(baseUrl, headers = {}) {
  const res = await fetch(`${baseUrl}/api/auth/register`, { method: 'POST', headers });
  assert.equal(res.status, 200, 'registration should succeed');
  const data = await res.json();
  const cookie = extractCookie(res);
  assert.ok(cookie, 'registration should set a session cookie');
  return { code: data.code, token: cookie, cookie };
}

// ── Shared Default Server (<= 5 registrations, 0 pad deletes) ──────────

test.describe('identity, invitations, and ACL (shared default server)', () => {
  let server;
  let alice;
  let bob;

  test.before(async () => {
    server = await startServer();
    alice = await registerUser(server.baseUrl);
    bob = await registerUser(server.baseUrl);
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('auth: HttpOnly 3-part cookie, custom TTL, verify endpoint, /api/auth/me, malformed WS cookie, and public pad compat', async () => {
    const regRes = await fetch(`${server.baseUrl}/api/auth/register`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ expiresInDays: 7 }),
    });
    assert.equal(regRes.status, 200);
    const regData = await regRes.json();
    assert.equal(regData.code.length, 8);
    assert.equal(regData.expiresInDays, 7);
    assert.equal(regData.token, undefined, 'token must not be exposed in JSON body');
    const customCookie = extractCookie(regRes);
    assert.ok(customCookie);

    const parts = alice.token.split('.');
    assert.equal(parts.length, 3);
    assert.equal(parts[0].length, 8);
    assert.ok(parts[1].length > 0);
    assert.equal(parts[2].length, 64);

    // Valid, invalid, and expired/forged token verification
    const valid = await (
      await fetch(`${server.baseUrl}/api/auth/verify`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token: alice.token }),
      })
    ).json();
    assert.equal(valid.valid, true);
    assert.equal(valid.code, alice.code);

    for (const badToken of ['fake.token', `${alice.code}.${Math.floor(Date.now() / 1000 - 3600).toString(36)}.a]`]) {
      const bad = await (
        await fetch(`${server.baseUrl}/api/auth/verify`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ token: badToken }),
        })
      ).json();
      assert.equal(bad.valid, false);
    }

    // /api/auth/me with and without cookie
    const me = await fetch(`${server.baseUrl}/api/auth/me`, { headers: cookieHeader(customCookie) });
    assert.equal(me.status, 200);
    assert.equal((await me.json()).code, regData.code);
    assert.equal((await fetch(`${server.baseUrl}/api/auth/me`)).status, 401);

    // Malformed cookie on WS must not crash server
    await new Promise((resolve) => {
      const ws = new WebSocket(`${server.wsUrl}/?pad=1`, { headers: { Cookie: 'session_token=%ZZ' } });
      ws.once('open', () => { ws.close(); resolve(); });
      ws.once('close', resolve);
      ws.once('error', resolve);
      setTimeout(resolve, 1000);
    });
    assert.equal((await fetch(`${server.baseUrl}/api/health`)).status, 200);

    // Unauthenticated users can read and write public pad 1
    const state = await (await fetch(`${server.baseUrl}/api/state`)).json();
    assert.ok(state.pads.length >= 1);
    assert.equal(state.pads[0].ownerUserId, null);
    assert.equal(state.userCode, null);
    assert.equal((await fetch(`${server.baseUrl}/api/pads/1`)).status, 200);
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/1/text`, {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ text: 'hello', baseVersion: 0 }),
        })
      ).status,
      200
    );
  });

  test('origin CSRF checks & legacy pad without ADMIN_TOKEN still requires admin', async () => {
    // Safe GET without Origin succeeds
    assert.equal((await fetch(`${server.baseUrl}/api/state`, { headers: cookieHeader(alice.cookie) })).status, 200);

    // Disallowed Origin rejected on state-changing endpoints
    for (const [pathname, method, body, headers] of [
      ['/api/pads/1/password', 'POST', JSON.stringify({ password: 'test' }), { 'Content-Type': 'application/json', Origin: 'https://evil.example.com' }],
      ['/api/pads/1/text', 'PUT', JSON.stringify({ text: 'bad' }), { 'Content-Type': 'application/json', Origin: 'https://evil.example.com' }],
    ]) {
      const res = await fetch(`${server.baseUrl}${pathname}`, {
        method,
        headers: { ...cookieHeader(alice.cookie), ...headers },
        body,
      });
      assert.equal(res.status, 403);
      assert.equal((await res.json()).error, 'Invalid origin');
    }

    const upForm = new FormData();
    upForm.append('file', new Blob(['x'], { type: 'text/plain' }), 'x.txt');
    const upOrigin = await fetch(`${server.baseUrl}/api/upload`, {
      method: 'POST',
      headers: { Origin: 'https://evil.example.com', ...cookieHeader(alice.cookie) },
      body: upForm,
    });
    assert.equal(upOrigin.status, 403);
    assert.equal((await upOrigin.json()).error, 'Invalid origin');

    // Missing Origin on state-changing POST is rejected
    const missingOrigin = await getPristineFetch()(`${server.baseUrl}/api/pads/1/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
      body: JSON.stringify({ password: 'test' }),
    });
    assert.equal(missingOrigin.status, 403);

    // Without ADMIN_TOKEN, legacy pad 1 still rejects both regular users and anonymous
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/1/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
          body: JSON.stringify({ password: 'test123' }),
        })
      ).status,
      403
    );
    assert.ok(
      (
        await fetch(`${server.baseUrl}/api/pads/1/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ password: 'test456' }),
        })
      ).status >= 400
    );
  });

  test('invitations: auth, lifecycle (duplicate/self/maxUses/unlimited), and delete revokes grants & disconnects WS', async () => {
    const carol = await registerUser(server.baseUrl);
    const dave = await registerUser(server.baseUrl);

    // Unauthenticated invite creation → 401
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/invitations`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ maxUses: 5 }),
        })
      ).status,
      401
    );

    // Full lifecycle with maxUses=2
    const invRes = await fetch(`${server.baseUrl}/api/invitations`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
      body: JSON.stringify({ maxUses: 2, expiresInHours: 1 }),
    });
    assert.equal(invRes.status, 200);
    const invite = await invRes.json();
    assert.ok(invite.token.length >= 22);

    const rBob = await fetch(`${server.baseUrl}/api/invitations/redeem`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(bob.cookie) },
      body: JSON.stringify({ token: invite.token }),
    });
    assert.equal(rBob.status, 200);
    assert.equal((await rBob.json()).grantorCode, alice.code);

    // Duplicate (409) and self-redeem (400)
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/invitations/redeem`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(bob.cookie) },
          body: JSON.stringify({ token: invite.token }),
        })
      ).status,
      409
    );
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/invitations/redeem`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
          body: JSON.stringify({ token: invite.token }),
        })
      ).status,
      400
    );

    // List created/received & test WS grant revocation on invite delete
    const alicePad = await (
      await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: cookieHeader(alice.cookie) })
    ).json();
    const aliceState = await (await fetch(`${server.baseUrl}/api/state`, { headers: cookieHeader(bob.cookie) })).json();
    assert.ok(aliceState.pads.some((p) => p.id === alicePad.id));

    const listA = await (await fetch(`${server.baseUrl}/api/invitations`, { headers: cookieHeader(alice.cookie) })).json();
    assert.ok(listA.created.some((i) => i.token === invite.token));
    const listB = await (await fetch(`${server.baseUrl}/api/invitations`, { headers: cookieHeader(bob.cookie) })).json();
    assert.equal(listB.received.length, 1);
    assert.equal(listB.received[0].grantorCode, alice.code);

    const ws = new WebSocket(`${server.wsUrl}/?pad=${alicePad.id}`, { headers: cookieHeader(bob.cookie) });
    await new Promise((resolve, reject) => {
      ws.once('message', (raw) => {
        if (JSON.parse(String(raw)).type === 'hello') resolve();
      });
      ws.once('error', reject);
      setTimeout(() => reject(new Error('hello timeout')), 1500);
    });
    const closed = new Promise((resolve) => {
      ws.once('close', resolve);
      setTimeout(() => resolve(0), 1500);
    });

    const delRes = await fetch(`${server.baseUrl}/api/invitations/${invite.token}`, {
      method: 'DELETE',
      headers: cookieHeader(alice.cookie),
    });
    assert.equal(delRes.status, 200);
    assert.equal((await delRes.json()).revokedGrants, 1);
    assert.equal(await closed, 4401);

    assert.equal(
      (await (await fetch(`${server.baseUrl}/api/invitations`, { headers: cookieHeader(bob.cookie) })).json()).received.length,
      0
    );
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/invitations/redeem`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(carol.cookie) },
          body: JSON.stringify({ token: invite.token }),
        })
      ).status,
      404
    );

    // maxUses=1 enforcement (Carol succeeds, Dave → 410)
    const limited = await (
      await fetch(`${server.baseUrl}/api/invitations`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
        body: JSON.stringify({ maxUses: 1 }),
      })
    ).json();
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/invitations/redeem`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(carol.cookie) },
          body: JSON.stringify({ token: limited.token }),
        })
      ).status,
      200
    );
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/invitations/redeem`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(dave.cookie) },
          body: JSON.stringify({ token: limited.token }),
        })
      ).status,
      410
    );
    // Revoke limited so carol starts clean before testing unlimited invite + pad ACL
    await fetch(`${server.baseUrl}/api/invitations/${limited.token}`, {
      method: 'DELETE',
      headers: cookieHeader(alice.cookie),
    });

    // maxUses=0 is unlimited
    const unlim = await (
      await fetch(`${server.baseUrl}/api/invitations`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
        body: JSON.stringify({ maxUses: 0 }),
      })
    ).json();
    assert.equal(unlim.maxUses, 0);
    for (const u of [bob, carol, dave]) {
      assert.equal(
        (
          await fetch(`${server.baseUrl}/api/invitations/redeem`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', ...cookieHeader(u.cookie) },
            body: JSON.stringify({ token: unlim.token }),
          })
        ).status,
        200
      );
    }
    await fetch(`${server.baseUrl}/api/invitations/${unlim.token}`, {
      method: 'DELETE',
      headers: cookieHeader(alice.cookie),
    });
  });

  test('pad & upload ACL: private pad isolation, WS cookie auth, and field-order-independent upload rejections', async () => {
    const pad = await (
      await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: cookieHeader(alice.cookie) })
    ).json();
    assert.equal(pad.ownerUserId, alice.code);
    assert.equal((await fetch(`${server.baseUrl}/api/pads/${pad.id}`, { headers: cookieHeader(bob.cookie) })).status, 403);
    assert.equal((await fetch(`${server.baseUrl}/api/pads/1`, { headers: cookieHeader(bob.cookie) })).status, 200);

    // WS rejects unauth and query-string ?token=, accepts cookie
    for (const wsUrl of [`${server.wsUrl}/?pad=${pad.id}`, `${server.wsUrl}/?pad=${pad.id}&token=${alice.token}`]) {
      const code = await new Promise((resolve) => {
        const ws = new WebSocket(wsUrl);
        ws.once('close', resolve);
        ws.once('error', () => resolve(-1));
        setTimeout(() => resolve(0), 1000);
      });
      assert.equal(code, 4401);
    }
    const wsOk = new WebSocket(`${server.wsUrl}/?pad=${pad.id}`, { headers: cookieHeader(alice.cookie) });
    const hello = await new Promise((resolve, reject) => {
      wsOk.once('message', (raw) => resolve(JSON.parse(String(raw))));
      wsOk.once('error', reject);
      setTimeout(() => reject(new Error('hello timeout')), 1000);
    });
    assert.equal(hello.type, 'hello');
    assert.equal(hello.userId, alice.code);
    wsOk.close();

    // Unauthorized upload (padId before AND after file field) & nonexistent pad
    const f1 = new FormData();
    f1.append('padId', String(pad.id));
    f1.append('file', new Blob(['test']), 'test.txt');
    assert.equal((await fetch(`${server.baseUrl}/api/upload`, { method: 'POST', headers: cookieHeader(bob.cookie), body: f1 })).status, 403);

    const f2 = new FormData();
    f2.append('file', new Blob(['test']), 'test.txt');
    f2.append('padId', String(pad.id));
    assert.equal((await fetch(`${server.baseUrl}/api/upload`, { method: 'POST', headers: cookieHeader(bob.cookie), body: f2 })).status, 403);
    const aliceState = await (await fetch(`${server.baseUrl}/api/state`, { headers: cookieHeader(alice.cookie) })).json();
    assert.equal(aliceState.files.some((f) => f.padId === pad.id), false);

    const f3 = new FormData();
    f3.append('file', new Blob(['orphan']), 'orphan.txt');
    f3.append('padId', '999');
    assert.equal((await fetch(`${server.baseUrl}/api/upload`, { method: 'POST', headers: cookieHeader(alice.cookie), body: f3 })).status, 404);
  });

  test('password change accepts currentPassword and locked pad files require unlock token', async () => {
    const pad = await (
      await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: cookieHeader(alice.cookie) })
    ).json();

    const setRes = await fetch(`${server.baseUrl}/api/pads/${pad.id}/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
      body: JSON.stringify({ password: 'oldpass' }),
    });
    assert.equal(setRes.status, 200);

    // Without token or currentPassword → 403
    const noCreds = await fetch(`${server.baseUrl}/api/pads/${pad.id}/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
      body: JSON.stringify({ password: 'newpass' }),
    });
    assert.equal(noCreds.status, 403);
    assert.equal((await noCreds.json()).error, 'Current password incorrect');

    // With currentPassword → 200
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/${pad.id}/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
          body: JSON.stringify({ password: 'newpass', currentPassword: 'oldpass' }),
        })
      ).status,
      200
    );
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/${pad.id}/unlock`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
          body: JSON.stringify({ password: 'oldpass' }),
        })
      ).status,
      403
    );
    const unlockRes = await fetch(`${server.baseUrl}/api/pads/${pad.id}/unlock`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
      body: JSON.stringify({ password: 'newpass' }),
    });
    assert.equal(unlockRes.status, 200);
    const { token } = await unlockRes.json();
    assert.ok(token);

    async function upload(name) {
      const formData = new FormData();
      formData.append('padId', String(pad.id));
      formData.append('file', new Blob(['secret file']), name);
      const r = await fetch(`${server.baseUrl}/api/upload`, {
        method: 'POST',
        headers: { ...cookieHeader(alice.cookie), 'X-Pad-Token': token },
        body: formData,
      });
      assert.equal(r.status, 200);
      return r.json();
    }

    const first = await upload('first.txt');
    assert.equal((await fetch(`${server.baseUrl}/api/files/${first.id}`, { headers: cookieHeader(alice.cookie) })).status, 403);
    assert.equal((await fetch(`${server.baseUrl}/api/files/${first.id}`, { headers: { ...cookieHeader(alice.cookie), 'X-Pad-Token': token } })).status, 200);
    assert.equal((await fetch(`${server.baseUrl}/api/files/${first.id}`, { method: 'DELETE', headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) }, body: '{}' })).status, 403);
    assert.equal((await fetch(`${server.baseUrl}/api/files/${first.id}`, { method: 'DELETE', headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie), 'X-Pad-Token': token }, body: '{}' })).status, 200);

    await upload('second.txt');
    assert.equal((await fetch(`${server.baseUrl}/api/files`, { method: 'DELETE', headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) }, body: JSON.stringify({ padId: pad.id }) })).status, 403);
    const cleared = await fetch(`${server.baseUrl}/api/files`, {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie), 'X-Pad-Token': token },
      body: JSON.stringify({ padId: pad.id }),
    });
    assert.equal(cleared.status, 200);
    assert.equal((await cleared.json()).cleared, 1);

    // Clear files rejects missing padId
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/files`, {
          method: 'DELETE',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(alice.cookie) },
          body: '{}',
        })
      ).status,
      400
    );
  });
});

// ── Shared Admin Server ─────────────────────────────────────────────────

test.describe('ADMIN_TOKEN & legacy public pad authz (shared server)', () => {
  const ADMIN = 'super-secret-admin-key';
  let server;
  let user;
  let bob;

  test.before(async () => {
    server = await startServer({ ADMIN_TOKEN: ADMIN });
    user = await registerUser(server.baseUrl);
    bob = await registerUser(server.baseUrl);
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('ADMIN_TOKEN timing-safe comparison & public pad destructive guards', async () => {
    const pad = await (await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: cookieHeader(user.cookie) })).json();
    assert.equal((await fetch(`${server.baseUrl}/api/pads/${pad.id}`, { method: 'DELETE', headers: cookieHeader(bob.cookie) })).status, 403);
    assert.equal(
      (await fetch(`${server.baseUrl}/api/pads/${pad.id}`, { method: 'DELETE', headers: { ...cookieHeader(bob.cookie), 'X-Admin-Token': ADMIN } })).status,
      200
    );

    const pad2 = await (await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: cookieHeader(user.cookie) })).json();
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/${pad2.id}/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(bob.cookie), 'X-Admin-Token': 'wrong-secret-admin-key' },
          body: JSON.stringify({ password: 'test' }),
        })
      ).status,
      403
    );

    // Legacy pad 1 (no owner/creator): regular user & anon rejected; admin allowed after file checks below
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/1/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(user.cookie) },
          body: JSON.stringify({ password: 'test' }),
        })
      ).status,
      403
    );
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/1/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ password: 'test2' }),
        })
      ).status,
      401
    );
  });

  test('legacy public pad files: reject anonymous delete; allow regular auth user and admin delete/clear', async () => {
    async function uploadAnon(name, content) {
      const formData = new FormData();
      formData.append('padId', '1');
      formData.append('file', new Blob([content], { type: 'text/plain' }), name);
      const r = await fetch(`${server.baseUrl}/api/upload`, { method: 'POST', body: formData });
      assert.equal(r.status, 200);
      return r.json();
    }

    const f1 = await uploadAnon('legacy.txt', 'x');
    assert.equal((await fetch(`${server.baseUrl}/api/files/${f1.id}`, { method: 'DELETE', headers: { 'Content-Type': 'application/json' }, body: '{}' })).status, 401);
    assert.equal((await fetch(`${server.baseUrl}/api/files/${f1.id}`, { method: 'DELETE', headers: { 'Content-Type': 'application/json', ...cookieHeader(bob.cookie) }, body: '{}' })).status, 200);

    const f2 = await uploadAnon('legacy-admin.txt', 'y');
    assert.equal((await fetch(`${server.baseUrl}/api/files/${f2.id}`, { method: 'DELETE', headers: { 'Content-Type': 'application/json', 'X-Admin-Token': ADMIN }, body: '{}' })).status, 200);

    await uploadAnon('legacy-clear.txt', 'x');
    assert.equal((await fetch(`${server.baseUrl}/api/files`, { method: 'DELETE', headers: { 'Content-Type': 'application/json', ...cookieHeader(bob.cookie) }, body: JSON.stringify({ padId: 1 }) })).status, 200);

    await uploadAnon('legacy-clear-admin.txt', 'y');
    const adminClear = await fetch(`${server.baseUrl}/api/files`, {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json', 'X-Admin-Token': ADMIN },
      body: JSON.stringify({ padId: 1 }),
    });
    assert.equal(adminClear.status, 200);
    assert.equal((await adminClear.json()).cleared, 1);
  });

  test('locking a pad disconnects existing WS clients and enforces unlock handshake on new WS', async () => {
    const existingWs = new WebSocket(`${server.wsUrl}/?pad=1`);
    await new Promise((resolve, reject) => {
      existingWs.once('message', (raw) => {
        if (JSON.parse(String(raw)).type === 'hello') resolve();
      });
      existingWs.once('error', reject);
      setTimeout(() => reject(new Error('hello timeout')), 1500);
    });
    const closed = new Promise((resolve) => {
      existingWs.once('close', resolve);
      setTimeout(() => resolve(0), 1500);
    });

    const setRes = await fetch(`${server.baseUrl}/api/pads/1/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Admin-Token': ADMIN },
      body: JSON.stringify({ password: 'secret' }),
    });
    assert.equal(setRes.status, 200);
    const { token } = await setRes.json();
    assert.ok(token);
    assert.equal(await closed, 4403);

    const rejected = await new Promise((resolve) => {
      const ws = new WebSocket(`${server.wsUrl}/?pad=1`);
      ws.once('close', resolve);
      ws.once('error', () => resolve(-1));
      setTimeout(() => resolve(0), 2500);
    });
    assert.equal(rejected, 4403);

    const accepted = await new Promise((resolve) => {
      const ws = new WebSocket(`${server.wsUrl}/?pad=1`);
      ws.once('open', () => ws.send(JSON.stringify({ type: 'auth', padToken: token })));
      ws.once('message', (raw) => {
        if (JSON.parse(String(raw)).type === 'hello') {
          ws.close();
          resolve(true);
        }
      });
      ws.once('error', () => resolve(false));
      setTimeout(() => resolve(false), 2500);
    });
    assert.equal(accepted, true);
  });
});

// ── Isolated Env & Restart Persistence Tests ────────────────────────────

test('PUBLIC_ORIGIN env var configures origin check', async () => {
  const server = await startServer({ PUBLIC_ORIGIN: 'http://custom.example.com' });
  try {
    const user = await registerUser(server.baseUrl, { Origin: 'http://custom.example.com' });
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/1/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(user.cookie), Origin: `http://localhost:${server.port}` },
          body: JSON.stringify({ password: 'test' }),
        })
      ).status,
      403
    );
    assert.equal(
      (
        await fetch(`${server.baseUrl}/api/pads/1/password`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', ...cookieHeader(user.cookie), Origin: 'http://custom.example.com' },
          body: JSON.stringify({ password: null }),
        })
      ).status,
      403
    );
  } finally {
    await stopServer(server);
  }
});

test('register clamps expiresInDays to SESSION_TOKEN_TTL_DAYS', async () => {
  const server = await startServer({ SESSION_TOKEN_TTL_DAYS: '7' });
  try {
    const res = await fetch(`${server.baseUrl}/api/auth/register`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ expiresInDays: 999 }),
    });
    assert.equal((await res.json()).expiresInDays, 7);
  } finally {
    await stopServer(server);
  }
});

test('token persists across restart with same SESSION_SECRET', async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'collab-restart-'));
  const env = { PORT: '0', DATA_DIR: dataDir, SESSION_SECRET: 'stable-test-secret-for-restart' };
  const server1 = await startServer(env);
  const user1 = await registerUser(server1.baseUrl);
  await stopServer(server1);

  const server2 = await startServer(env, { bootstrap: false });
  try {
    const me = await fetch(`${server2.baseUrl}/api/auth/me`, { headers: cookieHeader(user1.cookie) });
    assert.equal(me.status, 200);
    assert.equal((await me.json()).code, user1.code);
  } finally {
    await stopServer(server2);
  }
});

test('token invalidated when SESSION_SECRET changes', async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'collab-secret-change-'));
  const server1 = await startServer({ PORT: '0', DATA_DIR: dataDir, SESSION_SECRET: 'secret-a' });
  const user = await registerUser(server1.baseUrl);
  await stopServer(server1);

  const server2 = await startServer({ PORT: '0', DATA_DIR: dataDir, SESSION_SECRET: 'secret-b' }, { bootstrap: false });
  try {
    assert.equal((await fetch(`${server2.baseUrl}/api/auth/me`, { headers: cookieHeader(user.cookie) })).status, 401);
  } finally {
    await stopServer(server2);
  }
});
