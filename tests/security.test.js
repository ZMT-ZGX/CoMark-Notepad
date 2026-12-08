const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const WebSocket = require('ws');

const { installOriginFetch, spawnServer, stopServer } = require('./helpers');

installOriginFetch();

async function startServer(extraEnv = {}) {
  const server = await spawnServer(extraEnv);
  const res = await fetch(`${server.baseUrl}/api/pads`, {
    method: 'POST',
    headers: { Origin: extraEnv.PUBLIC_ORIGIN || server.baseUrl },
  });
  if (!res.ok) {
    await stopServer(server);
    throw new Error(`bootstrap pad failed: ${res.status}`);
  }
  return server;
}

function fetchJson(baseUrl, p, init) {
  return fetch(`${baseUrl}${p}`, init).then(async (response) => ({
    response,
    body: await response.json().catch(() => null),
  }));
}

async function registerUser(baseUrl) {
  const res = await fetch(`${baseUrl}/api/auth/register`, { method: 'POST' });
  assert.equal(res.status, 200);
  const data = await res.json();
  const cookie = res.headers.get('set-cookie')?.match(/session_token=([^;]+)/)?.[1];
  assert.ok(cookie);
  return { code: data.code, cookie: `session_token=${cookie}` };
}

function countFiles(dataDir) {
  const dir = path.join(dataDir, 'files');
  if (!fs.existsSync(dir)) return 0;
  return fs.readdirSync(dir).filter((n) => /^\d+$/.test(n)).length;
}

function craftZipBomb() {
  const name = 'xl';
  const local = Buffer.alloc(30 + name.length);
  local.writeUInt32LE(0x04034b50, 0);
  local.writeUInt16LE(20, 4);
  local.writeUInt16LE(8, 8);
  local.writeUInt32LE(10, 18);
  local.writeUInt32LE(0x40000000, 22);
  local.writeUInt16LE(name.length, 26);
  local.write(name, 30, 'latin1');
  const data = Buffer.alloc(10, 0);

  const cd = Buffer.alloc(46 + name.length);
  cd.writeUInt32LE(0x02014b50, 0);
  cd.writeUInt16LE(20, 4);
  cd.writeUInt16LE(20, 6);
  cd.writeUInt16LE(8, 10);
  cd.writeUInt32LE(10, 20);
  cd.writeUInt32LE(0x40000000, 24);
  cd.writeUInt16LE(name.length, 28);
  cd.write(name, 46, 'latin1');

  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(1, 8);
  eocd.writeUInt16LE(1, 10);
  eocd.writeUInt32LE(cd.length, 12);
  eocd.writeUInt32LE(local.length + data.length, 16);

  return Buffer.concat([local, data, cd, eocd]);
}

function probeWs(server, headers = {}) {
  return new Promise((resolve) => {
    const socket = new WebSocket(`${server.wsUrl}/?pad=1`, { headers });
    let settled = false;
    const done = (outcome) => {
      if (settled) return;
      settled = true;
      resolve({ outcome, socket });
    };
    socket.on('message', (raw) => {
      try {
        if (JSON.parse(String(raw)).type === 'hello') done('admitted');
      } catch {}
    });
    socket.once('close', (code) => done(code));
    socket.once('error', () => done('error'));
    setTimeout(() => done('timeout'), 3000).unref();
  });
}

test.describe('security baselines (shared default server)', () => {
  let server;

  test.before(async () => {
    server = await startServer();
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('malformed WS frames do not crash the server', async () => {
    const sock = new WebSocket(`${server.wsUrl}/?pad=1`);
    await new Promise((resolve, reject) => {
      sock.on('open', resolve);
      sock.on('error', reject);
    });
    sock.send(JSON.stringify({ type: 'constructor' }));
    sock.send(JSON.stringify({ type: 'x'.repeat(300) }));
    sock.send(JSON.stringify({ type: { nested: true } }));
    sock.send('not json');
    await delay(300);
    sock.close();

    assert.equal((await fetch(`${server.baseUrl}/api/health`)).status, 200);
    assert.equal(server.child.exitCode, null);
  });

  test('rejected upload leaves no orphan file on disk (lock-before-rename)', async () => {
    const user = await registerUser(server.baseUrl);
    const padRes = await fetchJson(server.baseUrl, '/api/pads', {
      method: 'POST',
      headers: { Cookie: user.cookie },
    });
    assert.equal(padRes.response.status, 200);
    const padId = padRes.body.id;
    assert.equal(
      (await fetchJson(server.baseUrl, `/api/pads/${padId}/password`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Cookie: user.cookie },
        body: JSON.stringify({ password: 'secret' }),
      })).response.status,
      200
    );

    const before = countFiles(server.dataDir);
    const formData = new FormData();
    formData.append('file', new Blob(['payload\n'], { type: 'text/plain' }), 'payload.txt');
    formData.append('padId', String(padId));
    const upload = await fetchJson(server.baseUrl, '/api/upload', {
      method: 'POST',
      headers: { Cookie: user.cookie },
      body: formData,
    });
    assert.equal(upload.response.status, 403);
    assert.equal(upload.body.error, 'Pad locked');

    await delay(100);
    assert.equal(countFiles(server.dataDir), before);
  });

  test('public pad: a user cannot delete or convert another user\'s file', async () => {
    const alice = await registerUser(server.baseUrl);
    const bob = await registerUser(server.baseUrl);

    async function uploadAs(user, name, text, mime) {
      const formData = new FormData();
      formData.append('padId', '1');
      formData.append('file', new Blob([text], { type: mime }), name);
      const res = await fetchJson(server.baseUrl, '/api/upload', {
        method: 'POST',
        headers: { Cookie: user.cookie },
        body: formData,
      });
      assert.equal(res.response.status, 200);
      return res.body.id;
    }

    const aliceFile = await uploadAs(alice, 'alice.txt', 'content\n', 'text/plain');
    const bobFile = await uploadAs(bob, 'bob.txt', 'content\n', 'text/plain');
    const aliceCsv = await uploadAs(alice, 'alice.csv', 'name,age\nAlice,30\n', 'text/csv');

    assert.equal(
      (await fetchJson(server.baseUrl, `/api/files/${aliceFile}`, {
        method: 'DELETE',
        headers: { 'Content-Type': 'application/json', Cookie: bob.cookie },
      })).response.status,
      403
    );
    assert.equal(
      (await fetchJson(server.baseUrl, `/api/files/${bobFile}`, {
        method: 'DELETE',
        headers: { 'Content-Type': 'application/json', Cookie: bob.cookie },
        body: JSON.stringify({}),
      })).response.status,
      200
    );
    assert.equal(
      (await fetchJson(server.baseUrl, `/api/convert/${aliceCsv}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Cookie: bob.cookie },
        body: JSON.stringify({}),
      })).response.status,
      403
    );
    assert.equal(server.child.exitCode, null);

    const state = await fetchJson(server.baseUrl, '/api/state', { headers: { Cookie: alice.cookie } });
    const remaining = state.body.files.map((f) => f.id);
    assert.ok(remaining.includes(aliceFile));
    assert.ok(remaining.includes(aliceCsv));
    assert.equal(remaining.includes(bobFile), false);
  });

  test('archive bomb is rejected by the convert worker without crashing', async () => {
    const user = await registerUser(server.baseUrl);
    const formData = new FormData();
    formData.append('padId', '1');
    formData.append(
      'file',
      new Blob([craftZipBomb()], { type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet' }),
      'bomb.xlsx'
    );
    const upload = await fetchJson(server.baseUrl, '/api/upload', {
      method: 'POST',
      headers: { Cookie: user.cookie },
      body: formData,
    });
    assert.equal(upload.response.status, 200);

    const convert = await fetchJson(server.baseUrl, `/api/convert/${upload.body.id}`, {
      method: 'POST',
      headers: { Cookie: user.cookie },
    });
    assert.equal(convert.response.status, 422);
    assert.equal(convert.body.code, 'CONVERSION_INPUT_ERROR');
    assert.equal((await fetch(`${server.baseUrl}/api/health`)).status, 200);
    assert.equal(server.child.exitCode, null);
  });

  test('hardened auth/file/pad/404 regression checks', async () => {
    const badReg = await fetchJson(server.baseUrl, '/api/auth/register', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ expiresInDays: 0 }),
    });
    assert.equal(badReg.response.status, 400);

    const clampedReg = await fetchJson(server.baseUrl, '/api/auth/register', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ expiresInDays: 9999 }),
    });
    assert.equal(clampedReg.response.status, 200);
    const cookie = `session_token=${clampedReg.response.headers.get('set-cookie')?.match(/session_token=([^;]+)/)?.[1]}`;

    const notFound = await fetchJson(server.baseUrl, '/api/nonexistent-endpoint');
    assert.equal(notFound.response.status, 404);
    assert.equal(typeof notFound.body?.error, 'string');

    const svgForm = new FormData();
    svgForm.append('padId', '1');
    svgForm.append('file', new Blob(['<svg onload="alert(1)"/>'], { type: 'image/svg+xml' }), 'xss.svg');
    const up = await fetchJson(server.baseUrl, '/api/upload', {
      method: 'POST',
      headers: { Cookie: cookie },
      body: svgForm,
    });
    assert.equal(up.response.status, 200);

    const dl = await fetch(`${server.baseUrl}/api/files/${up.body.id}`, { headers: { Cookie: cookie } });
    assert.equal(dl.status, 200);
    assert.equal(dl.headers.get('content-type'), 'application/octet-stream');
    assert.equal(dl.headers.get('cache-control'), 'private, no-store');

    const createPad = await fetchJson(server.baseUrl, '/api/pads', {
      method: 'POST',
      headers: { Cookie: cookie },
    });
    assert.equal(createPad.response.status, 200);
    const padId = createPad.body.id;

    assert.equal(
      (await fetchJson(server.baseUrl, `/api/pads/${padId}/password`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Cookie: cookie },
        body: JSON.stringify({ password: 'p1' }),
      })).response.status,
      200
    );

    const anonDelete = await fetchJson(server.baseUrl, `/api/files/${up.body.id}`, { method: 'DELETE' });
    assert.equal(anonDelete.response.status, 401);

    assert.equal(
      (await fetchJson(server.baseUrl, `/api/pads/${padId}`, {
        method: 'DELETE',
        headers: { Cookie: cookie },
      })).response.status,
      200
    );
    assert.equal((await fetchJson(server.baseUrl, `/api/pads/${padId}`, { headers: { Cookie: cookie } })).response.status, 404);
    assert.equal(
      (await fetchJson(server.baseUrl, `/api/pads/${padId}/text`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json', Cookie: cookie },
        body: JSON.stringify({ text: 'after delete', baseVersion: 0 }),
      })).response.status,
      404
    );
    assert.equal(
      (await fetchJson(server.baseUrl, `/api/pads/${padId}/password`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Cookie: cookie },
        body: JSON.stringify({ password: 'new' }),
      })).response.status,
      404
    );
    assert.equal(
      (await fetchJson(server.baseUrl, `/api/pads/${padId}`, {
        method: 'DELETE',
        headers: { Cookie: cookie },
      })).response.status,
      404
    );
  });
});

test('WS per-IP limit honours X-Forwarded-For behind one trusted proxy hop', async () => {
  const server = await startServer({ MAX_WS_CONNECTIONS_PER_IP: '3', TRUST_PROXY_HOPS: '1' });
  const sockets = [];
  try {
    const open = async (xff) => {
      const r = await probeWs(server, { 'X-Forwarded-For': xff });
      sockets.push(r.socket);
      return r.outcome;
    };
    for (let i = 0; i < 3; i++) assert.equal(await open('203.0.113.10'), 'admitted');
    assert.equal(await open('203.0.113.10'), 1013);
    for (let i = 0; i < 3; i++) assert.equal(await open('203.0.113.11'), 'admitted');
    assert.equal(await open('203.0.113.11'), 1013);
  } finally {
    for (const socket of sockets) socket.terminate();
    await stopServer(server);
  }
});

test('WS per-IP limit ignores X-Forwarded-For when no proxy hop is trusted', async () => {
  const server = await startServer({ MAX_WS_CONNECTIONS_PER_IP: '3' });
  const sockets = [];
  try {
    const open = async (xff) => {
      const r = await probeWs(server, { 'X-Forwarded-For': xff });
      sockets.push(r.socket);
      return r.outcome;
    };
    for (let i = 0; i < 3; i++) assert.equal(await open(`198.51.100.${i}`), 'admitted');
    assert.equal(await open('198.51.100.250'), 1013);
  } finally {
    for (const socket of sockets) socket.terminate();
    await stopServer(server);
  }
});

test('WS per-IP limit counts trusted hops from the right and distrusts a short header', async () => {
  const server = await startServer({ MAX_WS_CONNECTIONS_PER_IP: '3', TRUST_PROXY_HOPS: '2' });
  const sockets = [];
  try {
    const open = async (xff) => {
      const r = await probeWs(server, { 'X-Forwarded-For': xff });
      sockets.push(r.socket);
      return r.outcome;
    };
    for (let i = 0; i < 3; i++) assert.equal(await open(`198.51.100.7, 10.0.0.${i}`), 'admitted');
    assert.equal(await open('198.51.100.7, 10.0.0.99'), 1013);
    assert.equal(await open('198.51.100.8, 10.0.0.5'), 'admitted');
    for (let i = 0; i < 3; i++) assert.equal(await open(`192.0.2.${i}`), 'admitted');
    assert.equal(await open('192.0.2.200'), 1013);
  } finally {
    for (const socket of sockets) socket.terminate();
    await stopServer(server);
  }
});

test('WS per-IP limit buckets IPv6 clients by /56 subnet, like the HTTP limiters', async () => {
  const server = await startServer({ MAX_WS_CONNECTIONS_PER_IP: '3', TRUST_PROXY_HOPS: '1' });
  const sockets = [];
  try {
    const open = async (xff) => {
      const r = await probeWs(server, { 'X-Forwarded-For': xff });
      sockets.push(r.socket);
      return r.outcome;
    };
    const sameSubnet = [
      '2001:db8:aaaa:bbbb:0:0:0:1',
      '2001:db8:aaaa:bbbb::2',
      '2001:db8:aaaa:bbbb:1111:2222:3333:4444',
      '2001:db8:aaaa:bbbb:9999::abcd',
    ];
    for (let i = 0; i < 3; i++) assert.equal(await open(sameSubnet[i]), 'admitted');
    assert.equal(await open(sameSubnet[3]), 1013);
    assert.equal(await open('2001:db8:aaaa:cccd::1'), 'admitted');
  } finally {
    for (const socket of sockets) socket.terminate();
    await stopServer(server);
  }
});

test('upload beyond the global storage quota is rejected (413) and leaves no orphan', async () => {
  const server = await startServer({ MAX_STORAGE_BYTES: '4' });
  try {
    const user = await registerUser(server.baseUrl);
    const filesDir = path.join(server.dataDir, 'files');
    const before = fs.existsSync(filesDir) ? fs.readdirSync(filesDir).length : 0;

    const formData = new FormData();
    formData.append('padId', '1');
    formData.append('file', new Blob(['hello'], { type: 'text/plain' }), 'hello.txt');
    const upload = await fetchJson(server.baseUrl, '/api/upload', {
      method: 'POST',
      headers: { Cookie: user.cookie },
      body: formData,
    });
    assert.equal(upload.response.status, 413);
    assert.equal(upload.body.error, 'Storage quota exceeded');
    await delay(100);
    assert.equal(fs.existsSync(filesDir) ? fs.readdirSync(filesDir).length : 0, before);
  } finally {
    await stopServer(server);
  }
});

test('repeated uploads by one account hit the per-user storage quota (413)', async () => {
  const server = await startServer({ MAX_STORAGE_BYTES: '1048576', MAX_STORAGE_BYTES_PER_USER: '6' });
  try {
    const user = await registerUser(server.baseUrl);
    async function uploadOnce() {
      const formData = new FormData();
      formData.append('padId', '1');
      formData.append('file', new Blob(['hello'], { type: 'text/plain' }), `f${Math.random()}.txt`);
      return (await fetchJson(server.baseUrl, '/api/upload', {
        method: 'POST',
        headers: { Cookie: user.cookie },
        body: formData,
      })).response.status;
    }
    assert.equal(await uploadOnce(), 200);
    assert.equal(await uploadOnce(), 413);
  } finally {
    await stopServer(server);
  }
});

test('concurrent uploads cannot overshoot the storage quota (TOCTOU)', async () => {
  const server = await startServer({ MAX_STORAGE_BYTES: '100000' });
  try {
    const user = await registerUser(server.baseUrl);
    const payload = 'x'.repeat(60000);
    const statuses = await Promise.all(
      Array.from({ length: 16 }, (_, i) => {
        const formData = new FormData();
        formData.append('padId', '1');
        formData.append('file', new Blob([payload], { type: 'text/plain' }), `c${i}.txt`);
        return fetchJson(server.baseUrl, '/api/upload', {
          method: 'POST',
          headers: { Cookie: user.cookie },
          body: formData,
        }).then((r) => r.response.status);
      })
    );
    assert.equal(statuses.filter((s) => s === 200).length, 1);
  } finally {
    await stopServer(server);
  }
});

test('registration is rate-limited to 10 per 15 minutes', async () => {
  const server = await startServer();
  try {
    let ok = 0;
    let limited = 0;
    for (let i = 0; i < 12; i++) {
      const res = await fetch(`${server.baseUrl}/api/auth/register`, { method: 'POST' });
      if (res.status === 200) ok++;
      else if (res.status === 429) limited++;
    }
    assert.equal(ok, 10);
    assert.ok(limited >= 1);
  } finally {
    await stopServer(server);
  }
});
