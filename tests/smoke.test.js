const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const crypto = require('node:crypto');
const { setTimeout: delay } = require('node:timers/promises');
const WebSocket = require('ws');
const DiffMatchPatch = require('diff-match-patch');

const { spawnServer, stopServer, stopServerKeepData } = require('./helpers');

async function ensurePublicPad(server, extraEnv = {}) {
  const { response, body } = await fetchJson(server.baseUrl, '/api/pads', {
    method: 'POST',
    headers: { Origin: extraEnv.PUBLIC_ORIGIN || server.baseUrl },
  });
  if (response.status !== 200) throw new Error(`bootstrap pad failed: ${response.status}`);
  return body.id;
}

function startServer(extraEnv = {}, { bootstrap = true } = {}) {
  return spawnServer(extraEnv).then(async (server) => {
    if (!bootstrap) return server;
    try {
      await ensurePublicPad(server, extraEnv);
    } catch (e) {
      await stopServer(server);
      throw e;
    }
    return server;
  });
}

async function fetchJson(baseUrl, pathname, init) {
  if (init && init.method && init.method !== 'GET' && init.method !== 'HEAD') {
    const headers = init.headers || {};
    if (!headers.Origin && !headers.origin) init.headers = { ...headers, Origin: baseUrl };
  }
  const response = await fetch(`${baseUrl}${pathname}`, init);
  return { response, body: await response.json() };
}

function createClient(wsUrl, padId = 1, headers) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(`${wsUrl}/?pad=${padId}`, headers ? { headers } : undefined);
    const messages = [];
    socket.on('message', (raw) => messages.push(JSON.parse(String(raw))));
    socket.once('open', () => resolve({ socket, messages, wsId: null, padId, drain() { messages.length = 0; } }));
    socket.once('error', reject);
  });
}

async function createReadyClient(wsUrl, padId = 1, headers) {
  const client = await createClient(wsUrl, padId, headers);
  await waitForMessage(client, (msg) => msg.type === 'hello');
  return client;
}

async function waitForMessage(client, predicate, timeout = 1500) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const idx = client.messages.findIndex(predicate);
    if (idx >= 0) {
      const [message] = client.messages.splice(idx, 1);
      if (message.type === 'hello') client.wsId = message.wsId;
      return message;
    }
    await delay(10);
  }
  throw new Error('Timed out waiting for message');
}

async function expectNoMessage(client, predicate, timeout = 250) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    if (client.messages.some(predicate)) throw new Error('Received unexpected message');
    await delay(10);
  }
}

async function closeClient(client) {
  await new Promise((resolve) => {
    if (client.socket.readyState === WebSocket.CLOSED) return resolve();
    client.socket.once('close', resolve);
    client.socket.close();
  });
}

function makePatch(oldText, newText) {
  const dmp = new DiffMatchPatch();
  return dmp.patch_toText(dmp.patch_make(oldText, newText));
}

// ── Group A: Core API, WS Sync, Files, Security Baselines (shared server) ──

test.describe('core API, WebSocket collaboration, files, and security baselines', () => {
  let server;

  test.before(async () => {
    server = await startServer({}, { bootstrap: false });
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('fresh install, pad ownership, health probes, CSP, vendor assets, and invalid pad IDs', async () => {
    // Runs first on a fresh instance: zero seeded pads.
    const emptyState = await fetchJson(server.baseUrl, '/api/state');
    assert.equal(emptyState.response.status, 200);
    assert.deepEqual(emptyState.body.pads, []);
    assert.deepEqual(emptyState.body.files, []);

    const reg = await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' });
    const cookie = reg.headers.get('set-cookie').split(';')[0];
    const owned = await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie: cookie } });
    assert.equal(owned.response.status, 200);
    assert.ok(owned.body.ownerUserId);

    const anon = await fetchJson(server.baseUrl, '/api/pads', { method: 'POST' });
    assert.equal(anon.response.status, 200);
    assert.equal(anon.body.ownerUserId, null);

    const liveness = await fetchJson(server.baseUrl, '/api/health');
    assert.equal(liveness.response.status, 200);
    assert.equal(liveness.body.status, 'ok');
    assert.equal(typeof liveness.body.uptime, 'number');

    const readiness = await fetchJson(server.baseUrl, '/api/health/ready');
    assert.equal(readiness.response.status, 200);
    assert.equal(readiness.body.status, 'ok');
    assert.equal(readiness.body.pads, 2);
    assert.equal(readiness.body.files, 0);

    // CSP + self-hosted vendor assets
    const page = await fetch(`${server.baseUrl}/`);
    assert.equal(page.status, 200);
    const csp = page.headers.get('content-security-policy') || '';
    const directive = (name) => csp.split(';').map((d) => d.trim()).find((d) => d.startsWith(name));
    assert.equal(directive('connect-src'), "connect-src 'self'");
    assert.equal(directive('script-src'), "script-src 'self'");

    const html = await page.text();
    assert.ok(!html.includes('cdn.jsdelivr.net'));
    for (const asset of ['diff_match_patch.js', 'hotkeys.min.js', 'alloy_finger.js', 'marked.min.js', 'purify.min.js']) {
      assert.equal((await fetch(`${server.baseUrl}/vendor/${asset}`)).status, 200);
    }

    // Invalid pad IDs → 400
    for (const [pathname, method] of [
      ['/api/pads/abc', 'GET'],
      ['/api/pads/0', 'GET'],
      ['/api/pads/-1', 'GET'],
      ['/api/pads/1.5', 'GET'],
      ['/api/pads/abc/text', 'PUT'],
      ['/api/pads/0/text', 'PUT'],
      ['/api/pads/abc/password', 'POST'],
      ['/api/pads/abc/unlock', 'POST'],
      ['/api/pads/abc', 'DELETE'],
    ]) {
      const init = { method, headers: { 'Content-Type': 'application/json' } };
      if (method === 'PUT' || method === 'POST') init.body = JSON.stringify({ text: '', password: null });
      assert.equal((await fetchJson(server.baseUrl, pathname, init)).response.status, 400);
    }
  });

  test('security baselines: multibyte token, isPrivateIp hostnames/IPv6, malformed WS path', async () => {
    const pubPad = 2;
    const badToken = `user1234.zzz.${'你'.repeat(64)}`;
    assert.equal((await fetch(`${server.baseUrl}/api/auth/me`, { headers: { Cookie: `session_token=${encodeURIComponent(badToken)}` } })).status, 401);

    const ws = new WebSocket(`${server.wsUrl}/?pad=${pubPad}`, {
      headers: { Origin: server.baseUrl, Cookie: `session_token=${encodeURIComponent(badToken)}` },
    });
    await new Promise((resolve, reject) => {
      ws.once('open', () => ws.close());
      ws.once('close', resolve);
      ws.once('error', reject);
    });

    // Test allowed IPv6 ULA before badOrigin loop consumes remaining anonymous POST quota
    assert.equal(
      (await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: { Origin: 'http://[fd00::1]:3000' } })).status,
      200
    );
    for (const badOrigin of ['https://fc0.example', 'https://fcbarcelona.com', 'https://fda.attacker.test']) {
      assert.equal((await fetch(`${server.baseUrl}/api/pads`, { method: 'POST', headers: { Origin: badOrigin } })).status, 403);
      const wsCode = await new Promise((resolve) => {
        const s = new WebSocket(`${server.wsUrl}/?pad=${pubPad}`, { headers: { Origin: badOrigin } });
        s.once('close', resolve);
        s.once('error', () => resolve(4400));
      });
      assert.equal(wsCode, 4400);
    }

    const port = Number(new URL(server.baseUrl).port);
    await new Promise((resolve) => {
      const sock = net.createConnection({ host: '127.0.0.1', port }, () => {
        const key = crypto.randomBytes(16).toString('base64');
        sock.write(
          `GET //[/broken HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nOrigin: ${server.baseUrl}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`
        );
      });
      sock.on('data', () => {});
      sock.once('close', resolve);
      sock.once('error', resolve);
      setTimeout(() => { sock.destroy(); resolve(); }, 500);
    });
    assert.equal((await fetch(`${server.baseUrl}/api/health`)).status, 200);
  });

  test('room scoping: per-pad online count, text-update isolation, and private pad event isolation', async () => {
    const pad1 = 2;
    const pad2 = 3;
    const a = await createReadyClient(server.wsUrl, pad1);
    await waitForMessage(a, (m) => m.type === 'online-count' && m.count === 1);
    const b = await createReadyClient(server.wsUrl, pad1);
    await waitForMessage(a, (m) => m.type === 'online-count' && m.count === 2);
    await waitForMessage(b, (m) => m.type === 'online-count' && m.count === 2);

    const c = await createReadyClient(server.wsUrl, pad2);
    await waitForMessage(c, (m) => m.type === 'online-count' && m.count === 1);
    await expectNoMessage(a, (m) => m.type === 'online-count' && m.count === 3);

    a.drain(); b.drain(); c.drain();
    const put = await fetchJson(server.baseUrl, `/api/pads/${pad1}/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'pad 1 test', _wsId: a.wsId, baseVersion: 0 }),
    });
    assert.equal(put.response.status, 200);
    const update = await waitForMessage(b, (m) => m.type === 'text-update');
    assert.equal(update.text, 'pad 1 test');
    await expectNoMessage(a, (m) => m.type === 'text-update');
    await expectNoMessage(c, (m) => m.type === 'text-update');

    // Private pad events must not leak to public clients
    const reg = await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' });
    const cookie = reg.headers.get('set-cookie').split(';')[0];
    const priv = await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie: cookie } });
    assert.equal(priv.response.status, 200);
    assert.equal(
      (
        await fetchJson(server.baseUrl, `/api/pads/${priv.body.id}`, {
          method: 'PATCH',
          headers: { Cookie: cookie, 'Content-Type': 'application/json' },
          body: JSON.stringify({ title: 'Secret Private Title' }),
        })
      ).response.status,
      200
    );
    await expectNoMessage(a, (m) => (m.type === 'pad-created' || m.type === 'pad-updated') && m.pad?.id === priv.body.id);

    await closeClient(a);
    await closeClient(b);
    await closeClient(c);
  });

  test('WS sync protocol: diff-only patches, seq echo, conflict/malformed/stale nacks, presence, and HTTP→WS cache sync', async () => {
    const padId = 3;
    await fetchJson(server.baseUrl, `/api/pads/${padId}/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'Hello', baseVersion: 0 }),
    });
    const a = await createReadyClient(server.wsUrl, padId);
    const b = await createReadyClient(server.wsUrl, padId);
    a.drain(); b.drain();

    // Diff-only patch + seq echo
    const patch1 = makePatch('Hello', 'Hello World');
    a.socket.send(JSON.stringify({ type: 'patch', padId, data: patch1, seq: 7, baseVersion: 1 }));
    const ack1 = await waitForMessage(a, (m) => m.type === 'patch-ack');
    assert.equal(ack1.seq, 7);
    assert.equal(ack1.text, undefined);
    const remote = await waitForMessage(b, (m) => m.type === 'patch');
    assert.equal(remote.text, undefined);
    const dmp = new DiffMatchPatch();
    assert.equal(dmp.patch_apply(dmp.patch_fromText(remote.data), 'Hello')[0], 'Hello World');
    await delay(80);
    assert.equal(b.messages.filter((m) => m.type === 'patch' || m.type === 'text-update').length, 0);

    // Concurrent conflict: exactly one wins, stale nacked
    a.socket.send(JSON.stringify({ type: 'patch', padId, data: makePatch('Hello World', 'HelloAAA'), baseVersion: ack1.textVersion }));
    b.socket.send(JSON.stringify({ type: 'patch', padId, data: makePatch('Hello World', 'HelloBBB'), baseVersion: ack1.textVersion }));
    const rA = await waitForMessage(a, (m) => m.type === 'patch-ack' || m.type === 'patch-nack');
    const rB = await waitForMessage(b, (m) => m.type === 'patch-ack' || m.type === 'patch-nack');
    assert.deepEqual([rA.type, rB.type].sort(), ['patch-ack', 'patch-nack']);
    const afterRace = await (await fetch(`${server.baseUrl}/api/pads/${padId}`)).json();
    assert.ok(afterRace.text === 'HelloAAA' || afterRace.text === 'HelloBBB');

    // Malformed patch & stale baseVersion trigger patch-nack with server state
    a.drain();
    a.socket.send(JSON.stringify({ type: 'patch', padId, data: '@@@ invalid @@@', baseVersion: afterRace.textVersion }));
    const badNack = await waitForMessage(a, (m) => m.type === 'patch-nack');
    assert.equal(badNack.text, afterRace.text);
    a.socket.send(JSON.stringify({ type: 'patch', padId, data: makePatch('HelloAAA', 'stale'), baseVersion: 9999 }));
    const staleNack = await waitForMessage(a, (m) => m.type === 'patch-nack');
    assert.equal(staleNack.text, afterRace.text);

    // HTTP write updates WS patch base (bodyCache coherence)
    const put = await fetchJson(server.baseUrl, `/api/pads/${padId}/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'alpha beta', baseVersion: afterRace.textVersion }),
    });
    assert.equal(put.response.status, 200);
    a.drain();
    a.socket.send(JSON.stringify({ type: 'patch', padId, data: makePatch('alpha beta', 'alpha beta gamma'), baseVersion: put.body.textVersion }));
    const ack2 = await waitForMessage(a, (m) => m.type === 'patch-ack');
    assert.equal(ack2.seq, undefined);
    assert.equal((await (await fetch(`${server.baseUrl}/api/pads/${padId}`)).json()).text, 'alpha beta gamma');

    // Presence relay + disconnect gone
    a.drain(); b.drain();
    a.socket.send(JSON.stringify({ type: 'presence', name: 'Alice', active: true }));
    const pres = await waitForMessage(b, (m) => m.type === 'presence' && m.name === 'Alice');
    assert.equal(pres.wsId, a.wsId);
    assert.equal(pres.active, true);
    await expectNoMessage(a, (m) => m.type === 'presence' && m.name === 'Alice');
    await closeClient(a);
    const gone = await waitForMessage(b, (m) => m.type === 'presence' && m.gone);
    assert.equal(gone.wsId, a.wsId);
    await closeClient(b);
  });

  test('files & convert: pad-scoped broadcast, clear files, Chinese names, and markdown conversion', async () => {
    const reg = await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' });
    const cookie = reg.headers.get('set-cookie').split(';')[0];
    const padA = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie: cookie } })).body.id;
    const padB = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie: cookie } })).body.id;

    const a1 = await createReadyClient(server.wsUrl, padA, { Cookie: cookie, Origin: server.baseUrl });
    const a2 = await createReadyClient(server.wsUrl, padA, { Cookie: cookie, Origin: server.baseUrl });
    const b1 = await createReadyClient(server.wsUrl, padB, { Cookie: cookie, Origin: server.baseUrl });
    a1.drain(); a2.drain(); b1.drain();

    const uploadTo = async (pid, name, content, mime, useCookie = cookie, wsId) => {
      const fd = new FormData();
      if (wsId) fd.append('_wsId', wsId);
      if (pid != null) fd.append('padId', String(pid));
      fd.append('file', new Blob([content], { type: mime }), name);
      return fetchJson(server.baseUrl, '/api/upload', { method: 'POST', headers: useCookie ? { Cookie: useCookie } : undefined, body: fd });
    };

    const up1 = await uploadTo(padA, 'sample.txt', 'sample upload\n', 'text/plain', cookie, a1.wsId);
    assert.equal(up1.response.status, 200);
    assert.equal((await waitForMessage(a2, (m) => m.type === 'file-added')).file.id, up1.body.id);
    await expectNoMessage(a1, (m) => m.type === 'file-added');
    await expectNoMessage(b1, (m) => m.type === 'file-added');

    assert.equal(
      (
        await fetchJson(server.baseUrl, `/api/files/${up1.body.id}`, {
          method: 'DELETE',
          headers: { 'Content-Type': 'application/json', Cookie: cookie },
          body: JSON.stringify({ _wsId: a1.wsId }),
        })
      ).response.status,
      200
    );
    assert.equal((await waitForMessage(a2, (m) => m.type === 'file-deleted')).fileId, up1.body.id);
    await expectNoMessage(b1, (m) => m.type === 'file-deleted');
    await closeClient(a1); await closeClient(a2); await closeClient(b1);

    // Clear all files on a pad
    await uploadTo(padA, 'a.txt', 'a\n', 'text/plain');
    await uploadTo(padA, 'b.txt', 'b\n', 'text/plain');
    const clear = await fetchJson(server.baseUrl, '/api/files', {
      method: 'DELETE',
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: JSON.stringify({ padId: padA }),
    });
    assert.equal(clear.response.status, 200);
    assert.equal(clear.body.cleared, 2);

    // Chinese filename preservation
    const zh = await uploadTo(padA, '测试文档.txt', 'hello\n', 'text/plain');
    assert.equal(zh.response.status, 200);
    assert.equal(zh.body.originalName, '测试文档.txt');
    const dl = await fetch(`${server.baseUrl}/api/files/${zh.body.id}`, { headers: { Cookie: cookie } });
    assert.equal(dl.status, 200);
    assert.match(dl.headers.get('content-disposition') || '', /filename\*=UTF-8''%E6%B5%8B%E8%AF%95%E6%96%87%E6%A1%A3\.txt/);

    // Convert CSV → MD, duplicate/missing 404, unauth 403, .md source 400
    const csv = await uploadTo(padA, 'data.csv', 'name,age\nAlice,30\n', 'text/csv');
    assert.equal((await fetchJson(server.baseUrl, `/api/convert/${csv.body.id}`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' })).response.status, 403);
    const conv = await fetchJson(server.baseUrl, `/api/convert/${csv.body.id}`, { method: 'POST', headers: { 'Content-Type': 'application/json', Cookie: cookie }, body: '{}' });
    assert.equal(conv.response.status, 200);
    assert.equal(conv.body.mimeType, 'text/markdown');
    assert.match(conv.body.originalName, /\.md$/);
    assert.equal((await fetchJson(server.baseUrl, `/api/convert/${csv.body.id}`, { method: 'POST', headers: { 'Content-Type': 'application/json', Cookie: cookie }, body: '{}' })).response.status, 404);
    assert.equal((await fetchJson(server.baseUrl, '/api/convert/nonexistent123', { method: 'POST', headers: { 'Content-Type': 'application/json', Cookie: cookie }, body: '{}' })).response.status, 404);

    const mdFile = await uploadTo(padA, 'already.md', '# Hello\n', 'text/markdown');
    const rej = await fetchJson(server.baseUrl, `/api/convert/${mdFile.body.id}`, { method: 'POST', headers: { 'Content-Type': 'application/json', Cookie: cookie }, body: '{}' });
    assert.equal(rej.response.status, 400);
    assert.match(rej.body.error, /Markdown/i);
  });

  test('pad password protection lifecycle and keeping owner WS authorized after locking', async () => {
    const reg = await fetchJson(server.baseUrl, '/api/auth/register', { method: 'POST' });
    const cookie = reg.response.headers.get('set-cookie').split(';')[0];
    const padId = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie: cookie } })).body.id;

    const ws = await createReadyClient(server.wsUrl, padId, { Cookie: cookie, Origin: server.baseUrl });
    const setPw = await fetchJson(server.baseUrl, `/api/pads/${padId}/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: JSON.stringify({ password: 'secret123', _wsId: ws.wsId }),
    });
    assert.equal(setPw.response.status, 200);
    assert.equal(setPw.body.hasPassword, true);
    assert.ok(setPw.body.token);

    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${padId}`, { headers: { Cookie: cookie } })).response.status, 403);
    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${padId}`, { headers: { Cookie: cookie, 'X-Pad-Token': setPw.body.token } })).response.status, 200);
    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${padId}/unlock`, { method: 'POST', headers: { 'Content-Type': 'application/json', Cookie: cookie }, body: JSON.stringify({ password: 'wrong' }) })).response.status, 403);
    const unlock = await fetchJson(server.baseUrl, `/api/pads/${padId}/unlock`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: JSON.stringify({ password: 'secret123' }),
    });
    assert.equal(unlock.response.status, 200);

    // Owner active WS connection keeps sending patches after locking
    ws.drain();
    ws.socket.send(JSON.stringify({ type: 'patch', padId, data: makePatch('', 'after locking'), seq: 1, baseVersion: 0 }));
    assert.equal((await waitForMessage(ws, (m) => m.type === 'patch-ack', 2000)).textVersion, 1);
    await closeClient(ws);

    // Remove password
    const rmPw = await fetchJson(server.baseUrl, `/api/pads/${padId}/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Cookie: cookie, 'X-Pad-Token': unlock.body.token },
      body: JSON.stringify({ password: null }),
    });
    assert.equal(rmPw.response.status, 200);
    assert.equal(rmPw.body.hasPassword, false);
    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${padId}`, { headers: { Cookie: cookie } })).response.status, 200);
  });
});

// ── Group B: Search (FTS5 + LIKE + R8 + Pad Titles, shared server) ──────

test.describe('search (FTS5 / LIKE / lock gating) and pad titles (shared server)', () => {
  let server;

  test.before(async () => {
    server = await startServer({ ADMIN_TOKEN: 'adm9', FTS_SYNC_DEBOUNCE_MS: '80' }, { bootstrap: false });
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('FTS debounce, MATCH/LIKE/mixed queries, numeric pad-id hit, and lock/trash isolation', async () => {
    const pubId = await ensurePublicPad(server);
    await fetchJson(server.baseUrl, `/api/pads/${pubId}/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'zebratoken keyword', baseVersion: 0 }),
    });
    assert.equal((await fetchJson(server.baseUrl, '/api/search?q=zebra')).body.results.length, 0);
    await delay(250);
    assert.ok((await fetchJson(server.baseUrl, '/api/search?q=zebra')).body.results.some((r) => r.id === pubId));

    // Mixed query: long MATCH ("arch") + short LIKE ("架构")
    const createPubWith = async (text) => {
      const pid = await ensurePublicPad(server);
      await fetchJson(server.baseUrl, `/api/pads/${pid}/text`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text, baseVersion: 0 }),
      });
      return pid;
    };
    const both = await createPubWith('the architecture 架构设计 of systems');
    const onlyLong = await createPubWith('the architecture of systems, no short token here');
    const onlyShort = await createPubWith('架构设计 without the long token');
    await delay(250);

    const ids = async (q, headers) =>
      ((await fetchJson(server.baseUrl, `/api/search?q=${encodeURIComponent(q)}`, { headers })).body.results || []).map((r) => r.id);
    assert.deepEqual((await ids('arch 架构')).sort(), [both]);
    assert.deepEqual((await ids('architecture 架构')).sort(), [both]);
    assert.deepEqual((await ids('arch')).sort(), [both, onlyLong].sort());
    assert.deepEqual((await ids('架构')).sort(), [both, onlyShort].sort());
    assert.deepEqual(await ids('architecture missingword'), []);

    // Numeric query surfaces pad-id first; missing stays silent
    const numRes = (await fetchJson(server.baseUrl, `/api/search?q=${both}`)).body.results || [];
    assert.equal(numRes[0].id, both);
    assert.equal(numRes[0].kind, 'pad-id');
    assert.equal((await ids('99999')).length, 0);

    // Locked pad hidden without token, revealed with token
    const lockRes = await fetchJson(server.baseUrl, `/api/pads/${pubId}/password`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-admin-token': 'adm9' },
      body: JSON.stringify({ password: 'secret123' }),
    });
    const unique = 'comarklockedsearchterm';
    await fetchJson(server.baseUrl, `/api/pads/${pubId}/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', 'X-Pad-Token': lockRes.body.token },
      body: JSON.stringify({ text: `secret note ${unique}`, baseVersion: 1 }),
    });
    await delay(250);
    assert.equal((await ids(unique)).includes(pubId), false);
    assert.equal((await ids(unique, { 'X-Pad-Token': lockRes.body.token })).includes(pubId), true);

    // Private & trashed isolation across exact and short-token paths
    const reg = await fetchJson(server.baseUrl, '/api/auth/register', { method: 'POST' });
    const cookie = reg.response.headers.get('set-cookie').split(';')[0];
    const privId = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie: cookie } })).body.id;
    await fetchJson(server.baseUrl, `/api/pads/${privId}/text`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', Cookie: cookie },
      body: JSON.stringify({ text: 'bravo beta content', baseVersion: 0 }),
    });
    await delay(250);
    for (const q of ['bravo', 'be']) assert.equal((await ids(q)).includes(privId), false);
    await fetchJson(server.baseUrl, `/api/pads/${privId}`, { method: 'DELETE', headers: { Cookie: cookie } });
    await delay(250);
    for (const q of ['bravo', 'be']) assert.equal((await ids(q)).includes(privId), false);
  });

  test('pad title: version independence, token gating, and survival across body-edit FTS flush', async () => {
    const reg = await fetchJson(server.baseUrl, '/api/auth/register', { method: 'POST' });
    const Cookie = reg.response.headers.get('set-cookie').split(';')[0];
    const headers = { Cookie, 'Content-Type': 'application/json' };
    const call = (pathname, method, data, extraHeaders = {}) =>
      fetchJson(server.baseUrl, pathname, {
        method,
        headers: { ...headers, ...extraHeaders },
        body: data === undefined ? undefined : JSON.stringify(data),
      });

    const padId = (await call('/api/pads', 'POST')).body.id;
    const peer = await createReadyClient(server.wsUrl, padId, { Cookie, Origin: server.baseUrl });
    peer.drain();

    const saved = await call(`/api/pads/${padId}/text`, 'PUT', { baseVersion: 0, text: '# 第一行正文' });
    assert.equal(saved.response.status, 200);
    const frame = await waitForMessage(peer, (m) => m.type === 'pad-updated' && m.pad?.id === padId, 2000);
    assert.equal('title' in frame.pad, false, 'broadcast frame must not leak title');
    await closeClient(peer);

    const getTitle = async (extra) => (await call('/api/state', 'GET', undefined, extra)).body.pads.find((p) => p.id === padId).title;
    assert.equal(await getTitle(), '第一行正文');

    assert.equal((await call(`/api/pads/${padId}`, 'PATCH', { title: '  发布计划   周会  ' })).response.status, 200);
    assert.equal(await getTitle(), '发布计划 周会');
    const detail = await call(`/api/pads/${padId}`, 'GET');
    assert.equal(detail.body.textVersion, saved.body.textVersion);

    // Body edit triggers debounced FTS sync; explicit title in pad_search must survive
    assert.equal(
      (await call(`/api/pads/${padId}/text`, 'PUT', { baseVersion: saved.body.textVersion, text: '# 改动后的首行\n继续补充正文' })).response.status,
      200
    );
    await delay(250);
    for (const q of ['发布计划', '周会', '发布计划 周会']) {
      assert.equal((await call(`/api/search?q=${encodeURIComponent(q)}`, 'GET')).body.results.find((r) => r.id === padId)?.title, '发布计划 周会');
    }

    assert.equal((await call(`/api/pads/${padId}`, 'PATCH', { title: '字'.repeat(81) })).response.status, 400);
    const otherCookie = (await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' })).headers.get('set-cookie').split(';')[0];
    assert.equal((await call(`/api/pads/${padId}`, 'PATCH', { title: '其他标题' }, { Cookie: otherCookie })).response.status, 403);

    const locked = await call(`/api/pads/${padId}/password`, 'POST', { password: 'test-only-passphrase' });
    const auth = { 'X-Pad-Token': locked.body.token };
    assert.equal(await getTitle(), null);
    assert.equal(await getTitle(auth), '发布计划 周会');
    const qUrl = `/api/search?q=${encodeURIComponent('发布计划')}`;
    assert.deepEqual((await call(qUrl, 'GET')).body.results, []);
    assert.equal((await call(qUrl, 'GET', undefined, auth)).body.results[0].title, '发布计划 周会');

    assert.equal((await call(`/api/pads/${padId}`, 'PATCH', { title: null })).response.status, 403);
    assert.equal((await call(`/api/pads/${padId}`, 'PATCH', { title: null }, auth)).response.status, 200);
    assert.equal(await getTitle(auth), '改动后的首行');
    assert.deepEqual((await call(qUrl, 'GET', undefined, auth)).body.results, []);
  });
});

// ── Isolated Env, Migration, Quota, and TTL Tests ───────────────────────

test('R8: search filters by permission before capping results (recall)', async () => {
  const server = await startServer({ FTS_SYNC_DEBOUNCE_MS: '80' }, { bootstrap: false });
  try {
    const reg = async () => (await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' })).headers.get('set-cookie').split(';')[0];
    const makePad = async (Cookie, text) => {
      const p = await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie } });
      await fetchJson(server.baseUrl, `/api/pads/${p.body.id}/text`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json', Cookie },
        body: JSON.stringify({ text, baseVersion: 0 }),
      });
      return p.body.id;
    };
    const owner = await reg();
    for (let i = 0; i < 21; i++) await makePad(owner, `${'zanzibar 架构 '.repeat(5)}#${i}`);
    const seeker = await reg();
    const myPad = await makePad(seeker, `${'filler text '.repeat(30)} zanzibar 架构`);
    await delay(250);

    const search = async (Cookie, q) =>
      ((await fetchJson(server.baseUrl, `/api/search?q=${encodeURIComponent(q)}`, { headers: { Cookie } })).body.results || []).map((r) => r.id);
    for (const q of ['zanzibar', '架构']) assert.ok((await search(seeker, q)).includes(myPad));
    assert.equal((await search(owner, 'zanzibar')).length, 20);
  } finally {
    await stopServer(server);
  }
});

test('WS patch rate limit closes connection with code 4001', async () => {
  const server = await startServer({ MAX_WS_PATCHES_PER_WINDOW: '5', WS_PATCH_WINDOW_MS: '60000' });
  try {
    const a = await createReadyClient(server.wsUrl, 1);
    for (let i = 0; i < 8; i++) {
      a.socket.send(JSON.stringify({ type: 'patch', padId: 1, data: makePatch('', `text${i}`), baseVersion: 0 }));
    }
    const code = await new Promise((resolve) => {
      a.socket.once('close', (c) => resolve(c));
      setTimeout(() => resolve(-1), 3000);
    });
    assert.equal(code, 4001);
  } finally {
    await stopServer(server);
  }
});

test('unauthenticated connections to a locked pad count toward the per-IP limit', async () => {
  const server = await startServer({ ADMIN_TOKEN: 'admin123', MAX_WS_CONNECTIONS_PER_IP: '3' });
  try {
    await fetchJson(server.baseUrl, '/api/pads/1/password', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-admin-token': 'admin123' },
      body: JSON.stringify({ password: 'secret123' }),
    });
    const sockets = [];
    const results = await Promise.all(
      Array.from({ length: 4 }, () =>
        new Promise((resolve) => {
          const s = new WebSocket(`${server.wsUrl}/?pad=1`);
          sockets.push(s);
          let settled = false;
          const done = (v) => { if (!settled) { settled = true; resolve(v); } };
          s.once('close', (c) => done(c));
          s.once('error', () => done('error'));
          setTimeout(() => done('admitted'), 400);
        })
      )
    );
    assert.equal(results.filter((r) => r === 'admitted').length, 3);
    assert.equal(results.filter((r) => r === 1013).length, 1);
    sockets.forEach((s) => { try { s.close(); } catch {} });
  } finally {
    await stopServer(server);
  }
});

test('old single-pad store migrates to multi-pad', async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'comark-notepad-migrate-'));
  fs.mkdirSync(path.join(dataDir, 'files'), { recursive: true });
  fs.writeFileSync(path.join(dataDir, 'store.json'), JSON.stringify({ text: 'old content', textVersion: 5, files: [] }));

  const server = await spawnServer({ DATA_DIR: dataDir }, { label: 'mig1' });
  try {
    const state = await fetchJson(server.baseUrl, '/api/state');
    assert.equal(state.body.pads.length, 1);
    const pad = await fetchJson(server.baseUrl, '/api/pads/1');
    assert.equal(pad.body.text, 'old content');
    assert.equal(pad.body.textVersion, 5);
  } finally {
    await stopServer(server);
  }
});

test('legacy store.json migration keeps attachments referenced by a pad body', async () => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'comark-notepad-migrate-refs-'));
  const filesDir = path.join(dataDir, 'files');
  fs.mkdirSync(filesDir, { recursive: true });
  const keptId = 'legacykept0001';
  const keptName = `${keptId}_notes.txt`;
  const orphanId = 'legacyorphan01';
  const orphanName = `${orphanId}_orphan.txt`;
  fs.writeFileSync(path.join(filesDir, keptName), 'legacy attachment\n');
  fs.writeFileSync(path.join(filesDir, orphanName), 'orphan attachment\n');

  const veryOld = Date.now() - 100 * 24 * 60 * 60 * 1000;
  const row = (id, filename, originalName, size) => ({
    id, filename, originalName, size, mimeType: 'text/plain', createdAt: veryOld, ownerUserId: null, padId: 1,
  });
  fs.writeFileSync(
    path.join(dataDir, 'store.json'),
    JSON.stringify({
      pads: [{ id: 1, text: `see attachment: ![att](/api/files/${keptId})`, textVersion: 3, password: null, createdAt: veryOld, ownerUserId: null, creatorCode: null }],
      files: [row(keptId, keptName, 'notes.txt', 18), row(orphanId, orphanName, 'orphan.txt', 19)],
    })
  );

  const server = await spawnServer({ DATA_DIR: dataDir }, { label: 'mig2' });
  try {
    let ids = [];
    for (let i = 0; i < 30; i++) {
      ids = ((await fetchJson(server.baseUrl, '/api/state')).body.files || []).map((f) => f.id);
      if (!ids.includes(orphanId)) break;
      await delay(50);
    }
    assert.ok(ids.includes(keptId));
    assert.ok(fs.existsSync(path.join(filesDir, keptName)));
    assert.ok(!ids.includes(orphanId));
  } finally {
    await stopServer(server);
  }
});

test('file reference junction tracks runtime edits, freezes edges on soft delete, drops them on purge', async () => {
  const Database = require('better-sqlite3');
  const server = await startServer({ FTS_SYNC_DEBOUNCE_MS: '100', ADMIN_TOKEN: 'admin123' });
  const dbPath = path.join(server.dataDir, 'store.db');
  try {
    const upload = async (name) => {
      const fd = new FormData();
      fd.append('padId', '1');
      fd.append('file', new Blob([name], { type: 'text/plain' }), name);
      return (await fetchJson(server.baseUrl, '/api/upload', { method: 'POST', body: fd })).body;
    };
    const fileA = await upload('junction-a.txt');
    const fileB = await upload('junction-b.txt');
    const readRefs = (padId) => {
      const db = new Database(dbPath, { readonly: true });
      try {
        return db.prepare('SELECT file_id FROM pad_file_refs WHERE pad_id = ? ORDER BY file_id').all(padId).map((r) => r.file_id);
      } finally {
        db.close();
      }
    };
    const putText = async (padId, text, baseVersion) =>
      (await fetchJson(server.baseUrl, `/api/pads/${padId}/text`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text, baseVersion }),
      })).body.textVersion;

    const v1 = await putText(1, `see ![a](/api/files/${fileA.id})`, 0);
    await delay(250);
    assert.deepEqual(readRefs(1), [fileA.id]);
    await putText(1, 'no references anymore', v1);
    await delay(250);
    assert.deepEqual(readRefs(1), []);

    const pad2Id = await ensurePublicPad(server);
    await putText(pad2Id, `linked: /api/files/${fileB.id}`, 0);
    await delay(250);
    assert.deepEqual(readRefs(pad2Id), [fileB.id]);
    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${pad2Id}`, { method: 'DELETE', headers: { 'x-admin-token': 'admin123' } })).response.status, 200);
    assert.deepEqual(readRefs(pad2Id), [fileB.id]);
    assert.equal((await fetchJson(server.baseUrl, `/api/trash/${pad2Id}`, { method: 'DELETE', headers: { 'x-admin-token': 'admin123' } })).response.status, 200);
    assert.deepEqual(readRefs(pad2Id), []);
  } finally {
    await stopServer(server);
  }
});

test('TTL sweep deletes expired unreferenced files and protects runtime-referenced files across restart', async () => {
  const Database = require('better-sqlite3');
  const server = await startServer({ FTS_SYNC_DEBOUNCE_MS: '100' });
  const dataDir = server.dataDir;
  let server2 = null;
  try {
    const upload = async (name) => {
      const fd = new FormData();
      fd.append('padId', '1');
      fd.append('file', new Blob([name], { type: 'text/plain' }), name);
      return (await fetchJson(server.baseUrl, '/api/upload', { method: 'POST', body: fd })).body;
    };
    const fileA = await upload('referenced.txt');
    const fileB = await upload('orphan.txt');
    assert.equal(
      (await fetchJson(server.baseUrl, '/api/pads/1/text', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: `keep ![a](/api/files/${fileA.id})`, baseVersion: 0 }),
      })).response.status,
      200
    );

    await stopServerKeepData(server);
    const db = new Database(path.join(dataDir, 'store.db'));
    const veryOld = Date.now() - 100 * 24 * 60 * 60 * 1000;
    db.prepare('UPDATE files SET created_at = ? WHERE id IN (?, ?)').run(veryOld, fileA.id, fileB.id);
    db.close();

    server2 = await startServer({ DATA_DIR: dataDir }, { bootstrap: false });
    let ids = [];
    for (let i = 0; i < 30; i++) {
      ids = ((await fetchJson(server2.baseUrl, '/api/state')).body.files || []).map((f) => f.id);
      if (!ids.includes(fileB.id)) break;
      await delay(50);
    }
    assert.ok(ids.includes(fileA.id));
    assert.ok(!ids.includes(fileB.id));
    assert.ok(fs.existsSync(path.join(dataDir, 'files', fileA.filename)));
    assert.ok(!fs.existsSync(path.join(dataDir, 'files', fileB.filename)));
  } finally {
    if (server2) await stopServer(server2);
    else fs.rmSync(dataDir, { recursive: true, force: true });
  }
});

test('trash restore enforces MAX_PADS ceiling and download neutralizes active HTML/script MIME', async () => {
  const server = await startServer({}, { bootstrap: false });
  try {
    const Cookie = (await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' })).headers.get('set-cookie').split(';')[0];
    const pad1 = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie } })).body.id;

    const fd = new FormData();
    fd.append('padId', String(pad1));
    fd.append('file', new Blob(['<script>alert(1)</script>'], { type: 'text/html' }), 'xss.html');
    const up = await fetchJson(server.baseUrl, '/api/upload', { method: 'POST', headers: { Cookie }, body: fd });
    const dl = await fetch(`${server.baseUrl}/api/files/${up.body.id}`, { headers: { Cookie } });
    assert.equal(dl.status, 200);
    assert.equal(dl.headers.get('content-security-policy'), 'sandbox');
    assert.match(dl.headers.get('content-type') || '', /^application\/octet-stream/);

    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${pad1}`, { method: 'DELETE', headers: { Cookie } })).response.status, 200);
    for (let i = 0; i < 50; i++) {
      assert.equal((await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie } })).response.status, 200);
    }
    const restore = await fetchJson(server.baseUrl, `/api/trash/${pad1}/restore`, { method: 'POST', headers: { Cookie } });
    assert.equal(restore.response.status, 400);
    assert.match(restore.body.error, /Maximum 50 pads reached/);
  } finally {
    await stopServer(server);
  }
});

test('organization metadata: folder/tags/pinned CRUD, search filters, and locked zero-leak', async () => {
  const server = await startServer({ FTS_SYNC_DEBOUNCE_MS: '50' }, { bootstrap: false });
  try {
    const reg = await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' });
    const Cookie = reg.headers.get('set-cookie').split(';')[0];

    const p1 = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie } })).body.id;
    const p2 = (await fetchJson(server.baseUrl, '/api/pads', { method: 'POST', headers: { Cookie } })).body.id;

    // Validation: empty patch rejected (400), >8 unique tags rejected (400)
    const emptyPatch = await fetchJson(server.baseUrl, `/api/pads/${p1}`, {
      method: 'PATCH',
      headers: { Cookie, 'Content-Type': 'application/json' },
      body: JSON.stringify({}),
    });
    assert.equal(emptyPatch.response.status, 400);

    const tooManyTags = await fetchJson(server.baseUrl, `/api/pads/${p1}`, {
      method: 'PATCH',
      headers: { Cookie, 'Content-Type': 'application/json' },
      body: JSON.stringify({ tags: ['t1', 't2', 't3', 't4', 't5', 't6', 't7', 't8', 't9'] }),
    });
    assert.equal(tooManyTags.response.status, 400);

    // Update metadata (normalizes # prefix and deduplicates case-insensitively)
    const meta1 = await fetchJson(server.baseUrl, `/api/pads/${p1}`, {
      method: 'PATCH',
      headers: { Cookie, 'Content-Type': 'application/json' },
      body: JSON.stringify({ title: 'Architecture Spec', folder: 'Design', tags: ['#OT', 'ot', 'WS'], pinned: true }),
    });
    assert.equal(meta1.response.status, 200);
    assert.equal(meta1.body.folder, 'Design');
    assert.deepEqual(meta1.body.tags, ['OT', 'WS']);
    assert.equal(meta1.body.pinned, true);

    await fetchJson(server.baseUrl, `/api/pads/${p2}/text`, {
      method: 'POST',
      headers: { Cookie, 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'General notes body', baseVersion: 0 }),
    });

    const stateRes = await fetchJson(server.baseUrl, '/api/state', { headers: { Cookie } });
    const s1 = stateRes.body.pads.find((p) => p.id === p1);
    assert.equal(s1.folder, 'Design');
    assert.deepEqual(s1.tags, ['OT', 'WS']);
    assert.equal(s1.pinned, true);

    // Filter queries work for unlocked pads
    const byTag = await fetchJson(server.baseUrl, '/api/search?q=tag:ot', { headers: { Cookie } });
    assert.deepEqual(byTag.body.results.map((r) => r.id), [p1]);
    const byFolder = await fetchJson(server.baseUrl, '/api/search?q=folder:design', { headers: { Cookie } });
    assert.deepEqual(byFolder.body.results.map((r) => r.id), [p1]);

    // Lock p1 and drop token: metadata must be completely hidden from state, search, and trash
    const lockRes = await fetchJson(server.baseUrl, `/api/pads/${p1}/password`, {
      method: 'POST',
      headers: { Cookie, 'Content-Type': 'application/json' },
      body: JSON.stringify({ password: 'secret-lock' }),
    });
    assert.equal(lockRes.response.status, 200);

    const lockedState = await fetchJson(server.baseUrl, '/api/state', { headers: { Cookie } });
    const lockedPad = lockedState.body.pads.find((p) => p.id === p1);
    assert.equal(lockedPad.hasPassword, true);
    assert.equal(lockedPad.title, null);
    assert.equal(lockedPad.folder, null);
    assert.deepEqual(lockedPad.tags, []);
    assert.equal(lockedPad.pinned, false);

    const lockedSearch = await fetchJson(server.baseUrl, '/api/search?q=folder:design', { headers: { Cookie } });
    assert.equal(lockedSearch.body.results.length, 0);

    await fetchJson(server.baseUrl, `/api/pads/${p1}`, { method: 'DELETE', headers: { Cookie } });
    const trash = await fetchJson(server.baseUrl, '/api/trash', { headers: { Cookie } });
    const trashed = trash.body.find((p) => p.id === p1);
    assert.equal(trashed.title, null);
    assert.equal(trashed.folder, null);
    assert.deepEqual(trashed.tags, []);
    assert.equal(trashed.pinned, false);
  } finally {
    await stopServer(server);
  }
});

test('PWA endpoints serve valid manifest.json, icon.svg, and uncached sw.js skipping /api/', async () => {
  const server = await startServer({}, { bootstrap: false });
  try {
    const manifestRes = await fetch(`${server.baseUrl}/manifest.json`);
    assert.equal(manifestRes.status, 200);
    const manifest = await manifestRes.json();
    assert.equal(manifest.start_url, '/');
    assert.equal(manifest.display, 'standalone');
    assert.ok(Array.isArray(manifest.icons) && manifest.icons[0].src === '/icon.svg');

    const iconRes = await fetch(`${server.baseUrl}/icon.svg`);
    assert.equal(iconRes.status, 200);
    const svg = await iconRes.text();
    assert.ok(svg.includes('<svg'));

    const swRes = await fetch(`${server.baseUrl}/sw.js`);
    assert.equal(swRes.status, 200);
    assert.match(swRes.headers.get('cache-control') || '', /no-cache/);
    const swText = await swRes.text();
    assert.ok(swText.includes("'/api/'"));
  } finally {
    await stopServer(server);
  }
});
